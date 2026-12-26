use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use tauri::{AppHandle, Emitter, Manager};

use crate::TaskManager;

#[derive(Clone)]
pub(crate) struct ClaudeSessionInfo {
    pub(crate) session_id: String,
    pub(crate) session_path: String,
    /// true 表示 lazy attach 预先注入的占位条目（jsonl 还未落盘），
    /// `is_task_active` 和 `finalize_task_exit::had_agent_session` 都应跳过它。
    pub(crate) is_placeholder: bool,
}

// ── 公共辅助函数 ──────────────────────────────────────────────────────────────

pub(crate) fn emit_task_status(app: &AppHandle, task_id: &str, status: &str) {
    let _ = app.emit(
        "task-status",
        serde_json::json!({ "task_id": task_id, "status": status }),
    );
}

fn emit_active_task_status(app: &AppHandle, task_id: &str, status: &str) {
    if is_task_active(app, task_id) {
        emit_task_status(app, task_id, status);
    }
}

pub(crate) fn is_task_active(app: &AppHandle, task_id: &str) -> bool {
    let tm = app.state::<TaskManager>();
    if tm.child_handles.lock().contains_key(task_id) {
        return true;
    }

    let has_claude_session = tm
        .claude_sessions
        .lock()
        .get(task_id)
        .map(|info| {
            !info.session_id.is_empty() && !info.session_path.is_empty() && !info.is_placeholder
        })
        .unwrap_or(false);

    has_claude_session
}

fn claim_session_path(app: &AppHandle, path: &str) -> bool {
    let tm = app.state::<TaskManager>();
    let mut claimed = tm.claimed_session_paths.lock();
    if claimed.contains(path) {
        return false;
    }
    claimed.insert(path.to_string());
    true
}

fn read_session_lines_since(
    session_path: &Path,
    offset: &mut u64,
    partial: &mut String,
) -> Result<Vec<String>, std::io::Error> {
    let mut file = File::open(session_path)?;
    file.seek(SeekFrom::Start(*offset))?;

    let mut chunk = String::new();
    file.read_to_string(&mut chunk)?;
    *offset += chunk.as_bytes().len() as u64;

    if chunk.is_empty() {
        return Ok(Vec::new());
    }

    partial.push_str(&chunk);
    let complete_len = if partial.ends_with('\n') {
        partial.len()
    } else {
        partial.rfind('\n').map(|idx| idx + 1).unwrap_or(0)
    };

    if complete_len == 0 {
        return Ok(Vec::new());
    }

    let completed = partial[..complete_len].to_string();
    let remaining = partial[complete_len..].to_string();
    *partial = remaining;

    Ok(completed.lines().map(|line| line.to_string()).collect())
}

// ── Claude Code 会话监视器 ────────────────────────────────────────────────────

pub(crate) fn claude_sessions_dir_for_project(project_path: &str) -> Option<PathBuf> {
    let home = crate::platform::home_dir()?;
    let encoded: String = project_path
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    Some(home.join(".claude").join("projects").join(encoded))
}

/// 会话文件大小；不存在或读不到返回 0。前端用它判断「这个会话从没写过内容」——
/// fork 完啥也没干时 Claude 不会建 transcript，此时 --resume 必然失败。
#[tauri::command]
pub fn session_file_size(path: String) -> u64 {
    std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
}

/// 提取该会话写入/编辑过的文件绝对路径（去重、最近修改排最前；排除 Read/Bash 等非写入工具与失败调用）。
/// 用于切到「文件」面板时自动定位当前会话改动的文件夹与文件。
/// 单独走流式解析而不复用 extract_task_facts：后者只保留前 500 条工具调用且把路径截断到 300 字符，
/// 长会话后半程的改动会漏掉。读取放到阻塞线程池，避免大 JSONL 卡住 UI 主线程。
#[tauri::command]
pub async fn session_modified_files(
    session_path: String,
    session_cwd: Option<String>,
    project_path: String,
) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<Vec<String>, String> {
        let cwd = session_cwd.unwrap_or_default();
        let cwd_trimmed = cwd.trim();
        let canon = if cwd_trimmed.is_empty() {
            validate_session_path(&session_path, &project_path)?
        } else {
            validate_session_path(&session_path, cwd_trimmed)
                .or_else(|_| validate_session_path(&session_path, &project_path))?
        };
        let file = File::open(&canon).map_err(|e| format!("open session jsonl: {e}"))?;
        Ok(extract_session_modified_paths_from_reader(BufReader::new(file), 60))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn is_file_write_tool_name(lname: &str) -> bool {
    matches!(
        lname,
        "write" | "edit" | "multiedit" | "notebookedit" | "notebook_edit"
    )
}

pub(crate) fn extract_session_modified_paths_from_reader<R: BufRead>(
    reader: R,
    limit: usize,
) -> Vec<String> {
    use std::collections::{HashMap, HashSet};

    // (tool_use_id, abs_path, is_error)；按 JSONL 出现顺序记录，不设置条数上限
    let mut calls: Vec<(String, String, bool)> = Vec::new();
    let mut call_index_by_id: HashMap<String, usize> = HashMap::new();

    for line_res in reader.lines() {
        let Ok(line) = line_res else { break };
        if line.trim().is_empty() || line.len() > 4_000_000 {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let Some(blocks) = value
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for block in blocks {
            match block.get("type").and_then(serde_json::Value::as_str) {
                Some("tool_use") => {
                    let Some(name) = block.get("name").and_then(serde_json::Value::as_str) else {
                        continue;
                    };
                    if !is_file_write_tool_name(&name.to_ascii_lowercase()) {
                        continue;
                    }
                    let input = block.get("input");
                    let raw_path = ["file_path", "notebook_path", "path"]
                        .iter()
                        .find_map(|key| {
                            input
                                .and_then(|i| i.get(key))
                                .and_then(serde_json::Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                        .unwrap_or("");
                    if !raw_path.starts_with('/') {
                        continue;
                    }
                    // 合并连续斜杠并去掉尾部斜杠（根目录 "/" 除外）
                    let mut normalized = String::with_capacity(raw_path.len());
                    for ch in raw_path.chars() {
                        if ch == '/' && normalized.ends_with('/') {
                            continue;
                        }
                        normalized.push(ch);
                    }
                    if normalized.len() > 1 {
                        while normalized.ends_with('/') {
                            normalized.pop();
                        }
                    }
                    let id = block
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let idx = calls.len();
                    calls.push((id.clone(), normalized, false));
                    if !id.is_empty() {
                        call_index_by_id.entry(id).or_insert(idx);
                    }
                }
                Some("tool_result") => {
                    if block.get("is_error").and_then(serde_json::Value::as_bool) != Some(true) {
                        continue;
                    }
                    let Some(tid) = block
                        .get("tool_use_id")
                        .and_then(serde_json::Value::as_str)
                    else {
                        continue;
                    };
                    if let Some(&idx) = call_index_by_id.get(tid) {
                        if let Some(entry) = calls.get_mut(idx) {
                            entry.2 = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if limit == 0 {
        return Vec::new();
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for (_, path, failed) in calls.into_iter().rev() {
        if failed || !seen.insert(path.clone()) {
            continue;
        }
        out.push(path);
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// 本机 Claude Code 自己产生的一条会话记录（不属于 Nezha 的任何任务）。
#[derive(serde::Serialize)]
pub struct LocalClaudeSession {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    #[serde(rename = "sessionPath")]
    pub session_path: String,
    /// 首条用户消息，列表里用它当识别文本。
    pub preview: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
}

/// 读会话文件开头若干行取第一条用户消息当预览。会话可能几百 MB，列表不解析全文。
fn local_session_preview(path: &Path) -> String {
    let Ok(file) = File::open(path) else {
        return String::new();
    };
    for line in BufReader::new(file).lines().take(400) {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if value.get("type").and_then(|v| v.as_str()) != Some("user") {
            continue;
        }
        let parts = claude_user_content(value.get("message").and_then(|m| m.get("content")));
        let text = parts
            .iter()
            .filter_map(|part| match part {
                SessionContent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        // 同一套判断：管道文本跳过；用户自己的粘贴内容剥掉外层标签后再做预览。
        if is_plumbing_user_text(&text) {
            continue;
        }
        let text = unwrap_pasted_content(&text);
        let text = text.trim();
        if text.is_empty() || text.starts_with('<') {
            continue;
        }
        return truncate_summary_chars(text, 120);
    }
    String::new()
}

/// 列出该目录下本机 Claude Code 自己产生的会话（`~/.claude/projects/<encoded>/*.jsonl`）。
/// 已被 Nezha 接管的会话由前端从 `exclude_session_ids` 传进来排除——「nezha 记录」
/// 与「本地记录」两者分开，同一条会话不会既当任务又当本地会话出现两次。
#[tauri::command]
pub async fn list_local_claude_sessions(
    project_path: String,
    exclude_session_ids: Vec<String>,
) -> Result<Vec<LocalClaudeSession>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(dir) = claude_sessions_dir_for_project(&project_path) else {
            return Vec::new();
        };
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let excluded: HashSet<&str> = exclude_session_ids.iter().map(String::as_str).collect();
        let mut sessions: Vec<LocalClaudeSession> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(session_id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned)
            else {
                continue;
            };
            // 只认 Claude 的 `<uuid>.jsonl`，索引之类的文件跳过。
            if !is_uuid_like(&session_id) || excluded.contains(session_id.as_str()) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let updated_at = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            sessions.push(LocalClaudeSession {
                preview: local_session_preview(&path),
                session_path: path.to_string_lossy().into_owned(),
                session_id,
                updated_at,
                size_bytes: metadata.len(),
            });
        }
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        sessions
    })
    .await
    .map_err(|e| e.to_string())
}

fn watch_claude_session(app: AppHandle, task_id: String, session_path: PathBuf) {
    use notify::{RecursiveMode, Watcher};

    let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher_opt = notify::RecommendedWatcher::new(tx, notify::Config::default())
        .ok()
        .and_then(|mut w| {
            w.watch(&session_path, RecursiveMode::NonRecursive).ok()?;
            Some(w)
        });

    let mut offset = 0u64;
    let mut partial = String::new();
    let mut waiting_for_user = false;

    while is_task_active(&app, &task_id) {
        if let Ok(lines) = read_session_lines_since(&session_path, &mut offset, &mut partial) {
            for line in lines {
                process_claude_session_line(&app, &task_id, &line, &mut waiting_for_user);
            }
        }

        if watcher_opt.is_some() {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => watcher_opt = None,
            }
        } else {
            thread::sleep(Duration::from_millis(400));
        }
    }
}

fn process_claude_session_line(
    app: &AppHandle,
    task_id: &str,
    line: &str,
    waiting_for_user: &mut bool,
) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };

    match value.get("type").and_then(serde_json::Value::as_str) {
        Some("assistant") => {
            // stop_reason == "tool_use" 是 Claude 暂停等待用户批准或拒绝工具调用的明确信号
            let stop_reason = value
                .get("message")
                .and_then(|m| m.get("stop_reason"))
                .and_then(serde_json::Value::as_str);

            if stop_reason == Some("tool_use") && !*waiting_for_user {
                *waiting_for_user = true;
                emit_active_task_status(app, task_id, "input_required");
            }
        }
        Some("user") => {
            // tool_result 条目表示用户已执行操作（批准或拒绝）
            let has_tool_result = value
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(serde_json::Value::as_array)
                .map(|content| {
                    content.iter().any(|item| {
                        item.get("type").and_then(serde_json::Value::as_str) == Some("tool_result")
                    })
                })
                .unwrap_or(false);

            if has_tool_result && *waiting_for_user {
                *waiting_for_user = false;
                emit_active_task_status(app, task_id, "running");
            }
        }
        _ => {}
    }
}

// ── Session messages (for conversation view) ──────────────────────────────────

#[derive(serde::Serialize, Clone)]
pub(crate) struct SessionMessage {
    role: String,
    content: Vec<SessionContent>,
}

#[derive(serde::Serialize, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum SessionContent {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: String,
    },
    Thinking {
        thinking: String,
    },
}

/// 解析会话正文（回放与全文搜索共用同一条路径 —— 搜索里能命中的，就是回放里能看到的）。
///
/// 吃行迭代器而不是 `&str`：长会话文件能有几百 MB，`read_to_string` 一次性进内存会直接把
/// 进程顶爆；调用方用 BufReader 逐行喂进来。
fn parse_session_messages<I, S>(lines: I) -> Vec<SessionMessage>
where
    I: Iterator<Item = S>,
    S: AsRef<str>,
{
    let mut non_empty = lines.filter(|l| !l.as_ref().trim().is_empty());
    let head: Vec<S> = non_empty.by_ref().take(10).collect();
    let all = head.into_iter().chain(non_empty);
    let mut messages = parse_claude_session(all);

    // 回放只呈现「双方的对话」：工具调用与思考块在解析出口就丢掉——它们往往占会话文件的
    // 绝大部分（一次 bash 的 stdout 就能顶几十条消息），前端不渲染却要照样跨 IPC 传一遍。
    messages.retain_mut(|message| {
        message.content.retain(|part| match part {
            SessionContent::Text { text } => !text.trim().is_empty(),
            _ => false,
        });
        !message.content.is_empty()
    });

    messages
}

#[tauri::command]
pub async fn read_session_messages(session_path: String) -> Result<Vec<SessionMessage>, String> {
    // 读文件 + 解析是阻塞活，别压在异步运行时上（保留原返回签名供内部各处调用）
    tokio::task::spawn_blocking(move || read_session_replay_sync(&session_path).map(|(m, _)| m))
        .await
        .map_err(|e| format!("read_session_messages panicked: {e}"))?
}

pub(crate) struct SessionArchiveStats {
    pub user_turns: usize,
    pub total_text_chars: usize,
    pub longest_assistant_chars: usize,
    pub write_edit_calls: usize,
    pub research_keyword_hits: usize,
    pub first_user_excerpt: String,
}

/// 供归档价值评估：用底层 `parse_claude_session` 一次解析（已排除 tool_result 与 isMeta，只算真人发言），
/// 统计真实提问轮次、纯文本体量、最长回复、写文件次数与研究类关键词命中数（纯本地、0 token）。
pub(crate) fn session_stats_for_archive(path: &Path) -> Option<SessionArchiveStats> {
    let file = File::open(path).ok()?;
    let lines = BufReader::new(file).lines().map_while(Result::ok);
    let msgs = parse_claude_session(lines);
    let keywords = [
        "调研", "研究", "评估", "方案", "设计", "架构", "策略", "回测", "因子", "原理", "复盘", "可行性",
        "实验", "对比", "优化方案", "深度", "根因", "排障", "算法", "机制", "为什么",
        "research", "evaluate", "architecture", "design", "backtest", "analysis",
    ];
    let mut hit_set = std::collections::HashSet::new();
    let mut user_turns = 0usize;
    let mut total_text_chars = 0usize;
    let mut longest_assistant_chars = 0usize;
    let mut write_edit_calls = 0usize;
    let mut first_user_excerpt = String::new();

    for m in &msgs {
        if m.role == "user" {
            let mut turn_text = String::new();
            for part in &m.content {
                if let SessionContent::Text { text } = part {
                    if !text.trim().is_empty() {
                        let tx = text.trim();
                        if !(tx.starts_with("<command-name>") || tx.starts_with("<local-command-stdout>") || tx.starts_with("<local-command-caveat>")) {
                            total_text_chars += tx.chars().count();
                            turn_text.push_str(tx);
                        }
                        if first_user_excerpt.is_empty() {
                            first_user_excerpt = text.trim().chars().take(120).collect();
                        }
                    }
                }
            }
            let trimmed_turn = turn_text.trim();
            let is_slash_wrapper = trimmed_turn.starts_with("<command-name>")
                || trimmed_turn.starts_with("<local-command-stdout>")
                || trimmed_turn.starts_with("<local-command-caveat>");
            if !trimmed_turn.is_empty() && !is_slash_wrapper {
                user_turns += 1;
                let lower = turn_text.to_lowercase();
                for kw in &keywords {
                    if lower.contains(&kw.to_lowercase()) {
                        hit_set.insert(*kw);
                    }
                }
            }
        } else {
            for part in &m.content {
                match part {
                    SessionContent::Text { text } => {
                        let chars = text.trim().chars().count();
                        total_text_chars += chars;
                        if chars > longest_assistant_chars {
                            longest_assistant_chars = chars;
                        }
                    }
                    SessionContent::ToolUse { name, .. } => {
                        if matches!(name.as_str(), "Write" | "Edit" | "MultiEdit" | "NotebookEdit") {
                            write_edit_calls += 1;
                        }
                    }
                    SessionContent::Thinking { .. } => {}
                }
            }
        }
    }
    if msgs.is_empty() {
        return None;
    }
    Some(SessionArchiveStats {
        user_turns,
        total_text_chars,
        longest_assistant_chars,
        write_edit_calls,
        research_keyword_hits: hit_set.len(),
        first_user_excerpt,
    })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionReplayOut {
    pub messages: Vec<SessionMessage>,
    /// live（原 JSONL 在） / archive（飞流独立归档副本兜底） / screen（屏幕快照抢救还原）
    pub source: String,
}

#[tauri::command]
pub async fn read_session_replay(session_path: String) -> Result<SessionReplayOut, String> {
    tokio::task::spawn_blocking(move || {
        let (messages, source) = read_session_replay_sync(&session_path)?;
        Ok(SessionReplayOut { messages, source: source.to_string() })
    })
    .await
    .map_err(|e| format!("read_session_replay panicked: {e}"))?
}

/// 三级回放兜底：原 JSONL → 飞流归档副本 `~/.nezha/session-archive/` → 本地屏幕快照清洗还原。
pub(crate) fn read_session_replay_sync(session_path: &str) -> Result<(Vec<SessionMessage>, &'static str), String> {
    crate::session_archive::track_session_path(session_path);
    if let Some((p, source)) = resolve_replay_file_path(session_path) {
        let file = File::open(&p).map_err(|e| e.to_string())?;
        let lines = BufReader::new(file).lines().map_while(Result::ok);
        return Ok((parse_session_messages(lines), source));
    }
    let raw = read_screen_snapshot_for_session(session_path).ok_or_else(|| {
        "会话记录已被 Claude 30 天保留期清理，且本地暂无飞流归档副本与屏幕快照".to_string()
    })?;
    let msgs = screen_snapshot_to_messages(&raw);
    if msgs.is_empty() {
        return Err("原会话文件已被清理，屏幕快照中未提取到可读正文".to_string());
    }
    Ok((msgs, "screen"))
}

fn resolve_replay_file_path(session_path: &str) -> Option<(PathBuf, &'static str)> {
    let p = Path::new(session_path);
    if p.is_file() && fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false) {
        return Some((p.to_path_buf(), "live"));
    }
    if let Some(arch) = crate::session_archive::archive_file_path_for(session_path) {
        if arch.is_file() && fs::metadata(&arch).map(|m| m.len() > 0).unwrap_or(false) {
            return Some((arch, "archive"));
        }
    }
    None
}

fn read_screen_snapshot_for_session(session_path: &str) -> Option<String> {
    let target_base = Path::new(session_path).file_name()?.to_str()?.to_string();
    let mut best: Option<(String, String, bool)> = None;
    for proj in crate::storage::load_projects().ok()? {
        if let Ok(tasks) = crate::storage::load_project_tasks(proj.id) {
            for t in tasks {
                let Some(sp) = t.claude_session_path.as_deref() else { continue };
                if Path::new(sp).file_name().and_then(|s| s.to_str()) != Some(target_base.as_str()) {
                    continue;
                }
                let exact = sp == session_path;
                if best.as_ref().map(|(_, _, e)| !*e && exact).unwrap_or(true) {
                    best = Some((t.project_id.clone(), t.id.clone(), exact));
                }
            }
        }
    }
    let (pid, tid, _) = best?;
    crate::autonomy::store::validate_id_component(&pid).ok()?;
    crate::autonomy::store::validate_id_component(&tid).ok()?;
    let home = crate::platform::home_dir()?;
    let p = home
        .join(".nezha")
        .join("projects")
        .join(pid)
        .join("screens")
        .join(format!("{tid}.txt"));
    fs::read_to_string(p).ok().filter(|s| s.trim().len() >= 20)
}

/// 纯函数：去掉 ANSI 控制序列但保留换行（`\r` 转为换行），供屏幕快照清洗使用。
fn strip_ansi_keep_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek().copied() == Some('\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if ch == '\r' {
            out.push('\n');
            continue;
        }
        if ch.is_control() && ch != '\n' && ch != '\t' {
            continue;
        }
        out.push(ch);
    }
    out
}

fn is_border_or_chrome_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    let chars: Vec<char> = t.chars().collect();
    if chars.len() >= 6 && chars.iter().all(|c| matches!(c, '─' | '━' | '-' | '—' | '═' | '│' | '|' | ' ' | '┌' | '┐' | '└' | '┘')) {
        return true;
    }
    let lower = t.to_lowercase();
    if lower.contains("manual mode on")
        || lower.contains("for shortcuts")
        || lower.contains("esc to interrupt")
        || lower.contains("esc to cancel")
        || lower.contains("ctrl+o to expand")
        || lower.contains("dynamic workflows let claude")
        || lower.contains("ultracode")
        || lower.starts_with("tip:")
        || t.starts_with("⏸")
        || (lower.contains("tokens") && lower.contains("…"))
        || (lower.contains("worked for") && lower.contains("done"))
    {
        return true;
    }
    // Claude 转圈 spinner 帧（如 `✶ Clauding…` / `✢ thinking…` 等短行）
    if t.chars().count() < 60 && lower.contains("…") && (lower.contains("thinking") || lower.contains("claud") || lower.contains("ing")) {
        let first = chars.first().copied().unwrap_or(' ');
        if !first.is_alphanumeric() {
            return true;
        }
    }
    false
}

/// 纯函数：把终端屏幕快照清洗成可阅读的对话段落消息（尽力还原正文，前端明确标注快照来源非逐字原文）。
pub(crate) fn screen_snapshot_to_messages(raw: &str) -> Vec<SessionMessage> {
    let clean = strip_ansi_keep_lines(raw);
    let mut paras: Vec<(String, String)> = Vec::new(); // (role, text)
    let mut cur_lines: Vec<String> = Vec::new();

    let flush = |buf: &mut Vec<String>, out: &mut Vec<(String, String)>| {
        if buf.is_empty() {
            return;
        }
        let first = buf[0].trim_start();
        let is_user = first.starts_with('❯');
        let mut joined: Vec<String> = Vec::new();
        for (idx, l) in buf.iter().enumerate() {
            let mut s = l.trim().to_string();
            if idx == 0 && is_user {
                s = s.trim_start_matches('❯').trim().to_string();
            } else if idx == 0 && s.starts_with('⏺') {
                s = s.trim_start_matches('⏺').trim().to_string();
            }
            if !s.is_empty() {
                joined.push(s);
            }
        }
        let text = joined.join("\n").trim().to_string();
        if text.chars().count() >= 2 {
            out.push((if is_user { "user".to_string() } else { "assistant".to_string() }, text));
        }
        buf.clear();
    };

    for line in clean.lines() {
        if line.trim().is_empty() {
            flush(&mut cur_lines, &mut paras);
            continue;
        }
        if is_border_or_chrome_line(line) {
            flush(&mut cur_lines, &mut paras);
            continue;
        }
        let trimmed = line.trim().to_string();
        // 相邻完全相同的重绘行去重
        if cur_lines.last() == Some(&trimmed) {
            continue;
        }
        // 输入框里的 `❯` 行单独成段，方便识别用户提问
        if trimmed.starts_with('❯') {
            flush(&mut cur_lines, &mut paras);
            cur_lines.push(trimmed);
            flush(&mut cur_lines, &mut paras);
            continue;
        }
        cur_lines.push(trimmed);
    }
    flush(&mut cur_lines, &mut paras);

    let start = paras.len().saturating_sub(500);
    paras[start..]
        .iter()
        .map(|(role, text)| SessionMessage {
            role: role.clone(),
            content: vec![SessionContent::Text { text: text.clone() }],
        })
        .collect()
}

// ── 会话全文搜索 ──────────────────────────────────────────────────────────────

/// 搜索时最多读这么多字节的会话文件。几 MB 的会话已经很罕见，几百 MB 的（长跑 agent）不该
/// 为了搜索整份读进内存 —— 超出部分搜不到，属于可接受的取舍。
const MAX_SEARCH_BYTES: u64 = 16 * 1024 * 1024;
/// 解析出来的正文缓存的总量上限，超了整个清空（简单粗暴，够用）。
const MAX_SEARCH_CACHE_BYTES: usize = 48 * 1024 * 1024;

/// path → (mtime, 小写正文)。搜索是"敲几个字就查一次"的频率，缓存让第二次之后不用再解析。
static SESSION_TEXT_CACHE: std::sync::OnceLock<
    parking_lot::Mutex<std::collections::HashMap<String, (u64, String)>>,
> = std::sync::OnceLock::new();

fn session_text_cache(
) -> &'static parking_lot::Mutex<std::collections::HashMap<String, (u64, String)>> {
    SESSION_TEXT_CACHE.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
}

fn file_mtime_ms(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 读会话文件（最多 MAX_SEARCH_BYTES），返回「回放里能看到的」正文小写串。
fn read_session_search_text(path: &str) -> Option<String> {
    let p = Path::new(path);
    let mtime = file_mtime_ms(p);
    if let Some(cached) = session_text_cache().lock().get(path) {
        if cached.0 == mtime {
            return Some(cached.1.clone());
        }
    }

    let mut buffer = Vec::new();
    File::open(p)
        .ok()?
        .take(MAX_SEARCH_BYTES)
        .read_to_end(&mut buffer)
        .ok()?;
    // 截断处可能停在半行上：丢掉最后一截，别让半个 JSON 影响解析（解析本身也会跳过坏行）
    let text = String::from_utf8_lossy(&buffer);
    let content = match text.rfind('\n') {
        Some(idx) => &text[..idx],
        None => text.as_ref(),
    };
    let messages = parse_session_messages(content.lines());
    let joined = messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|part| match part {
            SessionContent::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();

    let mut cache = session_text_cache().lock();
    let total: usize = cache.values().map(|(_, text)| text.len()).sum();
    if total + joined.len() > MAX_SEARCH_CACHE_BYTES {
        cache.clear();
    }
    cache.insert(path.to_string(), (mtime, joined.clone()));
    Some(joined)
}

fn is_allowed_session_search_path(canonical: &Path) -> bool {
    if canonical.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
        return false;
    }
    let global_roots = [
        crate::platform::home_dir().map(|home| home.join(".claude").join("projects")),
        crate::session_archive::archive_dir_path(),
    ];
    global_roots.into_iter().flatten().any(|root| {
        root.canonicalize()
            .map(|root| canonical.starts_with(root))
            .unwrap_or(false)
    })
}

fn validate_session_search_path(session_path: &str) -> Result<PathBuf, String> {
    let path = Path::new(session_path);
    if !path.is_absolute() {
        return Err("Session path must be absolute".into());
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Cannot resolve session path: {}", e))?;
    if !canonical.is_file() || !is_allowed_session_search_path(&canonical) {
        return Err(format!(
            "Session path is outside allowed session roots: {}",
            canonical.display()
        ));
    }
    Ok(canonical)
}

/// 解析搜索要读取的实际文件：原文件在则走原路径白名单校验；原文件不在则尝试飞流归档目录内的同名副本（同样走根目录白名单）。
fn resolve_search_source_path_in(session_path: &str, archive_dir: Option<&Path>) -> Result<PathBuf, String> {
    if let Ok(c) = validate_session_search_path(session_path) {
        return Ok(c);
    }
    let base = crate::session_archive::archive_basename_for(session_path)
        .ok_or_else(|| format!("非法会话文件名：{session_path}"))?;
    let dir = archive_dir.ok_or_else(|| "无归档目录".to_string())?;
    let cand = dir.join(base);
    let canonical = cand.canonicalize().map_err(|e| format!("原会话与归档均不存在：{e}"))?;
    if !canonical.is_file() || !is_allowed_session_search_path(&canonical) {
        return Err("归档文件不在允许的目录内".to_string());
    }
    Ok(canonical)
}

/// 在若干会话文件里找 query（大小写不敏感），返回命中的会话文件路径。
/// 一次调用扫一批（前端敲字时只发一条 IPC），整段跑在 spawn_blocking 里。
#[tauri::command]
pub async fn search_session_texts(
    session_paths: Vec<String>,
    query: String,
) -> Result<Vec<String>, String> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    tokio::task::spawn_blocking(move || {
        let mut hits = Vec::new();
        for path in session_paths {
            // 单文件原路径缺失时回落飞流归档副本；原文件和归档都没有则跳过该条，绝不中断整批搜索
            let Ok(canonical) = resolve_search_source_path_in(&path, crate::session_archive::archive_dir_path().as_deref()) else {
                continue;
            };
            match read_session_search_text(&canonical.to_string_lossy()) {
                Some(text) if text.contains(&needle) => hits.push(path),
                _ => {}
            }
        }
        Ok::<Vec<String>, String>(hits)
    })
    .await
    .map_err(|e| format!("search_session_texts panicked: {e}"))?
}

/// 同一条消息可能在 JSONL 里落好几行 —— Claude Code 是**流式/按 content block 分次**
/// 写盘的，那些行的 `message.id` 相同、正文重复。以前逐行 push，回放 / 复制会话 /
/// 导出 markdown 就会把同一段显示好几遍（实测某个会话：15434 条 assistant 里
/// **5763 个 id 重复**，最多重复 9 遍）。
///
/// 所以按 `(role, message.id)` 去重，并且**后来的原地替换前面的** —— 流式场景里
/// 后落盘的那版往往是更完整的。没有 id 的行（老格式 / 个别事件）照旧直接 push。
fn push_claude_message(
    messages: &mut Vec<SessionMessage>,
    seen: &mut std::collections::HashMap<(String, String), usize>,
    role: &str,
    message_id: &str,
    content: Vec<SessionContent>,
) {
    if message_id.is_empty() {
        messages.push(SessionMessage {
            role: role.to_string(),
            content,
        });
        return;
    }
    let key = (role.to_string(), message_id.to_string());
    match seen.get(&key) {
        Some(&index) => {
            messages[index] = SessionMessage {
                role: role.to_string(),
                content,
            };
        }
        None => {
            seen.insert(key, messages.len());
            messages.push(SessionMessage {
                role: role.to_string(),
                content,
            });
        }
    }
}

fn parse_claude_session<S: AsRef<str>>(lines: impl IntoIterator<Item = S>) -> Vec<SessionMessage> {
    let mut messages = Vec::new();
    let mut seen: std::collections::HashMap<(String, String), usize> =
        std::collections::HashMap::new();

    for line in lines {
        let line = line.as_ref();
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let msg_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let Some(message) = val.get("message") else {
            continue;
        };
        let message_id = message.get("id").and_then(|v| v.as_str()).unwrap_or("");

        match msg_type {
            "user" => {
                // isMeta = CLI 自己写的元信息（如 local-command-caveat），不是用户的话
                if val.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false) {
                    continue;
                }
                let parts = claude_user_content(message.get("content"));
                if !parts.is_empty() {
                    push_claude_message(&mut messages, &mut seen, "user", message_id, parts);
                }
            }
            "assistant" => {
                let parts = message
                    .get("content")
                    .and_then(|c| c.as_array())
                    .map(|arr| claude_assistant_blocks(arr))
                    .unwrap_or_default();
                if !parts.is_empty() {
                    push_claude_message(&mut messages, &mut seen, "assistant", message_id, parts);
                }
            }
            _ => {}
        }
    }

    messages
}

/// CLI 自己塞进 user 条目的管道文本：斜杠命令回显、local 命令的 stdout、后台任务通知、
/// 系统提醒、local-command-caveat 等。它们不是用户说过的话，回放里当成「你的消息」显示
/// 很怪，直接丢掉。
const USER_TEXT_WRAPPER_TAGS: &[&str] = &[
    "<local-command-caveat>",
    "<local-command-stdout>",
    "<command-name>",
    "<command-message>",
    "<command-args>",
    "<task-notification>",
    "<system-reminder>",
];

fn is_plumbing_user_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    USER_TEXT_WRAPPER_TAGS
        .iter()
        .any(|tag| trimmed.starts_with(tag))
}

/// 用户自己粘贴的内容被 CLI 包成 `<pasted_content id="…">…</pasted_content>`：内容是
/// 用户说的，保留；外层标签是噪音，剥掉。
fn unwrap_pasted_content(text: &str) -> String {
    let trimmed = text.trim();
    if !trimmed.starts_with("<pasted_content") {
        return text.to_string();
    }
    let Some(gt) = trimmed.find('>') else {
        return text.to_string();
    };
    trimmed[gt + 1..]
        .trim_end()
        .strip_suffix("</pasted_content>")
        .unwrap_or_else(|| trimmed[gt + 1..].trim_end())
        .trim()
        .to_string()
}

fn claude_user_content(content: Option<&serde_json::Value>) -> Vec<SessionContent> {
    match content {
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() && !is_plumbing_user_text(s) => {
            vec![SessionContent::Text {
                text: unwrap_pasted_content(s),
            }]
        }
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| {
                if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                    let text = b.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    if !text.trim().is_empty() && !is_plumbing_user_text(text) {
                        return Some(SessionContent::Text {
                            text: unwrap_pasted_content(text),
                        });
                    }
                }
                None
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn claude_assistant_blocks(blocks: &[serde_json::Value]) -> Vec<SessionContent> {
    let mut parts = Vec::new();
    for block in blocks {
        match block.get("type").and_then(|v| v.as_str()) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                    if !text.trim().is_empty() {
                        parts.push(SessionContent::Text {
                            text: text.to_string(),
                        });
                    }
                }
            }
            Some("tool_use") => {
                let id = block
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = block
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let input = block
                    .get("input")
                    .and_then(|v| serde_json::to_string_pretty(v).ok())
                    .unwrap_or_default();
                parts.push(SessionContent::ToolUse { id, name, input });
            }
            Some("thinking") => {
                if let Some(thinking) = block.get("thinking").and_then(|v| v.as_str()) {
                    if !thinking.trim().is_empty() {
                        parts.push(SessionContent::Thinking {
                            thinking: thinking.to_string(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    parts
}

// ── 会话摘要提取（供任务命名等上下文感知功能复用） ─────────────────────────────

/// 摘要提取允许读取的最大会话文件尺寸。超过该值直接返回 None，
/// 防止 100MB+ 长会话把整文件载入内存。
const MAX_SESSION_BYTES_FOR_SUMMARY: u64 = 50 * 1024 * 1024;

/// 摘要提取允许处理的最大行数。超过后只取头/尾各 `MAX_SESSION_LINES_FOR_SUMMARY / 2` 行，
/// 中间整段丢弃，避免 50MB 文件×几 MB JSON 行导致解析阶段峰值内存爆炸。
const MAX_SESSION_LINES_FOR_SUMMARY: usize = 20_000;

/// 校验前端传入的 session_path 是否合法：
/// - 必须绝对路径且文件存在
/// - canonicalize 后必须位于 Claude 允许的 session 根目录之内
///   （`~/.claude/projects/<encoded-project>/`）
///
/// 这一关把死路径遍历——任意 `*.jsonl` 文件都不能被读取。
pub(crate) fn validate_session_path(
    session_path: &str,
    project_path: &str,
) -> Result<PathBuf, String> {
    let path = Path::new(session_path);
    if !path.is_absolute() {
        return Err("Session path must be absolute".into());
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Cannot resolve session path: {}", e))?;
    if !canonical.is_file() {
        return Err("Session path is not a regular file".into());
    }

    let allowed_roots: Vec<PathBuf> = claude_sessions_dir_for_project(project_path)
        .and_then(|p| p.canonicalize().ok())
        .into_iter()
        .collect();

    if allowed_roots.is_empty() {
        return Err("No allowed session roots are available for this agent".into());
    }
    if allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        Ok(canonical)
    } else {
        Err(format!(
            "Session path is outside allowed session roots: {}",
            canonical.display()
        ))
    }
}

// ── 任务事实抽取（供 telemetry / worklog / SessionCard 复用） ──────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolCallFact {
    pub id: String,
    pub name: String,
    pub target: String,
    pub is_error: bool,
    pub error_excerpt: String,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskFacts {
    pub tool_calls: Vec<ToolCallFact>,
    pub user_messages: Vec<String>,
    pub user_turn_count: usize,
    pub commands: Vec<String>,
    pub error_excerpts: Vec<String>,
    pub error_count: usize,
    pub final_assistant_text: String,
    pub had_file_writes: bool,
    pub models: Vec<String>,
    pub first_event_ts_ms: i64,
    pub last_event_ts_ms: i64,
    pub turn_count: usize,
}

fn is_local_command_echo(s: &str) -> bool {
    let t = s.trim_start();
    t.starts_with("<local-command") || t.starts_with("<command-name>")
}

fn tool_target_from_input(input: Option<&serde_json::Value>) -> String {
    match input {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Object(obj)) => {
            for key in ["command", "file_path", "path", "pattern"] {
                if let Some(s) = obj.get(key).and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()) {
                    return s.to_string();
                }
            }
            serde_json::to_string(obj).unwrap_or_default()
        }
        _ => String::new(),
    }
}

fn tool_result_text(content: Option<&serde_json::Value>) -> String {
    match content {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|b| b.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// 流式从 Claude 会话 JSONL 抽取任务事实（不 `read_to_string` 全量载入）。
/// 过滤规则按 S0 G0.5 实测契约：`isMeta`、`isSidechain`、`<local-command*` / `<command-name>` 本地回显、
/// `tool_result` 数组不当作真实用户 prompt；`tool_result` 的错误标志在 block 的 `is_error`。
pub(crate) fn extract_task_facts(session_path: &str) -> Result<TaskFacts, String> {
    let file = File::open(session_path).map_err(|e| format!("open session jsonl {session_path}: {e}"))?;
    Ok(extract_task_facts_from_reader(BufReader::new(file)))
}

fn extract_task_facts_from_reader<R: BufRead>(reader: R) -> TaskFacts {
    use std::collections::{HashMap, HashSet};

    use crate::autonomy::store::truncate_chars;
    use crate::telemetry::redact::redact_text;

    let mut facts = TaskFacts::default();
    let mut seen_cmd: HashSet<String> = HashSet::new();
    let mut seen_model: HashSet<String> = HashSet::new();
    let mut seen_turn_msg: HashSet<String> = HashSet::new();
    let mut tool_index_by_id: HashMap<String, usize> = HashMap::new();

    for line_res in reader.lines() {
        let Ok(line) = line_res else { break };
        if line.trim().is_empty() || line.len() > 4_000_000 {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };

        if let Some(ts_str) = value.get("timestamp").and_then(serde_json::Value::as_str) {
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts_str) {
                let ms = dt.timestamp_millis();
                if facts.first_event_ts_ms == 0 || ms < facts.first_event_ts_ms {
                    facts.first_event_ts_ms = ms;
                }
                if ms > facts.last_event_ts_ms {
                    facts.last_event_ts_ms = ms;
                }
            }
        }

        let is_sidechain = value
            .get("isSidechain")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let is_meta = value
            .get("isMeta")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);

        match value.get("type").and_then(serde_json::Value::as_str).unwrap_or("") {
            "user" if !is_sidechain => {
                let Some(content) = value.get("message").and_then(|m| m.get("content")) else {
                    continue;
                };
                match content {
                    serde_json::Value::String(s) => {
                        if is_meta || is_local_command_echo(s) {
                            continue;
                        }
                        let trimmed = s.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        facts.user_turn_count += 1;
                        let (short, _) = truncate_chars(&redact_text(trimmed), 500);
                        facts.user_messages.push(short);
                        if facts.user_messages.len() > 20 {
                            facts.user_messages.remove(0);
                        }
                    }
                    serde_json::Value::Array(blocks) => {
                        for block in blocks {
                            if block.get("type").and_then(serde_json::Value::as_str)
                                != Some("tool_result")
                            {
                                continue;
                            }
                            if block.get("is_error").and_then(serde_json::Value::as_bool) != Some(true) {
                                continue;
                            }
                            let raw_err = tool_result_text(block.get("content"));
                            let (excerpt, _) = truncate_chars(&redact_text(&raw_err), 400);
                            facts.error_count += 1;
                            facts.error_excerpts.push(excerpt.clone());
                            if facts.error_excerpts.len() > 30 {
                                facts.error_excerpts.remove(0);
                            }
                            if let Some(tuid) =
                                block.get("tool_use_id").and_then(serde_json::Value::as_str)
                            {
                                if let Some(idx) = tool_index_by_id.get(tuid).copied() {
                                    if let Some(tc) = facts.tool_calls.get_mut(idx) {
                                        tc.is_error = true;
                                        if tc.error_excerpt.is_empty() {
                                            tc.error_excerpt = excerpt;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                let Some(msg) = value.get("message") else { continue };
                if let Some(m) = msg
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if seen_model.insert(m.to_string()) {
                        facts.models.push(m.to_string());
                    }
                }
                if is_sidechain {
                    continue;
                }
                if let Some(mid) = msg.get("id").and_then(serde_json::Value::as_str) {
                    if seen_turn_msg.insert(mid.to_string()) {
                        facts.turn_count += 1;
                    }
                }
                let Some(blocks) = msg.get("content").and_then(serde_json::Value::as_array) else {
                    continue;
                };
                for block in blocks {
                    match block.get("type").and_then(serde_json::Value::as_str) {
                        Some("text") => {
                            if let Some(text) = block
                                .get("text")
                                .and_then(serde_json::Value::as_str)
                                .filter(|t| !t.trim().is_empty())
                            {
                                let (short, _) = truncate_chars(&redact_text(text), 4000);
                                facts.final_assistant_text = short;
                            }
                        }
                        Some("tool_use") => {
                            let name = block
                                .get("name")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let id = block
                                .get("id")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let target_raw = tool_target_from_input(block.get("input"));
                            let lname = name.to_ascii_lowercase();
                            if matches!(
                                lname.as_str(),
                                "write" | "edit" | "multiedit" | "notebookedit"
                            ) {
                                facts.had_file_writes = true;
                            }
                            let (target_clean, _) = truncate_chars(&redact_text(&target_raw), 300);
                            if lname == "bash"
                                && !target_clean.is_empty()
                                && seen_cmd.insert(target_clean.clone())
                            {
                                facts.commands.push(target_clean.clone());
                            }
                            if facts.tool_calls.len() < 500 {
                                if !id.is_empty() {
                                    tool_index_by_id.entry(id.clone()).or_insert(facts.tool_calls.len());
                                }
                                facts.tool_calls.push(ToolCallFact {
                                    id,
                                    name,
                                    target: target_clean,
                                    is_error: false,
                                    error_excerpt: String::new(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    facts
}

#[cfg(test)]
mod task_facts_tests {
    use super::*;
    use serde_json::{json, Value};

    fn jsonl_lines(values: &[Value]) -> String {
        let mut s = values.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
        s.push('\n');
        s
    }

    #[test]
    fn filters_meta_caveat_local_command_and_tool_result_from_user_messages() {
        let raw = jsonl_lines(&[
            json!({"type":"user","message":{"role":"user","content":"真正改登录 bug"}}),
            json!({"type":"user","isMeta":false,"message":{"role":"user","content":"<local-command-caveat>Caveat: ignore</local-command-caveat>"}}),
            json!({"type":"user","message":{"role":"user","content":"<command-name>/exit</command-name>"}}),
            json!({"type":"user","isMeta":true,"message":{"role":"user","content":"meta 注入说明"}}),
            json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","is_error":false,"content":"ok"}]}}),
            json!({"type":"user","message":{"role":"user","content":"  第二条真实输入  "}}),
            json!({"type":"user","isSidechain":true,"message":{"role":"user","content":"子代理内部 prompt"}}),
        ]);
        let facts = extract_task_facts_from_reader(raw.as_bytes());
        assert_eq!(facts.user_messages, vec!["真正改登录 bug", "第二条真实输入"]);
        assert_eq!(facts.user_turn_count, 2);
    }

    #[test]
    fn extracts_tool_use_object_input_and_tool_result_block_error() {
        let raw = jsonl_lines(&[
            json!({"type":"assistant","isSidechain":false,"message":{"id":"m1","model":"m-base","content":[
                {"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"cargo test","description":"run"}},
                {"type":"tool_use","id":"tu2","name":"Read","input":{"file_path":"/tmp/a.rs"}}
            ]}}),
            json!({"type":"assistant","isSidechain":false,"message":{"id":"m2","model":"m-base","content":[
                {"type":"tool_use","id":"tu3","name":"Bash","input":"git status --short"}
            ]}}),
            json!({"type":"user","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"tu1","is_error":true,"content":"error[E0599]: method missing at line 42"},
                {"type":"tool_result","tool_use_id":"tu2","is_error":false,"content":"file content"}
            ]}}),
        ]);
        let facts = extract_task_facts_from_reader(raw.as_bytes());
        assert_eq!(facts.tool_calls.len(), 3);
        assert_eq!(facts.turn_count, 2, "multiple blocks with same message.id count as 1 turn");
        let tu1 = facts.tool_calls.iter().find(|t| t.id == "tu1").unwrap();
        assert!(tu1.is_error);
        assert!(tu1.error_excerpt.contains("E0599"));
        assert_eq!(tu1.target, "cargo test");
        let tu2 = facts.tool_calls.iter().find(|t| t.id == "tu2").unwrap();
        assert!(!tu2.is_error);
        assert_eq!(tu2.target, "/tmp/a.rs");
        let tu3 = facts.tool_calls.iter().find(|t| t.id == "tu3").unwrap();
        assert_eq!(tu3.target, "git status --short");
        assert_eq!(facts.commands, vec!["cargo test", "git status --short"]);
        assert_eq!(facts.error_count, 1);
        assert_eq!(facts.error_excerpts.len(), 1);
    }

    #[test]
    fn skips_sidechain_assistant_text_and_collects_models() {
        let raw = jsonl_lines(&[
            json!({"type":"assistant","isSidechain":false,"message":{"id":"a1","model":"ccs-claude-ollama--deepseek-v4.1-flash[1m]","content":[{"type":"text","text":"主回答第一段"}]}}),
            json!({"type":"assistant","isSidechain":false,"message":{"id":"a1","model":"ccs-claude-ollama--deepseek-v4.1-flash[1m]","content":[{"type":"text","text":"主回答最终段"}]}}),
            json!({"type":"assistant","isSidechain":true,"message":{"id":"sub1","model":"side-model","content":[{"type":"text","text":"子代理回答不应进主摘要"}]}}),
        ]);
        let facts = extract_task_facts_from_reader(raw.as_bytes());
        assert_eq!(facts.final_assistant_text, "主回答最终段");
        assert_eq!(facts.turn_count, 1, "same message.id with 2 blocks counts once");
        assert_eq!(
            facts.models,
            vec![
                "ccs-claude-ollama--deepseek-v4.1-flash[1m]".to_string(),
                "side-model".to_string()
            ]
        );
    }

    #[test]
    fn handles_truncated_last_line_and_large_file_streaming() {
        let tmp = crate::autonomy::store::test_support::temp_dir("task-facts-large");
        let file_path = tmp.path.join("session.jsonl");
        let mut content = String::new();
        for i in 0..3000 {
            content.push_str(
                &json!({"type":"user","timestamp":"2026-12-24T10:00:00.000Z","message":{"role":"user","content": format!("第 {i} 条消息 {}","padding-填充文本".repeat(30))}}).to_string(),
            );
            content.push('\n');
        }
        content.push_str("{\"type\":\"user\",\"message\":{");
        assert!(content.len() > 2_000_000, "fixture > 2MB");
        fs::write(&file_path, content).unwrap();
        let facts = extract_task_facts(file_path.to_str().unwrap()).unwrap();
        assert_eq!(facts.user_turn_count, 3000, "valid lines counted, broken tail skipped");
    }

    #[test]
    fn computes_file_write_flag_and_event_timestamps() {
        let raw = jsonl_lines(&[
            json!({"type":"user","timestamp":"2026-12-24T10:00:00.000Z","message":{"role":"user","content":"改文件"}}),
            json!({"type":"assistant","timestamp":"2026-12-24T10:02:00.000Z","message":{"id":"w1","model":"m","content":[{"type":"tool_use","id":"t-w","name":"Write","input":{"file_path":"/x/a.ts","content":"hi"}}]}}),
        ]);
        let facts = extract_task_facts_from_reader(raw.as_bytes());
        assert!(facts.had_file_writes);
        let expected_first = chrono::DateTime::parse_from_rfc3339("2026-12-24T10:00:00.000Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(facts.first_event_ts_ms, expected_first);
        assert_eq!(facts.last_event_ts_ms - facts.first_event_ts_ms, 120_000);
    }
}

/// 读取并解析会话 JSONL，输出一段紧凑的纯文本摘要供 LLM 二次处理。
/// 超出 `budget_bytes` 时按"头 + 中间省略 + 尾"裁剪。
/// 当文件超过 `MAX_SESSION_BYTES_FOR_SUMMARY` 时返回 `None`，由调用方回退到仅 prompt 模式。
pub(crate) fn extract_session_summary_text(
    session_path: &str,
    budget_bytes: usize,
) -> Option<String> {
    let metadata = std::fs::metadata(session_path).ok()?;
    if metadata.len() > MAX_SESSION_BYTES_FOR_SUMMARY {
        return None;
    }

    // 使用 BufReader 流式读取；hard cap 行数，超过则丢弃中间段（仅留首尾各一半）。
    use std::io::BufRead;
    let file = File::open(session_path).ok()?;
    let reader = BufReader::new(file);
    let mut head: Vec<String> = Vec::new();
    let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let half = MAX_SESSION_LINES_FOR_SUMMARY / 2;
    for line in reader
        .lines()
        .map_while(Result::ok)
        .filter(|l| !l.trim().is_empty())
    {
        if head.len() < half {
            head.push(line);
        } else {
            tail.push_back(line);
            if tail.len() > half {
                tail.pop_front();
            }
        }
    }
    head.extend(tail);
    let lines = head;
    let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();

    let messages = parse_claude_session(&line_refs);

    let formatted: Vec<String> = messages
        .iter()
        .filter_map(format_message_for_summary)
        .collect();
    if formatted.is_empty() {
        return None;
    }

    let total: usize = formatted.iter().map(|s| s.len() + 1).sum();
    if total <= budget_bytes {
        return Some(formatted.join("\n"));
    }

    // 头 + 尾切片
    let half = budget_bytes / 2;
    let mut head_msgs: Vec<&str> = Vec::new();
    let mut head_size = 0usize;
    for msg in &formatted {
        if head_size + msg.len() + 1 > half {
            break;
        }
        head_size += msg.len() + 1;
        head_msgs.push(msg.as_str());
    }

    let mut tail_msgs: Vec<&str> = Vec::new();
    let mut tail_size = 0usize;
    let head_count = head_msgs.len();
    for msg in formatted.iter().rev() {
        if tail_msgs.len() + head_count >= formatted.len() {
            break;
        }
        if tail_size + msg.len() + 1 > half {
            break;
        }
        tail_size += msg.len() + 1;
        tail_msgs.push(msg.as_str());
    }
    tail_msgs.reverse();

    let omitted = formatted.len() - head_count - tail_msgs.len();
    let head_text = head_msgs.join("\n");
    let tail_text = tail_msgs.join("\n");
    if omitted == 0 {
        Some(format!("{}\n{}", head_text, tail_text))
    } else {
        Some(format!(
            "{}\n... [{} messages omitted] ...\n{}",
            head_text, omitted, tail_text
        ))
    }
}

/// 仅保留 user / assistant 的纯文本块。tool_use 和 thinking 都丢弃：
/// - tool_use：长任务里能凑出几十上百次 Read/Bash，很容易把预算挤爆，
///             把真正有信号的对话文本挤到尾部裁剪窗口外。
/// - thinking：不属于"实际成果"，模型自言自语对命名无价值。
/// - tool_result：上游 parse_claude_session 已不会输出。
fn format_message_for_summary(msg: &SessionMessage) -> Option<String> {
    let role = match msg.role.as_str() {
        "user" => "[user]",
        "assistant" => "[assistant]",
        _ => return None,
    };

    let mut parts: Vec<String> = Vec::new();
    for block in &msg.content {
        if let SessionContent::Text { text } = block {
            let cleaned = truncate_summary_chars(text, 400);
            if !cleaned.is_empty() {
                parts.push(cleaned);
            }
        }
    }

    if parts.is_empty() {
        return None;
    }
    Some(format!("{} {}", role, parts.join(" ")))
}

fn truncate_summary_chars(s: &str, max_chars: usize) -> String {
    let collapsed: String = s
        .replace(['\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = collapsed.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push('…');
    out
}

// ── 会话文件工具函数 ──────────────────────────────────────────────────────────

/// Strip ANSI escape sequences so we can do plain-text matching.
fn strip_ansi(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some(&'[') => {
                    chars.next(); // consume '['
                                  // consume until a byte that terminates a CSI sequence (ASCII letter)
                    while let Some(&c2) = chars.peek() {
                        chars.next();
                        if c2.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
                _ => {
                    chars.next(); // skip the char after bare ESC
                }
            }
        } else {
            result.push(c);
        }
    }
    result
}

fn is_uuid_like(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts[0].len() == 8
        && parts[1].len() == 4
        && parts[2].len() == 4
        && parts[3].len() == 4
        && parts[4].len() == 12
        && parts
            .iter()
            .all(|p| p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn find_claude_session_file(session_id: &str, project_path: &str) -> Option<PathBuf> {
    let sessions_dir = claude_sessions_dir_for_project(project_path)?;

    // Fast path: UUID session IDs map directly to filenames.
    if is_uuid_like(session_id) {
        let file = sessions_dir.join(format!("{}.jsonl", session_id));
        return if file.exists() { Some(file) } else { None };
    }

    // Slow path: human-readable slug — scan file contents for a matching
    // `custom-title` or `agent-name` record written by the model.
    let entries = std::fs::read_dir(&sessions_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        if slug_matches_session_file(&path, session_id) {
            return Some(path);
        }
    }
    None
}

/// Returns true if `path` is a Claude session JSONL that contains a
/// `custom-title` or `agent-name` record matching `slug`.
fn slug_matches_session_file(path: &Path, slug: &str) -> bool {
    use std::io::BufRead;
    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let type_str = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if matches!(type_str, "custom-title" | "agent-name") {
            let name = v
                .get("customTitle")
                .or_else(|| v.get("agentName"))
                .and_then(|n| n.as_str())
                .unwrap_or("");
            if name == slug {
                return true;
            }
        }
    }
    false
}

// ── /status-based session discovery ──────────────────────────────────────────

/// 从 Claude Code 的 `/status` 输出中提取 Session ID。
/// 输出示例: "Session ID: 1aee0948-e0f2-4ad1-b710-ba236fab378a"
fn extract_claude_status_session_id(output: &str) -> Option<String> {
    let clean = strip_ansi(output);
    // Use find() instead of line-by-line matching because Claude Code renders /status
    // using cursor-positioning escape sequences, which collapse multiple lines into one
    // after ANSI stripping (no \r\n between positioned text fragments).
    let pos = clean.find("Session ID:")?;
    let after = clean[pos + "Session ID:".len()..].trim_start();
    let id: String = after
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
        .collect();
    if is_uuid_like(&id) {
        Some(id)
    } else {
        None
    }
}

/// 轮询最多 5 秒，直到会话文件出现。
fn wait_for_session_file(session_id: &str, project_path: &str) -> Option<PathBuf> {
    for _ in 0..50 {
        let path = find_claude_session_file(session_id, project_path);
        if path.is_some() {
            return path;
        }
        thread::sleep(Duration::from_millis(100));
    }
    None
}

/// 在 Session ID 确认后注册会话信息，并开始监视文件。
pub(crate) fn register_and_watch_session(
    app: &AppHandle,
    task_id: &str,
    session_id: &str,
    project_path: &str,
) {
    let path = match wait_for_session_file(session_id, project_path) {
        Some(p) => p,
        None => return,
    };
    let path_string = path.to_string_lossy().into_owned();

    if !claim_session_path(app, &path_string) {
        return;
    }

    let tm = app.state::<TaskManager>();
    tm.claude_sessions.lock().insert(
        task_id.to_string(),
        ClaudeSessionInfo {
            session_id: session_id.to_string(),
            session_path: path_string.clone(),
            is_placeholder: false,
        },
    );

    let _ = app.emit(
        "task-session",
        serde_json::json!({
            "task_id": task_id,
            "session_id": session_id,
            "session_path": path_string
        }),
    );

    let app_clone = app.clone();
    let tid = task_id.to_string();
    thread::spawn(move || watch_claude_session(app_clone, tid, path));
}

/// 监听 PTY 输出流，通过 `/status` 响应获取 Session ID。
/// Claude 启动后 1.5 秒发送 `/status`。
fn should_send_status_command(status_sent: bool, start_elapsed: Duration) -> bool {
    !status_sent && start_elapsed >= Duration::from_millis(1500)
}

fn send_status_command(app: &AppHandle, task_id: &str) {
    let tm = app.state::<TaskManager>();
    let mut writers = tm.pty_writers.lock();
    if let Some(writer) = writers.get_mut(task_id) {
        let _ = writer.write_all(b"/status\r");
        let _ = writer.flush();
    }
}

/// 空 prompt Claude 启动专用：立刻按预置 UUID 注册并广播 session id，
/// 后台等真实 jsonl 文件出现后再 attach 监听。
/// 最长 2 分钟或任务结束，避免线程长期挂着。
///
/// 注入的 `claude_sessions` 条目以 `is_placeholder: true` 标记，`is_task_active`
/// 和 `finalize_task_exit::had_agent_session` 都会跳过；文件出现后升级为真，
/// 任何退出路径都会清理占位条目和 claimed 路径。
fn spawn_claude_lazy_session_attach(
    app: AppHandle,
    task_id: String,
    session_id: String,
    project_path: String,
) {
    thread::spawn(move || {
        let Some(sessions_dir) = claude_sessions_dir_for_project(&project_path) else {
            return;
        };
        let expected = sessions_dir.join(format!("{}.jsonl", session_id));
        let path_string = expected.to_string_lossy().into_owned();

        if !claim_session_path(&app, &path_string) {
            return;
        }

        {
            let tm = app.state::<TaskManager>();
            tm.claude_sessions.lock().insert(
                task_id.clone(),
                ClaudeSessionInfo {
                    session_id: session_id.clone(),
                    session_path: path_string.clone(),
                    is_placeholder: true,
                },
            );
        }

        let _ = app.emit(
            "task-session",
            serde_json::json!({
                "task_id": task_id,
                "session_id": session_id,
                "session_path": path_string,
            }),
        );

        // 后台等文件真正出现（500ms × 240 = 2 分钟，或任务结束）。
        let mut attached = false;
        for _ in 0..240 {
            // child_handles 是判断进程存活的唯一可靠信号；这里不能用 is_task_active，
            // 因为我们刚注入的占位条目会被它跳过（设计如此），改成直接看进程在不在更准确。
            let alive = {
                let tm = app.state::<TaskManager>();
                let handles = tm.child_handles.lock();
                handles.contains_key(&task_id)
            };
            if !alive {
                break;
            }
            if expected.exists() {
                // 升级为真：placeholder 翻成 false，让 is_task_active / had_agent_session
                // 重新识别为有效会话。
                {
                    let tm = app.state::<TaskManager>();
                    let mut sessions = tm.claude_sessions.lock();
                    if let Some(info) = sessions.get_mut(&task_id) {
                        info.is_placeholder = false;
                    }
                }
                attached = true;
                watch_claude_session(app.clone(), task_id.clone(), expected.clone());
                break;
            }
            thread::sleep(Duration::from_millis(500));
        }

        // 文件出现 → watch_claude_session 已接管，claude_sessions 条目交给
        // finalize_task_exit 在任务退出时清理。
        if attached {
            return;
        }

        // 否则（超时 / 任务退出）：清理占位条目和 claimed 路径，避免泄漏。
        let tm = app.state::<TaskManager>();
        let removed = tm.claude_sessions.lock().remove(&task_id);
        if let Some(info) = removed {
            if info.is_placeholder {
                tm.claimed_session_paths.lock().remove(&info.session_path);
            } else {
                // 极少数情况：placeholder 已被外部翻成 false 但 attached 仍为 false
                // （例如 watch 启动失败）。把它还原回 sessions，避免吞掉真实条目。
                tm.claude_sessions.lock().insert(task_id.clone(), info);
            }
        }
    });
}

/// 监听 PTY 输出流，通过 `/status` 响应获取 Session ID。
/// Claude 启动后 1.5 秒发送 `/status`。
///
/// 当 `pre_session_id` 为 `Some` 时（Claude >= 2.1.87），跳过 `/status` 发现，
/// 直接使用预置 session id 注册会话文件。若文件在超时内未出现，自动回退到 `/status` 流程。
pub(crate) fn spawn_status_session_watcher(
    app: AppHandle,
    task_id: String,
    project_path: String,
    rx: mpsc::Receiver<String>,
    pre_session_id: Option<String>,
    prompt_empty: bool,
) {
    // ── Claude 空 prompt 快速路径：session id 已知，文件 lazy 等 ──
    // 空 prompt 启动时 Claude 进入 REPL，要等用户实际发出首条消息才落盘 session 文件，
    // 走标准路径 wait_for_session_file 必然超时；这里直接用预生成 UUID 立刻广播，
    // 后台再无限等文件出现后 attach 监听。
    if let Some(ref sid) = pre_session_id {
        if prompt_empty {
            spawn_claude_lazy_session_attach(app, task_id, sid.clone(), project_path);
            return;
        }
    }

    // ── Claude >= 2.1.87 快速路径：预置 session id，不发 /status ──
    if let Some(ref sid) = pre_session_id {
        let app2 = app.clone();
        let tid2 = task_id.clone();
        let pp2 = project_path.clone();
        let sid2 = sid.clone();
        thread::spawn(move || {
            // 等待 Claude 创建 session 文件，最长 10 秒
            register_and_watch_session(&app2, &tid2, &sid2, &pp2);

            // 如果 register_and_watch_session 无法找到文件（内部 wait_for_session_file 超时），
            // 检查是否已经成功注册；若未注册则回退到旧的 /status 流程。
            let registered = {
                let tm = app2.state::<TaskManager>();
                let sessions = tm.claude_sessions.lock();
                sessions
                    .get(&tid2)
                    .map(|info| !info.session_path.is_empty())
                    .unwrap_or(false)
            };
            if registered {
                return; // 成功，rx 仍会被 drop 但不影响 pty_reader
            }

            // 回退：启动旧的 /status 流程
            run_status_session_watcher(app2, tid2, pp2, rx);
        });
        return;
    }

    // ── 原始路径：Claude < 2.1.87 ──
    thread::spawn(move || {
        run_status_session_watcher(app, task_id, project_path, rx);
    });
}

/// 旧的 /status 轮询流程：Claude < 2.1.87 走此路径。
fn run_status_session_watcher(
    app: AppHandle,
    task_id: String,
    project_path: String,
    rx: mpsc::Receiver<String>,
) {
    let start_time = Instant::now();
    let mut status_sent = false;
    let mut status_sent_at: Option<Instant> = None;
    let mut status_send_count: u32 = 0;
    let mut accumulated = String::new();
    // 发送 /status 后的独立缓冲，避免大量输出将 /status 响应挤出裁剪窗口
    let mut status_response_buf = String::new();
    let mut collecting_response = false;

    loop {
        if !is_task_active(&app, &task_id) {
            break;
        }

        let should_send_status = should_send_status_command(status_sent, start_time.elapsed());

        // 首次发送或重试：若已发送但 3 秒内未提取到 Session ID，则再发一次。
        // 最多重试 5 次（含首次发送），避免对长时间无法解析的任务持续干扰 PTY 输入流。
        let should_retry = status_sent
            && status_send_count < 5
            && status_sent_at
                .map(|t| t.elapsed() >= Duration::from_secs(3))
                .unwrap_or(false);

        if should_send_status || should_retry {
            status_sent = true;
            status_send_count += 1;
            status_sent_at = Some(Instant::now());
            collecting_response = true;
            status_response_buf.clear();
            send_status_command(&app, &task_id);
        }

        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(chunk) => {
                accumulated.push_str(&chunk);
                // 限制缓冲区大小，防止内存占用过大
                if accumulated.len() > 65536 {
                    let trim = accumulated.len() - 32768;
                    accumulated.drain(..trim);
                }

                // /status 发送后，额外收集响应到独立缓冲（最多 8KB），
                // 避免主缓冲裁剪把 Session ID 丢掉
                if collecting_response {
                    status_response_buf.push_str(&chunk);
                    if status_response_buf.len() > 8192 {
                        collecting_response = false;
                    }
                }

                let session_id = extract_claude_status_session_id(&status_response_buf)
                    .or_else(|| extract_claude_status_session_id(&accumulated));

                if let Some(sid) = session_id {
                    register_and_watch_session(&app, &task_id, &sid, &project_path);
                    // Claude Code 的 /status 以全屏面板形式展示，需发送 ESC 关闭
                    let tm = app.state::<TaskManager>();
                    let mut writers = tm.pty_writers.lock();
                    if let Some(writer) = writers.get_mut(&task_id) {
                        let _ = writer.write_all(b"\x1b");
                        let _ = writer.flush();
                    }
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// 供 `resume_task` 使用：根据已知的 session_id 查找会话文件并开始监视。
pub(crate) fn spawn_resume_session_watcher(
    app: AppHandle,
    task_id: String,
    project_path: String,
    session_id: String,
) {
    thread::spawn(move || {
        register_and_watch_session(&app, &task_id, &session_id, &project_path);
    });
}

// ── Markdown export ──────────────────────────────────────────────────────────

/// 导出允许处理的会话文件最大尺寸（200MB）。超过则拒绝，避免一次性 read_to_string
/// 把进程拉爆。此限制比 summary 的 50MB 更宽松，因为导出是用户主动触发、单次操作。
const MAX_SESSION_BYTES_FOR_EXPORT: u64 = 200 * 1024 * 1024;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportTaskMeta {
    pub name: Option<String>,
    pub prompt: String,
    pub agent: String,
    pub created_at: i64,
    pub session_id: Option<String>,
    pub worktree_branch: Option<String>,
    pub base_branch: Option<String>,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
    pub failure_reason: Option<String>,
}

#[tauri::command]
pub async fn export_session_markdown(
    session_path: String,
    project_path: String,
    output_path: String,
    task_meta: ExportTaskMeta,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        export_session_markdown_inner(&session_path, &project_path, &output_path, &task_meta)
    })
    .await
    .map_err(|e| format!("Join error: {}", e))?
}

fn export_session_markdown_inner(
    session_path: &str,
    project_path: &str,
    output_path: &str,
    meta: &ExportTaskMeta,
) -> Result<(), String> {
    let canonical = validate_session_path(session_path, project_path)?;
    let canonical_out = validate_export_output_path(output_path)?;

    let metadata =
        fs::metadata(&canonical).map_err(|e| format!("Cannot read session metadata: {}", e))?;
    if metadata.len() > MAX_SESSION_BYTES_FOR_EXPORT {
        return Err(format!(
            "Session file is too large to export ({} MB > {} MB limit)",
            metadata.len() / 1024 / 1024,
            MAX_SESSION_BYTES_FOR_EXPORT / 1024 / 1024
        ));
    }

    // 按行读取 JSONL：避免 `read_to_string` 的整段 String 与行切片双份持有。
    // 导出文件有大小上限，这里保留逐行 I/O 错误并集中收集，内存占用有界。
    let session_file =
        File::open(&canonical).map_err(|e| format!("Cannot open session file: {}", e))?;
    let mut lines: Vec<String> = Vec::new();
    for line in BufReader::new(session_file).lines() {
        let line = line.map_err(|e| format!("Cannot read session file: {}", e))?;
        if !line.trim().is_empty() {
            lines.push(line);
        }
    }
    let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let messages = parse_claude_session(&line_refs);

    // 直接写到 BufWriter，避免先构建一整段 Markdown String 再 write。
    let out_file =
        File::create(&canonical_out).map_err(|e| format!("Cannot create markdown file: {}", e))?;
    let mut writer = BufWriter::new(out_file);
    write_export_markdown(&mut writer, meta, &messages)
        .map_err(|e| format!("Cannot write markdown file: {}", e))?;
    writer
        .flush()
        .map_err(|e| format!("Cannot flush markdown file: {}", e))?;
    Ok(())
}

/// 校验前端通过 IPC 传入的导出目标路径。
///
/// 即便 UI 走的是 Tauri save dialog，恶意前端也可以绕过 dialog 直接 invoke 该命令，
/// 因此必须在后端做防御性校验（参考 AGENTS.md「接受路径参数的 Tauri 命令必须验证
/// 路径合法性」）。规则：
/// - 必须为绝对路径
/// - 必须以 `.md` 结尾（与 save dialog 的 filter 对齐）
/// - 父目录必须存在并可 canonicalize（防止 symlink 链路绕过）
fn validate_export_output_path(output_path: &str) -> Result<PathBuf, String> {
    let path = Path::new(output_path);
    if !path.is_absolute() {
        return Err("Output path must be absolute".into());
    }
    let has_md_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("md"))
        .unwrap_or(false);
    if !has_md_ext {
        return Err("Output path must end with .md".into());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "Output path has no parent directory".to_string())?;
    let canonical_parent = parent
        .canonicalize()
        .map_err(|e| format!("Cannot resolve output directory: {}", e))?;
    if !canonical_parent.is_dir() {
        return Err("Output directory does not exist".into());
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| "Output path has no file name".to_string())?;
    Ok(canonical_parent.join(file_name))
}

fn write_export_markdown<W: Write>(
    out: &mut W,
    meta: &ExportTaskMeta,
    messages: &[SessionMessage],
) -> std::io::Result<()> {
    // Title — name 或 prompt 可能含换行/制表符，需先 sanitize 压成单行，避免把后续结构撑歪。
    let title_raw = meta
        .name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(&meta.prompt);
    writeln!(out, "# {}\n", sanitize_md_inline(title_raw))?;

    // Metadata
    writeln!(out, "## Metadata\n")?;
    writeln!(out, "- **Agent**: {}", sanitize_md_inline(&meta.agent))?;
    writeln!(
        out,
        "- **Created**: {}",
        format_timestamp_ms(meta.created_at)
    )?;
    if let Some(sid) = &meta.session_id {
        if !sid.is_empty() {
            writeln!(out, "- **Session ID**: `{}`", sanitize_md_code_span(sid))?;
        }
    }
    if let (Some(branch), Some(base)) = (&meta.worktree_branch, &meta.base_branch) {
        writeln!(
            out,
            "- **Branch**: `{}` → `{}`",
            sanitize_md_code_span(branch),
            sanitize_md_code_span(base)
        )?;
    }
    if let (Some(add), Some(del)) = (meta.additions, meta.deletions) {
        writeln!(out, "- **Diff**: +{} / −{}", add, del)?;
    }
    if let Some(reason) = &meta.failure_reason {
        if !reason.is_empty() {
            writeln!(out, "- **Failure reason**: {}", sanitize_md_inline(reason))?;
        }
    }
    writeln!(out)?;

    // Prompt
    writeln!(out, "## Prompt\n")?;
    if meta.prompt.trim().is_empty() {
        writeln!(out, "> _(empty)_")?;
    } else {
        for line in meta.prompt.lines() {
            writeln!(out, "> {}", line)?;
        }
    }
    writeln!(out)?;

    // Conversation — 仅导出 user / assistant 的纯文本，丢弃 tool_use 与 thinking。
    // 若一条消息过滤后没有文本块，则连同其 role 标题一起跳过，避免出现空小节。
    writeln!(out, "## Conversation\n")?;
    let mut current_role: Option<&str> = None;
    for msg in messages {
        let texts: Vec<&str> = msg
            .content
            .iter()
            .filter_map(|c| match c {
                SessionContent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        if texts.is_empty() {
            continue;
        }
        if current_role != Some(msg.role.as_str()) {
            current_role = Some(msg.role.as_str());
            match msg.role.as_str() {
                "user" => writeln!(out, "### User\n")?,
                "assistant" => writeln!(out, "### Assistant\n")?,
                other => {
                    // 未来若 parser 扩展了新角色，按字面量输出而非 panic。
                    writeln!(out, "### {}\n", sanitize_md_inline(other))?;
                    continue;
                }
            }
        }
        for text in texts {
            out.write_all(text.as_bytes())?;
            if !text.ends_with('\n') {
                out.write_all(b"\n")?;
            }
            out.write_all(b"\n")?;
        }
    }
    Ok(())
}

/// 把多行/含控制字符的元数据值压成单行：所有空白和控制字符折叠成一个空格、首尾裁剪。
/// 用于 Markdown 标题、列表项等「必须单行」的位置。
fn sanitize_md_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.trim().chars() {
        if c.is_whitespace() || c.is_control() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out
}

/// 行内代码 span `…` 的转义：先压成单行（code span 不允许换行），再把反引号替换成单引号，
/// 否则 `…` 内部的反引号会提前关闭 span，把后续 Markdown 撕碎。
fn sanitize_md_code_span(s: &str) -> String {
    sanitize_md_inline(s).replace('`', "'")
}

fn format_timestamp_ms(ms: i64) -> String {
    use chrono::{TimeZone, Utc};
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| ms.to_string())
}

// ── 测试 ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(message: &SessionMessage) -> String {
        message
            .content
            .iter()
            .map(|part| match part {
                SessionContent::Text { text } => text.clone(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join("")
    }

    #[test]
    fn session_search_path_requires_agent_session_directory() {
        let home = crate::platform::home_dir().expect("home dir");
        assert!(is_allowed_session_search_path(
            &home.join(".claude/projects/p/session.jsonl")
        ));
        assert!(!is_allowed_session_search_path(Path::new(
            "/tmp/project/.other-agent/sessions/2026/10/session.jsonl"
        )));
        assert!(!is_allowed_session_search_path(
            &home.join(".claude/projects/p/session.txt")
        ));
    }

    #[test]
    fn claude_session_dedupes_repeated_message_ids() {
        // 实测某个真实会话：15434 条 assistant 里 **5763 个 message.id 重复**、最多 9 遍
        //（Claude Code 流式 / 按 content block 分次落盘）。回放 / 复制 / 导出都只该出现一次。
        let lines = vec![
            r#"{"type":"assistant","message":{"id":"msg_A","content":[{"type":"text","text":"同一段"}]}}"#,
            r#"{"type":"assistant","message":{"id":"msg_A","content":[{"type":"text","text":"同一段"}]}}"#,
            r#"{"type":"assistant","message":{"id":"msg_A","content":[{"type":"text","text":"同一段"}]}}"#,
            r#"{"type":"assistant","message":{"id":"msg_B","content":[{"type":"text","text":"另一段"}]}}"#,
        ];
        let messages = parse_claude_session(&lines);
        assert_eq!(messages.len(), 2, "同一个 id 的三行只该留一条");
        assert_eq!(text_of(&messages[0]), "同一段");
        assert_eq!(text_of(&messages[1]), "另一段");
    }

    #[test]
    fn claude_session_keeps_repeated_text_under_different_ids() {
        // 正文一样但 id 不同 = 真的是两条消息（agent 连答两次同样的话），不能去重
        let lines = vec![
            r#"{"type":"assistant","message":{"id":"msg_A","content":[{"type":"text","text":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"id":"msg_B","content":[{"type":"text","text":"ok"}]}}"#,
        ];
        assert_eq!(parse_claude_session(&lines).len(), 2);
    }

    #[test]
    fn claude_session_later_snapshot_wins() {
        // 同一条消息分次落盘时后写的那版通常更完整 —— 是原地替换，不是简单丢弃
        let lines = vec![
            r#"{"type":"assistant","message":{"id":"msg_A","content":[{"type":"text","text":"半句"}]}}"#,
            r#"{"type":"assistant","message":{"id":"msg_A","content":[{"type":"text","text":"半句，写完了"}]}}"#,
        ];
        let messages = parse_claude_session(&lines);
        assert_eq!(messages.len(), 1);
        assert_eq!(text_of(&messages[0]), "半句，写完了");
    }

    #[test]
    fn extract_claude_status_session_id_from_status_output() {
        // Simple \r\n separated output
        let output = "\x1b[0m\r\n  Version: 2.1.81\r\n  Session ID: 1aee0948-e0f2-4ad1-b710-ba236fab378a\r\n  cwd: /workspace\r\n\x1b[0m";
        assert_eq!(
            extract_claude_status_session_id(output),
            Some("1aee0948-e0f2-4ad1-b710-ba236fab378a".to_string())
        );
    }

    #[test]
    fn extract_claude_status_session_id_cursor_positioned() {
        // Claude Code renders /status using cursor-positioning sequences; after ANSI
        // stripping the text collapses onto one line with no \r\n separators.
        let output = "\x1b[1;1H  Version: 2.1.83\x1b[2;1H  Session ID: 9d5533cd-af1e-48d5-99d3-a9e61b2a5250\x1b[3;1H  cwd: /workspace";
        assert_eq!(
            extract_claude_status_session_id(output),
            Some("9d5533cd-af1e-48d5-99d3-a9e61b2a5250".to_string())
        );
    }

    #[test]
    fn extract_claude_status_session_id_returns_none_when_absent() {
        assert_eq!(
            extract_claude_status_session_id("no session info here"),
            None
        );
    }

    #[test]
    fn claude_status_keeps_original_delay() {
        assert!(!should_send_status_command(
            false,
            Duration::from_millis(1499)
        ));
        assert!(should_send_status_command(
            false,
            Duration::from_millis(1500)
        ));
    }

    fn sample_meta() -> ExportTaskMeta {
        ExportTaskMeta {
            name: Some("Demo task".into()),
            prompt: "do the thing".into(),
            agent: "claude".into(),
            created_at: 1_715_990_400_000, // 2024-05-18T00:00:00Z
            session_id: Some("abc-123".into()),
            worktree_branch: None,
            base_branch: None,
            additions: None,
            deletions: None,
            failure_reason: None,
        }
    }

    /// 测试 helper：把 streaming 输出收到 Vec<u8> 再转 String，方便对内容做断言。
    fn render_to_string(meta: &ExportTaskMeta, msgs: &[SessionMessage]) -> String {
        let mut buf: Vec<u8> = Vec::new();
        write_export_markdown(&mut buf, meta, msgs).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn export_markdown_includes_metadata_and_prompt() {
        let md = render_to_string(&sample_meta(), &[]);
        assert!(md.starts_with("# Demo task\n\n"), "title missing: {}", md);
        assert!(md.contains("- **Agent**: claude"));
        assert!(md.contains("- **Session ID**: `abc-123`"));
        assert!(md.contains("> do the thing"));
    }

    #[test]
    fn export_markdown_drops_tool_use_and_thinking_blocks() {
        let messages = vec![
            SessionMessage {
                role: "assistant".into(),
                content: vec![
                    SessionContent::Thinking {
                        thinking: "let me reason".into(),
                    },
                    SessionContent::Text {
                        text: "first turn".into(),
                    },
                ],
            },
            SessionMessage {
                role: "assistant".into(),
                content: vec![SessionContent::ToolUse {
                    id: "t1".into(),
                    name: "Bash".into(),
                    input: "{\"cmd\":\"ls\"}".into(),
                }],
            },
            SessionMessage {
                role: "assistant".into(),
                content: vec![SessionContent::Text {
                    text: "second turn".into(),
                }],
            },
        ];
        let md = render_to_string(&sample_meta(), &messages);
        // 连续 assistant 文本应合并到同一个标题下；tool-only 消息被整体丢弃
        assert_eq!(md.matches("### Assistant").count(), 1, "{}", md);
        assert!(!md.contains("👤"));
        assert!(!md.contains("🤖"));
        assert!(md.contains("first turn"));
        assert!(md.contains("second turn"));
        assert!(!md.contains("🔧"));
        assert!(!md.contains("Bash"));
        assert!(!md.contains("Thinking"));
        assert!(!md.contains("let me reason"));
    }

    #[test]
    fn export_markdown_falls_back_to_prompt_when_name_missing() {
        let mut meta = sample_meta();
        meta.name = None;
        meta.prompt = "fix the login bug".into();
        let md = render_to_string(&meta, &[]);
        assert!(
            md.starts_with("# fix the login bug\n\n"),
            "title fallback wrong: {}",
            md
        );
    }

    #[test]
    fn export_markdown_sanitizes_metadata_with_newlines_and_backticks() {
        let mut meta = sample_meta();
        meta.name = Some("multi\nline\ttitle".into());
        meta.session_id = Some("abc`evil`123".into());
        meta.worktree_branch = Some("feat/`branch".into());
        meta.base_branch = Some("main".into());
        meta.failure_reason = Some("first line\nsecond line".into());
        let md = render_to_string(&meta, &[]);

        // 标题压缩为单行，不能让换行/Tab 把 # 标题之外的结构撑歪
        assert!(
            md.starts_with("# multi line title\n\n"),
            "title not collapsed: {}",
            md
        );
        // session_id / branch 在行内代码 span 里，反引号必须被替换掉
        assert!(md.contains("- **Session ID**: `abc'evil'123`"), "{}", md);
        assert!(
            md.contains("- **Branch**: `feat/'branch` → `main`"),
            "{}",
            md
        );
        // failure reason 的换行被折叠成单空格，不破坏列表项
        assert!(
            md.contains("- **Failure reason**: first line second line"),
            "{}",
            md
        );
    }

    #[test]
    fn validate_export_output_path_rejects_relative_and_non_md() {
        assert!(validate_export_output_path("relative/path.md").is_err());
        assert!(validate_export_output_path("/tmp/notamd.txt").is_err());
    }

    #[test]
    fn validate_export_output_path_rejects_missing_parent() {
        // 极不可能存在的父目录
        assert!(
            validate_export_output_path("/nonexistent-9c3a/__nezha_export_test__/out.md").is_err()
        );
    }

    #[test]
    fn validate_export_output_path_accepts_md_under_existing_dir() {
        let dir = std::env::temp_dir();
        let candidate = dir.join("nezha-validate-output.md");
        // 文件本身不必存在；只要父目录存在即可。
        let canonical = validate_export_output_path(candidate.to_str().unwrap())
            .expect("temp dir export path should validate");
        assert!(canonical.is_absolute());
        assert_eq!(canonical.extension().and_then(|e| e.to_str()), Some("md"));
    }
}

#[cfg(test)]
mod session_search_tests {
    use super::*;

    fn write_temp_session(name: &str, content: &str) -> PathBuf {
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, content).expect("写临时会话文件");
        path
    }

    #[test]
    fn session_search_text_covers_what_replay_shows() {
        let path = write_temp_session(
            "nezha-search-claude.jsonl",
            concat!(
                r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"帮我改一下登录页"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"好的，我先看 LOGIN 组件"}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"bash","input":"SECRET-TOOL-INPUT"}]}}"#,
                "\n",
            ),
        );
        let text = read_session_search_text(path.to_str().unwrap()).expect("读得到正文");
        assert!(text.contains("登录页"), "中文正文要能搜到");
        assert!(text.contains("login"), "存的是小写，大小写不敏感");
        assert!(
            !text.contains("secret-tool-input"),
            "工具调用不在回放里显示，也不该被搜到"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn session_search_text_caches_by_mtime() {
        let path = write_temp_session(
            "nezha-search-cache.jsonl",
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"第一版内容"}]}}"#,
        );
        let path_str = path.to_str().unwrap().to_string();
        assert!(read_session_search_text(&path_str)
            .unwrap()
            .contains("第一版内容"));

        // 改写文件（mtime 变）后要重新解析
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(&path, r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"第二版内容"}]}}"#).unwrap();
        let again = read_session_search_text(&path_str).unwrap();
        assert!(again.contains("第二版内容"), "改了文件要重解析");
        assert!(!again.contains("第一版内容"));
        std::fs::remove_file(&path).ok();
    }
}

#[cfg(test)]
mod replay_fallback_tests {
    use super::*;

    #[test]
    fn screen_snapshot_to_messages_strips_ansi_spinner_and_finds_user_turn() {
        let sample = concat!(
            "\u{1b}[2J\u{1b}[H✢ Clauding… (54s · ↓21.0k tokens · thinking)\n",
            "────────────────────────────────────────\n",
            "❯ 帮我加一个二级超跌提醒\n",
            "\n",
            "\u{1b}[32m⏺ 好的，我先查看现有通知脚本结构，再给出实现方案。\u{1b}[0m\n",
            "  第二行补充说明：以中证全指为准。\n",
            "────────────────────────────────────────\n",
            "  ⎿  Tip: Dynamic workflows let Claude write a script\n",
            "⏸ manual mode on · ? for shortcuts · esc to interrupt\n",
        );
        let msgs = screen_snapshot_to_messages(sample);
        assert!(!msgs.is_empty());
        for m in &msgs {
            for c in &m.content {
                if let SessionContent::Text { text } = c {
                    assert!(!text.contains('\u{1b}'), "不得残留 ANSI 码");
                    assert!(!text.contains("Tip:"), "不得残留 Tip 提示行");
                    assert!(!text.contains("Clauding"), "不得残留转圈 spinner");
                }
            }
        }
        assert!(msgs.iter().any(|m| m.role == "user"));
        let joined: String = msgs.iter().flat_map(|m| m.content.iter()).map(|c| match c { SessionContent::Text { text } => text.as_str(), _ => "" }).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("帮我加一个二级超跌提醒"));
        assert!(joined.contains("查看现有通知脚本结构"));
        assert!(joined.contains("以中证全指为准"));
    }

    #[test]
    fn resolve_search_source_accepts_real_archive_copy_for_missing_original() {
        let real_dir = crate::session_archive::archive_dir_path().expect("home dir exists");
        std::fs::create_dir_all(&real_dir).unwrap();
        let probe_name = format!("probe-archive-fallback-{}.jsonl", std::process::id());
        let probe_path = real_dir.join(&probe_name);
        std::fs::write(&probe_path, "{\"type\":\"user\"}\n").unwrap();
        let fake_original = format!("/definitely/missing/claude/projects/slug/{probe_name}");
        let got = resolve_search_source_path_in(&fake_original, Some(&real_dir));
        let _ = std::fs::remove_file(&probe_path);
        assert!(got.is_ok(), "飞流归档目录在白名单内时，原文件缺失必须能解析到归档副本: {got:?}");
        assert_eq!(got.unwrap().file_name().unwrap().to_str().unwrap(), probe_name);
    }

    #[test]
    fn resolve_search_source_rejects_bad_names_and_skips_missing_gracefully() {
        let tmp = std::env::temp_dir().join(format!("nezha-search-na-{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        assert!(resolve_search_source_path_in("../../etc/passwd", Some(&tmp)).is_err());
        assert!(resolve_search_source_path_in("evil.txt", Some(&tmp)).is_err());
        // 原文件与归档均不存在时返回 Err，由 search_session_texts 的 continue 跳过而不中断整批
        assert!(resolve_search_source_path_in(&tmp.join("nope.jsonl").to_string_lossy(), Some(&tmp)).is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn session_modified_paths_extracts_recent_writes_dedupes_and_skips_errors() {
        use serde_json::{json, Value};
        let jsonl_lines = |values: &[Value]| {
            let mut s = values.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
            s.push('\n');
            s
        };
        let raw = jsonl_lines(&[
            json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":"w1","name":"Write","input":{"file_path":"/proj/src/a.ts","content":"a"}},
                {"type":"tool_use","id":"r1","name":"Read","input":{"file_path":"/proj/src/read-only.ts"}},
                {"type":"tool_use","id":"b1","name":"Bash","input":{"command":"echo hi"}}
            ]}}),
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"w1","is_error":false,"content":"ok"}
            ]}}),
            json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":"w2","name":"Edit","input":{"file_path":"src/relative.ts"}},
                {"type":"tool_use","id":"w3","name":"Edit","input":{"file_path":"/proj/src/fail.ts"}},
                {"type":"tool_use","id":"w4","name":"MultiEdit","input":{"file_path":"/proj/src/b.ts"}},
                {"type":"tool_use","id":"w5","name":"NotebookEdit","input":{"notebook_path":"/proj/nb/book.ipynb"}},
                {"type":"tool_use","id":"w6","name":"Write","input":{"file_path":"/proj//src///a.ts/"}}
            ]}}),
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"w3","is_error":true,"content":"permission denied"}
            ]}}),
            json!({"type":"assistant","isSidechain":true,"message":{"content":[
                {"type":"tool_use","id":"sub1","name":"Write","input":{"file_path":"/proj/src/sub-agent.ts"}}
            ]}}),
        ]);
        let out = extract_session_modified_paths_from_reader(raw.as_bytes(), 60);
        assert_eq!(
            out,
            vec![
                "/proj/src/sub-agent.ts",
                "/proj/src/a.ts",
                "/proj/nb/book.ipynb",
                "/proj/src/b.ts",
            ]
        );
    }

    #[test]
    fn session_modified_paths_not_limited_by_500_tool_calls_or_300_char_target() {
        use serde_json::{json, Value};
        let jsonl_lines = |values: &[Value]| {
            let mut s = values.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
            s.push('\n');
            s
        };
        let mut lines: Vec<serde_json::Value> = Vec::new();
        for i in 0..600 {
            lines.push(json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":format!("read{i}"),"name":"Read","input":{"file_path":format!("/proj/read/{i}.rs")}}
            ]}}));
        }
        let long_dir = "d".repeat(320);
        let long_file = format!("/proj/{long_dir}/deep.ts");
        lines.push(json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"late-edit","name":"Edit","input":{"file_path":long_file}}
        ]}}));
        lines.push(json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"cap-check","name":"Write","input":{"file_path":"/proj/first.ts"}}
        ]}}));
        let raw = jsonl_lines(&lines);
        let out = extract_session_modified_paths_from_reader(raw.as_bytes(), 10);
        assert_eq!(out, vec!["/proj/first.ts".to_string(), long_file]);
        assert_eq!(extract_session_modified_paths_from_reader(raw.as_bytes(), 0).len(), 0);
    }
}
