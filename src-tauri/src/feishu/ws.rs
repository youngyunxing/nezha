//! 飞书 WS 长连接传输（官方 `/callback/ws/endpoint` 握手、单写者 sink、立即 ACK、分片合并、ping/pong、断线关停）。
//! 安全：只连 `wss://` 且来自官方域名 endpoint 的 URL；HTTP 错误 `.without_url()`；绝不打印 token/secret。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message as TMessage;

use super::pb::{
    build_ack_frame, build_ping_frame, decode_frame, encode_frame, Frame, METHOD_CONTROL, METHOD_DATA,
};
use super::model::{
    clean_text, parse_endpoint_response, parse_pong_ping_interval_sec, parse_tenant_token_response, EndpointInfo, FeishuConfig,
    TenantToken,
};

pub(crate) fn http_client() -> Result<&'static reqwest::Client, String> {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = C.get() {
        return Ok(c);
    }
    let c = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("Nezha-Feishu-Adapter/1.0")
        .build()
        .map_err(|e| e.to_string())?;
    let _ = C.set(c);
    C.get().ok_or_else(|| "http client init failed".to_string())
}

pub(crate) fn build_endpoint_body(cfg: &FeishuConfig) -> Value {
    json!({ "AppID": cfg.app_id, "AppSecret": cfg.app_secret })
}

pub(crate) fn build_reply_body(card_json_string: &str, reply_in_thread: bool) -> Value {
    json!({ "content": card_json_string, "msg_type": "interactive", "reply_in_thread": reply_in_thread })
}

pub(crate) fn build_send_chat_body(chat_id: &str, card_json_string: &str) -> Value {
    json!({ "receive_id": chat_id, "msg_type": "interactive", "content": card_json_string })
}

pub(crate) async fn fetch_ws_endpoint(cfg: &FeishuConfig) -> Result<EndpointInfo, String> {
    if cfg.app_id.trim().is_empty() || cfg.app_secret.trim().is_empty() {
        return Err("请先填写飞书 App ID 与 App Secret".to_string());
    }
    let domain = super::model::normalize_feishu_domain(&cfg.domain);
    let url = format!("{domain}/callback/ws/endpoint");
    let resp = http_client()?
        .post(&url)
        .header("locale", "zh")
        .json(&build_endpoint_body(cfg))
        .send()
        .await
        .map_err(|e| format!("endpoint 网络请求失败：{}", e.without_url()))?;
    let status = resp.status();
    let bytes = resp.bytes().await.map_err(|e| format!("读取 endpoint 响应失败：{}", e.without_url()))?;
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(1024 * 1024)]).into_owned();
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("msg").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| "HTTP 错误".to_string());
        return Err(format!("endpoint HTTP {}：{}", status.as_u16(), clean_text(&msg, 160)));
    }
    parse_endpoint_response(&text)
}

pub(crate) async fn fetch_tenant_token(cfg: &FeishuConfig) -> Result<TenantToken, String> {
    let domain = super::model::normalize_feishu_domain(&cfg.domain);
    let url = format!("{domain}/open-apis/auth/v3/tenant_access_token/internal");
    let resp = http_client()?
        .post(&url)
        .json(&json!({ "app_id": cfg.app_id, "app_secret": cfg.app_secret }))
        .send()
        .await
        .map_err(|e| format!("token 网络请求失败：{}", e.without_url()))?;
    let bytes = resp.bytes().await.map_err(|e| format!("读取 token 响应失败：{}", e.without_url()))?;
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(512 * 1024)]).into_owned();
    parse_tenant_token_response(&text)
}

pub(crate) fn is_token_invalid_code(code: i64) -> bool {
    matches!(code, 99_991_661 | 99_991_662 | 99_991_663)
}

fn safe_path_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// 发送回复卡片：优先 `/messages/:message_id/reply`（保留上下文与话题），失败回退发 `chat_id`；token 失效自动刷新重试一次。
pub(crate) async fn reply_card_message(
    cfg: &FeishuConfig,
    reply_to_message_id: &str,
    chat_id: &str,
    reply_in_thread: bool,
    card: &Value,
) -> Result<String, String> {
    let card_str = super::cards::card_to_content_string(card);
    let mut token = super::get_cached_token(cfg, false).await?;
    for attempt in 0..2 {
        let res = send_card_once(cfg, reply_to_message_id, chat_id, reply_in_thread, &card_str, &token).await;
        match res {
            Ok((msg_id, _code)) => return Ok(msg_id),
            Err((code, msg)) => {
                if is_token_invalid_code(code) && attempt == 0 {
                    token = super::get_cached_token(cfg, true).await?;
                    continue;
                }
                // `/reply` 失败（如原消息撤回）时回退直接发群/单聊（仅在非 token 错误且首次尝试时回退）
                if attempt == 0 && safe_path_id(reply_to_message_id) {
                    return send_direct_chat_card(cfg, chat_id, &card_str).await.map_err(|e| format!("{e}（reply 原错误 code={code}: {msg}）"));
                }
                return Err(format!("发送飞书卡片失败 code={code}：{msg}"));
            }
        }
    }
    Err("发送飞书卡片失败：重试次数耗尽".to_string())
}

async fn send_card_once(
    cfg: &FeishuConfig,
    reply_to_message_id: &str,
    chat_id: &str,
    reply_in_thread: bool,
    card_str: &str,
    token: &str,
) -> Result<(String, i64), (i64, String)> {
    let domain = super::model::normalize_feishu_domain(&cfg.domain);
    let url = if safe_path_id(reply_to_message_id) {
        format!("{domain}/open-apis/im/v1/messages/{reply_to_message_id}/reply")
    } else {
        format!("{domain}/open-apis/im/v1/messages?receive_id_type=chat_id")
    };
    let body = if safe_path_id(reply_to_message_id) {
        build_reply_body(card_str, reply_in_thread)
    } else {
        build_send_chat_body(chat_id, card_str)
    };
    post_im_card(url, body, token).await
}

async fn send_direct_chat_card(cfg: &FeishuConfig, chat_id: &str, card_str: &str) -> Result<String, String> {
    let domain = super::model::normalize_feishu_domain(&cfg.domain);
    let url = format!("{domain}/open-apis/im/v1/messages?receive_id_type=chat_id");
    match post_im_card(url, build_send_chat_body(chat_id, card_str), &get_token_direct(cfg).await?).await {
        Ok((id, _)) => Ok(id),
        Err((code, msg)) => Err(format!("code={code} {msg}")),
    }
}

async fn get_token_direct(cfg: &FeishuConfig) -> Result<String, String> {
    super::get_cached_token(cfg, false).await
}

pub(crate) async fn post_im_card(url: String, body: Value, token: &str) -> Result<(String, i64), (i64, String)> {
    let resp = match http_client() {
        Ok(c) => c
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json; charset=utf-8")
            .json(&body)
            .send()
            .await,
        Err(e) => return Err((-1, e)),
    };
    let resp = resp.map_err(|e| (-1, format!("网络错误：{}", e.without_url())))?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.map_err(|e| (-1, format!("读取响应失败：{}", e.without_url())))?;
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(512 * 1024)]).into_owned();
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(if status == 200 { -1 } else { status as i64 });
    if code == 0 {
        let mid = v.get("data").and_then(|d| d.get("message_id")).and_then(Value::as_str).unwrap_or("").to_string();
        Ok((mid, code))
    } else {
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        Err((if code == -1 { status as i64 } else { code }, clean_text(msg, 200)))
    }
}

// ── 分片合并器（官方 `_combine` 语义：5s 过期窗口、按 seq 0..sum-1 拼接、未齐不 ACK） ──

struct ChunkBucket {
    total: usize,
    parts: BTreeMap<usize, Vec<u8>>,
    touched_ms: i64,
}

pub(crate) struct ChunkAssembler {
    buckets: HashMap<String, ChunkBucket>,
    max_entries: usize,
    max_bytes: usize,
}

impl ChunkAssembler {
    pub(crate) fn new() -> Self {
        Self { buckets: HashMap::new(), max_entries: 128, max_bytes: 8 * 1024 * 1024 }
    }

    pub(crate) fn push(&mut self, f: &Frame, now_ms: i64) -> Option<Vec<u8>> {
        let sum = f.header("sum").and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
        let seq = f.header("seq").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
        if sum <= 1 {
            return Some(f.payload.clone());
        }
        if sum > 128 || seq >= sum {
            return None;
        }
        self.buckets.retain(|_, b| now_ms - b.touched_ms <= 5_000);
        if self.buckets.len() >= self.max_entries {
            if let Some(oldest_key) = self.buckets.iter().min_by_key(|(_, b)| b.touched_ms).map(|(k, _)| k.clone()) {
                self.buckets.remove(&oldest_key);
            }
        }
        let total_bytes_now: usize = self.buckets.values().flat_map(|b| b.parts.values().map(Vec::len)).sum();
        if total_bytes_now + f.payload.len() > self.max_bytes {
            self.buckets.clear();
            return None;
        }

        let key = f.header("message_id").unwrap_or("").to_string();
        let bucket = self.buckets.entry(key).or_insert_with(|| ChunkBucket { total: sum, parts: BTreeMap::new(), touched_ms: now_ms });
        bucket.touched_ms = now_ms;
        bucket.parts.entry(seq).or_insert_with(|| f.payload.clone());

        let complete = (0..bucket.total).all(|i| bucket.parts.contains_key(&i));
        if !complete {
            return None;
        }
        let key = f.header("message_id").unwrap_or("").to_string();
        let b = self.buckets.remove(&key)?;
        let mut out = Vec::new();
        for i in 0..b.total {
            if let Some(part) = b.parts.get(&i) {
                out.extend_from_slice(part);
            }
        }
        Some(out)
    }
}

pub(crate) struct WsLoopCallbacks {
    pub on_inbound_message: Arc<dyn Fn(InboundMessageWithMeta) + Send + Sync>,
    pub on_card_action_sync_toast: Arc<dyn Fn(&serde_json::Value) -> Option<String> + Send + Sync>,
}

pub(crate) struct InboundMessageWithMeta {
    pub message: super::model::InboundMessage,
}

fn pong_ping_interval(frame: &Frame) -> Option<u64> {
    parse_pong_ping_interval_sec(&frame.payload)
}

fn header_str_or<'a>(h: Option<&'a str>, def: &'a str) -> &'a str {
    h.unwrap_or(def)
}

/// 在一条已建立的 WebSocket 上跑读循环 + ping 定时器，直到断开或收到 shutdown。返回 Err 表示异常断开需重连。
pub(crate) async fn run_ws_session(
    stream: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    endpoint: &EndpointInfo,
    callbacks: WsLoopCallbacks,
    mut shutdown_rx: watch::Receiver<bool>,
    connected_at_ms: i64,
) -> Result<(), String> {
    let (mut ws_write, mut ws_read) = stream.split();
    let (tx_out, mut rx_out) = mpsc::unbounded_channel::<Vec<u8>>();

    // 唯一写者任务：按队列顺序写帧，绝不并发交错写 WS sink
    let writer = tokio::spawn(async move {
        while let Some(bytes) = rx_out.recv().await {
            if ws_write.send(TMessage::Binary(bytes.into())).await.is_err() {
                break;
            }
        }
        let _ = ws_write.close().await;
    });

    let mut ping_interval_sec = endpoint.ping_interval_sec.max(5);
    let mut ping_timer = Box::pin(tokio::time::sleep(Duration::from_secs(ping_interval_sec)));
    let mut assembler = ChunkAssembler::new();

    loop {
        tokio::select! {
            _ = &mut ping_timer => {
                if tx_out.send(encode_frame(&build_ping_frame(endpoint.service_id))).is_err() {
                    break;
                }
                ping_timer.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(ping_interval_sec));
            }
            chg = shutdown_rx.changed() => {
                if chg.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            item = ws_read.next() => {
                let Some(msg) = item else { break };
                let msg = match msg {
                    Ok(m) => m,
                    Err(e) => {
                        drop(tx_out);
                        let _ = writer.await;
                        return Err(format!("WebSocket 读取错误：{}", clean_text(&e.to_string(), 160)));
                    }
                };
                let raw_bytes = match msg {
                    TMessage::Binary(b) => b.to_vec(),
                    TMessage::Ping(_) => continue,
                    TMessage::Close(_) => break,
                    _ => continue,
                };
                let Ok(frame) = decode_frame(&raw_bytes) else { continue };
                let hdr_type = header_str_or(frame.header("type"), "");
                if frame.method == METHOD_CONTROL {
                    if hdr_type == "pong" {
                        if let Some(pi) = pong_ping_interval(&frame) {
                            ping_interval_sec = pi;
                            ping_timer.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(pi));
                        }
                    }
                    continue;
                }
                if frame.method != METHOD_DATA {
                    continue;
                }
                let Some(merged_payload) = assembler.push(&frame, chrono::Local::now().timestamp_millis()) else {
                    continue; // 分片未齐：与官方一致不 ACK、不处理
                };
                let mut complete_frame = frame.clone();
                complete_frame.payload = merged_payload;
                let started_ms = chrono::Local::now().timestamp_millis();
                let is_event = hdr_type == "event" || hdr_type.is_empty();
                if is_event {
                    if let Ok(v) = serde_json::from_slice::<Value>(&complete_frame.payload) {
                        if v.get("header").and_then(|h| h.get("event_type")).and_then(Value::as_str) == Some("card.action.trigger") {
                            // 卡片交互处理全部是纯内存查找/原子入队，可在 <3s 内同步返回 toast（官方支持随 ACK 带 base64 data）
                            let toast_json = (callbacks.on_card_action_sync_toast)(&v);
                            let elapsed = (chrono::Local::now().timestamp_millis() - started_ms).max(0) as u64;
                            let ack = build_ack_frame(&complete_frame, 200, elapsed, toast_json.as_deref());
                            if tx_out.send(encode_frame(&ack)).is_err() {
                                break;
                            }
                            continue;
                        }
                    }
                }
                // 普通消息：**立刻发 ACK（<3s）**，再异步处理业务与回复
                let elapsed = (chrono::Local::now().timestamp_millis() - started_ms).max(0) as u64;
                let ack = build_ack_frame(&complete_frame, 200, elapsed, None);
                if tx_out.send(encode_frame(&ack)).is_err() {
                    break;
                }
                if is_event {
                    if let Ok(v) = serde_json::from_slice::<Value>(&complete_frame.payload) {
                        if let Some(im) = super::model::parse_message_receive_event(&v, connected_at_ms) {
                            (callbacks.on_inbound_message)(InboundMessageWithMeta { message: im });
                        }
                    }
                }
            }
        }
    }

    drop(tx_out);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::pb::Header;
    use super::*;

    fn part_frame(msg_id: &str, sum: usize, seq: usize, payload: &[u8]) -> Frame {
        Frame {
            service: 1,
            method: METHOD_DATA,
            headers: vec![
                Header { key: "type".into(), value: "event".into() },
                Header { key: "message_id".into(), value: msg_id.into() },
                Header { key: "sum".into(), value: sum.to_string() },
                Header { key: "seq".into(), value: seq.to_string() },
            ],
            payload: payload.to_vec(),
            ..Frame::default()
        }
    }

    #[test]
    fn assembler_handles_out_of_order_chunks_and_expiry() {
        let mut a = ChunkAssembler::new();
        assert!(a.push(&part_frame("m1", 3, 2, b"CC"), 1000).is_none());
        assert!(a.push(&part_frame("m1", 3, 0, b"AA"), 1200).is_none());
        // 另一个分片先到不能串包
        assert!(a.push(&part_frame("m2", 2, 0, b"XX"), 1300).is_none());
        let merged = a.push(&part_frame("m1", 3, 1, b"BB"), 1400).unwrap();
        assert_eq!(merged, b"AABBCC");
        // 合并后缓存清除，m2 补齐仍正确
        assert_eq!(a.push(&part_frame("m2", 2, 1, b"YY"), 1500).unwrap(), b"XXYY");

        // 超过 5s 窗口过期：旧 seq0 不再与 6s 后的 seq1 拼接
        let mut b = ChunkAssembler::new();
        assert!(b.push(&part_frame("stale", 2, 0, b"OLD"), 10_000).is_none());
        assert!(b.push(&part_frame("stale", 2, 1, b"NEW"), 16_001).is_none(), "stale seq0 expired so seq1 alone cannot complete");

        // sum<=1 直接透传；sum 非法边界拒绝
        assert_eq!(b.push(&part_frame("single", 1, 0, b"ok"), 20_000), Some(b"ok".to_vec()));
        assert!(b.push(&part_frame("bad", 0, 0, b"x"), 20_000).is_some(), "sum=0 归一按单帧");
    }

    #[test]
    fn im_request_bodies_stringify_card_json_and_thread_flag() {
        let card = json!({"schema":"2.0"});
        let card_s = super::super::cards::card_to_content_string(&card);
        let b1 = build_reply_body(&card_s, true);
        assert_eq!(b1["msg_type"], "interactive");
        assert_eq!(b1["reply_in_thread"], true);
        assert_eq!(b1["content"], "{\"schema\":\"2.0\"}");
        assert!(b1["content"].is_string(), "飞书 Open API content 字段必须是 JSON 字符串而非嵌套对象");
        let b2 = build_send_chat_body("oc_1", &card_s);
        assert_eq!(b2["receive_id"], "oc_1");
    }

    #[tokio::test]
    async fn real_loopback_websocket_sends_ack_only_after_all_chunks_and_handles_messages() {
        use tokio_tungstenite::tungstenite::Message as SMsg;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let ev_json = serde_json::json!({
            "schema": "2.0",
            "header": { "event_type": "im.message.receive_v1" },
            "event": {
                "sender": { "sender_id": { "open_id": "ou_loopback1" }, "sender_type": "user" },
                "message": {
                    "message_id": "om_loop_msg1", "chat_id": "oc_loop_c1", "chat_type": "p2p",
                    "message_type": "text", "create_time": "1800000000000",
                    "content": serde_json::to_string(&serde_json::json!({"text":"分片合并成功"})).unwrap()
                }
            }
        })
        .to_string()
        .into_bytes();
        let half = ev_json.len() / 2;

        let server_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut server_ws = tokio_tungstenite::accept_async(tcp).await.unwrap();

            // 先发后半片（seq=1），再发前半片（seq=0）——乱序且未齐不 ACK
            let p1 = part_frame("frame_split_1", 2, 1, &ev_json[half..]);
            let p2 = part_frame("frame_split_1", 2, 0, &ev_json[..half]);
            server_ws.send(SMsg::Binary(encode_frame(&p1).into())).await.unwrap();

            let early = tokio::time::timeout(Duration::from_millis(180), server_ws.next()).await;
            assert!(early.is_err(), "未收齐分片前不应发 ACK");

            server_ws.send(SMsg::Binary(encode_frame(&p2).into())).await.unwrap();
            let ack_res = tokio::time::timeout(Duration::from_secs(3), server_ws.next())
                .await
                .expect("3s 内必须收到 ACK")
                .expect("流未关闭")
                .expect("帧读取无错");
            let SMsg::Binary(ack_bytes) = ack_res else { panic!("ACK 必须是 binary 帧") };
            let ack = decode_frame(&ack_bytes).unwrap();
            let v: Value = serde_json::from_slice(&ack.payload).unwrap();
            assert_eq!(v["code"], 200);
            assert!(ack.header("biz_rt").is_some(), "ACK 带 biz_rt 耗时 header");
            assert_eq!(ack.seq_id, p1.seq_id, "ACK 保留入帧 SeqID");

            // 发一条单帧消息 → 立即收到第二次 ACK
            let single = part_frame("frame_single_2", 1, 0, &ev_json);
            server_ws.send(SMsg::Binary(encode_frame(&single).into())).await.unwrap();
            let ack2_res = tokio::time::timeout(Duration::from_secs(3), server_ws.next())
                .await
                .expect("第二条 3s 内 ACK")
                .unwrap()
                .unwrap();
            assert!(matches!(ack2_res, SMsg::Binary(_)));
            // 稍等回调任务 spawn 投递后关闭服务端
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = server_ws.close(None).await;
        });

        let (stream, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let collected = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let collected_cb = collected.clone();
        let (_tx_sd, rx_sd) = watch::channel(false);
        let endpoint = EndpointInfo {
            url: format!("ws://{addr}/ws"),
            service_id: 9,
            ping_interval_sec: 120,
            reconnect_interval_sec: 10,
            reconnect_nonce_sec: 0,
            reconnect_count: -1,
        };
        let cb = WsLoopCallbacks {
            on_inbound_message: Arc::new(move |wrap| {
                collected_cb.lock().unwrap().push(format!("{}|{}", wrap.message.message_id, wrap.message.text));
            }),
            on_card_action_sync_toast: Arc::new(move |_| None),
        };
        let run = run_ws_session(stream, &endpoint, cb, rx_sd, 1_800_000_000_000);
        let (run_res, srv_res) = tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(run, server_task) })
            .await
            .expect("loopback session completes in 6s");
        let _ = run_res;
        assert!(srv_res.is_ok());
        let items = collected.lock().unwrap().clone();
        assert_eq!(items, vec!["om_loop_msg1|分片合并成功".to_string(), "om_loop_msg1|分片合并成功".to_string()]);
    }
}

/// 发送纯文本消息到指定 chat_id（无需任何卡片回调，分片 ≤2800 字符自动顺序发）。
pub(crate) async fn send_text_message(cfg: &FeishuConfig, chat_id: &str, text: &str) -> Result<(), String> {
    let domain = super::model::normalize_feishu_domain(&cfg.domain);
    let url = format!("{domain}/open-apis/im/v1/messages?receive_id_type=chat_id");
    let chunks = crate::wechat::split_text_chunks(text.trim(), 2800);
    for chunk in chunks {
        if chunk.trim().is_empty() {
            continue;
        }
        let content = serde_json::to_string(&json!({ "text": chunk })).map_err(|e| e.to_string())?;
        let body = json!({ "receive_id": chat_id, "msg_type": "text", "content": content });
        let mut token = super::get_cached_token(cfg, false).await?;
        for attempt in 0..2 {
            match post_im_card(url.clone(), body.clone(), &token).await {
                Ok(_) => break,
                Err((code, msg)) => {
                    if is_token_invalid_code(code) && attempt == 0 {
                        token = super::get_cached_token(cfg, true).await?;
                        continue;
                    }
                    return Err(format!("发送飞书文本失败 code={code}：{msg}"));
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    Ok(())
}

fn safe_resource_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// 下载消息里的图片资源原始字节（带 tenant_access_token，token 失效自动刷新重试一次）。
pub(crate) async fn download_image_resource_bytes(cfg: &FeishuConfig, message_id: &str, file_key: &str) -> Result<Vec<u8>, String> {
    if !safe_resource_id(message_id) || !safe_resource_id(file_key) {
        return Err("非法的消息或资源 ID".into());
    }
    let domain = super::model::normalize_feishu_domain(&cfg.domain);
    let url = format!("{domain}/open-apis/im/v1/messages/{message_id}/resources/{file_key}?type=image");
    let mut token = super::get_cached_token(cfg, false).await?;
    for attempt in 0..2 {
        let resp = http_client()?
            .get(&url)
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .map_err(|e| format!("下载图片网络错误：{}", e.without_url()))?;
        let status = resp.status();
        if status.is_success() {
            let bytes = resp.bytes().await.map_err(|e| format!("读取图片字节失败：{}", e.without_url()))?.to_vec();
            if bytes.is_empty() {
                return Err("下载到空图片".into());
            }
            return Ok(bytes);
        }
        if attempt == 0 && (status.as_u16() == 401 || status.as_u16() == 403) {
            token = super::get_cached_token(cfg, true).await?;
            continue;
        }
        return Err(format!("下载飞书图片 HTTP {}", status.as_u16()));
    }
    Err("下载飞书图片重试耗尽".into())
}
