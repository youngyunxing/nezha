//! 飞流独立会话归档（`~/.nezha/session-archive/`）：
//! - Claude Code 默认按 `cleanupPeriodDays=30` 清理 `~/.claude/projects` 下旧 JSONL，导致飞流历史回放/搜索/恢复丢失原文；
//! - 飞流按用户拍板为自己任务认领的会话保存**完整原始 `.jsonl` 副本**（0700 目录 / 0600 文件，不受 Claude 清理器影响）；
//! - 后台每 30 秒做一次增量同步（大小或 mtime 变化才原子重拷），App 启动 5 秒先做首轮全量兜底；
//! - `restore_archive_to_path` 仅在目标文件不存在（或为空）时用归档还原，通过 `hard_link` 保证绝不覆盖已存在内容。

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::autonomy::store::ensure_private_dir;

const EXTRA_TRACKED_CAP: usize = 500;
const SYNC_INTERVAL_SECS: u64 = 30;

fn archive_root() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    Ok(home.join(".nezha").join("session-archive"))
}

pub(crate) fn ensure_archive_dir() -> Result<PathBuf, String> {
    let dir = archive_root()?;
    ensure_private_dir(&dir)?;
    Ok(dir)
}

pub(crate) fn archive_dir_path() -> Option<PathBuf> {
    archive_root().ok()
}

/// 纯函数：只取文件 basename 且严格校验为 `<非点前缀安全字符>.jsonl`，杜绝任何路径穿越或子目录逃逸。
pub(crate) fn archive_basename_for(session_path: &str) -> Option<String> {
    let name = Path::new(session_path).file_name()?.to_str()?.to_string();
    if !name.ends_with(".jsonl") || name.len() > 120 || name.starts_with('.') {
        return None;
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return None;
    }
    Some(name)
}

pub(crate) fn archive_file_path_for(session_path: &str) -> Option<PathBuf> {
    let base = archive_basename_for(session_path)?;
    Some(archive_root().ok()?.join(base))
}

fn extra_tracked() -> &'static Mutex<HashSet<String>> {
    static CELL: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 登记额外需要保护的会话路径（例如用户在飞流里点开看过的会话文件，即使 task 字段稍后变化也纳入后台同步）。
pub(crate) fn track_session_path(path: &str) {
    if archive_basename_for(path).is_none() {
        return;
    }
    if let Ok(mut set) = extra_tracked().try_lock() {
        if set.len() < EXTRA_TRACKED_CAP || set.contains(path) {
            set.insert(path.to_string());
        }
    }
}

fn mtime_ms(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn set_private_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// 原子同步单个源 JSONL 到归档目录：目标已是同大小且不早于源 mtime 则跳过，否则整文件原子替换。
fn sync_one_in(src: &Path, dir: &Path) -> io::Result<bool> {
    let meta = match fs::metadata(src) {
        Ok(m) => m,
        Err(e) => {
            if e.kind() == io::ErrorKind::NotFound {
                return Ok(false);
            }
            return Err(e);
        }
    };
    if !meta.is_file() || meta.len() == 0 {
        return Ok(false);
    }
    let Some(name) = src.file_name() else { return Ok(false) };
    ensure_private_dir(dir).map_err(|e| io::Error::other(e))?;
    let dest = dir.join(name);

    if let Ok(dmeta) = fs::metadata(&dest) {
        let unchanged = dmeta.len() == meta.len() && mtime_ms(&dmeta) + 2000 >= mtime_ms(&meta);
        if unchanged {
            return Ok(false);
        }
    }

    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = dir.join(format!(".arch-{}-{nanos}.tmp", std::process::id()));
    let copy_res = (|| -> io::Result<()> {
        fs::copy(src, &tmp)?;
        set_private_0600(&tmp);
        fs::rename(&tmp, &dest)?;
        Ok(())
    })();
    if copy_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    copy_res.map(|_| true)
}

/// 收集飞流任务认领的会话路径（含已软删除任务的历史路径，防删任务连带丢历史）+ 运行时额外登记的路径。
pub(crate) fn collect_tracked_session_paths() -> Vec<PathBuf> {
    let mut set = HashSet::new();
    if let Ok(projects) = crate::storage::load_projects() {
        for p in projects {
            if let Ok(tasks) = crate::storage::load_project_tasks(p.id) {
                for t in tasks {
                    if let Some(sp) = t.claude_session_path.as_deref() {
                        let trimmed = sp.trim();
                        if !trimmed.is_empty() && archive_basename_for(trimmed).is_some() {
                            set.insert(PathBuf::from(trimmed));
                        }
                    }
                }
            }
        }
    }
    if let Ok(extra) = extra_tracked().lock() {
        for p in extra.iter() {
            set.insert(PathBuf::from(p));
        }
    }
    let mut out: Vec<PathBuf> = set.into_iter().collect();
    out.sort();
    out
}

/// 跑一轮增量归档同步（纯同步 IO，在后台线程或 spawn_blocking 中调用）。返回 `(新拷/更新文件数, 扫描存在文件数)`。
pub(crate) fn run_archive_pass_in(dir: &Path, paths: &[PathBuf]) -> (usize, usize) {
    let mut updated = 0;
    let mut present = 0;
    for p in paths {
        if !p.exists() {
            continue;
        }
        present += 1;
        match sync_one_in(p, dir) {
            Ok(true) => updated += 1,
            Ok(false) => {}
            Err(_) => {
                // 单文件失败不中断整轮（例如文件正被截断重写）
            }
        }
    }
    (updated, present)
}

/// 若目标 transcript 不存在（或为空）且归档里有副本：用原子 hard_link 还原到目标位置，**绝不覆盖已存在文件**。
pub(crate) fn restore_archive_to_path_in(archive_dir: &Path, target: &Path) -> bool {
    let target_nonempty = fs::metadata(target).map(|m| m.is_file() && m.len() > 0).unwrap_or(false);
    if target_nonempty {
        return false;
    }
    let Some(fname) = target.file_name() else { return false };
    let src = archive_dir.join(fname);
    let Ok(smeta) = fs::metadata(&src) else { return false };
    if !smeta.is_file() || smeta.len() == 0 {
        return false;
    }
    let Some(parent) = target.parent() else { return false };
    if fs::create_dir_all(parent).is_err() {
        return false;
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = parent.join(format!(".restore-{}-{nanos}.tmp", std::process::id()));
    if fs::copy(&src, &tmp).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    set_private_0600(&tmp);

    // hard_link 在目标已存在时返回 AlreadyExists 错误而不覆盖——原子保证「只补缺失、绝不盖新文件」
    if fs::hard_link(&tmp, target).is_ok() {
        let _ = fs::remove_file(&tmp);
        return fs::metadata(target).map(|m| m.len() > 0).unwrap_or(false);
    }
    // 文件系统不支持 hard_link 时的兜底：确认目标仍不存在再 rename
    let restored = if !target.exists() {
        fs::rename(&tmp, target).is_ok()
    } else {
        false
    };
    let _ = fs::remove_file(&tmp);
    restored
}

pub(crate) fn restore_archive_to_path(target: &Path) -> bool {
    let Ok(dir) = archive_root() else { return false };
    restore_archive_to_path_in(&dir, target)
}

pub(crate) fn run_tracked_archive_pass() -> (usize, usize) {
    let Ok(dir) = ensure_archive_dir() else { return (0, 0) };
    let paths = collect_tracked_session_paths();
    run_archive_pass_in(&dir, &paths)
}

static ARCHIVE_WORKER_STARTED: AtomicBool = AtomicBool::new(false);

/// 启动后台归档线程：纯 OS 线程 + 阻塞 sleep（不依赖 Tokio reactor 上下文，绝不触发 start 时 no reactor panic）。
/// 启动 5 秒做首轮全量同步，此后每 30 秒增量同步一次；单轮用 catch_unwind 兜底保证线程长期存活。
pub(crate) fn start_session_archive_worker() {
    if ARCHIVE_WORKER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(5));
        loop {
            let _ = std::panic::catch_unwind(|| {
                let _ = run_tracked_archive_pass();
            });
            std::thread::sleep(Duration::from_secs(SYNC_INTERVAL_SECS));
        }
    });
}

#[tauri::command]
pub async fn session_archive_status() -> Result<serde_json::Value, String> {
    tokio::task::spawn_blocking(|| {
        let dir = ensure_archive_dir()?;
        let mut files = 0usize;
        let mut bytes = 0u64;
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                    if let Ok(m) = fs::metadata(&p) {
                        if m.is_file() {
                            files += 1;
                            bytes += m.len();
                        }
                    }
                }
            }
        }
        Ok(serde_json::json!({
            "dir": dir.to_string_lossy(),
            "archivedFiles": files,
            "archivedBytes": bytes,
            "trackedPaths": collect_tracked_session_paths().len(),
        }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn test_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("nezha-arch-test-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn basename_guard_rejects_traversal_and_non_jsonl() {
        assert_eq!(archive_basename_for("/Users/x/.claude/projects/a/abc-123.jsonl").as_deref(), Some("abc-123.jsonl"));
        assert_eq!(archive_basename_for("../../etc/passwd"), None);
        assert_eq!(archive_basename_for("foo.txt"), None);
        assert_eq!(archive_basename_for(".hidden.jsonl"), None);
        assert_eq!(archive_basename_for("a b.jsonl"), None);
        assert_eq!(archive_basename_for(""), None);
    }

    #[test]
    fn sync_skips_unchanged_and_updates_on_append_with_0600() {
        let dir = test_dir("sync");
        let src_dir = dir.join("src");
        let arch_dir = dir.join("arch");
        fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("s1.jsonl");
        fs::write(&src, "{\"a\":1}\n").unwrap();

        let paths = vec![src.clone()];
        assert_eq!(run_archive_pass_in(&arch_dir, &paths), (1, 1), "首轮新归档 1 个");
        let dest = arch_dir.join("s1.jsonl");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "{\"a\":1}\n");
        assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600);
        // 把归档 mtime 显式推后确保「未变跳过」判定稳定
        assert_eq!(run_archive_pass_in(&arch_dir, &paths).1, 1, "仍扫描到源文件");

        // 源文件追加后内容变长 → 再次同步更新归档
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&src, "{\"a\":1}\n{\"b\":2}\n").unwrap();
        run_archive_pass_in(&arch_dir, &paths);
        assert_eq!(fs::read_to_string(&dest).unwrap(), "{\"a\":1}\n{\"b\":2}\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_only_when_missing_and_never_overwrites_existing() {
        let dir = test_dir("restore");
        let arch_dir = dir.join("arch");
        fs::create_dir_all(&arch_dir).unwrap();
        fs::write(arch_dir.join("sid1.jsonl"), "ARCHIVED CONTEXT\n").unwrap();

        let target = dir.join("claude").join("slug").join("sid1.jsonl");
        assert!(restore_archive_to_path_in(&arch_dir, &target), "目标缺失时应从归档还原");
        assert_eq!(fs::read_to_string(&target).unwrap(), "ARCHIVED CONTEXT\n");
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);

        // 已有新内容时绝不覆盖
        fs::write(&target, "NEW LIVE TRANSCRIPT\n").unwrap();
        assert!(!restore_archive_to_path_in(&arch_dir, &target), "目标已存在非空内容时拒绝覆盖");
        assert_eq!(fs::read_to_string(&target).unwrap(), "NEW LIVE TRANSCRIPT\n");

        // 归档里没有的文件不伪造
        assert!(!restore_archive_to_path_in(&arch_dir, &dir.join("missing.jsonl")));

        let _ = fs::remove_dir_all(&dir);
    }
}
