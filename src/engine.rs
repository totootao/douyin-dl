use crate::config::Config;
use crate::db::{Db, Item, Task};
use crate::douyin::{self, DouyinClient};
use futures_util::StreamExt;
use serde_json::Value;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, Notify, RwLock};

pub struct AppState {
    pub cfg: Config,
    pub db: Db,
    pub dy: DouyinClient,
    pub cookies: RwLock<String>,
    pub notify: Notify,
    pub qr_token: Mutex<String>,
}

impl AppState {
    /// Return cookie jar, minting a ttwid if missing. Persists to kv.
    pub async fn cookie_with_ttwid(&self) -> Result<String, String> {
        let mut jar = self.cookies.read().await.clone();
        if douyin::cookie_value(&jar, "ttwid").is_some() {
            return Ok(jar);
        }
        let ttwid = self.dy.mint_ttwid().await?;
        jar = douyin::merge_cookies(&jar, &[&ttwid]);
        *self.cookies.write().await = jar.clone();
        self.db.kv_set("cookie_jar", &jar);
        Ok(jar)
    }

    pub async fn save_cookies(&self, jar: String) {
        *self.cookies.write().await = jar.clone();
        self.db.kv_set("cookie_jar", &jar);
    }

}

// --------------- task queue engine ---------------

pub async fn engine_loop(state: Arc<AppState>) {
    // crash recovery: reset running -> pending
    {
        let conn = state.db.0.lock().unwrap();
        let _ = conn.execute("UPDATE tasks SET status='pending' WHERE status='running'", []);
    }
    loop {
        let next = next_pending_task(&state.db);
        match next {
            Some(task) => {
                log::info!("开始执行任务 #{} [{}] {} | 提交链接: {}", task.id, task.kind, task.title, task.url);
                execute_task(&state, task).await;
            }
            None => {
                tokio::select! {
                    _ = state.notify.notified() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                }
            }
        }
    }
}

fn next_pending_task(db: &Db) -> Option<Task> {
    let conn = db.0.lock().unwrap();
    conn.query_row(
        "SELECT id,kind,url,target_id,title,auto_follow,status,message,items_total,items_done,created_at,updated_at,last_check
         FROM tasks WHERE status='pending' ORDER BY id LIMIT 1",
        [],
        row_to_task,
    )
    .ok()
}

pub fn row_to_task(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        kind: r.get(1)?,
        url: r.get(2)?,
        target_id: r.get(3)?,
        title: r.get(4)?,
        auto_follow: r.get::<_, i64>(5)? != 0,
        status: r.get(6)?,
        message: r.get(7)?,
        items_total: r.get(8)?,
        items_done: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
        last_check: r.get(12)?,
    })
}

pub fn row_to_item(r: &rusqlite::Row) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get(0)?,
        task_id: r.get(1)?,
        aweme_id: r.get(2)?,
        title: r.get(3)?,
        kind: r.get(4)?,
        status: r.get(5)?,
        url: r.get(6)?,
        file_path: r.get(7)?,
        size: r.get(8)?,
        error: r.get(9)?,
        downloaded_at: r.get(10)?,
    })
}

const TASK_COLS: &str = "SELECT id,kind,url,target_id,title,auto_follow,status,message,items_total,items_done,created_at,updated_at,last_check FROM tasks";

pub fn task_get(db: &Db, id: i64) -> Option<Task> {
    let conn = db.0.lock().unwrap();
    conn.query_row(&format!("{TASK_COLS} WHERE id=?1"), [id], row_to_task).ok()
}

pub fn task_update(db: &Db, id: i64, fields: &[(&str, String)]) {
    let conn = db.0.lock().unwrap();
    for (k, v) in fields {
        let sql = format!("UPDATE tasks SET {k}=?1, updated_at=?2 WHERE id=?3");
        let _ = conn.execute(&sql, rusqlite::params![v, douyin::now(), id]);
    }
}

/// Upsert an item from aweme JSON. Returns true if newly inserted.
fn upsert_item(db: &Db, task_id: i64, item: &Value) -> Result<bool, rusqlite::Error> {
    let aweme_id = douyin::item_aweme_id(item);
    if aweme_id.is_empty() {
        return Ok(false);
    }
    let title = douyin::item_desc(item);
    let video_url = douyin::item_video_url(item);
    let images = douyin::item_image_urls(item);
    let (kind, url) = if let Some(u) = video_url {
        ("video", u)
    } else if !images.is_empty() {
        ("image", images.join("\n"))
    } else {
        return Ok(false); // no downloadable media
    };
    let conn = db.0.lock().unwrap();
    let n = conn.execute(
        "INSERT OR IGNORE INTO items(task_id,aweme_id,title,kind,status,url) VALUES(?1,?2,?3,?4,'pending',?5)",
        rusqlite::params![task_id, aweme_id, title, kind, url],
    )?;
    Ok(n > 0)
}

async fn execute_task(state: &Arc<AppState>, task: Task) {
    task_update(&state.db, task.id, &[("status", "running".into())]);
    let result: Result<(usize, usize, usize), String> = match task.kind.as_str() {
        "video" => run_video_task(state, &task).await,
        "user" => run_list_task(state, &task, ListKind::User).await,
        "collection" => run_list_task(state, &task, ListKind::Mix).await,
        other => Err(format!("未知任务类型 {other}")),
    };
    match result {
        Ok((new, existing, failed)) => {
            let msg = format!("新增下载 {new} 个，已存在 {existing} 个，失败 {failed} 个");
            task_update(
                &state.db,
                task.id,
                &[("status", "done".into()), ("message", msg.clone()), ("last_check", douyin::now().to_string())],
            );
            log::info!("任务 #{} 完成：{msg}", task.id);
        }
        Err(e) => {
            task_update(
                &state.db,
                task.id,
                &[("status", "error".into()), ("message", e.clone()), ("last_check", douyin::now().to_string())],
            );
            log::error!("任务 #{} 失败：{e}", task.id);
        }
    }
}

async fn run_video_task(state: &Arc<AppState>, task: &Task) -> Result<(usize, usize, usize), String> {
    let cookie = state.cookie_with_ttwid().await?;
    let item = state.dy.share_video_item(&task.target_id, &cookie).await?;
    let title = douyin::item_desc(&item);
    if !title.is_empty() {
        task_update(&state.db, task.id, &[("title", douyin::sanitize_filename(&title, 60))]);
    }
    upsert_item(&state.db, task.id, &item).map_err(|e| e.to_string())?;
    task_update(&state.db, task.id, &[("items_total", "1".into())]);
    let (new, failed) = download_pending(state, task.id).await;
    Ok((new, 0, failed))
}

#[derive(Clone, Copy, PartialEq)]
enum ListKind {
    User,
    Mix,
}

async fn run_list_task(
    state: &Arc<AppState>,
    task: &Task,
    kind: ListKind,
) -> Result<(usize, usize, usize), String> {
    let cookie = state.cookie_with_ttwid().await?;
    let follow = task.last_check > 0;

    // fetch display title
    let title_res = if kind == ListKind::User {
        state.dy.user_profile(&task.target_id, &cookie).await.map(|(n, _)| n)
    } else {
        state.dy.mix_detail(&task.target_id, &cookie).await
    };
    match title_res {
        Ok(name) if !name.is_empty() => {
            task_update(&state.db, task.id, &[("title", douyin::sanitize_filename(&name, 60))]);
        }
        Err(e) => log::warn!("任务 #{} 获取标题失败: {e}", task.id),
        _ => {}
    }

    // page through the list
    let mut total_new = 0usize;
    let mut fetched = 0usize;
    let mut cursor: i64 = 0;
    let mut same_cursor_rounds = 0;
    let max_items = state.cfg.max_items;
    loop {
        let (list, cur, more) = if kind == ListKind::User {
            state.dy.user_posts_page(&task.target_id, cursor, &cookie).await?
        } else {
            state.dy.mix_page(&task.target_id, cursor, &cookie).await?
        };
        if list.is_empty() {
            break;
        }
        let mut new_in_page = 0usize;
        for item in &list {
            if upsert_item(&state.db, task.id, item).map_err(|e| e.to_string())? {
                new_in_page += 1;
            }
        }
        total_new += new_in_page;
        fetched += list.len();

        if follow && new_in_page == 0 {
            break; // incremental check: newest first, nothing new on this page
        }
        if !more || fetched >= max_items {
            break;
        }
        if cur == cursor {
            same_cursor_rounds += 1;
            if same_cursor_rounds >= 2 {
                break; // server keeps returning the same cursor, avoid endless loop
            }
        } else {
            same_cursor_rounds = 0;
        }
        cursor = cur;
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    }

    let (total, pending_before) = {
        let conn = state.db.0.lock().unwrap();
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM items WHERE task_id=?1", [task.id], |r| r.get(0))
            .unwrap_or(0);
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM items WHERE task_id=?1 AND status IN ('pending','failed')",
                [task.id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        (total, pending)
    };
    task_update(&state.db, task.id, &[("items_total", total.to_string())]);
    log::info!("任务 #{} 列表获取完成：总 {} 个，新增 {} 个，待下载 {} 个", task.id, total, total_new, pending_before);

    let (new, failed) = download_pending(state, task.id).await;
    let done_total: i64;
    {
        let conn = state.db.0.lock().unwrap();
        done_total = conn
            .query_row(
                "SELECT COUNT(*) FROM items WHERE task_id=?1 AND status='done'",
                [task.id],
                |r| r.get(0),
            )
            .unwrap_or(0);
    }
    task_update(&state.db, task.id, &[("items_done", done_total.to_string())]);
    let existing = (total as usize).saturating_sub(new + failed);
    Ok((new, existing, failed))
}

// --------------- downloading ---------------

async fn download_pending(state: &Arc<AppState>, task_id: i64) -> (usize, usize) {
    let items: Vec<Item> = {
        let conn = state.db.0.lock().unwrap();
        let mut stmt = match conn.prepare(
            "SELECT id,task_id,aweme_id,title,kind,status,url,file_path,size,error,downloaded_at
             FROM items WHERE task_id=?1 AND status IN ('pending','failed') ORDER BY id",
        ) {
            Ok(s) => s,
            Err(_) => return (0, 0),
        };
        stmt.query_map([task_id], row_to_item)
            .map(|m| m.filter_map(|r| r.ok()).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    if items.is_empty() {
        return (0, 0);
    }
    let dir = format!("{}/downloads/{task_id}", state.cfg.data_dir);
    let _ = tokio::fs::create_dir_all(&dir).await;
    let concurrency = state.cfg.concurrency.max(1);

    let mut futs = Vec::new();
    for it in items {
        let state = state.clone();
        let dir = dir.clone();
        futs.push(tokio::spawn(async move { download_one(state, task_id, it, dir).await }));
    }
    let results = futures_util::stream::iter(futs)
        .buffer_unordered(concurrency)
        .collect::<Vec<_>>()
        .await;
    let mut ok = 0usize;
    let mut failed = 0usize;
    for r in results {
        match r {
            Ok(Ok(())) => ok += 1,
            Ok(Err(e)) => {
                failed += 1;
                log::error!("任务 #{} 条目下载失败：{e}", task_id);
            }
            Err(e) => {
                failed += 1;
                log::error!("任务 #{} 条目下载任务异常：{e}", task_id);
            }
        }
    }
    (ok, failed)
}

async fn download_one(state: Arc<AppState>, task_id: i64, item: Item, dir: String) -> Result<(), String> {
    {
        let conn = state.db.0.lock().unwrap();
        let _ = conn.execute("UPDATE items SET status='downloading' WHERE id=?1", [item.id]);
    }
    let urls: Vec<String> =
        item.url.split('\n').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let mut last_err = String::new();
    let mut saved_paths: Vec<String> = Vec::new();
    let mut total_size = 0i64;

    for (idx, url) in urls.iter().enumerate() {
        let ext = if item.kind == "image" { "jpg" } else { "mp4" };
        let base_title = douyin::sanitize_filename(&item.title, 50);
        let name = if urls.len() > 1 {
            format!("{}_{}_{idx:02}.{ext}", item.aweme_id, base_title)
        } else {
            format!("{}_{}.{ext}", item.aweme_id, base_title)
        };
        let final_path = format!("{dir}/{name}");
        let tmp_path = format!("{final_path}.part");

        match stream_download(&state.dy.client, url, &tmp_path).await {
            Ok(size) => {
                if size < 1024 {
                    last_err = format!("下载内容过小({size}B)，可能被风控");
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    continue;
                }
                if tokio::fs::rename(&tmp_path, &final_path).await.is_err() {
                    last_err = "文件改名失败".into();
                    continue;
                }
                saved_paths.push(final_path);
                total_size += size;
            }
            Err(e) => {
                last_err = e;
                let _ = tokio::fs::remove_file(&tmp_path).await;
                continue;
            }
        }
    }

    if saved_paths.is_empty() {
        {
            let conn = state.db.0.lock().unwrap();
            let _ = conn.execute(
                "UPDATE items SET status='failed', error=?1 WHERE id=?2",
                rusqlite::params![last_err, item.id],
            );
        }
        log::error!(
            "任务 #{} 条目 #{} 「{}」下载失败：{last_err} | 类型: {} | URL: {}",
            task_id,
            item.id,
            if item.title.is_empty() { "(无标题)" } else { &item.title },
            item.kind,
            item.url.replace('\n', " ; ")
        );
        return Err(last_err);
    }
    log::info!(
        "任务 #{} 条目 #{} 「{}」下载完成：{:.2} MB",
        task_id,
        item.id,
        if item.title.is_empty() { "(无标题)" } else { &item.title },
        total_size as f64 / 1048576.0
    );
    {
        let conn = state.db.0.lock().unwrap();
        let _ = conn.execute(
            "UPDATE items SET status='done', file_path=?1, size=?2, downloaded_at=?3, error='' WHERE id=?4",
            rusqlite::params![saved_paths[0], total_size, douyin::now(), item.id],
        );
        let _ = conn.execute(
            "UPDATE tasks SET items_done=(SELECT COUNT(*) FROM items WHERE task_id=?1 AND status='done') WHERE id=?1",
            [task_id],
        );
    }
    Ok(())
}

async fn stream_download(client: &reqwest::Client, url: &str, dest: &str) -> Result<i64, String> {
    log::info!("开始下载: {url}");
    let resp = client
        .get(url)
        .header("User-Agent", douyin::UA_MOBILE)
        .header("Referer", "https://www.douyin.com/")
        .send()
        .await
        .map_err(|e| format!("下载请求失败: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string();
        let len = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string();
        // 读取部分响应体帮助定位风控/错误页
        let body_head = resp.text().await.unwrap_or_default();
        let body_head: String = body_head.chars().take(200).collect();
        return Err(format!(
            "下载返回 {status} (content-type: {ct}, content-length: {len}, body: {body_head})"
        ));
    }
    let mut file = tokio::fs::File::create(dest).await.map_err(|e| format!("创建文件失败: {e}"))?;
    let mut size: i64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("下载中断: {e}"))?;
        file.write_all(&chunk).await.map_err(|e| format!("写入失败: {e}"))?;
        size += chunk.len() as i64;
    }
    file.flush().await.map_err(|e| format!("刷新失败: {e}"))?;
    Ok(size)
}

// --------------- daily follow scheduler ---------------

pub async fn scheduler_loop(state: Arc<AppState>) {
    let hours = state.cfg.check_hours.max(1);
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(hours * 3600));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await; // consume the immediate first tick
    loop {
        interval.tick().await;
        log::info!("定时跟随检查：扫描 auto_follow 任务");
        {
            let conn = state.db.0.lock().unwrap();
            let _ = conn.execute(
                "UPDATE tasks SET status='pending', message='定时跟随检查', updated_at=?1
                 WHERE auto_follow=1 AND kind IN ('user','collection') AND status NOT IN ('pending','running')",
                rusqlite::params![douyin::now()],
            );
        }
        state.notify.notify_waiters();
    }
}
