//! 微信 iLink Bot 原生长轮询适配器（`docs/dispatcher-prd.md` §9.0）：
//! 不经过 cc-connect 的 Claude 会话；收消息（文字 + 图片 CDN AES 解密）后交 `remote_hub` 统一入口中枢，
//! 回复通过 `ilink/bot/sendmessage` 带 `context_token` 原路发回微信（无模型 token 尾注）。
//! token 只发官方 `*.weixin.qq.com` 域名且禁重定向，0600 私有落盘，绝不写日志或前端 DTO。

pub(crate) mod crypto;

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

use base64::Engine as _;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::AppHandle;

use crate::autonomy::store::{ensure_private_dir, ensure_private_file, read_json_from, truncate_chars, write_json_atomic};

const DEFAULT_BASE_URL: &str = "https://ilinkai.weixin.qq.com";
const DEFAULT_CDN_BASE_URL: &str = "https://novac2c.cdn.weixin.qq.com/c2c";
const CHANNEL_VERSION: &str = "flow-router-weixin/1.0";
const DEFAULT_LONG_POLL_TIMEOUT_MS: u64 = 35_000;
const SESSION_EXPIRED_ERRCODE: i64 = -14;
const MAX_DEDUP_KEYS: usize = 500;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WeChatConfig {
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_cdn_base_url")]
    pub cdn_base_url: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub enabled: bool,
    /// 非空时仅放行这些微信 `from_user_id`（fail-closed 防陌生人远程执行）；空数组兼容旧行为不额外过滤
    #[serde(default)]
    pub allowed_user_ids: Vec<String>,
}

fn default_base_url() -> String {
    DEFAULT_BASE_URL.to_string()
}
fn default_cdn_base_url() -> String {
    DEFAULT_CDN_BASE_URL.to_string()
}

impl Default for WeChatConfig {
    fn default() -> Self {
        Self { base_url: default_base_url(), cdn_base_url: default_cdn_base_url(), token: String::new(), enabled: false, allowed_user_ids: Vec::new() }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
struct WeChatPersistedState {
    #[serde(default)]
    sync_buf: String,
    #[serde(default)]
    context_tokens: BTreeMap<String, String>,
    #[serde(default)]
    dedup_keys: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct WeChatStatusView {
    pub enabled: bool,
    pub has_token: bool,
    pub connected: bool,
    pub state: String,
    pub detail: String,
    pub last_inbound_at: Option<i64>,
    pub last_error: Option<String>,
}

fn default_status() -> WeChatStatusView {
    WeChatStatusView {
        enabled: false,
        has_token: false,
        connected: false,
        state: "disabled".into(),
        detail: "未启用".into(),
        last_inbound_at: None,
        last_error: None,
    }
}

fn status_slot() -> &'static Mutex<WeChatStatusView> {
    static S: OnceLock<Mutex<WeChatStatusView>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(default_status()))
}

fn handle_slot() -> &'static Mutex<Option<tauri::async_runtime::JoinHandle<()>>> {
    static H: OnceLock<Mutex<Option<tauri::async_runtime::JoinHandle<()>>>> = OnceLock::new();
    H.get_or_init(|| Mutex::new(None))
}

fn update_status<F: FnOnce(&mut WeChatStatusView)>(f: F) {
    f(&mut status_slot().lock());
}

pub(crate) fn get_wechat_status() -> WeChatStatusView {
    status_slot().lock().clone()
}

fn wechat_dir() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let dir = home.join(".nezha").join("channels").join("wechat");
    ensure_private_dir(&dir)?;
    Ok(dir)
}

pub(crate) fn load_wechat_config() -> WeChatConfig {
    let Ok(dir) = wechat_dir() else { return WeChatConfig::default() };
    read_json_from(&dir.join("config.json"), WeChatConfig::default())
}

fn load_persisted_state() -> WeChatPersistedState {
    wechat_dir()
        .map(|d| read_json_from(&d.join("state.json"), WeChatPersistedState::default()))
        .unwrap_or_default()
}

fn save_persisted_state(st: &WeChatPersistedState) {
    if let Ok(dir) = wechat_dir() {
        let p = dir.join("state.json");
        if write_json_atomic(&p, st).is_ok() {
            let _ = ensure_private_file(&p);
        }
    }
}

pub(crate) fn is_official_weixin_host_url(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    if u.scheme() != "https" {
        return false;
    }
    u.host_str().map(|h| h == "weixin.qq.com" || h.ends_with(".weixin.qq.com")).unwrap_or(false)
}

fn http_client() -> Result<reqwest::Client, String> {
    static C: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("HTTP client error: {}", e.without_url()))
    })
    .clone()
}

fn random_uin_header() -> String {
    let b = uuid::Uuid::new_v4();
    let raw = &b.as_bytes()[..4];
    let n = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
    base64::engine::general_purpose::STANDARD.encode(n.to_string().as_bytes())
}

async fn ilink_post(cfg: &WeChatConfig, endpoint: &str, body: Value, timeout_ms: u64) -> Result<Value, String> {
    let base = if is_official_weixin_host_url(&cfg.base_url) { cfg.base_url.trim_end_matches('/') } else { DEFAULT_BASE_URL };
    let url = format!("{base}/{endpoint}");
    let req_timeout = std::time::Duration::from_millis(timeout_ms.max(1000) + 8000);
    let resp = http_client()?
        .post(&url)
        .timeout(req_timeout)
        .header("Content-Type", "application/json")
        .header("AuthorizationType", "ilink_bot_token")
        .header("X-WECHAT-UIN", random_uin_header())
        .bearer_auth(cfg.token.trim())
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("ilink {endpoint} 网络错误：{}", e.without_url()))?;
    let status = resp.status();
    let bytes = resp.bytes().await.map_err(|e| format!("ilink 读取响应失败：{}", e.without_url()))?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err("ilink 响应过大".into());
    }
    if !status.is_success() {
        return Err(format!("ilink {endpoint} HTTP {}", status.as_u16()));
    }
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(json!({ "ret": 0 }));
    }
    serde_json::from_slice::<Value>(&bytes).map_err(|e| format!("ilink JSON 解析失败：{e}"))
}

// ── 入站报文类型与纯函数解析（对齐 platform/weixin/types.go & parse.go） ──

#[derive(Deserialize, Clone, Debug, Default)]
struct TextItem {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize, Clone, Debug, Default)]
struct CdnMedia {
    #[serde(default)]
    encrypt_query_param: String,
    #[serde(default)]
    aes_key: String,
}

#[derive(Deserialize, Clone, Debug, Default)]
struct ImageItem {
    #[serde(default)]
    media: Option<CdnMedia>,
    #[serde(default)]
    aeskey: String,
}

#[derive(Deserialize, Clone, Debug, Default)]
struct VoiceItem {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize, Clone, Debug, Default)]
struct RefMsg {
    #[serde(default)]
    message_item: Option<Box<MessageItem>>,
    #[serde(default)]
    title: String,
}

#[derive(Deserialize, Clone, Debug, Default)]
struct MessageItem {
    #[serde(rename = "type", default)]
    item_type: i64,
    #[serde(default)]
    text_item: Option<TextItem>,
    #[serde(default)]
    image_item: Option<ImageItem>,
    #[serde(default)]
    voice_item: Option<VoiceItem>,
    #[serde(default)]
    ref_msg: Option<RefMsg>,
}

#[derive(Deserialize, Clone, Debug, Default)]
struct WeixinMessage {
    #[serde(default)]
    message_id: i64,
    #[serde(default)]
    seq: i64,
    #[serde(default)]
    from_user_id: String,
    #[serde(default)]
    message_type: i64,
    #[serde(default)]
    create_time_ms: i64,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    item_list: Vec<MessageItem>,
    #[serde(default)]
    context_token: String,
}

fn is_media_item_type(t: i64) -> bool {
    matches!(t, 2 | 3 | 4 | 5)
}

fn extract_text_from_items(items: &[MessageItem]) -> String {
    for item in items {
        match item.item_type {
            1 => {
                let text = item.text_item.as_ref().map(|t| t.text.trim()).unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                if let Some(ref_msg) = &item.ref_msg {
                    let mut parts: Vec<String> = Vec::new();
                    if !ref_msg.title.trim().is_empty() {
                        parts.push(ref_msg.title.trim().to_string());
                    }
                    if let Some(ref_item) = &ref_msg.message_item {
                        if !is_media_item_type(ref_item.item_type) {
                            let rb = extract_text_from_items(std::slice::from_ref(ref_item));
                            if !rb.is_empty() {
                                parts.push(rb);
                            }
                        }
                    }
                    if !parts.is_empty() {
                        return format!("[引用: {}]\n{text}", parts.join(" | "));
                    }
                }
                return text.to_string();
            }
            3 => {
                if let Some(v) = &item.voice_item {
                    let t = v.text.trim();
                    if !t.is_empty() {
                        return t.to_string();
                    }
                }
            }
            _ => {}
        }
    }
    String::new()
}

fn decode_aes_from_base64(b64: &str) -> Option<[u8; 16]> {
    let t = b64.trim();
    if t.is_empty() {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD.decode(t).ok()?;
    if decoded.len() == 16 {
        return decoded.try_into().ok();
    }
    if decoded.len() == 32 {
        let s = String::from_utf8(decoded).ok()?;
        let raw = (0..32).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16)).collect::<Result<Vec<u8>, _>>().ok()?;
        if raw.len() == 16 {
            return raw.try_into().ok();
        }
    }
    None
}

pub(crate) fn parse_aes_key_bytes(aeskey_hex: &str, media_aes_key_b64: &str) -> Option<[u8; 16]> {
    let hx = aeskey_hex.trim();
    if hx.len() == 32 {
        if let Ok(bytes) = (0..32).step_by(2).map(|i| u8::from_str_radix(&hx[i..i + 2], 16)).collect::<Result<Vec<u8>, _>>() {
            if bytes.len() == 16 {
                return bytes.try_into().ok();
            }
        }
    }
    // 兼容 aeskey 字段直接放 base64（16 字节或 32 字符 hex）的情况，再回落 media.aes_key
    decode_aes_from_base64(hx).or_else(|| decode_aes_from_base64(media_aes_key_b64))
}

pub(crate) fn split_text_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if cur.chars().count() >= max_chars && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn detect_image_ext(data: &[u8]) -> &'static str {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if data.starts_with(b"\x89PNG") {
        "png"
    } else if data.starts_with(b"GIF8") {
        "gif"
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "webp"
    } else {
        "png"
    }
}

pub(crate) fn percent_encode_query(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn attachments_dir() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let dir = home.join(".nezha").join("remote-hub").join("attachments");
    ensure_private_dir(&dir)?;
    Ok(dir)
}

async fn download_wechat_image(cfg: &WeChatConfig, img: &ImageItem) -> Result<String, String> {
    let media = img.media.as_ref().ok_or_else(|| "image_item 缺少 media".to_string())?;
    let enc = media.encrypt_query_param.trim();
    if enc.is_empty() {
        return Err("image_item 缺少 encrypt_query_param".into());
    }
    let cdn_base = if is_official_weixin_host_url(&cfg.cdn_base_url) { cfg.cdn_base_url.trim_end_matches('/') } else { DEFAULT_CDN_BASE_URL };
    let url = format!("{cdn_base}/download?encrypted_query_param={}", percent_encode_query(enc));
    let resp = http_client()?
        .get(&url)
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| format!("图片下载网络错误：{}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("图片下载 HTTP {}", resp.status().as_u16()));
    }
    let raw = resp.bytes().await.map_err(|e| format!("图片读取失败：{}", e.without_url()))?.to_vec();
    if raw.len() > 50 * 1024 * 1024 {
        return Err("图片超过 50MB 上限".into());
    }
    let key = parse_aes_key_bytes(&img.aeskey, &media.aes_key);
    let plain = if let Some(k) = key {
        crypto::aes128_ecb_decrypt_pkcs7(&raw, &k)?
    } else {
        raw
    };
    let ext = detect_image_ext(&plain);
    let dir = attachments_dir()?;
    let path = dir.join(format!("wx-{}.{}", uuid::Uuid::new_v4().simple(), ext));
    std::fs::write(&path, &plain).map_err(|e| format!("写本地图片失败：{e}"))?;
    ensure_private_file(&path)?;
    Ok(path.to_string_lossy().into_owned())
}

async fn handle_inbound_message(app: &AppHandle, cfg: &WeChatConfig, m: WeixinMessage, startup_ms: i64) {
    if m.message_type != 0 && m.message_type != 1 {
        return; // 过滤 bot 自发与其他类型防自循环
    }
    let from = m.from_user_id.trim().to_string();
    if from.is_empty() {
        return;
    }
    if !cfg.allowed_user_ids.is_empty() && !cfg.allowed_user_ids.iter().any(|u| u == &from) {
        return; // 发送者白名单 fail-closed：非白名单微信用户消息直接忽略（也不回错误防骚扰探测）
    }
    if m.create_time_ms > 0 && m.create_time_ms < startup_ms - 60_000 {
        return; // 离线积压旧消息不自动补执行
    }
    let dedup_key = format!("{}|{}|{}|{}|{}", from, m.message_id, m.seq, m.create_time_ms, m.client_id.trim());
    let mut state = load_persisted_state();
    if state.dedup_keys.iter().any(|k| k == &dedup_key) {
        return;
    }
    state.dedup_keys.push(dedup_key);
    if state.dedup_keys.len() > MAX_DEDUP_KEYS {
        let excess = state.dedup_keys.len() - MAX_DEDUP_KEYS;
        state.dedup_keys.drain(0..excess);
    }
    let ctx_tok = m.context_token.trim().to_string();
    if !ctx_tok.is_empty() {
        state.context_tokens.insert(from.clone(), ctx_tok.clone());
    }
    save_persisted_state(&state);
    update_status(|s| s.last_inbound_at = Some(chrono::Local::now().timestamp_millis()));

    let text = extract_text_from_items(&m.item_list);
    let mut image_paths: Vec<String> = Vec::new();
    for item in m.item_list.iter().take(6) {
        if item.item_type == 2 {
            if let Some(img) = &item.image_item {
                if let Ok(p) = download_wechat_image(cfg, img).await {
                    image_paths.push(p);
                }
            }
        }
    }
    if text.trim().is_empty() && image_paths.is_empty() {
        return;
    }

    crate::remote_hub::handle_incoming(
        app,
        "wechat",
        &from,
        if ctx_tok.is_empty() { None } else { Some(ctx_tok) },
        &text,
        image_paths,
    )
    .await;
}

pub(crate) fn start_wechat_loop(app: AppHandle, cfg: WeChatConfig) {
    stop_wechat_loop();
    {
        let mut s = status_slot().lock();
        s.enabled = cfg.enabled;
        s.has_token = !cfg.token.trim().is_empty();
        if !cfg.enabled || cfg.token.trim().is_empty() {
            s.state = "disabled".into();
            s.connected = false;
            s.detail = "未配置或未启用微信通道".into();
            return;
        }
        s.state = "connecting".into();
        s.detail = "正在连接微信 iLink 长轮询…".into();
        s.last_error = None;
    }

    let h = tauri::async_runtime::spawn(async move {
        let startup_ms = chrono::Local::now().timestamp_millis();
        let mut sync_buf = load_persisted_state().sync_buf;
        let mut timeout_ms = DEFAULT_LONG_POLL_TIMEOUT_MS;
        let mut in_memory_dedup: HashSet<String> = load_persisted_state().dedup_keys.into_iter().collect();
        let mut fail_streak: u32 = 0;

        loop {
            let body = json!({
                "get_updates_buf": sync_buf,
                "base_info": { "channel_version": CHANNEL_VERSION }
            });
            let res = ilink_post(&cfg, "ilink/bot/getupdates", body, timeout_ms).await;
            let resp = match res {
                Ok(v) => v,
                Err(e) => {
                    fail_streak = fail_streak.saturating_add(1);
                    let msg = e.to_string();
                    // 长轮询偶发网络/读取超时属常态：前 3 次保持在线态短歇重试，连续 4 次以上才标 error
                    if fail_streak < 4 || msg.contains("timed out") || msg.contains("timeout") || msg.contains("网络错误") {
                        update_status(|s| {
                            if fail_streak < 4 {
                                s.connected = true;
                                s.state = "connected".into();
                                s.detail = "长轮询在线（等待消息/网络重试中）".into();
                            } else {
                                s.last_error = Some(truncate_chars(&msg, 160).0);
                            }
                        });
                        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                        continue;
                    }
                    update_status(|s| {
                        s.connected = false;
                        s.state = "error".into();
                        s.last_error = Some(truncate_chars(&msg, 160).0);
                    });
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    continue;
                }
            };
            let errcode = resp.get("errcode").and_then(Value::as_i64).unwrap_or(0);
            let ret = resp.get("ret").and_then(Value::as_i64).unwrap_or(0);
            if errcode == SESSION_EXPIRED_ERRCODE {
                update_status(|s| {
                    s.connected = false;
                    s.state = "session_expired".into();
                    s.detail = "微信会话已过期（需重新扫码绑定微信）".into();
                });
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                continue;
            }
            if ret != 0 {
                fail_streak = fail_streak.saturating_add(1);
                let errm = resp.get("errmsg").and_then(Value::as_str).unwrap_or("").to_string();
                update_status(|s| {
                    if fail_streak >= 4 {
                        s.last_error = Some(truncate_chars(&format!("ret={ret} {errm}"), 160).0);
                    }
                });
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
            fail_streak = 0;

            if let Some(lpt) = resp.get("longpolling_timeout_ms").and_then(Value::as_u64) {
                timeout_ms = lpt.clamp(5_000, 60_000);
            }
            update_status(|s| {
                s.connected = true;
                s.state = "connected".into();
                s.detail = "微信 iLink 长轮询已连接（直连统一入口）".into();
                s.last_error = None;
            });

            let msgs: Vec<WeixinMessage> = resp
                .get("msgs")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect())
                .unwrap_or_default();
            for m in msgs {
                let key = format!("{}|{}|{}|{}|{}", m.from_user_id, m.message_id, m.seq, m.create_time_ms, m.client_id);
                if in_memory_dedup.insert(key) {
                    if in_memory_dedup.len() > MAX_DEDUP_KEYS * 2 {
                        in_memory_dedup.clear();
                    }
                    handle_inbound_message(&app, &cfg, m, startup_ms).await;
                }
            }
            if let Some(next_buf) = resp.get("get_updates_buf").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                sync_buf = next_buf.to_string();
                let mut st = load_persisted_state();
                st.sync_buf = sync_buf.clone();
                save_persisted_state(&st);
            }
        }
    });

    *handle_slot().lock() = Some(h);
}

pub(crate) fn stop_wechat_loop() {
    if let Some(h) = handle_slot().lock().take() {
        h.abort();
    }
}

pub(crate) fn init_wechat(app: AppHandle) {
    let cfg = load_wechat_config();
    start_wechat_loop(app, cfg);
}

pub(crate) async fn send_wechat_text(user_id: &str, text: &str) -> Result<(), String> {
    let user_id = user_id.trim().to_string();
    if user_id.is_empty() {
        return Err("微信 user_id 为空".into());
    }
    let cfg = load_wechat_config();
    if cfg.token.trim().is_empty() {
        return Err("微信 token 未配置".into());
    }
    let context_token = load_persisted_state().context_tokens.get(&user_id).cloned().unwrap_or_default();
    if context_token.trim().is_empty() {
        return Err("缺少该用户的 context_token（请用户先在微信里给机器人发一条消息激活）".into());
    }

    for chunk in split_text_chunks(text.trim(), 2800) {
        let msg = json!({
            "from_user_id": "",
            "to_user_id": user_id,
            "client_id": uuid::Uuid::new_v4().to_string(),
            "message_type": 2,
            "message_state": 2,
            "item_list": [ { "type": 1, "text_item": { "text": chunk } } ],
            "context_token": context_token,
        });
        let body = json!({
            "msg": msg,
            "base_info": { "channel_version": CHANNEL_VERSION },
        });
        let resp = ilink_post(&cfg, "ilink/bot/sendmessage", body, 15_000).await?;
        let ret = resp.get("ret").and_then(Value::as_i64).unwrap_or(0);
        let errcode = resp.get("errcode").and_then(Value::as_i64).unwrap_or(0);
        if ret != 0 || errcode != 0 {
            let errmsg = resp.get("errmsg").and_then(Value::as_str).unwrap_or("");
            return Err(format!("微信 sendmessage 被拒（ret={ret}, errcode={errcode}, {}）", truncate_chars(errmsg, 80).0));
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_host_guard_blocks_token_exfiltration() {
        assert!(is_official_weixin_host_url("https://ilinkai.weixin.qq.com"));
        assert!(is_official_weixin_host_url("https://novac2c.cdn.weixin.qq.com/c2c"));
        for bad in ["http://ilinkai.weixin.qq.com", "https://evil.weixin.qq.com.evil.com", "https://evil.com", "not-a-url"] {
            assert!(!is_official_weixin_host_url(bad), "reject {bad}");
        }
    }

    #[test]
    fn text_extraction_handles_plain_quoted_and_voice_asr() {
        let plain: Vec<MessageItem> = serde_json::from_str(r#"[{"type":1,"text_item":{"text":"  帮我查一下数据 "}}]"#).unwrap();
        assert_eq!(extract_text_from_items(&plain), "帮我查一下数据");

        let quoted: Vec<MessageItem> = serde_json::from_str(
            r#"[{"type":1,"text_item":{"text":"按这个改"},"ref_msg":{"title":"原文标题","message_item":{"type":1,"text_item":{"text":"被引用内容"}}}}]"#,
        )
        .unwrap();
        assert_eq!(extract_text_from_items(&quoted), "[引用: 原文标题 | 被引用内容]\n按这个改");

        let voice: Vec<MessageItem> = serde_json::from_str(r#"[{"type":3,"voice_item":{"text":"语音转文字内容"}}]"#).unwrap();
        assert_eq!(extract_text_from_items(&voice), "语音转文字内容");
    }

    #[test]
    fn aes_key_parsing_hex_and_base64_variants_and_chunking() {
        let key_hex = "000102030405060708090a0b0c0d0e0f";
        let k1 = parse_aes_key_bytes(key_hex, "").unwrap();
        assert_eq!(k1[15], 15);
        let b64_of_hex_ascii = base64::engine::general_purpose::STANDARD.encode(key_hex.as_bytes());
        assert_eq!(parse_aes_key_bytes("", &b64_of_hex_ascii).unwrap(), k1);
        let raw16: Vec<u8> = (0u8..16).collect();
        let b64_of_raw = base64::engine::general_purpose::STANDARD.encode(&raw16);
        assert_eq!(parse_aes_key_bytes("", &b64_of_raw).unwrap(), k1);
        assert_eq!(parse_aes_key_bytes(&b64_of_raw, "").unwrap(), k1);
        assert_eq!(parse_aes_key_bytes(&b64_of_hex_ascii, "").unwrap(), k1);

        let chunks = split_text_chunks("一二三四五六", 4);
        assert_eq!(chunks, vec!["一二三四".to_string(), "五六".to_string()]);
    }

    #[test]
    fn weixin_message_json_parses_typesgo_field_names() {
        let raw = r#"{
            "message_id": 12345, "seq": 7, "from_user_id": "wx_user_1", "message_type": 1,
            "create_time_ms": 1800000000000, "context_token": "ctx-tok-abc",
            "item_list": [{"type": 1, "text_item": {"text": "你好飞流"}}]
        }"#;
        let m: WeixinMessage = serde_json::from_str(raw).unwrap();
        assert_eq!(m.from_user_id, "wx_user_1");
        assert_eq!(m.context_token, "ctx-tok-abc");
        assert_eq!(extract_text_from_items(&m.item_list), "你好飞流");
    }
}
