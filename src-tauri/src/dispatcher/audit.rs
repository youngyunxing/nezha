//! Dispatcher 审计：`recent.json` 环形快照（≤200 条，供总台秒读与 sticky 查询）与 telemetry 事件写入。
//! `recent.json` 只是可重建的派生视图；完整审计轨迹以 telemetry `routing.*` 事件流为准。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::autonomy::store::{truncate_chars, write_json_atomic};

use super::types::RouteDecision;

pub(crate) const RECENT_DECIDED: &str = "decided";
pub(crate) const RECENT_OK: &str = "executed_ok";
pub(crate) const RECENT_FAILED: &str = "executed_failed";
pub(crate) const RECENT_NEEDS_ATTENTION: &str = "needs_attention";
pub(crate) const RECENT_QUEUED: &str = "queued";
pub(crate) const RECENT_REJECTED: &str = "rejected";
pub(crate) const RECENT_SUPERSEDED: &str = "superseded";
pub(crate) const RECENT_EXPIRED: &str = "expired";
/// `decided` 状态超过 30 分钟未进入执行回报，读取视图按已过期收敛（避免旧待确认项永久挂前台）。
pub(crate) const RECENT_DECIDED_TTL_MS: i64 = 30 * 60 * 1000;
pub(crate) const RECENT_CAP: usize = 200;

static RECENT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn recent_lock() -> &'static Mutex<()> {
    RECENT_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecentDispatch {
    pub request_id: String,
    pub ts: i64,
    pub prompt_excerpt: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_project_id: Option<String>,
    pub status: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_reason: Option<String>,
    #[serde(default)]
    pub auto_execute: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

pub(crate) fn recent_status_for_result(result: &str) -> &'static str {
    match result {
        "failed" => RECENT_FAILED,
        "queued" => RECENT_QUEUED,
        "sent" | "resumed_with_prompt" | "created" => RECENT_OK,
        _ => RECENT_NEEDS_ATTENTION,
    }
}

/// 同 requestId 替换并置顶（幂等键去重），整体保持最新在前，最多保留 cap 条。
pub(crate) fn push_recent(
    list: &[RecentDispatch],
    item: RecentDispatch,
    cap: usize,
) -> Vec<RecentDispatch> {
    let mut out: Vec<RecentDispatch> = Vec::with_capacity(list.len() + 1);
    out.push(item.clone());
    for r in list {
        if r.request_id != item.request_id {
            out.push(r.clone());
        }
    }
    if out.len() > cap {
        out.truncate(cap);
    }
    out
}

pub(crate) fn recent_path() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    Ok(home.join(".nezha").join("dispatch").join("recent.json"))
}

pub(crate) fn load_recent_from(path: &Path) -> Vec<RecentDispatch> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub(crate) fn save_recent_to(path: &Path, items: &[RecentDispatch]) -> Result<(), String> {
    write_json_atomic(path, &items.to_vec())
}

fn effective_recent_channel(channel: Option<&str>) -> &str {
    channel.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("desktop")
}

/// 纯函数：同渠道写入新决策时，其它仍是 `decided` 的旧记录改为 `superseded`（同 requestId 与其它状态不动）。
pub(crate) fn mark_superseded_decided_for_channel(
    items: &mut [RecentDispatch],
    request_id: &str,
    channel: &str,
) {
    let ch = effective_recent_channel(Some(channel));
    for r in items.iter_mut() {
        if r.status == RECENT_DECIDED
            && r.request_id != request_id
            && effective_recent_channel(r.channel.as_deref()) == ch
        {
            r.status = RECENT_SUPERSEDED.to_string();
        }
    }
}

/// 纯函数：总台/快照读取视图收敛——仍为 `decided` 且超 TTL 未执行回报的条目标 `expired`（不改原切片）。
pub(crate) fn converge_recent_view(items: &[RecentDispatch], now_ms: i64) -> Vec<RecentDispatch> {
    items
        .iter()
        .map(|r| {
            let mut c = r.clone();
            if c.status == RECENT_DECIDED && now_ms.saturating_sub(c.ts) > RECENT_DECIDED_TTL_MS {
                c.status = RECENT_EXPIRED.to_string();
            }
            c
        })
        .collect()
}

pub(crate) fn recent_snapshot() -> Vec<RecentDispatch> {
    let raw = recent_path()
        .map(|p| load_recent_from(&p))
        .unwrap_or_default();
    converge_recent_view(&raw, chrono::Local::now().timestamp_millis())
}

pub(crate) fn record_decision_to_recent(
    decision: &RouteDecision,
    raw_prompt: &str,
    now_ms: i64,
    channel: &str,
) -> Result<(), String> {
    let _guard = recent_lock().lock();
    let path = recent_path()?;
    let mut cur = load_recent_from(&path);
    mark_superseded_decided_for_channel(&mut cur, &decision.request_id, channel);
    let excerpt = crate::telemetry::redact::redact_text(raw_prompt.trim());
    let (prompt_excerpt, _) = truncate_chars(&excerpt, 200);
    let item = RecentDispatch {
        request_id: decision.request_id.clone(),
        ts: now_ms,
        prompt_excerpt,
        action: decision.action.clone(),
        target_task_id: decision.task_id.clone(),
        target_project_id: decision.project_id.clone(),
        status: RECENT_DECIDED.to_string(),
        reason: decision.reason.chars().take(200).collect(),
        block_reason: decision.block_reason.clone(),
        auto_execute: decision.auto_execute,
        channel: Some(channel.to_string()),
    };
    let next = push_recent(&cur, item, RECENT_CAP);
    save_recent_to(&path, &next)
}

pub(crate) fn update_recent_execution(
    request_id: &str,
    result: &str,
    target_task_id: Option<&str>,
    target_project_id: Option<&str>,
) -> Result<(), String> {
    let _guard = recent_lock().lock();
    let path = recent_path()?;
    let mut cur = load_recent_from(&path);
    if let Some(item) = cur.iter_mut().find(|r| r.request_id == request_id) {
        item.status = recent_status_for_result(result).to_string();
        if let Some(t) = target_task_id {
            item.target_task_id = Some(t.to_string());
        }
        if let Some(p) = target_project_id {
            item.target_project_id = Some(p.to_string());
        }
    }
    save_recent_to(&path, &cur)
}

pub(crate) fn mark_recent_rejected(request_id: &str) -> Result<(), String> {
    let _guard = recent_lock().lock();
    let path = recent_path()?;
    let mut cur = load_recent_from(&path);
    if let Some(item) = cur.iter_mut().find(|r| r.request_id == request_id) {
        item.status = RECENT_REJECTED.to_string();
    }
    save_recent_to(&path, &cur)
}

fn insert_opt(map: &mut serde_json::Map<String, serde_json::Value>, key: &str, v: Option<&str>) {
    if let Some(s) = v.filter(|s| !s.is_empty()) {
        map.insert(key.to_string(), serde_json::Value::String(s.to_string()));
    }
}

pub(crate) fn emit_decision_telemetry(
    decision: &RouteDecision,
    candidate_count: usize,
    explicit_rule: Option<&str>,
    router_model: Option<&str>,
    latency_ms: u64,
    channel: &str,
) {
    let mut map = serde_json::Map::new();
    map.insert("requestId".into(), serde_json::Value::String(decision.request_id.clone()));
    map.insert("channel".into(), serde_json::Value::String(if channel.trim().is_empty() { "desktop" } else { channel }.into()));
    map.insert("candidateCount".into(), serde_json::json!(candidate_count));
    map.insert("chosenAction".into(), serde_json::Value::String(decision.action.clone()));
    map.insert("confidence".into(), serde_json::json!(decision.confidence));
    map.insert(
        "outcome".into(),
        serde_json::Value::String(if decision.auto_execute { "auto".into() } else { "confirm".into() }),
    );
    insert_opt(&mut map, "targetTaskId", decision.task_id.as_deref());
    insert_opt(&mut map, "targetProjectId", decision.project_id.as_deref());
    insert_opt(&mut map, "modelTier", decision.model_tier.as_deref());
    insert_opt(&mut map, "modelId", decision.model_id.as_deref());
    insert_opt(&mut map, "routerModel", router_model);
    insert_opt(&mut map, "explicitRule", explicit_rule);
    insert_opt(&mut map, "blockReason", decision.block_reason.as_deref());
    if let Some(d) = decision.difficulty {
        map.insert("difficulty".into(), serde_json::json!(d));
    }
    insert_opt(&mut map, "risk", decision.risk.as_deref());
    map.insert("latencyMs".into(), serde_json::json!(latency_ms));
    crate::telemetry::emit(
        "routing.decision",
        decision.task_id.as_deref(),
        decision.project_id.as_deref(),
        None,
        "dispatcher",
        serde_json::Value::Object(map),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatcher::types::RouteCandidate;

    fn item(id: &str, ts: i64) -> RecentDispatch {
        RecentDispatch {
            request_id: id.to_string(),
            ts,
            prompt_excerpt: "测试摘要".to_string(),
            action: "create_new".to_string(),
            target_task_id: Some(format!("t-{id}")),
            target_project_id: Some("p1".to_string()),
            status: RECENT_DECIDED.to_string(),
            reason: "测试".to_string(),
            block_reason: None,
            auto_execute: false,
            channel: Some("desktop".to_string()),
        }
    }

    #[test]
    fn recent_ring_caps_at_200_and_keeps_newest_first() {
        let mut list = Vec::new();
        for i in 0..205 {
            list = push_recent(&list, item(&format!("r{i}"), i), RECENT_CAP);
        }
        assert_eq!(list.len(), 200);
        assert_eq!(list[0].request_id, "r204");
        assert_eq!(list[199].request_id, "r5", "oldest 5 items (r0..r4) pushed out");
    }

    #[test]
    fn stale_decided_superseded_by_same_channel_new_decision_and_expired_by_ttl() {
        let now = 10_000_000i64;
        let mut list = vec![
            item("old-desk", now - 60_000),
            item("old-desk-legacy-none-ch", now - 50_000),
            item("old-feishu", now - 40_000),
            item("done-ok", now - 30_000),
            item("expired-dec", now - RECENT_DECIDED_TTL_MS - 1),
        ];
        list[1].channel = None; // 旧版未落 channel 的记录归 desktop
        list[2].channel = Some("feishu".into());
        list[3].status = RECENT_OK.into();
        list[4].channel = Some("wechat".into());

        mark_superseded_decided_for_channel(&mut list, "new-desk", "desktop");
        assert_eq!(list[0].status, RECENT_SUPERSEDED, "同 desktop 旧 decided 被新决策取代");
        assert_eq!(list[1].status, RECENT_SUPERSEDED, "无 channel 旧记录视为 desktop 一并取代");
        assert_eq!(list[2].status, RECENT_DECIDED, "不同 channel 的 feishu 待确认不受桌面新决策影响");
        assert_eq!(list[3].status, RECENT_OK, "已执行成功记录绝不改成 superseded");
        assert_eq!(list[4].status, RECENT_DECIDED, "旧 decided 未被本次取代时保持原样，过期交由读取视图收敛");

        // 纯视图过期收敛：超 30min 的 decided → expired，其它状态不变；原切片不被改写
        let view = converge_recent_view(&list, now);
        assert_eq!(view[4].status, RECENT_EXPIRED);
        assert_eq!(view[2].status, RECENT_DECIDED, "feishu 未满 30min 不提前过期");
        assert_eq!(view[3].status, RECENT_OK);
        assert_eq!(list[4].status, RECENT_DECIDED, "纯视图函数不改原数组");

        // sticky 只认 executed_ok，不受 superseded/expired 影响
        let valid = std::collections::HashSet::from(["t-old-desk".to_string()]);
        assert_eq!(
            crate::dispatcher::sticky::find_sticky_target(&view, "继续", now, &valid, 300_000),
            None,
            "被取代的旧 decided 绝不会成为 sticky 目标"
        );
    }

    #[test]
    fn corrupt_recent_json_returns_empty_without_panic() {
        let tmp = crate::autonomy::store::test_support::temp_dir("recent-corrupt");
        let p = tmp.path.join("recent.json");
        fs::write(&p, "{not json").unwrap();
        assert!(load_recent_from(&p).is_empty());
        assert_eq!(fs::read_to_string(&p).unwrap(), "{not json");
        assert!(load_recent_from(&tmp.path.join("missing.json")).is_empty());

        let list = vec![item("a", 1), item("b", 2)];
        save_recent_to(&p, &list).unwrap();
        assert_eq!(load_recent_from(&p), list);
    }

    #[test]
    fn push_recent_is_idempotent_by_request_id() {
        let base = vec![item("r1", 10), item("r2", 20)];
        let updated = push_recent(&base, item("r2", 30), 200);
        assert_eq!(updated.len(), 2);
        assert_eq!(updated[0].request_id, "r2");
        assert_eq!(updated[0].ts, 30, "same requestId updated to latest content");
        assert_eq!(updated[1].request_id, "r1");
    }

    #[test]
    fn recent_status_mapping_and_decision_serde_camelcase_match_ts() {
        assert_eq!(recent_status_for_result("sent"), RECENT_OK);
        assert_eq!(recent_status_for_result("created"), RECENT_OK);
        assert_eq!(recent_status_for_result("queued"), RECENT_QUEUED);
        assert_eq!(recent_status_for_result("failed"), RECENT_FAILED);
        // 文档 observability-log.md §4.2 定义的 8 种 result 全部有明确映射，绝不把失败/拦截算作成功
        assert_eq!(recent_status_for_result("resumed_with_prompt"), RECENT_OK);
        assert_eq!(recent_status_for_result("blocked_input_required"), RECENT_NEEDS_ATTENTION);
        assert_eq!(recent_status_for_result("need_trust"), RECENT_NEEDS_ATTENTION);
        assert_eq!(recent_status_for_result("need_reconnect"), RECENT_NEEDS_ATTENTION);

        // ㉗ 全字段填充序列化后，JSON key 集合与 src/types.ts RouteDecision 接口字段完全一致
        let full = RouteDecision {
            request_id: "r".into(),
            action: "continue_active".into(),
            task_id: Some("t".into()),
            project_id: Some("p".into()),
            confidence: 0.9,
            reason: "r".into(),
            candidates: vec![RouteCandidate {
                task_id: Some("t".into()),
                project_id: Some("p".into()),
                score: 1.0,
                reason: Some("c".into()),
            }],
            task_name: Some("n".into()),
            model_tier: Some("fast".into()),
            model_id: Some("m".into()),
            difficulty: Some(2),
            risk: Some("low".into()),
            auto_execute: true,
            block_reason: Some("b".into()),
            clean_prompt: Some("干净需求".into()),
        };
        let v = serde_json::to_value(&full).unwrap();
        let mut rust_keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        rust_keys.sort();
        assert!(v.get("autoExecute").is_some() && v.get("blockReason").is_some());
        assert!(!v.to_string().contains("auto_execute"));

        // 严格抠出 TS `RouteDecision` 接口块里的字段名集合做精确集合比对
        let ts_src = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../src/types.ts"));
        let start = ts_src.find("export interface RouteDecision {").expect("TS RouteDecision");
        let block = &ts_src[start..];
        let end = block.find("\n}").expect("TS RouteDecision closing brace");
        let mut ts_fields: Vec<String> = block[..end]
            .lines()
            .filter_map(|line| {
                let t = line.trim();
                let name: String = t.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                if name.is_empty() || t.starts_with("//") || t.starts_with('*') {
                    return None;
                }
                let rest = t[name.len()..].trim_start();
                let rest = rest.strip_prefix('?').unwrap_or(rest).trim_start();
                rest.starts_with(':').then_some(name)
            })
            .collect();
        ts_fields.sort();
        assert_eq!(rust_keys, ts_fields, "RouteDecision Rust JSON keys must equal TS interface fields");
    }
}
