//! GitHub Token 自动发现与域名白名单附加（`docs/autonomy-architecture.md` §6.3 Token 解析链）。
//! 安全红线：token 绝不写入日志、错误消息、telemetry 或磁盘；只允许发往 api.github.com / codeload.github.com。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const POSITIVE_TTL_SECS: u64 = 30 * 60;
const NEGATIVE_TTL_SECS: u64 = 5 * 60;
const GH_TIMEOUT_SECS: u64 = 5;

struct TokenCache {
    token: Option<String>,
    fetched_at: Instant,
}

fn cache_slot() -> &'static Mutex<Option<TokenCache>> {
    static SLOT: OnceLock<Mutex<Option<TokenCache>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn non_empty_token(v: &str) -> Option<String> {
    let t = v.trim();
    if t.is_empty() { None } else { Some(t.to_string()) }
}

/// 纯函数：按优先级从两组 (key, value) 环境变量中取 token。
pub(crate) fn token_from_env_pairs(process_env: &[(String, String)], login_env: &[(String, String)]) -> Option<String> {
    let lookup = |pairs: &[(String, String)], key: &str| {
        pairs.iter().find(|(k, _)| k == key).and_then(|(_, v)| non_empty_token(v))
    };
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Some(t) = lookup(process_env, key) {
            return Some(t);
        }
    }
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Some(t) = lookup(login_env, key) {
            return Some(t);
        }
    }
    None
}

/// 纯函数：gh 可执行文件候选路径（按优先级去重）。
pub(crate) fn gh_binary_candidates(login_path: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in login_path.split(':').filter(|d| d.starts_with('/') && !d.is_empty()) {
        let p = Path::new(dir).join("gh");
        if !out.contains(&p) {
            out.push(p);
        }
    }
    for fixed in ["/opt/homebrew/bin/gh", "/usr/local/bin/gh"] {
        let p = PathBuf::from(fixed);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out.push(PathBuf::from("gh"));
    out
}

fn is_executable_file(p: &Path) -> bool {
    if !p.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// 纯函数：解析 `gh auth token` 输出，拒绝多行错误文本或空输出。
pub(crate) fn parse_gh_token_output(success: bool, stdout: &[u8]) -> Option<String> {
    if !success {
        return None;
    }
    let text = std::str::from_utf8(stdout).ok()?.trim();
    if text.len() < 8 || text.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    Some(text.to_string())
}

/// 纯函数：仅对 https 且 host 精确等于 api.github.com / codeload.github.com 的 URL 返回 token。
pub(crate) fn github_auth_for_url(token: Option<&str>, url: &str) -> Option<String> {
    let token = token.and_then(non_empty_token)?;
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() {
        return None;
    }
    match parsed.host_str() {
        Some("api.github.com") | Some("codeload.github.com") => Some(token),
        _ => None,
    }
}

async fn run_gh_auth_token(login_env: &[(String, String)]) -> Option<String> {
    let login_path = login_env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let candidates = gh_binary_candidates(login_path);
    let chosen: PathBuf = candidates
        .iter()
        .find(|p| p.parent().map(|d| !d.as_os_str().is_empty()).unwrap_or(false) && is_executable_file(p))
        .cloned()
        .unwrap_or_else(|| PathBuf::from("gh"));

    let mut cmd = tokio::process::Command::new(&chosen);
    cmd.arg("auth")
        .arg("token")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in ["PATH", "HOME", "GH_CONFIG_DIR", "XDG_CONFIG_HOME"] {
        if let Some((_, v)) = login_env.iter().find(|(k, _)| k == key) {
            if !v.trim().is_empty() {
                cmd.env(key, v);
            }
        }
    }
    let out = tokio::time::timeout(Duration::from_secs(GH_TIMEOUT_SECS), cmd.output())
        .await
        .ok()?
        .ok()?;
    parse_gh_token_output(out.status.success(), &out.stdout)
}

/// 解析本机 GitHub token（env → 登录 shell env → gh CLI），带进程内 TTL 缓存。
pub(crate) async fn resolve_github_token() -> Option<String> {
    {
        let guard = cache_slot().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.as_ref() {
            let ttl = if entry.token.is_some() { POSITIVE_TTL_SECS } else { NEGATIVE_TTL_SECS };
            if entry.fetched_at.elapsed() < Duration::from_secs(ttl) {
                return entry.token.clone();
            }
        }
    }

    let process_env: Vec<(String, String)> = ["GITHUB_TOKEN", "GH_TOKEN"]
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| ((*k).to_string(), v)))
        .collect();
    let login_env: Vec<(String, String)> = crate::app_settings::get_login_shell_env().to_vec();
    let token = match token_from_env_pairs(&process_env, &login_env) {
        Some(t) => Some(t),
        None => run_gh_auth_token(&login_env).await,
    };

    {
        let mut guard = cache_slot().lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(TokenCache { token: token.clone(), fetched_at: Instant::now() });
    }
    token
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    }

    #[test]
    fn env_precedence_process_then_login_then_gh_fallback() {
        let proc = pairs(&[("GH_TOKEN", "ghp_proc_gh"), ("GITHUB_TOKEN", "  "), ("HOME", "/u")]);
        let login = pairs(&[("GITHUB_TOKEN", "ghp_login_main")]);
        assert_eq!(token_from_env_pairs(&proc, &login).as_deref(), Some("ghp_proc_gh"));

        let proc2 = pairs(&[("GITHUB_TOKEN", "   ")]);
        assert_eq!(token_from_env_pairs(&proc2, &login).as_deref(), Some("ghp_login_main"));
        assert_eq!(token_from_env_pairs(&proc2, &[]), None);
    }

    #[test]
    fn gh_binary_candidates_dedup_and_fallback() {
        let c = gh_binary_candidates("/opt/homebrew/bin:/usr/bin:/opt/homebrew/bin");
        assert_eq!(c.first().map(|p| p.to_string_lossy().into_owned()), Some("/opt/homebrew/bin/gh".to_string()));
        let unique: std::collections::HashSet<_> = c.iter().collect();
        assert_eq!(unique.len(), c.len());
        assert_eq!(c.last().map(|p| p.to_string_lossy().into_owned()), Some("gh".to_string()));
        assert!(c.contains(&PathBuf::from("/usr/bin/gh")));
    }

    #[test]
    fn parse_gh_output_rejects_multiline_and_short_noise() {
        assert_eq!(parse_gh_token_output(true, b"ghp_exampletoken123456\n").as_deref(), Some("ghp_exampletoken123456"));
        assert_eq!(parse_gh_token_output(false, b"ghp_exampletoken123456"), None);
        assert_eq!(parse_gh_token_output(true, b"error: line1\nline2"), None);
        assert_eq!(parse_gh_token_output(true, b"short"), None);
        assert_eq!(parse_gh_token_output(true, b""), None);
    }

    #[test]
    fn github_auth_domain_allowlist_is_strict() {
        let tok = Some("ghp_secretdummy123456");
        assert_eq!(github_auth_for_url(tok, "https://api.github.com/search/repositories?q=x").as_deref(), tok);
        assert_eq!(github_auth_for_url(tok, "https://codeload.github.com/a/b/tar.gz/main").as_deref(), tok);

        for bad in [
            "https://api.github.com.evil.com/x",
            "https://api.github.com@evil.com/x",
            "https://user:pass@api.github.com/x",
            "http://api.github.com/x",
            "https://github.com/owner/repo",
            "https://raw.githubusercontent.com/owner/repo/main/SKILL.md",
            "https://registry.npmjs.org/foo",
        ] {
            assert!(github_auth_for_url(tok, bad).is_none(), "must reject {bad}");
        }
        assert!(github_auth_for_url(None, "https://api.github.com/x").is_none());
        assert!(github_auth_for_url(Some("   "), "https://api.github.com/x").is_none());
    }

    /// 实机验证：读取真实 gh 登录态并调用 /rate_limit 与 search，断言认证额度生效（不输出任何 token）。
    #[test]
    #[ignore]
    fn live_gh_cli_token_resolves_and_authenticates_api_github() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            // 清掉当前缓存再强制走解析链
            {
                let mut guard = cache_slot().lock().unwrap_or_else(|e| e.into_inner());
                *guard = None;
            }
            let tok = resolve_github_token().await.expect("expected local GitHub token from env or gh auth token");
            assert!(tok.len() >= 20);
            let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().unwrap();
            let resp = client
                .get("https://api.github.com/rate_limit")
                .header("User-Agent", "FlowRouter-Capability-Test")
                .bearer_auth(&tok)
                .send()
                .await
                .unwrap();
            assert!(resp.status().is_success());
            let v: serde_json::Value = resp.json().await.unwrap();
            let core_limit = v["resources"]["core"]["limit"].as_u64().unwrap_or(0);
            let search_limit = v["resources"]["search"]["limit"].as_u64().unwrap_or(0);
            assert!(core_limit >= 1000, "expected authenticated core rate limit, got {core_limit}");
            assert!(search_limit >= 30, "expected authenticated search rate limit, got {search_limit}");
            println!("live github auth OK: core_limit={core_limit}, search_limit={search_limit}");
        });
    }
}
