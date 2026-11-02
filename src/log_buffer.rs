use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const MAX_LOG_BUFFER: usize = 100;
static LOG_COUNTER: AtomicUsize = AtomicUsize::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogRecord {
    pub id: usize,
    pub timestamp: String,
    pub level: String,
    pub message: String,
    pub raw: String,
}

pub static RECENT_LOGS: Lazy<Mutex<VecDeque<LogRecord>>> =
    Lazy::new(|| Mutex::new(VecDeque::with_capacity(MAX_LOG_BUFFER)));

pub fn push_log(level: &str, message: &str) {
    let id = LOG_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let raw = format!("[{ts}] [{level}] {message}");

    let rec = LogRecord {
        id,
        timestamp: ts,
        level: level.to_string(),
        message: message.to_string(),
        raw,
    };

    if let Ok(mut buf) = RECENT_LOGS.lock() {
        if buf.len() >= MAX_LOG_BUFFER {
            buf.pop_front();
        }
        buf.push_back(rec);
    }
}

pub fn get_recent_logs(limit: Option<usize>) -> Vec<LogRecord> {
    if let Ok(buf) = RECENT_LOGS.lock() {
        let count = limit.unwrap_or(buf.len()).min(buf.len());
        let start = buf.len().saturating_sub(count);
        buf.range(start..).cloned().collect()
    } else {
        Vec::new()
    }
}
