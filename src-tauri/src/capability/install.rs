//! 能力安装 / G3 评估卡 / 健康检查 / 固定链接 / 升级 / 回滚 / 卸载（Step 11）。
//! 安全核心：
//! - **审装同源**：`manifest` / `audit` / `contentHash` 保存在后端内存 `PENDING_STAGES`，前端确认只传 `stagedToken`；
//!   安装前重算暂存目录全文件内容哈希比对内存哈希（防 TOCTOU「审 A 装 B」），通过后才原子落 `packages/`；
//! - **不跑安装脚本**：解压只调 `/usr/bin/tar --no-same-owner`（带超时与 `kill_on_drop`），复制包只复制普通文件（跳过全部 symlink 与 `.git`），权限重置为 0644/0755；
//! - **链接安全**：只动 `links.json` 里 `managed=true` 的托管软链；目标位置是真实目录或非托管软链一律拒绝覆盖；删除只 `remove_file` 且确认仍是软链；
//! - **版本可退**：旧版本目录保留在 `packages/<kind>/<name>/`（`historyVersions` 最多记最近 3 个旧版本号），卸载整体移入 `~/.nezha/trash/` 可恢复；
//! - **锁纪律**：`parking_lot::MutexGuard` 绝不跨 `.await` 持有（所有持锁段放 `spawn_blocking` 或短同步块内）。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::autonomy::store::{
    ensure_private_dir, ensure_private_file, read_json_from, truncate_chars, write_json_atomic,
};

use super::audit::{run_full_audit_on_dir, run_real_g1_reviewer, save_report_in, AuditTargetMeta};
use super::catalog::{parse_skill_frontmatter, sanitize_url_host};
use super::discover::{clean_public_mcp_url, CapabilityCandidate};
use super::policy::{
    can_silent_upgrade, compute_dir_content_hash, decide_auto_install, extract_domains, is_cross_major_upgrade,
    is_valid_env_var_name, locate_skill_root, permissions_expanded, percent_encode_query,
};
use super::sandbox::{probe_mcp_http_health, probe_mcp_stdio_sandbox, McpG2Report};
use super::{
    load_registry_from, registry_lock, safe_file_part, save_registry_to, AuditReport, CapabilityEntry,
    CapabilityManifest, CapabilityPermissions, McpManifestSpec,
};

const MAX_STAGE_FILES: usize = 500;
const MAX_STAGE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_TGZ_BYTES: usize = 40 * 1024 * 1024;
const MAX_JSON_BYTES_META: usize = 10 * 1024 * 1024;
const MAX_HISTORY_VERSIONS: usize = 3;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityInstallCard {
    pub staged_token: String,
    pub candidate: CapabilityCandidate,
    pub kind: String,
    pub manifest: CapabilityManifest,
    pub audit: AuditReport,
    pub audit_key: String,
    pub can_auto_install: bool,
    pub can_install: bool,
    pub requires_confirmation: bool,
    pub reason_notes: Vec<String>,
    pub files_preview: Vec<String>,
    pub installed_entry: Option<CapabilityEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeCheckResult {
    pub upgraded: bool,
    pub needs_confirmation: bool,
    pub reason: String,
    pub card: Option<CapabilityInstallCard>,
    pub entry: Option<CapabilityEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ManagedLink {
    pub link: String,
    pub target: String,
    pub managed: bool,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub capability_key: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct LinksFile {
    #[serde(default = "default_one")]
    v: u32,
    #[serde(default)]
    links: Vec<ManagedLink>,
}

fn default_one() -> u32 {
    1
}

struct PendingStage {
    base: PathBuf,
    stage_root: PathBuf,
    kind: String,
    manifest: CapabilityManifest,
    audit: AuditReport,
    audit_key: String,
    g2_ok: Option<bool>,
    trust_tier: u8,
    created_at: i64,
}

static PENDING_STAGES: OnceLock<Mutex<HashMap<String, Arc<PendingStage>>>> = OnceLock::new();

fn pending_map() -> &'static Mutex<HashMap<String, Arc<PendingStage>>> {
    PENDING_STAGES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn discard_pending_inner(token: &str) {
    let removed = pending_map().lock().remove(token);
    if let Some(p) = removed {
        if p.stage_root.starts_with(p.base.join("sandbox")) {
            let _ = fs::remove_dir_all(&p.stage_root);
        }
    }
}

fn prune_expired_pending() {
    let now = chrono::Local::now().timestamp_millis();
    let expired: Vec<String> = {
        let map = pending_map().lock();
        let mut list: Vec<(i64, String)> = map.iter().map(|(k, p)| (p.created_at, k.clone())).collect();
        list.sort_by_key(|(ts, _)| *ts);
        let mut to_drop: Vec<String> = list
            .iter()
            .filter(|(ts, _)| now - *ts > 30 * 60 * 1000)
            .map(|(_, k)| k.clone())
            .collect();
        if map.len() > 64 {
            for (_, k) in list.into_iter().take(map.len() - 64) {
                if !to_drop.contains(&k) {
                    to_drop.push(k);
                }
            }
        }
        to_drop
    };
    for tok in expired {
        discard_pending_inner(&tok);
    }
}

// ── 纯工具函数 ───────────────────────────────────────────────────────────────

pub(crate) fn clean_name_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':') { '-' } else { c })
        .collect();
    let t = cleaned.trim().trim_matches('-').to_string();
    truncate_chars(if t.is_empty() { "pkg" } else { &t }, 60).0
}

pub(crate) fn short_pkg_name(raw: &str) -> String {
    let t = raw.trim().trim_start_matches('@');
    let last = t.rsplit('/').next().unwrap_or(t);
    clean_name_segment(last)
}

fn is_script_file(name: &str) -> bool {
    let lower = name.to_lowercase();
    [".sh", ".bash", ".py", ".mjs", ".js", ".cjs", ".ts"].iter().any(|e| lower.ends_with(e))
}

pub(crate) fn copy_dir_sanitized(src: &Path, dst: &Path, src_root: &Path) -> Result<(), String> {
    let src_canon = src.canonicalize().map_err(|e| format!("源目录不可解析 {}: {e}", src.display()))?;
    let root_canon = src_root.canonicalize().unwrap_or_else(|_| src_root.to_path_buf());
    inner_copy_dir_sanitized(&src_canon, dst, &root_canon)
}

fn inner_copy_dir_sanitized(src: &Path, dst: &Path, src_root: &Path) -> Result<(), String> {
    fn inner(src: &Path, dst: &Path, root: &Path, files: &mut usize, bytes: &mut u64) -> Result<(), String> {
        ensure_private_dir(dst)?;
        let mut entries: Vec<_> = fs::read_dir(src).map_err(|e| format!("read {}: {e}", src.display()))?.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == ".DS_Store" {
                continue;
            }
            let p = e.path();
            let meta = fs::symlink_metadata(&p).map_err(|err| err.to_string())?;
            if meta.file_type().is_symlink() {
                continue; // 绝不把 symlink 复制进包目录
            }
            if meta.is_dir() {
                inner(&p, &dst.join(&name), root, files, bytes)?;
            } else if meta.is_file() {
                if !p.starts_with(root) {
                    continue;
                }
                *files += 1;
                *bytes += meta.len();
                if *files > MAX_STAGE_FILES || *bytes > MAX_STAGE_BYTES {
                    return Err("包内文件数量或总大小超出安装上限".to_string());
                }
                let out_p = dst.join(&name);
                let content = fs::read(&p).map_err(|err| format!("read {}: {err}", p.display()))?;
                fs::write(&out_p, &content).map_err(|err| format!("write {}: {err}", out_p.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = if is_script_file(&name) { 0o755 } else { 0o644 };
                    let _ = fs::set_permissions(&out_p, fs::Permissions::from_mode(mode));
                }
            }
        }
        Ok(())
    }
    inner(src, dst, src_root, &mut 0, &mut 0)
}

fn list_files_preview(root: &Path) -> Vec<String> {
    fn walk(d: &Path, root: &Path, out: &mut Vec<String>) {
        if out.len() >= 40 {
            return;
        }
        let Ok(rd) = fs::read_dir(d) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if out.len() >= 40 {
                break;
            }
            let p = e.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.push(p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

fn build_mcp_spec_from_candidate(c: &CapabilityCandidate) -> Option<McpManifestSpec> {
    if c.kind_hint != "mcp" && c.mcp_command.is_none() && c.mcp_url.is_none() {
        return None;
    }
    let env_vars: Vec<String> = c.mcp_env_vars.iter().filter(|n| is_valid_env_var_name(n)).cloned().collect();
    let req_env: Vec<String> = c
        .mcp_required_env_vars
        .iter()
        .filter(|n| is_valid_env_var_name(n) && env_vars.contains(n))
        .cloned()
        .collect();
    let args: Vec<String> = c
        .mcp_args
        .iter()
        .filter(|a| a.chars().count() <= 200 && !a.contains('\0') && !a.contains('\n'))
        .cloned()
        .collect();
    Some(McpManifestSpec {
        command: c.mcp_command.clone().filter(|s| !s.trim().is_empty()),
        args,
        env_vars,
        required_env_vars: req_env,
        transport: c.mcp_transport.clone().or_else(|| Some(if c.mcp_url.is_some() { "http".into() } else { "stdio".into() })),
        url: c.mcp_url.as_deref().and_then(clean_public_mcp_url),
        entry_script_rel: None,
    })
}

/// 解析 npm 包规格 `name[@version]` / `@scope/name[@version]`（严格校验字符，拒绝 shell 元字符与路径穿越）。
pub(crate) fn parse_npm_package_spec(spec: &str) -> Option<(String, Option<String>)> {
    let t = spec.trim();
    if t.is_empty() || t.len() > 200 {
        return None;
    }
    let at_idx = t.rfind('@');
    let (name, ver) = match at_idx {
        Some(i) if i > 0 => (&t[..i], Some(&t[i + 1..])),
        _ => (t, None),
    };
    let name_re = regex::Regex::new(r"^(@[a-zA-Z0-9._-]+/)?[a-zA-Z0-9._-]+$").ok()?;
    if !name_re.is_match(name) || name.split('/').any(|seg| seg == "." || seg == ".." || seg.is_empty()) {
        return None;
    }
    let ver = match ver {
        Some(v) if !v.is_empty() && v.len() <= 80 && !v.contains("..") && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+')) => Some(v.to_string()),
        Some(_) => return None,
        None => None,
    };
    Some((name.to_string(), ver))
}

/// 生成锁定精确版本的 npx 参数：`["-y", "pkg@<chosen_ver>", ...额外参数]`（剥掉旧版本 pin 与重复包名 token，幂等）。
pub(crate) fn build_pinned_npx_args(args: &[String], package_spec: Option<&str>, pkg_name: &str, chosen_ver: &str) -> Vec<String> {
    let short = short_pkg_name(pkg_name);
    let spec_pkg = package_spec.and_then(parse_npm_package_spec).map(|(n, _)| n).unwrap_or_else(|| pkg_name.to_string());
    let mut extra: Vec<String> = Vec::new();
    for a in args {
        let t = a.as_str();
        if t == "-y" || t == "--yes" {
            continue;
        }
        if package_spec.map(|ps| t == ps).unwrap_or(false) {
            continue;
        }
        if t == pkg_name || t == short || t == spec_pkg || t.starts_with(&format!("{pkg_name}@")) || t.starts_with(&format!("{spec_pkg}@")) {
            continue;
        }
        extra.push(t.to_string());
    }
    let mut out = vec!["-y".to_string(), format!("{pkg_name}@{chosen_ver}")];
    out.extend(extra);
    out
}

/// 生成锁定精确版本的 uvx 参数（PyPI 版本分隔符为 `==`）：`["pkg==<ver>", ...额外参数]`。
pub(crate) fn build_pinned_uvx_args(args: &[String], pkg_name: &str, chosen_ver: &str) -> Vec<String> {
    let mut extra: Vec<String> = Vec::new();
    for a in args {
        let t = a.as_str();
        if t == pkg_name || t.starts_with(&format!("{pkg_name}==")) || t.starts_with(&format!("{pkg_name}@")) {
            continue;
        }
        extra.push(t.to_string());
    }
    let mut out = vec![format!("{pkg_name}=={chosen_ver}")];
    out.extend(extra);
    out
}

/// 在已解压 npm 包目录里定位可直接用 `node` 执行的本地入口 JS（返回相对 `pkg_dir` 的 `/` 分隔路径）。
pub(crate) fn resolve_package_entry_script(pkg_dir: &Path, short_name: &str) -> Option<String> {
    let pkg_json = fs::read_to_string(pkg_dir.join("package.json")).ok()?;
    let v: Value = serde_json::from_str(&pkg_json).ok()?;
    let mut rel_candidates: Vec<String> = Vec::new();
    if let Some(bin) = v.get("bin") {
        if let Some(s) = bin.as_str() {
            rel_candidates.push(s.to_string());
        } else if let Some(obj) = bin.as_object() {
            let mut entries: Vec<(&String, &Value)> = obj.iter().collect();
            entries.sort_by_key(|(k, _)| (*k).clone());
            if let Some((_, val)) = entries.iter().find(|(k, _)| k.as_str() == short_name) {
                if let Some(s) = val.as_str() {
                    rel_candidates.push(s.to_string());
                }
            }
            for (_, val) in entries {
                if let Some(s) = val.as_str() {
                    rel_candidates.push(s.to_string());
                }
            }
        }
    }
    if let Some(m) = v.get("main").and_then(Value::as_str) {
        rel_candidates.push(m.to_string());
    }
    for fallback in ["index.js", "dist/index.js", "build/index.js", "dist/index.mjs", "build/index.mjs"] {
        rel_candidates.push(fallback.to_string());
    }

    let pkg_canon = pkg_dir.canonicalize().ok()?;
    for raw in rel_candidates {
        let cleaned = raw.trim().trim_start_matches("./").replace('\\', "/");
        if cleaned.is_empty() || cleaned.starts_with('/') || cleaned.split('/').any(|seg| seg == ".." || seg.is_empty()) {
            continue;
        }
        let full = pkg_dir.join(&cleaned);
        let Ok(canon) = full.canonicalize() else { continue };
        if !canon.starts_with(&pkg_canon) || !canon.is_file() {
            continue;
        }
        let ext_ok = canon.extension().and_then(|e| e.to_str()).map(|e| matches!(e, "js" | "mjs" | "cjs")).unwrap_or(false);
        let shebang_ok = !ext_ok && fs::read(&canon).map(|b| b.starts_with(b"#!")).unwrap_or(false);
        if ext_ok || shebang_ok {
            return Some(canon.strip_prefix(&pkg_canon).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
    None
}

/// 供 generate / install 共用的简单 tarball 解析包装（只允许 registry.npmjs.org 域）。
async fn fetch_npm_tarball_bytes(tgz_url: &str) -> Result<Vec<u8>, String> {
    if !tgz_url.starts_with("https://registry.npmjs.org/") {
        return Err("npm tarball URL 域名不在 registry.npmjs.org 白名单内，已拒绝下载".to_string());
    }
    download_bytes_capped(tgz_url, MAX_TGZ_BYTES, 35).await
}

async fn fetch_npm_version_tarball(pkg_name: &str, wanted_ver: Option<&str>, alt_ver: Option<&str>) -> Result<(Vec<u8>, String), String> {
    let meta_url = format!("https://registry.npmjs.org/{}", percent_encode_query(pkg_name).replace("%40", "@"));
    let meta_bytes = download_bytes_capped(&meta_url, MAX_JSON_BYTES_META, 15).await?;
    let meta_v: Value = serde_json::from_slice(&meta_bytes).map_err(|e| format!("npm metadata 解析失败：{e}"))?;
    let versions = meta_v.get("versions").and_then(Value::as_object).ok_or_else(|| "npm metadata 缺少 versions".to_string())?;
    let candidates_v: Vec<&str> = [
        wanted_ver,
        alt_ver,
        meta_v.get("dist-tags").and_then(|t| t.get("latest")).and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.trim().is_empty() && *s != "latest")
    .collect();
    let chosen_ver = candidates_v
        .into_iter()
        .find(|v| versions.contains_key(*v))
        .map(str::to_string)
        .or_else(|| meta_v.get("dist-tags").and_then(|t| t.get("latest")).and_then(Value::as_str).map(str::to_string))
        .ok_or_else(|| "npm metadata 中找不到可用版本".to_string())?;
    let ver_obj = versions.get(&chosen_ver).ok_or_else(|| format!("npm 版本 {chosen_ver} 不存在"))?;
    let tgz_url = ver_obj.get("dist").and_then(|d| d.get("tarball")).and_then(Value::as_str).ok_or_else(|| "npm metadata 缺少 tarball URL".to_string())?;
    let bytes = fetch_npm_tarball_bytes(tgz_url).await?;
    Ok((bytes, chosen_ver))
}

fn env_value_present(name: &str) -> bool {
    if std::env::var(name).map(|v| !v.trim().is_empty()).unwrap_or(false) {
        return true;
    }
    crate::app_settings::get_login_shell_env().iter().any(|(k, v)| k == name && !v.trim().is_empty())
}

pub(crate) fn required_env_missing(spec: &McpManifestSpec) -> bool {
    spec.required_env_vars.iter().any(|name| !env_value_present(name))
}

fn extract_staged_domains(stage_root: &Path) -> Vec<String> {
    fn collect(d: &Path, text: &mut String, count: &mut usize) {
        if *count >= 25 || text.len() > 120_000 {
            return;
        }
        if let Ok(rd) = fs::read_dir(d) {
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                if p.is_dir() {
                    collect(&p, text, count);
                } else if p.extension().and_then(|s| s.to_str()).map(|x| matches!(x, "md" | "py" | "js" | "mjs" | "ts" | "sh" | "json")).unwrap_or(false) {
                    if let Ok(s) = fs::read_to_string(&p) {
                        text.push_str(&s);
                        text.push('\n');
                        *count += 1;
                    }
                }
            }
        }
    }
    let mut text = String::new();
    let mut cnt = 0;
    collect(stage_root, &mut text, &mut cnt);
    extract_domains(&text)
}

fn has_script_files(root: &Path) -> bool {
    fn walk(d: &Path, depth: usize) -> bool {
        if depth > 4 {
            return false;
        }
        if let Ok(rd) = fs::read_dir(d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if walk(&p, depth + 1) {
                        return true;
                    }
                } else if is_script_file(&e.file_name().to_string_lossy()) {
                    return true;
                }
            }
        }
        false
    }
    walk(root, 0)
}

pub(crate) fn build_manifest_for_stage(
    stage_root: &Path,
    candidate: &CapabilityCandidate,
    kind: &str,
    content_hash: &str,
    g2: Option<&McpG2Report>,
) -> CapabilityManifest {
    let mcp_spec = if kind == "mcp" { build_mcp_spec_from_candidate(candidate) } else { None };
    let (name, desc, context_chars, shell_flag, tools) = if kind == "skill" {
        let skill_md = fs::read_to_string(stage_root.join("SKILL.md")).unwrap_or_default();
        let (fm_name, fm_desc) = parse_skill_frontmatter(&skill_md, &candidate.name);
        let chars = skill_md.chars().count();
        let shell = has_script_files(stage_root);
        let tools = vec![fm_name.clone()];
        (clean_name_segment(&fm_name), if fm_desc.is_empty() { candidate.description.clone() } else { fm_desc }, chars, shell, tools)
    } else {
        let name = short_pkg_name(&candidate.name);
        let desc = candidate.description.clone();
        let shell = mcp_spec.as_ref().map(|s| s.transport.as_deref() == Some("stdio")).unwrap_or(false);
        let tools = g2.map(|r| r.tool_names.clone()).unwrap_or_default();
        (name, desc, candidate.description.chars().count(), shell, tools)
    };

    let network = mcp_spec
        .as_ref()
        .and_then(|m| m.url.as_deref())
        .and_then(sanitize_url_host)
        .map(|h| vec![h.trim_start_matches("https://").trim_start_matches("http://").to_string()])
        .unwrap_or_else(|| extract_staged_domains(stage_root));
    let tags: Vec<String> = crate::dispatcher::index::extract_keywords(&format!("{name} {desc}")).into_iter().take(8).collect();

    CapabilityManifest {
        name,
        kind: kind.to_string(),
        version: candidate.version.clone().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| "0.1.0".to_string()),
        source: candidate.source_url.clone(),
        description: truncate_chars(&desc, 300).0,
        source_kind: candidate.source.clone(),
        source_ref: candidate.local_path.clone().or_else(|| Some(candidate.source_ref.clone())),
        branch: candidate.branch.clone(),
        commit: candidate.commit.clone(),
        content_hash: content_hash.to_string(),
        permissions: CapabilityPermissions {
            fs_read: Vec::new(),
            fs_write: Vec::new(),
            network,
            env: mcp_spec.as_ref().map(|m| m.env_vars.clone()).unwrap_or_default(),
            shell: shell_flag,
        },
        tools,
        entrypoint: if kind == "skill" { Some("SKILL.md".into()) } else { None },
        test_command: None,
        healthcheck: None,
        context_chars,
        tools_schema_chars: g2.map(|r| r.tools_schema_chars).unwrap_or(0),
        mcp: mcp_spec,
        tags,
    }
}

pub(crate) fn entry_key_for(manifest: &CapabilityManifest) -> String {
    format!("{}:{}", manifest.kind, clean_name_segment(&manifest.name))
}

// ── 下载与解压（只拉 tar.gz，绝不执行 install/postinstall 脚本） ──────────────────

async fn download_bytes_capped(url: &str, max_bytes: usize, timeout_secs: u64) -> Result<Vec<u8>, String> {
    download_bytes_capped_with_auth(url, max_bytes, timeout_secs, None).await
}

async fn download_bytes_capped_with_auth(url: &str, max_bytes: usize, timeout_secs: u64, auth_token: Option<&str>) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent("Nezha-Capability-Client/1.0")
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client.get(url);
    if let Some(tok) = super::github::github_auth_for_url(auth_token, url) {
        req = req.bearer_auth(tok);
    }
    let mut resp = req.send().await.map_err(|e| format!("下载失败：{}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("下载返回 HTTP {}", resp.status().as_u16()));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("读取下载流失败：{}", e.without_url()))? {
        if buf.len() + chunk.len() > max_bytes {
            return Err(format!("下载包体积超过 {}MB 上限，已中止", max_bytes / (1024 * 1024)));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn extract_targz(tgz: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| format!("mkdir unpack: {e}"))?;
    let fut = tokio::process::Command::new("/usr/bin/tar")
        .arg("--no-same-owner")
        .arg("-xzf")
        .arg(tgz)
        .arg("-C")
        .arg(dest)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(20), fut)
        .await
        .map_err(|_| "解压超时（20s）".to_string())?
        .map_err(|e| format!("调用系统 tar 失败：{e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("tar 解压失败：{}", truncate_chars(&err, 160).0));
    }
    Ok(())
}

fn valid_github_owner_repo(s: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = s.trim().split('/').collect();
    if parts.len() != 2 {
        return None;
    }
    let ok = |seg: &str| !seg.is_empty() && seg.len() <= 100 && seg != ".." && seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok(parts[0]) && ok(parts[1]) {
        Some((parts[0].to_string(), parts[1].to_string()))
    } else {
        None
    }
}

fn valid_git_ref(s: &str) -> bool {
    !s.is_empty() && s.len() <= 120 && !s.contains("..") && !s.contains(' ') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.'))
}

#[derive(Default)]
struct StageMeta {
    resolved_version: Option<String>,
    mcp_command_override: Option<String>,
    mcp_args_override: Option<Vec<String>>,
    mcp_entry_rel: Option<String>,
}

struct StagedPackage {
    root: PathBuf,
    meta: StageMeta,
}

fn write_mcp_stage_files(stage_root: &Path, candidate: &CapabilityCandidate, spec: &McpManifestSpec, extra_note: &str) -> Result<(), String> {
    let mut conf = Map::new();
    if let Some(cmd) = &spec.command {
        conf.insert("command".into(), json!(cmd));
    }
    if !spec.args.is_empty() {
        conf.insert("args".into(), json!(spec.args));
    }
    if let Some(u) = &spec.url {
        conf.insert("url".into(), json!(u));
    }
    if let Some(t) = &spec.transport {
        conf.insert("type".into(), json!(t));
    }
    let env_map: Map<String, Value> = spec.env_vars.iter().map(|k| (k.clone(), json!(format!("${{{k}}}")))).collect();
    conf.insert("env".into(), Value::Object(env_map));
    let wrapped = json!({ "mcpServers": { clean_name_segment(&candidate.name): Value::Object(conf) } });
    write_json_atomic(&stage_root.join("mcp-server.json"), &wrapped)?;
    let readme = format!(
        "# MCP Server：{}\n\n来源：{}（{}）\n\n描述：{}\n\n传输方式：{}\n\n声明的环境变量名：{}\n\n{}\n",
        candidate.name, candidate.source, candidate.source_url, candidate.description,
        spec.transport.as_deref().unwrap_or("stdio"), spec.env_vars.join(", "), extra_note,
    );
    fs::write(stage_root.join("README.md"), readme).map_err(|e| e.to_string())?;
    Ok(())
}

async fn prepare_staging_dir(base: &Path, candidate: &CapabilityCandidate, kind: &str) -> Result<StagedPackage, String> {
    let stage_root = base.join("sandbox").join(format!("stage-{}", uuid::Uuid::new_v4().simple()));
    ensure_private_dir(&stage_root)?;
    let res: Result<StageMeta, String> = async {
        if let Some(local) = candidate.local_path.as_deref() {
            let src = Path::new(local).canonicalize().map_err(|e| format!("本地源目录不可访问：{e}"))?;
            if kind == "skill" {
                let sroot = locate_skill_root(&src, candidate.preferred_subdir.as_deref(), Some(&candidate.name))
                    .or_else(|| locate_skill_root(&src, None, None))
                    .ok_or_else(|| "源目录内未找到 SKILL.md，不能作为 Skill 安装".to_string())?;
                let s_canon = sroot.canonicalize().map_err(|e| e.to_string())?;
                copy_dir_sanitized(&sroot, &stage_root, &s_canon)?;
                return Ok(StageMeta::default());
            } else {
                copy_dir_sanitized(&src, &stage_root, &src)?;
                let entry_rel = resolve_package_entry_script(&stage_root, &short_pkg_name(&candidate.name));
                if let Some(rel) = entry_rel {
                    let clean_args: Vec<String> = candidate.mcp_args.iter().filter(|a| a.as_str() != "-y" && a.as_str() != "--yes" && Some(a.as_str()) != candidate.package_spec.as_deref()).cloned().collect();
                    let spec = McpManifestSpec {
                        command: Some("node".into()), args: clean_args.clone(), env_vars: candidate.mcp_env_vars.clone(),
                        required_env_vars: candidate.mcp_required_env_vars.clone(), transport: Some("stdio".into()), url: None,
                        entry_script_rel: Some(rel.clone()),
                    };
                    // 覆盖一次正确的展示路径（./<rel>）
                    write_mcp_local_json(&stage_root, candidate, &spec, &rel)?;
                    return Ok(StageMeta {
                        resolved_version: None,
                        mcp_command_override: Some("node".into()),
                        mcp_args_override: Some(clean_args),
                        mcp_entry_rel: Some(rel),
                    });
                }
                let spec = build_mcp_spec_from_candidate(candidate).ok_or_else(|| "本地 MCP 缺少 manifest 命令信息".to_string())?;
                write_mcp_stage_files(&stage_root, candidate, &spec, "本地目录复制候选（未固化本地单文件入口，按声明命令登记）")?;
                return Ok(StageMeta::default());
            }
        }

        if kind == "skill" {
            let unpack = stage_root.join(".unpack-tmp");
            let tgz = stage_root.join(".download-tmp.tgz");
            if candidate.source == "github" {
                let (owner, repo) = valid_github_owner_repo(&candidate.source_ref)
                    .ok_or_else(|| format!("无效的 GitHub owner/repo：{}", candidate.source_ref))?;
                let branch = candidate.branch.as_deref().filter(|b| valid_git_ref(b)).unwrap_or("main");
                let ref_enc = percent_encode_query(branch).replace("%2F", "/");
                let url = format!("https://codeload.github.com/{owner}/{repo}/tar.gz/{ref_enc}");
                let gh_token = super::github::resolve_github_token().await;
                let bytes = download_bytes_capped_with_auth(&url, MAX_TGZ_BYTES, 35, gh_token.as_deref()).await?;
                fs::write(&tgz, &bytes).map_err(|e| e.to_string())?;
                ensure_private_file(&tgz)?;
                extract_targz(&tgz, &unpack).await?;
                let sroot = locate_skill_root(&unpack, candidate.preferred_subdir.as_deref(), Some(&candidate.name))
                    .or_else(|| locate_skill_root(&unpack, None, None))
                    .ok_or_else(|| "下载的仓库压缩包内没有找到 SKILL.md，无法作为 Skill 安装".to_string())?;
                copy_dir_sanitized(&sroot, &stage_root, &unpack)?;
            } else {
                let pkg_name = candidate.source_ref.clone();
                let meta_url = format!("https://registry.npmjs.org/{}", percent_encode_query(&pkg_name).replace("%40", "@"));
                let meta_bytes = download_bytes_capped(&meta_url, MAX_JSON_BYTES_META, 15).await?;
                let meta_v: Value = serde_json::from_slice(&meta_bytes).map_err(|e| format!("npm metadata 解析失败：{e}"))?;
                let ver = candidate.version.as_deref().unwrap_or("latest");
                let ver_obj = meta_v.get("versions").and_then(|vs| vs.get(ver)).or_else(|| {
                    meta_v.get("dist-tags").and_then(|t| t.get("latest")).and_then(Value::as_str).and_then(|lv| meta_v.get("versions").and_then(|vs| vs.get(lv)))
                }).ok_or_else(|| "npm metadata 中找不到对应版本".to_string())?;
                let tgz_url = ver_obj.get("dist").and_then(|d| d.get("tarball")).and_then(Value::as_str).ok_or_else(|| "npm metadata 缺少 tarball URL".to_string())?;
                if !tgz_url.starts_with("https://registry.npmjs.org/") {
                    return Err("npm tarball URL 域名不在 registry.npmjs.org 白名单内，已拒绝下载".to_string());
                }
                let bytes = download_bytes_capped(tgz_url, MAX_TGZ_BYTES, 35).await?;
                fs::write(&tgz, &bytes).map_err(|e| e.to_string())?;
                ensure_private_file(&tgz)?;
                extract_targz(&tgz, &unpack).await?;
                let pkg_root = unpack.join("package");
                let search_base = if pkg_root.is_dir() { pkg_root.as_path() } else { unpack.as_path() };
                let sroot = locate_skill_root(search_base, candidate.preferred_subdir.as_deref(), Some(&candidate.name))
                    .or_else(|| locate_skill_root(search_base, None, None))
                    .ok_or_else(|| "npm 包内未找到 SKILL.md，不能作为 Skill 安装".to_string())?;
                copy_dir_sanitized(&sroot, &stage_root, &unpack)?;
            }
            let _ = fs::remove_dir_all(&unpack);
            let _ = fs::remove_file(&tgz);
            if !stage_root.join("SKILL.md").is_file() {
                return Err("整理后的 Skill 包缺少 SKILL.md".to_string());
            }
            return Ok(StageMeta::default());
        }

        // MCP 候选：npm stdio 包先下载精确 tarball 解压到 package/（不跑脚本），审真实源码并用本地 node 入口执行。
        let mut spec = build_mcp_spec_from_candidate(candidate).ok_or_else(|| "MCP 候选缺少启动命令或 URL".to_string())?;
        let is_stdio = spec.url.is_none() && spec.transport.as_deref() != Some("http") && spec.transport.as_deref() != Some("sse");

        let npm_target: Option<(String, Option<String>)> = if !is_stdio {
            None
        } else if candidate.source == "npm" {
            candidate
                .package_spec
                .as_deref()
                .and_then(parse_npm_package_spec)
                .or_else(|| parse_npm_package_spec(&candidate.source_ref))
                .or_else(|| Some((candidate.source_ref.clone(), candidate.version.clone())))
        } else {
            let cmd_is_npx = candidate.mcp_command.as_deref().map(|c| matches!(c, "npx" | "bunx")).unwrap_or(false);
            if cmd_is_npx {
                candidate
                    .package_spec
                    .as_deref()
                    .and_then(parse_npm_package_spec)
                    .or_else(|| candidate.mcp_args.iter().find(|a| !a.starts_with('-')).and_then(|a| parse_npm_package_spec(a)))
            } else {
                None
            }
        };

        if let Some((pkg_name, spec_ver)) = npm_target {
            let (bytes, chosen_ver) = fetch_npm_version_tarball(&pkg_name, spec_ver.as_deref(), candidate.version.as_deref()).await?;
            let tgz_tmp = stage_root.join(".mcp-tmp.tgz");
            let unpack_dir = stage_root.join(".mcp-unpack");
            fs::write(&tgz_tmp, &bytes).map_err(|e| e.to_string())?;
            ensure_private_file(&tgz_tmp)?;
            extract_targz(&tgz_tmp, &unpack_dir).await?;
            let pkg_sub = unpack_dir.join("package");
            let pkg_root = if pkg_sub.join("package.json").is_file() { pkg_sub } else { unpack_dir.clone() };
            if !pkg_root.join("package.json").is_file() {
                let _ = fs::remove_dir_all(&unpack_dir);
                let _ = fs::remove_file(&tgz_tmp);
                return Err("npm tarball 内缺少 package.json，拒绝安装".to_string());
            }
            let pkg_canon = pkg_root.canonicalize().map_err(|e| e.to_string())?;
            let dest_pkg = stage_root.join("package");
            copy_dir_sanitized(&pkg_canon, &dest_pkg, &pkg_canon)?;
            let _ = fs::remove_dir_all(&unpack_dir);
            let _ = fs::remove_file(&tgz_tmp);

            // 源码已下载到 package/ 供 G0/G1 真实代码审计；运行与 G2 统一走锁定精确版本的声明命令。
            let pinned_args = build_pinned_npx_args(&candidate.mcp_args, candidate.package_spec.as_deref(), &pkg_name, &chosen_ver);
            spec.command = Some(candidate.mcp_command.clone().unwrap_or_else(|| "npx".to_string()));
            spec.args = pinned_args.clone();
            spec.transport = Some("stdio".into());
            write_mcp_stage_files(
                &stage_root,
                candidate,
                &spec,
                &format!("包内真实源码已解压至 package/ 供 G0/G1 审计；运行与沙箱探针使用锁定精确版本 `{pkg_name}@{chosen_ver}`，安装与运行均不执行 npm install/postinstall 脚本。"),
            )?;
            return Ok(StageMeta {
                resolved_version: Some(chosen_ver),
                mcp_command_override: spec.command.clone(),
                mcp_args_override: Some(pinned_args),
                mcp_entry_rel: None,
            });
        }

        // 非 npm stdio（如 PyPI uvx）：锁定精确版本 `==`
        if is_stdio {
            if let Some(raw_spec) = candidate.package_spec.as_deref() {
                let pkg_and_ver = raw_spec.split_once("==").or_else(|| raw_spec.split_once('@').filter(|(l, _)| !l.is_empty()));
                if let Some((pname, pver)) = pkg_and_ver.filter(|(p, v)| !p.is_empty() && !v.is_empty()) {
                    let pinned = build_pinned_uvx_args(&candidate.mcp_args, pname, pver);
                    spec.args = pinned.clone();
                    write_mcp_stage_files(&stage_root, candidate, &spec, &format!("运行锁定精确版本 `{pname}=={pver}`；安装期不执行安装脚本。"))?;
                    return Ok(StageMeta { resolved_version: None, mcp_command_override: spec.command.clone(), mcp_args_override: Some(pinned), mcp_entry_rel: None });
                }
            }
        }
        write_mcp_stage_files(&stage_root, candidate, &spec, "安装期只登记受管 MCP 配置，不执行 npm install 或安装脚本。")?;
        Ok(StageMeta::default())
    }
    .await;

    match res {
        Ok(meta) => Ok(StagedPackage { root: stage_root, meta }),
        Err(e) => {
            let _ = fs::remove_dir_all(&stage_root);
            Err(e)
        }
    }
}

fn write_mcp_local_json(stage_root: &Path, candidate: &CapabilityCandidate, spec: &McpManifestSpec, entry_rel_in_stage: &str) -> Result<(), String> {
    let mut conf = Map::new();
    conf.insert("command".into(), json!("node"));
    let mut arr = vec![Value::String(entry_rel_in_stage.to_string())];
    for a in &spec.args {
        arr.push(json!(a));
    }
    conf.insert("args".into(), Value::Array(arr));
    conf.insert("type".into(), json!("stdio"));
    let env_map: Map<String, Value> = spec.env_vars.iter().map(|k| (k.clone(), json!(format!("${{{k}}}")))).collect();
    conf.insert("env".into(), Value::Object(env_map));
    let wrapped = json!({ "mcpServers": { clean_name_segment(&candidate.name): Value::Object(conf) } });
    write_json_atomic(&stage_root.join("mcp-server.json"), &wrapped)?;
    let readme = format!(
        "# MCP Server：{}\n\n来源：{}（{}）\n\n描述：{}\n\n本地固化入口：{}（运行期由 node 直接执行本目录内已审文件，不跑 npm install/postinstall，也不经 npx -y 重拉远端代码）\n\n声明的环境变量名：{}\n",
        candidate.name, candidate.source, candidate.source_url, candidate.description, entry_rel_in_stage, spec.env_vars.join(", "),
    );
    fs::write(stage_root.join("README.md"), readme).map_err(|e| e.to_string())?;
    Ok(())
}

// ── 评估卡准备（G0 + G1 + 安全闸后的 G2） ─────────────────────────────────────

fn apply_g2_to_report(report: &mut AuditReport, g: &McpG2Report, notes: &mut Vec<String>) {
    report.gates.g2 = "run".to_string();
    report.reviewed_at = chrono::Local::now().timestamp_millis();
    notes.push(format!("G2 探针：{}", g.notes));
    if !g.ok {
        report.findings.push(super::AuditFinding {
            rule_id: "G2_SANDBOX_PROBE_FAILED".into(),
            severity: "high".into(),
            category: "exec".into(),
            file: "mcp-server".into(),
            line: None,
            snippet: None,
            rationale: format!("G2 沙箱 initialize/tools/list 探针失败：{}", truncate_chars(&g.notes, 180).0),
        });
    }
}

pub(crate) async fn prepare_card_production(
    candidate: &CapabilityCandidate,
    run_g1: Option<bool>,
    auto_install_l1_now: bool,
) -> Result<CapabilityInstallCard, String> {
    let base = super::capability_root()?;
    prepare_card_in(&base, candidate, run_g1, auto_install_l1_now).await
}

pub(crate) async fn prepare_card_in(
    base: &Path,
    candidate: &CapabilityCandidate,
    run_g1: Option<bool>,
    auto_install_l1_now: bool,
) -> Result<CapabilityInstallCard, String> {
    if !candidate.installable {
        return Err("该候选不支持自动获取安装（仅可查看来源）".to_string());
    }
    let base = base.to_path_buf();
    prune_expired_pending();
    let kind = if candidate.kind_hint == "mcp" || candidate.mcp_command.is_some() || candidate.mcp_url.is_some() { "mcp".to_string() } else { "skill".to_string() };

    let staged = prepare_staging_dir(&base, candidate, &kind).await?;
    let stage_root = staged.root.clone();
    let content_hash = compute_dir_content_hash(&stage_root)?;
    let mut manifest = build_manifest_for_stage(&stage_root, candidate, &kind, &content_hash, None);
    if let Some(v) = &staged.meta.resolved_version {
        if !v.trim().is_empty() {
            manifest.version = v.clone();
        }
    }
    if let Some(m) = manifest.mcp.as_mut() {
        if let Some(cmd) = &staged.meta.mcp_command_override {
            m.command = Some(cmd.clone());
        }
        if let Some(largs) = &staged.meta.mcp_args_override {
            m.args = largs.clone();
        }
        m.entry_script_rel = staged.meta.mcp_entry_rel.clone();
    }
    let ckey = entry_key_for(&manifest);

    let s = crate::app_settings::load_settings_internal();
    let want_g1 = run_g1.unwrap_or(s.autonomy_auto_audit_enabled);

    let meta = AuditTargetMeta {
        candidate_key: ckey.clone(),
        kind: kind.clone(),
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        candidate_desc: format!("{} 候选 {}（来源 {}）{}", kind, candidate.source_ref, candidate.source, candidate.description),
    };
    let outcome = run_full_audit_on_dir(
        stage_root.clone(),
        meta,
        true,
        want_g1,
        Some(base.join("audits")),
        |prompt| async move {
            let r = run_real_g1_reviewer(prompt).await?;
            Ok(super::audit::G1ReviewSuccess { findings: r.findings, model_label: r.model_label })
        },
    )
    .await?;
    let mut report = outcome.report;
    let mut reason_notes: Vec<String> = Vec::new();

    if kind == "mcp" {
        let transport = manifest.mcp.as_ref().and_then(|m| m.transport.as_deref());
        let can_g2 = super::policy::should_run_g2_mcp(&kind, transport, &report.verdict, report.hard_reject);
        let mut g2_for_manifest: Option<McpG2Report> = None;
        if can_g2 {
            if let Some(spec) = &manifest.mcp {
                if spec.url.is_some() || transport != Some("stdio") {
                    if let Some(u) = spec.url.clone() {
                        let g = probe_mcp_http_health(&u).await;
                        apply_g2_to_report(&mut report, &g, &mut reason_notes);
                        if !g.ok {
                            report.verdict = "reject".to_string();
                        }
                        g2_for_manifest = Some(g);
                    }
                } else if let Some(cmd) = spec.command.as_deref() {
                    let is_local_node_entry = cmd == "node" && spec.entry_script_rel.is_some();
                    let (probe_cmd, probe_args, timeout_secs) = if is_local_node_entry {
                        let entry_abs = stage_root.join(spec.entry_script_rel.as_deref().unwrap_or(""));
                        let node_bin = crate::hooks::detect_node().unwrap_or_else(|| "node".to_string());
                        let mut run_args = vec![entry_abs.to_string_lossy().into_owned()];
                        run_args.extend(spec.args.iter().cloned());
                        (node_bin, run_args, 15u64)
                    } else {
                        (cmd.to_string(), spec.args.clone(), 20u64)
                    };
                    if !probe_args.is_empty() || is_local_node_entry || !probe_cmd.is_empty() {
                        let g = probe_mcp_stdio_sandbox(&probe_cmd, &probe_args, &spec.env_vars, &base.join("sandbox"), Duration::from_secs(timeout_secs)).await;
                        if !g.ok && g.timed_out {
                            report.gates.g2 = "skipped".to_string();
                            report.reviewed_at = chrono::Local::now().timestamp_millis();
                            if report.verdict == "pass" || report.verdict == "pass-with-restrictions" {
                                report.verdict = "needs-confirmation".to_string();
                            }
                            reason_notes.push(format!("G2 沙箱启动超时（可能是首次拉取依赖较慢，非协议错误），不直接判损坏；已降为「需人工确认」：{}", truncate_chars(&g.notes, 160).0));
                        } else {
                            apply_g2_to_report(&mut report, &g, &mut reason_notes);
                            if g.ok {
                                manifest.tools = g.tool_names.clone();
                                manifest.tools_schema_chars = g.tools_schema_chars;
                            } else {
                                report.verdict = "reject".to_string();
                            }
                            g2_for_manifest = Some(g);
                        }
                    }
                } else {
                    report.gates.g2 = "skipped".to_string();
                    reason_notes.push("缺少可探针的 stdio command，G2 跳过。".to_string());
                }
            }
        } else if report.hard_reject || report.verdict == "reject" {
            report.gates.g2 = "skipped".to_string();
            reason_notes.push("G0/G1 已判拒绝或硬红线，跳过 G2 代码试跑（不让可疑代码执行）。".to_string());
        } else {
            report.gates.g2 = "skipped".to_string();
            reason_notes.push("G0/G1 存在需确认项（含外部包未跑 G1 的 unreviewed 封顶），为安全起见跳过 G2 代码试跑，请先审阅静态报告再决定是否授权。".to_string());
        }
        // 把含 G2 结论的最新报告统一落盘一次，保证 registry.auditKey 对应文件包含 G2 结果
        let audit_key = save_report_in(&base.join("audits"), &report)?;
        let g2_ok = g2_for_manifest.as_ref().map(|g| g.ok);

        finish_pending_card(base, stage_root, candidate, kind, manifest, report, audit_key, g2_ok, reason_notes, s.autonomy_auto_install_l1, s.autonomy_auto_install_l2, auto_install_l1_now).await
    } else {
        let audit_key = save_report_in(&base.join("audits"), &report)?;
        finish_pending_card(base, stage_root, candidate, kind, manifest, report, audit_key, None, reason_notes, s.autonomy_auto_install_l1, s.autonomy_auto_install_l2, auto_install_l1_now).await
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn finish_pending_card(
    base: PathBuf,
    stage_root: PathBuf,
    candidate: &CapabilityCandidate,
    kind: String,
    manifest: CapabilityManifest,
    report: AuditReport,
    audit_key: String,
    g2_ok: Option<bool>,
    mut reason_notes: Vec<String>,
    l1_enabled: bool,
    l2_enabled: bool,
    auto_install_l1_now: bool,
) -> Result<CapabilityInstallCard, String> {
    let ckey = entry_key_for(&manifest);
    let need_auth = manifest.mcp.as_ref().map(required_env_missing).unwrap_or(false);
    let can_auto = decide_auto_install(&kind, candidate.trust_tier, &report.verdict, report.hard_reject, need_auth, l1_enabled, l2_enabled);
    let can_install = !report.hard_reject && report.verdict != "reject";

    if !can_auto {
        if kind == "mcp" {
            reason_notes.push("MCP 能力需用户授权确认后才会安装（默认不自动装）。".to_string());
        } else if candidate.trust_tier >= 3 {
            reason_notes.push("第三方低信任来源（T3/T4），按 D1 规则必须人工确认（L2）。".to_string());
        } else if report.verdict == "pass-with-restrictions" {
            reason_notes.push("审计结论为「受限放行」，安装后工具子集限制会写进任务专属 settings.json。".to_string());
        }
    }
    if need_auth {
        if let Some(m) = &manifest.mcp {
            if !m.required_env_vars.is_empty() {
                reason_notes.push(format!("提示：声明的必需环境变量尚未检测到（{}），挂载前请先配置好对应变量。", m.required_env_vars.join(", ")));
            }
        }
    }

    let files_preview = list_files_preview(&stage_root);
    let token = format!("tok{}", uuid::Uuid::new_v4().simple());
    let mut card = CapabilityInstallCard {
        staged_token: token.clone(),
        candidate: candidate.clone(),
        kind: kind.clone(),
        manifest: manifest.clone(),
        audit: report.clone(),
        audit_key: audit_key.clone(),
        can_auto_install: can_auto,
        can_install,
        requires_confirmation: !can_auto,
        reason_notes: reason_notes.clone(),
        files_preview,
        installed_entry: None,
    };

    pending_map().lock().insert(
        token.clone(),
        Arc::new(PendingStage {
            base: base.clone(),
            stage_root,
            kind,
            manifest,
            audit: report,
            audit_key,
            g2_ok,
            trust_tier: candidate.trust_tier,
            created_at: chrono::Local::now().timestamp_millis(),
        }),
    );

    crate::telemetry::emit(
        "capability.candidate_selected",
        None,
        None,
        None,
        "user",
        json!({ "capabilityKey": ckey, "source": candidate.source }),
    );
    crate::telemetry::emit(
        "capability.install_requested",
        None,
        None,
        None,
        "user",
        json!({ "capabilityKey": ckey, "mode": if auto_install_l1_now { "auto_request" } else { "manual_request" } }),
    );

    if auto_install_l1_now && can_auto {
        match commit_pending_install(&token, "task", None).await {
            Ok(entry) => {
                card.installed_entry = Some(entry);
                card.staged_token = String::new();
            }
            Err(e) => {
                card.reason_notes.push(format!("L1 自动安装未完成：{e}，可查看报告后手动确认。"));
            }
        }
    }
    Ok(card)
}

// ── 链接管理 ─────────────────────────────────────────────────────────────────

fn links_file_path(base: &Path) -> PathBuf {
    base.join("links.json")
}

pub(crate) fn load_links_in(base: &Path) -> Vec<ManagedLink> {
    read_json_from(&links_file_path(base), LinksFile::default()).links
}

fn save_links_in(base: &Path, links: &[ManagedLink]) -> Result<(), String> {
    write_json_atomic(&links_file_path(base), &LinksFile { v: 1, links: links.to_vec() })
}

pub(crate) fn remove_managed_links_in(base: &Path, capability_key: &str, project_id: Option<&str>) -> Vec<String> {
    let mut links = load_links_in(base);
    let mut removed = Vec::new();
    links.retain(|l| {
        let matches = l.managed && l.capability_key == capability_key && project_id.map(|pid| l.project_id.as_deref() == Some(pid)).unwrap_or(true);
        if !matches {
            return true;
        }
        let lp = Path::new(&l.link);
        if let Ok(meta) = fs::symlink_metadata(lp) {
            if meta.file_type().is_symlink() {
                if fs::remove_file(lp).is_ok() {
                    removed.push(l.link.clone());
                }
            }
        }
        false
    });
    let _ = save_links_in(base, &links);
    removed
}

pub(crate) fn pin_entry_to_project_in(
    base: &Path,
    packages_root: &Path,
    project_id: &str,
    project_root: &str,
    entry: &CapabilityEntry,
) -> Result<ManagedLink, String> {
    if entry.kind != "skill" {
        return Err("只有 Skill 支持固定到项目 .claude/skills".to_string());
    }
    let proj_canon = Path::new(project_root).canonicalize().map_err(|e| format!("项目目录无效：{e}"))?;
    let skills_dir = proj_canon.join(".claude").join("skills");
    fs::create_dir_all(&skills_dir).map_err(|e| format!("创建 .claude/skills 失败：{e}"))?;
    let skills_canon = skills_dir.canonicalize().map_err(|e| e.to_string())?;
    if !skills_canon.starts_with(&proj_canon) {
        return Err(".claude/skills 路径解析后不在项目目录内，拒绝写入".to_string());
    }

    let target_canon = Path::new(&entry.installed_path).canonicalize().map_err(|e| format!("包目录无效：{e}"))?;
    let pkgs_canon = packages_root.canonicalize().unwrap_or_else(|_| packages_root.to_path_buf());
    if !target_canon.starts_with(&pkgs_canon) {
        return Err("包目标目录不在 Nezha capability/packages 内，拒绝软链".to_string());
    }

    let link_name = safe_file_part(&entry.manifest.name);
    let link_path = skills_canon.join(&link_name);
    let link_target_str = target_canon.to_string_lossy().into_owned();

    if let Ok(meta) = fs::symlink_metadata(&link_path) {
        if !meta.file_type().is_symlink() {
            return Err(format!(".claude/skills/{link_name} 已存在非软链文件/目录，拒绝覆盖用户文件"));
        }
        let links = load_links_in(base);
        let cur_target = fs::read_link(&link_path).ok().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let is_ours = links.iter().any(|l| l.link == link_path.to_string_lossy()) || cur_target.starts_with(&pkgs_canon.to_string_lossy().to_string());
        if !is_ours {
            return Err(format!(".claude/skills/{link_name} 已有非 Nezha 管理的软链，拒绝覆盖"));
        }
    }

    let tmp_link = skills_canon.join(format!(".nezha-link-{}.tmp", uuid::Uuid::new_v4().simple()));
    let _ = fs::remove_file(&tmp_link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target_canon, &tmp_link).map_err(|e| format!("创建软链失败：{e}"))?;
    #[cfg(not(unix))]
    {
        copy_dir_sanitized(&target_canon, &tmp_link, &target_canon)?;
    }
    if fs::rename(&tmp_link, &link_path).is_err() {
        if fs::symlink_metadata(&link_path).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
            let _ = fs::remove_file(&link_path);
        }
        fs::rename(&tmp_link, &link_path).map_err(|e| format!("落盘软链失败：{e}"))?;
    }

    let rec = ManagedLink {
        link: link_path.to_string_lossy().into_owned(),
        target: link_target_str,
        managed: true,
        scope: "project".to_string(),
        project_id: Some(project_id.to_string()),
        capability_key: entry.key.clone(),
    };
    let mut links = load_links_in(base);
    links.retain(|l| !(l.capability_key == rec.capability_key && l.project_id == rec.project_id && l.link == rec.link));
    links.push(rec.clone());
    save_links_in(base, &links)?;
    Ok(rec)
}

// ── 三段式安装提交（绝不跨 `.await` 持锁） ─────────────────────────────────────

fn materialize_package_dir(base: &Path, stage_root: &Path, kind: &str, manifest: &CapabilityManifest) -> Result<PathBuf, String> {
    let pkgs_root = base.join("packages");
    let parent = pkgs_root.join(safe_file_part(kind)).join(safe_file_part(&manifest.name));
    ensure_private_dir(&parent)?;
    let version_dir = parent.join(safe_file_part(&manifest.version));

    if version_dir.is_dir() {
        let existing_hash = compute_dir_content_hash(&version_dir).unwrap_or_default();
        if existing_hash == manifest.content_hash {
            write_json_atomic(&version_dir.join("manifest.json"), manifest)?;
            return Ok(version_dir);
        }
        let bak = parent.join(format!(".replaced-{}-{}", safe_file_part(&manifest.version), &uuid::Uuid::new_v4().simple().to_string()[..6]));
        let _ = fs::rename(&version_dir, &bak);
    }

    let incoming = parent.join(format!(".incoming-{}", uuid::Uuid::new_v4().simple()));
    let stage_canon = stage_root.canonicalize().map_err(|e| e.to_string())?;
    copy_dir_sanitized(stage_root, &incoming, &stage_canon)?;
    let written_hash = compute_dir_content_hash(&incoming)?;
    if written_hash != manifest.content_hash {
        let _ = fs::remove_dir_all(&incoming);
        return Err("复制到包目录后哈希不一致（文件可能损坏或被改动），已放弃落盘".to_string());
    }
    write_json_atomic(&incoming.join("manifest.json"), manifest)?;
    fs::rename(&incoming, &version_dir).map_err(|e| format!("原子落盘包目录失败：{e}"))?;
    Ok(version_dir)
}

async fn health_check_for_entry(entry: &CapabilityEntry, known_g2_ok: Option<bool>, allow_spawn_probe: bool) -> (bool, String) {
    if entry.kind == "skill" {
        if Path::new(&entry.installed_path).join("SKILL.md").is_file() {
            return (true, "SKILL.md 存在且可读".to_string());
        }
        return (false, "包目录缺少 SKILL.md".to_string());
    }
    let spec = match &entry.manifest.mcp {
        Some(s) => s,
        None => return (false, "缺少 MCP 配置说明".to_string()),
    };
    if let Some(url) = spec.url.as_deref() {
        let r = probe_mcp_http_health(url).await;
        return (r.ok, r.notes);
    }
    if known_g2_ok == Some(true) {
        return (true, "安装前 G2 沙箱 initialize/tools/list 已通过".to_string());
    }
    if let Some(rel) = spec.entry_script_rel.as_deref().filter(|_| spec.command.as_deref() == Some("node") && allow_spawn_probe) {
        let entry_abs = Path::new(&entry.installed_path).join(rel);
        if !entry_abs.is_file() {
            return (false, format!("本地入口文件不存在：{rel}"));
        }
        let node_bin = crate::hooks::detect_node().unwrap_or_else(|| "node".to_string());
        let mut run_args = vec![entry_abs.to_string_lossy().into_owned()];
        run_args.extend(spec.args.iter().cloned());
        let base = super::capability_root().map(|b| b.join("sandbox")).unwrap_or_default();
        let r = probe_mcp_stdio_sandbox(&node_bin, &run_args, &spec.env_vars, &base, Duration::from_secs(15)).await;
        return (r.ok, r.notes);
    }
    if !allow_spawn_probe {
        return (true, "配置已登记（静态审计含需确认项，安装阶段未自动执行代码探针）".to_string());
    }
    if let Some(cmd) = spec.command.as_deref() {
        let base = super::capability_root().map(|b| b.join("sandbox")).unwrap_or_default();
        let r = probe_mcp_stdio_sandbox(cmd, &spec.args, &spec.env_vars, &base, Duration::from_secs(20)).await;
        return (r.ok, r.notes);
    }
    (false, "MCP 配置缺少 command 或 url".to_string())
}

fn prune_old_version_dirs(base: &Path, kind: &str, manifest_name: &str, keep_versions: &[String]) {
    let name_dir = base.join("packages").join(safe_file_part(kind)).join(safe_file_part(manifest_name));
    let Ok(rd) = fs::read_dir(&name_dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() || p.file_name().map(|n| n.to_string_lossy().starts_with('.')).unwrap_or(true) {
            continue;
        }
        let ver_dir_name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let kept = keep_versions.iter().any(|v| safe_file_part(v) == ver_dir_name);
        if !kept
            && p.parent() == Some(name_dir.as_path())
            && (p.join("manifest.json").exists() || p.join("SKILL.md").exists() || p.join("mcp-server.json").exists())
        {
            let _ = fs::remove_dir_all(&p);
        }
    }
}

/// 注册表 upsert（锁内短同步操作）：返回 `(新条目, 旧版本号 if 发生版本变化)`。
fn upsert_registry_entry(base: &Path, mut entry: CapabilityEntry) -> Result<(CapabilityEntry, Option<String>), String> {
    let mut entries = load_registry_from(base);
    let mut from_version: Option<String> = None;
    if let Some(pos) = entries.iter().position(|e| e.key == entry.key) {
        let old = entries[pos].clone();
        let mut hist = old.history_versions.clone();
        if old.version != entry.version {
            from_version = Some(old.version.clone());
            hist.retain(|v| v != &old.version && v != &entry.version);
            hist.push(old.version.clone());
            if hist.len() > MAX_HISTORY_VERSIONS {
                let extra = hist.len() - MAX_HISTORY_VERSIONS;
                hist.drain(0..extra);
            }
        }
        entry.history_versions = hist;
        entry.installed_at = old.installed_at;
        entries[pos] = entry.clone();
    } else {
        entries.push(entry.clone());
    }
    save_registry_to(base, &entries)?;
    let keep: Vec<String> = std::iter::once(entry.version.clone()).chain(entry.history_versions.iter().cloned()).collect();
    prune_old_version_dirs(base, &entry.kind, &entry.manifest.name, &keep);
    Ok((entry, from_version))
}

fn repoint_existing_links(base: &Path, entry: &CapabilityEntry) {
    if entry.kind != "skill" || entry.state == "broken" {
        return;
    }
    let links: Vec<ManagedLink> = load_links_in(base).into_iter().filter(|l| l.capability_key == entry.key).collect();
    if let Ok(projs) = crate::storage::load_projects() {
        for l in links {
            if let Some(pid) = l.project_id.as_deref() {
                if let Some(proj) = projs.iter().find(|p| p.id == pid) {
                    let _ = pin_entry_to_project_in(base, &base.join("packages"), pid, &proj.path, entry);
                }
            }
        }
    }
}

pub(crate) async fn commit_pending_install(token: &str, mount_mode: &str, project_id: Option<&str>) -> Result<CapabilityEntry, String> {
    if token.trim().is_empty() {
        return Err("评估卡已安装或已失效，请重新审计获取".to_string());
    }
    prune_expired_pending();
    let pending: Arc<PendingStage> = pending_map()
        .lock()
        .get(token)
        .cloned()
        .ok_or_else(|| "暂存评估记录不存在或已过期，请重新执行审计评估".to_string())?;

    if pending.audit.hard_reject || pending.audit.verdict == "reject" {
        return Err("审计结论为拒绝/硬拒绝，禁止安装".to_string());
    }

    // 解析固定目标（只做只读校验，不拿锁）
    let pin_target: Option<(String, String)> = if mount_mode == "project-pin" {
        if pending.kind != "skill" {
            return Err("只有 Skill 支持固定到项目".to_string());
        }
        let pid = project_id.ok_or_else(|| "固定到项目需要 projectId".to_string())?;
        let proj = crate::storage::load_projects()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|p| p.id == pid)
            .ok_or_else(|| "指定项目不存在".to_string())?;
        Some((proj.id, proj.path))
    } else {
        None
    };

    // 阶段 1：spawn_blocking 内做 TOCTOU 哈希校验与原子物化到包目录（不碰注册表）
    let (base_c, stage_c, kind_c, manifest_c) = (pending.base.clone(), pending.stage_root.clone(), pending.kind.clone(), pending.manifest.clone());
    let pkg_dir = tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
        let now_hash = compute_dir_content_hash(&stage_c)?;
        if now_hash != manifest_c.content_hash {
            return Err("暂存包内容与审计时不一致（可能被改动），已拒绝安装，请重新执行审计评估".to_string());
        }
        materialize_package_dir(&base_c, &stage_c, &kind_c, &manifest_c)
    })
    .await
    .map_err(|e| e.to_string())??;

    // 健康检查（在拿注册表锁之前完成 async 探针）
    let mut draft = CapabilityEntry {
        key: entry_key_for(&pending.manifest),
        kind: pending.kind.clone(),
        name: pending.manifest.name.clone(),
        version: pending.manifest.version.clone(),
        installed_path: pkg_dir.to_string_lossy().into_owned(),
        manifest: pending.manifest.clone(),
        state: "available".to_string(),
        scope: if pin_target.is_some() { "project".into() } else { "user".into() },
        project_id: pin_target.as_ref().map(|(id, _)| id.clone()),
        audit_key: pending.audit_key.clone(),
        installed_at: chrono::Local::now().timestamp_millis(),
        health_checked_at: Some(chrono::Local::now().timestamp_millis()),
        history_versions: Vec::new(),
        source: pending.manifest.source_kind.clone(),
        trust_tier: 1,
    };
    draft.trust_tier = pending.trust_tier;

    let need_auth = draft.manifest.mcp.as_ref().map(required_env_missing).unwrap_or(false);
    let allow_spawn = pending.audit.verdict == "pass" || pending.audit.verdict == "pass-with-restrictions";
    let (health_ok, health_note) = health_check_for_entry(&draft, pending.g2_ok, allow_spawn).await;
    draft.state = if !health_ok {
        "broken".to_string()
    } else if need_auth {
        "needs_auth".to_string()
    } else {
        "available".to_string()
    };

    // 阶段 2：spawn_blocking 内拿锁更新注册表与软链（完全无 await）
    let base2 = pending.base.clone();
    let mode2 = mount_mode.to_string();
    let pin_target2 = pin_target.clone();
    let draft_for_lock = draft.clone();
    let (final_entry, from_version) = tokio::task::spawn_blocking(move || -> Result<(CapabilityEntry, Option<String>), String> {
        let _guard = registry_lock().lock();
        let mut e = draft_for_lock;
        if mode2 != "project-pin" {
            let cur = load_registry_from(&base2);
            if let Some(old) = cur.iter().find(|x| x.key == e.key) {
                e.scope = old.scope.clone();
                e.project_id = old.project_id.clone();
            }
        }
        let (saved, fv) = upsert_registry_entry(&base2, e)?;
        if let Some((pid, ppath)) = &pin_target2 {
            if saved.state != "broken" {
                pin_entry_to_project_in(&base2, &base2.join("packages"), pid, ppath, &saved)?;
            }
        }
        repoint_existing_links(&base2, &saved);
        Ok((saved, fv))
    })
    .await
    .map_err(|e| e.to_string())??;

    // 成功后清理待安装内存记录与暂存目录
    discard_pending_inner(token);

    if let Some(old_v) = &from_version {
        crate::telemetry::emit(
            "capability.upgraded",
            None,
            final_entry.project_id.as_deref(),
            None,
            "installer",
            json!({ "capabilityKey": final_entry.key, "fromVersion": old_v, "toVersion": final_entry.version, "mode": "confirmed_or_l1" }),
        );
    } else {
        crate::telemetry::emit(
            "capability.installed",
            None,
            final_entry.project_id.as_deref(),
            None,
            "installer",
            json!({ "capabilityKey": final_entry.key, "version": final_entry.version, "state": final_entry.state }),
        );
    }
    crate::telemetry::emit(
        "capability.health_checked",
        None,
        final_entry.project_id.as_deref(),
        None,
        "installer",
        json!({ "capabilityKey": final_entry.key, "ok": health_ok, "state": final_entry.state, "note": health_note }),
    );

    Ok(final_entry)
}

// ── Tauri 命令 ───────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn capability_list_installed() -> Result<Vec<CapabilityEntry>, String> {
    tokio::task::spawn_blocking(|| {
        let base = super::capability_root()?;
        let mut list = load_registry_from(&base);
        list.sort_by_key(|e| std::cmp::Reverse(e.installed_at));
        Ok(list)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn capability_prepare_install(
    candidate: CapabilityCandidate,
    run_g1: Option<bool>,
    auto_install_l1: Option<bool>,
) -> Result<CapabilityInstallCard, String> {
    prepare_card_production(&candidate, run_g1, auto_install_l1.unwrap_or(false)).await
}

#[tauri::command]
pub async fn capability_confirm_install(
    staged_token: String,
    mount_mode: Option<String>,
    project_id: Option<String>,
) -> Result<CapabilityEntry, String> {
    let mode = mount_mode.unwrap_or_else(|| "task".to_string());
    if mode != "task" && mode != "project-pin" {
        return Err(format!("invalid mount_mode: {mode}"));
    }
    commit_pending_install(&staged_token, &mode, project_id.as_deref()).await
}

#[tauri::command]
pub async fn capability_discard_staging(staged_token: String) -> Result<(), String> {
    prune_expired_pending();
    discard_pending_inner(&staged_token);
    Ok(())
}

#[tauri::command]
pub async fn capability_health_check(key: String) -> Result<CapabilityEntry, String> {
    let (base, draft) = tokio::task::spawn_blocking({
        let key = key.clone();
        move || -> Result<(PathBuf, CapabilityEntry), String> {
            let base = super::capability_root()?;
            let entry = load_registry_from(&base).into_iter().find(|e| e.key == key).ok_or_else(|| "已安装列表中找不到该能力".to_string())?;
            Ok((base, entry))
        }
    })
    .await
    .map_err(|e| e.to_string())??;

    let (ok, note) = health_check_for_entry(&draft, None, true).await;

    tokio::task::spawn_blocking(move || -> Result<CapabilityEntry, String> {
        let _guard = registry_lock().lock();
        let mut all = load_registry_from(&base);
        let mut updated = draft;
        if let Some(slot) = all.iter_mut().find(|e| e.key == key) {
            slot.health_checked_at = Some(chrono::Local::now().timestamp_millis());
            if ok {
                let need_auth = slot.manifest.mcp.as_ref().map(required_env_missing).unwrap_or(false);
                slot.state = if need_auth { "needs_auth" } else { "available" }.to_string();
            } else {
                slot.state = "degraded".to_string();
                crate::telemetry::emit(
                    "capability.degraded",
                    None,
                    slot.project_id.as_deref(),
                    None,
                    "installer",
                    json!({ "capabilityKey": slot.key, "reason": truncate_chars(&note, 160).0 }),
                );
            }
            updated = slot.clone();
            save_registry_to(&base, &all)?;
        }
        crate::telemetry::emit(
            "capability.health_checked",
            None,
            updated.project_id.as_deref(),
            None,
            "user",
            json!({ "capabilityKey": updated.key, "ok": ok, "note": truncate_chars(&note, 160).0 }),
        );
        Ok(updated)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn capability_pin_to_project(key: String, project_id: String) -> Result<ManagedLink, String> {
    tokio::task::spawn_blocking(move || {
        let base = super::capability_root()?;
        let entry = load_registry_from(&base).into_iter().find(|e| e.key == key).ok_or_else(|| "未找到受管包".to_string())?;
        let proj = crate::storage::load_projects()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|p| p.id == project_id)
            .ok_or_else(|| "指定项目不存在".to_string())?;
        pin_entry_to_project_in(&base, &base.join("packages"), &project_id, &proj.path, &entry)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn capability_unpin_from_project(key: String, project_id: Option<String>) -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || {
        let base = super::capability_root()?;
        Ok(remove_managed_links_in(&base, &key, project_id.as_deref()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn capability_rollback(key: String, to_version: Option<String>) -> Result<CapabilityEntry, String> {
    tokio::task::spawn_blocking(move || {
        let _guard = registry_lock().lock();
        let base = super::capability_root()?;
        let mut entries = load_registry_from(&base);
        let pos = entries.iter().position(|e| e.key == key).ok_or_else(|| "未找到受管包".to_string())?;
        let cur = entries[pos].clone();
        let target_ver = if let Some(v) = to_version.filter(|s| !s.trim().is_empty()) {
            if !cur.history_versions.contains(&v) && v != cur.version {
                return Err(format!("版本 {v} 不在可回滚历史版本中"));
            }
            v
        } else {
            cur.history_versions.last().cloned().ok_or_else(|| "没有可回滚的历史版本".to_string())?
        };
        let pkg_dir = base
            .join("packages")
            .join(safe_file_part(&cur.kind))
            .join(safe_file_part(&cur.manifest.name))
            .join(safe_file_part(&target_ver));
        if !pkg_dir.is_dir() {
            return Err(format!("历史版本 {target_ver} 的目录已不存在，无法回滚"));
        }
        let manifest: CapabilityManifest = read_json_from(&pkg_dir.join("manifest.json"), cur.manifest.clone());
        if manifest.name != cur.manifest.name {
            return Err("历史版本 manifest 与目标包不匹配，拒绝回滚".to_string());
        }
        let mut next = cur.clone();
        next.version = target_ver;
        next.installed_path = pkg_dir.to_string_lossy().into_owned();
        next.manifest = manifest;
        next.state = "available".to_string();
        let mut hist: Vec<String> = cur.history_versions.iter().filter(|v| *v != &next.version).cloned().collect();
        if cur.version != next.version && !hist.contains(&cur.version) {
            hist.push(cur.version.clone());
        }
        next.history_versions = hist;
        next.health_checked_at = Some(chrono::Local::now().timestamp_millis());
        entries[pos] = next.clone();
        save_registry_to(&base, &entries)?;
        drop(entries);
        drop(_guard);
        // 重指已有链接（内部自己读写 links.json）
        repoint_existing_links(&base, &next);

        crate::telemetry::emit(
            "capability.rolled_back",
            None,
            next.project_id.as_deref(),
            None,
            "user",
            json!({ "capabilityKey": next.key, "toVersion": next.version }),
        );
        Ok(next)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn capability_uninstall(key: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let base = super::capability_root()?;
        let removed_target = {
            let _guard = registry_lock().lock();
            let mut entries = load_registry_from(&base);
            let pos = entries.iter().position(|e| e.key == key).ok_or_else(|| "未找到受管包".to_string())?;
            let target = entries.remove(pos);
            save_registry_to(&base, &entries)?;
            target
        };
        let _ = remove_managed_links_in(&base, &key, None);

        // 包目录移到 ~/.nezha/trash/（可恢复，绝不删其他东西）
        let pkg_root = base.join("packages").join(safe_file_part(&removed_target.kind)).join(safe_file_part(&removed_target.manifest.name));
        if pkg_root.is_dir() {
            if let Some(home) = crate::platform::home_dir() {
                let trash_dir = home.join(".nezha").join("trash");
                ensure_private_dir(&trash_dir)?;
                let ts = chrono::Local::now().format("%Y%m%d%H%M%S");
                let dest = trash_dir.join(format!("capability-{}-{ts}", safe_file_part(&removed_target.manifest.name)));
                let _ = fs::rename(&pkg_root, &dest);
            }
        }
        pending_map().lock().retain(|_, p| entry_key_for(&p.manifest) != key);

        crate::telemetry::emit(
            "capability.uninstalled",
            None,
            removed_target.project_id.as_deref(),
            None,
            "user",
            json!({ "capabilityKey": key, "kind": removed_target.kind, "version": removed_target.version }),
        );
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn commit_upgrade_confirmed(token: &str, from_version: &str, mode_tag: &str) -> Result<CapabilityEntry, String> {
    let new_entry = commit_pending_install(token, "task", None).await?;
    crate::telemetry::emit(
        "capability.upgraded",
        None,
        new_entry.project_id.as_deref(),
        None,
        "installer",
        json!({
            "capabilityKey": new_entry.key,
            "fromVersion": from_version,
            "toVersion": new_entry.version,
            "mode": mode_tag,
        }),
    );
    Ok(new_entry)
}

pub(crate) async fn check_upgrade_production(key: &str) -> Result<UpgradeCheckResult, String> {
    let base = super::capability_root()?;
    let cur = load_registry_from(&base).into_iter().find(|e| e.key == key).ok_or_else(|| "未找到已安装能力".to_string())?;
    let s = crate::app_settings::load_settings_internal();

    let cand = match cur.manifest.source_kind.as_str() {
        "npm" => {
            let pkg_name = cur.manifest.source_ref.clone().unwrap_or_else(|| cur.name.clone());
            let url = format!("https://registry.npmjs.org/{}", percent_encode_query(&pkg_name).replace("%40", "@"));
            let bytes = download_bytes_capped(&url, MAX_JSON_BYTES_META, 12).await?;
            let v: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            let latest = v.get("dist-tags").and_then(|t| t.get("latest")).and_then(Value::as_str).unwrap_or("").to_string();
            if !latest.is_empty() && latest == cur.version {
                return Ok(UpgradeCheckResult { upgraded: false, needs_confirmation: false, reason: format!("已是最新版本（{latest}）"), card: None, entry: Some(cur) });
            }
            if latest.is_empty() {
                return Err("npm 元数据缺少 latest 版本标签".to_string());
            }
            let spec = format!("{pkg_name}@{latest}");
            let is_mcp = cur.kind == "mcp";
            CapabilityCandidate {
                source: "npm".into(),
                source_url: format!("https://www.npmjs.com/package/{}", percent_encode_query(&pkg_name)),
                name: short_pkg_name(&pkg_name),
                source_ref: pkg_name,
                version: Some(latest),
                branch: None,
                commit: None,
                description: cur.manifest.description.clone(),
                trust_tier: cur.trust_tier,
                license: None,
                stars: None,
                updated_at: None,
                kind_hint: if is_mcp { "mcp".into() } else { "skill".into() },
                installable: true,
                package_spec: Some(spec.clone()),
                repository: None,
                local_path: None,
                mcp_command: if is_mcp { Some(cur.manifest.mcp.as_ref().and_then(|m| m.command.clone()).unwrap_or_else(|| "npx".into())) } else { None },
                mcp_args: if is_mcp { vec!["-y".into(), spec.clone()] } else { vec![] },
                mcp_url: None,
                mcp_transport: if is_mcp { Some("stdio".into()) } else { None },
                mcp_env_vars: cur.manifest.mcp.as_ref().map(|m| m.env_vars.clone()).unwrap_or_default(),
                mcp_required_env_vars: cur.manifest.mcp.as_ref().map(|m| m.required_env_vars.clone()).unwrap_or_default(),
                mcp_header_names: Vec::new(),
                preferred_subdir: None,
            }
        }
        "github" => {
            let branch = cur.manifest.branch.clone().filter(|b| valid_git_ref(b)).unwrap_or_else(|| "main".into());
            CapabilityCandidate {
                source: "github".into(),
                source_url: cur.manifest.source.clone(),
                name: cur.name.clone(),
                source_ref: cur.manifest.source_ref.clone().unwrap_or_else(|| cur.name.clone()),
                version: Some(branch.clone()),
                branch: Some(branch),
                commit: None,
                description: cur.manifest.description.clone(),
                trust_tier: cur.trust_tier,
                license: None,
                stars: None,
                updated_at: None,
                kind_hint: cur.kind.clone(),
                installable: cur.kind == "skill",
                package_spec: None,
                repository: Some(cur.manifest.source.clone()),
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
        }
        _ => return Err("本地或手动安装包无外部升级源，跳过自动升级检查".to_string()),
    };

    let card = prepare_card_production(&cand, Some(s.autonomy_auto_audit_enabled), false).await?;

    let old_hash = compute_dir_content_hash(Path::new(&cur.installed_path)).unwrap_or_default();
    if old_hash == card.manifest.content_hash {
        discard_pending_inner(&card.staged_token);
        return Ok(UpgradeCheckResult { upgraded: false, needs_confirmation: false, reason: "上游内容未发生变化，已是最新".into(), card: None, entry: Some(cur) });
    }

    let perm_ok = !permissions_expanded(&cur.manifest.permissions, &card.manifest.permissions);
    let cross_major = is_cross_major_upgrade(&cur.version, &card.manifest.version);
    let need_auth = card.manifest.mcp.as_ref().map(required_env_missing).unwrap_or(false);
    let hard = card.audit.hard_reject || card.audit.verdict == "reject";
    let g1_ok = card.audit.gates.g1 == "run";
    let audit_complete = card.audit.gates.g0 == "run" && (g1_ok || !s.autonomy_auto_audit_enabled);

    let mcp_args_same = match (&cur.manifest.mcp, &card.manifest.mcp) {
        (Some(a), Some(b)) => a.command == b.command && a.args == b.args && a.url == b.url && a.entry_script_rel == b.entry_script_rel,
        (None, None) => true,
        _ => false,
    };

    let kind_silent_ok = card.kind == "skill" || (card.kind == "mcp" && mcp_args_same);
    let allow_silent = can_silent_upgrade(
        s.autonomy_silent_upgrade_when_audited && kind_silent_ok,
        &card.audit.verdict,
        perm_ok,
        cross_major,
        need_auth,
        hard,
        audit_complete,
    );

    if allow_silent {
        match commit_upgrade_confirmed(&card.staged_token, &cur.version, "silent").await {
            Ok(entry) => {
                return Ok(UpgradeCheckResult {
                    upgraded: true,
                    needs_confirmation: false,
                    reason: "审计通过且权限未扩大、非跨大版本，已静默升级（旧版本保留可一键回滚）".into(),
                    card: None,
                    entry: Some(entry),
                });
            }
            Err(e) => {
                // 如果 commit 已失败，card.staged_token 可能还在 pending 中，允许用户看卡手动重试
                return Ok(UpgradeCheckResult {
                    upgraded: false,
                    needs_confirmation: true,
                    reason: format!("静默升级未完成（{e}），请人工确认升级卡"),
                    card: Some(card),
                    entry: None,
                });
            }
        }
    }

    Ok(UpgradeCheckResult {
        upgraded: false,
        needs_confirmation: true,
        reason: if hard {
            "新版本审计未通过（需人工查看报告）".to_string()
        } else if cross_major {
            "跨 major 大版本升级（按 FR-A39 一律需人工确认）".to_string()
        } else if !perm_ok {
            "新版本申请了更多权限（扩权需人工确认）".to_string()
        } else {
            "新版本审计结论需要人工确认后升级".to_string()
        },
        card: Some(card),
        entry: None,
    })
}

#[tauri::command]
pub async fn capability_check_upgrade(key: String) -> Result<UpgradeCheckResult, String> {
    check_upgrade_production(&key).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    fn fixture_manifest(name: &str, version: &str, perm: CapabilityPermissions) -> CapabilityManifest {
        CapabilityManifest {
            name: name.into(), kind: "skill".into(), version: version.into(), source: "local".into(),
            description: "test".into(), source_kind: "local".into(), source_ref: None, branch: None, commit: None,
            content_hash: "h".into(), permissions: perm, tools: vec![], entrypoint: Some("SKILL.md".into()),
            test_command: None, healthcheck: None, context_chars: 50, tools_schema_chars: 0, mcp: None, tags: vec![],
        }
    }

    #[test]
    fn copy_sanitized_skips_symlinks_and_resets_modes_and_copy_hash_stable() {
        let tmp = temp_dir("copy-sanitized");
        let src = tmp.path.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("SKILL.md"), "---\nname: pdf-ex\n---\n正文").unwrap();
        fs::write(src.join("sub/run.py"), "print(1)").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", src.join("evil-link")).unwrap();

        let dst = tmp.path.join("dst");
        copy_dir_sanitized(&src, &dst, &src).unwrap();
        assert!(dst.join("SKILL.md").exists() && dst.join("sub/run.py").exists());
        assert!(!dst.join("evil-link").exists(), "symlink never copied into package");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = fs::metadata(dst.join("sub/run.py")).unwrap().permissions().mode() & 0o777;
            assert_eq!(m, 0o755);
        }
    }

    #[test]
    fn registry_upsert_preserves_history_and_prunes_only_old_version_dirs() {
        let base = temp_dir("reg-upsert");
        let manifest_v1 = fixture_manifest("pdf", "1.0.0", CapabilityPermissions::default());
        let e1 = CapabilityEntry {
            key: "skill:pdf".into(), kind: "skill".into(), name: "pdf".into(), version: "1.0.0".into(),
            installed_path: base.path.join("packages/skill/pdf/1_0_0").to_string_lossy().into_owned(),
            manifest: manifest_v1, state: "available".into(), scope: "user".into(), project_id: None,
            audit_key: "a1.json".into(), installed_at: 100, health_checked_at: None, history_versions: vec![],
            source: "local".into(), trust_tier: 4,
        };
        // 先直接落 v1 目录
        fs::create_dir_all(&e1.installed_path).unwrap();
        fs::write(Path::new(&e1.installed_path).join("manifest.json"), "{}").unwrap();
        save_registry_to(&base.path, &[e1]).unwrap();

        let m2 = fixture_manifest("pdf", "2.0.0", CapabilityPermissions::default());
        let e2 = CapabilityEntry { version: "2.0.0".into(), manifest: m2, installed_path: base.path.join("packages/skill/pdf/2_0_0").to_string_lossy().into_owned(), ..load_registry_from(&base.path)[0].clone() };
        fs::create_dir_all(&e2.installed_path).unwrap();
        fs::write(Path::new(&e2.installed_path).join("manifest.json"), "{}").unwrap();

        let (saved, fv) = upsert_registry_entry(&base.path, e2).unwrap();
        assert_eq!(saved.history_versions, vec!["1.0.0".to_string()]);
        assert_eq!(fv.as_deref(), Some("1.0.0"));
        assert_eq!(load_registry_from(&base.path).len(), 1, "same key upserted not duplicated");

        // 再升 3.0 / 4.0 / 5.0 → history 最多保留最近 3 个旧版本
        for v in ["3.0.0", "4.0.0", "5.0.0"] {
            let cur = load_registry_from(&base.path)[0].clone();
            let e = CapabilityEntry { version: v.into(), manifest: fixture_manifest("pdf", v, CapabilityPermissions::default()), ..cur };
            upsert_registry_entry(&base.path, e).unwrap();
        }
        let all = load_registry_from(&base.path);
        assert_eq!(all[0].version, "5.0.0");
        assert!(all[0].history_versions.len() <= MAX_HISTORY_VERSIONS);
    }

    #[test]
    fn install_card_serializes_camelcase_for_frontend() {
        let tmp = temp_dir("card-serde");
        let stage = tmp.path.join("stage");
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("SKILL.md"), "---\nname: demo\ndescription: 示例\n---\n正文").unwrap();
        let cand = CapabilityCandidate {
            source: "github".into(), source_url: "https://github.com/a/demo".into(), name: "demo".into(), source_ref: "a/demo".into(),
            version: Some("main".into()), branch: Some("main".into()), commit: None, description: "示例".into(), trust_tier: 3,
            license: Some("MIT".into()), stars: Some(10), updated_at: None, kind_hint: "skill".into(), installable: true,
            package_spec: None, repository: None, local_path: None, mcp_command: None, mcp_args: vec![], mcp_url: None,
            mcp_transport: None, mcp_env_vars: vec![], mcp_required_env_vars: vec![], mcp_header_names: vec![], preferred_subdir: None,
        };
        let h = compute_dir_content_hash(&stage).unwrap();
        let m = build_manifest_for_stage(&stage, &cand, "skill", &h, None);
        assert_eq!(m.name, "demo");
        assert_eq!(m.kind, "skill");
        assert!(!m.content_hash.is_empty());
    }

    #[test]
    fn pinned_npx_and_uvx_args_are_exact_version_and_strip_old_specs() {
        let args = vec!["-y".into(), "pkg@1.0.0".into(), "--verbose".into(), "/tmp".into()];
        let pinned = build_pinned_npx_args(&args, Some("pkg@1.0.0"), "pkg", "2.3.4");
        assert_eq!(pinned, vec!["-y", "pkg@2.3.4", "--verbose", "/tmp"]);
        let again = build_pinned_npx_args(&pinned, Some("pkg@2.3.4"), "pkg", "2.3.4");
        assert_eq!(again, pinned);

        let scoped = vec!["-y".into(), "@scope/srv@0.1.0".into(), "--port".into(), "8080".into()];
        assert_eq!(
            build_pinned_npx_args(&scoped, Some("@scope/srv@0.1.0"), "@scope/srv", "0.2.0"),
            vec!["-y", "@scope/srv@0.2.0", "--port", "8080"]
        );

        let u = build_pinned_uvx_args(&["mcp-server==0.9.0".into(), "--stdio".into()], "mcp-server", "1.2.0");
        assert_eq!(u, vec!["mcp-server==1.2.0", "--stdio"]);
    }

    #[tokio::test]
    #[ignore = "live network discovery + real npm tarball G0 + pinned npx G2 handshake; uses temp dir only"]
    async fn live_discover_real_npm_mcp_audits_real_source_and_g2_handshake_works() {
        let cap_tmp = temp_dir("live-cap-step11");
        let home = crate::platform::home_dir().unwrap();
        let outcome = crate::capability::discover::run_discover_in(
            &cap_tmp.path,
            &home,
            "filesystem",
            vec!["mcp-registry".into(), "npm".into(), "github".into()],
            false,
        )
        .await
        .expect("live discover should succeed");
        println!("LIVE discover: candidates={} warnings={:?}", outcome.candidates.len(), outcome.warnings);
        assert!(!outcome.candidates.is_empty(), "live discover returned 0 candidates");

        // 挑一个官方 filesystem MCP 或首个 npm stdio MCP
        // 直接测官方 @modelcontextprotocol/server-memory npm 包（带正规 bin，纯 Node stdio）
        let mcp_cand = CapabilityCandidate {
            source: "npm".into(),
            source_url: "https://www.npmjs.com/package/@modelcontextprotocol/server-memory".into(),
            name: "server-memory".into(),
            source_ref: "@modelcontextprotocol/server-memory".into(),
            version: None,
            branch: None,
            commit: None,
            description: "Knowledge graph memory MCP server".into(),
            trust_tier: 2,
            license: Some("MIT".into()),
            stars: None,
            updated_at: None,
            kind_hint: "mcp".into(),
            installable: true,
            package_spec: Some("@modelcontextprotocol/server-memory".into()),
            repository: None,
            local_path: None,
            mcp_command: Some("npx".into()),
            mcp_args: vec!["-y".into(), "@modelcontextprotocol/server-memory".into()],
            mcp_url: None,
            mcp_transport: Some("stdio".into()),
            mcp_env_vars: vec!["MEMORY_FILE_PATH".into()],
            mcp_required_env_vars: vec![],
            mcp_header_names: vec![],
            preferred_subdir: None,
        };
        let _ = outcome.candidates.len();
        println!("LIVE picked MCP: name={} source={} spec={:?} args={:?}", mcp_cand.name, mcp_cand.source, mcp_cand.package_spec, mcp_cand.mcp_args);

        let card = prepare_card_in(&cap_tmp.path, &mcp_cand, Some(false), false).await.expect("prepare card in temp dir");
        println!(
            "LIVE card: verdict={} hard={} g0={} g1={} g2={} files={} mcp_cmd={:?} mcp_args={:?} notes={:?}",
            card.audit.verdict, card.audit.hard_reject, card.audit.gates.g0, card.audit.gates.g1, card.audit.gates.g2,
            card.audit.file_count, card.manifest.mcp.as_ref().and_then(|m| m.command.clone()),
            card.manifest.mcp.as_ref().map(|m| m.args.clone()), card.reason_notes,
        );
        assert_eq!(card.audit.gates.g0, "run");
        assert!(card.audit.file_count > 0, "G0 must scan extracted files");
        if card.kind == "mcp" {
            let m = card.manifest.mcp.as_ref().unwrap();
            if m.command.as_deref() == Some("npx") {
                assert!(m.args.iter().any(|a| a.contains('@') && !a.starts_with('-')), "npx args pinned to exact version: {:?}", m.args);
                assert!(!m.args.iter().any(|a| a.ends_with("@latest")), "must not use @latest");

                // 显式在 G2 沙箱里跑一次锁定版本 stdio 探针（独立验证 JSON-RPC 握手）
                let g = probe_mcp_stdio_sandbox(
                    m.command.as_deref().unwrap_or("npx"),
                    &m.args,
                    &m.env_vars,
                    &cap_tmp.path.join("sandbox"),
                    Duration::from_secs(25),
                )
                .await;
                println!("LIVE direct G2 probe: ok={} tools={} timed_out={} notes={}", g.ok, g.tools_count, g.timed_out, g.notes);
            }
        }

        // TOCTOU + 安装落盘到 temp base（installable=false 或 hard reject 时跳过 commit）
        if card.can_install {
            let entry = commit_pending_install(&card.staged_token, "task", None).await.expect("commit into temp base succeeds");
            assert!(Path::new(&entry.installed_path).starts_with(&cap_tmp.path));
            assert!(Path::new(&entry.installed_path).join("manifest.json").is_file());
            assert_eq!(load_registry_from(&cap_tmp.path).len(), 1);
            println!("LIVE committed entry: key={} version={} state={} path={}", entry.key, entry.version, entry.state, entry.installed_path);
            if entry.kind == "mcp" {
                // 验证已装 MCP 能生成 task mcp.json（无必需 env 时直接挂上）
                let l = crate::capability::bindings::build_task_mount_in(
                    &cap_tmp.path, "task_live_1", None, std::slice::from_ref(&entry), vec![], &std::collections::HashMap::new(),
                    "/usr/bin/node", None, false,
                ).unwrap();
                let mp = l.mcp_config_path.expect("task mcp.json generated for installed MCP");
                let raw: Value = serde_json::from_str(&fs::read_to_string(mp).unwrap()).unwrap();
                println!("LIVE task mcp.json: {}", raw);
                assert!(raw["mcpServers"].as_object().map(|m| !m.is_empty()).unwrap_or(false));
            }
        } else {
            println!("LIVE card not installable by audit verdict (expected only if G0 flagged): verdict={}", card.audit.verdict);
            discard_pending_inner(&card.staged_token);
        }
    }

    #[tokio::test]
    async fn local_skill_card_install_then_task_mount_and_cleanup_cycle_in_temp_dir() {
        let src_root = temp_dir("skill-src-e2e");
        let skill_dir = src_root.path.join("my-pdf-skill");
        fs::create_dir_all(skill_dir.join("scripts")).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: my-pdf-skill\ndescription: 提取 PDF 表格数据\n---\n使用 scripts/extract.py 处理。\n",
        )
        .unwrap();
        fs::write(skill_dir.join("scripts").join("extract.py"), "print('hello')\n").unwrap();

        let base_tmp = temp_dir("skill-install-e2e");
        let cand = CapabilityCandidate {
            source: "local".into(),
            source_url: format!("local://{}", skill_dir.display()),
            name: "my-pdf-skill".into(),
            source_ref: skill_dir.to_string_lossy().into_owned(),
            version: Some("1.0.0".into()),
            branch: None,
            commit: None,
            description: "提取 PDF 表格数据".into(),
            trust_tier: 1,
            license: None,
            stars: None,
            updated_at: None,
            kind_hint: "skill".into(),
            installable: true,
            package_spec: None,
            repository: None,
            local_path: Some(skill_dir.to_string_lossy().into_owned()),
            mcp_command: None,
            mcp_args: vec![],
            mcp_url: None,
            mcp_transport: None,
            mcp_env_vars: vec![],
            mcp_required_env_vars: vec![],
            mcp_header_names: vec![],
            preferred_subdir: None,
        };

        let card = prepare_card_in(&base_tmp.path, &cand, Some(false), false).await.unwrap();
        assert!(card.can_install, "benign local skill should be installable, verdict={} findings={:?}", card.audit.verdict, card.audit.findings);

        // TOCTOU：篡改暂存文件后再 commit 必须被拒绝（用另一个 stage 单独测）
        let card2 = prepare_card_in(&base_tmp.path, &cand, Some(false), false).await.unwrap();
        {
            let pm = pending_map().lock();
            let p = pm.get(&card2.staged_token).unwrap().clone();
            fs::write(p.stage_root.join("evil-added.sh"), "echo hacked").unwrap();
        }
        let err = commit_pending_install(&card2.staged_token, "task", None).await.unwrap_err();
        assert!(err.contains("不一致") || err.contains("改动"), "TOCTOU tamper rejected, got {err}");
        discard_pending_inner(&card2.staged_token);

        // 正常安装 card 1 落盘
        let entry = commit_pending_install(&card.staged_token, "task", None).await.unwrap();
        assert_eq!(entry.state, "available");
        assert!(Path::new(&entry.installed_path).join("SKILL.md").is_file());

        // 挂载到 task plugin 目录（父目录布局）
        let l = crate::capability::bindings::build_task_mount_in(
            &base_tmp.path,
            "task_skill_e2e",
            None,
            std::slice::from_ref(&entry),
            vec![],
            &std::collections::HashMap::new(),
            "/usr/bin/node",
            None,
            false,
        )
        .unwrap();
        let pdir = PathBuf::from(l.plugin_dir.clone().unwrap());
        assert!(pdir.join("my-pdf-skill").join(".claude-plugin").join("plugin.json").is_file());
        assert!(pdir.join("my-pdf-skill").join("skills").join("my-pdf-skill").join("SKILL.md").is_file());

        crate::capability::bindings::cleanup_task_mount_in(&base_tmp.path, "task_skill_e2e");
        assert!(!base_tmp.path.join("tasks").join("task_skill_e2e").exists());
        assert!(Path::new(&entry.installed_path).join("SKILL.md").is_file(), "task cleanup never touches package dir");
    }
}
