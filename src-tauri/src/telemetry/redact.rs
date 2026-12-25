//! 落盘前统一脱敏、内容开关过滤与单事件大小封顶。全部为纯函数（接收字符串/JSON 值，
//! 返回新值），不读写文件，单测可直接构造夹具断言「原文子串绝不出现」。

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::autonomy::store::truncate_chars;

/// data 内单个字符串字段的最大字符数（截断防爆内存）。
const MAX_FIELD_CHARS: usize = 2000;

static RE_PRIVKEY: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
        .expect("valid privkey regex")
});

static RE_TOKEN_PREFIX: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"\b(?:sk-[A-Za-z0-9_\-]{16,}|ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[baprs]-[A-Za-z0-9\-]{10,}|AKIA[0-9A-Z]{16})\b",
    )
    .expect("valid token prefix regex")
});

static RE_AUTH_HEADER: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:authorization|proxy-authorization|cookie|set-cookie|x-api-key)\s*[:=]\s*(?:Bearer\s+|Basic\s+)?(?P<secret>[A-Za-z0-9._~+/=\-]{4,})")
        .expect("valid auth header regex")
});

static RE_KV_SECRET: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)\b(?:api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|token|secret|password|passwd)"?\s*[:=]\s*"?(?P<secret>[A-Za-z0-9._~+/=\-]{6,})"#)
        .expect("valid kv secret regex")
});

static RE_URL_SECRET: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)[?&](?:token|access_token|api_key|apikey|key|secret|auth)=(?P<secret>[^&#\s"']+)"#)
        .expect("valid url secret regex")
});

static RE_LONG_HEX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b[A-Fa-f0-9]{40,}\b").expect("valid hex regex"));

// 不含 `/`：避免把 50 字符的文件路径当成 base64 抹掉。
static RE_LONG_B64: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b[A-Za-z0-9+_=\-]{40,}\b").expect("valid b64 regex"));

/// 仅把正则命名组 `secret` 匹配的片段替换为 `[REDACTED]`，保留前缀（键名、引号、头名）与后缀原样。
fn replace_named_secret(re: &Regex, input: &str) -> String {
    re.replace_all(input, |caps: &regex::Captures<'_>| {
        let full = caps.get(0).expect("whole match exists");
        match caps.name("secret") {
            Some(sec) => {
                let s = sec.start() - full.start();
                let e = sec.end() - full.start();
                format!("{}[REDACTED]{}", &full.as_str()[..s], &full.as_str()[e..])
            }
            None => "[REDACTED]".to_string(),
        }
    })
    .into_owned()
}

pub(crate) fn redact_text(input: &str) -> String {
    redact_text_with_home(input, None)
}

pub(crate) fn redact_text_with_home(input: &str, home: Option<&str>) -> String {
    let mut s = input.to_string();
    // 先把家目录缩成 ~，避免长路径进入后续匹配。
    if let Some(h) = home.filter(|h| h.len() > 4) {
        if s.contains(h) {
            s = s.replace(h, "~");
        }
    }
    s = RE_PRIVKEY.replace_all(&s, "[REDACTED]").into_owned();
    s = RE_TOKEN_PREFIX.replace_all(&s, "[REDACTED]").into_owned();
    s = replace_named_secret(&RE_AUTH_HEADER, &s);
    s = replace_named_secret(&RE_KV_SECRET, &s);
    s = replace_named_secret(&RE_URL_SECRET, &s);
    s = RE_LONG_HEX.replace_all(&s, "[REDACTED]").into_owned();
    s = RE_LONG_B64
        .replace_all(&s, |caps: &regex::Captures<'_>| {
            let text = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let has_alpha = text.bytes().any(|b| b.is_ascii_alphabetic());
            let has_digit = text.bytes().any(|b| b.is_ascii_digit());
            if has_alpha && has_digit {
                "[REDACTED]".to_string()
            } else {
                text.to_string()
            }
        })
        .into_owned();
    s
}

fn redact_json_strings(value: &mut Value, home: Option<&str>) {
    match value {
        Value::String(s) => {
            let cleaned = redact_text_with_home(s, home);
            let (truncated, _) = truncate_chars(&cleaned, MAX_FIELD_CHARS);
            *s = truncated;
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                redact_json_strings(item, home);
            }
        }
        Value::Object(obj) => {
            for (_, v) in obj.iter_mut() {
                redact_json_strings(v, home);
            }
        }
        _ => {}
    }
}

/// 内容开关关闭时不写的可选内容字段（都不在 catalog 必填字段里，去掉后仍满足校验）。
const CONTENT_FIELD_KEYS: [&str; 7] = [
    "promptExcerpt",
    "failureReason",
    "errorMessage",
    "note",
    "sample",
    "textExcerpt",
    "evidence",
];

/// `value` 参数为信封中的 **`data` 对象本身**（调用方 `build_envelope` 直接传 `data`）。
pub(crate) fn redact_value_with_home(value: &mut Value, content_enabled: bool, home: Option<&str>) {
    if !content_enabled {
        if let Some(data_obj) = value.as_object_mut() {
            for key in CONTENT_FIELD_KEYS {
                data_obj.remove(key);
            }
        }
    }
    redact_json_strings(value, home);
}

/// 保证序列化后的信封不超过 `max_bytes`（默认 8192）。优先折半截断 data 里最长的字符串，
/// 仍超限时把 data 收敛为 `{ "truncated": true }` 骨架。确定性、必终止。
pub(crate) fn cap_envelope_size(envelope: &mut Value, max_bytes: usize) {
    for _ in 0..24 {
        let len = serde_json::to_string(envelope).map(|s| s.len()).unwrap_or(0);
        if len <= max_bytes {
            return;
        }
        let mut shrunk = false;
        if let Some(data) = envelope.get_mut("data").and_then(Value::as_object_mut) {
            let longest_key = data
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.chars().count())))
                .max_by_key(|(_, n)| *n);
            if let Some((key, n)) = longest_key {
                if n > 64 {
                    if let Some(Value::String(s)) = data.get(&key) {
                        let (short, _) = truncate_chars(s, n / 2);
                        data.insert(key, Value::String(short));
                    }
                    data.insert("truncated".to_string(), Value::Bool(true));
                    shrunk = true;
                } else if !data.is_empty() && !(data.len() == 1 && data.contains_key("truncated")) {
                    data.clear();
                    data.insert("truncated".to_string(), Value::Bool(true));
                    shrunk = true;
                }
            } else if !data.is_empty() && !(data.len() == 1 && data.contains_key("truncated")) {
                data.clear();
                data.insert("truncated".to_string(), Value::Bool(true));
                shrunk = true;
            }
        }
        if !shrunk {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_api_keys_and_github_tokens() {
        let sk = "sk-abcdefghijklmnop1234";
        let gh = "ghp_abcdefghijklmnopqrst1234";
        let gh_pat = "github_pat_11ABCDEFGHIJ_abcdefghijklmnopqrstuvwxyz";
        let ak = "AKIAIOSFODNN7EXAMPLE";
        let text = format!("key={sk} other={gh} pat={gh_pat} aws={ak}");
        let out = redact_text(&text);
        for secret in [sk, gh, gh_pat, ak] {
            assert!(!out.contains(secret), "secret leaked: {secret}");
        }
        assert!(out.contains("[REDACTED]"));
    }

    #[test]
    fn redacts_private_key_and_auth_headers() {
        let input = "-----BEGIN RSA PRIVATE KEY-----\nMIItestsecretline789\n-----END RSA PRIVATE KEY-----\nAuthorization: Bearer supersecrettokenvalue123\nCookie: session=abcdef123456789";
        let out = redact_text(input);
        assert!(!out.contains("MIItestsecretline789"), "private key body leaked");
        assert!(!out.contains("supersecrettokenvalue123"), "bearer token leaked");
        assert!(!out.contains("session=abcdef123456789"), "cookie value leaked");
        assert!(out.contains("Authorization: Bearer [REDACTED]"));
    }

    #[test]
    fn redacts_json_embedded_secret_fields() {
        let input = r#"config: {"api_key": "abcd1234efgh5678", "token": "tok_abcdef123456789"}, normal: "keep-me""#;
        let out = redact_text(input);
        assert!(out.contains(r#""api_key": "[REDACTED]""#), "got: {out}");
        assert!(out.contains(r#""token": "[REDACTED]""#), "got: {out}");
        assert!(out.contains("keep-me"));
        assert!(!out.contains("abcd1234efgh5678"));
        assert!(!out.contains("tok_abcdef123456789"));
    }

    #[test]
    fn redacts_url_tokens_and_long_base64_not_model_names() {
        let input = "https://x.test/a?token=supersecretvalue123&ok=1";
        let out = redact_text(input);
        assert_eq!(out, "https://x.test/a?token=[REDACTED]&ok=1");

        let long_hex = "a".repeat(20) + &"0123456789abcdef0123456789abcdef".to_string();
        assert_eq!(long_hex.len(), 52);
        let with_hex = format!("hash={long_hex}");
        assert!(!redact_text(&with_hex).contains(&long_hex));

        for name in [
            "deepseek-v4.1-flash",
            "ccs-claude-ollama--deepseek-v4.1-flash",
            "ccs-claude-kimi--k3.2-flash[1m]",
        ] {
            assert_eq!(redact_text(name), name, "model name must not be redacted");
        }
    }

    #[test]
    fn home_path_replaced_by_tilde() {
        let out = redact_text_with_home(
            "/Users/someone/.nezha/projects/project-1234567890abcdef/tasks.json",
            Some("/Users/someone"),
        );
        assert_eq!(out, "~/.nezha/projects/project-1234567890abcdef/tasks.json");
    }

    #[test]
    fn redact_value_recurses_nested_fields() {
        let mut v = json!({
            "data": {
                "prompt": "sk-abcdefghijklmnop1234",
                "nested": [{"cmd": "export api_key=abcdef1234567890"}],
                "count": 5
            }
        });
        redact_value_with_home(&mut v, true, None);
        let s = serde_json::to_string(&v).unwrap();
        assert!(!s.contains("sk-abcdefghijklmnop1234"));
        assert!(!s.contains("abcdef1234567890"));
        assert_eq!(v["data"]["count"], 5);
    }

    #[test]
    fn content_flag_strips_excerpt_fields() {
        // 入参是 data 对象本身（与 build_envelope 的调用方式一致）。
        let mut v = json!({
            "source": "manual",
            "promptExcerpt": "我的私密需求内容",
            "failureReason": "含路径报错原文",
            "turns": 3
        });
        redact_value_with_home(&mut v, false, None);
        assert!(v.get("promptExcerpt").is_none());
        assert!(v.get("failureReason").is_none());
        assert_eq!(v["source"], "manual");
        assert_eq!(v["turns"], 3);
    }

    #[test]
    fn envelope_never_exceeds_8kb() {
        let mut env = json!({
            "v": 1,
            "ts": 1,
            "id": "x",
            "kind": "task.created",
            "domain": "task",
            "actor": "host",
            "data": {
                "source": "manual",
                "promptExcerpt": "很长的提示词内容😀".repeat(1200)
            }
        });
        cap_envelope_size(&mut env, 8192);
        let raw = serde_json::to_string(&env).unwrap();
        assert!(raw.len() <= 8192, "envelope bytes = {}", raw.len());
        assert_eq!(env["data"]["truncated"], true);
        assert_eq!(env["data"]["source"], "manual");
    }
}
