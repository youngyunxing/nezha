//! 监听 hook 脚本写入的 events.jsonl,把事件投递给前端。
//!
//! 工作机制:
//! - 一个长驻线程,200ms 轮询 `~/.nezha/events/<task_id>/events.jsonl`
//! - 每个文件维护 byte offset,只读增量行
//! - 解析每行 JSON 后,按 event 字段 dispatch:
//!   * SessionStart → 注册 session 到 TaskManager + emit `task-session`
//!   * Notification(Claude permission_prompt、elicitation_dialog)
//!     → `task-status` = input_required(agent 真正需要用户介入:工具审批、问询)
//!   * UserPromptSubmit / PostToolUse → `task-status` = running(清除 input/awaiting)
//!   * Stop(Claude)→ `task-status` = awaiting_review(交互式 REPL 一轮结束、
//!     等待用户验收;进程不退出,PTY exit monitor 不会触发)。Claude 不能靠 Notification
//!     兜底——其"空闲等待输入" Notification 约 60s 后才触发,会让角标晚一分钟才出现。
//!     语义上 Stop 表示"agent 自认为做完了",和工具审批是不同信号,前端看板要分列。
//!     PTY 真正退出后由 finalize_task_exit 覆写为 done/failed,看板就会移出该列。
//!   * SubagentStop → 不主动 emit,交给 PTY exit monitor 处理终态
//!
//! 事件驱动(而非固定间隔轮询):空闲时几乎零唤醒,有写入时近乎即时响应,
//! 把过去最坏 200ms 的轮询等待砍掉。watcher 初始化失败时回退到固定间隔
//! 轮询(FALLBACK_INTERVAL),并以同一间隔作为兜底唤醒,防止漏事件导致状态卡住。

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::session::ClaudeSessionInfo;
use crate::TaskManager;

/// watcher 不可用(初始化失败)时的回退轮询间隔;watcher 正常时也用作兜底唤醒
/// 间隔——即便漏掉某次文件事件,最坏也在此间隔内被重新扫描到。
const FALLBACK_INTERVAL: Duration = Duration::from_secs(1);

/// Stop 之后要等 PTY 输出安静这么久，才把它翻成「有新回复」。
/// Claude 的 Stop 会早于最后一段输出落完（实测 8–10 秒），提前收尾会让终端还在画时
/// 状态已经变成「空闲待命」。1 秒足够覆盖普通输出的尾帧，又不会让正常结束显得迟钝。
const STOP_OUTPUT_QUIET: Duration = Duration::from_millis(1000);
/// 输出持续不停时的兜底：不能因为某个 TUI 一直重画就永远不结束这一轮。
const STOP_MAX_WAIT: Duration = Duration::from_secs(15);

/// 每个任务的活动代次。任何新的 hook 事件都会递增；延迟收尾的 Stop 发现代次变了
/// 就作废，避免上一轮的 Stop 晚到后把刚开始的新一轮又标成「有新回复」。
static ACTIVITY_EPOCH: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

fn activity_epoch() -> &'static Mutex<HashMap<String, u64>> {
    ACTIVITY_EPOCH.get_or_init(|| Mutex::new(HashMap::new()))
}

fn bump_activity_epoch(task_id: &str) -> u64 {
    // 任何新的 hook 活动都取消此前 Stop 注册的 worklog 空闲防抖（新事件重置计时）。
    crate::autonomy::worklog::cancel_idle_timer(task_id);
    let mut epochs = activity_epoch().lock();
    let next = epochs.get(task_id).copied().unwrap_or(0) + 1;
    epochs.insert(task_id.to_string(), next);
    next
}

fn current_activity_epoch(task_id: &str) -> u64 {
    activity_epoch().lock().get(task_id).copied().unwrap_or(0)
}

#[derive(Clone, Debug, Deserialize)]
struct HookEvent {
    #[serde(default)]
    task_id: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    event: String,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    transcript_path: String,
    #[serde(default)]
    notification_type: String,
    #[serde(default)]
    prompt_chars: u64,
    #[serde(default)]
    cwd: String,
}

pub fn start(app: AppHandle) {
    // 在独立的长驻线程上跑轮询循环。不能用 tokio::spawn_blocking——
    // setup() 闭包运行在主线程,此时尚无 Tokio runtime 上下文,会 panic。
    thread::spawn(move || run_loop(app));
}

fn run_loop(app: AppHandle) {
    use notify::{RecursiveMode, Watcher};

    let events_root = match crate::hooks::events_root() {
        Ok(p) => p,
        Err(_) => return,
    };
    // 启动清理:app 上次若被强杀,可能残留 events 目录;此刻尚无任务在跑,整目录清空
    // 是安全的。否则下次启动 offset 从 0 起会重放旧的 SessionStart,为已结束的任务
    // 重新注册 session 并 emit `task-session`。先删后建,确保从干净状态开始。
    let _ = fs::remove_dir_all(&events_root);
    let _ = fs::create_dir_all(&events_root);

    // 递归监听整个 events 根目录:新任务子目录与其 events.jsonl 的创建/追加都会
    // 触发事件,驱动一次增量扫描。初始化失败时 watcher_opt 为 None,回退固定间隔轮询。
    let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher_opt = notify::RecommendedWatcher::new(tx, notify::Config::default())
        .ok()
        .and_then(|mut w| {
            w.watch(&events_root, RecursiveMode::Recursive).ok()?;
            Some(w)
        });

    let mut offsets: HashMap<PathBuf, u64> = HashMap::new();

    loop {
        // 等待文件系统事件:事件驱动 → 空闲时几乎零唤醒,有写入时近乎即时唤醒;
        // 兜底超时确保即便漏事件最坏也在 FALLBACK_INTERVAL 内重扫。watcher 不可用则轮询。
        if watcher_opt.is_some() {
            match rx.recv_timeout(FALLBACK_INTERVAL) {
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => watcher_opt = None,
            }
            // 合并同一批写入产生的多个事件,避免一次写入触发多轮扫描
            while rx.try_recv().is_ok() {}
        } else {
            thread::sleep(FALLBACK_INTERVAL);
        }

        let Ok(entries) = fs::read_dir(&events_root) else {
            continue;
        };
        let mut seen: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let file = dir.join("events.jsonl");
            seen.push(file.clone());
            if file.is_file() {
                let offset = *offsets.entry(file.clone()).or_insert(0);
                if let Some(new_offset) = read_and_dispatch(&app, &file, offset) {
                    offsets.insert(file, new_offset);
                }
            }

            // inject-log.jsonl 独立维护 byte offset；目录暂时没有 events.jsonl 也照常扫描。
            let inject_log = dir.join("inject-log.jsonl");
            seen.push(inject_log.clone());
            if inject_log.is_file() {
                let offset = *offsets.entry(inject_log.clone()).or_insert(0);
                if let Some((new_offset, records, bad_lines)) = drain_inject_log_file(&inject_log, offset) {
                    offsets.insert(inject_log, new_offset);
                    let task_dir_id = dir
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string();
                    let mut all_hits: Vec<String> = Vec::new();
                    for rec in &records {
                        crate::telemetry::emit(
                            "rule.injected",
                            if task_dir_id.is_empty() { None } else { Some(&task_dir_id) },
                            None,
                            if rec.session_id.is_empty() { None } else { Some(&rec.session_id) },
                            "host",
                            serde_json::json!({ "ruleIds": rec.rule_ids, "chars": rec.chars }),
                        );
                        all_hits.extend(rec.rule_ids.iter().cloned());
                    }
                    if !all_hits.is_empty() {
                        std::thread::spawn(move || {
                            crate::autonomy::rules::record_injected_rule_hits(&all_hits);
                        });
                    }
                    if bad_lines > 0 {
                        crate::telemetry::emit(
                            crate::telemetry::catalog::kind::HOOK_ERROR,
                            if task_dir_id.is_empty() { None } else { Some(&task_dir_id) },
                            None,
                            None,
                            "host",
                            serde_json::json!({
                                "event": "inject_log_parse",
                                "message": format!("{bad_lines} malformed inject-log line(s) skipped"),
                            }),
                        );
                    }
                }
            }
        }
        // 清理已消失的文件 offset
        offsets.retain(|path, _| seen.iter().any(|p| p == path));
    }
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
struct InjectLogRecord {
    #[serde(default, rename = "ruleIds")]
    rule_ids: Vec<String>,
    #[serde(default)]
    chars: u64,
    #[serde(default, rename = "sessionId")]
    session_id: String,
}

/// 增量读取 `inject-log.jsonl`（纯 IO 解析，不发事件、不改 stats，便于 temp 文件单测）：
/// - 按字节找最后一个 `\n`，只消费完整行（UTF-8 多字节尾字节不会被切断）；
/// - 文件比旧 offset 小（被重建/截断）时从 0 重新读；
/// - 坏 JSON 行跳过并把 offset 推到该行之后，计入 `bad_lines`。
fn drain_inject_log_file(path: &PathBuf, offset: u64) -> Option<(u64, Vec<InjectLogRecord>, usize)> {
    let mut file = fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let start = if size < offset { 0 } else { offset };
    if size <= start {
        return Some((start, Vec::new(), 0));
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let last_nl = bytes.iter().rposition(|b| *b == b'\n')?;
    let consumed = &bytes[..last_nl];
    let mut records = Vec::new();
    let mut bad_lines = 0usize;
    for line_bytes in consumed.split(|b| *b == b'\n') {
        if line_bytes.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        match std::str::from_utf8(line_bytes) {
            Ok(s) => match serde_json::from_str::<InjectLogRecord>(s) {
                Ok(rec) => records.push(rec),
                Err(_) => bad_lines += 1,
            },
            Err(_) => bad_lines += 1,
        }
    }
    Some((start + last_nl as u64 + 1, records, bad_lines))
}

fn read_and_dispatch(app: &AppHandle, path: &PathBuf, offset: u64) -> Option<u64> {
    let mut file = fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size <= offset {
        return Some(offset);
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = String::new();
    file.read_to_string(&mut buf).ok()?;

    // 仅处理整行(以 \n 结尾的),残行留待下次循环
    let mut last_complete_end = 0usize;
    let mut bad_lines: u64 = 0;
    for (idx, ch) in buf.char_indices() {
        if ch == '\n' {
            let line = &buf[last_complete_end..idx];
            last_complete_end = idx + 1;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<HookEvent>(line) {
                Ok(ev) => dispatch(app, &ev),
                Err(_) => bad_lines += 1,
            }
        }
    }
    if bad_lines > 0 {
        crate::telemetry::emit(
            crate::telemetry::catalog::kind::HOOK_ERROR,
            None,
            None,
            None,
            "host",
            serde_json::json!({
                "event": "events_jsonl_parse",
                "message": format!("{bad_lines} malformed hook event line(s) skipped"),
            }),
        );
    }
    Some(offset + last_complete_end as u64)
}

fn dispatch(app: &AppHandle, ev: &HookEvent) {
    if ev.task_id.is_empty() {
        return;
    }
    match ev.event.as_str() {
        "SessionStart" => handle_session_start(app, ev),
        // Claude 的 Notification 包含多种类型:permission_prompt / elicitation_dialog
        // 才是真正需要用户介入;idle_prompt 只是 Stop 后等待下一条 prompt 的延迟通知,
        // 不能覆盖 Stop 已经发出的 awaiting_review。
        "Notification" => {
            bump_activity_epoch(&ev.task_id);
            if notification_requires_attention(ev) {
                emit_active_status(app, ev, "input_required");
            }
        }
        // 重新回到工作状态、清除 input_required 的两条信号:
        // - UserPromptSubmit:用户提交了下一条 prompt。
        // - PostToolUse:工具执行成功后触发(ask 模式下即审批通过后)。工具审批
        //   不会触发 UserPromptSubmit,必须靠 PostToolUse 才能把 input_required 复位。
        "UserPromptSubmit" => {
            bump_activity_epoch(&ev.task_id);
            crate::telemetry::emit(
                crate::telemetry::catalog::kind::TASK_PROMPT_SUBMITTED,
                Some(&ev.task_id),
                None,
                if ev.session_id.is_empty() { None } else { Some(&ev.session_id) },
                "agent",
                serde_json::json!({ "chars": ev.prompt_chars }),
            );
            crate::remote_hub::touch_pending_reply_activity(&ev.task_id);
            emit_active_status(app, ev, "running");
        }
        "PostToolUse" => {
            bump_activity_epoch(&ev.task_id);
            crate::remote_hub::touch_pending_reply_activity(&ev.task_id);
            emit_active_status(app, ev, "running");
        }
        // Claude 以交互式 REPL 方式启动,一轮结束后进程不退出、停在等待用户
        // 下一条输入,PTY exit monitor 不会触发终态;此时 Stop 表示"本轮结束、等待用户
        // 验收",映射为 awaiting_review(已完成待确认)。
        // 注意:Claude 的 Stop 必须在此处理,不能依赖 Notification 兜底——Claude Code 的
        // "空闲等待输入" Notification 是在空闲约 60s 后才触发(实测 Stop→Notification 恰为
        // +60s),会让角标晚整整一分钟才出现。需要工具审批时的 Notification 才是即时触发的
        // (即 ask 模式很快的原因)。emit_active_status 的 child_handles 存活守卫确保进程
        // 真正退出后不会误发,真正退出仍交给 PTY exit monitor 覆写为 done/failed。
        "Stop" => handle_stop_after_output_quiet(app, ev),
        // SessionEnd：会话结束旁路触发 worklog 入队；不改 task-status（进程终态仍由 PTY exit monitor 判定）。
        "SessionEnd" => {
            bump_activity_epoch(&ev.task_id);
            crate::autonomy::worklog::on_session_end(&ev.task_id, &ev.cwd);
        }
        // SubagentStop(子代理结束)主代理仍在工作,不主动 emit。
        _ => {}
    }
}

/// Stop 先不要立刻发：等最后一段 PTY 输出被读安静，或者等到兜底超时。
///
/// `Stop` 是模型层面的「这一轮写完了」，并不等于终端字节已经全部送达。实测 Stop
/// 之后 raw 还会继续增长 8–10 秒；此时若已经发出 awaiting_review，可见任务会被
/// 前端自动置 idle，用户就会看到终端还在回复、状态却是「空闲待命」。
fn handle_stop_after_output_quiet(app: &AppHandle, ev: &HookEvent) {
    let epoch = bump_activity_epoch(&ev.task_id);
    let app = app.clone();
    let ev = ev.clone();
    thread::spawn(move || {
        let started_at = Instant::now();
        while !stop_may_be_emitted(
            crate::pty::pty_output_quiet_for(&ev.task_id),
            started_at.elapsed(),
        ) {
            if current_activity_epoch(&ev.task_id) != epoch {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        // 等待期间用户又发了下一条 / 工具又开始跑：这一条 Stop 已经过期。
        if current_activity_epoch(&ev.task_id) != epoch {
            return;
        }
        emit_active_status(&app, &ev, "awaiting_review");
        // Stop 收尾后注册空闲 worklog 防抖（交互式会话进程未退出，default 600s 无新事件再生成）。
        crate::autonomy::worklog::on_task_stop_idle(&ev.cwd, &ev.task_id);
        // 统一会话记录：把「引用用户原始输入 + 本轮回复」回填到右栏统一会话记录（独立线程跑 JSONL 解析，不阻塞状态机）
        let app_for_us = app.clone();
        let tid_for_us = ev.task_id.clone();
        let sid_for_us = ev.session_id.clone();
        let tp_for_us = ev.transcript_path.clone();
        thread::spawn(move || {
            crate::unified_session::record_stopped_turn(&app_for_us, &tid_for_us, &sid_for_us, &tp_for_us);
            crate::remote_hub::on_task_turn_completed(&tid_for_us, &tp_for_us);
        });
    });
}

fn stop_may_be_emitted(quiet_for: Option<Duration>, waited: Duration) -> bool {
    waited >= STOP_MAX_WAIT || quiet_for.is_none_or(|quiet| quiet >= STOP_OUTPUT_QUIET)
}

fn notification_requires_attention(ev: &HookEvent) -> bool {
    match ev.notification_type.as_str() {
        // 旧版 bridge 未记录 notification_type;保留旧行为,避免升级过程中漏掉审批。
        "" => true,
        "permission_prompt" | "elicitation_dialog" => true,
        "idle_prompt" | "auth_success" | "elicitation_complete" | "elicitation_response" => false,
        // 未知新类型宁可保守标记为需要关注,后续再按实测收敛。
        _ => true,
    }
}

fn handle_session_start(app: &AppHandle, ev: &HookEvent) {
    if ev.session_id.is_empty() {
        return;
    }
    let tm = app.state::<TaskManager>();
    let session_path = ev.transcript_path.clone();

    // 已注册过且 session_id 一致则跳过,避免重复 emit
    let already = tm
        .claude_sessions
        .lock()
        .get(&ev.task_id)
        .map(|info| info.session_id == ev.session_id && !info.is_placeholder)
        .unwrap_or(false);
    if already {
        return;
    }

    tm.claude_sessions.lock().insert(
        ev.task_id.clone(),
        ClaudeSessionInfo {
            session_id: ev.session_id.clone(),
            session_path: session_path.clone(),
            is_placeholder: false,
        },
    );
    if !session_path.is_empty() {
        let mut claimed = tm.claimed_session_paths.lock();
        claimed.insert(session_path.clone());
    }

    let _ = app.emit(
        "task-session",
        serde_json::json!({
            "task_id": ev.task_id,
            "session_id": ev.session_id,
            "session_path": session_path,
            // 会话属于哪家：纯终端任务里手敲的 claude 也往这个任务上报，
            // 前端据此存到对应字段（任务自己的 agent 在这里不够用）。
            "agent": ev.agent,
        }),
    );
}

/// 记录每个 task 最近一次由 hook 广播的状态。PostToolUse 会按每次工具调用
/// 高频触发,若每次都 emit `running` 会导致前端无谓的 setState/重渲染,这里做去重。
static LAST_STATUS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

pub(crate) fn last_status() -> &'static Mutex<HashMap<String, String>> {
    LAST_STATUS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 记录每个 task 当前 `input_required` 的具体类型：`permission_prompt`（权限审批）或 `elicitation_dialog`（提问/选项）。
/// 供 remote_hub 区分远程文字审批（只许批权限）与提问（禁止远程按允许乱选菜单）。
static ATTENTION_KIND: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

pub(crate) fn attention_kind() -> &'static Mutex<HashMap<String, String>> {
    ATTENTION_KIND.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 纯函数：空 notification_type（旧版 hook 未上报）兼容归为 `permission_prompt`，其余保留原类型。
pub(crate) fn normalize_attention_kind(raw: &str) -> &str {
    if raw.trim().is_empty() {
        "permission_prompt"
    } else {
        raw
    }
}

/// 记录一次状态（含后端自己发的 spawn/idle），供退出时判断「是不是在干活时挂的」。
/// 若相比上次记录的状态发生变化，顺带旁路记一条 telemetry `task.status_changed`。
pub(crate) fn note_status(task_id: &str, status: &str) {
    if status != "input_required" {
        attention_kind().lock().remove(task_id);
    }
    let prev = last_status()
        .lock()
        .insert(task_id.to_string(), status.to_string());
    if prev.as_deref() != Some(status) {
        let mut data = serde_json::json!({ "to": status, "source": "pty" });
        if let Some(p) = prev {
            data["from"] = serde_json::json!(p);
        }
        crate::telemetry::emit(
            crate::telemetry::catalog::kind::TASK_STATUS_CHANGED,
            Some(task_id),
            None,
            None,
            "host",
            data,
        );
    }
}

/// 仅当任务进程仍存活(本进程持有子进程句柄)且状态相比上次有变化时才广播,
/// 避免给已退出的任务发送 input_required/awaiting_review/running,也避免高频事件刷屏。
fn emit_active_status(app: &AppHandle, ev: &HookEvent, status: &str) {
    let tm = app.state::<TaskManager>();
    if !tm.child_handles.lock().contains_key(&ev.task_id) {
        return;
    }
    // 先刷新 attention_kind 再走同状态去重早退：连续两条 input_required（如先提问后权限）也要更新类型
    if status == "input_required" {
        attention_kind()
            .lock()
            .insert(ev.task_id.clone(), normalize_attention_kind(&ev.notification_type).to_string());
    } else {
        attention_kind().lock().remove(&ev.task_id);
    }
    let prev = {
        let mut last = last_status().lock();
        if last.get(&ev.task_id).map(String::as_str) == Some(status) {
            return;
        }
        last.insert(ev.task_id.clone(), status.to_string())
    };
    let _ = app.emit(
        "task-status",
        serde_json::json!({ "task_id": ev.task_id, "status": status }),
    );
    if status == "input_required" {
        crate::remote_hub::on_task_input_required(&ev.task_id);
    } else {
        crate::remote_hub::on_task_left_input_required(&ev.task_id);
    }
    let mut data = serde_json::json!({ "to": status, "source": "hook" });
    if let Some(p) = prev {
        data["from"] = serde_json::json!(p);
    }
    crate::telemetry::emit(
        crate::telemetry::catalog::kind::TASK_STATUS_CHANGED,
        Some(&ev.task_id),
        None,
        if ev.session_id.is_empty() { None } else { Some(&ev.session_id) },
        "host",
        data,
    );
}

/// 由 remote_hub 定时对账调用：确认权限框已不在屏幕上（如 ESC 中断不发 Stop Hook 导致的僵尸 input_required）
/// 时，把状态复位为 `awaiting_review`（进程仍存活空闲）或 `interrupted`（进程已不在本进程管理下，可被 --resume 唤醒），
/// 同步内存状态与前端持久化 `tasks.json`，并触发 remote_hub 清理审批推送绑定。
pub(crate) fn reconcile_clear_input_required(app: &AppHandle, task_id: &str, next_status: &str) {
    if next_status == "input_required" {
        return;
    }
    bump_activity_epoch(task_id);
    attention_kind().lock().remove(task_id);
    let prev = {
        let mut last = last_status().lock();
        last.insert(task_id.to_string(), next_status.to_string())
    };
    let _ = app.emit(
        "task-status",
        serde_json::json!({ "task_id": task_id, "status": next_status }),
    );
    crate::remote_hub::on_task_left_input_required(task_id);
    crate::telemetry::emit(
        crate::telemetry::catalog::kind::TASK_STATUS_CHANGED,
        Some(task_id),
        None,
        None,
        "host",
        serde_json::json!({ "from": prev, "to": next_status, "source": "reconcile" }),
    );
}

/// 任务终态后清理对应目录(由 finalize_task_exit 调用)。
pub fn cleanup_task_events(task_id: &str) {
    last_status().lock().remove(task_id);
    attention_kind().lock().remove(task_id);
    activity_epoch().lock().remove(task_id);
    crate::pty::clear_pty_output_state(task_id);
    if let Ok(dir) = crate::hooks::events_dir_for(task_id) {
        let _ = fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook_event(event: &str) -> HookEvent {
        HookEvent {
            task_id: "task-1".to_string(),
            agent: "claude".to_string(),
            event: event.to_string(),
            session_id: String::new(),
            transcript_path: String::new(),
            notification_type: String::new(),
            prompt_chars: 0,
            cwd: String::new(),
        }
    }

    #[test]
    fn claude_idle_notification_does_not_request_attention() {
        let mut ev = hook_event("Notification");
        ev.notification_type = "idle_prompt".to_string();
        assert!(!notification_requires_attention(&ev));
    }

    #[test]
    fn claude_permission_notification_requests_attention() {
        let mut ev = hook_event("Notification");
        ev.notification_type = "permission_prompt".to_string();
        assert!(notification_requires_attention(&ev));
    }

    #[test]
    fn legacy_notification_without_type_keeps_old_attention_behavior() {
        let ev = hook_event("Notification");
        assert!(notification_requires_attention(&ev));
        assert_eq!(normalize_attention_kind(""), "permission_prompt");
        assert_eq!(normalize_attention_kind("permission_prompt"), "permission_prompt");
        assert_eq!(normalize_attention_kind("elicitation_dialog"), "elicitation_dialog");
    }

    #[test]
    fn stop_waits_for_the_final_output_to_drain() {
        // Stop 之后输出还在继续：不能立刻标成「有新回复 / 空闲待命」。
        assert!(!stop_may_be_emitted(
            Some(Duration::ZERO),
            Duration::from_secs(2)
        ));
        assert!(!stop_may_be_emitted(
            Some(Duration::from_millis(500)),
            Duration::from_secs(2)
        ));
        // 安静满 1 秒才允许收尾。
        assert!(stop_may_be_emitted(
            Some(Duration::from_millis(1000)),
            Duration::from_secs(2)
        ));
    }

    #[test]
    fn stop_is_not_held_forever_by_a_continuously_drawing_tui() {
        assert!(stop_may_be_emitted(
            Some(Duration::ZERO),
            STOP_MAX_WAIT + Duration::from_millis(1)
        ));
    }

    #[test]
    fn stop_with_no_observed_output_can_finish_immediately() {
        assert!(stop_may_be_emitted(None, Duration::ZERO));
    }

    #[test]
    fn inject_log_drain_handles_partial_utf8_tail_bad_lines_and_truncation() {
        let tmp = crate::autonomy::store::test_support::temp_dir("inject-log-drain");
        let p = tmp.path.join("inject-log.jsonl");
        let line1 = r#"{"ruleIds":["r_a1"],"chars":42,"sessionId":"s1"}"#;
        let line_bad = "{broken json";
        // 第三行是不完整 UTF-8 多字节 + 不完整 JSON（模拟刚写了一半、还没换行）
        let partial_text = r#"{"ruleIds":["r_中中文"],"chars":10}"#;
        let mut buf = format!("{line1}\n{line_bad}\n").into_bytes();
        let partial_bytes = partial_text.as_bytes();
        buf.extend_from_slice(&partial_bytes[..partial_bytes.len() - 4]);
        fs::write(&p, &buf).unwrap();

        let (off1, recs1, bad1) = drain_inject_log_file(&p, 0).unwrap();
        assert_eq!(recs1.len(), 1);
        assert_eq!(recs1[0].rule_ids, vec!["r_a1".to_string()]);
        assert_eq!(bad1, 1, "malformed middle line counted and skipped");
        assert_eq!(off1 as usize, format!("{line1}\n{line_bad}\n").len());

        // 补全第三行 + 追加第四行 → 从上次 offset 增量只读到这两行，不重复读 line1
        let mut full = buf.clone();
        full.extend_from_slice(&partial_bytes[partial_bytes.len() - 4..]);
        full.push(b'\n');
        let line4 = r#"{"ruleIds":["r_b2"],"chars":8,"sessionId":"s1"}"#;
        full.extend_from_slice(format!("{line4}\n").as_bytes());
        fs::write(&p, &full).unwrap();

        let (off2, recs2, bad2) = drain_inject_log_file(&p, off1).unwrap();
        assert_eq!(bad2, 0);
        assert_eq!(recs2.len(), 2);
        assert_eq!(recs2[0].rule_ids, vec!["r_中中文".to_string()], "multi-byte CJK inside JSON not cut");
        assert_eq!(recs2[1].chars, 8);
        assert_eq!(off2 as usize, full.len());

        // 外部截断重写更小文件 → offset 自动复位从 0 读取
        fs::write(&p, format!("{line4}\n")).unwrap();
        let (off3, recs3, _) = drain_inject_log_file(&p, off2).unwrap();
        assert_eq!(recs3.len(), 1);
        assert_eq!(off3 as usize, format!("{line4}\n").len());
    }
}
