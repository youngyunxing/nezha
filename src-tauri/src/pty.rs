use parking_lot::Mutex;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::session::{spawn_resume_session_watcher, spawn_status_session_watcher};
use crate::TaskManager;

const SESSION_WAIT_POLL: Duration = Duration::from_millis(50);
const SESSION_WAIT_MAX: Duration = Duration::from_millis(500);
const PTY_READ_BUFFER_SIZE: usize = 32 * 1024;
const PTY_EMIT_FLUSH_INTERVAL: Duration = Duration::from_millis(16);
const PTY_EMIT_MAX_BATCH_BYTES: usize = 64 * 1024;
/// 有界 channel 容量：满时 reader 线程阻塞，反压传播至 OS 内核 PTY 缓冲区，
/// 最终使写入进程（Claude）的 write() 系统调用阻塞，从源头限流。
const PTY_EMIT_CHANNEL_CAPACITY: usize = 32;

/// 每个任务最后一次读到 PTY 输出的时间。
///
/// Claude Code 的 Stop hook 只代表「模型认为这一轮结束了」，它可能先于最后一大段
/// PTY 输出被前端读完（实测 Stop 之后 raw 还会继续写 8–10 秒）。状态机如果立刻把
/// Stop 翻成 awaiting_review、前端又在可见时自动置 idle，就会在终端还在刷最后一段时
/// 显示「空闲待命」。event_watcher 用它等输出真正静下来再收尾。
static LAST_PTY_OUTPUT: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

/// 每个任务最近 32KB 原始 PTY 输出尾帧（后端自维护，窗口最小化/后台未挂载终端也能读到）。
/// 供 remote_hub 写远程审批按键前校验权限框是否仍在屏幕上、以及定时对账清理僵尸 input_required。
const PTY_TAIL_CAP_BYTES: usize = 32 * 1024;
static PTY_TAIL: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();

fn pty_tail() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    PTY_TAIL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_pty_output() -> &'static Mutex<HashMap<String, Instant>> {
    LAST_PTY_OUTPUT.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn note_pty_output(task_id: &str) {
    last_pty_output()
        .lock()
        .insert(task_id.to_string(), Instant::now());
}

fn note_pty_tail(task_id: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let mut map = pty_tail().lock();
    if map.len() >= 256 && !map.contains_key(task_id) {
        return;
    }
    let entry = map.entry(task_id.to_string()).or_default();
    entry.extend_from_slice(bytes);
    if entry.len() > PTY_TAIL_CAP_BYTES {
        let excess = entry.len() - PTY_TAIL_CAP_BYTES;
        entry.drain(..excess);
    }
}

/// 取该任务最近 32KB 原始 PTY 输出（宽松 UTF-8 解码）；未记录过返回 None。
pub(crate) fn recent_pty_tail_text(task_id: &str) -> Option<String> {
    pty_tail()
        .lock()
        .get(task_id)
        .map(|v| String::from_utf8_lossy(v).into_owned())
}

/// 距离最后一次 PTY 输出过去了多久；从未记录过输出时返回 None。
pub(crate) fn pty_output_quiet_for(task_id: &str) -> Option<Duration> {
    last_pty_output().lock().get(task_id).map(Instant::elapsed)
}

pub(crate) fn clear_pty_output_state(task_id: &str) {
    last_pty_output().lock().remove(task_id);
    pty_tail().lock().remove(task_id);
}

fn task_attachments_dir(project_path: &str, task_id: &str) -> std::path::PathBuf {
    Path::new(project_path)
        .join(".nezha")
        .join("attachments")
        .join(task_id)
}

fn validate_task_project_path(project_path: &str) -> Result<(), String> {
    let path = Path::new(project_path);
    if !path.is_absolute() {
        return Err("Project path must be absolute".to_string());
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Cannot resolve project path: {}", e))?;
    if !canonical.is_dir() {
        return Err("Project path is not a directory".to_string());
    }
    Ok(())
}

fn has_task_session(app: &AppHandle, task_id: &str) -> bool {
    let tm = app.state::<TaskManager>();
    let found = tm.claude_sessions.lock().contains_key(task_id);
    found
}

/// 任务结束后，等待会话注册完成，最长等待 500ms。
static APP_EXITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 标记桌面应用正在正常退出（区别于任务自身崩溃/完成退出），用于保留退出前任务状态不被改写。
pub(crate) fn mark_app_exiting() {
    APP_EXITING.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn is_app_exiting() -> bool {
    APP_EXITING.load(std::sync::atomic::Ordering::SeqCst)
}

fn wait_for_session(app: &AppHandle, task_id: &str) {
    let deadline = Instant::now() + SESSION_WAIT_MAX;
    while Instant::now() < deadline {
        if is_app_exiting() {
            return;
        }
        if has_task_session(app, task_id) {
            return;
        }
        std::thread::sleep(SESSION_WAIT_POLL);
    }
}

/// 进程退出后落什么状态。
///
/// 不能只看退出码：`claude` 用 `/exit` 正常退出时退出码也是 1（实测）。改用两个真实信号 ——
/// 有没有产生过会话、退出时 hook 记的最近状态是不是 `running`（在干活）。只有「压根没起来」
/// 和「干活途中挂了」才算失败，其余都是正常结束（记录都在，可续跑）。
fn exit_status(exit_ok: bool, had_session: bool, was_working: bool) -> &'static str {
    if !exit_ok && (!had_session || was_working) {
        "failed"
    } else {
        "done"
    }
}

/// 只读旁路打模型选择与回退事件（不阻塞、不抛错）。
fn emit_task_model_events(
    res: &crate::model_provider::LaunchModelResolution,
    task_id: &str,
    project_id: Option<&str>,
    requested_model_id: Option<&str>,
) {
    if let Some(base) = &res.base_model_id {
        crate::telemetry::emit(
            "model.routed",
            Some(task_id),
            project_id,
            None,
            "host",
            serde_json::json!({
                "modelId": base,
                "cliModelArg": res.cli_model_arg,
                "reason": "explicit",
            }),
        );
    } else if res.invalid_requested_model {
        crate::telemetry::emit(
            "model.fallback",
            Some(task_id),
            project_id,
            None,
            "host",
            serde_json::json!({
                "fromModel": requested_model_id.unwrap_or("unknown"),
                "toModel": "(default)",
                "reason": "invalid_model_arg",
            }),
        );
    }
}

/// 只读查询任务工作目录对应的项目 id（worktree 目录按最长路径前缀匹配回主项目）。
/// 仅在后台线程调用（读 projects.json / meta.json）。
fn telemetry_project_id(project_path: &str) -> Option<String> {
    if let Ok(Some(id)) = crate::storage::find_project_id_by_path(project_path.to_string()) {
        return Some(id);
    }
    crate::storage::load_projects().ok().and_then(|projects| {
        projects
            .into_iter()
            .filter(|p| {
                !p.path.is_empty()
                    && (project_path == p.path
                        || project_path.starts_with(&format!("{}/", p.path)))
            })
            .max_by_key(|p| p.path.len())
            .map(|p| p.id)
    })
}

fn finalize_task_exit(
    app: &AppHandle,
    task_id: &str,
    project_path: &str,
    exit_ok: bool,
    exit_code: Option<u32>,
) {
    let is_cancelled = app
        .state::<TaskManager>()
        .cancelled_tasks
        .lock()
        .remove(task_id);

    let had_agent_session;
    let facts_session_path;
    {
        let tm = app.state::<TaskManager>();
        tm.remove_pty_handles(task_id);
        let claude_info = tm.claude_sessions.lock().remove(task_id);
        let claude_path = claude_info.as_ref().map(|info| info.session_path.clone());
        // lazy attach 注入的占位条目不算"曾真正建立过会话"，
        // 否则 Claude 异常退出会被误标为 done。
        had_agent_session = claude_info
            .as_ref()
            .map(|info| !info.is_placeholder)
            .unwrap_or(false);
        facts_session_path = claude_info
            .as_ref()
            .filter(|info| !info.is_placeholder)
            .map(|info| info.session_path.clone())
            .filter(|p| !p.is_empty());
        let mut claimed = tm.claimed_session_paths.lock();
        if let Some(path) = claude_path {
            claimed.remove(&path);
        }
    }

    crate::capability::bindings::cleanup_task_mount_production(task_id);

    if is_app_exiting() {
        // 正常退出桌面 App（非任务崩溃/完成）：不改写磁盘任务 status、不发 task-status / task.finished，
        // 保留退出前原状态，重启后由前端静默 --resume 按原状态接回（用户口径：重启不改变会话状态）。
        return;
    }

    if is_cancelled {
        let _ = fs::remove_dir_all(task_attachments_dir(project_path, task_id));
        return;
    }

    // 退出算完成还是失败：`claude` 用 /exit 正常退出时退出码也是 1（实测），所以不能只看退出码。
    // 用两个真实信号：从没产生过会话（CLI 起不来 / --resume 失败）、退出时 hook 记的最近状态
    // 是 running（干活途中崩了）。其余都算正常结束。
    let was_working = crate::event_watcher::last_status()
        .lock()
        .get(task_id)
        .map(|s| s == "running")
        .unwrap_or(false);
    let status = exit_status(exit_ok, had_agent_session, was_working);
    let failed = status == "failed";
    let payload = if failed {
        let reason = if !had_agent_session {
            "没有建立会话：CLI 没起来，或 --resume 失败".to_string()
        } else {
            match exit_code {
                Some(code) => format!("干活途中退出（code {}）", code),
                None => "干活途中被中断".to_string(),
            }
        };
        serde_json::json!({ "task_id": task_id, "status": status, "failure_reason": reason })
    } else {
        serde_json::json!({ "task_id": task_id, "status": status })
    };
    let _ = app.emit("task-status", payload.clone());

    // 只读旁路：先记录终态状态迁移（供 status_changed），再发 task.finished（带真实会话统计）。
    crate::event_watcher::note_status(task_id, status);
    if status == "failed" {
        let reason = payload.get("failure_reason").and_then(|v| v.as_str()).unwrap_or("任务进程退出失败");
        crate::remote_hub::on_task_failed(app, task_id, reason);
    }
    let project_id = telemetry_project_id(project_path);
    let mut data = serde_json::json!({ "status": status });
    if let Some(reason) = payload.get("failure_reason").and_then(|v| v.as_str()) {
        data["failureReason"] = serde_json::json!(reason);
    }
    let mut actual_model_event: Option<serde_json::Value> = None;
    if let Some(path) = facts_session_path.as_deref() {
        if let Ok(facts) = crate::session::extract_task_facts(path) {
            data["errorCount"] = serde_json::json!(facts.error_count);
            if facts.turn_count > 0 {
                data["turns"] = serde_json::json!(facts.turn_count);
            }
            if !facts.models.is_empty() {
                let switched = crate::model_provider::has_model_switch(&facts.models);
                let base_models: Vec<String> = facts
                    .models
                    .iter()
                    .map(|m| m.strip_suffix("[1m]").unwrap_or(m).to_string())
                    .collect();
                let mut uniq_base: Vec<&String> = Vec::new();
                for b in &base_models {
                    if !uniq_base.contains(&b) {
                        uniq_base.push(b);
                    }
                }
                data["modelIds"] = serde_json::json!(&facts.models);
                data["baseModelIds"] = serde_json::json!(base_models);
                actual_model_event = Some(serde_json::json!({
                    "modelIds": facts.models,
                    "baseModelIds": uniq_base,
                    "switchedInSession": switched,
                }));
            }
            if facts.first_event_ts_ms > 0 && facts.last_event_ts_ms > facts.first_event_ts_ms {
                data["durationMs"] = serde_json::json!(facts.last_event_ts_ms - facts.first_event_ts_ms);
            }
        }
    }
    crate::telemetry::emit(
        crate::telemetry::catalog::kind::TASK_FINISHED,
        Some(task_id),
        project_id.as_deref(),
        None,
        "host",
        data,
    );
    if let Some(actual) = actual_model_event {
        crate::telemetry::emit(
            "model.actual_used",
            Some(task_id),
            project_id.as_deref(),
            None,
            "host",
            actual,
        );
    }

    let _ = fs::remove_dir_all(task_attachments_dir(project_path, task_id));
    // 旁路触发 worklog（done/failed 且有真实会话 JSONL；cancelled 已在上面早退，绝不触发）：
    // 先保留 inject-state 快照，再入队在途去重队列，不阻塞退出收尾。
    crate::autonomy::worklog::on_task_exit(
        task_id,
        project_id.as_deref(),
        facts_session_path.is_some(),
        status,
    );
    crate::event_watcher::cleanup_task_events(task_id);
}

fn save_task_images(
    project_path: &str,
    task_id: &str,
    images: &[String],
) -> Result<Vec<String>, String> {
    if images.is_empty() {
        return Ok(vec![]);
    }
    let attachments_dir = task_attachments_dir(project_path, task_id);
    fs::create_dir_all(&attachments_dir).map_err(|e| e.to_string())?;
    let mut paths = Vec::new();
    for (i, data_url) in images.iter().enumerate() {
        // 解析 "data:image/png;base64,<data>" 格式
        let comma = data_url.find(',').ok_or("invalid image data URL")?;
        let header = &data_url[..comma];
        let b64 = &data_url[comma + 1..];
        let ext = if header.contains("jpeg") || header.contains("jpg") {
            "jpg"
        } else if header.contains("gif") {
            "gif"
        } else if header.contains("webp") {
            "webp"
        } else {
            "png"
        };
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| e.to_string())?;
        let filename = format!("{}.{}", i, ext);
        let file_path = attachments_dir.join(&filename);
        fs::write(&file_path, &data).map_err(|e| e.to_string())?;
        paths.push(file_path.to_string_lossy().into_owned());
    }
    Ok(paths)
}

fn save_task_texts(
    project_path: &str,
    task_id: &str,
    texts: &[String],
) -> Result<Vec<String>, String> {
    if texts.is_empty() {
        return Ok(vec![]);
    }
    let attachments_dir = task_attachments_dir(project_path, task_id);
    fs::create_dir_all(&attachments_dir).map_err(|e| e.to_string())?;
    let mut paths = Vec::new();
    for (i, text) in texts.iter().enumerate() {
        let filename = format!("paste_{}.txt", i);
        let file_path = attachments_dir.join(&filename);
        fs::write(&file_path, text.as_bytes()).map_err(|e| e.to_string())?;
        paths.push(file_path.to_string_lossy().into_owned());
    }
    Ok(paths)
}

fn release_claimed_session_paths(task_manager: &TaskManager, task_id: &str) {
    let claude_path = task_manager
        .claude_sessions
        .lock()
        .get(task_id)
        .map(|info| info.session_path.clone());
    let mut claimed = task_manager.claimed_session_paths.lock();
    if let Some(path) = claude_path {
        claimed.remove(&path);
    }
}

// ── 共享 PTY 辅助函数 ────────────────────────────────────────────────────────

/// 设置 CommandBuilder 的标准环境变量。
/// 摘掉「会话身份」变量。portable-pty 的子进程以 app 自身环境为基底，app 若是在某个
/// Claude Code 会话里被拉起就会带上它们；登录 shell 环境快照里同样已被过滤掉一份
/// （见 `platform::SESSION_SCOPED_AGENT_ENV` 的说明），这里再兜一层。
fn strip_session_scoped_agent_env(cmd: &mut CommandBuilder) {
    for key in crate::platform::SESSION_SCOPED_AGENT_ENV {
        cmd.env_remove(key);
    }
}

fn setup_env(cmd: &mut CommandBuilder) {
    let login_env = crate::app_settings::get_login_shell_env();

    strip_session_scoped_agent_env(cmd);

    for (key, value) in login_env {
        cmd.env(key, value);
    }

    // 确保 locale 为 UTF-8。
    // macOS 的 Terminal.app / iTerm2 会自动注入 LANG，但从 Dock 启动的 Tauri 应用
    // 进程环境中没有 locale 变量，导致 PTY 子进程无法正确处理中文等多字节输入。
    let has = |name: &str| login_env.iter().any(|(k, _)| k == name);
    if !has("LANG") {
        cmd.env("LANG", "en_US.UTF-8");
    }
    if !has("LC_CTYPE") {
        cmd.env("LC_CTYPE", "en_US.UTF-8");
    }

    // 设置终端类型，使 Claude Code 输出正确的转义序列
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
}

/// 注入 Nezha hook 守卫所需的环境变量。
/// hook 脚本依靠 NEZHA_TASK_ID + NEZHA_EVENT_DIR 同时存在才工作,
/// 用户在 Nezha 之外手动跑 agent 时这些变量缺失,脚本立即 exit 0。
fn setup_nezha_env(cmd: &mut CommandBuilder, task_id: &str, agent: &str) {
    if let Ok(dir) = crate::hooks::events_dir_for(task_id) {
        cmd.env("NEZHA_TASK_ID", task_id);
        cmd.env("NEZHA_EVENT_DIR", dir.to_string_lossy().as_ref());
        cmd.env("NEZHA_AGENT", agent);
    }
}

/// 将 PTY master/writer/child 注册到 TaskManager 的三个 HashMap 中。
fn register_pty_handles(
    task_manager: &TaskManager,
    id: &str,
    master: Box<dyn portable_pty::MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    size: PtySize,
) -> Result<(), String> {
    task_manager
        .pty_masters
        .lock()
        .insert(id.to_string(), master);
    task_manager
        .pty_writers
        .lock()
        .insert(id.to_string(), writer);
    task_manager
        .child_handles
        .lock()
        .insert(id.to_string(), Arc::new(std::sync::Mutex::new(child)));
    task_manager
        .pty_sizes
        .lock()
        .insert(id.to_string(), (size.cols, size.rows));
    Ok(())
}

#[derive(Clone, Copy)]
enum PtyEmitMode {
    Batched {
        flush_interval: Duration,
        max_batch_bytes: usize,
    },
}

/// 输出归宿：Channel 直投单一前端订阅者，跳过事件总线的全局广播 + JSON 事件 payload。
/// （原来的 Event 归宿是给内嵌 shell 面板用的，面板已移除。）
#[derive(Clone)]
enum OutputSink {
    Channel(Channel<String>),
}

fn send_pty_chunk(sink: &OutputSink, data: String) {
    match sink {
        OutputSink::Channel(channel) => {
            let _ = channel.send(data);
        }
    }
}

fn flush_pty_batch(sink: &OutputSink, batch: &mut String) {
    if batch.is_empty() {
        return;
    }
    send_pty_chunk(sink, std::mem::take(batch));
}

const PTY_DIAGNOSTIC_LIMIT: usize = 16 * 1024 * 1024;

fn pty_diagnostic_dir() -> Option<std::path::PathBuf> {
    let dir = crate::platform::home_dir()?
        .join(".nezha")
        .join("diagnostics")
        .join("pty");
    dir.join("enabled").is_file().then_some(dir)
}

fn open_pty_diagnostic(task_id: &str) -> Option<fs::File> {
    let dir = pty_diagnostic_dir()?;
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{task_id}.raw"));
    if fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false) {
        let _ = fs::rename(&path, dir.join(format!("{task_id}.previous.raw")));
    }
    fs::File::create(path).ok()
}

fn record_pty_resize(
    task_id: &str,
    current: Option<(u16, u16)>,
    next: (u16, u16),
    applied: bool,
    source: &str,
    phase: &str,
) {
    let Some(dir) = pty_diagnostic_dir() else {
        return;
    };
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{task_id}.events.log")))
    else {
        return;
    };
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let _ = writeln!(
        file,
        "{timestamp} phase={phase} source={source} current={current:?} next={next:?} applied={applied}"
    );
}

/// 在后台线程中读取 PTY 输出，按 sink 把数据投递给前端。
///
/// - `sink`：`OutputSink::Channel`（直投单一前端订阅者）
/// - `session_tx`：可选 channel，用于将原始文本转发给 session watcher
/// - `on_finish`：PTY 关闭后执行的可选清理回调
fn spawn_pty_reader(
    task_id: &str,
    sink: OutputSink,
    emit_mode: PtyEmitMode,
    reader: Box<dyn Read + Send>,
    session_tx: Option<std::sync::mpsc::Sender<String>>,
    on_finish: Option<Box<dyn FnOnce() + Send>>,
) {
    let task_id = task_id.to_string();
    let mut diagnostic = open_pty_diagnostic(&task_id);
    let mut diagnostic_bytes = 0usize;
    tokio::task::spawn_blocking(move || {
        let mut reader = reader;
        let mut buf = [0u8; PTY_READ_BUFFER_SIZE];
        // 保存上次读取中不完整的 UTF-8 字节序列
        let mut leftover: Vec<u8> = Vec::new();
        let (emit_tx, emit_worker) = match emit_mode {
            PtyEmitMode::Batched {
                flush_interval,
                max_batch_bytes,
            } => {
                let (tx, rx) = std::sync::mpsc::sync_channel::<String>(PTY_EMIT_CHANNEL_CAPACITY);
                let worker_sink = sink.clone();
                let worker = std::thread::spawn(move || {
                    let mut batch = String::new();
                    loop {
                        match rx.recv_timeout(flush_interval) {
                            Ok(chunk) => {
                                batch.push_str(&chunk);
                                if batch.len() >= max_batch_bytes {
                                    flush_pty_batch(&worker_sink, &mut batch);
                                }
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                flush_pty_batch(&worker_sink, &mut batch);
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                flush_pty_batch(&worker_sink, &mut batch);
                                break;
                            }
                        }
                    }
                });
                (Some(tx), Some(worker))
            }
        };
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    note_pty_output(&task_id);
                    note_pty_tail(&task_id, &buf[..n]);
                    if let Some(file) = diagnostic.as_mut() {
                        let remaining = PTY_DIAGNOSTIC_LIMIT.saturating_sub(diagnostic_bytes);
                        let count = remaining.min(n);
                        if count > 0 && file.write_all(&buf[..count]).is_ok() {
                            diagnostic_bytes += count;
                        }
                    }
                    let mut combined = std::mem::take(&mut leftover);
                    combined.extend_from_slice(&buf[..n]);

                    let valid_len = match std::str::from_utf8(&combined) {
                        Ok(_) => combined.len(),
                        Err(e) => e.valid_up_to(),
                    };

                    if valid_len > 0 {
                        // SAFETY：已确认 valid_len 之前的字节为有效 UTF-8
                        let data = unsafe {
                            std::str::from_utf8_unchecked(&combined[..valid_len]).to_owned()
                        };
                        // session_tx 需要独立副本；data 本身留给 emit 路径 move，避免多余堆分配
                        if let Some(ref tx) = session_tx {
                            let _ = tx.send(data.clone());
                        }
                        if let Some(ref tx) = emit_tx {
                            match tx.send(data) {
                                Ok(()) => {}
                                Err(err) => send_pty_chunk(&sink, err.0),
                            }
                        } else {
                            send_pty_chunk(&sink, data);
                        }
                    }

                    if valid_len < combined.len() {
                        leftover = combined[valid_len..].to_vec();
                    }
                }
            }
        }
        drop(emit_tx);
        if let Some(worker) = emit_worker {
            let _ = worker.join();
        }
        // session_tx 在此处被 drop，watcher 端的 Receiver 将收到 Disconnected 信号
        if let Some(f) = on_finish {
            f();
        }
    });
}

/// 在后台线程中轮询子进程退出状态，退出后调用 finalize_task_exit。
fn spawn_exit_monitor(app: AppHandle, task_id: String, project_path: String) {
    tokio::task::spawn_blocking(move || loop {
        let exit_status = {
            let tm = app.state::<TaskManager>();
            let child_arc = tm.child_handles.lock().get(&task_id).cloned();
            if let Some(arc) = child_arc {
                arc.lock().unwrap().try_wait().ok().flatten()
            } else {
                return;
            }
        };

        if let Some(status) = exit_status {
            let exit_ok = status.success();
            let exit_code = if exit_ok {
                None
            } else {
                Some(status.exit_code())
            };
            // 等待会话注册完成
            wait_for_session(&app, &task_id);
            finalize_task_exit(&app, &task_id, &project_path, exit_ok, exit_code);
            return;
        }

        std::thread::sleep(Duration::from_millis(100));
    });
}

/// 为 Claude 命令构建 CommandBuilder，并添加权限标志与可选 `--model` 参数。
/// `model` 传入前须已解析为最终 CLI 字符串（含 `oneM` 的 `[1m]`），仅接受安全非 flag 值。
#[derive(Default, Debug, Clone, PartialEq)]
pub(crate) struct CapabilityPtySelection {
    pub mcp_config: Option<String>,
    pub plugin_dir: Option<String>,
    pub task_settings: Option<String>,
    pub strict_mcp: bool,
}

/// 校验 task 能力参数路径 canonicalize 后必须落在 `capability/tasks/<task_id>/` 内（拒绝越界与 symlink 逃逸）。
pub(crate) fn resolve_capability_paths_in(
    cap_base: &std::path::Path,
    task_id: &str,
    mcp_config_path: Option<&str>,
    plugin_dir: Option<&str>,
    task_settings_path: Option<&str>,
    strict_mcp: bool,
) -> CapabilityPtySelection {
    if crate::autonomy::store::validate_id_component(task_id).is_err() {
        return CapabilityPtySelection::default();
    }
    let Ok(task_dir_canon) = cap_base.join("tasks").join(task_id).canonicalize() else {
        return CapabilityPtySelection::default();
    };
    let inside_file = |p: Option<&str>| -> Option<String> {
        let raw = p.map(str::trim).filter(|s| !s.is_empty())?;
        let canon = std::fs::canonicalize(raw).ok()?;
        if canon.starts_with(&task_dir_canon) && canon.is_file() { Some(canon.to_string_lossy().into_owned()) } else { None }
    };
    let inside_dir = |p: Option<&str>| -> Option<String> {
        let raw = p.map(str::trim).filter(|s| !s.is_empty())?;
        let canon = std::fs::canonicalize(raw).ok()?;
        if canon.starts_with(&task_dir_canon) && canon.is_dir() { Some(canon.to_string_lossy().into_owned()) } else { None }
    };
    let mcp = inside_file(mcp_config_path);
    let strict = strict_mcp && mcp.is_some();
    CapabilityPtySelection {
        mcp_config: mcp,
        plugin_dir: inside_dir(plugin_dir),
        task_settings: inside_file(task_settings_path),
        strict_mcp: strict,
    }
}

/// 构造 `--mcp-config` / `--plugin-dir` / 单次 `--settings` 参数序列（纯函数）。
/// `--mcp-config` 是 commander 可变参数，因此其后**永远紧跟 `--plugin-dir` 或 `--settings` 旗标**（绝不紧跟位置 prompt）。
pub(crate) fn build_capability_cli_args(sel: &CapabilityPtySelection, default_settings_file: Option<&str>, use_default_settings: bool) -> Vec<String> {
    if sel.mcp_config.is_none() && sel.plugin_dir.is_none() && sel.task_settings.is_none() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    if let Some(m) = &sel.mcp_config {
        out.push("--mcp-config".into());
        out.push(m.clone());
        if sel.strict_mcp {
            out.push("--strict-mcp-config".into());
        }
    }
    if let Some(p) = &sel.plugin_dir {
        out.push("--plugin-dir".into());
        out.push(p.clone());
    }
    out.push("--settings".into());
    if let Some(ts) = &sel.task_settings {
        out.push(ts.clone());
    } else if use_default_settings {
        if let Some(df) = default_settings_file {
            if std::path::Path::new(df).is_file() {
                out.push(df.to_string());
            } else {
                out.push("{}".to_string());
            }
        } else {
            out.push("{}".to_string());
        }
    } else {
        out.push("{}".to_string());
    }
    out
}

fn capability_cli_args_for_task(
    task_id: &str,
    mcp_config_path: Option<&str>,
    plugin_dir: Option<&str>,
    task_settings_path: Option<&str>,
    strict_mcp: Option<bool>,
    use_default_settings: bool,
) -> Vec<String> {
    let sel = crate::capability::capability_root()
        .ok()
        .map(|base| {
            resolve_capability_paths_in(
                &base,
                task_id,
                mcp_config_path,
                plugin_dir,
                task_settings_path,
                strict_mcp.unwrap_or(false),
            )
        })
        .unwrap_or_default();
    let default_file = crate::hooks::nezha_claude_settings_path().ok().map(|p| p.to_string_lossy().into_owned());
    build_capability_cli_args(&sel, default_file.as_deref(), use_default_settings)
}

fn build_claude_cmd(
    agent_bin: &str,
    permission_mode: &str,
    model: Option<&str>,
    subagent_model: Option<&str>,
) -> CommandBuilder {
    let mut c = CommandBuilder::new(agent_bin);
    // Claude Code v2.1.150+ 默认开 xterm 鼠标上报(mode 1002),会吞掉 xterm.js 的
    // 原生拖动框选;关掉后滚轮回退到 xterm scrollback。
    c.env("CLAUDE_CODE_DISABLE_MOUSE", "1");
    match permission_mode {
        "ask" => {
            c.arg("--permission-mode");
            c.arg("default");
            c.env("NEZHA_SMART_PERM", "0");
        }
        "auto_edit" => {
            c.arg("--permission-mode");
            c.arg("acceptEdits");
            c.env("NEZHA_SMART_PERM", "0");
        }
        "full_access" => {
            // 完全授权（无需确认）模式（2026-12-25 用户拍板：Claude Code 启动用完全授权无需确认模式）：
            // 原生 --permission-mode bypassPermissions 跳过一切原生权限确认弹窗；同时保留 NEZHA_SMART_PERM=1，
            // PreToolUse Hook 在 bypassPermissions 下仍照常触发并把 rm 自动改写为移入废纸篓（已实测验证）。
            c.arg("--permission-mode");
            c.arg("bypassPermissions");
            c.env("NEZHA_SMART_PERM", "1");
        }
        _ => {
            c.env("NEZHA_SMART_PERM", "0");
        }
    }
    for arg in crate::model_provider::model_args(model) {
        c.arg(arg);
    }
    if let Some(sub) = subagent_model.filter(|s| crate::model_provider::is_safe_model_arg(s)) {
        c.env("CLAUDE_CODE_SUBAGENT_MODEL", sub);
    }
    c
}

/// 清洗 `resume_task` 的独立 `initial_prompt`：
/// - 去掉 `\r`/ESC/NUL 等控制字符（保留 `\n`/`\t`），去首尾空白；
/// - 长度上限 32,000 字符（防超 ARG_MAX）；
/// - 若以 `-` 开头则前置一个空格，避免被 clap 当成选项旗标解析（用户写 `- 修改...` 列表很常见）。
pub(crate) fn normalize_initial_prompt_arg(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (short, _) = crate::autonomy::store::truncate_chars(trimmed, 32_000);
    if short.starts_with('-') {
        Some(format!(" {short}"))
    } else {
        Some(short)
    }
}

pub(crate) fn append_initial_prompt_arg(cmd: &mut CommandBuilder, initial_prompt: Option<&str>) {
    if let Some(clean) = initial_prompt.and_then(normalize_initial_prompt_arg) {
        cmd.arg(clean);
    }
}

fn append_fork_session_args(command: &mut CommandBuilder, source_session_id: &str) {
    command.arg("--resume");
    command.arg(source_session_id);
    command.arg("--fork-session");
}

struct SpawnedForkTask {
    master: Box<dyn portable_pty::MasterPty + Send>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    use_hooks: bool,
}

/// Fork 启动涉及路径解析、设置读取、版本探测、PTY 创建与子进程启动，
/// 必须整体运行在 blocking 线程，避免占用 Tauri 的 Tokio worker。
fn spawn_fork_task_process(
    project_path: &str,
    task_id: &str,
    agent: &str,
    source_session_id: &str,
    permission_mode: &str,
    cols: u16,
    rows: u16,
    cli_model_arg: Option<String>,
    subagent_env: Option<String>,
) -> Result<SpawnedForkTask, String> {
    validate_task_project_path(project_path)?;

    // 只有 claude 支持 --fork-session；其他 agent 直接拒，
    // 别把 claude 的参数塞给别的二进制起一个坏会话（前端也不给它们挂 Fork 按钮）。
    if agent != "claude" {
        return Err(format!("Fork is not supported for agent: {}", agent));
    }

    let launch = crate::app_settings::get_agent_launch_spec(agent);
    let agent_bin = launch.program.clone();
    let use_hooks = crate::hooks::claude_hooks_usable();
    let claude_pass_settings = use_hooks || {
        let settings = crate::app_settings::load_settings_internal();
        settings.claude_force_default_tui
            && crate::app_settings::claude_version_gte(crate::hooks::CLAUDE_TUI_MIN_VERSION)
    };

    let mut command = build_claude_cmd(
        &agent_bin,
        permission_mode,
        cli_model_arg.as_deref(),
        subagent_env.as_deref(),
    );
    append_fork_session_args(&mut command, source_session_id);
    if claude_pass_settings {
        if let Ok(path) = crate::hooks::nezha_claude_settings_path() {
            if path.exists() {
                command.arg("--settings");
                command.arg(path.to_string_lossy().as_ref());
            }
        }
    }
    command.cwd(project_path);
    setup_env(&mut command);
    if use_hooks {
        setup_nezha_env(&mut command, task_id, agent);
    }
    for (key, value) in &launch.extra_env {
        command.env(key, value);
    }

    let pair = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;
    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(|e| e.to_string())?;
    drop(pair.slave);

    let reader = match pair.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(error) => {
            let _ = child.kill();
            return Err(error.to_string());
        }
    };
    let writer = match pair.master.take_writer() {
        Ok(writer) => writer,
        Err(error) => {
            let _ = child.kill();
            return Err(error.to_string());
        }
    };

    Ok(SpawnedForkTask {
        master: pair.master,
        reader,
        writer,
        child,
        use_hooks,
    })
}

#[cfg(test)]
mod fork_command_tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn full_access_uses_bypass_permissions_and_keeps_trash_hook_env() {
        let full = build_claude_cmd("claude", "full_access", None, None);
        let argv: Vec<String> = full.get_argv().iter().map(|s| s.to_string_lossy().into_owned()).collect();
        assert!(!argv.iter().any(|a| a == "--dangerously-skip-permissions"), "使用标准 --permission-mode bypassPermissions: {argv:?}");
        assert!(argv.windows(2).any(|w| w[0] == "--permission-mode" && w[1] == "bypassPermissions"), "完全授权模式必须传 bypassPermissions: {argv:?}");
        assert_eq!(full.get_env("NEZHA_SMART_PERM"), Some(std::ffi::OsStr::new("1")), "仍需 Hook 生效把 rm 改去废纸篓");

        for (mode, expected_flag, smart) in [("ask", "default", "0"), ("auto_edit", "acceptEdits", "0")] {
            let c = build_claude_cmd("claude", mode, None, None);
            let av: Vec<String> = c.get_argv().iter().map(|s| s.to_string_lossy().into_owned()).collect();
            assert!(av.windows(2).any(|w| w[0] == "--permission-mode" && w[1] == expected_flag));
            assert_eq!(c.get_env("NEZHA_SMART_PERM"), Some(std::ffi::OsStr::new(smart)));
        }
    }

    #[test]
    fn resume_initial_prompt_appends_clean_positional_arg_without_touching_flags() {
        let mut c = CommandBuilder::new("claude");
        c.arg("--resume");
        c.arg("sess-123");
        c.arg("--settings");
        c.arg("/tmp/claude-settings.json");
        append_initial_prompt_arg(&mut c, Some("第一行：补单测\n第二行：跑 cargo test"));
        let argv: Vec<String> = c
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv,
            vec![
                "claude",
                "--resume",
                "sess-123",
                "--settings",
                "/tmp/claude-settings.json",
                "第一行：补单测\n第二行：跑 cargo test"
            ]
        );
    }

    #[test]
    fn resume_initial_prompt_skips_empty_and_neutralizes_dash_prefix_and_controls() {
        let mut c1 = CommandBuilder::new("claude");
        append_initial_prompt_arg(&mut c1, Some("  \n\t  "));
        append_initial_prompt_arg(&mut c1, None);
        assert_eq!(c1.get_argv().len(), 1, "blank initial prompt never appended");

        // ESC 控制字节被剥掉后，残留参数 `[2J` 只是普通可见文本、不再是终端转义序列。
        let cleaned = normalize_initial_prompt_arg("--dangerously-skip-permissions\r\n执行\x1b[2J").unwrap();
        assert_eq!(cleaned.as_str(), " --dangerously-skip-permissions\n执行[2J");
        assert!(!cleaned.contains('\x1b') && !cleaned.contains('\r'));
        let long = "很".repeat(40_000);
        assert_eq!(normalize_initial_prompt_arg(&long).unwrap().chars().count(), 32_000);
    }

    #[test]
    fn strips_session_scoped_env_leaked_from_the_app_process() {
        // app 若是在某个 Claude Code 会话里被拉起，它自己的进程环境就带着这些变量，
        // 不摘的话 claude 会以为自己是子进程并关掉 transcript 写入。
        let mut command = CommandBuilder::new("claude");
        command.env("CLAUDE_CODE_CHILD_SESSION", "1");
        command.env("CLAUDE_CODE_SESSION_ID", "leaked");
        command.env("CLAUDE_PID", "1234");
        command.env("ANTHROPIC_BASE_URL", "http://127.0.0.1:15721");

        strip_session_scoped_agent_env(&mut command);

        assert_eq!(command.get_env("CLAUDE_CODE_CHILD_SESSION"), None);
        assert_eq!(command.get_env("CLAUDE_CODE_SESSION_ID"), None);
        assert_eq!(command.get_env("CLAUDE_PID"), None);
        // 配置类变量不动。
        assert_eq!(
            command.get_env("ANTHROPIC_BASE_URL"),
            Some(OsStr::new("http://127.0.0.1:15721"))
        );
    }

    #[test]
    fn pty_child_env_has_no_session_scoped_vars() {
        // 真起一个 PTY 子进程（/usr/bin/env）看它拿到了什么环境。跑测试的进程若本身
        // 带着泄漏变量（在 Claude Code 会话里跑 cargo test 就是），这就是最真实的复现。
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");

        let mut cmd = CommandBuilder::new("/usr/bin/env");
        // 显式注入一次「泄漏」：CommandBuilder 以父进程环境为基底，这里模拟 app 自己
        // 带着这些变量的情形，测试便不依赖跑测试时的环境。
        cmd.env("CLAUDE_CODE_CHILD_SESSION", "1");
        cmd.env("CLAUDECODE", "1");
        cmd.env("CLAUDE_CODE_SESSION_ID", "leaked-session");
        setup_env(&mut cmd);

        let mut reader = pair.master.try_clone_reader().expect("reader");
        let mut child = pair.slave.spawn_command(cmd).expect("spawn");
        drop(pair.slave);

        let mut out = String::new();
        reader.read_to_string(&mut out).expect("read");
        let _ = child.wait();

        let leaked: Vec<&str> = crate::platform::SESSION_SCOPED_AGENT_ENV
            .iter()
            .filter(|key| {
                out.to_lowercase()
                    .contains(&format!("{}=", key.to_lowercase()))
            })
            .copied()
            .collect();
        assert!(
            leaked.is_empty(),
            "PTY 子进程仍带着会话身份变量: {leaked:?}"
        );
        // 证明确实是「在继承来的环境上裁剪」，而不是把环境整个清空。
        assert!(out.contains("PATH="), "子进程应当仍有继承下来的环境");
    }

    #[test]
    fn session_scoped_list_covers_the_child_session_marker() {
        // 这两条一旦漏掉，claude 就会关掉 transcript 写入（Transcript saving is off）。
        let list = crate::platform::SESSION_SCOPED_AGENT_ENV;
        assert!(list.contains(&"CLAUDE_CODE_CHILD_SESSION"));
        assert!(list.contains(&"CLAUDECODE"));
    }

    #[test]
    fn builds_claude_fork_arguments() {
        let mut command = CommandBuilder::new("claude");
        append_fork_session_args(&mut command, "session-id");

        assert_eq!(
            command.get_argv(),
            &vec![
                OsStr::new("claude").to_owned(),
                OsStr::new("--resume").to_owned(),
                OsStr::new("session-id").to_owned(),
                OsStr::new("--fork-session").to_owned(),
            ]
        );
    }
}

// ── Tauri 命令 ───────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn run_task(
    app: AppHandle,
    task_manager: State<'_, TaskManager>,
    task_id: String,
    project_path: String,
    prompt: String,
    agent: String,
    permission_mode: String,
    images: Option<Vec<String>>,
    texts: Option<Vec<String>>,
    // 纯终端任务要执行的命令（来自快捷创建按钮）；留空 = 交互式登录 shell
    command: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
    on_output: Channel<String>,
    model_id: Option<String>,
    mcp_config_path: Option<String>,
    plugin_dir: Option<String>,
    task_settings_path: Option<String>,
    strict_mcp: Option<bool>,
) -> Result<(), String> {
    let telemetry_agent = agent.clone();
    let telemetry_perm = permission_mode.clone();
    let telemetry_prompt_excerpt: String = prompt.chars().take(1000).collect();
    let telemetry_has_attachments =
        images.as_ref().map(|v| !v.is_empty()).unwrap_or(false)
            || texts.as_ref().map(|v| !v.is_empty()).unwrap_or(false);
    task_manager.cancelled_tasks.lock().remove(&task_id);

    let size = PtySize {
        rows: rows.unwrap_or(50),
        cols: cols.unwrap_or(220),
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system()
        .openpty(size)
        .map_err(|e| e.to_string())?;

    // 将图片保存至 .nezha/attachments/ 并获取文件路径
    let image_paths = save_task_images(&project_path, &task_id, &images.unwrap_or_default())?;

    // 将文本附件保存至 .nezha/attachments/ 并获取文件路径
    // 用 spawn_blocking 把同步文件 I/O 移出 Tokio runtime（AGENTS.md 要求）
    let text_paths = {
        let project_path = project_path.clone();
        let task_id = task_id.clone();
        let texts = texts.unwrap_or_default();
        tokio::task::spawn_blocking(move || save_task_texts(&project_path, &task_id, &texts))
            .await
            .map_err(|e| e.to_string())??
    };

    let base_prompt = prompt.clone();

    // 将图片路径追加到提示词，供 Claude Code 通过文件工具读取
    let prompt_with_images = if image_paths.is_empty() {
        base_prompt
    } else {
        format!(
            "{}\n\n[Attached images]\n{}",
            base_prompt,
            image_paths.join("\n")
        )
    };

    // 将文本附件路径追加到提示词
    let final_prompt = if text_paths.is_empty() {
        prompt_with_images
    } else {
        format!(
            "{}\n\n[Attached text files — read these for full context]\n{}",
            prompt_with_images,
            text_paths.join("\n")
        )
    };

    let launch = crate::app_settings::get_agent_launch_spec(&agent);
    let agent_bin = launch.program.clone();

    // 版本统一走全局探测（带缓存），判断是否支持 --session-id。
    // 缓存未命中时 *_version_gte 会启子进程探测，故放进 spawn_blocking 避免阻塞 async runtime。
    let use_explicit_session = agent != "shell"
        && tokio::task::spawn_blocking(|| crate::app_settings::claude_version_gte("2.1.87"))
            .await
            .unwrap_or(false);

    // 预生成 session id（仅 Claude >= 2.1.87 使用）
    let pre_session_id = if use_explicit_session {
        Some(uuid::Uuid::new_v4().to_string())
    } else {
        None
    };

    // hook 链路是否可信:可信则注入 NEZHA_* 守卫变量让 hook 脚本上报事件,会话发现
    // 与状态全部由 event_watcher 驱动、跳过 /status 轮询 watcher;不可信(无 node /
    // 未安装 / 版本过低)则不注入 env、并回退轮询路径——否则旧版但仍支持 hook 的 agent
    // 会同时触发已安装 hook 与轮询 watcher,导致 session 注册/状态重复上报。
    let use_hooks = {
        tokio::task::spawn_blocking(crate::hooks::claude_hooks_usable)
            .await
            .unwrap_or(false)
    };
    // Claude 是否要传 --settings:hook 可信 或 (force_default_tui 开启且 Claude
    // 版本支持 tui 字段) 任一为真即需要。判断逻辑与 hooks::nezha_claude_settings_needed
    // 保持一致,使文件状态与命令行参数同步。
    let claude_pass_settings = use_hooks
        || tokio::task::spawn_blocking(|| {
            let s = crate::app_settings::load_settings_internal();
            s.claude_force_default_tui
                && crate::app_settings::claude_version_gte(crate::hooks::CLAUDE_TUI_MIN_VERSION)
        })
        .await
        .unwrap_or(false);

    // 「终端」不是 agent：直接起用户的登录 shell（与内嵌 shell 面板同一条路径）——
    // 不注入 hook、不预置 session id、prompt 也不写进去。
    let model_res = if agent == "claude" {
        tokio::task::spawn_blocking({
            let m = model_id.clone();
            move || crate::model_provider::resolve_for_task_launch(m.as_deref())
        })
        .await
        .unwrap_or_default()
    } else {
        crate::model_provider::LaunchModelResolution::default()
    };
    let mut cmd = if agent == "shell" {
        let shell = crate::platform::default_shell_command();
        let mut c = CommandBuilder::new(&shell.program);
        for arg in &shell.args {
            c.arg(arg);
        }
        // 快捷创建按钮带来的命令：登录环境里跑一条就退出（"跑测试"这种按钮）。
        // 命令跑完进程退出 → 按退出码判 done/failed，输出留在屏幕上。
        if let Some(command) = command.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            c.arg("-lc");
            c.arg(command);
        }
        c
    } else {
        let mut c = build_claude_cmd(
            &agent_bin,
            &permission_mode,
            model_res.cli_model_arg.as_deref(),
            model_res.subagent_env.as_deref(),
        );
        // Claude >= 2.1.87：通过 --session-id 指定会话，跳过 /status 发现
        if let Some(ref sid) = pre_session_id {
            c.arg("--session-id");
            c.arg(sid);
        }
        // 任务级按需挂载参数（--mcp-config / --plugin-dir / 单次 --settings）：
        // 统一放在 --session-id 与位置 prompt 之前，确保 --mcp-config 可变参数后紧跟 --flag。
        let cap_args = capability_cli_args_for_task(
            &task_id,
            mcp_config_path.as_deref(),
            plugin_dir.as_deref(),
            task_settings_path.as_deref(),
            strict_mcp,
            claude_pass_settings,
        );
        if !cap_args.is_empty() {
            for a in cap_args {
                c.arg(a);
            }
        } else if claude_pass_settings {
            // Claude:通过 `--settings <Nezha 自有文件>` 一并注入 hooks(可信时)与 tui:"default"。
            if let Ok(p) = crate::hooks::nezha_claude_settings_path() {
                if p.exists() {
                    c.arg("--settings");
                    c.arg(p.to_string_lossy().as_ref());
                }
            }
        }
        // 空 prompt 时不传 positional arg，让 Claude 进入交互式 REPL
        if !final_prompt.is_empty() {
            c.arg(&final_prompt);
        }
        c
    };
    cmd.cwd(&project_path);
    setup_env(&mut cmd);
    // shell 任务也要带上这些变量：纯终端里手敲的 claude 靠继承它们才会上报 hook
    // （use_hooks 对 shell 恒为 false —— shell 自己没有 hook，但它的子进程有）。
    if use_hooks || agent == "shell" {
        setup_nezha_env(&mut cmd, &task_id, &agent);
    }
    for (key, value) in &launch.extra_env {
        cmd.env(key, value);
    }

    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    register_pty_handles(&task_manager, &task_id, pair.master, writer, child, size)?;

    crate::event_watcher::note_status(&task_id, "idle");
    let _ = app.emit(
        "task-status",
        serde_json::json!({ "task_id": task_id, "status": "idle" }),
    );

    // hook 可信时不创建 session 转发通道,也不拉起轮询 watcher。
    //
    // shell（纯终端任务）也要跳过 —— 这条轮询是给 claude 找会话文件用的，手段是
    // **往 PTY 里敲 `/status`**（找不到就重试，最多 5 次）：shell 没有 `/status` 这回事，
    // 敲进去就是一条"command not found"，还会和鼠标上报之类的输入混在一起被 shell 当命令
    // 执行（实测刷屏 `45M/status`）。resume_task 里一直有这道守卫，run_task 这处漏了。
    let session_tx = if use_hooks || agent == "shell" {
        None
    } else {
        let (session_tx, session_rx) = std::sync::mpsc::channel::<String>();
        spawn_status_session_watcher(
            app.clone(),
            task_id.clone(),
            project_path.clone(),
            session_rx,
            pre_session_id,
            final_prompt.is_empty(),
        );
        Some(session_tx)
    };
    spawn_pty_reader(
        &task_id,
        OutputSink::Channel(on_output),
        PtyEmitMode::Batched {
            flush_interval: PTY_EMIT_FLUSH_INTERVAL,
            max_batch_bytes: PTY_EMIT_MAX_BATCH_BYTES,
        },
        reader,
        session_tx,
        None,
    );
    let telemetry_project_id_val = tokio::task::spawn_blocking({
        let p = project_path.clone();
        move || telemetry_project_id(&p)
    })
    .await
    .ok()
    .flatten();
    crate::telemetry::emit(
        crate::telemetry::catalog::kind::TASK_CREATED,
        Some(&task_id),
        telemetry_project_id_val.as_deref(),
        None,
        "host",
        serde_json::json!({
            "source": "manual",
            "agent": telemetry_agent,
            "permissionMode": telemetry_perm,
            "promptExcerpt": telemetry_prompt_excerpt,
            "hasAttachments": telemetry_has_attachments,
        }),
    );
    emit_task_model_events(
        &model_res,
        &task_id,
        telemetry_project_id_val.as_deref(),
        model_id.as_deref(),
    );
    spawn_exit_monitor(app, task_id, project_path);

    Ok(())
}

#[tauri::command]
pub async fn cancel_task(
    app: AppHandle,
    task_manager: State<'_, TaskManager>,
    task_id: String,
    project_path: String,
) -> Result<(), String> {
    task_manager.cancelled_tasks.lock().insert(task_id.clone());

    let child_arc = task_manager.child_handles.lock().get(&task_id).cloned();
    let had_live_child = child_arc.is_some();
    if let Some(arc) = child_arc {
        let _ = arc.lock().unwrap().kill();
    } else {
        // Orphaned/interrupted tasks have no live child in this app process.
        // Avoid leaving a stale cancellation marker that would affect a later manual resume.
        task_manager.cancelled_tasks.lock().remove(&task_id);
    }

    // 释放已声明的会话路径，确保相同提示词的任务可以重新运行
    release_claimed_session_paths(&task_manager, &task_id);

    let _ = app.emit(
        "task-status",
        serde_json::json!({ "task_id": task_id, "status": "cancelled" }),
    );
    let cancelled_project_id = tokio::task::spawn_blocking({
        let p = project_path.clone();
        move || telemetry_project_id(&p)
    })
    .await
    .ok()
    .flatten();
    crate::telemetry::emit(
        crate::telemetry::catalog::kind::TASK_CANCELLED,
        Some(&task_id),
        cancelled_project_id.as_deref(),
        None,
        "host",
        serde_json::json!({
            "stage": if had_live_child { "running" } else { "orphaned" },
        }),
    );

    // 清理任务附件
    let _ = fs::remove_dir_all(task_attachments_dir(&project_path, &task_id));
    crate::event_watcher::cleanup_task_events(&task_id);

    Ok(())
}

#[tauri::command]
pub async fn get_active_task_ids(
    task_manager: State<'_, TaskManager>,
) -> Result<Vec<String>, String> {
    Ok(task_manager.child_handles.lock().keys().cloned().collect())
}

#[tauri::command]
pub async fn reset_task_process(
    task_manager: State<'_, TaskManager>,
    task_id: String,
) -> Result<(), String> {
    task_manager.cancelled_tasks.lock().remove(&task_id);
    let child_arc = {
        let mut masters = task_manager.pty_masters.lock();
        let mut writers = task_manager.pty_writers.lock();
        let mut children = task_manager.child_handles.lock();
        let mut sizes = task_manager.pty_sizes.lock();
        masters.remove(&task_id);
        writers.remove(&task_id);
        sizes.remove(&task_id);
        children.remove(&task_id)
    };

    if let Some(arc) = child_arc {
        let _ = arc.lock().unwrap().kill();
    }

    Ok(())
}

#[tauri::command]
pub async fn resume_task(
    app: AppHandle,
    task_manager: State<'_, TaskManager>,
    task_id: String,
    project_path: String,
    agent: String,
    session_id: String,
    _prompt: String,
    permission_mode: String,
    cols: Option<u16>,
    rows: Option<u16>,
    on_output: Channel<String>,
    model_id: Option<String>,
    initial_prompt: Option<String>,
    mcp_config_path: Option<String>,
    plugin_dir: Option<String>,
    task_settings_path: Option<String>,
    strict_mcp: Option<bool>,
) -> Result<(), String> {
    let telemetry_agent = agent.clone();
    let telemetry_perm = permission_mode.clone();
    let telemetry_session_id = session_id.clone();
    task_manager.cancelled_tasks.lock().remove(&task_id);

    let size = PtySize {
        rows: rows.unwrap_or(50),
        cols: cols.unwrap_or(220),
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system()
        .openpty(size)
        .map_err(|e| e.to_string())?;

    let launch = crate::app_settings::get_agent_launch_spec(&agent);
    let agent_bin = launch.program.clone();
    // hook 可信时会话发现/状态由 event_watcher 驱动,跳过轮询 watcher;否则回退,
    // 且不注入 NEZHA_* 守卫变量,避免旧版但已安装 hook 的 agent 与轮询路径并行重复
    // 上报。版本统一走全局带缓存的探测。
    let use_hooks = {
        tokio::task::spawn_blocking(crate::hooks::claude_hooks_usable)
            .await
            .unwrap_or(false)
    };
    let claude_pass_settings = use_hooks
        || tokio::task::spawn_blocking(|| {
            let s = crate::app_settings::load_settings_internal();
            s.claude_force_default_tui
                && crate::app_settings::claude_version_gte(crate::hooks::CLAUDE_TUI_MIN_VERSION)
        })
        .await
        .unwrap_or(false);

    let model_res = if agent == "claude" {
        tokio::task::spawn_blocking({
            let m = model_id.clone();
            move || crate::model_provider::resolve_for_task_launch(m.as_deref())
        })
        .await
        .unwrap_or_default()
    } else {
        crate::model_provider::LaunchModelResolution::default()
    };
    let mut cmd = {
        let mut c = build_claude_cmd(
            &agent_bin,
            &permission_mode,
            model_res.cli_model_arg.as_deref(),
            model_res.subagent_env.as_deref(),
        );
        // 会话文件不存在、或者存在但是空的（任务刚建好就被崩溃/强退带走，CLI 一次都没落过盘）：
        // --resume 会直接 `No conversation found with session ID` 退出 1，任务被标成「失败」。
        // 这种情况改用 --session-id 拿同一个 id 重开一段新对话——任务记录里的 id 和路径不变，
        // 之后真正聊起来就能正常 resume 了。
        let transcript_bytes = |path: &str| {
            crate::session::claude_sessions_dir_for_project(path)
                .map(|dir| dir.join(format!("{session_id}.jsonl")))
                .and_then(|f| {
                    if !f.exists() {
                        // 原 JSONL 被 Claude 30 天保留期清掉时：先从飞流独立归档原子还原回原位置（绝不覆盖已有文件）
                        crate::session_archive::restore_archive_to_path(&f);
                    }
                    std::fs::metadata(&f).ok()
                })
                .map(|m| m.len())
                .unwrap_or(0)
        };
        // 按原路径找一遍，再按符号链接解析后的路径找一遍（/tmp → /private/tmp 这种）。
        let has_transcript = transcript_bytes(&project_path) > 0
            || std::fs::canonicalize(&project_path)
                .ok()
                .and_then(|p| p.to_str().map(str::to_owned))
                .map(|p| transcript_bytes(&p) > 0)
                .unwrap_or(false);
        if has_transcript {
            c.arg("--resume");
            c.arg(&session_id);
        } else {
            c.arg("--session-id");
            c.arg(&session_id);
        }
        // 任务级按需挂载参数同样放在 --resume/--session-id 与位置 prompt 之前。
        let cap_args = capability_cli_args_for_task(
            &task_id,
            mcp_config_path.as_deref(),
            plugin_dir.as_deref(),
            task_settings_path.as_deref(),
            strict_mcp,
            claude_pass_settings,
        );
        if !cap_args.is_empty() {
            for a in cap_args {
                c.arg(a);
            }
        } else if claude_pass_settings {
            if let Ok(p) = crate::hooks::nezha_claude_settings_path() {
                if p.exists() {
                    c.arg("--settings");
                    c.arg(p.to_string_lossy().as_ref());
                }
            }
        }
        // Dispatcher resume_inactive 的新需求作为位置参数追加在所有选项之后；
        // 直接 exec（不经 shell），多行中文天然保留（S0 G0.9 已实测）。
        append_initial_prompt_arg(&mut c, initial_prompt.as_deref());
        c
    };
    cmd.cwd(&project_path);
    setup_env(&mut cmd);
    // shell 任务也要带上这些变量：纯终端里手敲的 claude 靠继承它们才会上报 hook
    // （use_hooks 对 shell 恒为 false —— shell 自己没有 hook，但它的子进程有）。
    if use_hooks || agent == "shell" {
        setup_nezha_env(&mut cmd, &task_id, &agent);
    }
    for (key, value) in &launch.extra_env {
        cmd.env(key, value);
    }

    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    register_pty_handles(&task_manager, &task_id, pair.master, writer, child, size)?;

    crate::event_watcher::note_status(&task_id, "idle");
    let _ = app.emit(
        "task-status",
        serde_json::json!({ "task_id": task_id, "status": "idle" }),
    );

    // resume 时 session_id 已知，直接查找文件并开始监视(hook 可信时跳过)
    // 终端任务没有会话文件，跳过。
    if !use_hooks && agent != "shell" {
        spawn_resume_session_watcher(
            app.clone(),
            task_id.clone(),
            project_path.clone(),
            session_id,
        );
    }
    spawn_pty_reader(
        &task_id,
        OutputSink::Channel(on_output),
        PtyEmitMode::Batched {
            flush_interval: PTY_EMIT_FLUSH_INTERVAL,
            max_batch_bytes: PTY_EMIT_MAX_BATCH_BYTES,
        },
        reader,
        None,
        None,
    );
    let telemetry_project_id_val = tokio::task::spawn_blocking({
        let p = project_path.clone();
        move || telemetry_project_id(&p)
    })
    .await
    .ok()
    .flatten();
    crate::telemetry::emit(
        crate::telemetry::catalog::kind::TASK_RESUMED,
        Some(&task_id),
        telemetry_project_id_val.as_deref(),
        Some(&telemetry_session_id),
        "host",
        serde_json::json!({
            "source": "resume",
            "fromSessionId": telemetry_session_id,
            "agent": telemetry_agent,
            "permissionMode": telemetry_perm,
        }),
    );
    emit_task_model_events(
        &model_res,
        &task_id,
        telemetry_project_id_val.as_deref(),
        model_id.as_deref(),
    );
    spawn_exit_monitor(app, task_id, project_path);

    Ok(())
}

#[tauri::command]
pub async fn fork_task(
    app: AppHandle,
    task_manager: State<'_, TaskManager>,
    task_id: String,
    project_path: String,
    agent: String,
    source_session_id: String,
    permission_mode: String,
    cols: Option<u16>,
    rows: Option<u16>,
    on_output: Channel<String>,
    model_id: Option<String>,
) -> Result<(), String> {
    let telemetry_source_session = source_session_id.clone();
    let telemetry_agent = agent.clone();
    let telemetry_perm = permission_mode.clone();
    let launch_project_path = project_path.clone();
    let launch_task_id = task_id.clone();
    let launch_agent = agent.clone();
    let model_res = if agent == "claude" {
        tokio::task::spawn_blocking({
            let m = model_id.clone();
            move || crate::model_provider::resolve_for_task_launch(m.as_deref())
        })
        .await
        .unwrap_or_default()
    } else {
        crate::model_provider::LaunchModelResolution::default()
    };
    let fork_cli_model = model_res.cli_model_arg.clone();
    let fork_subagent_env = model_res.subagent_env.clone();
    let size = PtySize {
        rows: rows.unwrap_or(50),
        cols: cols.unwrap_or(220),
        pixel_width: 0,
        pixel_height: 0,
    };
    let spawned = tokio::task::spawn_blocking(move || {
        spawn_fork_task_process(
            &launch_project_path,
            &launch_task_id,
            &launch_agent,
            &source_session_id,
            &permission_mode,
            size.cols,
            size.rows,
            fork_cli_model,
            fork_subagent_env,
        )
    })
    .await
    .map_err(|e| format!("Fork task launch failed: {}", e))??;

    task_manager.cancelled_tasks.lock().remove(&task_id);

    let SpawnedForkTask {
        master,
        reader,
        writer,
        child,
        use_hooks,
    } = spawned;
    register_pty_handles(&task_manager, &task_id, master, writer, child, size)?;

    crate::event_watcher::note_status(&task_id, "idle");
    let _ = app.emit(
        "task-status",
        serde_json::json!({ "task_id": task_id, "status": "idle" }),
    );

    // Fork 会生成全新的 session id，不能复用 resume watcher 去绑定父会话。
    // hook 不可用时把 PTY 输出转发给 /status watcher，由它发现并注册新 id。
    let session_tx = if use_hooks {
        None
    } else {
        let (session_tx, session_rx) = std::sync::mpsc::channel::<String>();
        spawn_status_session_watcher(
            app.clone(),
            task_id.clone(),
            project_path.clone(),
            session_rx,
            None,
            false,
        );
        Some(session_tx)
    };
    spawn_pty_reader(
        &task_id,
        OutputSink::Channel(on_output),
        PtyEmitMode::Batched {
            flush_interval: PTY_EMIT_FLUSH_INTERVAL,
            max_batch_bytes: PTY_EMIT_MAX_BATCH_BYTES,
        },
        reader,
        session_tx,
        None,
    );
    let telemetry_project_id_val = tokio::task::spawn_blocking({
        let p = project_path.clone();
        move || telemetry_project_id(&p)
    })
    .await
    .ok()
    .flatten();
    crate::telemetry::emit(
        crate::telemetry::catalog::kind::TASK_FORKED,
        Some(&task_id),
        telemetry_project_id_val.as_deref(),
        None,
        "host",
        serde_json::json!({
            "source": "fork",
            "sourceSessionId": telemetry_source_session,
            "agent": telemetry_agent,
            "permissionMode": telemetry_perm,
        }),
    );
    emit_task_model_events(
        &model_res,
        &task_id,
        telemetry_project_id_val.as_deref(),
        model_id.as_deref(),
    );
    spawn_exit_monitor(app, task_id, project_path);

    Ok(())
}

#[tauri::command]
pub async fn send_input(
    task_manager: State<'_, TaskManager>,
    task_id: String,
    data: String,
) -> Result<(), String> {
    let mut writers = task_manager.pty_writers.lock();
    if let Some(writer) = writers.get_mut(&task_id) {
        writer
            .write_all(data.as_bytes())
            .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// PTY 尺寸变更的统一闸门。
///
/// 前端有多条路径会发尺寸：挂载、字体就绪、首帧、ResizeObserver、spawn/resume 后的
/// reapply。其中挂载类直发绕过了前端 1s 稳定窗口（实测 44~57ms 内 156→151→156 连续
/// applied），每一次 applied 都是一次 SIGWINCH，Claude Code 收到就整屏重画，
/// 旧帧留在回滚区 → 重复渲染、色块宽度不一。所以防抖必须在这里收口：窗口内的新请求
/// 替换旧请求，只有最后一个尺寸会被应用；应用前再与 PTY 当前尺寸比对，相同则跳过，
/// 快速来回抖动因此一次 SIGWINCH 都不发。
const PTY_RESIZE_DEBOUNCE: Duration = Duration::from_millis(300);

struct PendingPtyResize {
    next: (u16, u16),
    source: String,
    generation: u64,
    timer: tokio::task::JoinHandle<()>,
}

#[derive(Clone, Default)]
struct PtyResizeGate {
    pending: Arc<Mutex<HashMap<String, PendingPtyResize>>>,
}

static PTY_RESIZE_GATE: OnceLock<PtyResizeGate> = OnceLock::new();

fn pty_resize_gate() -> &'static PtyResizeGate {
    PTY_RESIZE_GATE.get_or_init(PtyResizeGate::default)
}

impl PtyResizeGate {
    /// 提交最新尺寸。若它已经等于 PTY 当前尺寸，也必须取消此前排队的旧尺寸：
    /// 否则 mount=84 → font=87（当前已是 87）时，font 被去重跳过，旧的 84 却仍会落地。
    fn submit<F>(
        &self,
        task_id: &str,
        current: Option<(u16, u16)>,
        next: (u16, u16),
        source: &str,
        debounce: Duration,
        apply: F,
    ) where
        F: FnOnce(String, (u16, u16), String) + Send + 'static,
    {
        if !should_apply_pty_resize(current, next) {
            self.cancel(task_id);
            return;
        }
        self.schedule(task_id, next, source, debounce, apply);
    }

    /// 登记一次尺寸请求并重启 debounce 定时器；apply 只会拿到窗口结束时的最后尺寸。
    fn schedule<F>(
        &self,
        task_id: &str,
        next: (u16, u16),
        source: &str,
        debounce: Duration,
        apply: F,
    ) where
        F: FnOnce(String, (u16, u16), String) + Send + 'static,
    {
        let mut pending = self.pending.lock();
        let generation = pending
            .get(task_id)
            .map(|p| p.generation.wrapping_add(1))
            .unwrap_or(1);
        if let Some(old) = pending.remove(task_id) {
            old.timer.abort();
            record_pty_resize(task_id, None, old.next, false, &old.source, "coalesced");
        }
        let map = Arc::clone(&self.pending);
        let id = task_id.to_string();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(debounce).await;
            let entry = {
                let mut map = map.lock();
                match map.get(&id) {
                    // 窗口内又有新请求：旧定时器即使没被 abort 掉也不许应用旧尺寸。
                    Some(p) if p.generation == generation => map.remove(&id),
                    _ => None,
                }
            };
            if let Some(p) = entry {
                apply(id, p.next, p.source);
            }
        });
        pending.insert(
            task_id.to_string(),
            PendingPtyResize {
                next,
                source: source.to_string(),
                generation,
                timer,
            },
        );
    }

    fn cancel(&self, task_id: &str) {
        if let Some(p) = self.pending.lock().remove(task_id) {
            p.timer.abort();
        }
    }
}

/// 任务进程销毁时取消还没落地的尺寸，避免把过期尺寸写给新进程。
pub(crate) fn cancel_pending_pty_resize(task_id: &str) {
    pty_resize_gate().cancel(task_id);
}

/// debounce 窗口结束后真正写 PTY 尺寸；与当前尺寸相同则跳过，不发 SIGWINCH。
fn apply_pty_resize_now(task_manager: &TaskManager, task_id: &str, next: (u16, u16), source: &str) {
    let masters = task_manager.pty_masters.lock();
    let Some(master) = masters.get(task_id) else {
        return;
    };
    let current = task_manager.pty_sizes.lock().get(task_id).copied();
    if !should_apply_pty_resize(current, next) {
        record_pty_resize(task_id, current, next, false, source, "skip-same-size");
        return;
    }
    let (cols, rows) = next;
    match master.resize(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(()) => {
            task_manager
                .pty_sizes
                .lock()
                .insert(task_id.to_string(), next);
            record_pty_resize(task_id, current, next, true, source, "applied");
        }
        Err(error) => {
            record_pty_resize(
                task_id,
                current,
                next,
                false,
                source,
                &format!("error: {error}"),
            );
        }
    }
}

fn should_apply_pty_resize(current: Option<(u16, u16)>, next: (u16, u16)) -> bool {
    current != Some(next)
}

#[tauri::command]
pub async fn resize_pty(
    app: AppHandle,
    task_manager: State<'_, TaskManager>,
    task_id: String,
    cols: u16,
    rows: u16,
    source: Option<String>,
) -> Result<(), String> {
    // 兜底：拒绝畸形尺寸。FitAddon 在容器 display:none 时可能算出 cols=2，前端
    // 三层防御漏掉的话，会把 Claude Code 这类全屏 TUI 通过 SIGWINCH
    // 排版打散到一字一行且不可恢复。前端任何路径有 bug，这里也得挡住。
    if cols < 2 || rows < 2 || cols > 10_000 || rows > 10_000 {
        return Ok(());
    }
    // PTY 已销毁/未创建：直接忽略，也不给它留 debounce 定时器。
    if !task_manager.pty_masters.lock().contains_key(&task_id) {
        return Ok(());
    }
    let next = (cols, rows);
    let source = source.unwrap_or_else(|| "unknown".to_string());
    let current = task_manager.pty_sizes.lock().get(&task_id).copied();
    record_pty_resize(&task_id, current, next, false, &source, "request");
    // 真正的 resize 统一走闸门：前端任何路径（含挂载/字体/首帧直发）都一样要等
    // 窗口结束。即使 next 与当前尺寸相同，也要让 submit 取消此前排队的旧尺寸。
    pty_resize_gate().submit(
        &task_id,
        current,
        next,
        &source,
        PTY_RESIZE_DEBOUNCE,
        move |id, next, source| {
            let task_manager = app.state::<TaskManager>();
            apply_pty_resize_now(&task_manager, &id, next, &source);
        },
    );
    Ok(())
}

#[cfg(test)]
mod pty_resize_tests {
    use super::should_apply_pty_resize;

    #[test]
    fn same_size_does_not_trigger_another_tui_redraw() {
        assert!(!should_apply_pty_resize(Some((87, 50)), (87, 50)));
    }

    #[test]
    fn changed_or_unknown_size_is_applied() {
        assert!(should_apply_pty_resize(None, (87, 50)));
        assert!(should_apply_pty_resize(Some((87, 50)), (80, 50)));
        assert!(should_apply_pty_resize(Some((87, 50)), (87, 40)));
    }
}

#[cfg(test)]
mod pty_resize_gate_tests {
    use super::{should_apply_pty_resize, PtyResizeGate};
    use parking_lot::Mutex;
    use std::sync::Arc;
    use std::time::Duration;

    /// 实测抖动形态：44~57ms 内 156→151→156 连续请求。闸门只落地最后一次；
    /// 最后一次若与 PTY 当前尺寸一致，should_apply_pty_resize 会把它跳过，
    /// 于是一次 SIGWINCH 都不发。
    #[tokio::test]
    async fn rapid_flip_flop_requests_are_coalesced_into_the_last_size() {
        let gate = PtyResizeGate::default();
        let applied = Arc::new(Mutex::new(Vec::new()));
        for (cols, source) in [
            (151u16, "mount"),
            (156, "mount-raf"),
            (151, "observer"),
            (156, "observer"),
        ] {
            let sink = Arc::clone(&applied);
            gate.schedule(
                "task",
                (cols, 60),
                source,
                Duration::from_millis(40),
                move |id, next, _source| {
                    assert_eq!(id, "task");
                    sink.lock().push(next);
                },
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(applied.lock().as_slice(), &[(156, 60)]);
        assert!(
            !should_apply_pty_resize(Some((156, 60)), (156, 60)),
            "合并后尺寸回到原值时必须被去重，不再触发 SIGWINCH"
        );
        assert!(gate.pending.lock().is_empty());
    }

    #[tokio::test]
    async fn quiet_size_change_is_applied_once_after_the_window() {
        let gate = PtyResizeGate::default();
        let applied = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&applied);
        gate.schedule(
            "task",
            (120, 40),
            "observer",
            Duration::from_millis(30),
            move |_id, next, source| {
                assert_eq!(source, "observer");
                sink.lock().push(next);
            },
        );
        assert!(applied.lock().is_empty(), "窗口结束前不能提前应用");
        tokio::time::sleep(Duration::from_millis(90)).await;
        assert_eq!(applied.lock().as_slice(), &[(120, 40)]);
    }

    #[tokio::test]
    async fn cancelled_task_never_applies_its_pending_resize() {
        let gate = PtyResizeGate::default();
        let applied = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&applied);
        gate.schedule(
            "task",
            (120, 40),
            "mount",
            Duration::from_millis(30),
            move |_id, next, _source| {
                sink.lock().push(next);
            },
        );
        gate.cancel("task");
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(applied.lock().is_empty());
        assert!(gate.pending.lock().is_empty());
    }

    #[tokio::test]
    async fn same_as_current_request_cancels_stale_pending_size() {
        let gate = PtyResizeGate::default();
        let applied = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&applied);
        // 实测：mount 先报 84；font 随后报 87，而 PTY 当前本来就是 87。
        gate.schedule(
            "task",
            (84, 48),
            "mount",
            Duration::from_millis(30),
            move |_id, next, _source| {
                sink.lock().push(next);
            },
        );
        gate.submit(
            "task",
            Some((87, 48)),
            (87, 48),
            "font",
            Duration::from_millis(30),
            move |_id, next, _source| {
                panic!("同尺寸请求不应安排新的 resize: {next:?}");
            },
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(applied.lock().is_empty(), "旧的 84 列不能再落地");
        assert!(gate.pending.lock().is_empty());
    }
}

#[cfg(test)]
mod exit_status_tests {
    use super::exit_status;

    #[test]
    fn exit_code_alone_does_not_decide() {
        // 正常 /exit（退出码 1）但没在干活 → 已完成，别标红
        assert_eq!(exit_status(false, true, false), "done");
    }

    #[test]
    fn never_started_is_failed() {
        // CLI 起不来 / --resume 失败：从没产生过会话
        assert_eq!(exit_status(false, false, false), "failed");
    }

    #[test]
    fn crashed_while_working_is_failed() {
        assert_eq!(exit_status(false, true, true), "failed");
    }

    #[test]
    fn clean_exit_is_done() {
        assert_eq!(exit_status(true, true, false), "done");
        assert_eq!(exit_status(true, false, false), "done");
    }
}

#[cfg(test)]
mod capability_pty_args_tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    #[test]
    fn capability_paths_must_stay_inside_task_dir() {
        let tmp = temp_dir("pty-cap-paths");
        let task_dir = tmp.path.join("tasks").join("task_ok");
        std::fs::create_dir_all(task_dir.join("plugin")).unwrap();
        std::fs::write(task_dir.join("mcp.json"), "{}").unwrap();
        let outside = tmp.path.join("outside.json");
        std::fs::write(&outside, "{}").unwrap();

        let sel = resolve_capability_paths_in(
            &tmp.path,
            "task_ok",
            Some(task_dir.join("mcp.json").to_str().unwrap()),
            Some(task_dir.join("plugin").to_str().unwrap()),
            Some(outside.to_str().unwrap()),
            true,
        );
        assert!(sel.mcp_config.is_some());
        assert!(sel.plugin_dir.is_some());
        assert!(sel.task_settings.is_none(), "outside path rejected");
        assert!(sel.strict_mcp);

        // strict_mcp 无 mcp.json 时强制 false
        let sel2 = resolve_capability_paths_in(&tmp.path, "task_ok", None, Some(task_dir.join("plugin").to_str().unwrap()), None, true);
        assert!(!sel2.strict_mcp);
        assert!(resolve_capability_paths_in(&tmp.path, "../evil", None, None, None, false).mcp_config.is_none());
    }

    #[test]
    fn mcp_config_variadic_always_followed_by_flag_never_prompt() {
        let sel = CapabilityPtySelection {
            mcp_config: Some("/cap/tasks/t1/mcp.json".into()),
            plugin_dir: None,
            task_settings: None,
            strict_mcp: true,
        };
        let args = build_capability_cli_args(&sel, None, false);
        // --mcp-config <path> [--strict-mcp-config] ... 每个 --mcp-config 值之后直到下一个 --flag 之间只能有一个非 flag 值（仅 path 一个）
        let pos = args.iter().position(|a| a == "--mcp-config").unwrap();
        assert_eq!(args[pos + 1], "/cap/tasks/t1/mcp.json");
        assert_eq!(args[pos + 2], "--strict-mcp-config");
        assert_eq!(args[pos + 3], "--settings");
        assert_eq!(args[pos + 4], "{}");
        // 模拟追加 --session-id sid 与位置 prompt 后，mcp-config 消费段内只有 path 一个值，下一个就是 --strict-mcp-config 旗标
        let mut full = args.clone();
        full.extend(["--session-id".into(), "sid".into(), "帮我处理 PDF".into()]);
        let sid_pos = full.iter().position(|a| a == "--session-id").unwrap();
        assert_eq!(&full[pos..sid_pos], &["--mcp-config", "/cap/tasks/t1/mcp.json", "--strict-mcp-config", "--settings", "{}"]);
        assert_eq!(full.last().unwrap(), "帮我处理 PDF");

        // 无任务 settings 但有默认 settings 文件路径时使用默认文件（保留 hooks）
        let tmp = temp_dir("pty-cap-defsettings");
        let def = tmp.path.join("claude-settings.json");
        std::fs::write(&def, "{\"hooks\":{}}").unwrap();
        let args2 = build_capability_cli_args(&sel, Some(def.to_str().unwrap()), true);
        assert_eq!(args2.last().unwrap(), &def.to_string_lossy().to_string());

        // task settings 优先于默认 settings
        let sel3 = CapabilityPtySelection { task_settings: Some("/cap/tasks/t1/settings.json".into()), ..sel };
        let args3 = build_capability_cli_args(&sel3, Some(def.to_str().unwrap()), true);
        assert_eq!(args3.last().unwrap(), "/cap/tasks/t1/settings.json");

        // 全部为空 → 返回空 vec 不改变原行为
        assert!(build_capability_cli_args(&CapabilityPtySelection::default(), Some("/x"), true).is_empty());
    }
}
