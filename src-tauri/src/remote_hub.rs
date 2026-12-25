//! 远程统一入口中枢（`docs/dispatcher-prd.md` §9.0）：微信与飞书「只对接这一个地方」。
//! - 入站统一走 `handle_incoming` → `dispatcher_decide`（统一入口）→ emit `remote-hub:execute` 给前端 `DispatchExecutor`；
//! - 执行结果经 `remote_hub_execution_result` 回报，按 `taskId` FIFO 登记期望回复；目标会话 `Stop` 后把回复发回原渠道；
//! - 纯文字远程权限审批（Allow `\r` / AllowAll `\x1b[B\r` / Deny `\x1b`），仅在任务实时 `input_required` 时写 PTY；
//! - 全部状态与附件 0700/0600 私有存储，`parking_lot::MutexGuard` 绝不跨 `.await`。

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::autonomy::store::{ensure_private_dir, ensure_private_file, read_json_from, truncate_chars, write_json_atomic};
use crate::dispatcher::types::DispatchRequest;

const MAX_PENDING_REPLIES: usize = 200;
const PENDING_REPLY_SLOW_MS: i64 = 15 * 60 * 1000;
const PENDING_REPLY_HARD_TIMEOUT_MS: i64 = 2 * 60 * 60 * 1000;
const CLARIFY_TTL_MS: i64 = 10 * 60 * 1000;
const OWNER_BIND_TTL_MS: i64 = 10 * 60 * 1000;
const PERM_PEER_RECENT_MS: i64 = 30 * 60 * 1000;
const PERM_NOTIFY_DEDUP_MS: i64 = 10 * 60 * 1000;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RemotePeer {
    pub channel: String,
    pub chat_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_token: Option<String>,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PendingReply {
    pub id: String,
    pub channel: String,
    pub chat_key: String,
    pub task_id: String,
    pub project_id: String,
    pub user_text: String,
    pub created_at: i64,
    #[serde(default)]
    pub slow_notified: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PendingClarify {
    pub channel: String,
    pub chat_key: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub created_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteHubState {
    #[serde(default)]
    pub peers: Vec<RemotePeer>,
    #[serde(default)]
    pub pending_replies: Vec<PendingReply>,
    #[serde(default)]
    pub perm_notified: BTreeMap<String, i64>,
    #[serde(default)]
    pub pending_clarifies: Vec<PendingClarify>,
    /// 首次配置本人白名单绑定窗口：channel（"wechat" / "feishu"）→ 过期时间戳(ms)；窗口内首条私聊/本人消息自动写入白名单并消费一次
    #[serde(default)]
    pub owner_bind_windows: BTreeMap<String, i64>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RemoteExecutionReport {
    pub channel: String,
    pub chat_key: String,
    #[serde(default)]
    pub user_text: String,
    pub status: String,
    #[serde(default)]
    pub target_task_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub queue_position: Option<usize>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PermIntent {
    Allow,
    AllowAll,
    Deny,
}

pub(crate) fn parse_perm_intent(text: &str) -> Option<PermIntent> {
    let mut s = text.trim().to_lowercase();
    // 去掉开头群聊 @提及 片段
    while s.starts_with('@') {
        if let Some(sp) = s.find(char::is_whitespace) {
            s = s[sp..].trim().to_string();
        } else {
            return None;
        }
    }
    let trimmed: String = s.chars().filter(|c| !c.is_whitespace() && !matches!(c, '。' | '.' | '!' | '！' | '?' | '？' | ',' | '，' | '~')).collect();
    if trimmed.is_empty() {
        return None;
    }
    if matches!(trimmed.as_str(), "全部允许" | "允许所有" | "允许全部" | "所有允许" | "全部同意" | "allowall") {
        return Some(PermIntent::AllowAll);
    }
    if matches!(trimmed.as_str(), "拒绝" | "不允许" | "不行" | "不同意" | "不要执行" | "取消" | "deny" | "no" | "n" | "reject") {
        return Some(PermIntent::Deny);
    }
    if matches!(trimmed.as_str(), "允许" | "同意" | "可以" | "好" | "好的" | "确认" | "是" | "允许执行" | "allow" | "yes" | "y" | "ok" | "approve") {
        return Some(PermIntent::Allow);
    }
    None
}

pub(crate) fn build_image_note(channel: &str, image_paths: &[String]) -> String {
    if image_paths.is_empty() {
        return String::new();
    }
    let src = if channel == "wechat" { "微信" } else { "飞书" };
    format!(
        "\n\n[用户从{src}发来的图片已保存为本地文件，请用 Read 工具查看图片内容后再回答：{}]",
        image_paths.join(", ")
    )
}

/// 纯函数：按 taskId FIFO 取出最早一条期望回复（绝不把先完成的会话回复错配给后排需求）。
pub(crate) fn pop_fifo_pending_for_task(pending: &mut Vec<PendingReply>, task_id: &str) -> Option<PendingReply> {
    let idx = pending
        .iter()
        .enumerate()
        .filter(|(_, p)| p.task_id == task_id)
        .map(|(i, _)| i)
        .min_by_key(|i| (pending[*i].created_at, pending[*i].id.clone()))?;
    Some(pending.remove(idx))
}

/// 纯函数：仅在 prompt 真正下发到 PTY / resume 启动成功（`status == "sent"`）且带 taskId 时登记期望回复。
/// `queued` 只是前端队列排队中，此时登记会把前一条正在跑的轮次回复错发给后排需求。
pub(crate) fn apply_report_to_state(st: &mut RemoteHubState, report: &RemoteExecutionReport, now: i64) -> Option<PendingReply> {
    if report.status != "sent" {
        return None;
    }
    let task_id = report.target_task_id.as_deref().map(str::trim).filter(|s| !s.is_empty())?.to_string();
    let item = PendingReply {
        id: format!("rp_{}", uuid::Uuid::new_v4().simple()),
        channel: report.channel.clone(),
        chat_key: report.chat_key.clone(),
        task_id,
        project_id: report.project_id.clone().unwrap_or_default(),
        user_text: report.user_text.clone(),
        created_at: now,
        slow_notified: false,
    };
    st.pending_replies.push(item.clone());
    Some(item)
}

/// 纯函数：按 `(channel, chat_key)` 取走本聊天的待澄清项并清理过期项，绝不误清其他聊天。
pub(crate) fn take_peer_clarify(st: &mut RemoteHubState, channel: &str, chat_key: &str, now: i64) -> Option<PendingClarify> {
    let found = st
        .pending_clarifies
        .iter()
        .find(|pc| pc.channel == channel && pc.chat_key == chat_key && now.saturating_sub(pc.created_at) < CLARIFY_TTL_MS)
        .cloned();
    st.pending_clarifies.retain(|pc| pc.channel != channel || pc.chat_key != chat_key);
    found
}

pub(crate) fn upsert_peer_clarify(st: &mut RemoteHubState, pc: PendingClarify) {
    st.pending_clarifies.retain(|x| x.channel != pc.channel || x.chat_key != pc.chat_key);
    st.pending_clarifies.push(pc);
}

/// 纯函数：超时治理。仍在活跃处理中的任务满 15 分钟只推一次进度提示不丢期望（最多 2h 硬上限）；
/// 已离开活跃态满 15 分钟的孤儿期望才清理并通知超时。返回 `(expired, slow_newly_notified)`。
pub(crate) fn apply_timeout_rules(
    st: &mut RemoteHubState,
    now: i64,
    is_task_active: &dyn Fn(&str) -> bool,
) -> (Vec<PendingReply>, Vec<PendingReply>) {
    let mut expired = Vec::new();
    let mut slow = Vec::new();
    st.pending_replies.retain_mut(|p| {
        let age = now.saturating_sub(p.created_at);
        if age > PENDING_REPLY_HARD_TIMEOUT_MS {
            expired.push(p.clone());
            return false;
        }
        if age > PENDING_REPLY_SLOW_MS {
            if is_task_active(&p.task_id) {
                if !p.slow_notified {
                    p.slow_notified = true;
                    slow.push(p.clone());
                }
                return true;
            }
            expired.push(p.clone());
            return false;
        }
        true
    });
    (expired, slow)
}

// ── 首次本人白名单绑定窗口（TOFU：首次使用锁定第一个私聊用户，窗口 10min、只可消费一次） ──

pub(crate) fn open_bind_window_in(st: &mut RemoteHubState, channel: &str, now: i64) {
    st.owner_bind_windows.retain(|_, exp| *exp > now);
    st.owner_bind_windows.insert(channel.to_string(), now.saturating_add(OWNER_BIND_TTL_MS));
}

pub(crate) fn clear_bind_window_in(st: &mut RemoteHubState, channel: &str) {
    st.owner_bind_windows.remove(channel);
}

pub(crate) fn consume_bind_window_in(st: &mut RemoteHubState, channel: &str, now: i64) -> bool {
    let valid = st.owner_bind_windows.get(channel).map(|exp| *exp > now).unwrap_or(false);
    st.owner_bind_windows.retain(|_, exp| *exp > now);
    if valid {
        st.owner_bind_windows.remove(channel);
    }
    valid
}

pub(crate) fn start_owner_bind_window(channel: &str) {
    let now = chrono::Local::now().timestamp_millis();
    let _ = mutate_state(|st| open_bind_window_in(st, channel, now));
}

pub(crate) fn clear_owner_bind_window(channel: &str) {
    let _ = mutate_state(|st| clear_bind_window_in(st, channel));
}

/// 原子消费一次绑定窗口（内部持短锁完成读+删+写，不跨 await；调用方不得在持有自身 rt 锁时调用）。
pub(crate) fn consume_owner_bind_window(channel: &str) -> bool {
    let now = chrono::Local::now().timestamp_millis();
    mutate_state(|st| consume_bind_window_in(st, channel, now)).unwrap_or(false)
}

fn state_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

fn hub_dir() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let dir = home.join(".nezha").join("remote-hub");
    ensure_private_dir(&dir)?;
    Ok(dir)
}

// ── 任务 → 远程来源聊天映射（供会话内 `flow-tool` 按 NEZHA_TASK_ID 原路发图/文件回触发聊天） ──

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskOriginEntry {
    pub channel: String,
    pub chat_key: String,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct TaskOriginFile {
    #[serde(default = "one_v")]
    version: u32,
    #[serde(default)]
    items: BTreeMap<String, TaskOriginEntry>,
}

fn one_v() -> u32 {
    1
}

fn task_origin_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

fn upsert_task_origin_in(items: &mut BTreeMap<String, TaskOriginEntry>, task_id: &str, entry: TaskOriginEntry) {
    items.insert(task_id.to_string(), entry);
    while items.len() > 500 {
        // 移除最旧的一条
        let oldest_key = items
            .iter()
            .min_by_key(|(_, v)| v.updated_at)
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest_key {
            items.remove(&k);
        } else {
            break;
        }
    }
}

fn record_task_origin(task_id: &str, channel: &str, chat_key: &str) {
    if task_id.trim().is_empty() || channel.trim().is_empty() || chat_key.trim().is_empty() {
        return;
    }
    let _guard = task_origin_lock().lock();
    let Ok(dir) = hub_dir() else { return };
    let path = dir.join("task-origins.json");
    let mut f: TaskOriginFile = read_json_from(&path, TaskOriginFile { version: 1, items: BTreeMap::new() });
    upsert_task_origin_in(
        &mut f.items,
        task_id,
        TaskOriginEntry {
            channel: channel.to_string(),
            chat_key: chat_key.to_string(),
            updated_at: chrono::Local::now().timestamp_millis(),
        },
    );
    if write_json_atomic(&path, &f).is_ok() {
        let _ = ensure_private_file(&path);
    }
}

/// 供 `flow-tool` 查询：按环境变量 `NEZHA_TASK_ID` 找到该会话最近关联的远程来源 `(channel, chatKey)`。
pub(crate) fn lookup_task_origin_for_env(task_id: &str) -> Option<(String, String)> {
    if task_id.trim().is_empty() {
        return None;
    }
    let _guard = task_origin_lock().lock();
    let dir = hub_dir().ok()?;
    let f: TaskOriginFile = read_json_from(&dir.join("task-origins.json"), TaskOriginFile { version: 1, items: BTreeMap::new() });
    f.items.get(task_id).map(|e| (e.channel.clone(), e.chat_key.clone()))
}

fn mutate_state<T, F: FnOnce(&mut RemoteHubState) -> T>(f: F) -> Result<T, String> {
    let _guard = state_lock().lock();
    let dir = hub_dir()?;
    let path = dir.join("state.json");
    let mut st: RemoteHubState = read_json_from(&path, RemoteHubState::default());
    let out = f(&mut st);
    if st.pending_replies.len() > MAX_PENDING_REPLIES {
        let excess = st.pending_replies.len() - MAX_PENDING_REPLIES;
        st.pending_replies.drain(0..excess);
    }
    write_json_atomic(&path, &st)?;
    ensure_private_file(&path)?;
    Ok(out)
}

fn read_state() -> RemoteHubState {
    hub_dir().map(|d| read_json_from(&d.join("state.json"), RemoteHubState::default())).unwrap_or_default()
}

fn save_attachments_dir() -> Result<PathBuf, String> {
    let dir = hub_dir()?.join("attachments");
    ensure_private_dir(&dir)?;
    Ok(dir)
}

fn detect_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else {
        "png"
    }
}

async fn send_remote_text(channel: &str, chat_key: &str, text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Ok(());
    }
    match channel {
        "wechat" => crate::wechat::send_wechat_text(chat_key, text).await,
        "feishu" => crate::feishu::send_feishu_text_for_hub(chat_key, text).await,
        _ => Err(format!("未知远程渠道 {channel}")),
    }
}

fn upsert_peer(channel: &str, chat_key: &str, context_token: Option<String>, now: i64) {
    let _ = mutate_state(|st| {
        let clean_ctx = context_token.filter(|s| !s.trim().is_empty());
        if let Some(p) = st.peers.iter_mut().find(|p| p.channel == channel && p.chat_key == chat_key) {
            p.updated_at = now;
            if clean_ctx.is_some() {
                p.context_token = clean_ctx;
            }
        } else {
            st.peers.push(RemotePeer { channel: channel.to_string(), chat_key: chat_key.to_string(), context_token: clean_ctx, updated_at: now });
        }
        st.peers.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        st.peers.truncate(50);
    });
}

fn task_attention_kind(task_id: &str) -> String {
    crate::event_watcher::attention_kind()
        .lock()
        .get(task_id)
        .cloned()
        .unwrap_or_else(|| "permission_prompt".to_string())
}

/// 收集当前所有 `input_required` 任务 `(task_id, label, attention_kind)`（按 task_id 排序保证确定性）。
fn collect_live_attention_tasks() -> Vec<(String, String, String)> {
    let live_map = crate::event_watcher::last_status().lock().clone();
    let kind_map = crate::event_watcher::attention_kind().lock().clone();
    let mut candidates: Vec<(String, String, String)> = Vec::new();
    if let Ok(projects) = crate::storage::load_projects() {
        for p in projects {
            if let Ok(tasks) = crate::storage::load_project_tasks(p.id) {
                for t in tasks {
                    if t.deleted.unwrap_or(false) {
                        continue;
                    }
                    if live_map.get(&t.id).map(String::as_str) == Some("input_required") || (t.status == "input_required" && !live_map.contains_key(&t.id)) {
                        let label = t.name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| truncate_chars(&t.prompt, 18).0);
                        let kind = kind_map.get(&t.id).map(String::as_str).unwrap_or("permission_prompt").to_string();
                        candidates.push((t.id, label, kind));
                    }
                }
            }
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates
}

fn find_live_permission_prompt_task() -> Option<(String, String)> {
    collect_live_attention_tasks()
        .into_iter()
        .find(|(_, _, k)| k == "permission_prompt")
        .map(|(id, label, _)| (id, label))
}

fn find_live_non_permission_attention_task() -> Option<(String, String)> {
    collect_live_attention_tasks()
        .into_iter()
        .find(|(_, _, k)| k != "permission_prompt")
        .map(|(id, label, _)| (id, label))
}

/// 实时仍是 `input_required` 且属于权限审批（`permission_prompt`），而非提问（`elicitation_dialog`）。
fn task_is_still_permission_prompt(task_id: &str) -> bool {
    let live = crate::event_watcher::last_status().lock().get(task_id).cloned();
    let still_ir = match live {
        Some(s) => s == "input_required",
        None => crate::storage::load_projects().ok().map(|ps| {
            ps.iter().any(|p| crate::storage::load_project_tasks(p.id.clone()).ok().map(|ts| ts.iter().any(|t| t.id == task_id && t.status == "input_required")).unwrap_or(false))
        }).unwrap_or(false),
    };
    still_ir && task_attention_kind(task_id) == "permission_prompt"
}

fn write_pty_approval_bytes(app: &AppHandle, task_id: &str, bytes: &[u8]) -> bool {
    use tauri::Manager;
    // 写前最后一道硬门：非 input_required 或非权限审批（如提问菜单）绝不往终端写审批按键
    if !task_is_still_permission_prompt(task_id) {
        return false;
    }
    let tm = app.state::<crate::TaskManager>();
    let mut writers = tm.pty_writers.lock();
    if let Some(w) = writers.get_mut(task_id) {
        return w.write_all(bytes).is_ok() && w.flush().is_ok();
    }
    false
}

fn resolve_task_label(task_id: &str, project_id_hint: Option<&str>) -> String {
    if let Ok(projects) = crate::storage::load_projects() {
        for p in &projects {
            if let Ok(tasks) = crate::storage::load_project_tasks(p.id.clone()) {
                if let Some(t) = tasks.into_iter().find(|t| t.id == task_id) {
                    let pname = if project_id_hint == Some(p.id.as_str()) { p.name.clone() } else { p.name.clone() };
                    let tname = t.name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| truncate_chars(&t.prompt, 14).0);
                    return format!("{pname} · {tname}");
                }
            }
        }
    }
    "目标会话".to_string()
}

fn last_tool_target_hint(task_id: &str) -> Option<String> {
    let path = crate::storage::load_projects().ok()?.into_iter().find_map(|p| {
        crate::storage::load_project_tasks(p.id).ok().and_then(|ts| ts.into_iter().find(|t| t.id == task_id).and_then(|t| t.claude_session_path))
    })?;
    let facts = crate::session::extract_task_facts(&path).ok()?;
    let last = facts.tool_calls.last()?;
    let s = format!("{} {}", last.name, last.target).trim().to_string();
    if s.is_empty() { None } else { Some(truncate_chars(&s, 120).0) }
}

pub(crate) async fn handle_incoming(
    app: &AppHandle,
    channel: &str,
    chat_key: &str,
    context_token: Option<String>,
    user_text: &str,
    image_paths: Vec<String>,
) {
    let now = chrono::Local::now().timestamp_millis();
    upsert_peer(channel, chat_key, context_token, now);
    let text_trim = user_text.trim();

    // 1) 纯文字远程权限审批（仅对有实时 permission_prompt 权限确认的任务生效；提问菜单绝不写审批键）
    if !text_trim.is_empty() && image_paths.is_empty() {
        if let Some(intent) = parse_perm_intent(text_trim) {
            if let Some((task_id, label)) = find_live_permission_prompt_task() {
                let bytes: &[u8] = match intent {
                    PermIntent::Allow => b"\r",
                    PermIntent::AllowAll => b"\x1b[B\r",
                    PermIntent::Deny => b"\x1b",
                };
                if write_pty_approval_bytes(app, &task_id, bytes) {
                    let _ = mutate_state(|st| st.perm_notified.remove(&task_id));
                    let verb = match intent { PermIntent::Allow => "允许", PermIntent::AllowAll => "全部允许", PermIntent::Deny => "拒绝" };
                    let _ = send_remote_text(channel, chat_key, &format!("✅ 已远程发送「{verb}」给会话「{label}」，任务继续处理。")).await;
                    return;
                }
                let _ = send_remote_text(channel, chat_key, &format!("未能向会话「{label}」发送审批按键（可能已在桌面处理或终端未就绪），请重试或打开桌面确认。")).await;
                return;
            } else if let Some((_qid, qlabel)) = find_live_non_permission_attention_task() {
                let _ = send_remote_text(
                    channel,
                    chat_key,
                    &format!("会话「{qlabel}」正在向你提问/等你选择选项（不是权限审批）。为避免远程误选菜单，本条「允许/拒绝」未写入；请打开飞流桌面窗口选择选项。"),
                ).await;
                return;
            }
        }
    }

    // 2) 基础帮助与状态指令（纯文本，不用卡片按钮）
    if image_paths.is_empty() {
        if text_trim == "/help" || text_trim == "帮助" {
            let help = "你好！我是飞流统一入口远程助手（微信和飞书共用同一个统一入口）。\n\n直接说需求即可，我会自动转给对应会话、唤醒旧会话或新建会话，回复好了自动发回这里。\n小技巧：\n• 权限规则：普通权限自动放行不打扰你；只有删文件等敏感权限才发你审批，回「允许」「全部允许」或「拒绝」即可\n• 指定模型：直接说「用 Kimi」「用 DeepSeek」\n• 不用协同/协同：说「直接改」或「找人审查」\n• 自动提交代码：单独发「提交」\n• 查状态：发「状态」或 /status";
            let _ = send_remote_text(channel, chat_key, help).await;
            return;
        }
        if text_trim == "/status" || text_trim == "状态" {
            let st = read_state();
            let input_count = crate::event_watcher::last_status().lock().values().filter(|s| s.as_str() == "input_required").count();
            let body = format!("统一入口状态：正常在线。\n• 等待发送的目标会话回复：{} 个\n• 正在等你批权限/回答的会话：{} 个\n• 最近 30 分钟活跃的远程会话：{} 个", st.pending_replies.len(), input_count, st.peers.iter().filter(|p| now.saturating_sub(p.updated_at) < PERM_PEER_RECENT_MS).count());
            let _ = send_remote_text(channel, chat_key, &body).await;
            return;
        }
    }

    // 3) 低置信澄清后的回复合并
    let mut route_prompt = text_trim.to_string();
    let mut project_hint: Option<String> = None;
    let pending_c = mutate_state(|st| take_peer_clarify(st, channel, chat_key, now)).ok().flatten();
    if let Some(pc) = pending_c {
        let t = text_trim;
        if matches!(t, "新建" | "新建会话" | "新会话" | "开新会话") {
            route_prompt = format!("/new {}", pc.prompt);
            project_hint = pc.project_id;
        } else {
            route_prompt = format!("{}\n用户补充说明：{}", pc.prompt, t);
            project_hint = pc.project_id;
        }
    }

    if route_prompt.trim().is_empty() && image_paths.is_empty() {
        return;
    }
    let route_input = if route_prompt.trim().is_empty() { "请查看并分析我发给你的图片".to_string() } else { route_prompt.clone() };

    // 4) 进入统一入口决策 dispatcher_decide
    let req_id = uuid::Uuid::new_v4().to_string();
    let req = DispatchRequest { request_id: Some(req_id.clone()), prompt: route_input, project_id_hint: project_hint };
    let decided = crate::dispatcher::dispatcher_decide(app.clone(), req).await;
    let mut d = match decided {
        Ok(d) => d,
        Err(e) => {
            let _ = send_remote_text(channel, chat_key, &format!("统一入口路由失败：{}\n请稍后重发，或在句子里加「@项目名」指定项目。", truncate_chars(&e, 160).0)).await;
            return;
        }
    };

    if !d.auto_execute {
        // 自「默认新建」规则后，走到这里只剩安全/状态硬门（低置信路由已自动新建，不再让用户回「新建」）。
        let _ = mutate_state(|st| {
            upsert_peer_clarify(st, PendingClarify {
                channel: channel.to_string(),
                chat_key: chat_key.to_string(),
                prompt: user_text.trim().to_string(),
                project_id: d.project_id.clone(),
                created_at: now,
            });
        });
        let msg = match d.block_reason.as_deref() {
            Some("target_input_required") => {
                let label = d.task_id.as_deref().map(|tid| resolve_task_label(tid, d.project_id.as_deref())).unwrap_or_else(|| "目标会话".to_string());
                format!("会话「{label}」正在等你确认权限或回答问题，为避免误按没有自动写入。\n• 若是权限确认：直接回「允许」「全部允许」或「拒绝」处理；\n• 想另开新会话并行干：回「新建」或发「/new 需求」。")
            }
            Some("process_alive") => "目标会话进程仍在运行但连接已断开（为避免重复起进程暂未发送）。请先在飞流桌面点「重连」，或回「新建」另开会话执行。".to_string(),
            Some("untrusted_dir") => "目标项目目录还没通过 Claude Code 的信任确认（首次进入会弹信任确认框），请先在飞流桌面打开该项目确认信任后重发，或换一个已信任的项目。".to_string(),
            Some("fork_confirm") => "分叉会话需要你在桌面确认一下：可点右侧面板确认，或直接回复「新建」以普通新会话执行。".to_string(),
            Some("project_unresolved") => "目前还没有可用的项目目录，请先在飞流桌面添加一个项目目录后再发。".to_string(),
            _ => format!("这条消息暂未自动下发（{}）。你可以补充具体项目名后重发，或回「新建」直接开新会话执行。", d.reason),
        };
        let _ = send_remote_text(channel, chat_key, &msg).await;
        return;
    }

    // 附加图片路径提示到执行 prompt（不进路由 prompt，避免污染关键词）
    if !image_paths.is_empty() {
        let base = d.clean_prompt.clone().unwrap_or_else(|| route_input_for_clean(user_text, &image_paths));
        d.clean_prompt = Some(format!("{base}{}", build_image_note(channel, &image_paths)));
    }

    let remote_meta = json!({
        "channel": channel,
        "chatKey": chat_key,
        "userText": user_text.trim(),
        "requestId": d.request_id,
    });
    if let Err(e) = app.emit("remote-hub:execute", json!({ "decision": d, "remote": remote_meta })) {
        let _ = send_remote_text(channel, chat_key, &format!("桌面执行器未就绪（{}），请打开飞流窗口后重发一次。", truncate_chars(&e.to_string(), 80).0)).await;
    }
}

fn route_input_for_clean(user_text: &str, image_paths: &[String]) -> String {
    if user_text.trim().is_empty() { format!("请查看图片（{} 张）", image_paths.len()) } else { user_text.trim().to_string() }
}

pub(crate) async fn handle_feishu_inbound(app: &AppHandle, m: &crate::feishu::model::InboundMessage, _cfg: &crate::feishu::model::FeishuConfig) {
    let mut image_paths: Vec<String> = Vec::new();
    if !m.image_keys.is_empty() {
        let keys: HashSet<&str> = m.image_keys.iter().map(String::as_str).collect();
        let mut unique_keys: Vec<&str> = keys.into_iter().collect();
        unique_keys.sort();
        for key in unique_keys.into_iter().take(4) {
            if let Ok(bytes) = crate::feishu::download_feishu_image_for_hub(&m.message_id, key).await {
                let ext = detect_image_ext(&bytes);
                if let Ok(dir) = save_attachments_dir() {
                    let p = dir.join(format!("fs-{}.{}", uuid::Uuid::new_v4().simple(), ext));
                    if std::fs::write(&p, &bytes).is_ok() {
                        let _ = ensure_private_file(&p);
                        image_paths.push(p.to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    let text = if m.text.trim().is_empty() { String::new() } else { m.text.clone() };
    handle_incoming(app, "feishu", &m.chat_id, None, &text, image_paths).await;
}

#[tauri::command]
pub async fn remote_hub_execution_result(app: AppHandle, report: RemoteExecutionReport) -> Result<(), String> {
    let now = chrono::Local::now().timestamp_millis();
    let registered = mutate_state(|st| apply_report_to_state(st, &report, now))?;
    if report.status == "sent" {
        if let Some(item) = registered {
            record_task_origin(&item.task_id, &item.channel, &item.chat_key);
            let _ = app.emit("unified-session:changed", ());
            let label = resolve_task_label(&item.task_id, Some(&item.project_id));
            let ack = format!("已转给「{label}」，正在处理，回复好了自动发给你。");
            let _ = send_remote_text(&item.channel, &item.chat_key, &ack).await;
            return Ok(());
        }
    }
    if report.status == "queued" {
        if let Some(tid) = report.target_task_id.as_deref().filter(|s| !s.is_empty()) {
            let label = resolve_task_label(tid, report.project_id.as_deref());
            let ack = format!("已转给「{label}」排队中（第 {} 位，前面的回复完自动执行），开始处理后会把回复自动发给你。", report.queue_position.unwrap_or(1));
            let _ = send_remote_text(&report.channel, &report.chat_key, &ack).await;
            return Ok(());
        }
    }

    let mut msg = report.message.unwrap_or_else(|| "这条消息暂时无法自动下发，请在桌面查看目标会话。".to_string());
    if report.kind.as_deref() == Some("input_required") {
        let is_perm = report.target_task_id.as_deref().map(task_attention_kind).as_deref().unwrap_or("permission_prompt") == "permission_prompt";
        if is_perm {
            msg.push_str("\n\n你可以直接回复「允许」「全部允许」或「拒绝」远程处理敏感权限。");
        } else {
            msg.push_str("\n\n该会话正在等你选择提问/选项（非权限审批），请打开飞流桌面选择后重发本条消息。");
        }
        if let Some(tid) = report.target_task_id.as_deref() {
            let _ = mutate_state(|st| st.perm_notified.insert(tid.to_string(), now));
        }
    }
    let _ = send_remote_text(&report.channel, &report.chat_key, &msg).await;
    Ok(())
}

/// 目标会话一轮结束（Stop 输出安静）后由 event_watcher 调用：FIFO 取出最早一条期望并把回复发回原渠道。
pub(crate) fn on_task_turn_completed(task_id: &str, transcript_path_hint: &str) {
    let popped = mutate_state(|st| pop_fifo_pending_for_task(&mut st.pending_replies, task_id)).ok().flatten();
    let Some(item) = popped else { return };
    let task_id_owned = task_id.to_string();
    let hint = transcript_path_hint.to_string();
    tauri::async_runtime::spawn(async move {
        let text = tokio::task::spawn_blocking(move || -> Option<String> {
            let path = if !hint.is_empty() && std::path::Path::new(&hint).is_file() {
                Some(hint)
            } else {
                crate::storage::load_projects().ok()?.into_iter().find_map(|p| {
                    crate::storage::load_project_tasks(p.id).ok().and_then(|ts| ts.into_iter().find(|t| t.id == task_id_owned).and_then(|t| t.claude_session_path))
                })
            }?;
            let facts = crate::session::extract_task_facts(&path).ok()?;
            Some(facts.final_assistant_text)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        let body = if text.trim().is_empty() { "（这一轮已经结束，详细输出请打开桌面会话查看）".to_string() } else { text };
        if send_remote_text(&item.channel, &item.chat_key, &body).await.is_err() {
            // 发送失败时插回（保留原 created_at，FIFO 仍排最前）以便重试，避免静默丢失
            let _ = mutate_state(|st| {
                st.pending_replies.insert(0, item);
            });
        }
    });
}

pub(crate) fn on_task_input_required(task_id: &str) {
    let now = chrono::Local::now().timestamp_millis();
    let should_notify = mutate_state(|st| {
        if let Some(prev) = st.perm_notified.get(task_id) {
            if now.saturating_sub(*prev) < PERM_NOTIFY_DEDUP_MS {
                return false;
            }
        }
        st.perm_notified.insert(task_id.to_string(), now);
        true
    })
    .unwrap_or(false);
    if !should_notify {
        return;
    }
    let kind = task_attention_kind(task_id);
    let task_id = task_id.to_string();
    tauri::async_runtime::spawn(async move {
        let peers = mutate_state(|st| {
            st.peers.retain(|p| now.saturating_sub(p.updated_at) < PERM_PEER_RECENT_MS + 24 * 3600 * 1000);
            st.peers.iter().filter(|p| now.saturating_sub(p.updated_at) < PERM_PEER_RECENT_MS).cloned().collect::<Vec<_>>()
        })
        .unwrap_or_default();
        if peers.is_empty() {
            return;
        }
        let label = resolve_task_label(&task_id, None);
        let msg = if kind == "permission_prompt" {
            let hint = tokio::task::spawn_blocking({
                let tid = task_id.clone();
                move || last_tool_target_hint(&tid)
            })
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "敏感命令或文件操作".to_string());
            format!("🔒 敏感权限请求（普通权限已自动放行，只有删文件等敏感操作才找你）。\n「{label}」待处理：{hint}\n\n直接回复文字即可远程审批：\n• 允许（批准本次）\n• 全部允许（本次会话后续同类也放行）\n• 拒绝（拒绝本次）")
        } else {
            format!("❓ 提问待回答（非权限审批）\n「{label}」正在向你提问/等你选择选项。\n为避免远程误选菜单，请打开飞流桌面窗口选择选项；选择后任务会继续执行。")
        };
        for p in peers {
            let _ = send_remote_text(&p.channel, &p.chat_key, &msg).await;
        }
    });
}

pub(crate) fn on_task_left_input_required(task_id: &str) {
    let _ = mutate_state(|st| st.perm_notified.remove(task_id));
}

pub(crate) fn on_task_failed(_app: &AppHandle, task_id: &str, reason: &str) {
    let drained = mutate_state(|st| {
        let mut taken = Vec::new();
        st.pending_replies.retain(|p| {
            if p.task_id == task_id {
                taken.push(p.clone());
                false
            } else {
                true
            }
        });
        taken
    })
    .unwrap_or_default();
    if drained.is_empty() {
        return;
    }
    let r = truncate_chars(reason, 120).0;
    tauri::async_runtime::spawn(async move {
        for item in drained {
            let label = resolve_task_label(&item.task_id, None);
            let _ = send_remote_text(&item.channel, &item.chat_key, &format!("「{label}」这轮执行未正常完成（{r}），没有生成可回传的回复，请在桌面查看。")).await;
        }
    });
}

fn collect_active_task_ids() -> HashSet<String> {
    let live = crate::event_watcher::last_status().lock().clone();
    let mut out: HashSet<String> = live
        .iter()
        .filter(|(_, s)| matches!(s.as_str(), "running" | "pending" | "input_required"))
        .map(|(k, _)| k.clone())
        .collect();
    if let Ok(projects) = crate::storage::load_projects() {
        for p in projects {
            if let Ok(tasks) = crate::storage::load_project_tasks(p.id) {
                for t in tasks {
                    if !live.contains_key(&t.id) && matches!(t.status.as_str(), "running" | "pending" | "input_required") {
                        out.insert(t.id);
                    }
                }
            }
        }
    }
    out
}

fn timeout_cleanup_once() -> (Vec<(String, String, String)>, Vec<(String, String, String)>) {
    let now = chrono::Local::now().timestamp_millis();
    let active_ids = collect_active_task_ids();
    mutate_state(|st| {
        let (expired, slow) = apply_timeout_rules(st, now, &|tid| active_ids.contains(tid));
        st.pending_clarifies.retain(|c| now.saturating_sub(c.created_at) <= CLARIFY_TTL_MS);
        let map_one = |p: PendingReply| (p.channel, p.chat_key, p.task_id);
        (expired.into_iter().map(map_one).collect(), slow.into_iter().map(map_one).collect())
    })
    .unwrap_or_default()
}

static HOUSEKEEPING_STARTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn init_remote_hub() {
    if HOUSEKEEPING_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let (expired, slow) = timeout_cleanup_once();
            for (channel, chat_key, task_id) in expired {
                let label = resolve_task_label(&task_id, None);
                let _ = send_remote_text(&channel, &chat_key, &format!("「{label}」处理异常超时未收到完成回复，已停止自动等待。可在桌面查看进度，或稍后重发。")).await;
            }
            for (channel, chat_key, task_id) in slow {
                let label = resolve_task_label(&task_id, None);
                let _ = send_remote_text(&channel, &chat_key, &format!("「{label}」已处理超过 15 分钟仍在运行中，我会继续等它完成后把回复发给你（无需重发）。")).await;
            }
        }
    });
}

#[tauri::command]
pub async fn remote_hub_get_status() -> Result<Value, String> {
    let now = chrono::Local::now().timestamp_millis();
    let st = read_state();
    let (feishu_enabled, feishu_state, feishu_detail, feishu_last_in, _conn_at) = crate::feishu::feishu_connection_snapshot();
    let (feishu_has_app_id, feishu_allowed_count) = crate::feishu::feishu_hub_config_flags();
    let input_count = crate::event_watcher::last_status().lock().values().filter(|s| s.as_str() == "input_required").count();
    Ok(json!({
        "mode": "unified-hub",
        "wechat": crate::wechat::get_wechat_status(),
        "feishu": {
            "enabled": feishu_enabled,
            "state": feishu_state,
            "connected": feishu_state == "connected",
            "detail": feishu_detail,
            "lastInboundAt": feishu_last_in,
        },
        "setup": {
            "wechatAllowedUsersCount": crate::wechat::allowed_users_count(),
            "feishuHasAppId": feishu_has_app_id,
            "feishuAllowedUsersCount": feishu_allowed_count,
            "wechatBindExpiresAt": st.owner_bind_windows.get("wechat").copied().filter(|exp| *exp > now),
            "feishuBindExpiresAt": st.owner_bind_windows.get("feishu").copied().filter(|exp| *exp > now),
        },
        "pendingReplies": st.pending_replies.len(),
        "inputRequiredCount": input_count,
        "activePeers30m": st.peers.iter().filter(|p| now.saturating_sub(p.updated_at) < PERM_PEER_RECENT_MS).count(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(id: &str, task: &str, ts: i64) -> PendingReply {
        PendingReply { id: id.into(), channel: "wechat".into(), chat_key: "u".into(), task_id: task.into(), project_id: "p1".into(), user_text: id.into(), created_at: ts, slow_notified: false }
    }

    fn report(status: &str, task_id: Option<&str>) -> RemoteExecutionReport {
        RemoteExecutionReport {
            channel: "wechat".into(),
            chat_key: "u1".into(),
            user_text: "需求".into(),
            status: status.into(),
            target_task_id: task_id.map(str::to_string),
            project_id: Some("p1".into()),
            queue_position: None,
            kind: None,
            message: None,
        }
    }

    #[test]
    fn perm_intent_exact_matching_does_not_swallow_normal_requests() {
        assert_eq!(parse_perm_intent("允许"), Some(PermIntent::Allow));
        assert_eq!(parse_perm_intent("allow"), Some(PermIntent::Allow));
        assert_eq!(parse_perm_intent("允许。"), Some(PermIntent::Allow));
        assert_eq!(parse_perm_intent("全部允许"), Some(PermIntent::AllowAll));
        assert_eq!(parse_perm_intent("允许所有"), Some(PermIntent::AllowAll));
        assert_eq!(parse_perm_intent("拒绝"), Some(PermIntent::Deny));
        assert_eq!(parse_perm_intent("no"), Some(PermIntent::Deny));
        // 长句里带「允许」的普通编程需求不被当审批吞掉
        assert_eq!(parse_perm_intent("写一个权限判断函数，允许管理员访问"), None);
        assert_eq!(parse_perm_intent("不要允许默认放开所有端口"), None);
        assert_eq!(parse_perm_intent(""), None);
    }

    #[test]
    fn fifo_pop_pairs_oldest_expectation_per_task_without_mixing() {
        let mut list = vec![
            pr("q1", "t1", 100),
            pr("q2", "t2", 200),
            pr("q3", "t1", 300),
        ];
        assert_eq!(pop_fifo_pending_for_task(&mut list, "t1").unwrap().id, "q1");
        assert_eq!(pop_fifo_pending_for_task(&mut list, "t2").unwrap().id, "q2");
        assert_eq!(pop_fifo_pending_for_task(&mut list, "t1").unwrap().id, "q3");
        assert!(pop_fifo_pending_for_task(&mut list, "t1").is_none());
        assert!(list.is_empty());
    }

    #[test]
    fn image_note_and_timeout_cleanup_pure_behavior() {
        assert!(build_image_note("wechat", &[]).is_empty());
        let note = build_image_note("wechat", &["/tmp/a.png".to_string()]);
        assert!(note.contains("微信") && note.contains("/tmp/a.png") && note.contains("Read"));
    }

    #[test]
    fn queued_report_never_registers_pending_reply_only_sent_does() {
        let mut st = RemoteHubState::default();
        assert!(apply_report_to_state(&mut st, &report("queued", Some("t1")), 100).is_none());
        assert!(st.pending_replies.is_empty(), "queued 阶段绝不登记 pending_replies");
        assert!(apply_report_to_state(&mut st, &report("immediate", None), 150).is_none());
        assert!(st.pending_replies.is_empty());
        let sent = apply_report_to_state(&mut st, &report("sent", Some("t1")), 200);
        assert!(sent.is_some());
        assert_eq!(st.pending_replies.len(), 1);
        // 无 targetTaskId 的 sent 不登记
        assert!(apply_report_to_state(&mut st, &report("sent", None), 300).is_none());
        assert_eq!(st.pending_replies.len(), 1);
    }

    #[test]
    fn pending_clarify_is_isolated_per_channel_and_chat() {
        let mut st = RemoteHubState::default();
        upsert_peer_clarify(&mut st, PendingClarify { channel: "wechat".into(), chat_key: "u1".into(), prompt: "微信需求A".into(), project_id: None, created_at: 1000 });
        upsert_peer_clarify(&mut st, PendingClarify { channel: "feishu".into(), chat_key: "oc_1".into(), prompt: "飞书需求B".into(), project_id: None, created_at: 1000 });
        // 飞书聊天取走自己的澄清不影响微信
        assert_eq!(take_peer_clarify(&mut st, "feishu", "oc_1", 2000).unwrap().prompt, "飞书需求B");
        assert_eq!(take_peer_clarify(&mut st, "wechat", "u1", 2100).unwrap().prompt, "微信需求A");
        assert!(st.pending_clarifies.is_empty());
        // 其他聊天新消息不会顺带清掉别人的 pending
        upsert_peer_clarify(&mut st, PendingClarify { channel: "wechat".into(), chat_key: "u1".into(), prompt: "A".into(), project_id: None, created_at: 1000 });
        assert!(take_peer_clarify(&mut st, "wechat", "u2", 2000).is_none());
        assert_eq!(st.pending_clarifies.len(), 1);
    }

    #[test]
    fn long_running_task_keeps_pending_reply_and_notifies_once() {
        let mut st = RemoteHubState::default();
        st.pending_replies.push(pr("p1", "running-task", 0));
        st.pending_replies.push(pr("p2", "stuck-task", 0));
        st.pending_replies.push(pr("p3", "ancient-task", -PENDING_REPLY_HARD_TIMEOUT_MS - 1));
        let is_active = |tid: &str| tid != "stuck-task";
        let (expired, slow) = apply_timeout_rules(&mut st, PENDING_REPLY_SLOW_MS + 10, &is_active);
        assert_eq!(expired.len(), 2); // stuck 满15min + ancient 超2h
        assert_eq!(slow.len(), 1);
        assert_eq!(slow[0].task_id, "running-task");
        assert!(st.pending_replies.iter().any(|p| p.task_id == "running-task"));
        // 下一轮仍然活跃但 slow_notified 已置位 → 不重复推送也不丢
        let (expired2, slow2) = apply_timeout_rules(&mut st, PENDING_REPLY_SLOW_MS + 20_000, &is_active);
        assert!(expired2.is_empty() && slow2.is_empty());
        assert_eq!(st.pending_replies.len(), 1);
    }

    #[test]
    fn owner_bind_window_consumed_once_and_expires_cleanly() {
        let mut st = RemoteHubState::default();
        assert!(!consume_bind_window_in(&mut st, "wechat", 1000));
        open_bind_window_in(&mut st, "wechat", 1000);
        assert_eq!(st.owner_bind_windows.get("wechat"), Some(&(1000 + OWNER_BIND_TTL_MS)));
        assert!(!consume_bind_window_in(&mut st, "feishu", 2000), "其他渠道窗口互不影响");
        assert!(consume_bind_window_in(&mut st, "wechat", 2000), "窗口内首次消费成功");
        assert!(!consume_bind_window_in(&mut st, "wechat", 2001), "消费一次后立即失效防抢绑");
        // 过期窗口不可消费且被清理
        open_bind_window_in(&mut st, "feishu", 1000);
        assert!(!consume_bind_window_in(&mut st, "feishu", 1000 + OWNER_BIND_TTL_MS + 1));
        assert!(st.owner_bind_windows.is_empty());
        // serde camelCase 字段名验证
        open_bind_window_in(&mut st, "wechat", 5000);
        let raw = serde_json::to_string(&st).unwrap();
        assert!(raw.contains("\"ownerBindWindows\""));
        let back: RemoteHubState = serde_json::from_str(&raw).unwrap();
        assert_eq!(back.owner_bind_windows.get("wechat"), Some(&(5000 + OWNER_BIND_TTL_MS)));
        clear_bind_window_in(&mut st, "wechat");
        assert!(st.owner_bind_windows.is_empty());
    }

    #[test]
    fn task_origin_map_caps_at_500_and_keeps_newest() {
        let mut items = BTreeMap::new();
        for i in 0..520_i64 {
            upsert_task_origin_in(
                &mut items,
                &format!("t{i}"),
                TaskOriginEntry { channel: "wechat".into(), chat_key: "u".into(), updated_at: i },
            );
        }
        assert_eq!(items.len(), 500);
        assert!(!items.contains_key("t0"), "oldest evicted");
        assert!(items.contains_key("t519"), "newest kept");
    }
}
