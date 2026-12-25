//! 微信 iLink 媒体出站（图片 / 视频 / 文件）：协议对齐 `cc-connect` `platform/weixin`（`media_outbound.go` / `cdn.go`）。
//! 流程：`ilink/bot/getuploadurl` 预签名 → AES-128-ECB+PKCS#7 加密明文 → POST 密文到微信 CDN（响应头 `x-encrypted-param`）
//! → `ilink/bot/sendmessage` 携带 `media{encrypt_query_param, aes_key: base64(hex), encrypt_type:1}`。
//! 安全红线：token 只发官方 API 域名，密文上传目标仅允许 `https://*.weixin.qq.com` / `*.wechat.com` 且禁重定向；
//! CDN 上传 5xx 可有限重试，`sendmessage` **绝不自动重试**（`ret=-2` 为 iLink 限流，重试会加重处罚，对齐上游 issue #1742）。

use std::io::Read as _;
use std::path::Path;

use base64::Engine as _;
use serde_json::{json, Value};

use super::crypto::aes128_ecb_encrypt_pkcs7;
use crate::autonomy::store::truncate_chars;
use super::{
    http_client, ilink_post, is_official_weixin_host_url, load_persisted_state, load_wechat_config,
    percent_encode_query, send_wechat_text, CHANNEL_VERSION, DEFAULT_CDN_BASE_URL, WeChatConfig,
};

const MAX_MEDIA_BYTES: usize = 50 * 1024 * 1024;
const CDN_UPLOAD_ATTEMPTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Image,
    Video,
    File,
}

pub(crate) fn classify_media(data: &[u8], file_name: &str) -> MediaKind {
    let ext = Path::new(file_name)
        .extension()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let is_img_magic = data.starts_with(&[0xFF, 0xD8, 0xFF])
        || data.starts_with(b"\x89PNG\r\n\x1a\n")
        || data.starts_with(b"GIF87a")
        || data.starts_with(b"GIF89a")
        || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP");
    if is_img_magic || matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
        return MediaKind::Image;
    }
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "webm") {
        return MediaKind::Video;
    }
    MediaKind::File
}

pub(crate) fn build_cdn_upload_url(cdn_base: &str, upload_param: &str, filekey: &str) -> String {
    format!(
        "{}/upload?encrypted_query_param={}&filekey={}",
        cdn_base.trim_end_matches('/'),
        percent_encode_query(upload_param),
        percent_encode_query(filekey)
    )
}

/// CDN 密文上传 URL 白名单：https + 微信官方 CDN 域名（含 `upload_full_url` 可能指向 `.wechat.com`）。
pub(crate) fn is_safe_weixin_cdn_url(raw: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(raw) else { return false };
    if u.scheme() != "https" {
        return false;
    }
    u.host_str()
        .map(|h| {
            let hl = h.to_lowercase();
            hl == "weixin.qq.com"
                || hl.ends_with(".weixin.qq.com")
                || hl.ends_with(".wechat.com")
        })
        .unwrap_or(false)
}

fn random_16_bytes() -> [u8; 16] {
    let mut k = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut k).is_ok() {
            return k;
        }
    }
    // 极端兜底（双 UUID 熵）
    let a = uuid::Uuid::new_v4();
    k.copy_from_slice(a.as_bytes());
    k
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

struct UploadedRef {
    download_param: String,
    api_aes_key: String,
    cipher_size: usize,
}

fn pick_cdn_upload_url(cfg: &WeChatConfig, resp: &Value, filekey: &str) -> Result<String, String> {
    let full_url = resp.get("upload_full_url").and_then(Value::as_str).unwrap_or("").trim();
    let param = resp.get("upload_param").and_then(Value::as_str).unwrap_or("").trim();
    if !full_url.is_empty() && is_safe_weixin_cdn_url(full_url) {
        return Ok(full_url.to_string());
    }
    if !param.is_empty() {
        let base = if is_official_weixin_host_url(&cfg.cdn_base_url) {
            cfg.cdn_base_url.trim_end_matches('/')
        } else {
            DEFAULT_CDN_BASE_URL
        };
        return Ok(build_cdn_upload_url(base, param, filekey));
    }
    if !full_url.is_empty() {
        return Err("getuploadurl 返回的上传地址非微信官方域名，已拒绝上传以保护数据安全".into());
    }
    Err("getuploadurl 未返回 upload_full_url 或 upload_param".into())
}

async fn upload_to_cdn(cfg: &WeChatConfig, to_user_id: &str, plaintext: &[u8], media_type: i64) -> Result<UploadedRef, String> {
    if plaintext.is_empty() {
        return Err("微信媒体内容为空".into());
    }
    if plaintext.len() > MAX_MEDIA_BYTES {
        return Err(format!("文件超过 {}MB 上限", MAX_MEDIA_BYTES / 1024 / 1024));
    }
    if !is_official_weixin_host_url(&cfg.base_url) {
        return Err("微信 baseUrl 非官方域名，拒绝发送凭证".into());
    }
    let key = random_16_bytes();
    let key_hex = hex_lower(&key);
    let raw_size = plaintext.len();
    let padded_size = ((raw_size + 16) / 16) * 16;
    let filekey = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())[..32].to_string();

    let body = json!({
        "filekey": filekey,
        "media_type": media_type,
        "to_user_id": to_user_id,
        "rawsize": raw_size,
        "rawfilemd5": md5_hex(plaintext),
        "filesize": padded_size,
        "no_need_thumb": true,
        "aeskey": key_hex,
        "base_info": { "channel_version": CHANNEL_VERSION }
    });
    let resp = ilink_post(cfg, "ilink/bot/getuploadurl", body, 15_000).await?;
    let ret = resp.get("ret").and_then(Value::as_i64).unwrap_or(0);
    let errcode = resp.get("errcode").and_then(Value::as_i64).unwrap_or(0);
    if ret != 0 || errcode != 0 {
        let errmsg = resp.get("errmsg").and_then(Value::as_str).unwrap_or("");
        return Err(format!("微信 getuploadurl 被拒（ret={ret}, errcode={errcode}, {}）", truncate_chars(errmsg, 120).0));
    }
    let upload_url = pick_cdn_upload_url(cfg, &resp, &filekey)?;
    let ciphertext = aes128_ecb_encrypt_pkcs7(plaintext, &key)?;

    let client = http_client()?;
    let mut last_err = String::new();
    for attempt in 1..=CDN_UPLOAD_ATTEMPTS {
        let send_res = client
            .post(&upload_url)
            .header("Content-Type", "application/octet-stream")
            .timeout(std::time::Duration::from_secs(60))
            .body(ciphertext.clone())
            .send()
            .await;
        let resp = match send_res {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("CDN 上传网络错误（第 {attempt} 次）：{}", e.without_url());
                if attempt < CDN_UPLOAD_ATTEMPTS {
                    tokio::time::sleep(std::time::Duration::from_millis(600 * attempt as u64)).await;
                    continue;
                }
                break;
            }
        };
        let status = resp.status().as_u16();
        let err_hdr = resp
            .headers()
            .get("x-error-message")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if (200..300).contains(&status) {
            let dl = resp
                .headers()
                .get("x-encrypted-param")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .trim()
                .to_string();
            if !dl.is_empty() {
                let aes_b64 = base64::engine::general_purpose::STANDARD.encode(key_hex.as_bytes());
                return Ok(UploadedRef {
                    download_param: dl,
                    api_aes_key: aes_b64,
                    cipher_size: ciphertext.len(),
                });
            }
            last_err = format!("CDN 响应缺少 x-encrypted-param（第 {attempt} 次）");
        } else if (400..500).contains(&status) {
            // 4xx 客户端错误绝不重试
            let extra = if err_hdr.is_empty() { "".to_string() } else { format!("：{}", truncate_chars(&err_hdr, 100).0) };
            return Err(format!("微信 CDN 上传被拒（HTTP {status}{extra}）"));
        } else {
            last_err = format!("CDN 上传服务端错误 HTTP {status}（第 {attempt} 次）");
        }
        if attempt < CDN_UPLOAD_ATTEMPTS {
            tokio::time::sleep(std::time::Duration::from_millis(600 * attempt as u64)).await;
        }
    }
    Err(format!("微信 CDN 上传失败（已尝试 {CDN_UPLOAD_ATTEMPTS} 次）：{last_err}"))
}

/// 发送图片/视频/普通文件到指定微信用户 `user_id`（必须有该用户的 `context_token`；`caption` 非空先发一段说明文字）。
/// 返回可读的简短成功描述（不含任何 token）。
pub(crate) async fn send_wechat_media(user_id: &str, file_path: &str, caption: Option<&str>) -> Result<String, String> {
    let user_id = user_id.trim().to_string();
    if user_id.is_empty() {
        return Err("微信接收 user_id 为空".into());
    }
    let p = Path::new(file_path);
    let meta = std::fs::metadata(p).map_err(|_| format!("文件不存在或不可读：{file_path}"))?;
    if !meta.is_file() {
        return Err(format!("目标不是普通文件：{file_path}"));
    }
    if meta.len() == 0 || meta.len() > MAX_MEDIA_BYTES as u64 {
        return Err(format!("文件大小需在 1B–{}MB 之间（当前 {}B）", MAX_MEDIA_BYTES / 1024 / 1024, meta.len()));
    }
    let cfg = load_wechat_config();
    if cfg.token.trim().is_empty() {
        return Err("微信 token 未配置（请在 设置 → 远程入口 配置微信）".into());
    }
    let context_token = load_persisted_state().context_tokens.get(&user_id).cloned().unwrap_or_default();
    if context_token.trim().is_empty() {
        return Err(format!("缺少该微信用户的 context_token（请让对方先在微信里给机器人发一句话激活对话）"));
    }

    let bytes = std::fs::read(p).map_err(|e| format!("读取文件失败：{e}"))?;
    let file_name = p.file_name().map(|s| s.to_string_lossy().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "file.bin".to_string());
    if let Some(cap) = caption.map(str::trim).filter(|s| !s.is_empty()) {
        send_wechat_text(&user_id, cap).await?;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }

    let kind = classify_media(&bytes, &file_name);
    let media_type = match kind {
        MediaKind::Image => 1,
        MediaKind::Video => 2,
        MediaKind::File => 3,
    };
    let up = upload_to_cdn(&cfg, &user_id, &bytes, media_type).await?;
    let media_obj = json!({
        "encrypt_query_param": up.download_param,
        "aes_key": up.api_aes_key,
        "encrypt_type": 1,
    });
    let item = match kind {
        MediaKind::Image => json!({ "type": 2, "image_item": { "media": media_obj, "mid_size": up.cipher_size } }),
        MediaKind::Video => json!({ "type": 5, "video_item": { "media": media_obj, "video_size": up.cipher_size } }),
        MediaKind::File => json!({ "type": 4, "file_item": { "media": media_obj, "file_name": file_name, "len": bytes.len().to_string() } }),
    };
    let msg = json!({
        "from_user_id": "",
        "to_user_id": user_id,
        "client_id": uuid::Uuid::new_v4().to_string(),
        "message_type": 2,
        "message_state": 2,
        "item_list": [item],
        "context_token": context_token,
    });
    let body = json!({
        "msg": msg,
        "base_info": { "channel_version": CHANNEL_VERSION },
    });
    // sendmessage 绝不自动重试（防 iLink ret=-2 限流加重处罚）
    let resp = ilink_post(&cfg, "ilink/bot/sendmessage", body, 15_000).await?;
    let ret = resp.get("ret").and_then(Value::as_i64).unwrap_or(0);
    let errcode = resp.get("errcode").and_then(Value::as_i64).unwrap_or(0);
    if ret != 0 || errcode != 0 {
        if ret == -2 || errcode == -2 {
            return Err("微信 iLink 发送限流（ret=-2），为保护机器人不被加重处罚未重试，请等 5–10 分钟后再发".into());
        }
        let errmsg = resp.get("errmsg").and_then(Value::as_str).unwrap_or("");
        return Err(format!("微信 sendmessage 被拒（ret={ret}, errcode={errcode}, {}）", truncate_chars(errmsg, 120).0));
    }
    Ok(format!("已发送{}「{}」", match kind { MediaKind::Image => "图片", MediaKind::Video => "视频", MediaKind::File => "文件" }, file_name))
}

/// 本人默认微信 user_id（优先白名单锁定用户，其次已有 context_token 的用户）。
pub(crate) fn default_self_wechat_user() -> Option<String> {
    let cfg = load_wechat_config();
    if let Some(u) = cfg.allowed_user_ids.iter().map(|s| s.trim()).find(|s| !s.is_empty()) {
        return Some(u.to_string());
    }
    let st = load_persisted_state();
    st.context_tokens.keys().next().cloned()
}

// ── 纯 Rust MD5（RFC 1321，getuploadurl 要求明文 `rawfilemd5` 字段，零新增 Cargo 依赖） ──

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

pub(crate) fn md5_hex(input: &[u8]) -> String {
    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for block in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = if i < 16 {
                ((b & c) | ((!b) & d), i)
            } else if i < 32 {
                ((d & b) | ((!d) & c), (5 * i + 1) % 16)
            } else if i < 48 {
                (b ^ c ^ d, (3 * i + 5) % 16)
            } else {
                (c ^ (b | !d), (7 * i) % 16)
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(MD5_S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for v in [a0, b0, c0, d0] {
        for b in v.to_le_bytes() {
            out.push_str(&format!("{b:02x}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_standard_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        assert_eq!(
            md5_hex(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn media_classification_and_upload_url_whitelist() {
        assert_eq!(classify_media(b"\x89PNG\r\n\x1a\n1234", "x.png"), MediaKind::Image);
        assert_eq!(classify_media(b"plain", "logo.png"), MediaKind::Image);
        assert_eq!(classify_media(b"RIFFxxxxWEBPVP8 ", "a.bin"), MediaKind::Image);
        assert_eq!(classify_media(b"ftyp", "clip.mp4"), MediaKind::Video);
        assert_eq!(classify_media(b"pdf bytes", "doc.pdf"), MediaKind::File);

        assert!(is_safe_weixin_cdn_url("https://novac2c.cdn.weixin.qq.com/c2c/upload?a=1"));
        assert!(is_safe_weixin_cdn_url("https://szcdn.weixin.qq.com/upload"));
        assert!(is_safe_weixin_cdn_url("https://cdn.wechat.com/upload"));
        for bad in [
            "http://cdn.weixin.qq.com/upload",
            "https://cdn.weixin.qq.com.evil.com/upload",
            "https://evil.com/upload",
            "not-a-url",
        ] {
            assert!(!is_safe_weixin_cdn_url(bad), "should reject {bad}");
        }
        let built = build_cdn_upload_url("https://cdn.weixin.qq.com/c2c/", "a+b/c==", "fk 1");
        assert_eq!(built, "https://cdn.weixin.qq.com/c2c/upload?encrypted_query_param=a%2Bb%2Fc%3D%3D&filekey=fk%201");
    }

    #[test]
    fn pick_upload_url_rejects_untrusted_full_url_and_falls_back_param() {
        let cfg = WeChatConfig::default();
        let bad_full_only = json!({ "upload_full_url": "https://evil.example.com/up" });
        assert!(pick_cdn_upload_url(&cfg, &bad_full_only, "fk").is_err());

        let both = json!({ "upload_full_url": "https://evil.example.com/up", "upload_param": "param+1" });
        let u = pick_cdn_upload_url(&cfg, &both, "fk").unwrap();
        assert!(u.starts_with("https://novac2c.cdn.weixin.qq.com/c2c/upload?"), "falls back to official cdn base: {u}");
    }
}
