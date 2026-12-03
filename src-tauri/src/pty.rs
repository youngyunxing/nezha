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
/// 最终使写入进程（Claude/Codex）的 write() 系统调用阻塞，从源头限流。
const PTY_EMIT_CHANNEL_CAPACITY: usize = 32;

/// 每个任务最后一次读到 PTY 输出的时间。
///
/// Claude Code 的 Stop hook 只代表「模型认为这一轮结束了」，它可能先于最后一大段
/// PTY 输出被前端读完（实测 Stop 之后 raw 还会继续写 8–10 秒）。状态机如果立刻把
/// Stop 翻成 awaiting_review、前端又在可见时自动置 idle，就会在终端还在刷最后一段时
/// 显示「空闲待命」。event_watcher 用它等输出真正静下来再收尾。
static LAST_PTY_OUTPUT: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

fn last_pty_output() -> &'static Mutex<HashMap<String, Instant>> {
    LAST_PTY_OUTPUT.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn note_pty_output(task_id: &str) {
    last_pty_output()
        .lock()
        .insert(task_id.to_string(), Instant::now());
}

/// 距离最后一次 PTY 输出过去了多久；从未记录过输出时返回 None。
pub(crate) fn pty_output_quiet_for(task_id: &str) -> Option<Duration> {
    last_pty_output().lock().get(task_id).map(Instant::elapsed)
}

pub(crate) fn clear_pty_output_state(task_id: &str) {
    last_pty_output().lock().remove(task_id);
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

fn has_task_session(app: &AppHandle, task_id: &str, is_codex: bool) -> bool {
    let tm = app.state::<TaskManager>();
    // kimi 走索引轮询绑定的会话表；三张表任一命中即视为"曾建立过会话"
    if tm.kimi_sessions.lock().contains_key(task_id) {
        return true;
    }
    if is_codex {
        tm.codex_sessions.lock().contains_key(task_id)
    } else {
        tm.claude_sessions.lock().contains_key(task_id)
    }
}

/// 任务结束后，等待会话注册完成，最长等待 500ms。
fn wait_for_session(app: &AppHandle, task_id: &str, is_codex: bool) {
    let deadline = Instant::now() + SESSION_WAIT_MAX;
    while Instant::now() < deadline {
        if has_task_session(app, task_id, is_codex) {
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

fn finalize_task_exit(
    app: &AppHandle,
    task_id: &str,
    project_path: &str,
    is_codex: bool,
    exit_ok: bool,
    exit_code: Option<u32>,
) {
    let is_cancelled = app
        .state::<TaskManager>()
        .cancelled_tasks
        .lock()
        .remove(task_id);

    let had_agent_session;
    {
        let tm = app.state::<TaskManager>();
        tm.remove_pty_handles(task_id);
        let kimi_info = tm.kimi_sessions.lock().remove(task_id);
        let kimi_path = kimi_info.map(|info| info.session_path);
        let codex_info = tm.codex_sessions.lock().remove(task_id);
        let codex_path = codex_info.map(|info| info.session_path);
        let claude_info = tm.claude_sessions.lock().remove(task_id);
        let claude_path = claude_info.as_ref().map(|info| info.session_path.clone());
        had_agent_session = if kimi_path.is_some() {
            true
        } else if is_codex {
            codex_path.is_some()
        } else {
            // lazy attach 注入的占位条目不算"曾真正建立过会话"，
            // 否则 Claude 异常退出会被误标为 done。
            claude_info
                .as_ref()
                .map(|info| !info.is_placeholder)
                .unwrap_or(false)
        };
        let mut claimed = tm.claimed_session_paths.lock();
        if let Some(path) = kimi_path {
            claimed.remove(&path);
        }
        if let Some(path) = codex_path {
            claimed.remove(&path);
        }
        if let Some(path) = claude_path {
            claimed.remove(&path);
        }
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
    let _ = app.emit("task-status", payload);

    let _ = fs::remove_dir_all(task_attachments_dir(project_path, task_id));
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
    let codex_path = task_manager
        .codex_sessions
        .lock()
        .get(task_id)
        .map(|info| info.session_path.clone());
    let claude_path = task_manager
        .claude_sessions
        .lock()
        .get(task_id)
        .map(|info| info.session_path.clone());
    let mut claimed = task_manager.claimed_session_paths.lock();
    if let Some(path) = codex_path {
        claimed.remove(&path);
    }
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

    // 设置终端类型，使 Claude Code / Codex 输出正确的转义序列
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
fn spawn_exit_monitor(app: AppHandle, task_id: String, project_path: String, is_codex: bool) {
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
            wait_for_session(&app, &task_id, is_codex);
            finalize_task_exit(&app, &task_id, &project_path, is_codex, exit_ok, exit_code);
            return;
        }

        std::thread::sleep(Duration::from_millis(100));
    });
}

/// 为 Claude 命令构建 CommandBuilder，并添加权限标志。
fn build_claude_cmd(agent_bin: &str, permission_mode: &str) -> CommandBuilder {
    let mut c = CommandBuilder::new(agent_bin);
    // Claude Code v2.1.150+ 默认开 xterm 鼠标上报(mode 1002),会吞掉 xterm.js 的
    // 原生拖动框选;关掉后滚轮回退到 xterm scrollback。
    c.env("CLAUDE_CODE_DISABLE_MOUSE", "1");
    match permission_mode {
        "ask" => {
            c.arg("--permission-mode");
            c.arg("default");
        }
        "auto_edit" => {
            c.arg("--permission-mode");
            c.arg("acceptEdits");
        }
        "full_access" => {
            c.arg("--dangerously-skip-permissions");
        }
        _ => {}
    }
    c
}

/// 为 Codex 命令构建 CommandBuilder，并添加权限标志。
fn build_codex_cmd(agent_bin: &str, permission_mode: &str) -> CommandBuilder {
    let mut c = CommandBuilder::new(agent_bin);
    match permission_mode {
        "auto_edit" => {
            // 等价于已弃用的 --full-auto（codex >= 0.128 已移除该别名）：
            // 工作区内自动写、越界命令才升级审批。
            c.arg("--sandbox");
            c.arg("workspace-write");
            c.arg("-a");
            c.arg("on-request");
        }
        "full_access" => {
            c.arg("--dangerously-bypass-approvals-and-sandbox");
        }
        _ => {}
    }
    c
}

fn append_fork_session_args(command: &mut CommandBuilder, is_codex: bool, source_session_id: &str) {
    if is_codex {
        command.arg("fork");
        command.arg(source_session_id);
    } else {
        command.arg("--resume");
        command.arg(source_session_id);
        command.arg("--fork-session");
    }
}

struct SpawnedForkTask {
    master: Box<dyn portable_pty::MasterPty + Send>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    is_codex: bool,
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
) -> Result<SpawnedForkTask, String> {
    validate_task_project_path(project_path)?;

    // claude 有 --fork-session，codex 有 exec resume 的派生语义；kimi 要分叉得先跑
    // `kimi fork <id> -y` 拿到新会话 id 再 resume（两步，还没接）。在那之前直接拒 ——
    // 别把 claude 的参数塞给 kimi 二进制起一个坏会话（前端也不给它挂 Fork 按钮）。
    if !matches!(agent, "claude" | "codex") {
        return Err(format!("Fork is not supported for agent: {}", agent));
    }

    let launch = crate::app_settings::get_agent_launch_spec(agent);
    let agent_bin = launch.program.clone();
    let is_codex = agent == "codex";
    let use_hooks = crate::hooks::usable_for(agent);
    let claude_pass_settings = !is_codex
        && (use_hooks || {
            let settings = crate::app_settings::load_settings_internal();
            settings.claude_force_default_tui
                && crate::app_settings::claude_version_gte(crate::hooks::CLAUDE_TUI_MIN_VERSION)
        });

    let mut command = if is_codex {
        let mut command = build_codex_cmd(&agent_bin, permission_mode);
        if use_hooks {
            command.arg("--dangerously-bypass-hook-trust");
        }
        append_fork_session_args(&mut command, true, source_session_id);
        command
    } else {
        let mut command = build_claude_cmd(&agent_bin, permission_mode);
        append_fork_session_args(&mut command, false, source_session_id);
        if claude_pass_settings {
            if let Ok(path) = crate::hooks::nezha_claude_settings_path() {
                if path.exists() {
                    command.arg("--settings");
                    command.arg(path.to_string_lossy().as_ref());
                }
            }
        }
        command
    };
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
        is_codex,
        use_hooks,
    })
}

#[cfg(test)]
mod fork_command_tests {
    use super::*;
    use std::ffi::OsStr;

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
    fn builds_codex_fork_arguments() {
        let mut command = CommandBuilder::new("codex");
        append_fork_session_args(&mut command, true, "session-id");

        assert_eq!(
            command.get_argv(),
            &vec![
                OsStr::new("codex").to_owned(),
                OsStr::new("fork").to_owned(),
                OsStr::new("session-id").to_owned(),
            ]
        );
    }

    #[test]
    fn builds_claude_fork_arguments() {
        let mut command = CommandBuilder::new("claude");
        append_fork_session_args(&mut command, false, "session-id");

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
) -> Result<(), String> {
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
    let is_codex = agent == "codex";

    // 版本统一走全局探测（带缓存），判断是否支持 --session-id。
    // 缓存未命中时 *_version_gte 会启子进程探测，故放进 spawn_blocking 避免阻塞 async runtime。
    let use_explicit_session = agent != "shell"
        && !is_codex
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
    // 先于 cmd 构建计算,因为 Codex 的 --dangerously-bypass-hook-trust 必须加在
    // `--`/positional prompt 之前。
    let use_hooks = {
        let agent = agent.clone();
        tokio::task::spawn_blocking(move || crate::hooks::usable_for(&agent))
            .await
            .unwrap_or(false)
    };
    // Claude 是否要传 --settings:hook 可信 或 (force_default_tui 开启且 Claude
    // 版本支持 tui 字段) 任一为真即需要。判断逻辑与 hooks::nezha_claude_settings_needed
    // 保持一致,使文件状态与命令行参数同步。
    let claude_pass_settings = !is_codex
        && (use_hooks
            || tokio::task::spawn_blocking(|| {
                let s = crate::app_settings::load_settings_internal();
                s.claude_force_default_tui
                    && crate::app_settings::claude_version_gte(crate::hooks::CLAUDE_TUI_MIN_VERSION)
            })
            .await
            .unwrap_or(false));

    // 「终端」不是 agent：直接起用户的登录 shell（与内嵌 shell 面板同一条路径）——
    // 不注入 hook、不预置 session id、prompt 也不写进去。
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
    } else if agent == "kimi" {
        // Kimi 没有"预置会话 id"的入口（-S 只用于恢复），也没有命令行初始提示
        // （-p/--prompt 是一次性非交互模式），所以交互式任务只带权限模式启动；
        // 会话 id 靠 session_index.jsonl 轮询延迟绑定（见 session.rs::spawn_kimi_session_watcher）。
        let mut c = CommandBuilder::new(&agent_bin);
        if permission_mode == "full_access" {
            c.arg("--auto");
        }
        c
    } else if is_codex {
        let mut c = build_codex_cmd(&agent_bin, &permission_mode);
        // Codex 对非 managed 的 command hook 默认要求 trust,Nezha 注入的是新 hash 会被
        // skip;由 Nezha 注入、来源可信,这里免 trust 直接运行。必须在 `--`/prompt 之前。
        if use_hooks {
            c.arg("--dangerously-bypass-hook-trust");
        }
        // 空 prompt 时不传 positional arg，让 CLI 进入交互式 REPL
        if !final_prompt.is_empty() {
            c.arg("--");
            c.arg(&final_prompt);
        }
        c
    } else {
        let mut c = build_claude_cmd(&agent_bin, &permission_mode);
        // Claude >= 2.1.87：通过 --session-id 指定会话，跳过 /status 发现
        if let Some(ref sid) = pre_session_id {
            c.arg("--session-id");
            c.arg(sid);
        }
        // Claude:通过 `--settings <Nezha 自有文件>` 一并注入 hooks(可信时)与
        // tui:"default"(force_default_tui 开启时)。用户 ~/.claude/settings.json 中
        // 未提及的 key 保留;`tui` 是有意覆盖,见 build_claude_settings_value 注释。
        // 守卫文件存在性:防御上游 save_* 漏调 regenerate 导致路径过时的边角场景。
        if claude_pass_settings {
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

    // kimi 没有预置 id 的入口：装了 hook 就靠 SessionStart 的 payload 立刻拿到会话 id
    // （见 event_watcher::handle_session_start），只有 hook 不可用时才退回轮询索引。
    if agent == "kimi" && !use_hooks {
        crate::session::spawn_kimi_session_watcher(
            app.clone(),
            task_id.clone(),
            project_path.clone(),
        );
    }

    crate::event_watcher::note_status(&task_id, "idle");
    let _ = app.emit(
        "task-status",
        serde_json::json!({ "task_id": task_id, "status": "idle" }),
    );

    // hook 可信时不创建 session 转发通道,也不拉起轮询 watcher。
    //
    // 另外两类也要跳过 —— 这条轮询是给 claude/codex 找会话文件用的，手段是**往 PTY 里敲
    // `/status`**（找不到就重试，最多 5 次）：
    //   - shell（纯终端任务）：shell 没有 `/status` 这回事，敲进去就是一条"command not found"，
    //     还会和鼠标上报之类的输入混在一起被 shell 当命令执行（实测刷屏 `45M/status`）。
    //     resume_task 里一直有这道守卫，run_task 这处漏了。
    //   - kimi：没有 `/status`，也不按项目分目录存会话：既污染终端输入，又可能把同项目下
    //     别人的 claude 会话认成这个 kimi 任务的（kimi 的会话来源见 session.rs 的
    //     spawn_kimi_session_watcher，走 session_index.jsonl）。
    let session_tx = if use_hooks || agent == "kimi" || agent == "shell" {
        None
    } else {
        let (session_tx, session_rx) = std::sync::mpsc::channel::<String>();
        spawn_status_session_watcher(
            app.clone(),
            task_id.clone(),
            project_path.clone(),
            is_codex,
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
    spawn_exit_monitor(app, task_id, project_path, is_codex);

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
) -> Result<(), String> {
    task_manager.cancelled_tasks.lock().remove(&task_id);

    // kimi 的会话 id 可能被嵌套 agent 的 hook 污染。先验证并解析 wire 路径，
    // 再创建 PTY，避免把 Claude 的裸 UUID 交给 `kimi --session` 后整进程退出。
    let kimi_resume_wire = if agent == "kimi" {
        Some(crate::session::kimi_resume_wire_path(&session_id)?)
    } else {
        None
    };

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
    // 先于 cmd 构建计算,因 Codex 的 bypass flag 需加在 `resume` 子命令之前。
    let use_hooks = {
        let agent = agent.clone();
        tokio::task::spawn_blocking(move || crate::hooks::usable_for(&agent))
            .await
            .unwrap_or(false)
    };
    let claude_pass_settings = agent != "codex"
        && (use_hooks
            || tokio::task::spawn_blocking(|| {
                let s = crate::app_settings::load_settings_internal();
                s.claude_force_default_tui
                    && crate::app_settings::claude_version_gte(crate::hooks::CLAUDE_TUI_MIN_VERSION)
            })
            .await
            .unwrap_or(false));

    let mut cmd = if agent == "kimi" {
        // kimi 恢复：--session <id>（id 是会话目录名 session_<uuid>，见 session.rs）。
        // 必须在原工作目录里跑，否则 CLI 拒绝恢复（Orca 那边也踩过）。
        let mut c = CommandBuilder::new(&agent_bin);
        c.cwd(&project_path);
        c.arg("--session");
        c.arg(&session_id);
        if permission_mode == "full_access" {
            c.arg("--auto");
        }
        c
    } else if agent == "codex" {
        let mut c = build_codex_cmd(&agent_bin, &permission_mode);
        // Nezha 注入的 hook 默认未信任会被 Codex skip;来源可信,免 trust 直接运行。
        if use_hooks {
            c.arg("--dangerously-bypass-hook-trust");
        }
        c.arg("resume");
        c.arg(&session_id);
        c
    } else {
        let mut c = build_claude_cmd(&agent_bin, &permission_mode);
        // 会话文件不存在、或者存在但是空的（任务刚建好就被崩溃/强退带走，CLI 一次都没落过盘）：
        // --resume 会直接 `No conversation found with session ID` 退出 1，任务被标成「失败」。
        // 这种情况改用 --session-id 拿同一个 id 重开一段新对话——任务记录里的 id 和路径不变，
        // 之后真正聊起来就能正常 resume 了。
        let transcript_bytes = |path: &str| {
            crate::session::claude_sessions_dir_for_project(path)
                .map(|dir| dir.join(format!("{session_id}.jsonl")))
                .and_then(|f| std::fs::metadata(f).ok())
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
        // 同 run_task:hooks + force_default_tui 共用 --settings 通道。
        if claude_pass_settings {
            if let Ok(p) = crate::hooks::nezha_claude_settings_path() {
                if p.exists() {
                    c.arg("--settings");
                    c.arg(p.to_string_lossy().as_ref());
                }
            }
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

    let is_codex = agent == "codex";

    // kimi：没有 hook，状态靠 wire.jsonl 的增量推。恢复入口已经按会话目录
    // 反查并校验过 wire 路径，索引被裁剪也不影响状态监视。
    if let Some(wire) = kimi_resume_wire {
        crate::session::spawn_kimi_status_watcher(app.clone(), task_id.clone(), wire);
    }

    // resume 时 session_id 已知，直接查找文件并开始监视(hook 可信时跳过)
    // 终端任务没有会话文件，跳过。
    if !use_hooks && agent != "shell" && agent != "kimi" {
        spawn_resume_session_watcher(
            app.clone(),
            task_id.clone(),
            project_path.clone(),
            session_id,
            is_codex,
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
    spawn_exit_monitor(app, task_id, project_path, is_codex);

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
) -> Result<(), String> {
    let launch_project_path = project_path.clone();
    let launch_task_id = task_id.clone();
    let launch_agent = agent.clone();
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
        is_codex,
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
            is_codex,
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
    spawn_exit_monitor(app, task_id, project_path, is_codex);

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
/// applied），每一次 applied 都是一次 SIGWINCH，Claude Code / Codex 收到就整屏重画，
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
    // 三层防御漏掉的话，会把 Claude Code / Codex 这类全屏 TUI 通过 SIGWINCH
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
    if !should_apply_pty_resize(current, next) {
        return Ok(());
    }
    // 真正的 resize 统一走闸门：前端任何路径（含挂载/字体/首帧直发）都一样要等
    // 窗口结束，窗口内被更新尺寸替换掉的请求永远不会触发 SIGWINCH。
    pty_resize_gate().schedule(
        &task_id,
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
