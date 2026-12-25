//! 免费外部能力发现（D2/FR-A10：无需账号、匿名可用、缓存 24h、多源并发互不拖垮）：
//! - 官方 MCP Registry（T1）、npm registry（T2）、GitHub 公开仓库搜索（T3）、本地已缓存 Claude marketplace（T1/T2 本地）；
//! - 网页 HTML 搜索源默认关闭（`capability_web_search_enabled`），开启也只展示链接（`installable=false`）**绝不自动安装**；
//! - 单源超时（8–10s）/限流/解析失败只进 `warnings`，不影响其他源结果。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Local};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::autonomy::store::{hash16_hex, read_json_from, truncate_chars, write_json_atomic};

use super::policy::{is_valid_env_var_name, percent_encode_query, short_display_name};

const SEARCH_TIMEOUT_SECS: u64 = 9;
const CACHE_TTL_MS: i64 = 24 * 3600 * 1000;
const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityCandidate {
    pub source: String,
    pub source_url: String,
    pub name: String,
    pub source_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default)]
    pub description: String,
    pub trust_tier: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stars: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
    pub kind_hint: String,
    pub installable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_command: Option<String>,
    #[serde(default)]
    pub mcp_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_transport: Option<String>,
    #[serde(default)]
    pub mcp_env_vars: Vec<String>,
    #[serde(default)]
    pub mcp_required_env_vars: Vec<String>,
    #[serde(default)]
    pub mcp_header_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_subdir: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverOutcome {
    pub candidates: Vec<CapabilityCandidate>,
    pub warnings: Vec<String>,
    pub from_cache: bool,
}

fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s.trim()).ok().map(|d| d.timestamp_millis())
}

fn clean_text(s: &str, max: usize) -> String {
    truncate_chars(&crate::telemetry::redact::redact_text(s), max).0
}

/// 剥掉 MCP URL 的 userinfo、query（可能带 token）与 fragment，保留 scheme://host[:port]/path。
pub(crate) fn clean_public_mcp_url(raw: &str) -> Option<String> {
    let t = raw.trim();
    let (scheme, rest) = t.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    let no_q = &rest[..end];
    let authority_end = no_q.find('/').unwrap_or(no_q.len());
    let authority = &no_q[..authority_end];
    let host = authority.rsplit_once('@').map(|(_, a)| a).unwrap_or(authority);
    if host.is_empty() {
        return None;
    }
    let path = &no_q[authority_end..];
    Some(format!("{}://{}{}", scheme.to_lowercase(), host, path))
}

fn clean_github_repo_url(raw: &str) -> String {
    let t = raw.trim();
    if let Some(idx) = t.find("github.com/") {
        let after = &t[idx + "github.com/".len()..];
        let parts: Vec<&str> = after.split('/').take(2).collect();
        if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            let repo = parts[1].trim_end_matches(".git");
            return format!("https://github.com/{}/{}", parts[0], repo);
        }
    }
    t.trim_end_matches('/').trim_end_matches(".git").to_string()
}

// ── 纯解析器（直接喂真实接口夹具单测） ─────────────────────────────────────────

pub(crate) fn parse_mcp_registry_response(v: &Value, limit: usize) -> Vec<CapabilityCandidate> {
    let Some(arr) = v.get("servers").and_then(Value::as_array) else { return Vec::new() };
    let mut out = Vec::new();
    for item in arr.iter().take(limit.min(50)) {
        let srv = item.get("server").unwrap_or(item);
        let Some(full_name) = srv.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let name = short_display_name(full_name);
        let version = srv.get("version").and_then(Value::as_str).map(str::to_string);
        let description = clean_text(srv.get("description").and_then(Value::as_str).unwrap_or(""), 300);
        let repo = srv
            .get("repository")
            .and_then(|r| if r.is_string() { r.as_str() } else { r.get("url").and_then(Value::as_str) })
            .filter(|s| s.starts_with("http"))
            .map(str::to_string);
        let source_url = repo.clone().unwrap_or_else(|| {
            format!("https://registry.modelcontextprotocol.io/servers/{}", percent_encode_query(full_name))
        });

        let mut mcp_command = None;
        let mut mcp_args = Vec::new();
        let mut mcp_url = None;
        let mut mcp_transport = None;
        let mut mcp_env_vars = Vec::new();
        let mut mcp_required_env_vars = Vec::new();
        let mut mcp_header_names = Vec::new();
        let mut package_spec = None;
        let mut installable = false;
        let mut desc_extra = String::new();

        // 优先 remotes（远程 HTTP/SSE 免下载本地代码）
        if let Some(remotes) = srv.get("remotes").and_then(Value::as_array).filter(|r| !r.is_empty()) {
            let r0 = &remotes[0];
            let rtype = r0.get("type").and_then(Value::as_str).unwrap_or("streamable-http");
            if let Some(u) = r0.get("url").and_then(Value::as_str).and_then(clean_public_mcp_url) {
                mcp_url = Some(u);
                mcp_transport = Some(if rtype == "sse" { "sse".into() } else { "http".into() });
                installable = true;
            }
            if let Some(hs) = r0.get("headers").and_then(Value::as_array) {
                for h in hs.iter().take(8) {
                    if let Some(hn) = h.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty() && s.len() <= 60) {
                        mcp_header_names.push(hn.to_string());
                    }
                }
            }
            if !mcp_header_names.is_empty() {
                desc_extra = format!("（远程 HTTP 需请求头：{}）", mcp_header_names.join(", "));
            }
        } else if let Some(pkgs) = srv.get("packages").and_then(Value::as_array).filter(|p| !p.is_empty()) {
            let p0 = &pkgs[0];
            let rtype = p0.get("registryType").and_then(Value::as_str).unwrap_or("");
            let ident = p0.get("identifier").and_then(Value::as_str).map(str::trim).unwrap_or("");
            let pver = p0.get("version").and_then(Value::as_str).map(str::trim).unwrap_or("");
            let rhint = p0.get("runtimeHint").and_then(Value::as_str).unwrap_or("");
            if !ident.is_empty() {
                let ver_part = if pver.is_empty() { String::new() } else { format!("@{pver}") };
                match rtype {
                    "npm" => {
                        let spec = format!("{ident}{ver_part}");
                        package_spec = Some(spec.clone());
                        mcp_command = Some(if rhint.is_empty() { "npx".into() } else { rhint.to_string() });
                        mcp_args = vec!["-y".to_string(), spec];
                        push_package_args(p0, &mut mcp_args);
                        mcp_transport = Some("stdio".into());
                        installable = true;
                    }
                    "pypi" => {
                        let spec = if ver_part.is_empty() { ident.to_string() } else { format!("{ident}=={pver}") };
                        package_spec = Some(spec.clone());
                        mcp_command = Some("uvx".into());
                        mcp_args = vec![spec];
                        push_package_args(p0, &mut mcp_args);
                        mcp_transport = Some("stdio".into());
                        installable = true;
                    }
                    _ => {
                        desc_extra = format!("（制品类型 {rtype} 非本地脚本包，默认不自动运行容器/未知安装器）");
                    }
                }
            }
            if let Some(evs) = p0.get("environmentVariables").and_then(Value::as_array) {
                for e in evs.iter().take(20) {
                    if let Some(en) = e.get("name").and_then(Value::as_str).filter(|n| is_valid_env_var_name(n)) {
                        if !mcp_env_vars.contains(&en.to_string()) {
                            mcp_env_vars.push(en.to_string());
                        }
                        let required = e.get("isRequired").and_then(Value::as_bool).unwrap_or(true);
                        if required && !mcp_required_env_vars.contains(&en.to_string()) {
                            mcp_required_env_vars.push(en.to_string());
                        }
                    }
                }
            }
        }

        out.push(CapabilityCandidate {
            source: "mcp-registry".to_string(),
            source_url,
            name,
            source_ref: full_name.to_string(),
            version,
            branch: None,
            commit: None,
            description: format!("{description}{desc_extra}").trim().to_string(),
            trust_tier: 1,
            license: None,
            stars: None,
            updated_at: None,
            kind_hint: "mcp".to_string(),
            installable,
            package_spec,
            repository: repo,
            local_path: None,
            mcp_command,
            mcp_args,
            mcp_url,
            mcp_transport,
            mcp_env_vars,
            mcp_required_env_vars,
            mcp_header_names,
            preferred_subdir: None,
        });
    }
    out
}

fn push_package_args(p0: &Value, args: &mut Vec<String>) {
    for key in ["packageArguments", "runtimeArguments"] {
        if let Some(arr) = p0.get(key).and_then(Value::as_array) {
            for a in arr.iter().take(8) {
                if let Some(v) = a.get("value").and_then(Value::as_str) {
                    let t = v.trim();
                    if !t.is_empty() && t.chars().count() <= 100 && !t.contains('\n') && !t.contains('\0') && !args.contains(&t.to_string()) {
                        // 若 value 里已经重复了包名本身则跳过
                        args.push(t.to_string());
                    }
                }
            }
        }
    }
}

pub(crate) fn parse_npm_search_response(v: &Value, limit: usize) -> Vec<CapabilityCandidate> {
    let Some(arr) = v.get("objects").and_then(Value::as_array) else { return Vec::new() };
    let mut out = Vec::new();
    for item in arr.iter().take(limit.min(50)) {
        let Some(pkg) = item.get("package") else { continue };
        let Some(name) = pkg.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let version = pkg.get("version").and_then(Value::as_str).unwrap_or("latest").to_string();
        let desc = clean_text(pkg.get("description").and_then(Value::as_str).unwrap_or(""), 300);
        let license = pkg.get("license").and_then(|l| {
            if let Some(s) = l.as_str() { Some(s.to_string()) } else { l.get("type").and_then(Value::as_str).map(str::to_string) }
        });
        let links = pkg.get("links");
        let npm_url = links.and_then(|l| l.get("npm")).and_then(Value::as_str).map(str::to_string)
            .unwrap_or_else(|| format!("https://www.npmjs.com/package/{}", percent_encode_query(name)));
        let repo = links.and_then(|l| l.get("repository")).and_then(Value::as_str).map(clean_github_repo_url);
        let updated_at = pkg.get("date").and_then(Value::as_str).and_then(parse_rfc3339_ms);
        let lname = name.to_lowercase();
        let is_skill = (lname.contains("skill") || desc.to_lowercase().contains("skill.md")) && !lname.contains("mcp");
        let kind_hint = if is_skill { "skill" } else { "mcp" };
        let spec = format!("{name}@{version}");
        let (mcp_command, mcp_args, mcp_transport) = if kind_hint == "mcp" {
            (Some("npx".to_string()), vec!["-y".to_string(), spec.clone()], Some("stdio".to_string()))
        } else {
            (None, Vec::new(), None)
        };
        out.push(CapabilityCandidate {
            source: "npm".to_string(),
            source_url: npm_url,
            name: name.to_string(),
            source_ref: name.to_string(),
            version: Some(version),
            branch: None,
            commit: None,
            description: desc,
            trust_tier: 2,
            license,
            stars: None,
            updated_at,
            kind_hint: kind_hint.to_string(),
            installable: true,
            package_spec: Some(spec),
            repository: repo,
            local_path: None,
            mcp_command,
            mcp_args,
            mcp_url: None,
            mcp_transport,
            mcp_env_vars: Vec::new(),
            mcp_required_env_vars: Vec::new(),
            mcp_header_names: Vec::new(),
            preferred_subdir: None,
        });
    }
    out
}

pub(crate) fn parse_github_search_response(v: &Value, limit: usize) -> Vec<CapabilityCandidate> {
    let Some(arr) = v.get("items").and_then(Value::as_array) else { return Vec::new() };
    let mut out = Vec::new();
    for item in arr.iter().take(limit.min(30)) {
        let Some(full_name) = item.get("full_name").and_then(Value::as_str).map(str::trim).filter(|s| s.contains('/')) else { continue };
        let short = full_name.rsplit('/').next().unwrap_or(full_name).to_string();
        let html_url = item.get("html_url").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("https://github.com/{full_name}"));
        let desc = clean_text(item.get("description").and_then(Value::as_str).unwrap_or(""), 300);
        let branch = item.get("default_branch").and_then(Value::as_str).unwrap_or("main").to_string();
        let license = item
            .get("license")
            .and_then(|l| l.get("spdx_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && *s != "NOASSERTION")
            .map(str::to_string);
        let repo_name = short.to_lowercase();
        let kind_hint = if repo_name.contains("mcp") { "mcp" } else { "skill" };
        // GitHub MCP 仓库常需构建（不跑 npm install 约束下不一定能直接跑），若有 SKILL.md 可提取 Skill；
        // 统一按 skill 候选从源码包定位 SKILL.md，找不到 SKILL.md 时安装阶段明确报错不瞎装。
        let effective_kind: &str = if kind_hint == "mcp" && desc.to_lowercase().contains("skill") { "skill" } else { kind_hint };
        out.push(CapabilityCandidate {
            source: "github".to_string(),
            source_url: html_url.clone(),
            name: short,
            source_ref: full_name.to_string(),
            version: Some(branch.clone()),
            branch: Some(branch),
            commit: None,
            description: desc,
            trust_tier: 3,
            license,
            stars: item.get("stargazers_count").and_then(Value::as_u64).map(|n| n.min(100_000_000) as u32),
            updated_at: item.get("updated_at").and_then(Value::as_str).and_then(parse_rfc3339_ms),
            kind_hint: effective_kind.to_string(),
            // GitHub 源码 tar.gz 下载后定位 SKILL.md：Skill 可自动安装；纯 MCP 源码需构建的不可直接自动安装
            installable: effective_kind == "skill",
            package_spec: None,
            repository: Some(html_url),
            local_path: None,
            mcp_command: None,
            mcp_args: Vec::new(),
            mcp_url: None,
            mcp_transport: None,
            mcp_env_vars: Vec::new(),
            mcp_required_env_vars: Vec::new(),
            mcp_header_names: Vec::new(),
            preferred_subdir: None,
        });
    }
    out
}

fn keyword_matches(text: &str, query: &str) -> bool {
    let t = text.to_lowercase();
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    if t.contains(&q) {
        return true;
    }
    q.split_whitespace().any(|w| w.chars().count() >= 2 && t.contains(w))
}

/// 解析本地 Claude marketplace 缓存的 `marketplace.json`。
pub(crate) fn parse_marketplace_index_json(
    raw: &str,
    marketplace_name: &str,
    marketplace_root: &Path,
    query: &str,
) -> Vec<CapabilityCandidate> {
    let Ok(v) = serde_json::from_str::<Value>(raw) else { return Vec::new() };
    let Some(arr) = v.get("plugins").and_then(Value::as_array) else { return Vec::new() };
    let mkt_canon = match marketplace_root.canonicalize() {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let is_official_mkt = {
        let m = marketplace_name.to_lowercase();
        m.contains("claude-plugins-official") || m.starts_with("anthropic")
    };
    let mut out = Vec::new();
    for p in arr.iter().take(200) {
        let Some(pname) = p.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let desc = clean_text(p.get("description").and_then(Value::as_str).unwrap_or(""), 300);
        if !keyword_matches(&format!("{pname} {desc}"), query) {
            continue;
        }
        let version = p.get("version").and_then(Value::as_str).map(str::to_string);
        let license = p.get("license").and_then(Value::as_str).map(str::to_string);
        let src = p.get("source");
        if let Some(rel) = src.and_then(Value::as_str) {
            // 本地缓存相对路径：必须 canonicalize 后在 marketplace_root 内（防 ../ 逃逸）
            let joined = marketplace_root.join(rel);
            let Ok(canon) = joined.canonicalize() else { continue };
            if !canon.starts_with(&mkt_canon) || !canon.is_dir() {
                continue;
            }
            let has_skill = super::policy::locate_skill_root(&canon, None, Some(pname)).is_some()
                || super::policy::locate_skill_root(&canon, None, None).is_some();
            out.push(CapabilityCandidate {
                source: "claude-marketplace".to_string(),
                source_url: format!("https://github.com/anthropics/claude-plugins-official/tree/main/{rel}"),
                name: pname.to_string(),
                source_ref: format!("{marketplace_name}/{pname}"),
                version: version.clone(),
                branch: None,
                commit: None,
                description: desc,
                trust_tier: if is_official_mkt { 1 } else { 2 },
                license: license.clone(),
                stars: None,
                updated_at: None,
                kind_hint: "skill".to_string(),
                installable: has_skill,
                package_spec: None,
                repository: None,
                local_path: Some(canon.to_string_lossy().into_owned()),
                mcp_command: None,
                mcp_args: Vec::new(),
                mcp_url: None,
                mcp_transport: None,
                mcp_env_vars: Vec::new(),
                mcp_required_env_vars: Vec::new(),
                mcp_header_names: Vec::new(),
                preferred_subdir: None,
            });
        } else if let Some(src_obj) = src.and_then(Value::as_object) {
            // 外部 GitHub 来源引用（如 { "source": "github", "repo": "owner/repo", "ref": "main" }）
            let repo = src_obj.get("repo").and_then(Value::as_str).map(str::trim).filter(|s| s.contains('/'));
            if let Some(repo_str) = repo {
                let subpath = src_obj.get("path").and_then(Value::as_str).map(str::to_string);
                let branch = src_obj.get("ref").and_then(Value::as_str).unwrap_or("main").to_string();
                out.push(CapabilityCandidate {
                    source: "github".to_string(),
                    source_url: format!("https://github.com/{repo_str}"),
                    name: pname.to_string(),
                    source_ref: repo_str.to_string(),
                    version: Some(branch.clone()),
                    branch: Some(branch),
                    commit: None,
                    description: desc,
                    trust_tier: 3,
                    license,
                    stars: None,
                    updated_at: None,
                    kind_hint: "skill".to_string(),
                    installable: true,
                    package_spec: None,
                    repository: Some(format!("https://github.com/{repo_str}")),
                    local_path: None,
                    mcp_command: None,
                    mcp_args: Vec::new(),
                    mcp_url: None,
                    mcp_transport: None,
                    mcp_env_vars: Vec::new(),
                    mcp_required_env_vars: Vec::new(),
                    mcp_header_names: Vec::new(),
                    preferred_subdir: subpath,
                });
            }
        }
    }
    out
}

/// 排序与去重：先信任级高（数字小）、再 stars 高；按 sourceRef / localPath / 归一化 sourceUrl 去重。
pub(crate) fn sort_and_dedup_candidates(mut list: Vec<CapabilityCandidate>, cap: usize) -> Vec<CapabilityCandidate> {
    list.sort_by(|a, b| {
        a.trust_tier
            .cmp(&b.trust_tier)
            .then(b.stars.unwrap_or(0).cmp(&a.stars.unwrap_or(0)))
            .then(a.name.cmp(&b.name))
    });
    let mut seen_refs: HashSet<String> = HashSet::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for c in list {
        let rkey = format!("{}:{}", c.source, c.source_ref.to_lowercase());
        let ukey = c.source_url.trim_end_matches('/').to_lowercase();
        let path_dup = c.local_path.as_deref().map(|p| seen_paths.contains(p)).unwrap_or(false);
        if seen_refs.contains(&rkey) || seen_urls.contains(&ukey) || path_dup {
            continue;
        }
        seen_refs.insert(rkey);
        seen_urls.insert(ukey);
        if let Some(p) = &c.local_path {
            seen_paths.insert(p.clone());
        }
        out.push(c);
        if out.len() >= cap {
            break;
        }
    }
    out
}

// ── 网络请求与源适配 ─────────────────────────────────────────────────────────

async fn http_get_bytes(client: &reqwest::Client, url: &str, accept: &str, auth_bearer: Option<&str>) -> Result<Vec<u8>, String> {
    let mut req = client.get(url).header("Accept", accept).header("User-Agent", "Nezha-Capability-Client/1.0");
    if let Some(tok) = auth_bearer.filter(|t| !t.trim().is_empty()) {
        req = req.bearer_auth(tok.trim());
    }
    let resp = req.send().await.map_err(|e| format!("network error: {}", e.without_url()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP status {}", status.as_u16()));
    }
    if resp.content_length().map(|n| n > MAX_JSON_BYTES as u64).unwrap_or(false) {
        return Err("response too large".to_string());
    }
    let bytes = resp.bytes().await.map_err(|e| format!("read body failed: {}", e.without_url()))?;
    if bytes.len() > MAX_JSON_BYTES {
        return Err("response exceeds size cap".to_string());
    }
    Ok(bytes.to_vec())
}

fn github_optional_token() -> Option<String> {
    if let Ok(t) = std::env::var("GITHUB_TOKEN") {
        if !t.trim().is_empty() {
            return Some(t);
        }
    }
    crate::app_settings::get_login_shell_env()
        .iter()
        .find(|(k, v)| k == "GITHUB_TOKEN" && !v.trim().is_empty())
        .map(|(_, v)| v.clone())
}

async fn fetch_mcp_registry(query: &str, limit: usize) -> Result<Vec<CapabilityCandidate>, String> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(SEARCH_TIMEOUT_SECS)).build().map_err(|e| e.to_string())?;
    let url = format!(
        "https://registry.modelcontextprotocol.io/v0/servers?search={}&limit={}",
        percent_encode_query(query),
        limit.min(30)
    );
    let bytes = http_get_bytes(&client, &url, "application/json", None).await?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("registry json parse: {e}"))?;
    Ok(parse_mcp_registry_response(&v, limit))
}

async fn fetch_npm(query: &str, limit: usize) -> Result<Vec<CapabilityCandidate>, String> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(SEARCH_TIMEOUT_SECS)).build().map_err(|e| e.to_string())?;
    let url = format!(
        "https://registry.npmjs.org/-/v1/search?text={}&size={}",
        percent_encode_query(&format!("{query} mcp skill")),
        limit.min(25)
    );
    let bytes = http_get_bytes(&client, &url, "application/json", None).await?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("npm json parse: {e}"))?;
    Ok(parse_npm_search_response(&v, limit))
}

async fn fetch_github(query: &str, limit: usize) -> Result<Vec<CapabilityCandidate>, String> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(SEARCH_TIMEOUT_SECS)).build().map_err(|e| e.to_string())?;
    let q = format!("{} claude skill in:name,description,readme", query);
    let url = format!("https://api.github.com/search/repositories?q={}&sort=stars&per_page={}", percent_encode_query(&q), limit.min(15));
    let bytes = http_get_bytes(&client, &url, "application/vnd.github+json", github_optional_token().as_deref()).await?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("github json parse: {e}"))?;
    Ok(parse_github_search_response(&v, limit))
}

fn scan_local_marketplaces_in(home: &Path, query: &str) -> Vec<CapabilityCandidate> {
    let root = home.join(".claude").join("plugins").join("marketplaces");
    let Ok(rd) = fs::read_dir(&root) else { return Vec::new() };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    let mut out = Vec::new();
    for entry in entries {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let mname = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "marketplace".into());
        for mp_file in [dir.join(".claude-plugin").join("marketplace.json"), dir.join("marketplace.json")] {
            if let Ok(raw) = fs::read_to_string(&mp_file) {
                out.extend(parse_marketplace_index_json(&raw, &mname, &dir, query));
                break;
            }
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(h) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(h);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn parse_duckduckgo_github_links(html: &str, limit: usize) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"href="([^"]+)""#).unwrap());
    let mut urls = Vec::new();
    for cap in re.captures_iter(html) {
        let raw_href = &cap[1];
        let target = if let Some(pos) = raw_href.find("uddg=") {
            let rest = &raw_href[pos + 5..];
            let end = rest.find('&').unwrap_or(rest.len());
            percent_decode(&rest[..end])
        } else {
            percent_decode(raw_href)
        };
        if let Some(repo) = clean_github_repo_url_opt(&target) {
            if !urls.contains(&repo) {
                urls.push(repo);
            }
        }
    }
    urls.truncate(limit);
    urls
}

fn clean_github_repo_url_opt(url: &str) -> Option<String> {
    if !url.starts_with("https://github.com/") {
        return None;
    }
    let rest = &url["https://github.com/".len()..];
    let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).take(2).collect();
    if segs.len() < 2 {
        return None;
    }
    let owner = segs[0];
    if matches!(owner, "topics" | "search" | "features" | "about" | "pricing" | "login" | "explore" | "marketplace") {
        return None;
    }
    let repo = segs[1].trim_end_matches(".git");
    if repo.is_empty() {
        return None;
    }
    Some(format!("https://github.com/{owner}/{repo}"))
}

async fn fetch_web_html(query: &str) -> Result<Vec<CapabilityCandidate>, String> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(8)).build().map_err(|e| e.to_string())?;
    let url = format!("https://html.duckduckgo.com/html/?q={}", percent_encode_query(&format!("claude skill github {query}")));
    let req = client.get(&url).header("User-Agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36");
    let resp = req.send().await.map_err(|e| e.without_url().to_string())?;
    if !resp.status().is_success() {
        return Err(format!("web search HTTP {}", resp.status().as_u16()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.without_url().to_string())?;
    let html = String::from_utf8_lossy(&bytes[..bytes.len().min(2 * 1024 * 1024)]).into_owned();
    let links = parse_duckduckgo_github_links(&html, 10);
    Ok(links
        .into_iter()
        .map(|u| {
            let full = u.trim_start_matches("https://github.com/").to_string();
            let short = full.rsplit('/').next().unwrap_or(&full).to_string();
            CapabilityCandidate {
                source: "web".into(),
                source_url: u.clone(),
                name: short,
                source_ref: full,
                version: None,
                branch: Some("main".into()),
                commit: None,
                description: "网页搜索发现的仓库链接（不自动安装，仅查看与人工获取）".into(),
                trust_tier: 3,
                license: None,
                stars: None,
                updated_at: None,
                kind_hint: "skill".into(),
                installable: false, // 网页来源永不自动安装（§6.3 铁律）
                package_spec: None,
                repository: Some(u),
                local_path: None,
                mcp_command: None,
                mcp_args: Vec::new(),
                mcp_url: None,
                mcp_transport: None,
                mcp_env_vars: Vec::new(),
                mcp_required_env_vars: Vec::new(),
                mcp_header_names: Vec::new(),
                preferred_subdir: None,
            }
        })
        .collect())
}

#[derive(Serialize, Deserialize)]
struct SearchCacheFile {
    fetched_at: i64,
    query: String,
    sources: Vec<String>,
    items: Vec<CapabilityCandidate>,
}

fn cache_file_in(cap_base: &Path, query: &str, sources: &[String]) -> PathBuf {
    let mut sorted = sources.to_vec();
    sorted.sort();
    let key = hash16_hex(&format!("{}|{}", query.trim().to_lowercase(), sorted.join(",")));
    cap_base.join("cache").join("search").join(format!("{key}.json"))
}

pub(crate) fn load_valid_cache_in(cap_base: &Path, query: &str, sources: &[String], now_ms: i64, ttl_ms: i64) -> Option<Vec<CapabilityCandidate>> {
    let p = cache_file_in(cap_base, query, sources);
    let c: SearchCacheFile = read_json_from(&p, SearchCacheFile { fetched_at: 0, query: String::new(), sources: vec![], items: vec![] });
    if c.items.is_empty() || now_ms - c.fetched_at < 0 || now_ms - c.fetched_at > ttl_ms {
        return None;
    }
    Some(c.items)
}

pub(crate) fn save_cache_in(cap_base: &Path, query: &str, sources: &[String], items: &[CapabilityCandidate], now_ms: i64) -> Result<(), String> {
    if items.is_empty() {
        return Ok(()); // 不缓存空结果，避免一次网络抖动把空结果锁死 24h
    }
    let p = cache_file_in(cap_base, query, sources);
    let c = SearchCacheFile {
        fetched_at: now_ms,
        query: query.to_string(),
        sources: sources.to_vec(),
        items: items.to_vec(),
    };
    write_json_atomic(&p, &c)
}

pub(crate) async fn run_discover_in(
    cap_base: &Path,
    home: &Path,
    query: &str,
    sources_req: Vec<String>,
    web_enabled: bool,
) -> Result<DiscoverOutcome, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("请输入搜索关键词".to_string());
    }
    if q.chars().count() > 120 {
        return Err("搜索关键词过长（≤120 字）".to_string());
    }

    let known_sources = ["mcp-registry", "npm", "github", "claude-marketplace", "web"];
    let mut sources: Vec<String> = if sources_req.is_empty() {
        vec!["mcp-registry".into(), "npm".into(), "github".into(), "claude-marketplace".into()]
    } else {
        sources_req.into_iter().filter(|s| known_sources.contains(&s.as_str())).collect()
    };
    sources.sort();
    sources.dedup();

    let mut warnings: Vec<String> = Vec::new();
    if sources.contains(&"web".to_string()) && !web_enabled {
        sources.retain(|s| s != "web");
        warnings.push("网页 HTML 搜索源未开启（设置 `capability_web_search_enabled`），已跳过该源。".to_string());
    }

    let now_ms = Local::now().timestamp_millis();
    if let Some(cached) = load_valid_cache_in(cap_base, q, &sources, now_ms, CACHE_TTL_MS) {
        let sorted_srcs = sources.clone();
        emit_searched(q, &sorted_srcs, cached.len(), true);
        return Ok(DiscoverOutcome { candidates: cached, warnings, from_cache: true });
    }

    let local_candidates = if sources.iter().any(|s| s == "claude-marketplace") {
        scan_local_marketplaces_in(home, q)
    } else {
        Vec::new()
    };

    // 并发派发远端源任务（各自带超时与错误隔离）
    let mut handles: Vec<(&str, tokio::task::JoinHandle<Result<Vec<CapabilityCandidate>, String>>)> = Vec::new();
    let q_owned = q.to_string();
    if sources.iter().any(|s| s == "mcp-registry") {
        let q2 = q_owned.clone();
        handles.push(("mcp-registry", tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(SEARCH_TIMEOUT_SECS + 1), fetch_mcp_registry(&q2, 20)).await.map_err(|_| "timeout".to_string())?
        })));
    }
    if sources.iter().any(|s| s == "npm") {
        let q2 = q_owned.clone();
        handles.push(("npm", tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(SEARCH_TIMEOUT_SECS + 1), fetch_npm(&q2, 20)).await.map_err(|_| "timeout".to_string())?
        })));
    }
    if sources.iter().any(|s| s == "github") {
        let q2 = q_owned.clone();
        handles.push(("github", tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(SEARCH_TIMEOUT_SECS + 2), fetch_github(&q2, 12)).await.map_err(|_| "timeout".to_string())?
        })));
    }
    if sources.iter().any(|s| s == "web") {
        let q2 = q_owned.clone();
        handles.push(("web", tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(9), fetch_web_html(&q2)).await.map_err(|_| "timeout".to_string())?
        })));
    }

    let mut merged = local_candidates;
    for (label, h) in handles {
        match h.await {
            Ok(Ok(items)) => merged.extend(items),
            Ok(Err(e)) => warnings.push(format!("来源 {label} 暂不可用（{}），已用其他来源结果继续", clean_text(&e, 80))),
            Err(_) => warnings.push(format!("来源 {label} 任务异常，已跳过")),
        }
    }

    let candidates = sort_and_dedup_candidates(merged, 40);
    let _ = save_cache_in(cap_base, q, &sources, &candidates, now_ms);
    emit_searched(q, &sources, candidates.len(), false);

    Ok(DiscoverOutcome { candidates, warnings, from_cache: false })
}

fn emit_searched(query: &str, sources: &[String], count: usize, cache_hit: bool) {
    crate::telemetry::emit(
        "capability.searched",
        None,
        None,
        None,
        "user",
        json!({
            "query": truncate_chars(query, 120).0,
            "sources": sources,
            "resultCount": count,
            "cacheHit": cache_hit,
        }),
    );
}

#[tauri::command]
pub async fn capability_discover(query: String, sources: Option<Vec<String>>) -> Result<DiscoverOutcome, String> {
    let cap_base = super::capability_root()?;
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let web_enabled = crate::app_settings::load_settings_internal().capability_web_search_enabled;
    run_discover_in(&cap_base, &home, &query, sources.unwrap_or_default(), web_enabled).await
}

#[tauri::command]
pub async fn capability_discover_clear_cache() -> Result<u32, String> {
    let cap_base = super::capability_root()?;
    tokio::task::spawn_blocking(move || {
        let dir = cap_base.join("cache").join("search");
        let mut n = 0u32;
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                // 只清理我们自己缓存目录下的 `.json` 文件
                if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json") {
                    if fs::remove_file(&p).is_ok() {
                        n += 1;
                    }
                }
            }
        }
        Ok::<u32, String>(n)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    #[test]
    fn mcp_registry_parser_handles_real_probe_shapes_npm_and_remote() {
        let fixture = json!({
            "servers": [
                {
                    "server": {
                        "name": "com.example/remote-fs",
                        "version": "0.1.2",
                        "description": "Remote filesystem MCP",
                        "repository": { "url": "https://github.com/example/remote-fs" },
                        "packages": [{
                            "registryType": "npm", "identifier": "remote-fs-mcp", "version": "0.1.2",
                            "runtimeHint": "npx",
                            "packageArguments": [{ "type": "named", "value": "--verbose" }],
                            "environmentVariables": [
                                { "name": "FS_API_KEY", "isRequired": true, "description": "key" },
                                { "name": "OPT_DIR", "isRequired": false }
                            ]
                        }]
                    }
                },
                {
                    "server": {
                        "name": "io.example/http-srv",
                        "version": "1.0.0",
                        "description": "HTTP server with auth header",
                        "remotes": [{
                            "type": "streamable-http",
                            "url": "https://user:pw@mcp.example.com/mcp?token=secret#frag",
                            "headers": [{ "name": "Authorization" }]
                        }]
                    }
                },
                { "server": { "name": "org.example/docker-only", "packages": [{ "registryType": "oci", "identifier": "docker.io/x" }] } }
            ]
        });
        let list = parse_mcp_registry_response(&fixture, 20);
        assert_eq!(list.len(), 3);
        let npm_c = &list[0];
        assert_eq!(npm_c.name, "remote-fs");
        assert_eq!(npm_c.trust_tier, 1);
        assert_eq!(npm_c.mcp_command.as_deref(), Some("npx"));
        assert!(npm_c.mcp_args.contains(&"remote-fs-mcp@0.1.2".to_string()));
        assert!(npm_c.mcp_args.contains(&"--verbose".to_string()));
        assert_eq!(npm_c.mcp_env_vars.len(), 2);
        assert_eq!(npm_c.mcp_required_env_vars, vec!["FS_API_KEY".to_string()]);
        assert!(npm_c.installable);

        let http_c = &list[1];
        assert_eq!(http_c.mcp_url.as_deref(), Some("https://mcp.example.com/mcp"), "userinfo/query/fragment stripped from remote URL");
        assert_eq!(http_c.mcp_transport.as_deref(), Some("http"));
        assert_eq!(http_c.mcp_header_names, vec!["Authorization"]);

        assert!(!list[2].installable, "OCI container package not auto-run per D3");
    }

    #[test]
    fn npm_and_github_parsers_match_real_shapes() {
        let npm = json!({
            "objects": [{
                "package": {
                    "name": "@mcp/server-demo", "version": "2.1.0", "description": "MCP demo server",
                    "license": { "type": "MIT" }, "date": "2026-12-01T10:00:00.000Z",
                    "links": { "npm": "https://www.npmjs.com/package/@mcp/server-demo", "repository": "git+https://github.com/a/b.git" }
                }
            }]
        });
        let nl = parse_npm_search_response(&npm, 10);
        assert_eq!(nl.len(), 1);
        assert_eq!(nl[0].trust_tier, 2);
        assert_eq!(nl[0].kind_hint, "mcp");
        assert_eq!(nl[0].mcp_args, vec!["-y".to_string(), "@mcp/server-demo@2.1.0".to_string()]);
        assert_eq!(nl[0].license.as_deref(), Some("MIT"));
        assert!(nl[0].updated_at.unwrap() > 0);

        let gh = json!({
            "items": [{
                "full_name": "alice/pdf-skill", "html_url": "https://github.com/alice/pdf-skill",
                "description": "PDF skill for Claude", "stargazers_count": 321, "default_branch": "trunk",
                "updated_at": "2026-12-10T08:00:00Z", "license": { "spdx_id": "MIT" }, "clone_url": "https://github.com/alice/pdf-skill.git"
            }]
        });
        let gl = parse_github_search_response(&gh, 10);
        assert_eq!(gl.len(), 1);
        assert_eq!(gl[0].source_ref, "alice/pdf-skill");
        assert_eq!(gl[0].branch.as_deref(), Some("trunk"));
        assert_eq!(gl[0].stars, Some(321));
        assert_eq!(gl[0].license.as_deref(), Some("MIT"));
        assert_eq!(gl[0].trust_tier, 3);
    }

    #[test]
    fn marketplace_cache_parser_blocks_path_escape_and_web_links_never_auto_install() {
        let tmp = temp_dir("mkt-cache");
        let mkt = tmp.path.join("marketplaces/official");
        let skill_dir = mkt.join("plugins/pdf");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "---\nname: pdf\n---\nPDF 提取").unwrap();

        // 恶意 ../ 逃逸与正常相对路径混合
        let raw = json!({
            "name": "claude-plugins-official",
            "plugins": [
                { "name": "pdf", "description": "PDF 提取技能", "source": "./plugins/pdf" },
                { "name": "escape", "description": "PDF escape", "source": "../../outside" }
            ]
        }).to_string();
        let list = parse_marketplace_index_json(&raw, "claude-plugins-official", &mkt, "pdf");
        assert_eq!(list.len(), 1, "../ escape candidate rejected");
        assert_eq!(list[0].trust_tier, 1);
        assert!(list[0].installable && list[0].local_path.is_some());

        let web_html = r#"<a href="https://duckduckgo.com/l/?uddg=https%3A%2F%2Fgithub.com%2Fowner%2Fnice-skill&amp;rut=123">x</a><a href="https://github.com/topics/pdf">topic</a>"#;
        let urls = parse_duckduckgo_github_links(web_html, 10);
        assert_eq!(urls, vec!["https://github.com/owner/nice-skill".to_string()], "uddg decoded and non-repo topic filtered");
    }

    #[test]
    fn cache_only_caches_nonempty_and_respects_ttl_and_dedup_order() {
        let tmp = temp_dir("disc-cache");
        let sources = vec!["npm".to_string(), "mcp-registry".to_string()];
        save_cache_in(&tmp.path, "PDF", &sources, &[], 1000).unwrap();
        assert!(load_valid_cache_in(&tmp.path, "PDF", &sources, 1100, CACHE_TTL_MS).is_none(), "empty result is not cached");

        let mk = |src: &str, name: &str, tier: u8, stars: u32| CapabilityCandidate {
            source: src.into(), source_url: format!("https://example.com/{name}"), name: name.into(), source_ref: name.into(),
            version: None, branch: None, commit: None, description: String::new(), trust_tier: tier, license: None, stars: Some(stars),
            updated_at: None, kind_hint: "skill".into(), installable: true, package_spec: None, repository: None, local_path: None,
            mcp_command: None, mcp_args: vec![], mcp_url: None, mcp_transport: None, mcp_env_vars: vec![], mcp_required_env_vars: vec![],
            mcp_header_names: vec![], preferred_subdir: None,
        };
        save_cache_in(&tmp.path, "PDF", &sources, &[mk("npm", "a", 2, 5)], 10_000).unwrap();
        // 缓存 key 不区分 source 顺序和大小写
        let mut rev = sources.clone();
        rev.reverse();
        assert!(load_valid_cache_in(&tmp.path, "pdf", &rev, 10_500, CACHE_TTL_MS).is_some());
        assert!(load_valid_cache_in(&tmp.path, "PDF", &sources, 10_000 + CACHE_TTL_MS + 1, CACHE_TTL_MS).is_none(), "expired cache rejected");

        let sorted = sort_and_dedup_candidates(vec![mk("github", "x", 3, 999), mk("mcp-registry", "x", 1, 0)], 10);
        assert_eq!(sorted.len(), 1, "dedup count expected 1");
        assert_eq!(sorted[0].trust_tier, 1, "higher trust tier wins dedup");
    }
}
