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
pub(crate) struct CodexSessionInfo {
    pub(crate) session_id: String,
    pub(crate) session_path: String,
}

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

    let has_codex_session = tm
        .codex_sessions
        .lock()
        .get(task_id)
        .map(|info| !info.session_id.is_empty() && !info.session_path.is_empty())
        .unwrap_or(false);

    if has_codex_session {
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

fn session_modified_at(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

// ── Codex 会话监视器 ──────────────────────────────────────────────────────────

fn codex_sessions_roots(project_path: &str) -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from(project_path).join(".codex").join("sessions")];
    if let Some(home) = crate::platform::home_dir() {
        let home_root = home.join(".codex").join("sessions");
        if !roots.iter().any(|root| root == &home_root) {
            roots.push(home_root);
        }
    }
    roots
}

fn collect_session_files_from_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for root in roots {
        collect_session_files(root, &mut files);
    }
    files
}

fn collect_session_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_session_files(&path, out);
            continue;
        }

        let is_rollout_jsonl = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
            .unwrap_or(false);

        if is_rollout_jsonl {
            out.push(path);
        }
    }
}

fn watch_codex_session(
    app: AppHandle,
    task_id: String,
    session_path: PathBuf,
    project_path: PathBuf,
) {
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
    let mut pending_confirmation_calls = HashSet::new();
    let mut awaiting_user_reply = false;

    while is_task_active(&app, &task_id) {
        if let Ok(lines) = read_session_lines_since(&session_path, &mut offset, &mut partial) {
            for line in lines {
                process_codex_session_line(
                    &app,
                    &task_id,
                    &line,
                    &project_path,
                    &mut waiting_for_user,
                    &mut pending_confirmation_calls,
                    &mut awaiting_user_reply,
                );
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

fn process_codex_session_line(
    app: &AppHandle,
    task_id: &str,
    line: &str,
    project_path: &Path,
    waiting_for_user: &mut bool,
    pending_confirmation_calls: &mut HashSet<String>,
    awaiting_user_reply: &mut bool,
) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };

    let event_type = value.get("type").and_then(serde_json::Value::as_str);
    let payload = value.get("payload");

    match event_type {
        Some("response_item") => {
            let payload_type = payload
                .and_then(|item| item.get("type"))
                .and_then(serde_json::Value::as_str);

            match payload_type {
                Some("function_call") => {
                    let name = payload
                        .and_then(|item| item.get("name"))
                        .and_then(serde_json::Value::as_str);
                    let call_id = payload
                        .and_then(|item| item.get("call_id"))
                        .and_then(serde_json::Value::as_str);
                    let arguments = payload
                        .and_then(|item| item.get("arguments"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");

                    if name == Some("request_user_input") {
                        *awaiting_user_reply = true;
                    } else if name
                        .map(|tool| tool_call_requires_confirmation(tool, arguments, project_path))
                        .unwrap_or(false)
                    {
                        if let Some(call_id) = call_id {
                            pending_confirmation_calls.insert(call_id.to_string());
                        } else {
                            *awaiting_user_reply = true;
                        }
                    }
                    sync_waiting_for_user(
                        app,
                        task_id,
                        waiting_for_user,
                        pending_confirmation_calls,
                        *awaiting_user_reply,
                    );
                }
                Some("function_call_output") => {
                    if let Some(call_id) = payload
                        .and_then(|item| item.get("call_id"))
                        .and_then(serde_json::Value::as_str)
                    {
                        pending_confirmation_calls.remove(call_id);
                    }

                    let output = payload
                        .and_then(|item| item.get("output"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    if output.starts_with("aborted by user after") {
                        *awaiting_user_reply = true;
                    }
                    sync_waiting_for_user(
                        app,
                        task_id,
                        waiting_for_user,
                        pending_confirmation_calls,
                        *awaiting_user_reply,
                    );
                }
                Some("custom_tool_call") => {
                    let status = payload
                        .and_then(|item| item.get("status"))
                        .and_then(serde_json::Value::as_str);
                    let call_id = payload
                        .and_then(|item| item.get("call_id"))
                        .and_then(serde_json::Value::as_str);

                    if matches!(status, Some("completed") | Some("failed")) {
                        if let Some(call_id) = call_id {
                            pending_confirmation_calls.remove(call_id);
                        }
                        sync_waiting_for_user(
                            app,
                            task_id,
                            waiting_for_user,
                            pending_confirmation_calls,
                            *awaiting_user_reply,
                        );
                    }
                }
                Some("message") => {
                    let role = payload
                        .and_then(|item| item.get("role"))
                        .and_then(serde_json::Value::as_str);
                    if role == Some("user") {
                        *awaiting_user_reply = false;
                    } else if role == Some("assistant")
                        && assistant_message_requests_user_input(payload)
                    {
                        *awaiting_user_reply = true;
                    }
                    sync_waiting_for_user(
                        app,
                        task_id,
                        waiting_for_user,
                        pending_confirmation_calls,
                        *awaiting_user_reply,
                    );
                }
                _ => {}
            }
        }
        Some("event_msg") => {
            let payload_type = payload
                .and_then(|item| item.get("type"))
                .and_then(serde_json::Value::as_str);
            if payload_type == Some("user_message") {
                *awaiting_user_reply = false;
                sync_waiting_for_user(
                    app,
                    task_id,
                    waiting_for_user,
                    pending_confirmation_calls,
                    *awaiting_user_reply,
                );
            }
        }
        _ => {}
    }
}

fn sync_waiting_for_user(
    app: &AppHandle,
    task_id: &str,
    waiting_for_user: &mut bool,
    pending_confirmation_calls: &HashSet<String>,
    awaiting_user_reply: bool,
) {
    let next_waiting = awaiting_user_reply || !pending_confirmation_calls.is_empty();
    if *waiting_for_user == next_waiting {
        return;
    }

    *waiting_for_user = next_waiting;
    emit_active_task_status(
        app,
        task_id,
        if next_waiting {
            "input_required"
        } else {
            "running"
        },
    );
}

// ── 权限判断 ──────────────────────────────────────────────────────────────────

fn tool_call_requires_confirmation(name: &str, arguments: &str, project_path: &Path) -> bool {
    match name {
        "exec_command" => exec_command_requires_confirmation(arguments),
        "apply_patch" => apply_patch_requires_confirmation(arguments, project_path),
        _ => false,
    }
}

fn exec_command_requires_confirmation(arguments: &str) -> bool {
    let Ok(args) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return false;
    };

    if args
        .get("sandbox_permissions")
        .and_then(serde_json::Value::as_str)
        == Some("require_escalated")
    {
        return true;
    }

    let Some(cmd) = args.get("cmd").and_then(serde_json::Value::as_str) else {
        return false;
    };

    !looks_like_read_only_command(cmd)
}

fn looks_like_read_only_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || contains_shell_redirection(trimmed) {
        return false;
    }

    trimmed
        .split(|c| matches!(c, ';' | '|' | '&' | '\n'))
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .all(is_read_only_segment)
}

fn contains_shell_redirection(cmd: &str) -> bool {
    cmd.contains(" >")
        || cmd.contains(">>")
        || cmd.contains("<<")
        || cmd.contains(" 2>")
        || cmd.starts_with('>')
        || cmd.contains("| tee")
}

fn is_read_only_segment(segment: &str) -> bool {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    let Some(command) = tokens.first().copied() else {
        return true;
    };

    match command {
        "pwd" | "ls" | "rg" | "grep" | "cat" | "head" | "tail" | "wc" | "stat" | "which"
        | "type" | "uname" | "date" | "ps" | "env" | "printenv" | "echo" | "printf"
        | "Get-Location" | "Get-ChildItem" | "Get-Content" | "Select-String" | "Get-Process"
        | "Get-Date" | "Get-Command" | "Test-Path" | "Resolve-Path" | "Where-Object"
        | "Measure-Object" | "Sort-Object" | "Select-Object" => true,
        "sed" => {
            tokens.iter().any(|token| *token == "-n")
                && !tokens.iter().any(|token| token.starts_with("-i"))
        }
        "find" => !tokens
            .iter()
            .any(|token| matches!(*token, "-delete" | "-exec" | "-ok")),
        "git.exe" => matches!(
            tokens.get(1).copied(),
            Some("status")
                | Some("diff")
                | Some("show")
                | Some("log")
                | Some("branch")
                | Some("rev-parse")
                | Some("remote")
        ),
        "git" => matches!(
            tokens.get(1).copied(),
            Some("status")
                | Some("diff")
                | Some("show")
                | Some("log")
                | Some("branch")
                | Some("rev-parse")
                | Some("remote")
        ),
        _ => false,
    }
}

fn apply_patch_requires_confirmation(arguments: &str, project_path: &Path) -> bool {
    arguments.lines().any(|line| {
        extract_patch_path(line)
            .map(|path| patch_target_requires_confirmation(path, project_path))
            .unwrap_or(false)
    })
}

fn extract_patch_path(line: &str) -> Option<&str> {
    line.strip_prefix("*** Add File: ")
        .or_else(|| line.strip_prefix("*** Update File: "))
        .or_else(|| line.strip_prefix("*** Delete File: "))
        .or_else(|| line.strip_prefix("*** Move to: "))
        .map(str::trim)
}

fn patch_target_requires_confirmation(path: &str, project_path: &Path) -> bool {
    let target = Path::new(path);
    if !target.is_absolute() {
        return false;
    }

    let temp_dir = std::env::temp_dir();
    !target.starts_with(project_path) && !target.starts_with(&temp_dir)
}

fn assistant_message_requests_user_input(payload: Option<&serde_json::Value>) -> bool {
    let Some(payload) = payload else {
        return false;
    };

    let phase = payload.get("phase").and_then(serde_json::Value::as_str);
    if !matches!(phase, Some("final") | Some("final_answer")) {
        return false;
    }

    let Some(content) = payload.get("content").and_then(serde_json::Value::as_array) else {
        return false;
    };

    let text = content
        .iter()
        .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str))
        .collect::<String>();
    let text = text.trim();

    text.ends_with('?') || text.ends_with('？')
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
            let Ok(metadata) = entry.metadata() else { continue };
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
/// 进程顶爆；调用方用 BufReader 逐行喂进来。格式探测看前 10 个非空行，探完接回迭代器继续。
fn parse_session_messages<I, S>(lines: I) -> Vec<SessionMessage>
where
    I: Iterator<Item = S>,
    S: AsRef<str>,
{
    let mut non_empty = lines.filter(|l| !l.as_ref().trim().is_empty());
    let head: Vec<S> = non_empty.by_ref().take(10).collect();
    let head_refs: Vec<&str> = head.iter().map(|s| s.as_ref()).collect();
    let kimi_format = is_kimi_format(&head_refs);
    let codex_format = is_codex_format(&head_refs);
    let all = head.into_iter().chain(non_empty);
    let mut messages = if kimi_format {
        parse_kimi_session(all)
    } else if codex_format {
        parse_codex_session(all)
    } else {
        parse_claude_session(all)
    };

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
    // 读文件 + 解析是阻塞活，别压在异步运行时上
    tokio::task::spawn_blocking(move || {
        let file = File::open(&session_path).map_err(|e| e.to_string())?;
        let lines = BufReader::new(file).lines().map_while(Result::ok);
        Ok(parse_session_messages(lines))
    })
    .await
    .map_err(|e| format!("read_session_messages panicked: {e}"))?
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

fn session_text_cache() -> &'static parking_lot::Mutex<std::collections::HashMap<String, (u64, String)>> {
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
    // Codex 既可能在家目录，也可能在项目内的 .codex/sessions 下。
    if canonical.ancestors().any(|dir| {
        dir.file_name().and_then(|name| name.to_str()) == Some("sessions")
            && dir
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                == Some(".codex")
    }) {
        return true;
    }
    let global_roots = [
        crate::platform::home_dir().map(|home| home.join(".claude").join("projects")),
        kimi_sessions_root(),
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
            let canonical = validate_session_search_path(&path)?;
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

fn is_codex_format(lines: &[&str]) -> bool {
    for line in lines.iter().take(10) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
            match val.get("type").and_then(|v| v.as_str()) {
                Some("session_meta") | Some("event_msg") => return true,
                _ => {}
            }
        }
    }
    false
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

fn parse_claude_session<S: AsRef<str>>(
    lines: impl IntoIterator<Item = S>,
) -> Vec<SessionMessage> {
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
        Some(serde_json::Value::String(s))
            if !s.trim().is_empty() && !is_plumbing_user_text(s) =>
        {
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

fn parse_codex_session<S: AsRef<str>>(
    lines: impl IntoIterator<Item = S>,
) -> Vec<SessionMessage> {
    let mut messages: Vec<SessionMessage> = Vec::new();

    for line in lines {
        let line = line.as_ref();
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let event_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = val.get("payload");

        match event_type {
            "event_msg" => {
                let payload_type = payload
                    .and_then(|p| p.get("type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if payload_type == "user_message" {
                    let text = payload
                        .and_then(|p| p.get("message"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !text.trim().is_empty() {
                        messages.push(SessionMessage {
                            role: "user".to_string(),
                            content: vec![SessionContent::Text {
                                text: text.to_string(),
                            }],
                        });
                    }
                }
            }
            "response_item" => {
                let payload_type = payload
                    .and_then(|p| p.get("type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                match payload_type {
                    "message" => {
                        let role = payload
                            .and_then(|p| p.get("role"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if role != "assistant" {
                            continue;
                        }
                        let parts: Vec<SessionContent> = payload
                            .and_then(|p| p.get("content"))
                            .and_then(|v| v.as_array())
                            .map(|blocks| {
                                blocks
                                    .iter()
                                    .filter_map(|b| {
                                        let t = b.get("type").and_then(|v| v.as_str())?;
                                        if matches!(t, "output_text" | "text") {
                                            let text = b.get("text").and_then(|v| v.as_str())?;
                                            if !text.trim().is_empty() {
                                                return Some(SessionContent::Text {
                                                    text: text.to_string(),
                                                });
                                            }
                                        }
                                        None
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !parts.is_empty() {
                            if messages.last().map(|m| m.role.as_str()) == Some("assistant") {
                                messages.last_mut().unwrap().content.extend(parts);
                            } else {
                                messages.push(SessionMessage {
                                    role: "assistant".to_string(),
                                    content: parts,
                                });
                            }
                        }
                    }
                    "function_call" => {
                        let call_id = payload
                            .and_then(|p| p.get("call_id"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = payload
                            .and_then(|p| p.get("name"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let raw = payload
                            .and_then(|p| p.get("arguments"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("{}");
                        let input = serde_json::from_str::<serde_json::Value>(raw)
                            .ok()
                            .and_then(|v| serde_json::to_string_pretty(&v).ok())
                            .unwrap_or_else(|| raw.to_string());
                        let part = SessionContent::ToolUse {
                            id: call_id,
                            name,
                            input,
                        };
                        if messages.last().map(|m| m.role.as_str()) == Some("assistant") {
                            messages.last_mut().unwrap().content.push(part);
                        } else {
                            messages.push(SessionMessage {
                                role: "assistant".to_string(),
                                content: vec![part],
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    messages
}

// ── Kimi wire.jsonl 解析 ──────────────────────────────────────────────────────

/// 探测 Kimi Code 的 wire.jsonl：第一行是 `{"type":"metadata","protocol_version":…}`，
/// 事件流以 `turn.prompt` / `context.append_loop_event` 为单位。
/// 与 codex 的 `session_meta` 不重叠，两家都不会误判。
fn is_kimi_format(lines: &[&str]) -> bool {
    for line in lines.iter().take(10) {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val.get("type").and_then(|v| v.as_str()) {
            // "metadata" 这个词太泛，必须带上 protocol_version 才算 kimi
            Some("metadata") if val.get("protocol_version").is_some() => return true,
            Some("turn.prompt") | Some("context.append_loop_event") => return true,
            _ => {}
        }
    }
    false
}

/// 解析 kimi 的 `agents/<main>/wire.jsonl`。
///
/// - user 侧取 `turn.prompt`（一轮一条）。kimi 往里注入的 system-reminder 只走
///   `context.append_message`，不会混进 turn.prompt，所以这里不用再过滤 origin。
/// - assistant 侧把 `content.part` 的 text 分片**累积**起来，到 `step.end` 才成一条：
///   同一段回复会被拆成多个分片，不合并就会碎成几十条。
/// - 工具调用与思考块在这里保留、到 `read_session_messages` 出口统一丢掉，与另两种格式一致。
fn parse_kimi_session<S: AsRef<str>>(
    lines: impl IntoIterator<Item = S>,
) -> Vec<SessionMessage> {
    let mut messages: Vec<SessionMessage> = Vec::new();
    let mut pending: Vec<(String, String)> = Vec::new();

    for line in lines {
        let line = line.as_ref();
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "turn.prompt" => {
                flush_kimi_parts(&mut messages, &mut pending);
                if let Some(text) = kimi_prompt_text(&val) {
                    messages.push(SessionMessage {
                        role: "user".to_string(),
                        content: vec![SessionContent::Text { text }],
                    });
                }
            }
            "context.append_loop_event" => {
                let Some(event) = val.get("event") else { continue };
                match event.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "content.part" => {
                        let Some(part) = event.get("part") else { continue };
                        if part.get("type").and_then(|v| v.as_str()) != Some("text") {
                            continue;
                        }
                        let Some(text) = part.get("text").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        if text.is_empty() {
                            continue;
                        }
                        let uuid = event
                            .get("stepUuid")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        // 同一个 step 的分片续在同一段后面（文件里实测每步最多一个分片，
                        // 但按协议分片可以是多个）
                        match pending.last_mut() {
                            Some((u, t)) if *u == uuid => t.push_str(text),
                            _ => pending.push((uuid, text.to_string())),
                        }
                    }
                    "step.end" => flush_kimi_parts(&mut messages, &mut pending),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // 被 ctrl-c / 退出截断的最后一轮没有 step.end，尾巴不能丢
    flush_kimi_parts(&mut messages, &mut pending);
    messages
}

fn flush_kimi_parts(messages: &mut Vec<SessionMessage>, pending: &mut Vec<(String, String)>) {
    for (_, text) in pending.drain(..) {
        if text.trim().is_empty() {
            continue;
        }
        messages.push(SessionMessage {
            role: "assistant".to_string(),
            content: vec![SessionContent::Text { text }],
        });
    }
}

/// 一轮的提示词文本。`origin.kind` 区分来源：
/// - `user`：用户自己打的（斜杠命令也是它，`/xxx` 会原样留在文本里）；
/// - `skill_activation`：技能激活，文本是展开后的技能全文（实测近 1 万字），
///   换成 `/<技能名>` —— 那才是回放里该看到的东西；
/// - `system_trigger` 等：定时/系统触发，加前缀标出来，免得看不出是机器说的。
fn kimi_prompt_text(val: &serde_json::Value) -> Option<String> {
    let text: String = val
        .get("input")?
        .as_array()?
        .iter()
        .filter(|p| p.get("type").and_then(|v| v.as_str()) == Some("text"))
        .filter_map(|p| p.get("text").and_then(|v| v.as_str()))
        .collect();
    if text.trim().is_empty() {
        return None;
    }

    let origin = val.get("origin");
    let kind = origin
        .and_then(|o| o.get("kind"))
        .and_then(|v| v.as_str())
        .unwrap_or("user");
    Some(match kind {
        "user" => text,
        "skill_activation" => {
            let name = origin
                .and_then(|o| o.get("skillName"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let is_slash = origin.and_then(|o| o.get("trigger")).and_then(|v| v.as_str())
                == Some("user-slash");
            if is_slash {
                format!("/{}", name)
            } else {
                format!("[技能] {}", name)
            }
        }
        other => format!("[{}] {}", other, text),
    })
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
/// - canonicalize 后必须位于该 agent 允许的 session 根目录之内
///   （Claude: `~/.claude/projects/<encoded-project>/`；
///    Codex: `<project_path>/.codex/sessions/` 或 `~/.codex/sessions/`）
///
/// 这一关把死路径遍历——任意 `*.jsonl` 文件都不能被读取。
pub(crate) fn validate_session_path(
    session_path: &str,
    project_path: &str,
    is_codex: bool,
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

    // kimi 的会话不按项目分目录（`wd_<name>_<hash>` 是路径哈希），项目归属看会话目录里
    // state.json 的 cwd，所以单独判，不能塞进下面按项目列根的循环里。
    if let Some(root) = kimi_sessions_root().and_then(|p| p.canonicalize().ok()) {
        if canonical.starts_with(&root) {
            return validate_kimi_session(&canonical, project_path);
        }
    }

    let allowed_roots: Vec<PathBuf> = if is_codex {
        codex_sessions_roots(project_path)
            .into_iter()
            .filter_map(|p| p.canonicalize().ok())
            .collect()
    } else {
        claude_sessions_dir_for_project(project_path)
            .and_then(|p| p.canonicalize().ok())
            .into_iter()
            .collect()
    };

    if allowed_roots.is_empty() {
        return Err("No allowed session roots are available for this agent".into());
    }
    if allowed_roots
        .iter()
        .any(|root| canonical.starts_with(root))
    {
        Ok(canonical)
    } else {
        Err(format!(
            "Session path is outside allowed session roots: {}",
            canonical.display()
        ))
    }
}

/// kimi 会话的项目归属：会话目录里 state.json 的 `cwd` 就是 CLI 自己记下的工作目录。
/// 取不到 state.json（老版本 / 目录被搬动）时只认「在 kimi 会话根下」——
/// 路径本来就是我们自己的绑定逻辑写进任务的，不必因为缺个字段就拒掉回放。
fn validate_kimi_session(canonical: &Path, project_path: &str) -> Result<PathBuf, String> {
    let cwd = canonical
        .parent()
        .and_then(|p| p.parent())
        .map(|dir| dir.join("state.json"))
        .and_then(|state| fs::read_to_string(state).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get("cwd").and_then(|c| c.as_str()).map(str::to_string));

    match cwd {
        Some(cwd) if same_path(&cwd, project_path) => Ok(canonical.to_path_buf()),
        None => Ok(canonical.to_path_buf()),
        Some(other) => Err(format!("Session belongs to another project: {}", other)),
    }
}

/// 两边都尽量规范化再比，避开软链与结尾斜杠的差异。
fn same_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| Path::new(s).canonicalize().unwrap_or_else(|_| PathBuf::from(s));
    norm(a) == norm(b)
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

    let messages = if is_kimi_format(&line_refs) {
        parse_kimi_session(&line_refs)
    } else if is_codex_format(&line_refs) {
        parse_codex_session(&line_refs)
    } else {
        parse_claude_session(&line_refs)
    };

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
/// - tool_result：上游 parse_codex_session / parse_claude_session 已不会输出。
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

fn find_codex_session_file(session_id: &str, project_path: &str) -> Option<PathBuf> {
    let suffix = format!("-{}.jsonl", session_id);
    let files = collect_session_files_from_roots(&codex_sessions_roots(project_path));
    files
        .into_iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.ends_with(&suffix))
                .unwrap_or(false)
        })
        .max_by_key(|p| session_modified_at(p))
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
    if is_uuid_like(&id) { Some(id) } else { None }
}

/// 从 Codex 的 `/status` 输出中提取 Session ID。
/// 输出示例: "│  Session:                     019d247a-2a83-76f3-b5c6-e4a59955af3f  │"
///
/// Codex renders /status using cursor-positioning escape sequences, which collapse
/// multiple lines into one after ANSI stripping (same issue as Claude Code).
/// Use find() instead of line-by-line matching to handle both cases.
fn extract_codex_status_session_id(output: &str) -> Option<String> {
    let clean = strip_ansi(output);
    // 先过滤掉盒状边框字符，再用 find() 搜索 "Session:" 关键词，
    // 避免光标定位序列导致多行塌缩成一行后 lines() 无法匹配的问题
    let stripped: String = clean
        .chars()
        .filter(|c| !matches!(*c, '│' | '╭' | '╰' | '─' | '╮' | '╯' | '├' | '┤'))
        .collect();
    let pos = stripped.find("Session:")?;
    let after = stripped[pos + "Session:".len()..].trim_start();
    let id: String = after
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
        .collect();
    if is_uuid_like(&id) { Some(id) } else { None }
}

/// 轮询最多 5 秒，直到会话文件出现。
fn wait_for_session_file(session_id: &str, project_path: &str, is_codex: bool) -> Option<PathBuf> {
    for _ in 0..50 {
        let path = if is_codex {
            find_codex_session_file(session_id, project_path)
        } else {
            find_claude_session_file(session_id, project_path)
        };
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
    is_codex: bool,
) {
    let path = match wait_for_session_file(session_id, project_path, is_codex) {
        Some(p) => p,
        None => return,
    };
    let path_string = path.to_string_lossy().into_owned();

    if !claim_session_path(app, &path_string) {
        return;
    }

    if is_codex {
        let tm = app.state::<TaskManager>();
        tm.codex_sessions.lock().insert(
            task_id.to_string(),
            CodexSessionInfo {
                session_id: session_id.to_string(),
                session_path: path_string.clone(),
            },
        );
    } else {
        let tm = app.state::<TaskManager>();
        tm.claude_sessions.lock().insert(
            task_id.to_string(),
            ClaudeSessionInfo {
                session_id: session_id.to_string(),
                session_path: path_string.clone(),
                is_placeholder: false,
            },
        );
    }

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
    if is_codex {
        let pp = PathBuf::from(project_path);
        thread::spawn(move || watch_codex_session(app_clone, tid, path, pp));
    } else {
        thread::spawn(move || watch_claude_session(app_clone, tid, path));
    }
}

/// 监听 PTY 输出流，通过 `/status` 响应获取 Session ID。
/// Claude 启动后 1.5 秒发送 `/status`；Codex 则在收到首个输出后再等待 1 秒，
/// 避免 session 尚未创建时过早查询。
fn should_send_status_command(
    status_sent: bool,
    is_codex: bool,
    start_elapsed: Duration,
    first_output_elapsed: Option<Duration>,
) -> bool {
    if status_sent {
        return false;
    }

    if is_codex {
        first_output_elapsed
            .map(|elapsed| elapsed >= Duration::from_secs(1))
            .unwrap_or(false)
            // 兜底：若 Codex 长时间无输出，也不要无限等待
            || start_elapsed >= Duration::from_secs(8)
    } else {
        start_elapsed >= Duration::from_millis(1500)
    }
}

fn send_status_command(app: &AppHandle, task_id: &str, is_codex: bool) {
    if is_codex {
        // Codex 有自动补全菜单，需先输入 /status 触发菜单，
        // 再延迟发送 \r 选中执行；两次写入之间释放锁，避免长时间持锁
        {
            let tm = app.state::<TaskManager>();
            let mut writers = tm.pty_writers.lock();
            if let Some(writer) = writers.get_mut(task_id) {
                let _ = writer.write_all(b"/status");
                let _ = writer.flush();
            }
        }
        thread::sleep(Duration::from_millis(100));
        {
            let tm = app.state::<TaskManager>();
            let mut writers = tm.pty_writers.lock();
            if let Some(writer) = writers.get_mut(task_id) {
                let _ = writer.write_all(b"\r");
                let _ = writer.flush();
            }
        }
    } else {
        let tm = app.state::<TaskManager>();
        let mut writers = tm.pty_writers.lock();
        if let Some(writer) = writers.get_mut(task_id) {
            let _ = writer.write_all(b"/status\r");
            let _ = writer.flush();
        }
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
/// Claude 启动后 1.5 秒发送 `/status`；Codex 则在收到首个输出后再等待 1 秒，
/// 避免 session 尚未创建时过早查询。
///
/// 当 `pre_session_id` 为 `Some` 时（Claude >= 2.1.87），跳过 `/status` 发现，
/// 直接使用预置 session id 注册会话文件。若文件在超时内未出现，自动回退到 `/status` 流程。
pub(crate) fn spawn_status_session_watcher(
    app: AppHandle,
    task_id: String,
    project_path: String,
    is_codex: bool,
    rx: mpsc::Receiver<String>,
    pre_session_id: Option<String>,
    prompt_empty: bool,
) {
    // ── Claude 空 prompt 快速路径：session id 已知，文件 lazy 等 ──
    // 空 prompt 启动时 Claude 进入 REPL，要等用户实际发出首条消息才落盘 session 文件，
    // 走标准路径 wait_for_session_file 必然超时；这里直接用预生成 UUID 立刻广播，
    // 后台再无限等文件出现后 attach 监听。
    if let Some(ref sid) = pre_session_id {
        if !is_codex && prompt_empty {
            spawn_claude_lazy_session_attach(app, task_id, sid.clone(), project_path);
            return;
        }
    }

    // ── Claude >= 2.1.87 快速路径：预置 session id，不发 /status ──
    if let Some(ref sid) = pre_session_id {
        if !is_codex {
            let app2 = app.clone();
            let tid2 = task_id.clone();
            let pp2 = project_path.clone();
            let sid2 = sid.clone();
            thread::spawn(move || {
                // 等待 Claude 创建 session 文件，最长 10 秒
                register_and_watch_session(&app2, &tid2, &sid2, &pp2, false);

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
                run_status_session_watcher(app2, tid2, pp2, false, rx);
            });
            return;
        }
    }

    // ── 原始路径：Codex 或 Claude < 2.1.87 ──
    thread::spawn(move || {
        run_status_session_watcher(app, task_id, project_path, is_codex, rx);
    });
}

/// 旧的 /status 轮询流程：Codex 始终走此路径，Claude < 2.1.87 也走此路径。
fn run_status_session_watcher(
    app: AppHandle,
    task_id: String,
    project_path: String,
    is_codex: bool,
    rx: mpsc::Receiver<String>,
) {
        let start_time = Instant::now();
        let mut status_sent = false;
        let mut status_sent_at: Option<Instant> = None;
        let mut status_send_count: u32 = 0;
        let mut first_output_at = None;
        let mut accumulated = String::new();
        // 发送 /status 后的独立缓冲，避免大量输出将 /status 响应挤出裁剪窗口
        let mut status_response_buf = String::new();
        let mut collecting_response = false;

        loop {
            if !is_task_active(&app, &task_id) {
                break;
            }

            let should_send_status = should_send_status_command(
                status_sent,
                is_codex,
                start_time.elapsed(),
                first_output_at.map(|instant: Instant| instant.elapsed()),
            );

            // 首次发送或重试：若已发送但 3 秒内未提取到 Session ID，则再发一次。
            // Codex 在 session 创建前 /status 不含 Session 字段，需要在任务真正开始后重试。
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
                send_status_command(&app, &task_id, is_codex);
            }

            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(chunk) => {
                    if is_codex && first_output_at.is_none() {
                        first_output_at = Some(Instant::now());
                    }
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

                    let session_id = if is_codex {
                        extract_codex_status_session_id(&status_response_buf)
                            .or_else(|| extract_codex_status_session_id(&accumulated))
                    } else {
                        extract_claude_status_session_id(&status_response_buf)
                            .or_else(|| extract_claude_status_session_id(&accumulated))
                    };

                    if let Some(sid) = session_id {
                        register_and_watch_session(&app, &task_id, &sid, &project_path, is_codex);
                        // Claude Code 的 /status 以全屏面板形式展示，需发送 ESC 关闭；
                        // Codex 无此面板，无需处理
                        if !is_codex {
                            let tm = app.state::<TaskManager>();
                            let mut writers = tm.pty_writers.lock();
                            if let Some(writer) = writers.get_mut(&task_id) {
                                let _ = writer.write_all(b"\x1b");
                                let _ = writer.flush();
                            }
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
    is_codex: bool,
) {
    thread::spawn(move || {
        register_and_watch_session(&app, &task_id, &session_id, &project_path, is_codex);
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
    is_codex: bool,
    output_path: String,
    task_meta: ExportTaskMeta,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        export_session_markdown_inner(
            &session_path,
            &project_path,
            is_codex,
            &output_path,
            &task_meta,
        )
    })
    .await
    .map_err(|e| format!("Join error: {}", e))?
}

fn export_session_markdown_inner(
    session_path: &str,
    project_path: &str,
    is_codex: bool,
    output_path: &str,
    meta: &ExportTaskMeta,
) -> Result<(), String> {
    let canonical = validate_session_path(session_path, project_path, is_codex)?;
    let canonical_out = validate_export_output_path(output_path)?;

    let metadata = fs::metadata(&canonical)
        .map_err(|e| format!("Cannot read session metadata: {}", e))?;
    if metadata.len() > MAX_SESSION_BYTES_FOR_EXPORT {
        return Err(format!(
            "Session file is too large to export ({} MB > {} MB limit)",
            metadata.len() / 1024 / 1024,
            MAX_SESSION_BYTES_FOR_EXPORT / 1024 / 1024
        ));
    }

    // 按行读取 JSONL：避免 `read_to_string` 的整段 String 与行切片双份持有。
    // 导出文件有大小上限，这里保留逐行 I/O 错误并集中收集，内存占用有界。
    let session_file = File::open(&canonical)
        .map_err(|e| format!("Cannot open session file: {}", e))?;
    let mut lines: Vec<String> = Vec::new();
    for line in BufReader::new(session_file).lines() {
        let line = line.map_err(|e| format!("Cannot read session file: {}", e))?;
        if !line.trim().is_empty() {
            lines.push(line);
        }
    }
    let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let messages = if is_kimi_format(&line_refs) {
        parse_kimi_session(&line_refs)
    } else if is_codex_format(&line_refs) {
        parse_codex_session(&line_refs)
    } else {
        parse_claude_session(&line_refs)
    };

    // 直接写到 BufWriter，避免先构建一整段 Markdown String 再 write。
    let out_file = File::create(&canonical_out)
        .map_err(|e| format!("Cannot create markdown file: {}", e))?;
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
    writeln!(out, "- **Created**: {}", format_timestamp_ms(meta.created_at))?;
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
            writeln!(
                out,
                "- **Failure reason**: {}",
                sanitize_md_inline(reason)
            )?;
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
        assert!(is_allowed_session_search_path(Path::new(
            "/tmp/project/.codex/sessions/2026/10/session.jsonl"
        )));
        assert!(!is_allowed_session_search_path(Path::new(
            "/tmp/project/.codex/other/session.jsonl"
        )));
        assert!(!is_allowed_session_search_path(Path::new(
            "/tmp/project/.codex/sessions/session.txt"
        )));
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
        assert_eq!(extract_claude_status_session_id("no session info here"), None);
    }

    #[test]
    fn extract_codex_status_session_id_from_status_output() {
        let output = "\r\n│  Session:                     019d247a-2a83-76f3-b5c6-e4a59955af3f                                │\r\n";
        assert_eq!(
            extract_codex_status_session_id(output),
            Some("019d247a-2a83-76f3-b5c6-e4a59955af3f".to_string())
        );
    }

    #[test]
    fn extract_codex_status_session_id_with_ansi() {
        let output = "\x1b[0m\r\n\u{2502}  Session:                     019d0a3e-3cf7-7513-b7de-e3e9bc6c7f4d  \u{2502}\r\n\x1b[0m";
        assert_eq!(
            extract_codex_status_session_id(output),
            Some("019d0a3e-3cf7-7513-b7de-e3e9bc6c7f4d".to_string())
        );
    }

    #[test]
    fn extract_codex_status_session_id_cursor_positioned() {
        // Codex renders /status using cursor-positioning sequences; after ANSI stripping
        // all content collapses onto one line with no \r\n separators — same as Claude Code.
        let output = "\x1b[1;1H  OpenAI Codex (v0.116.0)\x1b[3;1H  Session:                     019d28df-14c0-7d03-8209-07dd4ae22cd1\x1b[4;1H  Context window:  100% left";
        assert_eq!(
            extract_codex_status_session_id(output),
            Some("019d28df-14c0-7d03-8209-07dd4ae22cd1".to_string())
        );
    }

    #[test]
    fn extract_codex_status_session_id_returns_none_when_absent() {
        assert_eq!(extract_codex_status_session_id("no session info here"), None);
    }

    #[test]
    fn codex_status_waits_for_first_output_then_one_second() {
        assert!(!should_send_status_command(
            false,
            true,
            Duration::from_secs(2),
            None,
        ));
        assert!(!should_send_status_command(
            false,
            true,
            Duration::from_millis(2200),
            Some(Duration::from_millis(900)),
        ));
        assert!(should_send_status_command(
            false,
            true,
            Duration::from_millis(2200),
            Some(Duration::from_secs(1)),
        ));
    }

    #[test]
    fn codex_status_has_global_timeout_fallback() {
        assert!(should_send_status_command(
            false,
            true,
            Duration::from_secs(8),
            None,
        ));
    }

    #[test]
    fn claude_status_keeps_original_delay() {
        assert!(!should_send_status_command(
            false,
            false,
            Duration::from_millis(1499),
            None,
        ));
        assert!(should_send_status_command(
            false,
            false,
            Duration::from_millis(1500),
            None,
        ));
    }

    #[test]
    fn read_only_command_detection_is_conservative() {
        assert!(looks_like_read_only_command("pwd && rg -n session src"));
        assert!(looks_like_read_only_command(
            "sed -n '1,120p' src-tauri/src/lib.rs"
        ));
        assert!(!looks_like_read_only_command(
            "cargo test --manifest-path src-tauri/Cargo.toml"
        ));
        assert!(!looks_like_read_only_command("echo hello > out.txt"));
    }

    #[test]
    fn powershell_read_only_commands_are_treated_as_safe() {
        assert!(looks_like_read_only_command(
            "Get-ChildItem -Force | Select-String -Pattern session"
        ));
        assert!(looks_like_read_only_command(
            "Get-Content README.md | Select-Object -First 20"
        ));
        assert!(looks_like_read_only_command("git.exe status --short"));
    }

    #[test]
    fn exec_command_confirmation_detection_matches_escalation_and_write_commands() {
        assert!(exec_command_requires_confirmation(
            r#"{"cmd":"rg -n session src","sandbox_permissions":"require_escalated"}"#
        ));
        assert!(exec_command_requires_confirmation(
            r#"{"cmd":"cargo test --manifest-path src-tauri/Cargo.toml --lib"}"#
        ));
        assert!(!exec_command_requires_confirmation(
            r#"{"cmd":"git status --short"}"#
        ));
    }

    #[test]
    fn apply_patch_confirmation_detection_only_flags_external_absolute_paths() {
        let project_root = Path::new("/repo");

        assert!(!apply_patch_requires_confirmation(
            "*** Begin Patch\n*** Update File: src/main.rs\n*** End Patch",
            project_root,
        ));
        assert!(!apply_patch_requires_confirmation(
            "*** Begin Patch\n*** Update File: /repo/src/main.rs\n*** End Patch",
            project_root,
        ));
        assert!(apply_patch_requires_confirmation(
            "*** Begin Patch\n*** Update File: /tmp/outside.rs\n*** End Patch",
            project_root,
        ));
    }

    #[test]
    fn final_assistant_question_is_treated_as_input_required() {
        let payload = serde_json::json!({
            "role": "assistant",
            "phase": "final_answer",
            "content": [
                { "type": "output_text", "text": "继续按这个方案改吗？" }
            ]
        });

        assert!(assistant_message_requests_user_input(Some(&payload)));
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
        assert!(md.contains("- **Branch**: `feat/'branch` → `main`"), "{}", md);
        // failure reason 的换行被折叠成单空格，不破坏列表项
        assert!(md.contains("- **Failure reason**: first line second line"), "{}", md);
    }

    #[test]
    fn validate_export_output_path_rejects_relative_and_non_md() {
        assert!(validate_export_output_path("relative/path.md").is_err());
        assert!(validate_export_output_path("/tmp/notamd.txt").is_err());
    }

    #[test]
    fn validate_export_output_path_rejects_missing_parent() {
        // 极不可能存在的父目录
        assert!(validate_export_output_path(
            "/nonexistent-9c3a/__nezha_export_test__/out.md"
        )
        .is_err());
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

// ── Kimi 会话发现（延迟绑定）────────────────────────────────────────────────────

/// kimi 的 home：`KIMI_CODE_HOME` 优先，否则 `~/.kimi-code`（与 CLI 自身解析一致）。
pub(crate) fn kimi_home() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("KIMI_CODE_HOME") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    Some(crate::platform::home_dir()?.join(".kimi-code"))
}

fn kimi_sessions_root() -> Option<PathBuf> {
    Some(kimi_home()?.join("sessions"))
}

/// 主 agent 的 wire.jsonl。主 agent 的 id 不一定叫 `main`，以 state.json 的 agents 里
/// `type == "main"` 那条为准（本地实测都叫 main，取不到就回落到 main）。
fn kimi_wire_path(session_dir: &Path) -> PathBuf {
    let main_id = fs::read_to_string(session_dir.join("state.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| {
            v.get("agents")?.as_object()?.iter().find_map(|(id, a)| {
                (a.get("type").and_then(|t| t.as_str()) == Some("main")).then(|| id.clone())
            })
        })
        .unwrap_or_else(|| "main".to_string());
    session_dir.join("agents").join(main_id).join("wire.jsonl")
}

fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 从 `session_index.jsonl` 找"这次启动创建的"kimi 会话：按 workDir 匹配、createdAt 晚于
/// `since_ms`、取最新的一条。返回 (session_id, wire.jsonl 路径)。
/// session_id 就是会话目录名（形如 `session_<uuid>`），可直接喂给 `kimi --session`。
fn find_kimi_session(project_path: &str, since_ms: i64) -> Option<(String, PathBuf)> {
    let home = kimi_home()?;
    let content = fs::read_to_string(home.join("session_index.jsonl")).ok()?;
    let mut best: Option<(i64, String, PathBuf)> = None;
    for line in content.lines().rev() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("workDir").and_then(|x| x.as_str()) != Some(project_path) {
            continue;
        }
        let (Some(session_id), Some(session_dir)) = (
            v.get("sessionId").and_then(|x| x.as_str()),
            v.get("sessionDir").and_then(|x| x.as_str()),
        ) else {
            continue;
        };
        let dir = Path::new(session_dir);
        // 索引只保证追加顺序，真正的时间在 state.json 里；顺带确认目录确实存在
        let created = fs::read_to_string(dir.join("state.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|s| s.get("createdAt").and_then(|x| x.as_i64()))
            .unwrap_or(0);
        if created < since_ms {
            continue;
        }
        let wire = kimi_wire_path(dir);
        if best.as_ref().map(|(c, _, _)| created > *c).unwrap_or(true) {
            best = Some((created, session_id.to_string(), wire));
        }
    }
    best.map(|(_, id, wire)| (id, wire))
}

/// kimi 没有预置会话 id 的入口，`-c`（恢复最近）在多开时又会恢复错，所以只能延迟绑定：
/// spawn 后轮询索引，取「workDir 匹配 + createdAt 最新」的那条，回填到任务的会话表里。
pub(crate) fn spawn_kimi_session_watcher(app: AppHandle, task_id: String, project_path: String) {
    thread::spawn(move || {
        let since = epoch_ms() - 5_000; // 留一点写入/时钟抖动
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if let Some((session_id, wire_path)) = find_kimi_session(&project_path, since) {
                let path_string = wire_path.to_string_lossy().to_string();
                {
                    let tm = app.state::<TaskManager>();
                    tm.kimi_sessions.lock().insert(
                        task_id.clone(),
                        CodexSessionInfo {
                            session_id: session_id.clone(),
                            session_path: path_string.clone(),
                        },
                    );
                    tm.claimed_session_paths.lock().insert(path_string.clone());
                }
                let _ = app.emit(
                    "task-session",
                    serde_json::json!({
                        "task_id": task_id,
                        "session_id": session_id,
                        "session_path": path_string,
                    }),
                );
                spawn_kimi_status_watcher(app.clone(), task_id, wire_path);
                return;
            }
            thread::sleep(Duration::from_millis(1500));
        }
        eprintln!("[kimi] 60 秒内没在索引里找到 {project_path} 的新会话");
    });
}

// ── Kimi 状态推断 ──────────────────────────────────────────────────────────────

/// 一条 wire 事件对应什么任务状态（没有就是不改状态）。
/// kimi 没有 hook，只能靠这两个生命周期事件推：turn 开始 = 正在处理，turn 结束 = 有新回复。
fn kimi_status_from_event(line: &str) -> Option<&'static str> {
    let v = serde_json::from_str::<serde_json::Value>(line).ok()?;
    match v.get("type").and_then(|x| x.as_str()) {
        Some("agent.turn.started") => Some("running"),
        Some("agent.turn.ended") => Some("awaiting_review"),
        _ => None,
    }
}

/// 盯住 wire.jsonl 的增量：发出与 hook 通道同一个 `task-status` 事件，前端不必区分来源。
/// 从文件头开始读，所以恢复一条旧会话时会把当前状态一次补上（取最后一个状态）。
pub(crate) fn spawn_kimi_status_watcher(app: AppHandle, task_id: String, wire_path: PathBuf) {
    thread::spawn(move || {
        let mut offset: u64 = 0;
        let mut last: Option<&'static str> = None;
        loop {
            {
                let tm = app.state::<TaskManager>();
                if !tm.child_handles.lock().contains_key(&task_id) {
                    return; // 进程没了，收工
                }
            }
            if let Ok(mut f) = File::open(&wire_path) {
                let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                if len < offset {
                    offset = 0; // 文件被重建（新会话覆盖了同名路径）
                }
                if len > offset {
                    let mut buf = String::new();
                    if f.seek(SeekFrom::Start(offset)).is_ok() && f.read_to_string(&mut buf).is_ok() {
                        // 只推进到最后一个完整行：写盘写一半的行不能算，否则会永久跳过它
                        if let Some(cut) = buf.rfind('\n') {
                            let complete = &buf[..=cut];
                            offset += complete.len() as u64;
                            for line in complete.lines() {
                                let Some(status) = kimi_status_from_event(line) else {
                                    continue;
                                };
                                if last == Some(status) {
                                    continue;
                                }
                                last = Some(status);
                                crate::event_watcher::note_status(&task_id, status);
                                let _ = app.emit(
                                    "task-status",
                                    serde_json::json!({ "task_id": task_id, "status": status }),
                                );
                            }
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(1200));
        }
    });
}

/// kimi 的会话 id 就是 `session_<uuid>` 目录名。恢复前同时校验形状和路径边界，
/// 避免 Claude 的裸 UUID（或带路径分隔符的脏数据）被喂给 `kimi --session`。
fn is_kimi_session_id(session_id: &str) -> bool {
    let mut components = Path::new(session_id).components();
    session_id
        .strip_prefix("session_")
        .is_some_and(|suffix| !suffix.is_empty())
        && matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

/// 用 session_id（= 会话目录名）反查它的 wire.jsonl，不依赖 session_index.jsonl
/// —— 那个索引会被裁剪，而目录名本身就是 id。
pub(crate) fn kimi_wire_path_by_id(session_id: &str) -> Option<PathBuf> {
    if !is_kimi_session_id(session_id) {
        return None;
    }
    let root = kimi_sessions_root()?;
    for wd in fs::read_dir(&root).ok()?.flatten() {
        let dir = wd.path().join(session_id);
        if !dir.is_dir() {
            continue;
        }
        let wire = kimi_wire_path(&dir);
        if wire.is_file() {
            return Some(wire);
        }
    }
    None
}

/// 恢复 kimi 会话时只知道 session_id（会话目录名），用它反查 wire.jsonl 路径。
pub(crate) fn kimi_wire_path_for(session_id: &str) -> Option<PathBuf> {
    let home = kimi_home()?;
    let content = fs::read_to_string(home.join("session_index.jsonl")).ok()?;
    for line in content.lines().rev() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("sessionId").and_then(|x| x.as_str()) != Some(session_id) {
            continue;
        }
        let dir = Path::new(v.get("sessionDir").and_then(|x| x.as_str())?);
        let wire = kimi_wire_path(dir);
        return wire.is_file().then_some(wire);
    }
    None
}

/// 恢复前的单一入口：先拒绝其他 agent 的 id，再按目录反查（索引可能已被裁剪），
/// 最后才回落到索引。找不到就明确失败，不让 CLI 启动后才以「Session not found」退出。
pub(crate) fn kimi_resume_wire_path(session_id: &str) -> Result<PathBuf, String> {
    if !is_kimi_session_id(session_id) {
        return Err(format!(
            "Kimi 会话 ID 无效：{session_id}（应为 session_<uuid>，请检查是否混入了其他 agent 的会话记录）"
        ));
    }
    kimi_wire_path_by_id(session_id)
        .or_else(|| kimi_wire_path_for(session_id))
        .ok_or_else(|| format!("Kimi 会话不存在或已被清理：{session_id}"))
}

#[cfg(test)]
mod kimi_resume_tests {
    use super::is_kimi_session_id;

    #[test]
    fn accepts_only_single_session_prefixed_directory_names() {
        assert!(is_kimi_session_id(
            "session_574983a4-a249-4efe-bba1-e984be1ac5a7"
        ));
        assert!(!is_kimi_session_id("1a545ec9-6528-4fb6-ba9b-83b097325667"));
        assert!(!is_kimi_session_id("session_"));
        assert!(!is_kimi_session_id("session_foo/agents/main"));
        assert!(!is_kimi_session_id("../session_foo"));
        assert!(!is_kimi_session_id("/tmp/session_foo"));
    }
}

#[cfg(test)]
mod kimi_status_tests {
    use super::kimi_status_from_event;

    #[test]
    fn maps_turn_lifecycle_to_status() {
        assert_eq!(
            kimi_status_from_event(r#"{"type":"agent.turn.started","time":1}"#),
            Some("running")
        );
        assert_eq!(
            kimi_status_from_event(r#"{"type":"agent.turn.ended","time":2}"#),
            Some("awaiting_review")
        );
        // 其它事件与坏行都不改状态
        assert_eq!(kimi_status_from_event(r#"{"type":"usage.record"}"#), None);
        assert_eq!(kimi_status_from_event("写了一半的 {"), None);
    }
}

#[cfg(test)]
mod kimi_parse_tests {
    use super::*;

    /// 一行 wire 事件
    fn ev(v: serde_json::Value) -> String {
        v.to_string()
    }

    fn prompt(origin: &str, text: &str) -> String {
        ev(serde_json::json!({
            "type": "turn.prompt",
            "input": [{"type": "text", "text": text}],
            "origin": serde_json::from_str::<serde_json::Value>(origin).unwrap(),
            "time": 1000
        }))
    }

    fn part(step: &str, text: &str) -> String {
        ev(serde_json::json!({
            "type": "context.append_loop_event",
            "event": {
                "type": "content.part",
                "stepUuid": step,
                "part": {"type": "text", "text": text}
            }
        }))
    }

    fn think(step: &str) -> String {
        ev(serde_json::json!({
            "type": "context.append_loop_event",
            "event": {
                "type": "content.part",
                "stepUuid": step,
                "part": {"type": "think", "think": "自言自语"}
            }
        }))
    }

    fn step_end(step: &str) -> String {
        ev(serde_json::json!({
            "type": "context.append_loop_event",
            "event": {"type": "step.end", "stepUuid": step, "usage": {"output": 10}}
        }))
    }

    fn joined(parts: &[String]) -> Vec<SessionMessage> {
        let lines: Vec<&str> = parts.iter().map(String::as_str).collect();
        parse_kimi_session(&lines)
    }

    fn texts(messages: &[SessionMessage]) -> Vec<(String, String)> {
        messages
            .iter()
            .map(|m| {
                let text = m
                    .content
                    .iter()
                    .filter_map(|c| match c {
                        SessionContent::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                (m.role.clone(), text)
            })
            .collect()
    }

    #[test]
    fn detects_kimi_wire_not_codex_or_claude() {
        let kimi = [r#"{"type":"metadata","protocol_version":"1.5","created_at":1}"#.to_string()];
        let refs: Vec<&str> = kimi.iter().map(String::as_str).collect();
        assert!(is_kimi_format(&refs));
        // claude 的会话头是 summary/user 行，codex 是 session_meta —— 都不能被认成 kimi
        assert!(!is_kimi_format(&[r#"{"type":"summary","summary":"x"}"#]));
        assert!(!is_kimi_format(&[r#"{"type":"session_meta","payload":{}}"#]));
        // 只有 "metadata" 不算数：太泛
        assert!(!is_kimi_format(&[r#"{"type":"metadata","foo":1}"#]));
    }

    #[test]
    fn groups_step_fragments_into_one_reply() {
        // 同一 step 的多个分片要并成一条；换 step 就是另一条
        let messages = joined(&[
            prompt(r#"{"kind":"user"}"#, "你好"),
            part("s1", "前半"),
            part("s1", "后半"),
            step_end("s1"),
            part("s2", "第二段"),
            step_end("s2"),
        ]);
        assert_eq!(
            texts(&messages),
            vec![
                ("user".to_string(), "你好".to_string()),
                ("assistant".to_string(), "前半后半".to_string()),
                ("assistant".to_string(), "第二段".to_string()),
            ]
        );
    }

    #[test]
    fn injected_user_messages_are_absent_from_turn_prompts() {
        // 注入的 system-reminder 只走 context.append_message，不进 turn.prompt
        let injected = ev(serde_json::json!({
            "type": "context.append_message",
            "message": {
                "role": "user",
                "content": [{"type": "text", "text": "<system-reminder>今天是…</system-reminder>"}],
                "origin": {"kind": "injection"}
            }
        }));
        let messages = joined(&[prompt(r#"{"kind":"user"}"#, "真问题"), injected]);
        assert_eq!(texts(&messages), vec![("user".to_string(), "真问题".to_string())]);
    }

    #[test]
    fn skill_activation_renders_as_slash_command() {
        // 技能激活的正文是展开后的技能全文（近万字），回放里只该看到用户敲的那个斜杠命令
        let messages = joined(&[prompt(
            r#"{"kind":"skill_activation","skillName":"update-config","trigger":"user-slash"}"#,
            "<skill-loaded name=\"update-config\">…一万字…",
        )]);
        assert_eq!(texts(&messages), vec![("user".to_string(), "/update-config".to_string())]);
    }

    #[test]
    fn interrupted_tail_is_kept() {
        // ctrl-c 掉的最后一轮没有 step.end，已生成的部分不能丢
        let messages = joined(&[
            prompt(r#"{"kind":"user"}"#, "问题"),
            part("s1", "说到一半"),
        ]);
        assert_eq!(
            texts(&messages),
            vec![
                ("user".to_string(), "问题".to_string()),
                ("assistant".to_string(), "说到一半".to_string()),
            ]
        );
    }

    #[test]
    fn thinking_parts_are_not_replies() {
        let messages = joined(&[
            prompt(r#"{"kind":"user"}"#, "问题"),
            think("s1"),
            part("s1", "答案"),
            step_end("s1"),
        ]);
        assert_eq!(
            texts(&messages),
            vec![
                ("user".to_string(), "问题".to_string()),
                ("assistant".to_string(), "答案".to_string()),
            ]
        );
    }

    #[test]
    fn broken_lines_are_skipped() {
        let messages = joined(&[
            "写了一半的 {".to_string(),
            prompt(r#"{"kind":"user"}"#, "还在"),
            String::new(),
        ]);
        assert_eq!(texts(&messages), vec![("user".to_string(), "还在".to_string())]);
    }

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
        let path = write_temp_session("nezha-search-cache.jsonl", r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"第一版内容"}]}}"#);
        let path_str = path.to_str().unwrap().to_string();
        assert!(read_session_search_text(&path_str).unwrap().contains("第一版内容"));

        // 改写文件（mtime 变）后要重新解析
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(&path, r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"第二版内容"}]}}"#).unwrap();
        let again = read_session_search_text(&path_str).unwrap();
        assert!(again.contains("第二版内容"), "改了文件要重解析");
        assert!(!again.contains("第一版内容"));
        std::fs::remove_file(&path).ok();
    }
}
