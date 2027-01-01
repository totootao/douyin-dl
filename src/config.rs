use std::env;

#[derive(Clone, Debug)]
pub struct Config {
    /// HTTP listen port
    pub port: u16,
    /// Data directory: db + downloads
    pub data_dir: String,
    /// Auto-follow check interval in hours (default 24 = once a day)
    pub check_hours: u64,
    /// Concurrent download count per task
    pub concurrency: usize,
    /// Max items fetched per user/collection task (safety cap)
    pub max_items: usize,
}

impl Config {
    pub fn load() -> Self {
        let port = env::var("PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(8080);
        let data_dir = env::var("DATA_DIR").unwrap_or_else(|_| "/data".to_string());
        let check_hours = env::var("CHECK_INTERVAL_HOURS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v >= 1)
            .unwrap_or(24);
        let concurrency = env::var("CONCURRENCY")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v >= 1 && v <= 8)
            .unwrap_or(2);
        let max_items = env::var("MAX_ITEMS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v >= 1)
            .unwrap_or(2000);
        Config { port, data_dir, check_hours, concurrency, max_items }
    }
}
