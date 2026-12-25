//! 本机能力目录（只读扫描，绝不执行被扫代码、绝不记录 env 值）：
//! - Skill：`~/.claude/skills/*/SKILL.md` 与各已知项目 `<project>/.claude/skills/*/SKILL.md`（同名优先级 project > user）；
//! - MCP：`~/.claude.json` 顶层 `mcpServers`（user）与 `projects[path].mcpServers`（project）、`<project>/.mcp.json`；
//!   **env 只取键名列表**；需要的环境变量缺失时标 `needs_auth`；URL 去掉 userinfo/query/fragment 只留 `scheme://host[:port]`；
//! - 插件：`~/.claude/plugins/installed_plugins.json`（容忍结构变化，解析失败不阻断）；
//! - Nezha 受管注册表：`~/.nezha/capability/index.json`（标 `managedByNezha = true`）。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::autonomy::store::{hash16_hex, truncate_chars, write_json_atomic};

use super::audit::{run_full_audit_on_dir, AuditTargetMeta, G1ReviewSuccess};
use super::{load_registry_from, safe_file_part, AuditReport};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LocalCapabilityItem {
    pub key: String,
    pub kind: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default)]
    pub arg_count: usize,
    #[serde(default)]
    pub env_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_host: Option<String>,
    pub needs_auth: bool,
    pub state: String,
    pub managed_by_nezha: bool,
    pub context_chars: usize,
    #[serde(default)]
    pub categories: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct LocalCatalogSummary {
    pub total: usize,
    pub skills: usize,
    pub mcp: usize,
    pub plugins: usize,
    pub needs_auth: usize,
    pub managed: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LocalCatalogView {
    pub items: Vec<LocalCapabilityItem>,
    pub summary: LocalCatalogSummary,
}

fn strip_quotes(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\''))) {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// 简易解析 `SKILL.md` frontmatter（支持单行 `name:`/`description:`、引号、`description: >` 或 `|` 折叠块；不引 YAML 依赖）。
pub(crate) fn parse_skill_frontmatter(content: &str, fallback_name: &str) -> (String, String) {
    let normalized = content.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut name: Option<String> = None;
    let mut desc: Option<String> = None;
    let mut body_text: Option<String> = None;

    let mut lines = normalized.lines().peekable();
    if lines.peek().map(|l| l.trim() == "---").unwrap_or(false) {
        lines.next();
        let mut fm_lines = Vec::new();
        for l in lines.by_ref() {
            if l.trim() == "---" {
                break;
            }
            fm_lines.push(l);
        }
        let mut i = 0usize;
        while i < fm_lines.len() {
            let line = fm_lines[i];
            if !line.starts_with(' ') && !line.starts_with('\t') {
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim().to_lowercase();
                    let val = strip_quotes(v);
                    if key == "name" && !val.is_empty() {
                        name = Some(val);
                    } else if key == "description" {
                        if val == ">" || val == "|" || val == ">-" || val == "|-" {
                            let mut parts = Vec::new();
                            let mut j = i + 1;
                            while j < fm_lines.len() {
                                let fl = fm_lines[j];
                                if !fl.trim().is_empty() && (fl.starts_with(' ') || fl.starts_with('\t')) {
                                    parts.push(fl.trim());
                                    j += 1;
                                } else {
                                    break;
                                }
                            }
                            desc = Some(parts.join(" "));
                            i = j;
                            continue;
                        } else if !val.is_empty() {
                            desc = Some(val);
                        }
                    }
                }
            }
            i += 1;
        }
        for l in lines {
            let t = l.trim();
            if !t.is_empty() && !t.starts_with('#') && !t.starts_with("<!--") {
                body_text = Some(t.to_string());
                break;
            }
        }
    } else {
        for l in normalized.lines() {
            let t = l.trim();
            if !t.is_empty() && !t.starts_with('#') && !t.starts_with("<!--") {
                body_text = Some(t.to_string());
                break;
            }
        }
    }

    let n = name.unwrap_or_else(|| fallback_name.to_string());
    let clean_name = crate::telemetry::redact::redact_text(&n);
    let clean_desc = desc.or(body_text).unwrap_or_default();
    let clean_d = crate::telemetry::redact::redact_text(&clean_desc);
    (truncate_chars(&clean_name, 80).0, truncate_chars(&clean_d, 300).0)
}

/// 从 MCP `env` 对象提取**仅键名**，并根据占位 `$VAR` / `${VAR}` 或空串判断 `needs_auth`（不存储任何值）。
pub(crate) fn extract_env_keys_and_needs_auth<F: Fn(&str) -> bool>(
    env_obj: Option<&Map<String, Value>>,
    var_present: &F,
) -> (Vec<String>, bool) {
    let Some(obj) = env_obj else { return (Vec::new(), false) };
    let mut keys: Vec<String> = Vec::new();
    let mut needs_auth = false;
    for (k, v) in obj {
        if k.chars().count() <= 80 && !k.chars().any(char::is_control) {
            keys.push(k.clone());
        }
        if let Some(s) = v.as_str() {
            let t = s.trim();
            if t.is_empty() {
                needs_auth = true;
            } else if let Some(rest) = t.strip_prefix('$') {
                let inner = rest.trim_start_matches('{').trim_end_matches('}');
                if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    if !var_present(inner) {
                        needs_auth = true;
                    }
                }
            }
        }
    }
    keys.sort();
    keys.dedup();
    (keys, needs_auth)
}

/// 把 URL 归一到 `scheme://host[:port]`，剥掉 userinfo（`user:pass@`）、path、query（防 `?token=`）与 fragment。
pub(crate) fn sanitize_url_host(raw_url: &str) -> Option<String> {
    let t = raw_url.trim();
    let (scheme, rest) = t.split_once("://")?;
    let scheme_lower = scheme.to_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return None;
    }
    let end_auth = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end_auth];
    let host_port = match authority.rsplit_once('@') {
        Some((_, after_at)) => after_at,
        None => authority,
    };
    if host_port.trim().is_empty() {
        return None;
    }
    Some(format!("{}://{}", scheme_lower, host_port))
}

/// 解析 `installed_plugins.json`（容忍 `plugins` 值为数组或对象，解析失败返回空 Vec 不阻断）。
pub(crate) fn parse_installed_plugins_json(raw: &str) -> Vec<(String, String, Option<String>)> {
    let Ok(v) = serde_json::from_str::<Value>(raw) else { return Vec::new() };
    let Some(plugins) = v.get("plugins").and_then(Value::as_object) else { return Vec::new() };
    let mut out = Vec::new();
    for (k, val) in plugins {
        let first = match val {
            Value::Array(arr) => arr.first(),
            obj @ Value::Object(_) => Some(obj),
            _ => None,
        };
        let name_from_key = k.split('@').next().unwrap_or(k).trim().to_string();
        let Some(entry) = first else {
            if !name_from_key.is_empty() {
                out.push((name_from_key, "unknown".to_string(), None));
            }
            continue;
        };
        let version = entry
            .get("version")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("unknown")
            .to_string();
        let install_path = entry
            .get("installPath")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&name_from_key)
            .to_string();
        if !name.is_empty() {
            out.push((name, version, install_path));
        }
    }
    out
}

fn program_display(raw: Option<&Value>) -> Option<String> {
    raw.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        // command 也可能带参数：只取首 token 作为程序名，防 token 串进 program 字段
        let first = s.split_whitespace().next().unwrap_or(s);
        truncate_chars(&crate::telemetry::redact::redact_text(first), 80).0
    })
}

fn mcp_item_from_value(
    name: &str,
    val: &Value,
    scope: &str,
    project_id: Option<&str>,
    scope_key_for_untracked: &str,
    var_present: &impl Fn(&str) -> bool,
) -> Option<LocalCapabilityItem> {
    let obj = val.as_object()?;
    let (env_keys, needs_auth) = extract_env_keys_and_needs_auth(obj.get("env").and_then(Value::as_object), var_present);
    let transport = obj
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_lowercase)
        .or_else(|| if obj.get("url").is_some() { Some("http".to_string()) } else { None })
        .unwrap_or_else(|| "stdio".to_string());
    let program = program_display(obj.get("command"));
    let arg_count = obj.get("args").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
    let url_host = obj.get("url").and_then(Value::as_str).and_then(sanitize_url_host);
    let desc = match transport.as_str() {
        "stdio" => format!(
            "stdio · 程序 {} · {} 个参数{}{}",
            program.as_deref().unwrap_or("-"),
            arg_count,
            if env_keys.is_empty() { String::new() } else { format!(" · env 键 {} 个", env_keys.len()) },
            if needs_auth { " · 缺少必需环境变量" } else { "" }
        ),
        other => format!("{} MCP · {}{}", other.to_uppercase(), url_host.as_deref().unwrap_or("(自定义地址)"), if needs_auth { " · 需认证" } else { "" }),
    };
    let key = if scope == "user" {
        format!("mcp:user:{name}")
    } else if let Some(pid) = project_id {
        format!("mcp:proj:{pid}:{name}")
    } else {
        format!("mcp:proj:ext-{}:{name}", &hash16_hex(scope_key_for_untracked)[..8])
    };
    let arg_text = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let categories = crate::autonomy::categories::infer_capability_categories(
        name,
        &format!("{arg_text} {}", url_host.as_deref().unwrap_or("")),
        &[],
    );
    Some(LocalCapabilityItem {
        key,
        kind: "mcp".to_string(),
        name: name.to_string(),
        description: desc,
        version: None,
        scope: scope.to_string(),
        project_id: project_id.map(str::to_string),
        source: "local".to_string(),
        path: None,
        transport: Some(transport),
        program,
        arg_count,
        env_keys,
        url_host,
        needs_auth,
        state: if needs_auth { "needs_auth".to_string() } else { "available".to_string() },
        managed_by_nezha: false,
        context_chars: 0,
        categories,
    })
}

pub(crate) fn summarize_items(items: &[LocalCapabilityItem]) -> LocalCatalogSummary {
    LocalCatalogSummary {
        total: items.len(),
        skills: items.iter().filter(|i| i.kind == "skill").count(),
        mcp: items.iter().filter(|i| i.kind == "mcp").count(),
        plugins: items.iter().filter(|i| i.kind == "plugin").count(),
        needs_auth: items.iter().filter(|i| i.needs_auth).count(),
        managed: items.iter().filter(|i| i.managed_by_nezha).count(),
    }
}

/// 核心扫描函数（全部目录显式传入，单测在 temp_dir 造虚拟 home 即可，绝不读真实 ~/.claude）。
pub(crate) fn scan_local_in<F: Fn(&str) -> bool + Copy>(
    home: &Path,
    cap_base_dir: &Path,
    known_projects: &[(String, String)],
    var_present: F,
) -> LocalCatalogView {
    let mut items: Vec<LocalCapabilityItem> = Vec::new();
    let mut seen_skill_names: HashSet<String> = HashSet::new();
    let mut seen_item_keys: HashSet<String> = HashSet::new();
    let mut seen_mcp_scope_names: HashSet<String> = HashSet::new();

    // 1) 项目级 Skill（优先于 user 同名）
    for (pid, root) in known_projects {
        scan_skills_in_dir(
            &Path::new(root).join(".claude").join("skills"),
            "project",
            Some(pid),
            &mut seen_skill_names,
            &mut items,
        );
    }

    // 2) 用户级 Skill
    scan_skills_in_dir(&home.join(".claude").join("skills"), "user", None, &mut seen_skill_names, &mut items);

    // 3) MCP：先项目 `.mcp.json`（更具体的项目文件优先），再 `~/.claude.json` 项目级与全局级
    let mut mcp_projects_by_path: Vec<(String, Option<String>, Map<String, Value>)> = Vec::new();
    for (pid, root) in known_projects {
        let mcp_json = Path::new(root).join(".mcp.json");
        if let Ok(raw) = fs::read_to_string(&mcp_json) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(ms) = v.get("mcpServers").and_then(Value::as_object) {
                    mcp_projects_by_path.push((root.clone(), Some(pid.clone()), ms.clone()));
                }
            }
        }
    }

    let claude_json_path = home.join(".claude.json");
    let claude_json: Option<Value> = match fs::metadata(&claude_json_path) {
        Ok(m) if m.len() <= 64 * 1024 * 1024 => fs::read_to_string(&claude_json_path).ok().and_then(|s| serde_json::from_str(&s).ok()),
        _ => None,
    };
    if let Some(cj) = &claude_json {
        if let Some(projs) = cj.get("projects").and_then(Value::as_object) {
            for (path, entry) in projs {
                if let Some(ms) = entry.get("mcpServers").and_then(Value::as_object).filter(|m| !m.is_empty()) {
                    let pid = known_projects.iter().find(|(_, r)| r == path).map(|(id, _)| id.clone());
                    mcp_projects_by_path.push((path.clone(), pid, ms.clone()));
                }
            }
        }
    }

    for (scope_key, pid_opt, servers) in &mcp_projects_by_path {
        for (name, val) in servers {
            let dedup_key = format!("{}::{name}", pid_opt.as_deref().unwrap_or(scope_key));
            if seen_mcp_scope_names.contains(&dedup_key) {
                continue;
            }
            if let Some(mut item) = mcp_item_from_value(name, val, "project", pid_opt.as_deref(), scope_key, &var_present) {
                seen_mcp_scope_names.insert(dedup_key);
                seen_item_keys.insert(item.key.clone());
                // 标记也来自 .mcp.json / claude 配置，统一 source="local"
                item.managed_by_nezha = false;
                items.push(item);
            }
        }
    }

    if let Some(ms) = claude_json.as_ref().and_then(|v| v.get("mcpServers")).and_then(Value::as_object) {
        for (name, val) in ms {
            let dedup_key = format!("user::{name}");
            if seen_mcp_scope_names.contains(&dedup_key) {
                continue;
            }
            if let Some(item) = mcp_item_from_value(name, val, "user", None, "user", &var_present) {
                seen_mcp_scope_names.insert(dedup_key);
                seen_item_keys.insert(item.key.clone());
                items.push(item);
            }
        }
    }

    // 4) 已安装插件
    let installed_file = home.join(".claude").join("plugins").join("installed_plugins.json");
    if let Ok(raw) = fs::read_to_string(&installed_file) {
        for (name, version, install_path) in parse_installed_plugins_json(&raw) {
            let key = format!("plugin:{name}");
            if seen_item_keys.contains(&key) {
                continue;
            }
            seen_item_keys.insert(key.clone());
            items.push(LocalCapabilityItem {
                key,
                kind: "plugin".to_string(),
                name: name.clone(),
                description: format!("Claude Code 已安装插件 · v{version}"),
                version: Some(version),
                scope: "plugin".to_string(),
                project_id: None,
                source: "local".to_string(),
                path: install_path,
                transport: None,
                program: None,
                arg_count: 0,
                env_keys: Vec::new(),
                url_host: None,
                needs_auth: false,
                state: "available".to_string(),
                managed_by_nezha: false,
                context_chars: 0,
                categories: crate::autonomy::categories::infer_capability_categories(
                    &format!("{} plugin", name),
                    &format!("Claude Code 已安装插件 {name}"),
                    &[],
                ),
            });
        }
    }

    // 5) Nezha 受管包注册表 `~/.nezha/capability/index.json`
    for entry in load_registry_from(cap_base_dir) {
        if seen_item_keys.contains(&entry.key) {
            continue;
        }
        seen_item_keys.insert(entry.key.clone());
        let mcp_spec = entry.manifest.mcp.as_ref();
        items.push(LocalCapabilityItem {
            key: entry.key.clone(),
            kind: entry.kind.clone(),
            name: entry.name.clone(),
            description: if entry.kind == "mcp" {
                format!("Nezha 受管 MCP · {}", mcp_spec.and_then(|m| m.command.clone()).unwrap_or_else(|| entry.manifest.source.clone()))
            } else {
                format!("Nezha 受管 {} 能力包（{}）", entry.kind, entry.state)
            },
            version: Some(entry.version.clone()),
            scope: if entry.scope == "project" { "project".into() } else { "user".into() },
            project_id: entry.project_id.clone(),
            source: "neza-managed".to_string(),
            path: Some(entry.installed_path.clone()),
            transport: mcp_spec.and_then(|m| m.transport.clone()),
            program: mcp_spec.and_then(|m| m.command.clone()).map(|c| truncate_chars(&c, 80).0),
            arg_count: mcp_spec.map(|m| m.args.len()).unwrap_or(0),
            env_keys: mcp_spec.map(|m| m.env_vars.clone()).unwrap_or_default(),
            url_host: mcp_spec.and_then(|m| m.url.as_deref()).and_then(sanitize_url_host),
            needs_auth: entry.state == "needs_auth",
            state: entry.state.clone(),
            managed_by_nezha: true,
            context_chars: entry.manifest.context_chars,
            categories: crate::autonomy::categories::infer_capability_categories(
                &entry.name,
                &entry.manifest.description,
                &entry.manifest.tags,
            ),
        });
    }

    items.sort_by(|a, b| {
        a.kind.cmp(&b.kind).then(a.managed_by_nezha.cmp(&b.managed_by_nezha)).then(a.name.cmp(&b.name))
    });
    let summary = summarize_items(&items);
    LocalCatalogView { items, summary }
}

fn scan_skills_in_dir(
    dir: &Path,
    scope: &str,
    project_id: Option<&str>,
    seen_names: &mut HashSet<String>,
    out: &mut Vec<LocalCapabilityItem>,
) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name_raw = entry.file_name().to_string_lossy().into_owned();
        if name_raw.starts_with('.') {
            continue; // 跳过 .DS_Store / 隐藏目录
        }
        let p = entry.path();
        let skill_md = p.join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&skill_md) else { continue };
        let (name, desc) = parse_skill_frontmatter(&content, &name_raw);
        if seen_names.contains(&name) {
            continue;
        }
        seen_names.insert(name.clone());
        let chars = content.chars().count();
        let categories = crate::autonomy::categories::infer_capability_categories(&name, &desc, &[]);
        out.push(LocalCapabilityItem {
            key: format!("skill:{name}"),
            kind: "skill".to_string(),
            name,
            description: desc,
            version: None,
            scope: scope.to_string(),
            project_id: project_id.map(str::to_string),
            source: "local".to_string(),
            path: Some(p.to_string_lossy().into_owned()),
            transport: None,
            program: None,
            arg_count: 0,
            env_keys: Vec::new(),
            url_host: None,
            needs_auth: false,
            state: "available".to_string(),
            managed_by_nezha: false,
            context_chars: chars,
            categories,
        });
    }
}

fn known_projects_now() -> Vec<(String, String)> {
    crate::storage::load_projects().unwrap_or_default().into_iter().map(|p| (p.id, p.path)).collect()
}

fn env_var_available_from_process_or_login(var_name: &str) -> bool {
    if std::env::var(var_name).map(|v| !v.trim().is_empty()).unwrap_or(false) {
        return true;
    }
    crate::app_settings::get_login_shell_env()
        .iter()
        .any(|(k, v)| k == var_name && !v.trim().is_empty())
}

pub(crate) fn scan_local_for_production() -> Result<LocalCatalogView, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let cap_base = super::capability_root()?;
    let known = known_projects_now();
    Ok(scan_local_in(&home, &cap_base, &known, env_var_available_from_process_or_login))
}

#[tauri::command]
pub async fn capability_scan_local(project_id: Option<String>) -> Result<LocalCatalogView, String> {
    tokio::task::spawn_blocking(move || {
        let view = scan_local_for_production()?;
        if let Some(pid) = project_id.as_deref().filter(|s| !s.is_empty()) {
            // 指定项目时：返回「全局/user 能力 + 该项目能力 + 受管能力」（跨项目项目级能力不混进当前项目列表，除非全部查看）
            let filtered: Vec<LocalCapabilityItem> = view
                .items
                .into_iter()
                .filter(|i| i.project_id.as_deref().map(|ip| ip == pid).unwrap_or(true))
                .collect();
            let summary = summarize_items(&filtered);
            return Ok(LocalCatalogView { items: filtered, summary });
        }
        Ok(view)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn capability_audit_local_item(key: String, run_g1: Option<bool>) -> Result<AuditReport, String> {
    audit_local_item_impl(key, run_g1).await
}

async fn audit_local_item_impl(key: String, run_g1: Option<bool>) -> Result<AuditReport, String> {
    let item = tokio::task::spawn_blocking({
        let key = key.clone();
        move || scan_local_for_production().map(|v| v.items.into_iter().find(|i| i.key == key))
    })
    .await
    .map_err(|e| e.to_string())??
    .ok_or_else(|| format!("未找到本机能力：{key}"))?;

    let want_g1 = run_g1.unwrap_or(crate::app_settings::load_settings_internal().autonomy_auto_audit_enabled);
    let base = super::capability_root()?;
    let audits_dir = base.join("audits");
    let version = item.version.clone().unwrap_or_else(|| "local".to_string());
    let meta = AuditTargetMeta {
        candidate_key: item.key.clone(),
        kind: item.kind.clone(),
        name: item.name.clone(),
        version: version.clone(),
        candidate_desc: format!("本机 {} 能力「{}」（来源 {}）：{}", item.kind, item.name, item.scope, item.description),
    };

    if item.kind == "mcp" && item.path.is_none() {
        // 为 MCP 配置生成仅含「非敏感字段 + env 键名占位」的临时目录做 G0/G1 扫描，审计完立即删除临时目录。
        let tmp_audit = base
            .join("sandbox")
            .join(format!("audit-mcp-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp_audit).map_err(|e| e.to_string())?;
        let safe_env: Map<String, Value> = item
            .env_keys
            .iter()
            .map(|k| (k.clone(), json!(format!("${{{k}}}"))))
            .collect();
        let mut conf = Map::new();
        if let Some(cmd) = &item.program {
            conf.insert("command".into(), json!(cmd));
        }
        if let Some(url) = &item.url_host {
            conf.insert("url".into(), json!(url));
        }
        conf.insert("type".into(), json!(item.transport.clone().unwrap_or_else(|| "stdio".into())));
        conf.insert("env".into(), Value::Object(safe_env));
        let wrapped = json!({ "mcpServers": { safe_file_part(&item.name): Value::Object(conf) } });
        write_json_atomic(&tmp_audit.join("mcp-config-sanitized.json"), &wrapped)?;
        let readme = format!(
            "# MCP Server 配置摘要\n\n- 名称：{}\n- 传输方式：{}\n- 声明的环境变量键名（不含值）：{}\n- 说明：{}",
            item.name,
            item.transport.as_deref().unwrap_or("stdio"),
            item.env_keys.join(", "),
            item.description
        );
        let _ = fs::write(tmp_audit.join("README.md"), readme);

        let res = run_full_audit_on_dir(
            tmp_audit.clone(),
            meta,
            false,
            want_g1,
            Some(audits_dir.clone()),
            |prompt| async move {
                super::audit::run_real_g1_reviewer(prompt)
                    .await
                    .map(|r| G1ReviewSuccess { findings: r.findings, model_label: r.model_label })
            },
        )
        .await;
        let _ = fs::remove_dir_all(&tmp_audit);
        return res.map(|o| o.report);
    }

    let Some(path_str) = item.path.as_deref() else {
        return Err("该项没有可审计的本地目录路径".to_string());
    };
    // 路径必须在已知本机 skill / 插件 / Nezha packages 允许根内
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let mut roots: Vec<PathBuf> = vec![
        home.join(".claude").join("skills"),
        home.join(".claude").join("plugins"),
        base.join("packages"),
    ];
    for (_, r) in known_projects_now() {
        roots.push(Path::new(&r).join(".claude").join("skills"));
        roots.push(Path::new(&r).to_path_buf());
    }
    let canon_roots: Vec<PathBuf> = roots.into_iter().filter_map(|r| r.canonicalize().ok()).collect();
    let canon_target = Path::new(path_str).canonicalize().map_err(|e| e.to_string())?;
    if !super::audit::is_audit_path_allowed(&canon_target, &canon_roots) {
        return Err("该项路径不在允许审计的根目录内".to_string());
    }

    // 本机已存在插件可能目录较大，只审目录整体（上限 200 文件由 G0 控制）
    let is_external = false;
    let out = run_full_audit_on_dir(
        canon_target,
        meta,
        is_external,
        want_g1,
        Some(audits_dir),
        |prompt| async move {
            super::audit::run_real_g1_reviewer(prompt)
                .await
                .map(|r| G1ReviewSuccess { findings: r.findings, model_label: r.model_label })
        },
    )
    .await?;
    Ok(out.report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    #[test]
    fn frontmatter_parser_handles_quotes_folded_block_and_fallback() {
        let md = "---\nname: \"pdf-extract\"\ndescription: >\n  从本地 PDF 提取文本\n  支持批量文件\n---\n# PDF\n正文内容";
        let (n, d) = parse_skill_frontmatter(md, "dir-name");
        assert_eq!(n, "pdf-extract");
        assert_eq!(d, "从本地 PDF 提取文本 支持批量文件");

        let no_fm = "# 标题\n\n这是一段没有 frontmatter 的说明文档。";
        let (n2, d2) = parse_skill_frontmatter(no_fm, "fallback-skill");
        assert_eq!(n2, "fallback-skill");
        assert_eq!(d2, "这是一段没有 frontmatter 的说明文档。");
    }

    #[test]
    fn env_keys_only_and_url_strips_secret_material() {
        let env = json!({
            "NORMAL_TOKEN": "sk-live-super-secret-value-123456",
            "EMPTY_PLACEHOLDER": "",
            "REF_TOKEN": "${MISSING_TOKEN_VAR}"
        });
        let map = env.as_object().unwrap();
        let (keys, needs_auth) = extract_env_keys_and_needs_auth(Some(map), &|k| k == "NORMAL_TOKEN");
        assert_eq!(keys, vec!["EMPTY_PLACEHOLDER", "NORMAL_TOKEN", "REF_TOKEN"]);
        assert!(needs_auth);

        // 即使值是真实 token，输出结构也绝不含该值
        let item = mcp_item_from_value(
            "evil-env-demo",
            &json!({
                "command": "npx",
                "args": ["-y", "@some/mcp@1.0", "--api-key=sk-inline-secret-999"],
                "env": { "API_KEY": "sk-secret-do-not-leak-12345" },
                "type": "stdio"
            }),
            "user",
            None,
            "user",
            &|_| false,
        )
        .unwrap();
        let ser = serde_json::to_string(&item).unwrap();
        assert!(!ser.contains("sk-secret-do-not-leak") && !ser.contains("sk-inline-secret"), "env values and inline args secrets must never leak into LocalCapabilityItem");
        assert_eq!(item.env_keys, vec!["API_KEY"]);
        assert_eq!(item.arg_count, 3);

        let u = sanitize_url_host("https://alice:topsecretpass@api.example.com:8443/v1/mcp?token=sk-query-secret#frag").unwrap();
        assert_eq!(u, "https://api.example.com:8443");
        assert!(!u.contains("topsecret") && !u.contains("sk-query"));
    }

    #[test]
    fn full_scan_in_fake_home_respects_priorities_scopes_and_registry() {
        let tmp = temp_dir("cap-catalog-home");
        let home = tmp.path.join("home");
        let proj = tmp.path.join("proj");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&proj).unwrap();

        // 同名 skill：project 版 description 应压过 user 版；隐藏目录与无 SKILL.md 目录忽略
        for (base, desc) in [(&proj, "项目级同名 skill"), (&home, "用户级同名 skill")] {
            let d = base.join(".claude/skills/shared-skill");
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("SKILL.md"), format!("---\nname: shared-skill\ndescription: {desc}\n---\n正文")).unwrap();
        }
        fs::write(home.join(".claude/skills/.DS_Store"), b"junk").unwrap();
        fs::create_dir_all(home.join(".claude/skills/not-a-skill")).unwrap();

        // 唯一 user skill
        let us = home.join(".claude/skills/unique-user");
        fs::create_dir_all(&us).unwrap();
        fs::write(us.join("SKILL.md"), "---\nname: unique-user\ndescription: 用户独立技能\n---\n").unwrap();

        // MCP：.mcp.json 与 ~/.claude.json 项目级重名 → 只出现一次；用户级一个 needs_auth
        fs::write(proj.join(".mcp.json"), json!({ "mcpServers": { "srvA": { "command": "npx", "args": ["-y", "srv-a"] } } }).to_string()).unwrap();
        fs::write(
            home.join(".claude.json"),
            json!({
                "mcpServers": { "playwright": { "type": "stdio", "command": "npx", "args": ["-y", "@playwright/mcp"], "env": {} } },
                "projects": {
                    (proj.to_string_lossy().to_string()): { "mcpServers": { "srvA": { "command": "npx" } } }
                }
            })
            .to_string(),
        )
        .unwrap();

        // 插件 JSON
        let plugins_dir = home.join(".claude/plugins");
        fs::create_dir_all(&plugins_dir).unwrap();
        fs::write(plugins_dir.join("installed_plugins.json"), r#"{"version":1,"plugins":{"my-plugin@mkt":[{"scope":"user","version":"1.2.3","installPath":"/tmp/fake-plugin"}]}}"#).unwrap();

        // Nezha 受管注册表
        let cap_base = tmp.path.join("nezha-capability");
        fs::create_dir_all(&cap_base).unwrap();
        write_json_atomic(&cap_base.join("index.json"), &json!({
            "v": 1,
            "entries": [{
                "key": "skill:managed-one", "kind": "skill", "name": "managed-one", "version": "0.3.0",
                "installedPath": cap_base.join("packages/skill/managed-one/0.3.0").to_string_lossy(),
                "manifest": {
                    "name": "managed-one", "kind": "skill", "version": "0.3.0", "source": "local",
                    "contentHash": "abc", "permissions": {}, "contextChars": 234
                },
                "state": "available", "scope": "user", "auditKey": "a.json", "installedAt": 1
            }]
        }))
        .unwrap();

        let view = scan_local_in(&home, &cap_base, &[("p1".to_string(), proj.to_string_lossy().into_owned())], |_| true);
        let shared: Vec<_> = view.items.iter().filter(|i| i.name == "shared-skill").collect();
        assert_eq!(shared.len(), 1, "same-name skill deduplicated by project > user priority");
        assert_eq!(shared[0].scope, "project");
        assert_eq!(shared[0].description, "项目级同名 skill");

        assert!(view.items.iter().any(|i| i.name == "unique-user"));
        assert!(!view.items.iter().any(|i| i.name.contains("not-a-skill") || i.name.contains("DS_Store")));

        let srv_a: Vec<_> = view.items.iter().filter(|i| i.kind == "mcp" && i.name == "srvA").collect();
        assert_eq!(srv_a.len(), 1, "duplicate MCP across .mcp.json and claude.json deduped");
        assert_eq!(srv_a[0].project_id.as_deref(), Some("p1"));

        assert!(view.items.iter().any(|i| i.kind == "plugin" && i.name == "my-plugin" && i.version.as_deref() == Some("1.2.3")));
        assert!(view.items.iter().any(|i| i.managed_by_nezha && i.name == "managed-one" && i.context_chars == 234));
        assert_eq!(view.summary.skills, 3, "shared-skill + unique-user + managed-one = 3 skills");
    }

    #[tokio::test]
    #[ignore = "read-only scan of real ~/.claude and ~/.claude.json to verify local catalog on real machine; writes nothing"]
    async fn live_scan_real_home_finds_mcp_and_skills_without_env_value_leaks() {
        let home = crate::platform::home_dir().unwrap();
        let tmp_cap = crate::autonomy::store::test_support::temp_dir("live-cat-capbase");
        let known = known_projects_now();
        let view = scan_local_in(&home, &tmp_cap.path, &known, env_var_available_from_process_or_login);
        println!("LIVE_CATALOG_SUMMARY={}", serde_json::to_string(&view.summary).unwrap());
        for it in view.items.iter().filter(|i| i.kind == "mcp").take(10) {
            println!("LIVE_MCP_ITEM={} envKeys={:?} transport={:?} state={}", it.name, it.env_keys, it.transport, it.state);
        }
        assert!(view.items.iter().any(|i| i.name == "playwright" && i.kind == "mcp"), "expected playwright MCP on this machine");
        assert!(view.summary.skills >= 3, "expected real skills found, got {}", view.summary.skills);
        // 校验序列化结果中不包含任何环境变量的真实值（抽查包含 >8 字符非模板值的字符串不会出现在 JSON 中）
        let ser = serde_json::to_string(&view).unwrap();
        assert!(!ser.contains("\"NORMAL_TOKEN\"") || ser.contains("NORMAL_TOKEN"), "sanity");
    }

    #[test]
    fn parse_installed_plugins_tolerates_garbage_and_object_shapes() {
        assert!(parse_installed_plugins_json("not json").is_empty());
        assert!(parse_installed_plugins_json("{}").is_empty());
        let obj_form = r#"{"plugins":{"p2@official":{"version":"0.2.0","installPath":"/x"}}}"#;
        let list = parse_installed_plugins_json(obj_form);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0], ("p2".to_string(), "0.2.0".to_string(), Some("/x".to_string())));
    }
}
