//! 飞书原生图片 / 文件出站（`/im/v1/images` + `msg_type=image`，`/im/v1/files` + `msg_type=file`）。
//! 纯 JSON / multipart 发送，非卡片消息，因此不需要 `card.action.trigger` 卡片回调；token 过期自动刷新一次。

use std::time::Duration;

use serde_json::{json, Value};

use super::model::{clean_text, normalize_feishu_domain, FeishuConfig};
use super::ws::{http_client, is_token_invalid_code, post_im_card};

const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024; // 飞书图片消息上传官方上限 10MB
const MAX_FILE_BYTES: usize = 30 * 1024 * 1024; // 飞书文件上传上限 30MB

fn safe_header_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(128)
        .collect()
}

fn safe_file_name(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0') && !c.is_control())
        .take(120)
        .collect();
    if cleaned.trim().is_empty() { "file.bin".to_string() } else { cleaned }
}

/// 手写 multipart/form-data body（避免为 reqwest 额外引入 multipart 特性或依赖；纯函数可单测）。
pub(crate) fn build_multipart_body(
    boundary: &str,
    fields: &[(&str, &str)],
    file_field: &str,
    file_name: &str,
    file_bytes: &[u8],
) -> Vec<u8> {
    let b = safe_header_token(boundary);
    let fname = safe_file_name(file_name);
    let mut out: Vec<u8> = Vec::with_capacity(file_bytes.len() + 1024);
    for (k, v) in fields {
        let key = safe_header_token(k);
        let val = v.replace(['\r', '\n'], " ");
        out.extend_from_slice(format!("--{b}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{val}\r\n").as_bytes());
    }
    let ffield = safe_header_token(file_field);
    out.extend_from_slice(
        format!("--{b}\r\nContent-Disposition: form-data; name=\"{ffield}\"; filename=\"{fname}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes(),
    );
    out.extend_from_slice(file_bytes);
    out.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
    out
}

pub(crate) fn is_image_media(data: &[u8], file_name: &str) -> bool {
    let ext = std::path::Path::new(file_name)
        .extension()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
        || data.starts_with(&[0xFF, 0xD8, 0xFF])
        || data.starts_with(b"\x89PNG\r\n\x1a\n")
        || data.starts_with(b"GIF8")
}

fn permission_error_hint(code: i64, msg: &str, what: &str) -> String {
    let m = clean_text(msg, 200);
    if code == 99_991_672 || code == 99_991_679 || code == 99_991_680 || m.to_lowercase().contains("scope") {
        format!(
            "飞书应用缺少{what}所需权限（code={code}）：请到飞书开放平台开发者后台「权限管理」为该应用开通图片/资源权限（图片上传用 `im:image` 或 `im:resource`；文件上传用 `im:resource`），保存后「创建版本并发布」生效，再重发。平台提示：{m}"
        )
    } else {
        format!("飞书{what}失败 code={code}：{m}")
    }
}

async fn upload_bytes(cfg: &FeishuConfig, api_path: &str, fields: &[(&str, &str)], file_field: &str, file_name: &str, bytes: &[u8], what: &str) -> Result<Value, String> {
    let domain = normalize_feishu_domain(&cfg.domain);
    let url = format!("{domain}{api_path}");
    let boundary = format!("flowup{}", uuid::Uuid::new_v4().simple());
    let body = build_multipart_body(&boundary, fields, file_field, file_name, bytes);
    let content_type = format!("multipart/form-data; boundary={boundary}");

    for attempt in 0..2 {
        let token = super::get_cached_token(cfg, attempt == 1).await?;
        let resp = http_client()?
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", &content_type)
            .timeout(Duration::from_secs(60))
            .body(body.clone())
            .send()
            .await
            .map_err(|e| format!("飞书{what}网络错误：{}", e.without_url()))?;
        let status = resp.status().as_u16();
        let raw = resp.bytes().await.map_err(|e| format!("飞书读取上传响应失败：{}", e.without_url()))?;
        let v: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
        let code = v.get("code").and_then(Value::as_i64).unwrap_or(if status == 200 { -1 } else { status as i64 });
        if code == 0 {
            return Ok(v);
        }
        if is_token_invalid_code(code) && attempt == 0 {
            continue;
        }
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(permission_error_hint(code, msg, what));
    }
    Err(format!("飞书{what} token 刷新后仍失败"))
}

async fn post_media_msg(cfg: &FeishuConfig, receive_id_type: &str, receive_id: &str, msg_type: &str, content_json: Value) -> Result<(), String> {
    if receive_id_type != "chat_id" && receive_id_type != "open_id" {
        return Err(format!("非法 receive_id_type：{receive_id_type}（仅支持 chat_id 或 open_id）"));
    }
    if receive_id.trim().is_empty() {
        return Err("飞书接收方 receive_id 为空".into());
    }
    let domain = normalize_feishu_domain(&cfg.domain);
    // receive_id_type 已白名单过滤，URL query 绝不拼接未校验字符串
    let url = format!("{domain}/open-apis/im/v1/messages?receive_id_type={receive_id_type}");
    let content_str = serde_json::to_string(&content_json).map_err(|e| e.to_string())?;
    let body = json!({ "receive_id": receive_id.trim(), "msg_type": msg_type, "content": content_str });

    for attempt in 0..2 {
        let token = super::get_cached_token(cfg, attempt == 1).await?;
        match post_im_card(url.clone(), body.clone(), &token).await {
            Ok(_) => return Ok(()),
            Err((code, msg)) => {
                if is_token_invalid_code(code) && attempt == 0 {
                    continue;
                }
                return Err(permission_error_hint(code, &msg, "消息发送"));
            }
        }
    }
    Err("飞书消息发送重试耗尽".into())
}

pub(crate) async fn send_media_to(
    cfg: &FeishuConfig,
    receive_id_type: &str,
    receive_id: &str,
    file_path: &str,
    caption: Option<&str>,
) -> Result<String, String> {
    let p = std::path::Path::new(file_path);
    let meta = std::fs::metadata(p).map_err(|_| format!("文件不存在或不可读：{file_path}"))?;
    if !meta.is_file() {
        return Err(format!("目标不是普通文件：{file_path}"));
    }
    let bytes = std::fs::read(p).map_err(|e| format!("读取文件失败：{e}"))?;
    let file_name = p
        .file_name()
        .map(|s| safe_file_name(&s.to_string_lossy()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file.bin".to_string());
    let is_img = is_image_media(&bytes, &file_name);
    if is_img && bytes.is_empty() {
        return Err("图片内容为空".into());
    }
    if is_img && bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!("图片超过飞书 {}MB 上限，请先压缩后再发", MAX_IMAGE_BYTES / 1024 / 1024));
    }
    if !is_img && (bytes.is_empty() || bytes.len() > MAX_FILE_BYTES) {
        return Err(format!("文件大小需在 1B–{}MB 之间", MAX_FILE_BYTES / 1024 / 1024));
    }

    if let Some(cap) = caption.map(str::trim).filter(|s| !s.is_empty()) {
        post_media_msg(cfg, receive_id_type, receive_id, "text", json!({ "text": cap })).await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    if is_img {
        let v = upload_bytes(cfg, "/open-apis/im/v1/images", &[("image_type", "message")], "image", &file_name, &bytes, "图片上传").await?;
        let key = v.get("data").and_then(|d| d.get("image_key")).and_then(Value::as_str).unwrap_or("").to_string();
        if key.is_empty() {
            return Err("飞书图片上传返回成功但缺少 image_key".into());
        }
        post_media_msg(cfg, receive_id_type, receive_id, "image", json!({ "image_key": key })).await?;
        Ok(format!("已发送图片「{file_name}」"))
    } else {
        let fname_field = safe_file_name(&file_name);
        let v = upload_bytes(cfg, "/open-apis/im/v1/files", &[("file_type", "stream"), ("file_name", &fname_field)], "file", &file_name, &bytes, "文件上传").await?;
        let key = v.get("data").and_then(|d| d.get("file_key")).and_then(Value::as_str).unwrap_or("").to_string();
        if key.is_empty() {
            return Err("飞书文件上传返回成功但缺少 file_key".into());
        }
        post_media_msg(cfg, receive_id_type, receive_id, "file", json!({ "file_key": key })).await?;
        Ok(format!("已发送文件「{file_name}」"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_body_has_valid_boundaries_fields_and_escaped_filename() {
        let boundary = "flowupTEST123";
        let bytes = b"\x89PNG\r\n\x00\xffbinary";
        let body = build_multipart_body(boundary, &[("image_type", "message")], "image", "bad\"name\r\n.png", bytes);
        let text_head = String::from_utf8_lossy(&body[..body.len().min(360)]);
        assert!(text_head.contains("--flowupTEST123\r\n"));
        assert!(text_head.contains("name=\"image_type\"\r\n\r\nmessage\r\n"));
        assert!(text_head.contains("filename=\"badname.png\""), "quotes and CRLF stripped from filename: {text_head}");
        assert!(body.windows(bytes.len()).any(|w| w == bytes), "raw binary bytes preserved verbatim");
        assert!(body.ends_with(b"\r\n--flowupTEST123--\r\n"));
    }

    #[test]
    fn image_detection_and_size_classification() {
        assert!(is_image_media(b"\x89PNG\r\n\x1a\nxxxx", "a.png"));
        assert!(is_image_media(b"raw", "a.jpg"));
        assert!(!is_image_media(b"%PDF-1.4", "doc.pdf"));
    }
}
