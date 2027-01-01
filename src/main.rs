mod abogus;
mod api;
mod config;
mod db;
mod douyin;
mod engine;

use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cfg = config::Config::load();

    // prepare data dir
    std::fs::create_dir_all(&cfg.data_dir).expect("无法创建数据目录");
    let db_path = format!("{}/douyin-dl.db", cfg.data_dir);
    let database = db::Db::open(&db_path).expect("无法打开数据库");

    // load cookie jar
    let jar = database.kv_get("cookie_jar").unwrap_or_default();

    log::info!("douyin-dl v{} 启动", env!("CARGO_PKG_VERSION"));
    log::info!("数据目录: {} | 跟随检查间隔: {}小时", cfg.data_dir, cfg.check_hours);

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let state = Arc::new(engine::AppState {
            cfg,
            db: database,
            dy: douyin::DouyinClient::new(),
            cookies: RwLock::new(jar),
            notify: tokio::sync::Notify::new(),
            qr_token: Mutex::new(String::new()),
        });

        tokio::spawn(engine::engine_loop(state.clone()));
        tokio::spawn(engine::scheduler_loop(state.clone()));

        let port = state.cfg.port;
        let app = api::router(state.clone());
        let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
            .await
            .expect("端口绑定失败");
        log::info!("Web 界面: http://0.0.0.0:{port}");
        axum::serve(listener, app).await.unwrap();
    });
}
