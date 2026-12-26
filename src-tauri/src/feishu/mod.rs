//! 飞书 WebSocket 远程入口 Adapter（Step 14 / `docs/dispatcher-prd.md` §9.1）。
//! 边界：
//! - Adapter 只负责收发、白名单、幂等、绑定与卡片；路由决策复用 `crate::dispatcher::dispatcher_decide`，执行复用前端单例 `DispatchExecutor`；
//! - 凭证只落 `~/.nezha/channels/feishu/config.json`（0600），不进 `AppSettings`/telemetry/日志；长连接只在飞流 App 运行期间响应（B5）；
//! - `parking_lot::MutexGuard` 绝不跨 `.await` 持有；WS 读循环内后台处理用 `tokio::spawn` 离开读循环，ACK 立即发出；
//! - supervisor 启动统一用 `tauri::async_runtime::spawn`（`spawn_supervisor`），支持从 Tauri `setup` 同步主线程无 Tokio 上下文调用。

pub(crate) mod cards;
pub(crate) mod config;
pub(crate) mod media;
pub(crate) mod model;
pub(crate) mod pb;
pub(crate) mod ws;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::autonomy::store::{ensure_private_dir, validate_id_component};
use crate::dispatcher::types::{DispatchRequest, RouteDecision};
use crate::dispatcher::RecordExecutionInput;
use crate::storage::{load_project_tasks, load_projects, Task};

use config::DedupSet;
use model::{
    binding_key_for_message, can_click_card_action, check_sender_allowed, clean_id_list, clean_text,
    format_prompt_with_attribution, is_offline_backlog_message, parse_card_action, FeishuBindingRecord, FeishuConfig,
    FeishuStatusView,
};

const PENDING_CONFIRM_TTL_MS: i64 = 10 * 60 * 1000;
const PENDING_DELIVERY_TTL_MS: i64 = 30 * 60 * 1000;
const MAX_ACTIVITY_ITEMS: usize = 60;
const MAX_PENDING_CONFIRM: usize = 64;
const MAX_PENDING_DELIVERY: usize = 200;

#[derive(Clone)]
struct ReplyTarget {
    reply_message_id: String,
    chat_id: String,
    reply_in_thread: bool,
}

struct PendingRoute {
    decision: RouteDecision,
    sender_open_id: String,
    reply_to: ReplyTarget,
    expires_at: i64,
}

struct PendingDelivery {
    reply_to: ReplyTarget,
    action: String,
    target_label: String,
    request_id: String,
    sender_open_id: String,
    last_progress_result: Option<String>,
    expires_at: i64,
}

struct RuntimeState {
    status: FeishuStatusView,
    activities: VecDeque<model::FeishuActivityItem>,
    config_cache: FeishuConfig,
    bindings_cache: Vec<FeishuBindingRecord>,
    dedup: DedupSet,
    pending_confirm: HashMap<String, PendingRoute>,
    pending_delivery: HashMap<String, PendingDelivery>,
    last_task_by_binding: HashMap<String, String>,
    shutdown_tx: Option<tokio::sync::watch::Sender<bool>>,
    had_connected_once: bool,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            status: FeishuStatusView::default(),
            activities: VecDeque::new(),
            config_cache: FeishuConfig::default(),
            bindings_cache: Vec::new(),
            dedup: DedupSet::new(2000),
            pending_confirm: HashMap::new(),
            pending_delivery: HashMap::new(),
            last_task_by_binding: HashMap::new(),
            shutdown_tx: None,
            had_connected_once: false,
        }
    }
}

static RT: OnceLock<Mutex<RuntimeState>> = OnceLock::new();
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static TOKEN_CACHE: OnceLock<Mutex<Option<(String, i64)>>> = OnceLock::new();

fn rt() -> &'static Mutex<RuntimeState> {
    RT.get_or_init(|| Mutex::new(RuntimeState::default()))
}

fn now_ms() -> i64 {
    chrono::Local::now().timestamp_millis()
}

fn note_activity_in(st: &mut RuntimeState, kind: &str, summary: &str) {
    let item = model::FeishuActivityItem { ts: now_ms(), kind: kind.to_string(), summary: clean_text(summary, 180) };
    // model::FeishuActivityItem 为结构体定义在 model.rs（带 ts/kind/summary）
    st.activities.push_front(item);
    while st.activities.len() > MAX_ACTIVITY_ITEMS {
        st.activities.pop_back();
    }
}

fn bump_sent() {
    let mut g = rt().lock();
    g.status.sent_count = g.status.sent_count.saturating_add(1);
}

// ── token 内存缓存（绝不落盘） ────────────────────────────────────────────────

pub(crate) async fn get_cached_token(cfg: &FeishuConfig, force_refresh: bool) -> Result<String, String> {
    let cache = TOKEN_CACHE.get_or_init(|| Mutex::new(None));
    if !force_refresh {
        let cur = cache.lock().clone();
        if let Some((tok, expires_at)) = cur {
            if now_ms() < expires_at {
                return Ok(tok);
            }
        }
    }
    let fresh = ws::fetch_tenant_token(cfg).await?;
    let expires_at = now_ms() + (fresh.expire_sec.saturating_sub(300).max(30) as i64) * 1000;
    *cache.lock() = Some((fresh.token.clone(), expires_at));
    Ok(fresh.token)
}

// ── 纯函数：可测试的路由与绑定决策辅助 ─────────────────────────────────────────

/// 非 `clarify` 且目标参数齐全的决策才允许卡片一键确认执行（防盲跑）。
pub(crate) fn is_confirmable_decision(d: &RouteDecision) -> bool {
    match d.action.as_str() {
        "create_new" => d.project_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        "continue_active" | "resume_inactive" | "fork" => d.task_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        _ => false,
    }
}

pub(crate) fn is_progress_only_result(action: &str, result: &str) -> bool {
    result == "queued" || (result == "created" && action == "fork")
}

pub(crate) enum BoundTargetPlan {
    Execute(RouteDecision),
    Blocked { message: String, block_reason: String },
}

pub(crate) fn task_display_label(t: &Task) -> String {
    let raw = t.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or_else(|| t.prompt.trim());
    clean_text(raw, 40)
}

/// 已绑定会话的路径：严格尊重状态机（`input_required` 不代写 PTY、`cancelled` 不自动唤醒、`interrupted` 不盲目重拉进程）。
pub(crate) fn plan_bound_route(t: &Task, project_name: &str, request_id: &str, prompt_with_attr: &str) -> BoundTargetPlan {
    let has_session = t.claude_session_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false);
    let mk_decision = |action: &str, task_id: Option<String>| RouteDecision {
        request_id: request_id.to_string(),
        action: action.to_string(),
        task_id,
        project_id: Some(t.project_id.clone()),
        confidence: 1.0,
        reason: format!("飞书会话已绑定默认任务（项目：{project_name}）"),
        candidates: vec![],
        task_name: t.name.clone(),
        model_tier: t.model_tier.clone(),
        model_id: t.model_id.clone(),
        difficulty: None,
        risk: None,
        auto_execute: true,
        block_reason: None,
        clean_prompt: Some(prompt_with_attr.to_string()),
    };

    match t.status.as_str() {
        "input_required" => BoundTargetPlan::Blocked {
            message: "目标绑定会话正在等待权限/提问确认（input_required）。为防止误选权限菜单，飞书不会代写输入；请到飞流桌面端处理后再发。".to_string(),
            block_reason: "target_input_required".to_string(),
        },
        "cancelled" => BoundTargetPlan::Blocked {
            message: "目标绑定会话已处于 cancelled 状态（不自动唤醒已取消任务）。请发 `/bind 其他关键词` 换绑或 `/unbind` 解绑。".to_string(),
            block_reason: "task_cancelled".to_string(),
        },
        "interrupted" => BoundTargetPlan::Blocked {
            message: "目标绑定会话处于中断/未连接状态。为避免重复拉起同一进程，请先在飞流桌面端对该任务点击重连或手动恢复后再发。".to_string(),
            block_reason: "need_reconnect".to_string(),
        },
        "idle" | "awaiting_review" | "running" | "pending" => {
            BoundTargetPlan::Execute(mk_decision("continue_active", Some(t.id.clone())))
        }
        "done" | "failed" => {
            if has_session {
                BoundTargetPlan::Execute(mk_decision("resume_inactive", Some(t.id.clone())))
            } else {
                // 没有 sessionId 无法 --resume：在原项目下新建会话执行并明确告知
                BoundTargetPlan::Execute(mk_decision("create_new", None))
            }
        }
        _ => {
            if has_session {
                BoundTargetPlan::Execute(mk_decision("resume_inactive", Some(t.id.clone())))
            } else {
                BoundTargetPlan::Execute(mk_decision("continue_active", Some(t.id.clone())))
            }
        }
    }
}

/// `/bind <query>` 目标任务解析纯函数：精确 ID 优先 → name/prompt 子串（大小写不敏感）按 `updated_at` 倒序；忽略 `deleted` 任务。
pub(crate) fn resolve_task_by_query(query: &str, tasks: &[Task]) -> Option<Task> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let mut alive: Vec<&Task> = tasks.iter().filter(|t| t.deleted != Some(true)).collect();
    if let Some(exact) = alive.iter().find(|t| t.id.to_lowercase() == q) {
        return Some((*exact).clone());
    }
    alive.sort_by_key(|t| std::cmp::Reverse(t.updated_at.unwrap_or(t.created_at)));
    alive
        .into_iter()
        .find(|t| {
            let name_hit = t.name.as_deref().map(|n| n.to_lowercase().contains(&q)).unwrap_or(false);
            name_hit || t.prompt.to_lowercase().contains(&q)
        })
        .cloned()
}

fn all_tasks_sync() -> Vec<Task> {
    let mut out = Vec::new();
    if let Ok(projs) = load_projects() {
        for p in projs {
            if let Ok(ts) = load_project_tasks(p.id) {
                out.extend(ts);
            }
        }
    }
    out
}

// ── 遥测打点（严格用已登记 kind 与必填字段） ───────────────────────────────────

fn emit_routing_decision(d: &RouteDecision) {
    crate::telemetry::emit(
        "routing.decision",
        d.task_id.as_deref(),
        d.project_id.as_deref(),
        None,
        "feishu",
        json!({
            "requestId": d.request_id,
            "channel": "feishu",
            "candidateCount": d.candidates.len(),
            "chosenAction": d.action,
            "targetTaskId": d.task_id,
            "targetProjectId": d.project_id,
            "confidence": d.confidence,
            "modelTier": d.model_tier,
            "outcome": if d.auto_execute { "auto" } else { "confirm" },
            "blockReason": d.block_reason,
        }),
    );
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FeishuDispatchEventPayload {
    delivery_id: String,
    request_id: String,
    decision: RouteDecision,
    origin_channel: String,
}

// ── 下发执行与回执 ────────────────────────────────────────────────────────────

async fn reply_card_safe(cfg: &FeishuConfig, target: &ReplyTarget, card: &Value, label_for_log: &str) {
    match ws::reply_card_message(cfg, &target.reply_message_id, &target.chat_id, target.reply_in_thread, card).await {
        Ok(_mid) => {
            bump_sent();
            let mut g = rt().lock();
            note_activity_in(&mut g, "reply", &format!("飞书回执已发送（{label_for_log}）"));
        }
        Err(e) => {
            let mut g = rt().lock();
            note_activity_in(&mut g, "error", &format!("飞书卡片发送失败：{e}"));
        }
    }
}

async fn emit_decision_to_desktop(app: &AppHandle, d: &RouteDecision, reply_to: ReplyTarget, sender_open_id: &str, target_label: &str) {
    let now = now_ms();
    {
        let mut g = rt().lock();
        // 清理过期项
        g.pending_delivery.retain(|_, v| v.expires_at > now);
        if g.pending_delivery.len() >= MAX_PENDING_DELIVERY {
            if let Some(oldest_key) = g.pending_delivery.iter().min_by_key(|(_, v)| v.expires_at).map(|(k, _)| k.clone()) {
                g.pending_delivery.remove(&oldest_key);
            }
        }
        g.pending_delivery.insert(
            d.request_id.clone(),
            PendingDelivery {
                reply_to: reply_to.clone(),
                action: d.action.clone(),
                target_label: target_label.to_string(),
                request_id: d.request_id.clone(),
                sender_open_id: sender_open_id.to_string(),
                last_progress_result: None,
                expires_at: now + PENDING_DELIVERY_TTL_MS,
            },
        );
        if let Some(tid) = d.task_id.as_deref() {
            g.last_task_by_binding.insert(format!("req:{}", d.request_id), tid.to_string());
        }
        note_activity_in(&mut g, "route", &format!("飞书决策下发执行：{} → {}", cards::action_label_zh(&d.action), clean_text(target_label, 60)));
    }

    let payload = FeishuDispatchEventPayload {
        delivery_id: format!("dlv_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
        request_id: d.request_id.clone(),
        decision: d.clone(),
        origin_channel: "feishu".to_string(),
    };
    if let Err(e) = app.emit("dispatcher:execute", &payload) {
        let mut g = rt().lock();
        note_activity_in(&mut g, "error", &format!("emit dispatcher:execute 失败：{e}"));
        return;
    }

    let cfg = rt().lock().config_cache.clone();
    let card = cards::build_route_card(
        &cards::RouteCardInfo {
            title: "飞流 · 路由与执行受理",
            template: "blue",
            project_name: None,
            task_label: Some(target_label),
            action: &d.action,
            reason: &format!("{}（已下发桌面执行器，若忙碌会自动 FIFO 排队；结果稍后回报）", clean_text(&d.reason, 200)),
            model_tier: d.model_tier.as_deref(),
            model_id: d.model_id.as_deref(),
            confidence: d.confidence,
            auto_execute: true,
            block_reason: None,
            prompt_excerpt: d.clean_prompt.as_deref().unwrap_or(""),
        },
        None,
        &d.request_id,
    );
    reply_card_safe(&cfg, &reply_to, &card, "受理卡").await;
}

/// 处理「需要确认/澄清」或直接执行的统一入口（初始消息与卡片确认后殊途同归）。
async fn route_decision_flow(app: &AppHandle, d: RouteDecision, reply_to: ReplyTarget, sender_open_id: &str, prompt_for_display: &str, force_confirm: bool) {
    let now = now_ms();
    let target_label = task_label_by_id(&d, app).await;
    let project_name = project_name_by_id(d.project_id.as_deref()).await;

    if !force_confirm && d.auto_execute && d.action != "clarify" {
        emit_decision_to_desktop(app, &d, reply_to, sender_open_id, &target_label).await;
        return;
    }

    let confirmable = is_confirmable_decision(&d);
    let token = if confirmable {
        let tok = format!("tok_{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
        let mut g = rt().lock();
        g.pending_confirm.retain(|_, v| v.expires_at > now);
        if g.pending_confirm.len() >= MAX_PENDING_CONFIRM {
            if let Some(oldest) = g.pending_confirm.iter().min_by_key(|(_, v)| v.expires_at).map(|(k, _)| k.clone()) {
                g.pending_confirm.remove(&oldest);
            }
        }
        g.pending_confirm.insert(
            tok.clone(),
            PendingRoute {
                decision: d.clone(),
                sender_open_id: sender_open_id.to_string(),
                reply_to: reply_to.clone(),
                expires_at: now + PENDING_CONFIRM_TTL_MS,
            },
        );
        g.status.inflight_count = g.pending_confirm.len();
        Some(tok)
    } else {
        None
    };

    let mut card = cards::build_route_card(
        &cards::RouteCardInfo {
            title: if confirmable { "飞流 · 路由建议（请确认后执行）" } else { "飞流 · 需要澄清目标" },
            template: if confirmable { "orange" } else { "grey" },
            project_name: project_name.as_deref(),
            task_label: Some(&target_label),
            action: &d.action,
            reason: &d.reason,
            model_tier: d.model_tier.as_deref(),
            model_id: d.model_id.as_deref(),
            confidence: d.confidence,
            auto_execute: false,
            block_reason: d.block_reason.as_deref(),
            prompt_excerpt: prompt_for_display,
        },
        token.as_deref(),
        &d.request_id,
    );
    if !confirmable {
        let cand_text: Vec<String> = d
            .candidates
            .iter()
            .take(4)
            .map(|c| {
                let tlabel = c.task_id.as_deref().map(str::to_string).unwrap_or_default();
                format!("候选任务 ID `{tlabel}`（匹配分 {:.2}）", c.score)
            })
            .collect();
        if !cand_text.is_empty() {
            if let Some(arr) = card.get_mut("body").and_then(|b| b.get_mut("elements")).and_then(Value::as_array_mut) {
                arr.push(json!({ "tag": "div", "text": { "tag": "lark_md", "content": format!("补充 `@项目名` 或换更明确的描述后重发：\n{}", cand_text.join("\n")) } }));
            }
        }
    }
    let cfg = rt().lock().config_cache.clone();
    {
        let mut g = rt().lock();
        note_activity_in(&mut g, "route", &format!("飞书路由建议（{}）：置信度 {:.0}%", if confirmable { "待确认" } else { "需澄清" }, d.confidence * 100.0));
    }
    reply_card_safe(&cfg, &reply_to, &card, "建议卡").await;
}

async fn task_label_by_id(d: &RouteDecision, _app: &AppHandle) -> String {
    if d.action == "create_new" {
        return d.task_name.clone().unwrap_or_else(|| "新建会话".to_string());
    }
    if let Some(tid) = d.task_id.as_deref() {
        if let Ok(Some(t)) = tokio::task::spawn_blocking({
            let tid = tid.to_string();
            move || all_tasks_sync().into_iter().find(|t| t.id == tid)
        })
        .await
        {
            return task_display_label(&t);
        }
    }
    d.task_name.clone().unwrap_or_else(|| d.task_id.clone().unwrap_or_else(|| "目标会话".into()))
}

async fn project_name_by_id(project_id: Option<&str>) -> Option<String> {
    let pid = project_id?.to_string();
    tokio::task::spawn_blocking(move || {
        load_projects().ok().and_then(|ps| ps.into_iter().find(|p| p.id == pid).map(|p| p.name))
    })
    .await
    .unwrap_or(None)
}

// ── 后台处理入站消息 ──────────────────────────────────────────────────────────

/// 首次本人绑定（TOFU）：仅当统一入口模式白名单为空、处于 10 分钟绑定窗口内且为 p2p 单聊时，
/// 原子消费窗口一次并把该发送者 open_id 落盘进 allowedUserOpenIds（0600）后更新内存缓存。
async fn try_claim_feishu_owner_for_first_message(m: &model::InboundMessage) {
    if !crate::remote_hub::consume_owner_bind_window("feishu") {
        return;
    }
    let open_id = m.sender_open_id.trim().to_string();
    if open_id.is_empty() {
        return;
    }
    let saved = tokio::task::spawn_blocking(move || -> Result<FeishuConfig, String> {
        let dir = config::feishu_dir_prod()?;
        let mut cfg = config::load_config_in(&dir);
        if !cfg.allowed_user_open_ids.iter().any(|u| u == &open_id) {
            cfg.allowed_user_open_ids.push(open_id);
        }
        config::save_config_in(&dir, &cfg)?;
        Ok(cfg)
    })
    .await;
    if let Ok(Ok(new_cfg)) = saved {
        {
            let mut g = rt().lock();
            g.config_cache = new_cfg.clone();
        }
        let _ = ws::send_text_message(
            &new_cfg,
            &m.chat_id,
            "✅ 已自动将你的飞书账号锁定为本机器人的唯一授权用户（白名单仅你 1 人），现在直接发需求或图片即可。",
        )
        .await;
    }
}

async fn process_inbound_message(app: AppHandle, m: model::InboundMessage) {
    let mut cfg = rt().lock().config_cache.clone();
    if cfg.unified_hub_mode && cfg.allowed_user_open_ids.is_empty() && m.chat_type == "p2p" {
        try_claim_feishu_owner_for_first_message(&m).await;
        cfg = rt().lock().config_cache.clone();
    }

    if let Err(reason) = check_sender_allowed(&cfg, &m.sender_open_id, &m.chat_type, &m.chat_id) {
        {
        let mut g = rt().lock();
        note_activity_in(&mut g, "system", &format!("白名单拦截消息：{reason}（发送者 {}）", m.sender_open_id));
        }
        let target = ReplyTarget {
            reply_message_id: m.message_id.clone(),
            chat_id: m.chat_id.clone(),
            reply_in_thread: false,
        };
        let body = if m.chat_type == "p2p" {
            format!(
                "**飞书入口已连接，但你的账号不在白名单内（默认 fail-closed）。**\n\n你的 `open_id` 是：\n`{}`\n\n请在飞流桌面端 → 设置 → 飞书远程入口 →「用户白名单」中加入此 open_id 后重发消息。",
                m.sender_open_id
            )
        } else {
            "你的账号不在本机器人的飞书白名单内，本次消息已忽略。请联系管理员在飞流桌面端设置中添加。".to_string()
        };
        let card = cards::build_card_2("飞流 · 白名单拦截提示", "grey", &[body], vec![]);
        reply_card_safe(&cfg, &target, &card, "白名单提示").await;
        return;
    }

    // 连接建立时刻用于离线积压判定
    let connected_at_ms = rt().lock().status.connected_at.unwrap_or(0);
    if is_offline_backlog_message(m.create_time_ms, connected_at_ms) {
        {
        let mut g = rt().lock();
        g.status.skipped_offline_count = g.status.skipped_offline_count.saturating_add(1);
        note_activity_in(&mut g, "system", "跳过离线窗口内的历史积压消息（B5 边界，不自动补执行）");
        }
        let target = ReplyTarget {
            reply_message_id: m.message_id.clone(),
            chat_id: m.chat_id.clone(),
            reply_in_thread: false,
        };
        let card = cards::build_card_2(
            "飞流 · 离线期间消息未自动执行",
            "grey",
            &["这条消息产生于飞流断连/离线窗口内（距本次上线超过 60 秒）。按安全边界不会离线补执行；如需处理请重新发送一次。".to_string()],
            vec![],
        );
        reply_card_safe(&cfg, &target, &card, "离线跳过提示").await;
        return;
    }

    // 幂等去重（原子插入 + 落盘放 spawn_blocking，不持锁跨 await）
    let dedup_snapshot = {
        let mut g = rt().lock();
        if !g.dedup.insert_if_new(&m.message_id) {
            g.status.deduped_count = g.status.deduped_count.saturating_add(1);
            return;
        }
        g.status.last_inbound_at = Some(now_ms());
        g.status.received_count = g.status.received_count.saturating_add(1);
        let ids = g.dedup.snapshot_ids();
        ids.into_iter().rev().take(1000).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>()
    };
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(dir) = config::feishu_dir_prod() {
            let _ = config::save_dedup_ids_in(&dir, &dedup_snapshot);
        }
    })
    .await;

    {
        let mut g = rt().lock();
        note_activity_in(&mut g, "inbound", &format!("收到飞书消息：{}", clean_text(&m.text, 80)));
    }

    if cfg.unified_hub_mode {
        crate::remote_hub::handle_feishu_inbound(&app, &m, &cfg).await;
        return;
    }

    let reply_to = ReplyTarget {
        reply_message_id: m.message_id.clone(),
        chat_id: m.chat_id.clone(),
        reply_in_thread: m.chat_type == "group" && m.thread_id.is_some(),
    };
    let text_trim = m.text.trim();
    let binding_key = binding_key_for_message(&m);

    // 文字指令：/help /bind /unbind /status（其余 `/new` `/fast` `/deep` 等交给 Dispatcher）
    if text_trim == "/help" || text_trim == "帮助" {
        let online = format!("已连接（白名单 {} 人）；发送 `/bind` 可绑定固定会话", cfg.allowed_user_open_ids.len());
        let card = cards::build_help_card(&online);
        reply_card_safe(&cfg, &reply_to, &card, "帮助卡").await;
        return;
    }
    if text_trim == "/status" {
        let bound = {
            let g = rt().lock();
            g.bindings_cache.iter().find(|b| b.binding_key == binding_key).cloned()
        };
        let bound_str = bound.map(|b| format!("已绑定：{}（`{}`）", b.label, b.task_id)).unwrap_or_else(|| "未绑定（走统一入口智能路由）".to_string());
        let st = rt().lock().status.clone();
        let card = cards::build_card_2(
            "飞流 · 连接与绑定状态",
            "blue",
            &[
                format!("**连接**：{}（{}）", st.state, st.detail),
                format!("**当前会话 key**：`{binding_key}`"),
                format!("**绑定情况**：{bound_str}"),
                format!("**运行边界**：仅飞流 App 运行期间响应；权限审批回桌面处理。"),
            ],
            vec![],
        );
        reply_card_safe(&cfg, &reply_to, &card, "状态卡").await;
        return;
    }
    if text_trim == "/unbind" || text_trim.starts_with("/unbind ") {
        let new_list = {
            let mut g = rt().lock();
            g.bindings_cache.retain(|b| b.binding_key != binding_key);
            g.bindings_cache.clone()
        };
        let persisted = new_list.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(dir) = config::feishu_dir_prod() {
                let _ = config::save_bindings_in(&dir, &persisted);
            }
        })
        .await;
        {
        let mut g = rt().lock();
        note_activity_in(&mut g, "system", &format!("解除绑定 key={binding_key}"));
        }
        let card = cards::build_card_2("飞流 · 已解绑", "blue", &["已解除当前会话绑定。后续发送的消息将走统一入口智能路由。".to_string()], vec![]);
        reply_card_safe(&cfg, &reply_to, &card, "解绑卡").await;
        return;
    }
    if text_trim == "/bind" || text_trim.starts_with("/bind ") {
        let query = text_trim.strip_prefix("/bind").unwrap_or("").trim().to_string();
        let tasks = tokio::task::spawn_blocking(all_tasks_sync).await.unwrap_or_default();
        let target_task = if !query.is_empty() {
            resolve_task_by_query(&query, &tasks)
        } else {
            let last_tid = rt().lock().last_task_by_binding.get(&binding_key).cloned().or_else(|| {
                rt().lock().last_task_by_binding.get(&format!("last:{}", m.chat_id)).cloned()
            });
            last_tid.and_then(|id| tasks.iter().find(|t| t.id == id && t.deleted != Some(true)).cloned())
        };
        let card = if let Some(t) = target_task {
            let label = task_display_label(&t);
            let rec = FeishuBindingRecord {
                binding_key: binding_key.clone(),
                task_id: t.id.clone(),
                project_id: t.project_id.clone(),
                label: label.clone(),
                chat_id: m.chat_id.clone(),
                updated_at: now_ms(),
            };
            {
            let mut g = rt().lock();
            g.bindings_cache.retain(|b| b.binding_key != binding_key);
            g.bindings_cache.push(rec.clone());
            note_activity_in(&mut g, "system", &format!("绑定 key={binding_key} → task {}", t.id));
            }
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(dir) = config::feishu_dir_prod() {
                    let _ = config::upsert_binding_in(&dir, rec);
                }
            })
            .await;
            cards::build_card_2("飞流 · 已绑定默认会话", "green", &[format!("已把当前会话绑定到：**{label}**（任务 ID `{}`）。\n后续这里发的消息将直接送入该会话；发 `/unbind` 解绑。", t.id)], vec![])
        } else {
            cards::build_card_2(
                "飞流 · 未找到要绑定的任务",
                "orange",
                &["请发 `/bind 任务名或内容关键词` 指定任务；或先发一条需求让分流路由到目标会话后，再发 `/bind` 绑定最近一次目标。".to_string()],
                vec![],
            )
        };
        reply_card_safe(&cfg, &reply_to, &card, "绑定卡").await;
        return;
    }

    // 绑定优先级：有绑定直接走绑定，无绑定才调 Dispatcher
    let bound_rec = {
        let g = rt().lock();
        g.bindings_cache.iter().find(|b| b.binding_key == binding_key).cloned()
    };
    let prompt_attr = format_prompt_with_attribution(&m.sender_open_id, &m.text);
    let request_id = uuid::Uuid::new_v4().to_string();

    if let Some(rec) = bound_rec {
        let tasks = tokio::task::spawn_blocking(all_tasks_sync).await.unwrap_or_default();
        let task_opt = tasks.iter().find(|t| t.id == rec.task_id && t.deleted != Some(true)).cloned();
        if let Some(t) = task_opt {
            {
                let mut g = rt().lock();
                g.last_task_by_binding.insert(binding_key.clone(), t.id.clone());
                g.last_task_by_binding.insert(format!("last:{}", m.chat_id), t.id.clone());
            }
            let proj_name = project_name_by_id(Some(&t.project_id)).await.unwrap_or_else(|| rec.project_id.clone());
            match plan_bound_route(&t, &proj_name, &request_id, &prompt_attr) {
                BoundTargetPlan::Execute(d) => {
                    emit_routing_decision(&d);
                    route_decision_flow(&app, d, reply_to, &m.sender_open_id, &m.text, false).await;
                }
                BoundTargetPlan::Blocked { message, block_reason } => {
                    let mut d_blocked = mk_blocked_route_decision(&t, &request_id, &message, &block_reason);
                    d_blocked.clean_prompt = Some(prompt_attr);
                    emit_routing_decision(&d_blocked);
                    let card = cards::build_route_card(
                        &cards::RouteCardInfo {
                            title: "飞流 · 已命中绑定但未自动写入",
                            template: "orange",
                            project_name: Some(&proj_name),
                            task_label: Some(&task_display_label(&t)),
                            action: "continue_active",
                            reason: &message,
                            model_tier: t.model_tier.as_deref(),
                            model_id: t.model_id.as_deref(),
                            confidence: 1.0,
                            auto_execute: false,
                            block_reason: Some(&block_reason),
                            prompt_excerpt: &m.text,
                        },
                        None,
                        &request_id,
                    );
                    reply_card_safe(&cfg, &reply_to, &card, "绑定拦截提示").await;
                }
            }
            return;
        } else {
            // 目标任务已删除/不存在：清掉 stale 绑定回退 Dispatcher
            let new_list = {
                let mut g = rt().lock();
                g.bindings_cache.retain(|b| b.binding_key != binding_key);
                g.bindings_cache.clone()
            };
            let key_c = binding_key.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(dir) = config::feishu_dir_prod() {
                    let _ = config::remove_binding_in(&dir, &key_c);
                    let _ = config::save_bindings_in(&dir, &new_list);
                }
            })
            .await;
            {
            let mut g = rt().lock();
            note_activity_in(&mut g, "system", "绑定目标任务已不存在，已自动清理绑定并走 Dispatcher");
            }
        }
    }

    // 无绑定：调后端统一决策函数（Router 匹配用干净原文，执行 prompt 注入归属标记）
    let req = DispatchRequest {
        request_id: Some(request_id.clone()),
        prompt: m.text.clone(),
        project_id_hint: None,
        channel: Some("feishu".to_string()),
        followup_context: None,
    };
    match crate::dispatcher::dispatcher_decide(app.clone(), req).await {
        Ok(mut d) => {
            let clean_exec = d.clean_prompt.clone().unwrap_or_else(|| m.text.clone());
            d.clean_prompt = Some(format_prompt_with_attribution(&m.sender_open_id, &clean_exec));
            if let Some(tid) = d.task_id.as_deref() {
                let mut g = rt().lock();
                g.last_task_by_binding.insert(binding_key.clone(), tid.to_string());
                g.last_task_by_binding.insert(format!("last:{}", m.chat_id), tid.to_string());
            }
            route_decision_flow(&app, d, reply_to, &m.sender_open_id, &m.text, false).await;
        }
        Err(e) => {
            let card = cards::build_card_2(
                "飞流 · 路由决策失败",
                "red",
                &[format!("决策调用出错：{}\n\n请稍后重发，或加 `@项目名` 前缀明确目标项目。", clean_text(&e, 200))],
                vec![],
            );
            reply_card_safe(&cfg, &reply_to, &card, "路由错误卡").await;
        }
    }
}

fn mk_blocked_route_decision(t: &Task, request_id: &str, reason: &str, block_reason: &str) -> RouteDecision {
    RouteDecision {
        request_id: request_id.to_string(),
        action: "continue_active".to_string(),
        task_id: Some(t.id.clone()),
        project_id: Some(t.project_id.clone()),
        confidence: 1.0,
        reason: reason.to_string(),
        candidates: vec![],
        task_name: t.name.clone(),
        model_tier: t.model_tier.clone(),
        model_id: t.model_id.clone(),
        difficulty: None,
        risk: None,
        auto_execute: false,
        block_reason: Some(block_reason.to_string()),
        clean_prompt: None,
    }
}

// ── 卡片按钮回调（同步纯内存计算返回 toast，副作用非阻塞触发） ────────────────

fn toast_value(kind: &str, content: &str) -> String {
    json!({ "toast": { "type": kind, "content": content } }).to_string()
}

fn handle_card_action_sync_toast(app: &AppHandle, payload: &Value) -> Option<String> {
    let action = parse_card_action(payload)?;
    let now = now_ms();

    let outcome: Result<(String, Option<CardSideEffect>), String> = {
        let mut g = rt().lock();
        g.pending_confirm.retain(|_, v| v.expires_at > now);
        g.pending_delivery.retain(|_, v| v.expires_at > now);

        let original_sender = match action.action_type.as_str() {
            "confirm_route" | "ignore_route" => action
                .token
                .as_deref()
                .and_then(|t| g.pending_confirm.get(t).map(|p| p.sender_open_id.clone()))
                .unwrap_or_default(),
            "wrong_route" => action
                .request_id
                .as_deref()
                .and_then(|rid| g.pending_delivery.get(rid).map(|p| p.sender_open_id.clone()))
                .unwrap_or_default(),
            _ => String::new(),
        };

        if !can_click_card_action(&g.config_cache, &action.operator_open_id, &original_sender) {
            note_activity_in(&mut g, "system", "拦截非授权用户的卡片按钮点击");
            Err("无权限点击此卡片（需为白名单用户或发起人本人）".to_string())
        } else {
            match action.action_type.as_str() {
                "confirm_route" => {
                    let tok = action.token.clone().unwrap_or_default();
                    match g.pending_confirm.remove(&tok) {
                        Some(pr) if is_confirmable_decision(&pr.decision) => {
                            let d = pr.decision.clone();
                            note_activity_in(&mut g, "card_action", &format!("用户点击确认执行路由 {}", d.request_id));
                            let label = d.task_name.clone().unwrap_or_else(|| d.task_id.clone().unwrap_or_else(|| "新建会话".into()));
                            // 同步登记 pending_delivery 防后续 report 找不到
                            let target_label = label.clone();
                            g.pending_delivery.insert(
                                d.request_id.clone(),
                                PendingDelivery {
                                    reply_to: pr.reply_to.clone(),
                                    action: d.action.clone(),
                                    target_label,
                                    request_id: d.request_id.clone(),
                                    sender_open_id: pr.sender_open_id.clone(),
                                    last_progress_result: None,
                                    expires_at: now + PENDING_DELIVERY_TTL_MS,
                                },
                            );
                            Ok(("已确认，正在下发到分流执行".to_string(), Some(CardSideEffect::EmitConfirmed { decision: d, reply_to: pr.reply_to, label })))
                        }
                        _ => Ok(("该确认已过期或已处理，请重新发送需求".to_string(), None)),
                    }
                }
                "ignore_route" => {
                    if let Some(t) = &action.token {
                        g.pending_confirm.remove(t);
                    }
                    note_activity_in(&mut g, "card_action", "用户点击忽略路由建议");
                    Ok(("已忽略本次路由建议".to_string(), None))
                }
                "wrong_route" => {
                    if let Some(rid) = action.request_id.clone().filter(|r| validate_id_component(r).is_ok()) {
                        note_activity_in(&mut g, "feedback", &format!("用户点击「不是这个/纠正」requestId={rid}"));
                        Ok(("已记录纠错反馈（标为需改派），请在 分流总台调整目标或重新描述".to_string(), Some(CardSideEffect::WrongRoute { request_id: rid })))
                    } else {
                        Ok(("缺少 requestId，无法定位该次路由".to_string(), None))
                    }
                }
                _ => Ok(("未知卡片操作".to_string(), None)),
            }
        }
    };

    let app_c = app.clone();
    match outcome {
        Ok((msg, side_effect)) => {
            if let Some(se) = side_effect {
                let app2 = app_c.clone();
                tauri::async_runtime::spawn(async move {
                    match se {
                        CardSideEffect::WrongRoute { request_id } => {
                            let _ = crate::dispatcher::dispatcher_feedback(request_id, "reassign".to_string()).await;
                        }
                        CardSideEffect::EmitConfirmed { decision, reply_to, label } => {
                            let payload = FeishuDispatchEventPayload {
                                delivery_id: format!("dlv_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
                                request_id: decision.request_id.clone(),
                                decision: decision.clone(),
                                origin_channel: "feishu".to_string(),
                            };
                            if app2.emit("dispatcher:execute", &payload).is_ok() {
                                // 发送一张简短「已下发」卡告知目标；最终结果由 feishu_report_execution 回报
                                let cfg = rt().lock().config_cache.clone();
                                let target_label = label;
                                let card = cards::build_progress_card(
                                    cards::action_label_zh(&decision.action),
                                    &target_label,
                                    "已通过卡片按钮确认，已下发到飞流桌面端执行（最终结果稍后回复）。",
                                    &decision.request_id,
                                );
                                reply_card_safe(&cfg, &reply_to, &card, "确认后下发卡").await;
                            }
                        }
                    }
                });
            }
            let ttype = if msg.starts_with("无权限") { "warning" } else if msg.starts_with("已确认") || msg.starts_with("已记录") { "success" } else { "info" };
            Some(toast_value(ttype, &msg))
        }
        Err(msg) => Some(toast_value("warning", &msg)),
    }
}

enum CardSideEffect {
    WrongRoute { request_id: String },
    EmitConfirmed { decision: RouteDecision, reply_to: ReplyTarget, label: String },
}

// ── 连接 supervisor（endpoint 拉取 → WS → 断线退避重连；`watch` 立即关停） ────

fn stop_connection_inner() {
    let tx = rt().lock().shutdown_tx.take();
    if let Some(tx) = tx {
        let _ = tx.send(true);
    }
}

/// 统一经 Tauri 全局 async runtime 启动后台任务：不依赖调用线程已处于 Tokio 上下文，
/// 因此从 Tauri `setup` 同步主线程（`feishu::init` 自动连接）调用也不会 panic（`there is no reactor running`）。
pub(crate) fn spawn_supervisor<F, T>(fut: F) -> tauri::async_runtime::JoinHandle<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn(fut)
}

fn start_connection_inner(app: AppHandle, cfg: FeishuConfig) {
    stop_connection_inner();
    let (tx, mut rx) = tokio::sync::watch::channel(false);
    rt().lock().shutdown_tx = Some(tx);
    {
        let mut g = rt().lock();
        g.status.state = "connecting".to_string();
        g.status.detail = "正在请求飞书接入点…".to_string();
        g.status.last_error = None;
        g.status.connected_at = None;
    }

    spawn_supervisor(async move {
        let mut backoff_ms: u64 = 3_000;
        let mut pending_reconnect_notice = false;
        loop {
            if *rx.borrow() {
                break;
            }
            {
                let mut g = rt().lock();
                g.status.state = "connecting".to_string();
                g.status.detail = "正在获取飞书 WS 接入点与鉴权…".to_string();
            }

            let endpoint = match ws::fetch_ws_endpoint(&cfg).await {
                Ok(ep) => ep,
                Err(e) => {
                    {
                    let mut g = rt().lock();
                    g.status.state = "error".to_string();
                    g.status.last_error = Some(clean_text(&e, 200));
                    g.status.detail = format!("接入点请求失败，{backoff_ms}ms 后重试");
                    note_activity_in(&mut g, "error", &format!("WS 接入点失败：{}", clean_text(&e, 120)));
                    }
                    if wait_shutdown_or_timeout(&mut rx, backoff_ms).await {
                        break;
                    }
                    backoff_ms = (backoff_ms * 2).min(60_000);
                    continue;
                }
            };

            {
                let mut g = rt().lock();
                g.status.detail = "正在建立 WSS 长连接…".to_string();
            }

            let connect_fut = tokio_tungstenite::connect_async(&endpoint.url);
            let conn_res = tokio::select! {
                chg = rx.changed() => {
                    if chg.is_err() || *rx.borrow() { break; }
                    continue;
                }
                r = tokio::time::timeout(Duration::from_secs(20), connect_fut) => r,
            };
            let stream = match conn_res {
                Ok(Ok((s, _))) => s,
                Ok(Err(e)) => {
                    {
                    let mut g = rt().lock();
                    g.status.state = "error".to_string();
                    g.status.last_error = Some(clean_text(&e.to_string(), 160));
                    g.status.detail = format!("WSS 连接失败，{backoff_ms}ms 后重试");
                    }
                    if wait_shutdown_or_timeout(&mut rx, backoff_ms).await {
                        break;
                    }
                    backoff_ms = (backoff_ms * 2).min(60_000);
                    continue;
                }
                Err(_) => {
                    {
                    let mut g = rt().lock();
                    g.status.state = "error".to_string();
                    g.status.last_error = Some("WSS 握手超时（20s）".to_string());
                    }
                    if wait_shutdown_or_timeout(&mut rx, backoff_ms).await {
                        break;
                    }
                    backoff_ms = (backoff_ms * 2).min(60_000);
                    continue;
                }
            };

            let now = now_ms();
            let send_online_notice = {
                let mut g = rt().lock();
                let need = g.had_connected_once || pending_reconnect_notice;
                g.had_connected_once = true;
                g.status.state = "connected".to_string();
                g.status.connected_at = Some(now);
                g.status.last_error = None;
                g.status.detail = "长连接在线（仅 飞流 App 运行期间有效）".to_string();
                note_activity_in(&mut g, "system", &format!("飞书 WebSocket 已连接（service_id={}）", endpoint.service_id));
                need
            };
            pending_reconnect_notice = true;
            backoff_ms = (endpoint.reconnect_interval_sec * 1000).clamp(3_000, 120_000);

            // 离线/断线后重新上线补提示（B5：只提醒不重放执行；发给已有绑定关系的 chat 最多 3 个）
            if send_online_notice {
                let chats: Vec<String> = {
                    let g = rt().lock();
                    let mut seen: Vec<String> = Vec::new();
                    for b in &g.bindings_cache {
                        if !seen.contains(&b.chat_id) {
                            seen.push(b.chat_id.clone());
                        }
                        if seen.len() >= 3 {
                            break;
                        }
                    }
                    seen
                };
                let cfg_c = cfg.clone();
                for chat_id in chats {
                    let card = cards::build_card_2(
                        "飞流 · 飞书入口已重新上线",
                        "turquoise",
                        &["飞流已恢复长连接在线。断连/退出期间的消息不会自动补执行（B5 安全边界），如需处理请重新发送。权限审批仍只在飞流桌面端处理。".to_string()],
                        vec![],
                    );
                    if ws::reply_card_message(&cfg_c, "", &chat_id, false, &card).await.is_ok() {
                        bump_sent();
                    }
                }
            }

            let cfg_for_cbs = cfg.clone();
            let app_msg = app.clone();
            let app_card = app.clone();
            let cb = ws::WsLoopCallbacks {
                on_inbound_message: Arc::new(move |wrap| {
                    let app2 = app_msg.clone();
                    let _ = &cfg_for_cbs;
                    tokio::spawn(process_inbound_message(app2, wrap.message));
                }),
                on_card_action_sync_toast: Arc::new(move |v| handle_card_action_sync_toast(&app_card, v)),
            };

            let session_res = ws::run_ws_session(stream, &endpoint, cb, rx.clone(), now).await;
            if *rx.borrow() {
                // 正常手动关停/退出：写离线时刻供下次上线提示
                let dir_res = tokio::task::spawn_blocking(|| {
                    if let Ok(dir) = config::feishu_dir_prod() {
                        let mut st = config::load_local_state_in(&dir);
                        st.last_offline_ts = Some(now_ms());
                        let _ = config::save_local_state_in(&dir, &st);
                    }
                })
                .await;
                let _ = dir_res;
                break;
            }

            {
            let mut g = rt().lock();
            if let Some(err_s) = session_res.err() {
                g.status.last_error = Some(clean_text(&err_s, 160));
                note_activity_in(&mut g, "error", &format!("连接断开将重连：{}", clean_text(&err_s, 100)));
            } else {
                note_activity_in(&mut g, "system", "WS 连接关闭，准备自动重连");
            }
            g.status.reconnect_count = g.status.reconnect_count.saturating_add(1);
            g.status.state = "connecting".to_string();
            g.status.detail = "连接断开，准备自动重连（App 完全退出后不再响应）…".to_string();
            g.status.connected_at = None;
            }

            // 抖动 + 退避间隔，期间可被关停立即唤醒
            let jitter_ms = (now_ms() % (endpoint.reconnect_nonce_sec.max(1) as i64 * 1000)) as u64;
            let wait_ms = endpoint.reconnect_interval_sec * 1000;
            if wait_shutdown_or_timeout(&mut rx, (wait_ms + jitter_ms).min(60_000)).await {
                break;
            }
        }

        let mut g = rt().lock();
        g.status.connected_at = None;
        g.status.state = if g.config_cache.enabled { "disconnected".to_string() } else { "disabled".to_string() };
        g.status.detail = "长连接未运行（App 退出后不会响应飞书）".to_string();
    });
}

async fn wait_shutdown_or_timeout(rx: &mut tokio::sync::watch::Receiver<bool>, ms: u64) -> bool {
    if *rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(ms)) => false,
        _ = rx.changed() => *rx.borrow(),
    }
}

pub(crate) fn init(app: AppHandle) {
    let _ = APP_HANDLE.set(app.clone());
    let home = crate::platform::home_dir();
    let cfg = home.as_ref().map(|h| config::load_config_in(&config::feishu_dir_in(h))).unwrap_or_default();
    let bindings = home.as_ref().map(|h| config::load_bindings_in(&config::feishu_dir_in(h))).unwrap_or_default();
    let dedup_ids = home.as_ref().map(|h| config::load_dedup_ids_in(&config::feishu_dir_in(h))).unwrap_or_default();
    {
        let mut g = rt().lock();
        g.status.state = if cfg.enabled { "disconnected".into() } else { "disabled".into() };
        g.status.detail = if cfg.enabled { "已启用，准备自动连接" } else { "未启用（在设置中开启后连接）" }.to_string();
        g.config_cache = cfg.clone();
        g.bindings_cache = bindings;
        g.dedup = DedupSet::from_ids(dedup_ids, 2000);
    }
    if cfg.enabled && !cfg.app_id.trim().is_empty() && !cfg.app_secret.trim().is_empty() {
        start_connection_inner(app, cfg);
    }
}

pub(crate) fn shutdown() {
    stop_connection_inner();
    if let Ok(dir) = config::feishu_dir_prod() {
        let mut st = config::load_local_state_in(&dir);
        st.last_offline_ts = Some(now_ms());
        let _ = config::save_local_state_in(&dir, &st);
    }
}

// ── Tauri 命令 ────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FeishuSaveInput {
    pub app_id: String,
    pub app_secret: Option<String>,
    pub clear_app_secret: Option<bool>,
    pub domain: Option<String>,
    pub enabled: bool,
    pub allow_all_users_in_dm: bool,
    pub allowed_user_open_ids: Vec<String>,
    pub allowed_chat_ids: Vec<String>,
    /// 首次接入配置传 Some(true) 启用统一入口纯文本模式；None 兼容旧调用沿用原值
    #[serde(default)]
    pub unified_hub_mode: Option<bool>,
}

impl Default for FeishuSaveInput {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            app_secret: None,
            clear_app_secret: None,
            domain: None,
            enabled: false,
            allow_all_users_in_dm: false,
            allowed_user_open_ids: Vec::new(),
            allowed_chat_ids: Vec::new(),
            unified_hub_mode: None,
        }
    }
}

fn current_view() -> model::FeishuConfigView {
    let mut g = rt().lock();
    g.status.inflight_count = g.pending_delivery.len();
    let st = g.status.clone();
    g.config_cache.to_view(st)
}

#[tauri::command]
pub async fn feishu_get_config() -> Result<model::FeishuConfigView, String> {
    Ok(current_view())
}

#[tauri::command]
pub async fn feishu_save_config(app: AppHandle, input: FeishuSaveInput) -> Result<model::FeishuConfigView, String> {
    if let Some(d) = input.domain.as_deref() {
        if !model::is_valid_domain_input(d) {
            return Err("飞书域名仅支持官方 https://open.feishu.cn 或 https://open.larksuite.com".to_string());
        }
    }
    let app_id_clean = input.app_id.trim().to_string();
    if app_id_clean.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("App ID 不能包含空白或控制字符".to_string());
    }
    if input.enabled && app_id_clean.is_empty() {
        return Err("开启连接前请填写 App ID".to_string());
    }

    let new_cfg = tokio::task::spawn_blocking(move || -> Result<FeishuConfig, String> {
        let dir = config::feishu_dir_prod()?;
        ensure_private_dir(&dir)?;
        let old = config::load_config_in(&dir);
        let secret = if input.clear_app_secret.unwrap_or(false) {
            String::new()
        } else {
            input
                .app_secret
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or(old.app_secret)
        };
        let cfg = FeishuConfig {
            app_id: app_id_clean,
            app_secret: secret,
            domain: model::normalize_feishu_domain(&input.domain.unwrap_or(old.domain)),
            enabled: input.enabled,
            allow_all_users_in_dm: input.allow_all_users_in_dm,
            allowed_user_open_ids: clean_id_list(&input.allowed_user_open_ids),
            allowed_chat_ids: clean_id_list(&input.allowed_chat_ids),
            unified_hub_mode: input.unified_hub_mode.unwrap_or(old.unified_hub_mode),
        };
        if cfg.enabled && cfg.app_secret.is_empty() {
            return Err("开启连接前请填写 App Secret（或已保存的密钥仍在，若清空请重填）".to_string());
        }
        config::save_config_in(&dir, &cfg)?;
        Ok(cfg)
    })
    .await
    .map_err(|e| e.to_string())??;

    {
        let mut g = rt().lock();
        g.config_cache = new_cfg.clone();
    }
    // 锁外维护首次本人绑定窗口（不持 rt 锁调用 remote_hub，避免锁顺序交叉）
    if new_cfg.unified_hub_mode {
        if new_cfg.allowed_user_open_ids.is_empty() {
            crate::remote_hub::start_owner_bind_window("feishu");
        } else {
            crate::remote_hub::clear_owner_bind_window("feishu");
        }
    }
    if new_cfg.enabled {
        start_connection_inner(app, new_cfg);
    } else {
        stop_connection_inner();
        let mut g = rt().lock();
        g.status.state = "disabled".to_string();
        g.status.detail = "已关闭飞书远程入口".to_string();
        g.status.connected_at = None;
    }
    Ok(current_view())
}

#[tauri::command]
pub async fn feishu_connect(app: AppHandle) -> Result<model::FeishuConfigView, String> {
    let cfg = tokio::task::spawn_blocking(|| -> Result<FeishuConfig, String> {
        let dir = config::feishu_dir_prod()?;
        let mut cfg = config::load_config_in(&dir);
        if cfg.app_id.trim().is_empty() || cfg.app_secret.trim().is_empty() {
            return Err("请先保存 App ID 与 App Secret 再连接".to_string());
        }
        cfg.enabled = true;
        config::save_config_in(&dir, &cfg)?;
        Ok(cfg)
    })
    .await
    .map_err(|e| e.to_string())??;
    rt().lock().config_cache = cfg.clone();
    start_connection_inner(app, cfg);
    Ok(current_view())
}

#[tauri::command]
pub async fn feishu_disconnect() -> Result<model::FeishuConfigView, String> {
    stop_connection_inner();
    tokio::task::spawn_blocking(|| {
        if let Ok(dir) = config::feishu_dir_prod() {
            let mut cfg = config::load_config_in(&dir);
            cfg.enabled = false;
            let _ = config::save_config_in(&dir, &cfg);
            let mut st = config::load_local_state_in(&dir);
            st.last_offline_ts = Some(now_ms());
            let _ = config::save_local_state_in(&dir, &st);
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    {
        let mut g = rt().lock();
        g.config_cache.enabled = false;
        g.status.state = "disconnected".to_string();
        g.status.detail = "已手动断开连接（App 完全退出后同样不响应）".to_string();
        g.status.connected_at = None;
    }
    Ok(current_view())
}

#[tauri::command]
pub async fn feishu_test_connection(input: Option<FeishuSaveInput>) -> Result<Value, String> {
    let cfg = tokio::task::spawn_blocking(move || -> Result<FeishuConfig, String> {
        let old = config::feishu_dir_prod().map(|d| config::load_config_in(&d)).unwrap_or_default();
        let inp = input.unwrap_or_default();
        if let Some(d) = inp.domain.as_deref() {
            if !model::is_valid_domain_input(d) {
                return Err("域名仅支持官方 Feishu / Lark 域名".to_string());
            }
        }
        let app_id = if inp.app_id.trim().is_empty() { old.app_id } else { inp.app_id.trim().to_string() };
        let secret = inp.app_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or(old.app_secret);
        Ok(FeishuConfig { app_id, app_secret: secret, domain: model::normalize_feishu_domain(&inp.domain.unwrap_or(old.domain)), ..Default::default() })
    })
    .await
    .map_err(|e| e.to_string())??;

    if cfg.app_id.is_empty() || cfg.app_secret.is_empty() {
        return Ok(json!({ "ok": false, "stage": "credential", "error": "请先填写 App ID 与 App Secret（或先保存）" }));
    }
    let token_res = ws::fetch_tenant_token(&cfg).await;
    if let Err(e) = token_res {
        return Ok(json!({ "ok": false, "stage": "tenant_token", "error": e, "tips": "检查 App ID / App Secret 是否正确，应用是否为企业自建应用。" }));
    }
    match ws::fetch_ws_endpoint(&cfg).await {
        Ok(ep) => Ok(json!({
            "ok": true,
            "serviceId": ep.service_id,
            "pingIntervalSec": ep.ping_interval_sec,
            "message": "凭证与长连接接入点均校验通过！",
            "tips": "请确认飞书开发者后台已：① 添加「机器人」能力；② 事件订阅添加「接收消息 im.message.receive_v1」和「卡片回传交互 card.action.trigger」；③ 订阅方式选择「使用长连接接收事件」并发布应用版本。"
        })),
        Err(e) => Ok(json!({
            "ok": false,
            "stage": "ws_endpoint",
            "error": e,
            "tips": "App ID/Secret 有效，但长连接接入点未通过。请到飞书开发者后台「事件与回调 → 回调配置 → 订阅方式」先选「使用长连接接收回调」并保存（首次保存需本机长连接在线，可先保存设置点连接后再保存后台配置）。"
        })),
    }
}

#[tauri::command]
pub async fn feishu_report_execution(input: RecordExecutionInput) -> Result<bool, String> {
    let now = now_ms();
    let taken = {
        let mut g = rt().lock();
        g.pending_delivery.retain(|_, v| v.expires_at > now);
        let found = g.pending_delivery.get_mut(&input.request_id);
        match found {
            Some(p) => {
                let is_progress = is_progress_only_result(&input.action, &input.result);
                if is_progress && p.last_progress_result.as_deref() == Some(input.result.as_str()) {
                    None // 相同进度已回执过，不重复发
                } else {
                    p.last_progress_result = Some(input.result.clone());
                    let out = (p.reply_to.clone(), p.action.clone(), p.target_label.clone(), p.request_id.clone(), is_progress);
                    if !is_progress {
                        g.pending_delivery.remove(&input.request_id);
                    }
                    Some(out)
                }
            }
            None => None,
        }
    };
    let Some((reply_to, action, target_label, request_id, is_progress)) = taken else {
        return Ok(false); // 非飞书来源或已回执过的请求：忽略（桌面请求零开销返回）
    };

    let cfg = rt().lock().config_cache.clone();
    let detail = input.error.clone().or_else(|| {
        if let Some(q) = input.queue_position {
            Some(format!("当前排在第 {q} 位，目标会话空闲后自动发送"))
        } else {
            None
        }
    });
    let card = cards::build_final_card(&action, &input.result, &target_label, detail.as_deref(), &request_id);
    let kind_log = if is_progress { "排队进度回执" } else { "最终结果回执" };
    reply_card_safe(&cfg, &reply_to, &card, kind_log).await;
    Ok(true)
}

#[tauri::command]
pub async fn feishu_list_bindings() -> Result<Vec<FeishuBindingRecord>, String> {
    Ok(rt().lock().bindings_cache.clone())
}

#[tauri::command]
pub async fn feishu_unbind(binding_key: String) -> Result<Vec<FeishuBindingRecord>, String> {
    if binding_key.trim().is_empty() || binding_key.len() > 240 || binding_key.chars().any(|c| c.is_control()) {
        return Err("非法 bindingKey".to_string());
    }
    let next = {
        let mut g = rt().lock();
        g.bindings_cache.retain(|b| b.binding_key != binding_key);
        g.bindings_cache.clone()
    };
    let to_save = next.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let dir = config::feishu_dir_prod()?;
        config::save_bindings_in(&dir, &to_save)?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(next)
}

#[tauri::command]
pub async fn feishu_list_activity() -> Result<Vec<model::FeishuActivityItem>, String> {
    Ok(rt().lock().activities.iter().take(50).cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_spawn_works_without_ambient_tokio_context_like_setup() {
        // 普通 #[test] 同步线程默认没有 Tokio reactor 上下文，等价于 Tauri setup 主线程：
        // 裸 tokio::spawn 在这里必 panic（2026-12-25 启动崩溃根因），spawn_supervisor 必须正常工作。
        assert!(tokio::runtime::Handle::try_current().is_err(), "测试前提：当前线程无 ambient Tokio 上下文");
        let h = spawn_supervisor(async { 40_u32 + 2 });
        assert_eq!(tauri::async_runtime::block_on(h).unwrap(), 42);
        // supervisor task 内部再调 tokio::spawn（ws.rs 的 writer 与入站任务）也必须有真实 Tokio runtime
        let h2 = spawn_supervisor(async {
            let inner = tokio::spawn(async { 7_u32 });
            inner.await.unwrap()
        });
        assert_eq!(tauri::async_runtime::block_on(h2).unwrap(), 7);
    }

    fn fixture_task(id: &str, status: &str, session: Option<&str>) -> Task {
        Task {
            id: id.to_string(),
            project_id: "p1".to_string(),
            name: Some(format!("任务{id}")),
            prompt: format!("关于 {id} 的需求内容"),
            agent: "claude".to_string(),
            permission_mode: "auto_edit".to_string(),
            status: status.to_string(),
            created_at: 100,
            updated_at: Some(200),
            attention_requested_at: None,
            claude_session_id: session.map(str::to_string),
            claude_session_path: None,
            command: None,
            forked_from_session_id: None,
            starred: None,
            deleted: None,
            order: None,
            failure_reason: None,
            worktree_path: None,
            worktree_branch: None,
            worktree_repo: None,
            base_branch: None,
            worktree_discarded: None,
            additions: None,
            deletions: None,
            model_id: None,
            model_tier: None,
            collab_run_id: None,
            collab_role: None,
        }
    }

    #[test]
    fn confirmable_decision_matrix_and_progress_result_rules() {
        let mk = |action: &str, tid: Option<&str>, pid: Option<&str>| RouteDecision {
            request_id: "r".into(), action: action.into(), task_id: tid.map(str::to_string), project_id: pid.map(str::to_string),
            confidence: 0.9, reason: "t".into(), candidates: vec![], task_name: None, model_tier: None, model_id: None,
            difficulty: None, risk: None, auto_execute: false, block_reason: None, clean_prompt: None,
        };
        assert!(is_confirmable_decision(&mk("create_new", None, Some("p1"))));
        assert!(!is_confirmable_decision(&mk("create_new", None, None)));
        assert!(is_confirmable_decision(&mk("continue_active", Some("t1"), Some("p1"))));
        assert!(!is_confirmable_decision(&mk("continue_active", None, Some("p1"))));
        assert!(!is_confirmable_decision(&mk("clarify", None, None)));

        assert!(is_progress_only_result("continue_active", "queued"));
        assert!(is_progress_only_result("fork", "created"));
        assert!(!is_progress_only_result("create_new", "created"));
        assert!(!is_progress_only_result("continue_active", "sent"));
    }

    #[test]
    fn bound_route_respects_state_machine_hard_guards() {
        let t_idle = fixture_task("t1", "idle", Some("sid-1"));
        match plan_bound_route(&t_idle, "Nezha", "req_1", "需求") {
            BoundTargetPlan::Execute(d) => {
                assert_eq!(d.action, "continue_active");
                assert_eq!(d.task_id.as_deref(), Some("t1"));
                assert!(d.auto_execute);
            }
            _ => panic!("idle bound task should execute continue_active"),
        }

        let t_run = fixture_task("t1", "running", Some("sid-1"));
        assert!(matches!(plan_bound_route(&t_run, "Nezha", "req_1", "需求"), BoundTargetPlan::Execute(d) if d.action == "continue_active"));

        let t_done = fixture_task("t1", "done", Some("sid-1"));
        assert!(matches!(plan_bound_route(&t_done, "Nezha", "req_1", "需求"), BoundTargetPlan::Execute(d) if d.action == "resume_inactive"));

        let t_done_no_sess = fixture_task("t1", "done", None);
        assert!(matches!(plan_bound_route(&t_done_no_sess, "Nezha", "req_1", "需求"), BoundTargetPlan::Execute(d) if d.action == "create_new"));

        for st in ["input_required", "cancelled", "interrupted"] {
            let t = fixture_task("t1", st, Some("sid-1"));
            match plan_bound_route(&t, "Nezha", "req_1", "需求") {
                BoundTargetPlan::Blocked { block_reason, .. } => assert!(!block_reason.is_empty()),
                BoundTargetPlan::Execute(_) => panic!("{st} must never be auto-executed in bound mode"),
            }
        }
    }

    #[test]
    fn resolve_task_by_query_prefers_exact_id_and_ignores_deleted() {
        let mut t1 = fixture_task("t_1", "idle", Some("s"));
        t1.prompt = "修复登录页样式".into();
        t1.updated_at = Some(100);
        let mut t2 = fixture_task("t_2", "idle", Some("s"));
        t2.prompt = "修复登录页鉴权 bug".into();
        t2.updated_at = Some(300);
        let mut t3 = fixture_task("t_3", "idle", Some("s"));
        t3.prompt = "登录页鉴权老任务".into();
        t3.deleted = Some(true);
        let tasks = vec![t1, t2, t3];
        assert_eq!(resolve_task_by_query("t_1", &tasks).unwrap().id, "t_1");
        assert_eq!(resolve_task_by_query("鉴权", &tasks).unwrap().id, "t_2", "newest updated_at first and deleted ignored");
        assert!(resolve_task_by_query("老任务", &tasks).is_none());
    }

    #[tokio::test]
    async fn report_execution_for_non_feishu_request_returns_false_without_network() {
        let inp = crate::dispatcher::RecordExecutionInput {
            request_id: format!("desktop-req-{}", uuid::Uuid::new_v4()),
            action: "create_new".into(),
            result: "created".into(),
            target_task_id: None,
            target_project_id: None,
            duration_ms: None,
            queue_position: None,
            error: None,
            navigated: None,
            blocked_reason: None,
            elapsed_ms: None,
        };
        let handled = feishu_report_execution(inp).await.unwrap();
        assert!(!handled, "desktop-origin requestId must not trigger Feishu network call");
    }
}

/// 供统一远程入口中枢（remote_hub）发送纯文本回复到指定 chat_id。
pub(crate) async fn send_feishu_text_for_hub(chat_id: &str, text: &str) -> Result<(), String> {
    let cfg = {
        let c = rt().lock().config_cache.clone();
        if c.app_id.trim().is_empty() {
            config::feishu_dir_prod().map(|d| config::load_config_in(&d)).unwrap_or_default()
        } else {
            c
        }
    };
    ws::send_text_message(&cfg, chat_id, text).await
}

/// 供 `flow-tool` CLI / 工具调用：把本地图片或文件上传到飞书并作为原生图片/文件消息发出（非卡片，不需要卡片回调）。
/// `receive_id_type` 仅允许 `"chat_id"` 或 `"open_id"`（发给本人 `open_id` 会自动落到与该机器人的单聊）。
pub(crate) async fn send_feishu_media_for_tool(
    receive_id_type: &str,
    receive_id: &str,
    file_path: &str,
    caption: Option<&str>,
) -> Result<String, String> {
    let mut cfg = config::feishu_dir_prod().map(|d| config::load_config_in(&d)).unwrap_or_default();
    if cfg.app_id.trim().is_empty() {
        cfg = rt().lock().config_cache.clone();
    }
    if cfg.app_id.trim().is_empty() || cfg.app_secret.trim().is_empty() {
        return Err("飞书 App ID / App Secret 未配置（请在 设置 → 远程入口 配置飞书）".into());
    }
    media::send_media_to(&cfg, receive_id_type, receive_id, file_path, caption).await
}

/// 本人默认飞书 open_id（白名单锁定用户第一个，用于 `flow-tool` 默认发本人私聊）。
pub(crate) fn default_self_feishu_open_id() -> Option<String> {
    let cfg = config::feishu_dir_prod().map(|d| config::load_config_in(&d)).unwrap_or_default();
    cfg.allowed_user_open_ids.into_iter().find(|s| !s.trim().is_empty())
}

/// 供统一远程入口中枢下载飞书消息图片字节。
pub(crate) async fn download_feishu_image_for_hub(message_id: &str, file_key: &str) -> Result<Vec<u8>, String> {
    let cfg = config::feishu_dir_prod().map(|d| config::load_config_in(&d)).unwrap_or_default();
    ws::download_image_resource_bytes(&cfg, message_id, file_key).await
}

/// 返回内置飞书长连接状态快照（供统一远程状态视图展示，不含凭证）。
/// 非敏感配置标记：是否已填 App ID、用户白名单人数（供远程入口面板判断是否展示首次配置表单）。
pub(crate) fn feishu_hub_config_flags() -> (bool, usize) {
    let g = rt().lock();
    (!g.config_cache.app_id.trim().is_empty(), g.config_cache.allowed_user_open_ids.len())
}

pub(crate) fn feishu_connection_snapshot() -> (bool, String, String, Option<i64>, Option<i64>) {
    let g = rt().lock();
    let enabled = g.config_cache.enabled;
    let state = g.status.state.clone();
    (enabled, state, g.status.detail.clone(), g.status.last_inbound_at, g.status.connected_at)
}
