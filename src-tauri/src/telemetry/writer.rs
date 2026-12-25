//! 后台单写线程：业务侧只做 `try_send`（永不阻塞），文件 I/O 全在写线程执行。
//! 文件按 `events/<domain>/<YYYY-MM-DD>.jsonl`（日期取事件 `ts`）追加，
//! 单文件超软上限切 `-2.jsonl`；保留期只清理 `events/` 下符合日期命名的日志文件。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDate, TimeZone};
use parking_lot::Mutex;
use serde_json::Value;

use crate::autonomy::store::{append_jsonl_line, ensure_private_dir};

use super::catalog;

pub(crate) const DEFAULT_MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

pub(crate) fn local_date_for_ts(ts_ms: i64) -> String {
    Local.timestamp_millis_opt(ts_ms)
        .single()
        .unwrap_or_else(Local::now)
        .format("%Y-%m-%d")
        .to_string()
}

pub(crate) fn today_local() -> NaiveDate {
    Local::now().date_naive()
}

/// 仅匹配 `<YYYY-MM-DD>.jsonl` 或 `<YYYY-MM-DD>-<正整数>.jsonl`，返回 `(date, seq)`（seq 从 0 起）。
pub(crate) fn parse_log_filename(name: &str) -> Option<(NaiveDate, u32)> {
    let stem = name.strip_suffix(".jsonl")?;
    if stem.len() < 10 || !stem.is_char_boundary(10) {
        return None;
    }
    let date = NaiveDate::parse_from_str(&stem[..10], "%Y-%m-%d").ok()?;
    let rest = &stem[10..];
    if rest.is_empty() {
        return Some((date, 0));
    }
    let num = rest.strip_prefix('-')?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seq: u32 = num.parse().ok()?;
    if seq == 0 {
        return None;
    }
    Some((date, seq))
}

/// 列出某 domain、某日期（含 `-2` 等轮转分片）的日志文件，按分片顺序升序返回。
pub(crate) fn list_log_files_for_date(root: &Path, domain: &str, date_str: &str) -> Vec<PathBuf> {
    if !catalog::is_valid_domain(domain) {
        return Vec::new();
    }
    let Ok(target_date) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
        return Vec::new();
    };
    let dir = root.join("events").join(domain);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if let Some((d, seq)) = parse_log_filename(&name) {
            if d == target_date {
                found.push((seq, path));
            }
        }
    }
    found.sort_by_key(|(seq, _)| *seq);
    found.into_iter().map(|(_, p)| p).collect()
}

pub(crate) struct WriterCore {
    root: PathBuf,
    max_file_bytes: u64,
}

impl WriterCore {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_max_file_bytes(mut self, max: u64) -> Self {
        self.max_file_bytes = max;
        self
    }

    pub(crate) fn file_path_for(&self, domain: &str, date_str: &str, seq: u32) -> PathBuf {
        let filename = if seq == 0 {
            format!("{date_str}.jsonl")
        } else {
            format!("{date_str}-{}.jsonl", seq + 1)
        };
        self.root.join("events").join(domain).join(filename)
    }

    pub(crate) fn write_event_at(&self, env: &Value, now_ts_ms: i64) -> Result<PathBuf, String> {
        let domain = env
            .get("domain")
            .and_then(Value::as_str)
            .ok_or_else(|| "event missing domain".to_string())?;
        if !catalog::is_valid_domain(domain) {
            return Err(format!("invalid domain: {domain}"));
        }
        let ts = env.get("ts").and_then(Value::as_i64).unwrap_or(now_ts_ms);
        let date_str = local_date_for_ts(ts);
        for seq in 0..100_000u32 {
            let path = self.file_path_for(domain, &date_str, seq);
            let full = fs::metadata(&path)
                .map(|m| m.len() >= self.max_file_bytes)
                .unwrap_or(false);
            if !full {
                append_jsonl_line(&path, env)?;
                return Ok(path);
            }
        }
        Err("too many rotated segments in one day".to_string())
    }

    pub(crate) fn cleanup_retention(
        &self,
        retention_days: u32,
        today: NaiveDate,
    ) -> Result<usize, String> {
        let mut removed = 0usize;
        for domain in catalog::VALID_DOMAINS {
            let dir = self.root.join("events").join(domain);
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else { continue };
                if let Some((file_date, _)) = parse_log_filename(name_str) {
                    let age = today.signed_duration_since(file_date).num_days();
                    if age > retention_days as i64 && fs::remove_file(&path).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        Ok(removed)
    }

    /// 仅删除 telemetry 根下固定 `events`（scope=raw/all）与可选 `rollups` 子目录后重建空目录；
    /// 绝不删除 telemetry 根本身，拒绝符号链接与非目录路径。由单写线程串行调用。
    pub(crate) fn clear(&self, scope: &str) -> Result<(), String> {
        if !matches!(scope, "raw" | "all") {
            return Err(format!("invalid clear scope: {scope} (expected raw|all)"));
        }
        let mut targets = vec![self.root.join("events")];
        if scope == "all" {
            targets.push(self.root.join("rollups"));
            targets.push(self.root.join("insights"));
        }
        for target in targets {
            match fs::symlink_metadata(&target) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(format!(
                            "refuse to clear non-directory or symlink: {}",
                            target.display()
                        ));
                    }
                    fs::remove_dir_all(&target)
                        .map_err(|e| format!("remove {}: {e}", target.display()))?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("stat {}: {e}", target.display())),
            }
            ensure_private_dir(&target)?;
        }
        Ok(())
    }
}

enum WriterMsg {
    Event(Value),
    Flush(mpsc::Sender<()>),
    Clear {
        scope: String,
        ack: mpsc::Sender<Result<(), String>>,
    },
    Shutdown,
}

pub(crate) fn try_enqueue_tx<T>(
    tx: &mpsc::SyncSender<T>,
    item: T,
    dropped: &AtomicU64,
) -> bool {
    match tx.try_send(item) {
        Ok(()) => true,
        Err(_) => {
            dropped.fetch_add(1, Ordering::Relaxed);
            false
        }
    }
}

pub(crate) struct TelemetryHandle {
    tx: mpsc::SyncSender<WriterMsg>,
    retention_days: std::sync::Arc<AtomicU32>,
    dropped: std::sync::Arc<AtomicU64>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl TelemetryHandle {
    pub(crate) fn start(root: PathBuf, initial_retention_days: u32) -> std::sync::Arc<Self> {
        let (tx, rx) = mpsc::sync_channel::<WriterMsg>(4096);
        let retention = std::sync::Arc::new(AtomicU32::new(initial_retention_days));
        let dropped = std::sync::Arc::new(AtomicU64::new(0));

        let thread_retention = std::sync::Arc::clone(&retention);
        let thread_dropped = std::sync::Arc::clone(&dropped);
        let handle = thread::Builder::new()
            .name("nezha-telemetry-writer".to_string())
            .spawn(move || {
                let core = WriterCore::new(root);
                let _ = core.cleanup_retention(
                    thread_retention.load(Ordering::Relaxed),
                    today_local(),
                );
                let mut last_clean_day = today_local();
                while let Ok(msg) = rx.recv() {
                    match msg {
                        WriterMsg::Event(env) => {
                            let now = Local::now().timestamp_millis();
                            let today = today_local();
                            if today != last_clean_day {
                                let _ = core.cleanup_retention(
                                    thread_retention.load(Ordering::Relaxed),
                                    today,
                                );
                                last_clean_day = today;
                            }
                            if core.write_event_at(&env, now).is_err() {
                                thread_dropped.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        WriterMsg::Flush(ack) => {
                            let _ = ack.send(());
                        }
                        WriterMsg::Clear { scope, ack } => {
                            let _ = ack.send(core.clear(&scope));
                        }
                        WriterMsg::Shutdown => break,
                    }
                }
            })
            .expect("spawn telemetry writer thread");

        std::sync::Arc::new(Self {
            tx,
            retention_days: retention,
            dropped,
            thread: Mutex::new(Some(handle)),
        })
    }

    pub(crate) fn send_event(&self, env: Value) -> bool {
        try_enqueue_tx(&self.tx, WriterMsg::Event(env), &self.dropped)
    }

    pub(crate) fn set_retention_days(&self, days: u32) {
        self.retention_days.store(days, Ordering::Relaxed);
    }

    pub(crate) fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub(crate) fn record_dropped(&self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn flush(&self, timeout: Duration) -> bool {
        let (ack_tx, ack_rx) = mpsc::channel::<()>();
        let mut msg = WriterMsg::Flush(ack_tx);
        for _ in 0..200 {
            match self.tx.try_send(msg) {
                Ok(()) => return ack_rx.recv_timeout(timeout).is_ok(),
                Err(mpsc::TrySendError::Full(m)) => {
                    msg = m;
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return false,
            }
        }
        false
    }

    pub(crate) fn clear(&self, scope: &str, timeout: Duration) -> Result<(), String> {
        let (ack_tx, ack_rx) = mpsc::channel::<Result<(), String>>();
        let mut msg = WriterMsg::Clear {
            scope: scope.to_string(),
            ack: ack_tx,
        };
        for _ in 0..200 {
            match self.tx.try_send(msg) {
                Ok(()) => {
                    return ack_rx
                        .recv_timeout(timeout)
                        .map_err(|_| "telemetry clear timed out".to_string())?
                }
                Err(mpsc::TrySendError::Full(m)) => {
                    msg = m;
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err("telemetry writer thread is not running".to_string())
                }
            }
        }
        Err("telemetry clear queue busy".to_string())
    }

    pub(crate) fn shutdown(&self, timeout: Duration) {
        let _ = self.tx.try_send(WriterMsg::Shutdown);
        let handle = self.thread.lock().take();
        if let Some(h) = handle {
            let started = Instant::now();
            while !h.is_finished() && started.elapsed() < timeout {
                std::thread::sleep(Duration::from_millis(10));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;
    use serde_json::json;

    fn ts_on(date: &str, h: u32, m: u32, s: u32) -> i64 {
        let d = NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap();
        Local
            .from_local_datetime(&d.and_hms_opt(h, m, s).unwrap())
            .single()
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn writes_to_event_ts_date_file() {
        let tmp = temp_dir("writer-date");
        let core = WriterCore::new(tmp.path.clone());
        let ts1 = ts_on("2026-12-23", 23, 59, 59);
        let now_ts = ts_on("2026-12-24", 0, 0, 5);
        let env = json!({
            "v": 1, "ts": ts1, "kind": "task.created", "domain": "task",
            "actor": "host", "data": {"source": "manual"}
        });
        let path = core.write_event_at(&env, now_ts).unwrap();
        assert!(path.ends_with("events/task/2026-12-23.jsonl"), "got {path:?}");
        assert!(tmp
            .path
            .join("events/task/2026-12-23.jsonl")
            .exists());
        assert!(!tmp
            .path
            .join("events/task/2026-12-24.jsonl")
            .exists());
    }

    #[test]
    fn rotates_to_dash_2_when_over_size_cap() {
        let tmp = temp_dir("writer-rotate");
        let ts = ts_on("2026-12-24", 10, 0, 0);
        let sample = json!({
            "v": 1, "ts": ts, "kind": "task.created", "domain": "task",
            "actor": "host", "data": {"source": "manual", "seq": 0, "pad": "x".repeat(120)}
        });
        let line_bytes = serde_json::to_string(&sample).unwrap().len() as u64 + 1;
        // 上限 = 2 行字节数：每片恰好装 2 行后达到上限，8 条 → 4 个分片（base, -2, -3, -4）。
        let core = WriterCore::new(tmp.path.clone()).with_max_file_bytes(line_bytes * 2);
        for i in 0..8 {
            let mut env = sample.clone();
            env["data"]["seq"] = json!(i);
            core.write_event_at(&env, ts).unwrap();
        }
        let base = tmp.path.join("events/task/2026-12-24.jsonl");
        let rotated2 = tmp.path.join("events/task/2026-12-24-2.jsonl");
        assert!(base.exists(), "base file missing");
        assert!(rotated2.exists(), "rotated -2 file missing");

        let files = list_log_files_for_date(&tmp.path, "task", "2026-12-24");
        assert_eq!(files.len(), 4, "base + -2 + -3 + -4");
        assert_eq!(files[0], base);
        assert_eq!(files[1], rotated2);

        let mut seqs = Vec::new();
        for p in &files {
            let content = fs::read_to_string(p).unwrap();
            let lines: Vec<&str> = content.lines().collect();
            assert_eq!(lines.len(), 2, "each segment holds exactly 2 lines");
            for line in lines {
                let v: Value = serde_json::from_str(line).expect("valid json line");
                seqs.push(v["data"]["seq"].as_u64().unwrap());
            }
        }
        assert_eq!(seqs, vec![0, 1, 2, 3, 4, 5, 6, 7], "segment order must be chronological");
    }

    #[test]
    fn retention_deletes_only_expired_event_files() {
        let tmp = temp_dir("writer-retention");
        let today = NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
        let task_dir = tmp.path.join("events/task");
        fs::create_dir_all(&task_dir).unwrap();
        let old_file = task_dir.join("2026-12-14.jsonl");
        let new_file = task_dir.join("2026-12-22.jsonl");
        let non_log = task_dir.join("notes.txt");
        fs::write(&old_file, "{}").unwrap();
        fs::write(&new_file, "{}").unwrap();
        fs::write(&non_log, "keep").unwrap();
        let rollup_dir = tmp.path.join("rollups/daily");
        fs::create_dir_all(&rollup_dir).unwrap();
        let old_rollup = rollup_dir.join("2026-12-14.json");
        fs::write(&old_rollup, "{}").unwrap();

        let core = WriterCore::new(tmp.path.clone());
        let removed = core.cleanup_retention(7, today).unwrap();
        assert_eq!(removed, 1);
        assert!(!old_file.exists(), "10-day-old log should be removed");
        assert!(new_file.exists(), "2-day-old log must stay");
        assert!(non_log.exists(), "non-log file must never be deleted");
        assert!(old_rollup.exists(), "rollups must never be removed by retention");
    }

    #[test]
    fn backpressure_drops_and_counts_without_blocking() {
        let (tx, _rx_keep_alive) = mpsc::sync_channel::<u32>(1);
        let dropped = AtomicU64::new(0);
        assert!(try_enqueue_tx(&tx, 1, &dropped));
        let start = Instant::now();
        assert!(!try_enqueue_tx(&tx, 2, &dropped));
        assert!(start.elapsed() < Duration::from_millis(50));
        for i in 0..100 {
            assert!(!try_enqueue_tx(&tx, i, &dropped));
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 101);
    }

    #[test]
    fn flush_waits_for_writes_and_clear_serializes() {
        let tmp = temp_dir("writer-thread");
        let handle = TelemetryHandle::start(tmp.path.clone(), 180);
        for i in 0..10 {
            let ok = handle.send_event(json!({
                "v": 1, "ts": Local::now().timestamp_millis(), "kind": "task.created",
                "domain": "task", "actor": "host", "data": {"source": "manual", "i": i}
            }));
            assert!(ok);
        }
        assert!(handle.flush(Duration::from_secs(2)), "flush timed out");
        let today = today_local().format("%Y-%m-%d").to_string();
        let files = list_log_files_for_date(&tmp.path, "task", &today);
        assert_eq!(files.len(), 1);
        let raw = fs::read_to_string(&files[0]).unwrap();
        assert_eq!(raw.lines().count(), 10, "all 10 events persisted before flush returned");

        handle.clear("all", Duration::from_secs(2)).unwrap();
        let dir_after = tmp.path.join("events");
        assert!(dir_after.exists(), "events dir recreated empty");
        assert_eq!(fs::read_dir(&dir_after).unwrap().count(), 0);
        handle.shutdown(Duration::from_secs(2));
        handle.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn clear_all_removes_events_rollups_and_insights_dirs() {
        let tmp = temp_dir("writer-clear-all");
        let core = WriterCore::new(tmp.path.clone());
        for d in ["events/task", "rollups/daily", "insights/proposals"] {
            let dir = tmp.path.join(d);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("dummy.txt"), "x").unwrap();
        }
        core.clear("raw").unwrap();
        assert!(tmp.path.join("rollups").exists(), "raw clear keeps rollups");
        assert!(tmp.path.join("insights").exists(), "raw clear keeps insights");

        core.clear("all").unwrap();
        assert!(!tmp.path.join("rollups").join("daily").join("dummy.txt").exists());
        assert!(!tmp.path.join("insights").join("proposals").join("dummy.txt").exists());
        assert!(tmp.path.join("events").is_dir());
        assert!(tmp.path.join("rollups").is_dir());
        assert!(tmp.path.join("insights").is_dir());
    }
}
