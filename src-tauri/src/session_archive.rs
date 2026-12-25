//! 飞流独立会话归档（`~/.nezha/session-archive/`）——「按需价值筛选 + 手动钉住」双通道：
//! - Claude Code 默认按 `cleanupPeriodDays=30` 清理旧 JSONL；飞流只把**值得留的会话**存完整原始副本（0700 目录 / 0600 文件）；
//! - 价值评估**纯本地规则、零模型 token**（不另建 LLM 定时打分任务），会话冷却 30 分钟后评估，避免误杀成长中的研究；
//! - 安全不变量：①已归档/手动钉住的一旦入库不再自动降级；②判为琐碎清理冗余归档副本时**只在原文件健在时才删**（30 天内可反悔手动归档）；
//!   ③原文件已被 Claude 删掉的归档副本**永久保留绝不删**；④星标/手动钉住无条件永久归档；⑤评分随源文件明显增长自动重评升级。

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
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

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

    if fs::hard_link(&tmp, target).is_ok() {
        let _ = fs::remove_file(&tmp);
        return fs::metadata(target).map(|m| m.len() > 0).unwrap_or(false);
    }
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

// ── 本地价值评分（零 token、可解释） ──

pub(crate) struct ArchiveScoreDecision {
    pub score: i32,
    pub should_archive: bool,
    pub reason: String,
}

/// 纯函数：判断会话是否值得进永久归档。
/// 阈值 25；`pinned` / `starred` 无条件归档；明确纯消费琐事（≤2 轮、无文件改动、无研究词、正文 <2500 字）直接判跳过。
pub(crate) fn score_session_value(
    stats: &crate::session::SessionArchiveStats,
    starred: bool,
    pinned: bool,
) -> ArchiveScoreDecision {
    if pinned {
        return ArchiveScoreDecision { score: 100, should_archive: true, reason: "你手动钉住归档，永久保留".to_string() };
    }
    if starred {
        return ArchiveScoreDecision { score: 95, should_archive: true, reason: "星标收藏的任务，永久保留".to_string() };
    }

    let mut score: i32 = 0;
    let mut why: Vec<String> = Vec::new();

    match stats.user_turns {
        0 => score -= 15,
        1 => score -= 10,
        n if n >= 6 => {
            score += 30;
            why.push(format!("{n} 个提问轮次（深度多轮）"));
        }
        n if n >= 3 => {
            score += 18;
            why.push(format!("{n} 个提问轮次"));
        }
        _ => {}
    }

    if stats.total_text_chars >= 8000 {
        score += 25;
        why.push(format!("正文体量大（{} 字）", stats.total_text_chars));
    } else if stats.total_text_chars >= 3000 {
        score += 15;
        why.push(format!("正文充实（{} 字）", stats.total_text_chars));
    } else if stats.total_text_chars < 1000 {
        score -= 10;
    }

    if stats.research_keyword_hits >= 2 {
        score += 25;
        why.push("研究/方案/策略类主题".to_string());
    } else if stats.research_keyword_hits == 1 {
        score += 15;
        why.push("含研究/分析关键词".to_string());
    }

    if stats.longest_assistant_chars >= 1500 {
        score += 15;
        why.push("含长篇深度回复".to_string());
    }

    if stats.write_edit_calls >= 5 {
        score += 20;
        why.push(format!("多次写入成果（{} 次）", stats.write_edit_calls));
    } else if stats.write_edit_calls >= 1 {
        score += 10;
        why.push("有文件产出".to_string());
    }

    let is_trivial_chore = stats.user_turns <= 2
        && stats.write_edit_calls == 0
        && stats.research_keyword_hits == 0
        && stats.total_text_chars < 2500;
    if is_trivial_chore {
        score -= 40;
        return ArchiveScoreDecision {
            score,
            should_archive: false,
            reason: format!(
                "一次性查看/删文件/随口问答等轻量操作，不归档{}",
                if stats.first_user_excerpt.is_empty() { String::new() } else { format!("（首问：{}）", stats.first_user_excerpt.chars().take(20).collect::<String>()) }
            ),
        };
    }

    let should = score >= 25;
    let reason = if why.is_empty() {
        format!("综合评分 {score}，{}", if should { "达到归档线" } else { "价值有限暂不归档" })
    } else {
        format!("{}{}", if should { "归档：" } else { "暂不归档：" }, why.join("；"))
    };
    ArchiveScoreDecision { score, should_archive: should, reason }
}

// ── 归档索引（记录每个会话的归档决策与原因，存于归档目录 index.json，0600） ──

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveIndexEntry {
    pub decision: String, // "archived" | "skipped" | "pinned" | "pending"
    pub score: i32,
    pub reason: String,
    pub source_size: u64,
    pub updated_at_ms: i64,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveIndexFile {
    #[serde(default = "default_index_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: std::collections::BTreeMap<String, ArchiveIndexEntry>,
}

fn default_index_version() -> u32 {
    1
}

fn index_path(dir: &Path) -> PathBuf {
    dir.join("index.json")
}

fn load_index(dir: &Path) -> ArchiveIndexFile {
    crate::autonomy::store::read_json_from(&index_path(dir), ArchiveIndexFile { version: 1, entries: Default::default() })
}

fn save_index(dir: &Path, index: &mut ArchiveIndexFile) -> Result<(), String> {
    if index.entries.len() > 3000 {
        // 保留 pinned，其余按 updated_at_ms 最旧的淘汰
        let mut non_pinned: Vec<(String, i64)> = index
            .entries
            .iter()
            .filter(|(_, e)| e.decision != "pinned")
            .map(|(k, e)| (k.clone(), e.updated_at_ms))
            .collect();
        non_pinned.sort_by_key(|(_, ts)| *ts);
        let excess = index.entries.len() - 3000;
        for (k, _) in non_pinned.into_iter().take(excess) {
            index.entries.remove(&k);
        }
    }
    crate::autonomy::store::write_json_atomic(&index_path(dir), index)?;
    let p = index_path(dir);
    let _ = crate::autonomy::store::ensure_private_file(&p);
    Ok(())
}

fn upsert_entry(index: &mut ArchiveIndexFile, base: &str, decision: &str, score: i32, reason: &str, src_size: u64, ts: i64) {
    index.entries.insert(
        base.to_string(),
        ArchiveIndexEntry {
            decision: decision.to_string(),
            score,
            reason: reason.chars().take(200).collect(),
            source_size: src_size,
            updated_at_ms: ts,
        },
    );
}

/// 单趟智能归档扫描（纯同步 IO；测试可直接注入 temp 目录、伪造 now 与冷却时间）。
pub(crate) fn run_smart_archive_pass_in(
    dir: &Path,
    items: &[(PathBuf, bool)],
    now: i64,
    cooldown_ms: i64,
) -> (usize, usize, usize) {
    let _ = ensure_private_dir(dir);
    let mut index = load_index(dir);
    let mut copied_count = 0usize;
    let mut removed_redundant = 0usize;

    for (path, starred) in items {
        let Some(base) = archive_basename_for(&path.to_string_lossy()) else { continue };
        let arch_file = dir.join(&base);
        let src_meta = fs::metadata(path).ok().filter(|m| m.is_file() && m.len() > 0);
        let existing = index.entries.get(&base).cloned();

        // 1) 手动钉住 / 星标：无条件确保归档存在并保鲜
        let manual_pinned = existing.as_ref().map(|e| e.decision.as_str()) == Some("pinned");
        if manual_pinned || *starred {
            if src_meta.is_some() {
                if let Ok(true) = sync_one_in(path, dir) {
                    copied_count += 1;
                }
            }
            if arch_file.exists() || src_meta.is_some() {
                upsert_entry(
                    &mut index,
                    &base,
                    if manual_pinned { "pinned" } else { "archived" },
                    existing.as_ref().map(|e| e.score.max(95)).unwrap_or(95),
                    if manual_pinned { "手动钉住归档，永久保留" } else { "星标任务，永久保留" },
                    src_meta.as_ref().map(|m| m.len()).or_else(|| existing.as_ref().map(|e| e.source_size)).unwrap_or(0),
                    now,
                );
            }
            continue;
        }

        // 2) 源文件已不在（被 Claude 清掉）：只要归档里有副本就永久保留，绝不删！
        let Some(meta) = src_meta else {
            if arch_file.exists() {
                let prev_score = existing.as_ref().map(|e| e.score).unwrap_or(80);
                upsert_entry(&mut index, &base, "archived", prev_score, "原文件已被清理，归档副本永久保留", existing.as_ref().map(|e| e.source_size).unwrap_or(0), now);
            }
            continue;
        };
        let src_size = meta.len();
        let src_mtime = mtime_ms(&meta) as i64;
        let cooled = now.saturating_sub(src_mtime) >= cooldown_ms;

        match existing.as_ref().map(|e| e.decision.as_str()) {
            // 3) 已归档粘性保留：不再自动降级，只保鲜内容
            Some("archived") => {
                if let Ok(true) = sync_one_in(path, dir) {
                    copied_count += 1;
                }
                if let Some(mut e) = existing.clone() {
                    e.source_size = src_size;
                    e.updated_at_ms = now;
                    index.entries.insert(base.clone(), e);
                }
            }
            // 4) 已跳过：源文件有新增长且再次冷却后才重评（允许「随口一句后来变深度研究」自动升级）
            Some("skipped") => {
                let prev_size = existing.as_ref().map(|e| e.source_size).unwrap_or(0);
                if src_size > prev_size && cooled {
                    if let Some(stats) = crate::session::session_stats_for_archive(path) {
                        let d = score_session_value(&stats, false, false);
                        if d.should_archive {
                            if let Ok(true) = sync_one_in(path, dir) {
                                copied_count += 1;
                            }
                            upsert_entry(&mut index, &base, "archived", d.score, &format!("后续深入后重评升级：{}", d.reason), src_size, now);
                        } else {
                            upsert_entry(&mut index, &base, "skipped", d.score, &d.reason, src_size, now);
                        }
                    }
                }
            }
            // 5) 未评估/冷却中：冷却满阈值才本地评分
            _ => {
                if !cooled {
                    upsert_entry(&mut index, &base, "pending", 0, "会话冷却观察中（安静满 30 分钟后评估）", src_size, now);
                    continue;
                }
                if let Some(stats) = crate::session::session_stats_for_archive(path) {
                    let d = score_session_value(&stats, false, false);
                    if d.should_archive {
                        if let Ok(true) = sync_one_in(path, dir) {
                            copied_count += 1;
                        }
                        upsert_entry(&mut index, &base, "archived", d.score, &d.reason, src_size, now);
                    } else {
                        upsert_entry(&mut index, &base, "skipped", d.score, &d.reason, src_size, now);
                        // 安全删除冗余副本：删前再次确认源文件仍存在且非空！
                        let src_still_there = fs::metadata(path).map(|m| m.is_file() && m.len() > 0).unwrap_or(false);
                        if src_still_there && arch_file.exists() && fs::remove_file(&arch_file).is_ok() {
                            removed_redundant += 1;
                        }
                    }
                }
            }
        }
    }

    let _ = save_index(dir, &mut index);
    let kept = count_archived_files(dir);
    let _ = kept;
    (copied_count, index.entries.values().filter(|e| e.decision == "archived" || e.decision == "pinned").count(), removed_redundant)
}

fn count_archived_files(dir: &Path) -> usize {
    fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("jsonl"))
                .count()
        })
        .unwrap_or(0)
}

/// 手动钉住 / 取消钉住核心（同步执行，供 Tauri command 与测试共用）。
pub(crate) fn set_session_pin_in(dir: &Path, src: &Path, pinned: bool, now: i64) -> Result<serde_json::Value, String> {
    let base = archive_basename_for(&src.to_string_lossy()).ok_or_else(|| "非法会话文件路径".to_string())?;
    ensure_private_dir(dir)?;
    let mut index = load_index(dir);
    if pinned {
        let src_meta = fs::metadata(src).ok().filter(|m| m.is_file() && m.len() > 0);
        if src_meta.is_some() {
            sync_one_in(src, dir).map_err(|e| format!("归档拷贝失败：{e}"))?;
        }
        let has_copy = dir.join(&base).exists();
        if !has_copy && src_meta.is_none() {
            return Err("原文件与归档副本都不存在，无法归档".to_string());
        }
        upsert_entry(&mut index, &base, "pinned", 100, "手动钉住归档，永久保留", src_meta.map(|m| m.len()).unwrap_or(0), now);
        save_index(dir, &mut index)?;
        return Ok(serde_json::json!({ "pinned": true, "archived": true, "decision": "pinned", "score": 100, "reason": "已手动钉住，永久保留在飞流归档库" }));
    }

    // 取消手动钉住：立即按当前内容重评一次（不等待冷却）
    upsert_entry(&mut index, &base, "pending", 0, "", fs::metadata(src).map(|m| m.len()).unwrap_or(0), now);
    save_index(dir, &mut index)?;
    let items = vec![(src.to_path_buf(), false)];
    run_smart_archive_pass_in(dir, &items, now, 0);
    let info = read_archive_info_in(dir, &base);
    Ok(info)
}

fn read_archive_info_in(dir: &Path, base: &str) -> serde_json::Value {
    let index = load_index(dir);
    let e = index.entries.get(base);
    let arch_exists = dir.join(base).exists();
    serde_json::json!({
        "pinned": e.map(|x| x.decision.as_str()) == Some("pinned"),
        "archived": arch_exists,
        "decision": e.map(|x| x.decision.clone()).unwrap_or_else(|| "pending".to_string()),
        "score": e.map(|x| x.score).unwrap_or(0),
        "reason": e.map(|x| x.reason.clone()).unwrap_or_else(|| "待评估".to_string()),
    })
}

pub(crate) fn run_tracked_archive_pass() -> (usize, usize, usize) {
    let Ok(dir) = ensure_archive_dir() else { return (0, 0, 0) };
    let mut star_map: std::collections::BTreeMap<PathBuf, bool> = Default::default();
    if let Ok(projects) = crate::storage::load_projects() {
        for p in projects {
            if let Ok(tasks) = crate::storage::load_project_tasks(p.id) {
                for t in tasks {
                    if let Some(sp) = t.claude_session_path.as_deref() {
                        let s = sp.trim();
                        if !s.is_empty() && archive_basename_for(s).is_some() {
                            let pb = PathBuf::from(s);
                            let st = t.starred.unwrap_or(false);
                            star_map.entry(pb).and_modify(|prev| *prev = *prev || st).or_insert(st);
                        }
                    }
                }
            }
        }
    }
    if let Ok(extra) = extra_tracked().lock() {
        for s in extra.iter() {
            star_map.entry(PathBuf::from(s)).or_insert(false);
        }
    }
    let items: Vec<(PathBuf, bool)> = star_map.into_iter().collect();
    run_smart_archive_pass_in(&dir, &items, now_ms(), 30 * 60 * 1000)
}

static ARCHIVE_WORKER_STARTED: AtomicBool = AtomicBool::new(false);

/// 纯 OS 线程 + 阻塞 sleep（不依赖 Tokio reactor）；每 30 秒轻量本地扫描一次，价值打分只在冷却到时才执行（0 token）。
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
        let index = load_index(&dir);
        let mut archived_count = 0;
        let mut pinned_count = 0;
        let mut skipped_count = 0;
        let mut pending_count = 0;
        for e in index.entries.values() {
            match e.decision.as_str() {
                "archived" => archived_count += 1,
                "pinned" => pinned_count += 1,
                "skipped" => skipped_count += 1,
                _ => pending_count += 1,
            }
        }
        Ok(serde_json::json!({
            "dir": dir.to_string_lossy(),
            "archivedFiles": files,
            "archivedBytes": bytes,
            "smart": {
                "archivedCount": archived_count,
                "pinnedCount": pinned_count,
                "skippedCount": skipped_count,
                "pendingCount": pending_count,
            }
        }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn session_archive_set_pin(session_path: String, pinned: bool) -> Result<serde_json::Value, String> {
    tokio::task::spawn_blocking(move || {
        let dir = ensure_archive_dir()?;
        set_session_pin_in(&dir, Path::new(&session_path), pinned, now_ms())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn session_archive_get_info(session_path: String) -> Result<serde_json::Value, String> {
    tokio::task::spawn_blocking(move || {
        let dir = ensure_archive_dir()?;
        let base = archive_basename_for(&session_path).ok_or_else(|| "非法会话文件路径".to_string())?;
        Ok(read_archive_info_in(&dir, &base))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use crate::session::SessionArchiveStats;

    fn test_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("nezha-arch-test-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn stats(user_turns: usize, chars: usize, hits: usize, longest: usize, writes: usize) -> SessionArchiveStats {
        SessionArchiveStats {
            user_turns,
            total_text_chars: chars,
            longest_assistant_chars: longest,
            write_edit_calls: writes,
            research_keyword_hits: hits,
            first_user_excerpt: String::new(),
        }
    }

    fn file_mtime_of(p: &Path) -> i64 {
        mtime_ms(&fs::metadata(p).unwrap()) as i64
    }

    fn write_session_jsonl(path: &Path, turns: &[(&str, &str)]) {
        let mut out = String::new();
        for (role, text) in turns {
            let line = serde_json::json!({
                "type": role,
                "message": { "role": role, "content": [{ "type": "text", "text": text }] }
            });
            out.push_str(&line.to_string());
            out.push('\n');
        }
        fs::write(path, out).unwrap();
    }

    #[test]
    fn basename_guard_rejects_traversal_and_non_jsonl() {
        assert_eq!(archive_basename_for("/Users/x/.claude/projects/a/abc-123.jsonl").as_deref(), Some("abc-123.jsonl"));
        assert_eq!(archive_basename_for("../../etc/passwd"), None);
        assert_eq!(archive_basename_for("foo.txt"), None);
        assert_eq!(archive_basename_for(".hidden.jsonl"), None);
        assert_eq!(archive_basename_for("a b.jsonl"), None);
    }

    #[test]
    fn value_scorer_skips_chores_keeps_research_and_respects_starred_pinned() {
        // 删个文件：1 轮、100 字、无成果无研究词 → 跳过
        let d1 = score_session_value(&stats(1, 120, 0, 80, 0), false, false);
        assert!(!d1.should_archive && d1.score < 25);

        // 随口问一句：2 轮、600 字、无成果 → 跳过
        let d2 = score_session_value(&stats(2, 600, 0, 500, 0), false, false);
        assert!(!d2.should_archive);

        // 一句话重要调研委托：1 轮但研究词 2 个、长回复 2500 字 → 归档
        let d3 = score_session_value(&stats(1, 1800, 2, 2500, 0), false, false);
        assert!(d3.should_archive, "单轮高质量调研委托也应保留: {:?}", d3.reason);

        // 多轮深度策略研究 → 归档
        let d4 = score_session_value(&stats(7, 12000, 3, 3000, 4), false, false);
        assert!(d4.should_archive && d4.score >= 50);

        // 星标与手动钉住无条件保留
        assert!(score_session_value(&stats(1, 50, 0, 20, 0), true, false).should_archive);
        assert!(score_session_value(&stats(1, 50, 0, 20, 0), false, true).should_archive);
    }

    #[test]
    fn smart_pass_skips_trivial_cleans_redundant_safely_and_never_deletes_archived_when_source_gone() {
        let dir = test_dir("smart-pass");
        let src_dir = dir.join("src");
        let arch_dir = dir.join("arch");
        fs::create_dir_all(&src_dir).unwrap();

        // 1) 琐碎会话原文件
        let trivial_src = src_dir.join("trivial.jsonl");
        write_session_jsonl(&trivial_src, &[("user", "删掉 /tmp/a"), ("assistant", "已删")]);

        // 预置一个「之前误拷进归档」的副本，原文件还在 → 应被安全移除，原文件绝不动
        fs::create_dir_all(&arch_dir).unwrap();
        fs::write(arch_dir.join("trivial.jsonl"), fs::read(&trivial_src).unwrap()).unwrap();

        // 2) 重要研究会话原文件（多轮 + 关键词）
        let good_src = src_dir.join("good.jsonl");
        write_session_jsonl(&good_src, &[
            ("user", "帮我调研聚宽 ETF 期权接口与策略评估方案"),
            ("assistant", &"详细研究分析内容。".repeat(400)),
            ("user", "对比可行性并给出回测设计"),
            ("assistant", &"方案对比与回测设计细节。".repeat(400)),
            ("user", "补充因子原理与风险复盘"),
            ("assistant", &"因子归因与风险复盘。".repeat(300)),
        ]);

        // 强制立即评估（cooldown = 0，now 基于真实文件 mtime）
        let t0 = file_mtime_of(&trivial_src).max(file_mtime_of(&good_src)) + 10_000;
        run_smart_archive_pass_in(&arch_dir, &[(trivial_src.clone(), false), (good_src.clone(), false)], t0, 0);

        assert!(!arch_dir.join("trivial.jsonl").exists(), "琐碎副本在原文件健在时被清理");
        assert!(trivial_src.exists(), "原琐碎源文件绝不被删除！");
        assert!(arch_dir.join("good.jsonl").exists(), "重要研究会话被归档");

        // 粘性：把 good 源改短，已归档的不会自动降级删除
        write_session_jsonl(&good_src, &[("user", "好"), ("assistant", "嗯")]);
        run_smart_archive_pass_in(&arch_dir, &[(good_src.clone(), false)], t0 + 20_000, 0);
        assert!(arch_dir.join("good.jsonl").exists(), "已归档会话粘性保留不自动降级");

        // 关键安全不变量：删掉 good 原文件（模拟被 Claude 清理）后再跑 → 归档副本永远不被删
        fs::remove_file(&good_src).unwrap();
        run_smart_archive_pass_in(&arch_dir, &[(good_src.clone(), false), (trivial_src.clone(), false)], t0 + 40_000, 0);
        assert!(arch_dir.join("good.jsonl").exists(), "原文件已不在时归档副本永久保留绝不删");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skipped_session_can_upgrade_later_when_it_grows_into_research() {
        let dir = test_dir("upgrade");
        let src_dir = dir.join("src");
        let arch_dir = dir.join("arch");
        fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("grow.jsonl");

        // 起初只问一句「现在几点」→ 琐碎跳过
        write_session_jsonl(&src, &[("user", "在吗"), ("assistant", "在的，请说。")]);
        let t_init = file_mtime_of(&src) + 10_000;
        run_smart_archive_pass_in(&arch_dir, &[(src.clone(), false)], t_init, 0);
        assert!(!arch_dir.join("grow.jsonl").exists(), "起初琐碎会话先不归档");

        // 两天后用户回来深入聊了 6 轮策略研究，且过了冷却期
        write_session_jsonl(&src, &[
            ("user", "接着上次聊聊策略评估方案"), ("assistant", &"方案分析。".repeat(300)),
            ("user", "回测框架怎么设计"), ("assistant", &"设计细节。".repeat(300)),
            ("user", "因子暴露如何评估"), ("assistant", &"因子评估。".repeat(300)),
            ("user", "风险原理再讲讲"), ("assistant", &"风险原理。".repeat(300)),
            ("user", "对比两种架构可行性"), ("assistant", &"对比结果。".repeat(300)),
            ("user", "给个复盘总结"), ("assistant", &"复盘结论。".repeat(300)),
        ]);
        // 新内容写入但刚写完（未冷却）→ 仍保持 skipped 暂不重评
        let t_new = file_mtime_of(&src);
        run_smart_archive_pass_in(&arch_dir, &[(src.clone(), false)], t_new + 1000, 1_800_000);
        assert!(!arch_dir.join("grow.jsonl").exists(), "刚写完还没冷却完暂不评");

        // 冷却期满后 → 重评升级为归档！
        run_smart_archive_pass_in(&arch_dir, &[(src.clone(), false)], t_new + 1_900_000, 1_800_000);
        assert!(arch_dir.join("grow.jsonl").exists(), "后续成长为深度研究会话后自动重评归档");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_pin_immediate_archives_and_cancel_repins_re_evaluates() {
        let dir = test_dir("pin");
        let src_dir = dir.join("src");
        let arch_dir = dir.join("arch");
        fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("pinme.jsonl");
        write_session_jsonl(&src, &[("user", "删文件"), ("assistant", "好的")]);

        let info = set_session_pin_in(&arch_dir, &src, true, 100).unwrap();
        assert_eq!(info["pinned"], true);
        assert!(arch_dir.join("pinme.jsonl").exists(), "手动钉住立即归档不评琐碎");

        // 取消钉住 → 立即重评判琐碎 → 原文件健在时移除冗余副本
        let info2 = set_session_pin_in(&arch_dir, &src, false, file_mtime_of(&src) + 1000).unwrap();
        assert_eq!(info2["pinned"], false);
        assert!(!arch_dir.join("pinme.jsonl").exists(), "取消钉住重评后清理冗余归档副本");
        assert!(src.exists(), "源文件完好无损");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_only_when_missing_and_never_overwrites_existing() {
        let dir = test_dir("restore");
        let arch_dir = dir.join("arch");
        fs::create_dir_all(&arch_dir).unwrap();
        fs::write(arch_dir.join("sid1.jsonl"), "ARCHIVED CONTEXT\n").unwrap();

        let target = dir.join("claude").join("slug").join("sid1.jsonl");
        assert!(restore_archive_to_path_in(&arch_dir, &target));
        assert_eq!(fs::read_to_string(&target).unwrap(), "ARCHIVED CONTEXT\n");
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);

        fs::write(&target, "NEW LIVE TRANSCRIPT\n").unwrap();
        assert!(!restore_archive_to_path_in(&arch_dir, &target), "目标已存在非空内容时拒绝覆盖");
        assert_eq!(fs::read_to_string(&target).unwrap(), "NEW LIVE TRANSCRIPT\n");

        let _ = fs::remove_dir_all(&dir);
    }
}
