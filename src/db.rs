use rusqlite::{params, Connection};
use std::sync::Mutex;

pub struct Db(pub Mutex<Connection>);

#[derive(Clone, Debug, serde::Serialize)]
pub struct Task {
    pub id: i64,
    pub kind: String,        // video | collection | user
    pub url: String,
    pub target_id: String,   // aweme_id / mix_id / sec_uid
    pub title: String,
    pub auto_follow: bool,
    pub status: String,      // pending | running | done | error
    pub message: String,
    pub items_total: i64,
    pub items_done: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_check: i64,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Item {
    pub id: i64,
    pub task_id: i64,
    pub aweme_id: String,
    pub title: String,
    pub kind: String, // video | image
    pub status: String, // pending | downloading | done | failed
    pub url: String,
    pub file_path: String,
    pub size: i64,
    pub error: String,
    pub downloaded_at: i64,
}

impl Db {
    pub fn open(path: &str) -> Result<Self, rusqlite::Error> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                url TEXT NOT NULL,
                target_id TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT '',
                auto_follow INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'pending',
                message TEXT NOT NULL DEFAULT '',
                items_total INTEGER NOT NULL DEFAULT 0,
                items_done INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                last_check INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id INTEGER NOT NULL,
                aweme_id TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                kind TEXT NOT NULL DEFAULT 'video',
                status TEXT NOT NULL DEFAULT 'pending',
                url TEXT NOT NULL DEFAULT '',
                file_path TEXT NOT NULL DEFAULT '',
                size INTEGER NOT NULL DEFAULT 0,
                error TEXT NOT NULL DEFAULT '',
                downloaded_at INTEGER NOT NULL DEFAULT 0,
                UNIQUE(task_id, aweme_id)
             );
             CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v TEXT NOT NULL DEFAULT '');",
        )?;
        Ok(Db(Mutex::new(conn)))
    }

    pub fn kv_get(&self, key: &str) -> Option<String> {
        let conn = self.0.lock().unwrap();
        conn.query_row("SELECT v FROM kv WHERE k=?1", params![key], |r| r.get(0)).ok()
    }

    pub fn kv_set(&self, key: &str, value: &str) {
        let conn = self.0.lock().unwrap();
        let _ = conn.execute(
            "INSERT INTO kv(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=?2",
            params![key, value],
        );
    }
}
