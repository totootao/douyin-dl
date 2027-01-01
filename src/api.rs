use crate::douyin::{self, Target};
use crate::engine::{self, AppState};
use crate::db::Task;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub async fn index() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

fn err(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"ok": false, "error": msg.into()})))
}

// ---------- tasks ----------

#[derive(Deserialize)]
pub struct CreateTask {
    pub url: String,
    #[serde(default)]
    pub auto_follow: bool,
}

async fn create_task(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateTask>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let client = &state.dy.client;
    let target = douyin::parse_target(client, &body.url)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let (kind, target_id, auto_follow) = match &target {
        Target::Video(id) => ("video".to_string(), id.clone(), false),
        Target::Mix(id) => ("collection".to_string(), id.clone(), body.auto_follow),
        Target::User(id) => ("user".to_string(), id.clone(), body.auto_follow),
    };
    let url = douyin::extract_url(&body.url);
    let title = match &kind {
        k if k == "video" => String::new(),
        k if k == "collection" => format!("合集 {target_id}"),
        _ => format!("UP主 {target_id}"),
    };
    let now = douyin::now();
    let id = {
        let conn = state.db.0.lock().unwrap();
        conn.execute(
            "INSERT INTO tasks(kind,url,target_id,title,auto_follow,status,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,'pending',?6,?6)",
            rusqlite::params![kind, url, target_id, title, auto_follow as i64, now],
        )
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        conn.last_insert_rowid()
    };
    state.notify.notify_waiters();
    let task = engine::task_get(&state.db, id).ok_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "task lost"))?;
    Ok(Json(json!({"ok": true, "task": task})))
}

async fn list_tasks(State(state): State<Arc<AppState>>) -> Json<Value> {
    let conn = state.db.0.lock().unwrap();
    let mut stmt = conn
        .prepare(&format!(
            "{} ORDER BY id DESC",
            "SELECT id,kind,url,target_id,title,auto_follow,status,message,items_total,items_done,created_at,updated_at,last_check FROM tasks"
        ))
        .unwrap();
    let tasks: Vec<Task> = stmt
        .query_map([], engine::row_to_task)
        .unwrap()
        .filter_map(|r| r.ok())
        .collect();
    Json(json!({"ok": true, "tasks": tasks}))
}

async fn get_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let task = engine::task_get(&state.db, id).ok_or_else(|| err(StatusCode::NOT_FOUND, "任务不存在"))?;
    Ok(Json(json!({"ok": true, "task": task})))
}

#[derive(Deserialize)]
struct RefreshQuery {
    #[serde(default)]
    full: bool,
}

async fn refresh_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Query(q): Query<RefreshQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    {
        let conn = state.db.0.lock().unwrap();
        if q.full {
            let _ = conn.execute("UPDATE tasks SET status='pending', last_check=0, message='重新完整扫描' WHERE id=?1", [id]);
        } else {
            let _ = conn.execute("UPDATE tasks SET status='pending', message='手动刷新' WHERE id=?1", [id]);
        }
    }
    state.notify.notify_waiters();
    let task = engine::task_get(&state.db, id).ok_or_else(|| err(StatusCode::NOT_FOUND, "任务不存在"))?;
    Ok(Json(json!({"ok": true, "task": task})))
}

#[derive(Deserialize)]
struct FollowBody {
    value: bool,
}

async fn set_auto_follow(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<FollowBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    {
        let conn = state.db.0.lock().unwrap();
        let n = conn
            .execute("UPDATE tasks SET auto_follow=?1 WHERE id=?2", rusqlite::params![b.value as i64, id])
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if n == 0 {
            return Err(err(StatusCode::NOT_FOUND, "任务不存在"));
        }
    }
    let task = engine::task_get(&state.db, id).unwrap();
    Ok(Json(json!({"ok": true, "task": task})))
}

async fn retry_failed(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    {
        let conn = state.db.0.lock().unwrap();
        conn.execute("UPDATE items SET status='pending', error='' WHERE task_id=?1 AND status='failed'", [id])
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    refresh_task(State(state), Path(id), Query(RefreshQuery { full: false })).await
}

async fn delete_task(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    {
        let conn = state.db.0.lock().unwrap();
        conn.execute("DELETE FROM items WHERE task_id=?1", [id])
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let n = conn.execute("DELETE FROM tasks WHERE id=?1", [id]).unwrap_or(0);
        if n == 0 {
            return Err(err(StatusCode::NOT_FOUND, "任务不存在"));
        }
    }
    Ok(Json(json!({"ok": true})))
}

async fn task_items(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Json<Value> {
    let conn = state.db.0.lock().unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT id,task_id,aweme_id,title,kind,status,url,file_path,size,error,downloaded_at
             FROM items WHERE task_id=?1 ORDER BY id DESC LIMIT 500",
        )
        .unwrap();
    let items: Vec<crate::db::Item> = stmt
        .query_map([id], engine::row_to_item)
        .unwrap()
        .filter_map(|r| r.ok())
        .collect();
    Json(json!({"ok": true, "items": items}))
}

// ---------- login ----------

async fn login_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let jar = state.cookies.read().await.clone();
    let has_session = douyin::cookie_value(&jar, "sessionid").is_some();
    let has_ttwid = douyin::cookie_value(&jar, "ttwid").is_some();
    let preview = if jar.len() > 60 { format!("{}…", &jar[..60]) } else { jar.clone() };
    let qr_active = !state.qr_token.lock().await.is_empty();
    Json(json!({
        "ok": true,
        "logged_in": has_session,
        "has_ttwid": has_ttwid,
        "cookie_preview": preview,
        "qr_token_active": qr_active
    }))
}

async fn qr_start(State(state): State<Arc<AppState>>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    // ensure ttwid first so QR session binds to the jar
    let _ = state.cookie_with_ttwid().await;
    let (token, qr) = state
        .dy
        .qr_create()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    {
        let mut t = state.qr_token.lock().await;
        *t = token.clone();
    }
    Ok(Json(json!({"ok": true, "token": token, "qr": qr})))
}

async fn qr_poll(State(state): State<Arc<AppState>>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let token = {
        let t = state.qr_token.lock().await;
        t.clone()
    };
    if token.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "尚未生成二维码"));
    }
    let (st, redirect, cookies) = state
        .dy
        .qr_check(&token)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let jar_now = state.cookies.read().await.clone();
    let merged = douyin::merge_cookies(&jar_now, &cookies.iter().map(|s| s.as_str()).collect::<Vec<_>>());
    if st == "confirmed" {
        let mut final_jar = merged.clone();
        if let Some(u) = redirect {
            final_jar = state.dy.collect_login_cookies(&u, &final_jar).await.unwrap_or(final_jar);
        }
        state.save_cookies(final_jar).await;
        let mut t = state.qr_token.lock().await;
        *t = String::new();
        let logged = douyin::cookie_value(&state.cookies.read().await.clone(), "sessionid").is_some();
        return Ok(Json(json!({"ok": true, "status": "confirmed", "logged_in": logged,
            "message": if logged { "登录成功" } else { "登录流程完成，但未获取到 sessionid，请重试或手动粘贴 Cookie" }})));
    }
    if st == "expired" {
        let mut t = state.qr_token.lock().await;
        *t = String::new();
    }
    Ok(Json(json!({"ok": true, "status": st})))
}

#[derive(Deserialize)]
struct CookieBody {
    cookie: String,
}

async fn login_cookie(
    State(state): State<Arc<AppState>>,
    Json(b): Json<CookieBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut jar = state.cookies.read().await.clone();
    let parts: Vec<String> = b
        .cookie
        .split([';', '\n'])
        .map(|s| s.trim().to_string())
        .filter(|s| s.contains('='))
        .collect();
    if parts.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "Cookie 格式无效"));
    }
    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
    jar = douyin::merge_cookies(&jar, &refs);
    if douyin::cookie_value(&jar, "ttwid").is_none() {
        if let Ok(t) = state.dy.mint_ttwid().await {
            jar = douyin::merge_cookies(&jar, &[&t]);
        }
    }
    state.save_cookies(jar).await;
    let logged = douyin::cookie_value(&state.cookies.read().await.clone(), "sessionid").is_some();
    Ok(Json(json!({"ok": true, "logged_in": logged})))
}

async fn logout(State(state): State<Arc<AppState>>) -> Json<Value> {
    let mut jar = String::new();
    if let Ok(t) = state.dy.mint_ttwid().await {
        jar = douyin::merge_cookies("", &[&t]);
    }
    state.save_cookies(jar).await;
    Json(json!({"ok": true}))
}

// ---------- misc ----------

async fn overview(State(state): State<Arc<AppState>>) -> Json<Value> {
    let jar = state.cookies.read().await.clone();
    let logged = douyin::cookie_value(&jar, "sessionid").is_some();
    let (tasks, done_items, total_items): (i64, i64, i64) = {
        let conn = state.db.0.lock().unwrap();
        let t: i64 = conn.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)).unwrap_or(0);
        let d: i64 = conn
            .query_row("SELECT COUNT(*) FROM items WHERE status='done'", [], |r| r.get(0))
            .unwrap_or(0);
        let a: i64 = conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap_or(0);
        (t, d, a)
    };
    Json(json!({
        "ok": true,
        "logged_in": logged,
        "check_hours": state.cfg.check_hours,
        "data_dir": state.cfg.data_dir,
        "tasks": tasks,
        "items_done": done_items,
        "items_total": total_items,
    }))
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/overview", get(overview))
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/tasks/{id}", get(get_task).delete(delete_task))
        .route("/api/tasks/{id}/refresh", post(refresh_task))
        .route("/api/tasks/{id}/retry", post(retry_failed))
        .route("/api/tasks/{id}/auto_follow", post(set_auto_follow))
        .route("/api/tasks/{id}/items", get(task_items))
        .route("/api/login/status", get(login_status))
        .route("/api/login/qr", post(qr_start))
        .route("/api/login/qr/poll", get(qr_poll))
        .route("/api/login/cookie", post(login_cookie))
        .route("/api/logout", post(logout))
        .with_state(state)
}
