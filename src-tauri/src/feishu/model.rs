//! 飞书配置、事件与卡片纯解析/纯策略函数（零网络零磁盘，全部可单测）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::autonomy::store::{truncate_chars, validate_id_component};

pub(crate) const DEFAULT_FEISHU_DOMAIN: &str = "https://open.feishu.cn";
pub(crate) const LARK_DOMAIN: &str = "https://open.larksuite.com";

/// 域名硬白名单：只准官方 Feishu / Lark 开放接口域名，防篡改配置把 AppSecret 发到任意域名。
pub(crate) fn normalize_feishu_domain(raw: &str) -> String {
    let t = raw.trim().trim_end_matches('/');
    if t.eq_ignore_ascii_case(LARK_DOMAIN) {
        LARK_DOMAIN.to_string()
    } else {
        DEFAULT_FEISHU_DOMAIN.to_string()
    }
}

pub(crate) fn is_valid_domain_input(raw: &str) -> bool {
    let t = raw.trim().trim_end_matches('/').to_lowercase();
    t.is_empty() || t == DEFAULT_FEISHU_DOMAIN || t == LARK_DOMAIN
}

fn default_domain() -> String {
    DEFAULT_FEISHU_DOMAIN.to_string()
}

/// 私有落盘 `~/.nezha/channels/feishu/config.json`（0600，绝不进 `AppSettings` 与日志）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeishuConfig {
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub app_secret: String,
    #[serde(default = "default_domain")]
    pub domain: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub allow_all_users_in_dm: bool,
    #[serde(default)]
    pub allowed_user_open_ids: Vec<String>,
    #[serde(default)]
    pub allowed_chat_ids: Vec<String>,
    /// true 时入站消息直接进 remote_hub 统一入口（纯文本收发与文字权限审批，不走旧 /bind 与按钮确认卡）
    #[serde(default)]
    pub unified_hub_mode: bool,
}

impl Default for FeishuConfig {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            app_secret: String::new(),
            domain: default_domain(),
            enabled: false,
            allow_all_users_in_dm: false,
            allowed_user_open_ids: Vec::new(),
            allowed_chat_ids: Vec::new(),
            unified_hub_mode: false,
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeishuStatusView {
    pub state: String, // disabled | disconnected | connecting | connected | error
    pub detail: String,
    pub connected_at: Option<i64>,
    pub last_inbound_at: Option<i64>,
    pub last_error: Option<String>,
    pub received_count: u64,
    pub sent_count: u64,
    pub deduped_count: u64,
    pub skipped_offline_count: u64,
    pub reconnect_count: u64,
    pub inflight_count: usize,
}

impl Default for FeishuStatusView {
    fn default() -> Self {
        Self {
            state: "disconnected".into(),
            detail: "未连接".into(),
            connected_at: None,
            last_inbound_at: None,
            last_error: None,
            received_count: 0,
            sent_count: 0,
            deduped_count: 0,
            skipped_offline_count: 0,
            reconnect_count: 0,
            inflight_count: 0,
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeishuConfigView {
    pub app_id: String,
    pub has_app_secret: bool,
    pub app_secret_masked: String,
    pub domain: String,
    pub enabled: bool,
    pub allow_all_users_in_dm: bool,
    pub allowed_user_open_ids: Vec<String>,
    pub allowed_chat_ids: Vec<String>,
    pub status: FeishuStatusView,
}

pub(crate) fn mask_secret(secret: &str) -> String {
    if secret.is_empty() {
        return String::new();
    }
    let tail: String = secret.chars().rev().take(4).collect::<String>().chars().rev().collect();
    format!("****{tail}")
}

impl FeishuConfig {
    pub(crate) fn to_view(&self, status: FeishuStatusView) -> FeishuConfigView {
        FeishuConfigView {
            app_id: self.app_id.clone(),
            has_app_secret: !self.app_secret.is_empty(),
            app_secret_masked: mask_secret(&self.app_secret),
            domain: self.domain.clone(),
            enabled: self.enabled,
            allow_all_users_in_dm: self.allow_all_users_in_dm,
            allowed_user_open_ids: self.allowed_user_open_ids.clone(),
            allowed_chat_ids: self.allowed_chat_ids.clone(),
            status,
        }
    }
}

pub(crate) fn clean_id_list(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in raw {
        let t = item.trim();
        if t.is_empty() || t.len() > 128 || t.chars().any(|c| c.is_control() || c.is_whitespace()) {
            continue;
        }
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
        if out.len() >= 500 {
            break;
        }
    }
    out
}

/// 白名单 fail-closed：用户须命中 `allowed_user_open_ids`（或开启 `allow_all_users_in_dm` 的单聊）；群消息在配置群白名单时也须命中。
pub(crate) fn check_sender_allowed(cfg: &FeishuConfig, open_id: &str, chat_type: &str, chat_id: &str) -> Result<(), String> {
    if open_id.trim().is_empty() {
        return Err("无法识别发送者 open_id".to_string());
    }
    let is_dm = chat_type == "p2p";
    let user_ok = cfg.allowed_user_open_ids.iter().any(|u| u == open_id)
        || (is_dm && cfg.allow_all_users_in_dm);
    if !user_ok {
        return Err("发送者不在用户白名单内".to_string());
    }
    if !is_dm && !cfg.allowed_chat_ids.is_empty() && !cfg.allowed_chat_ids.iter().any(|c| c == chat_id) {
        return Err("群 chat_id 不在群白名单内".to_string());
    }
    Ok(())
}

pub(crate) fn can_click_card_action(cfg: &FeishuConfig, operator_open_id: &str, original_sender_open_id: &str) -> bool {
    if operator_open_id.is_empty() {
        return false;
    }
    if cfg.allowed_user_open_ids.iter().any(|u| u == operator_open_id) {
        return true;
    }
    cfg.allow_all_users_in_dm && operator_open_id == original_sender_open_id
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EndpointInfo {
    pub url: String,
    pub service_id: i32,
    pub ping_interval_sec: u64,
    pub reconnect_interval_sec: u64,
    pub reconnect_nonce_sec: u64,
    pub reconnect_count: i64,
}

pub(crate) fn parse_query_param(url: &str, key: &str) -> Option<String> {
    let q = url.split_once('?').map(|(_, rest)| rest)?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.replace('+', " "));
            }
        }
    }
    None
}

pub(crate) fn parse_endpoint_response(body: &str) -> Result<EndpointInfo, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("endpoint 响应不是合法 JSON：{e}"))?;
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("飞书 WS endpoint 返回错误 code={code}：{}", clean_text(msg, 200)));
    }
    let data = v.get("data").ok_or_else(|| "endpoint 响应缺少 data".to_string())?;
    let url = data.get("URL").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if !url.starts_with("wss://") {
        return Err("endpoint 返回的 URL 非 wss://，拒绝连接".to_string());
    }
    let service_id = parse_query_param(&url, "service_id")
        .and_then(|s| s.parse::<i32>().ok())
        .ok_or_else(|| "endpoint URL 缺少合法 service_id 参数".to_string())?;
    let _ = parse_query_param(&url, "device_id");
    let cfg = data.get("ClientConfig").unwrap_or(&Value::Null);
    let read_u = |keys: &[&str], fallback: u64| -> u64 {
        for k in keys {
            if let Some(n) = cfg.get(*k).and_then(Value::as_u64) {
                return n;
            }
        }
        fallback
    };
    let reconnect_count = cfg
        .get("ReconnectCount")
        .or_else(|| cfg.get("reconnectCount"))
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    Ok(EndpointInfo {
        url,
        service_id,
        ping_interval_sec: read_u(&["PingInterval", "pingInterval"], 120).clamp(5, 600),
        reconnect_interval_sec: read_u(&["ReconnectInterval", "reconnectInterval"], 120).clamp(3, 600),
        reconnect_nonce_sec: read_u(&["ReconnectNonce", "reconnectNonce"], 30).clamp(0, 300),
        reconnect_count,
    })
}

pub(crate) fn parse_pong_ping_interval_sec(payload: &[u8]) -> Option<u64> {
    if payload.is_empty() {
        return None;
    }
    let v: Value = serde_json::from_slice(payload).ok()?;
    let n = v
        .get("PingInterval")
        .or_else(|| v.get("pingInterval"))
        .and_then(Value::as_u64)?;
    Some(n.clamp(5, 600))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TenantToken {
    pub token: String,
    pub expire_sec: u64,
}

pub(crate) fn parse_tenant_token_response(body: &str) -> Result<TenantToken, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("token 响应解析失败：{e}"))?;
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("获取 tenant_access_token 失败 code={code}：{}", clean_text(msg, 160)));
    }
    let token = v.get("tenant_access_token").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if token.is_empty() {
        return Err("tenant_access_token 为空".to_string());
    }
    let expire_sec = v.get("expire").and_then(Value::as_u64).unwrap_or(7200).max(60);
    Ok(TenantToken { token, expire_sec })
}

pub(crate) fn clean_text(raw: &str, max: usize) -> String {
    let filtered: String = raw.chars().filter(|c| !c.is_control() || *c == ' ').collect();
    let redacted = crate::telemetry::redact::redact_text(&filtered);
    truncate_chars(redacted.trim(), max).0
}

/// 飞书 message.create_time 是毫秒字符串，`header.create_time` 是微秒字符串——按位数归一为毫秒。
pub(crate) fn parse_event_time_ms(raw: Option<&str>, fallback_now_ms: i64) -> i64 {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else { return fallback_now_ms };
    match s.parse::<i64>() {
        Ok(n) if n <= 0 => fallback_now_ms,
        Ok(n) if n >= 100_000_000_000_000_000 => n / 1_000_000, // 纳秒 → 毫秒（≥1e17）
        Ok(n) if n >= 100_000_000_000_000 => n / 1_000, // 微秒 → 毫秒（1e14..1e17）
        Ok(n) if n >= 100_000_000_000 => n, // 已是毫秒（1e11..1e14）
        Ok(n) => n.saturating_mul(1000), // 秒 → 毫秒
        Err(_) => fallback_now_ms,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InboundMessage {
    pub message_id: String,
    pub chat_id: String,
    pub chat_type: String,
    pub thread_id: Option<String>,
    pub root_id: Option<String>,
    pub sender_open_id: String,
    pub sender_type: String,
    pub message_type: String,
    pub text: String,
    pub image_keys: Vec<String>,
    pub create_time_ms: i64,
}

/// 提取飞书图片消息（`image`）或富文本（`post`）中的 `image_key` 列表（去重、最多 8 个）。
pub(crate) fn extract_image_keys(message_type: &str, content_raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Ok(v) = serde_json::from_str::<Value>(content_raw) else { return out };
    let mut push_key = |k: Option<&Value>| {
        if let Some(s) = k.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty() && !s.contains('"') && s.len() < 200) {
            let s = s.to_string();
            if !out.contains(&s) && out.len() < 8 {
                out.push(s);
            }
        }
    };
    if message_type == "image" {
        push_key(v.get("image_key"));
        return out;
    }
    if message_type == "post" {
        if let Some(paragraphs) = v.get("content").and_then(Value::as_array) {
            for p in paragraphs.iter().take(30) {
                if let Some(runs) = p.as_array() {
                    for r in runs {
                        if r.get("tag").and_then(Value::as_str) == Some("img") {
                            push_key(r.get("image_key"));
                        }
                    }
                }
            }
        }
    }
    out
}

fn extract_text_content(message_type: &str, content_raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(content_raw).ok()?;
    if message_type == "text" {
        return v.get("text").and_then(Value::as_str).map(str::to_string);
    }
    if message_type == "post" {
        let mut parts: Vec<String> = Vec::new();
        if let Some(paragraphs) = v.get("content").and_then(Value::as_array) {
            for p in paragraphs.iter().take(30) {
                if let Some(runs) = p.as_array() {
                    let line: String = runs
                        .iter()
                        .filter_map(|r| {
                            let tag = r.get("tag").and_then(Value::as_str).unwrap_or("");
                            if tag == "text" || tag == "a" {
                                r.get("text").and_then(Value::as_str)
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    if !line.trim().is_empty() {
                        parts.push(line);
                    }
                }
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

pub(crate) fn clean_group_mentions(text: &str) -> String {
    // 去掉飞书机器人提及占位 `@_user_1` / `@_all`（防被当成 `@项目`）
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("@_") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        if after.starts_with("user_") {
            let tail = &after["user_".len()..];
            let token_len: usize = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .map(char::len_utf8)
                .sum();
            rest = &after["user_".len() + token_len..];
        } else if after.starts_with("all") {
            rest = &after[3..];
        } else {
            out.push_str("@_");
            rest = after;
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ").trim().to_string()
}

pub(crate) fn parse_message_receive_event(v: &Value, now_ms: i64) -> Option<InboundMessage> {
    if let Some(et) = v.get("header").and_then(|h| h.get("event_type")).and_then(Value::as_str) {
        if et != "im.message.receive_v1" {
            return None;
        }
    } else {
        return None; // 只认 schema 2.0 事件（长连接 `im.message.receive_v1` 事件版本即 v2.0）
    }
    let event = v.get("event")?;
    let msg = event.get("message")?;
    let sender = event.get("sender")?;
    let sender_type = sender.get("sender_type").and_then(Value::as_str).unwrap_or("user").to_string();
    // 防自循环：机器人/app 发来的消息一律不处理
    if sender_type != "user" {
        return None;
    }
    let message_id = msg.get("message_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let chat_id = msg.get("chat_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if message_id.is_empty() || chat_id.is_empty() || validate_id_component(&message_id).is_err() {
        return None;
    }
    let sender_open_id = sender
        .get("sender_id")
        .and_then(|s| s.get("open_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if sender_open_id.is_empty() {
        return None;
    }
    let chat_type = msg.get("chat_type").and_then(Value::as_str).unwrap_or("p2p").to_string();
    let thread_id = msg
        .get("thread_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            msg.get("root_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let root_id = msg.get("root_id").and_then(Value::as_str).map(str::to_string);
    let message_type = msg.get("message_type").and_then(Value::as_str).unwrap_or("text").to_string();
    let content_raw = msg.get("content").and_then(Value::as_str).unwrap_or("{}");
    let image_keys = extract_image_keys(&message_type, content_raw);
    let raw_text_opt = extract_text_content(&message_type, content_raw);
    let raw_text = raw_text_opt.unwrap_or_default();
    let cleaned = if chat_type == "group" { clean_group_mentions(&raw_text) } else { raw_text.trim().to_string() };
    if cleaned.trim().is_empty() && image_keys.is_empty() {
        return None;
    }
    let create_time_ms = parse_event_time_ms(msg.get("create_time").and_then(Value::as_str), now_ms);
    Some(InboundMessage {
        message_id,
        chat_id,
        chat_type,
        thread_id,
        root_id,
        sender_open_id,
        sender_type,
        message_type,
        text: clean_text(&cleaned, 6_000),
        image_keys,
        create_time_ms,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CardAction {
    pub operator_open_id: String,
    pub action_type: String,
    pub token: Option<String>,
    pub request_id: Option<String>,
    pub chat_id: Option<String>,
    pub open_message_id: Option<String>,
}

pub(crate) fn parse_card_action(v: &Value) -> Option<CardAction> {
    let et = v.get("header").and_then(|h| h.get("event_type")).and_then(Value::as_str)?;
    if et != "card.action.trigger" {
        return None;
    }
    let event = v.get("event")?;
    let operator_open_id = event.get("operator")?.get("open_id")?.as_str()?.trim().to_string();
    if operator_open_id.is_empty() {
        return None;
    }
    let action = event.get("action")?;
    let value = action.get("value").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    let action_type = value.get("action").and_then(Value::as_str).unwrap_or("").to_string();
    if action_type.is_empty() {
        return None;
    }
    let token = value.get("token").and_then(Value::as_str).map(str::to_string).filter(|s| !s.is_empty());
    let request_id = value.get("requestId").and_then(Value::as_str).map(str::to_string).filter(|s| !s.is_empty());
    let ctx = event.get("context").unwrap_or(&Value::Null);
    let chat_id = ctx
        .get("open_chat_id")
        .or_else(|| ctx.get("chat_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let open_message_id = ctx.get("open_message_id").and_then(Value::as_str).map(str::to_string);
    Some(CardAction { operator_open_id, action_type, token, request_id, chat_id, open_message_id })
}

pub(crate) fn short_sender_label(open_id: &str) -> String {
    if open_id.starts_with("ou_") {
        open_id.chars().take(9).collect()
    } else {
        open_id.chars().take(12).collect()
    }
}

pub(crate) fn format_prompt_with_attribution(sender_open_id: &str, clean_text: &str) -> String {
    if clean_text.starts_with("[from: ") {
        return clean_text.to_string();
    }
    format!("[from: {}]\n{}", short_sender_label(sender_open_id), clean_text.trim())
}

/// 绑定 key 纯函数：单聊 `p2p:<chat_id>`；群话题 `thread:<thread_id>`（无 `thread_id` 回退 `root_id` 已合并入字段）；
/// 无话题群 `gs:<chat_id>:<sender_open_id>` 按发送者在群内隔离上下文。
pub(crate) fn binding_key_for_message(m: &InboundMessage) -> String {
    if m.chat_type == "p2p" {
        format!("p2p:{}", m.chat_id)
    } else if let Some(tid) = m.thread_id.as_deref().filter(|s| !s.is_empty()) {
        format!("thread:{tid}")
    } else {
        format!("gs:{}:{}", m.chat_id, m.sender_open_id)
    }
}

pub(crate) fn is_offline_backlog_message(create_time_ms: i64, connected_at_ms: i64) -> bool {
    create_time_ms > 0 && connected_at_ms.saturating_sub(create_time_ms) > 60_000
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeishuBindingRecord {
    pub binding_key: String,
    pub task_id: String,
    pub project_id: String,
    pub label: String,
    pub chat_id: String,
    pub updated_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_cfg() -> FeishuConfig {
        FeishuConfig { app_id: "cli_test".into(), app_secret: "secret-value-123456".into(), enabled: true, ..Default::default() }
    }

    #[test]
    fn domain_whitelist_and_secret_masking() {
        assert_eq!(normalize_feishu_domain("https://evil.example.com"), DEFAULT_FEISHU_DOMAIN);
        assert_eq!(normalize_feishu_domain("https://open.larksuite.com/"), LARK_DOMAIN);
        assert!(is_valid_domain_input("https://open.feishu.cn/"));
        assert!(!is_valid_domain_input("http://127.0.0.1"));
        assert_eq!(mask_secret("abcdefgh1234"), "****1234");
        assert_eq!(mask_secret(""), "");
        let v = base_cfg().to_view(FeishuStatusView::default());
        let raw = serde_json::to_string(&v).unwrap();
        assert!(!raw.contains("secret-value"), "secret never serialized into view JSON");
        assert!(raw.contains("****3456"));
    }

    #[test]
    fn whitelist_is_fail_closed_by_default_and_group_chat_whitelist() {
        let mut cfg = base_cfg();
        assert!(check_sender_allowed(&cfg, "ou_user1", "p2p", "oc_1").is_err(), "empty whitelist must deny all by default");
        assert!(check_sender_allowed(&cfg, "ou_user1", "group", "oc_1").is_err());

        cfg.allow_all_users_in_dm = true;
        assert!(check_sender_allowed(&cfg, "ou_user1", "p2p", "oc_1").is_ok());
        assert!(check_sender_allowed(&cfg, "ou_user1", "group", "oc_1").is_err(), "DM-open flag never opens group messages");

        cfg.allowed_user_open_ids = vec!["ou_user1".into()];
        assert!(check_sender_allowed(&cfg, "ou_user1", "group", "oc_any").is_ok(), "empty chat whitelist allows whitelisted user in groups");
        cfg.allowed_chat_ids = vec!["oc_allowed".into()];
        assert!(check_sender_allowed(&cfg, "ou_user1", "group", "oc_other").is_err());
        assert!(check_sender_allowed(&cfg, "ou_user1", "group", "oc_allowed").is_ok());

        assert!(can_click_card_action(&cfg, "ou_user1", "ou_other"));
        assert!(!can_click_card_action(&cfg, "ou_stranger", "ou_other"));
    }

    #[test]
    fn endpoint_and_pong_parse_official_shapes() {
        let body = json!({
            "code": 0, "msg": "ok",
            "data": {
                "URL": "wss://msg-frontier.feishu.cn/ws/v2?fpid=493&device_id=123&service_id=42",
                "ClientConfig": { "PingInterval": 90, "ReconnectInterval": 60, "ReconnectNonce": 15, "ReconnectCount": -1 }
            }
        });
        let info = parse_endpoint_response(&body.to_string()).unwrap();
        assert_eq!(info.service_id, 42);
        assert_eq!(info.ping_interval_sec, 90);
        assert_eq!(info.reconnect_interval_sec, 60);

        assert!(parse_endpoint_response(&json!({"code": 403, "msg": "forbidden app"}).to_string()).unwrap_err().contains("403"));
        assert!(parse_endpoint_response(&json!({"code": 0, "data": {"URL": "ws://insecure"}}).to_string()).is_err());
        assert_eq!(parse_pong_ping_interval_sec(br#"{"PingInterval":45}"#), Some(45));
    }

    #[test]
    fn message_event_parsing_filters_bots_strips_mentions_and_builds_binding_keys() {
        let now = 1_800_000_000_000i64;
        let ev = json!({
            "schema": "2.0",
            "header": { "event_type": "im.message.receive_v1", "event_id": "ev1", "create_time": "1800000000000000" },
            "event": {
                "sender": { "sender_id": { "open_id": "ou_1234567890abcdef" }, "sender_type": "user" },
                "message": {
                    "message_id": "om_msg1", "chat_id": "oc_chat1", "chat_type": "group", "thread_id": "omt_thread9",
                    "message_type": "text", "create_time": "1799999999000",
                    "content": "{\"text\":\"@_user_1 帮我修一下 bug\"}"
                }
            }
        });
        let m = parse_message_receive_event(&ev, now).unwrap();
        assert_eq!(m.text, "帮我修一下 bug");
        assert_eq!(binding_key_for_message(&m), "thread:omt_thread9");
        assert_eq!(format_prompt_with_attribution(&m.sender_open_id, &m.text), "[from: ou_123456]\n帮我修一下 bug");
        assert!(is_offline_backlog_message(m.create_time_ms, m.create_time_ms + 61_000));
        assert!(!is_offline_backlog_message(m.create_time_ms, m.create_time_ms + 30_000));

        // 机器人消息忽略
        let mut bot_ev = ev.clone();
        bot_ev["event"]["sender"]["sender_type"] = json!("app");
        assert!(parse_message_receive_event(&bot_ev, now).is_none());

        // 单聊与无话题群 key
        let mut p2p = m.clone();
        p2p.chat_type = "p2p".into();
        p2p.thread_id = None;
        assert_eq!(binding_key_for_message(&p2p), "p2p:oc_chat1");
        let mut g = m.clone();
        g.thread_id = None;
        g.root_id = None;
        assert_eq!(binding_key_for_message(&g), "gs:oc_chat1:ou_1234567890abcdef");
    }

    #[test]
    fn card_action_parses_official_v2_payload() {
        let payload = json!({
            "schema": "2.0",
            "header": { "event_type": "card.action.trigger" },
            "event": {
                "operator": { "open_id": "ou_op1" },
                "action": { "tag": "button", "value": { "action": "wrong_route", "requestId": "req-9" } },
                "context": { "open_message_id": "om_card", "open_chat_id": "oc_c1" }
            }
        });
        let a = parse_card_action(&payload).unwrap();
        assert_eq!(a.operator_open_id, "ou_op1");
        assert_eq!(a.action_type, "wrong_route");
        assert_eq!(a.request_id.as_deref(), Some("req-9"));
        assert_eq!(a.chat_id.as_deref(), Some("oc_c1"));
        assert_eq!(a.open_message_id.as_deref(), Some("om_card"));

        assert!(parse_card_action(&json!({"header":{"event_type":"im.message.receive_v1"}})).is_none());
    }

    #[test]
    fn event_time_ms_and_card_chat_id_fallback() {
        assert_eq!(parse_event_time_ms(Some("1603977298000000"), 0), 1_603_977_298_000);
        assert_eq!(parse_event_time_ms(Some("1603977298000"), 0), 1_603_977_298_000);
        assert_eq!(parse_event_time_ms(Some("1603977298"), 0), 1_603_977_298_000);
        assert_eq!(parse_event_time_ms(None, 777), 777);
        let p = json!({
            "header": { "event_type": "card.action.trigger" },
            "event": { "operator": {"open_id":"ou_x"}, "action": {"value": {"action":"ignore_route"}}, "context": {"chat_id": "oc_fallback"} }
        });
        assert_eq!(parse_card_action(&p).unwrap().chat_id.as_deref(), Some("oc_fallback"));
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeishuActivityItem {
    pub ts: i64,
    pub kind: String,
    pub summary: String,
}

#[cfg(test)]
mod extra_image_model_tests {
    use super::*;

    #[test]
    fn image_and_post_image_keys_extracted_and_pure_image_allowed() {
        let img_ev = json!({
            "schema": "2.0",
            "header": { "event_type": "im.message.receive_v1" },
            "event": {
                "sender": { "sender_id": { "open_id": "ou_u1" }, "sender_type": "user" },
                "message": {
                    "message_id": "om_img1", "chat_id": "oc_c1", "chat_type": "p2p",
                    "message_type": "image", "create_time": "1800000000000",
                    "content": "{\"image_key\":\"img_v3_abc123\"}"
                }
            }
        });
        let m = parse_message_receive_event(&img_ev, 1_800_000_000_000).unwrap();
        assert_eq!(m.image_keys, vec!["img_v3_abc123".to_string()]);
        assert!(m.text.is_empty());
    }
}
