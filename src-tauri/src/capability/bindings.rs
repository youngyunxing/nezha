//! task 级按需挂载（Step 11 / B3 / §6.7）：
//! - 按 prompt 关键词与已装受管能力（tags/name/tools/description）确定性打分选 Top 3（≥6 分才挂），控制上下文与工具预算；
//! - Skill 采用预检实测通过的「父目录 → 子插件 `<child>/.claude-plugin/plugin.json` + `<child>/skills/<name>` 软链」布局，传一次 `--plugin-dir <父目录>`；
//! - MCP 生成 task 专属 `mcp.json`（0600，仅写声明过的 env 键白名单值，缺必需 env 跳过并给原因），
//!   工具子集限制写进 task 专属 `settings.json`（合并共享 hooks/tui + `permissions.deny`，绝不改共享 settings）；
//! - 每次启动前清空重建 `tasks/<taskId>/`，任务退出只删该受管非 symlink 目录。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::autonomy::store::{
    ensure_private_dir, ensure_private_file, truncate_chars, validate_id_component, write_json_atomic,
};

use super::sandbox::is_safe_extra_env_name;
use super::{load_registry_from, AuditReport, CapabilityEntry, McpManifestSpec};

pub(crate) const MAX_TASK_CAPABILITIES: usize = 3;
pub(crate) const MIN_MOUNT_SCORE: i32 = 6;
const MAX_SKILL_CONTEXT_CHARS: usize = 24_000;
const MAX_MCP_SCHEMA_CHARS: usize = 60_000;
const MAX_MCP_TOOLS_PER_TASK: usize = 40;
const BINDINGS_LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MountedCapabilityInfo {
    pub key: String,
    pub kind: String,
    pub name: String,
    pub version: String,
    pub tools_count: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct TaskCapabilityLaunch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_config_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_settings_path: Option<String>,
    #[serde(default)]
    pub strict_mcp: bool,
    #[serde(default)]
    pub mounted: Vec<MountedCapabilityInfo>,
    #[serde(default)]
    pub skipped: Vec<String>,
}

fn is_generic_word(w: &str) -> bool {
    matches!(
        w,
        "mcp" | "skill" | "server" | "tool" | "tools" | "plugin" | "claude" | "use" | "using" | "the" | "and" | "for"
            | "with" | "from" | "your" | "capability" | "能力" | "工具" | "插件" | "服务" | "使用" | "支持" | "一个" | "用于"
    )
}

/// 纯函数：单条目对 prompt 的相关性打分（<6 不挂载，防止日常问答误挂 MCP/Skill）。
pub(crate) fn score_capability_for_entry(entry: &CapabilityEntry, prompt: &str) -> i32 {
    if entry.state != "available" {
        return 0;
    }
    let prompt_lower = prompt.to_lowercase();
    let prompt_kws: HashSet<String> = crate::dispatcher::index::extract_keywords(prompt).into_iter().collect();
    let mut score = 0i32;

    let name_lower = entry.manifest.name.to_lowercase();
    if name_lower.chars().count() >= 3 && prompt_lower.contains(&name_lower) {
        score += 10;
    }

    for tag in &entry.manifest.tags {
        let tl = tag.to_lowercase();
        if tl.chars().count() >= 2 && !is_generic_word(&tl) && (prompt_kws.contains(&tl) || prompt_lower.contains(&tl)) {
            score += 6;
        }
    }

    let mut tool_hits = 0i32;
    for tool in &entry.manifest.tools {
        let t = tool.to_lowercase();
        if t.chars().count() >= 4 && !is_generic_word(&t) && (prompt_kws.contains(&t) || prompt_lower.contains(&t)) {
            tool_hits += 4;
        }
    }
    score += tool_hits.min(12);

    let desc_kws: HashSet<String> = crate::dispatcher::index::extract_keywords(&entry.manifest.description)
        .into_iter()
        .filter(|w| !is_generic_word(w))
        .collect();
    let overlap = prompt_kws.intersection(&desc_kws).filter(|w| w.chars().count() >= 2 || w.is_ascii()).count() as i32;
    score += (overlap * 2).min(8);

    // 分类亲和加成（§6.7.1）：包分类与当轮 prompt 分类相交 +4；单独 +4 不足以把无关能力推过 ≥6 门槛
    let prompt_cats = crate::autonomy::categories::infer_prompt_categories(prompt, 3);
    if !prompt_cats.is_empty() {
        let entry_cats = crate::autonomy::categories::infer_capability_categories(
            &entry.manifest.name,
            &entry.manifest.description,
            &entry.manifest.tags,
        );
        if entry_cats.iter().any(|c| c != "general" && prompt_cats.contains(c)) {
            score += 4;
        }
    }

    score
}

fn budget_admit(selected_so_far: &[CapabilityEntry], candidate: &CapabilityEntry) -> bool {
    if selected_so_far.len() >= MAX_TASK_CAPABILITIES {
        return false;
    }
    let skill_chars: usize = selected_so_far
        .iter()
        .filter(|e| e.kind == "skill")
        .map(|e| e.manifest.context_chars)
        .sum();
    let mcp_schema_chars: usize = selected_so_far
        .iter()
        .filter(|e| e.kind == "mcp")
        .map(|e| e.manifest.tools_schema_chars)
        .sum();
    let mcp_tools: usize = selected_so_far.iter().filter(|e| e.kind == "mcp").map(|e| e.manifest.tools.len()).sum();

    if candidate.kind == "skill" && skill_chars + candidate.manifest.context_chars > MAX_SKILL_CONTEXT_CHARS {
        return false;
    }
    if candidate.kind == "mcp"
        && (mcp_schema_chars + candidate.manifest.tools_schema_chars > MAX_MCP_SCHEMA_CHARS
            || mcp_tools + candidate.manifest.tools.len() > MAX_MCP_TOOLS_PER_TASK)
    {
        return false;
    }
    true
}

fn entry_matches_project(entry: &CapabilityEntry, project_id: Option<&str>) -> bool {
    match entry.project_id.as_deref() {
        None => true,
        Some(pid) => project_id == Some(pid),
    }
}

/// 纯函数：关键词打分选出 Top N，并返回因预算/数量上限被裁掉的说明（供 `skipped` 透明展示）。
pub(crate) fn select_task_capabilities(
    entries: &[CapabilityEntry],
    prompt: &str,
    project_id: Option<&str>,
) -> (Vec<CapabilityEntry>, Vec<String>) {
    let mut scored: Vec<(i32, &CapabilityEntry)> = entries
        .iter()
        .filter(|e| e.state == "available" && entry_matches_project(e, project_id))
        .map(|e| (score_capability_for_entry(e, prompt) + if e.project_id.is_some() { 2 } else { 0 }, e))
        .filter(|(s, _)| *s >= MIN_MOUNT_SCORE)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.key.cmp(&b.1.key)));

    let mut out: Vec<CapabilityEntry> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for (_, e) in scored {
        if out.len() >= MAX_TASK_CAPABILITIES {
            notes.push(format!("{}：超出单任务最多 {} 个能力上限，未挂载", e.manifest.name, MAX_TASK_CAPABILITIES));
        } else if budget_admit(&out, e) {
            out.push(e.clone());
        } else {
            notes.push(format!("{}：超出单任务上下文/工具 schema 预算，未挂载", e.manifest.name));
        }
    }
    (out, notes)
}

fn select_by_keys(entries: &[CapabilityEntry], keys: &[String], project_id: Option<&str>) -> (Vec<CapabilityEntry>, Vec<String>) {
    let mut out: Vec<CapabilityEntry> = Vec::new();
    for k in keys {
        if let Some(e) = entries.iter().find(|e| &e.key == k && e.state == "available" && entry_matches_project(e, project_id)) {
            if budget_admit(&out, e) {
                out.push(e.clone());
            }
        }
    }
    out.truncate(MAX_TASK_CAPABILITIES);
    (out, Vec::new())
}

fn safe_mcp_server_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let t = cleaned.trim_matches('_');
    let s: String = if t.is_empty() { "mcp".into() } else { t.chars().take(48).collect() };
    if s.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) { format!("s_{s}") } else { s }
}

/// 环境变量键白名单：在 `is_safe_extra_env_name` 之上额外禁止覆盖 `PATH`/`HOME`/`SHELL` 等基础运行变量。
pub(crate) fn is_safe_mcp_env_key(key: &str) -> bool {
    is_safe_extra_env_name(key) && !matches!(key, "PATH" | "HOME" | "SHELL" | "TMPDIR" | "TMP" | "TEMP")
}

fn safe_command_token(cmd: &str) -> bool {
    !cmd.trim().is_empty()
        && cmd.len() <= 300
        && !cmd.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | '&' | '|' | '`' | '$' | '<' | '>' | '"' | '\''))
}

fn build_mcp_server_value(
    entry: &CapabilityEntry,
    spec: &McpManifestSpec,
    node_bin: &str,
    env_map: &HashMap<String, String>,
) -> Result<Value, String> {
    if let Some(url) = spec.url.as_deref() {
        let typ = if spec.transport.as_deref() == Some("sse") { "sse" } else { "http" };
        return Ok(json!({ "type": typ, "url": url }));
    }

    let missing: Vec<&String> = spec.required_env_vars.iter().filter(|k| !env_map.get(*k).map(|v| !v.trim().is_empty()).unwrap_or(false)).collect();
    if !missing.is_empty() {
        return Err(format!("缺少必需环境变量 {}", missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
    }

    let mut env_obj = Map::new();
    for k in &spec.env_vars {
        if is_safe_mcp_env_key(k) {
            if let Some(v) = env_map.get(k).filter(|v| !v.is_empty()) {
                env_obj.insert(k.clone(), json!(v));
            }
        }
    }

    let mut conf = Map::new();
    if let Some(rel) = spec.entry_script_rel.as_deref().filter(|_| spec.command.as_deref() == Some("node")) {
        let pkg_root = Path::new(&entry.installed_path);
        let entry_abs = pkg_root.join(rel);
        let pkg_canon = pkg_root.canonicalize().map_err(|e| format!("包目录不可访问：{e}"))?;
        let entry_canon = entry_abs.canonicalize().map_err(|e| format!("本地入口文件不存在（{rel}）：{e}"))?;
        if !entry_canon.starts_with(&pkg_canon) || !entry_canon.is_file() {
            return Err("本地入口路径越界或不是普通文件".to_string());
        }
        conf.insert("command".into(), json!(node_bin));
        let mut args = vec![Value::String(entry_canon.to_string_lossy().into_owned())];
        for a in &spec.args {
            args.push(json!(a));
        }
        conf.insert("args".into(), Value::Array(args));
    } else {
        let cmd = spec.command.as_deref().unwrap_or("").trim();
        if !safe_command_token(cmd) {
            return Err("MCP 启动命令包含非法字符或为空".to_string());
        }
        conf.insert("command".into(), json!(cmd));
        conf.insert("args".into(), json!(spec.args));
    }
    if !env_obj.is_empty() {
        conf.insert("env".into(), Value::Object(env_obj));
    }
    Ok(Value::Object(conf))
}

fn sanitize_tool_segment(t: &str) -> String {
    t.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .take(80)
        .collect()
}

fn load_tools_allow_in(audits_dir: &Path, audit_key: &str) -> Option<Vec<String>> {
    let t = audit_key.trim();
    if t.is_empty() || t.contains('/') || t.contains('\\') || t.contains("..") {
        return None;
    }
    let raw = fs::read_to_string(audits_dir.join(t)).ok()?;
    let report: AuditReport = serde_json::from_str(&raw).ok()?;
    report.restrictions.and_then(|r| r.tools_allow)
}

fn append_binding_record_in(base: &Path, task_id: &str, project_id: Option<&str>, mounted: &[MountedCapabilityInfo]) -> Result<(), String> {
    let path = base.join("bindings.jsonl");
    if fs::metadata(&path).map(|m| m.len() > BINDINGS_LOG_MAX_BYTES).unwrap_or(false) {
        let bak = base.join("bindings.jsonl.1");
        let _ = fs::rename(&path, &bak);
    }
    let line = json!({
        "taskId": task_id,
        "projectId": project_id,
        "capabilities": mounted.iter().map(|m| json!({ "key": m.key, "version": m.version })).collect::<Vec<_>>(),
        "ts": chrono::Local::now().timestamp_millis(),
    });
    let mut f = fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| e.to_string())?;
    writeln!(f, "{}", serde_json::to_string(&line).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    ensure_private_file(&path)?;
    Ok(())
}

pub(crate) fn last_binding_keys_for_task_in(base: &Path, task_id: &str) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(base.join("bindings.jsonl")) else { return Vec::new() };
    for line in raw.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("taskId").and_then(Value::as_str) != Some(task_id) {
            continue;
        }
        return v
            .get("capabilities")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(|c| c.get("key").and_then(Value::as_str).map(str::to_string)).collect())
            .unwrap_or_default();
    }
    Vec::new()
}

fn recreate_task_dir(base: &Path, task_id: &str) -> Result<PathBuf, String> {
    validate_id_component(task_id)?;
    let tasks_root = base.join("tasks");
    ensure_private_dir(&tasks_root)?;
    let task_dir = tasks_root.join(task_id);
    if let Ok(meta) = fs::symlink_metadata(&task_dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            fs::remove_file(&task_dir).map_err(|e| format!("清理异常任务挂载路径失败：{e}"))?;
        } else {
            fs::remove_dir_all(&task_dir).map_err(|e| format!("清理旧任务挂载目录失败：{e}"))?;
        }
    }
    Ok(task_dir)
}

/// 任务退出清理（只删 `capability/tasks/<taskId>` 下真实目录，绝不跟随 symlink）。
pub(crate) fn cleanup_task_mount_in(base: &Path, task_id: &str) {
    if validate_id_component(task_id).is_err() {
        return;
    }
    let task_dir = base.join("tasks").join(task_id);
    if let Ok(meta) = fs::symlink_metadata(&task_dir) {
        if meta.is_dir() && !meta.file_type().is_symlink() {
            let _ = fs::remove_dir_all(&task_dir);
        }
    }
}

pub(crate) fn cleanup_task_mount_production(task_id: &str) {
    if let Ok(base) = super::capability_root() {
        cleanup_task_mount_in(&base, task_id);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_task_mount_in(
    base: &Path,
    task_id: &str,
    project_id: Option<&str>,
    selected: &[CapabilityEntry],
    skipped: Vec<String>,
    env_map: &HashMap<String, String>,
    node_bin: &str,
    shared_settings_path: Option<&Path>,
    strict_mcp_setting: bool,
) -> Result<TaskCapabilityLaunch, String> {
    let mut skipped = skipped;
    let task_dir = recreate_task_dir(base, task_id)?;
    if selected.is_empty() {
        return Ok(TaskCapabilityLaunch { skipped, ..TaskCapabilityLaunch::default() });
    }
    ensure_private_dir(&task_dir)?;

    let pkgs_canon = base.join("packages").canonicalize().unwrap_or_else(|_| base.join("packages"));
    let mut launch = TaskCapabilityLaunch { strict_mcp: false, ..TaskCapabilityLaunch::default() };

    for entry in selected.iter().filter(|e| e.kind == "skill") {
        let pkg_root = match Path::new(&entry.installed_path).canonicalize() {
            Ok(c) if c.starts_with(&pkgs_canon) => c,
            _ => {
                skipped.push(format!("{}：包目录不在受管 packages 内或已丢失，未挂载", entry.manifest.name));
                continue;
            }
        };
        if !pkg_root.join("SKILL.md").is_file() {
            skipped.push(format!("{}：缺少 SKILL.md，未挂载", entry.manifest.name));
            continue;
        }
        let child_name = unique_plugin_child_name(&task_dir.join("plugin"), &safe_mcp_server_name(&entry.manifest.name));
        let plugin_sub = task_dir.join("plugin").join(&child_name);
        ensure_private_dir(&plugin_sub.join(".claude-plugin"))?;
        ensure_private_dir(&plugin_sub.join("skills"))?;
        write_json_atomic(
            &plugin_sub.join(".claude-plugin").join("plugin.json"),
            &json!({
                "name": child_name,
                "version": entry.manifest.version,
                "description": truncate_chars(&entry.manifest.description, 200).0,
            }),
        )?;
        let link_path = plugin_sub.join("skills").join(&child_name);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&pkg_root, &link_path).map_err(|e| format!("创建任务 Skill 软链失败：{e}"))?;
            launch.mounted.push(MountedCapabilityInfo {
                key: entry.key.clone(),
                kind: entry.kind.clone(),
                name: entry.manifest.name.clone(),
                version: entry.version.clone(),
                tools_count: entry.manifest.tools.len(),
            });
        }
        #[cfg(not(unix))]
        {
            let _ = link_path;
            skipped.push(format!("{}：当前平台不支持任务级 Skill 软链，可在详情页「固定到项目」", entry.manifest.name));
        }
    }

    if launch.mounted.iter().any(|m| m.kind == "skill") {
        let pdir = task_dir.join("plugin");
        launch.plugin_dir = Some(pdir.to_string_lossy().into_owned());
    }

    let mut mcp_servers = Map::new();
    let mut all_denies: BTreeSet<String> = BTreeSet::new();
    let audits_dir = base.join("audits");

    for entry in selected.iter().filter(|e| e.kind == "mcp") {
        let Some(spec) = &entry.manifest.mcp else {
            skipped.push(format!("{}：缺少 MCP 配置说明，未挂载", entry.manifest.name));
            continue;
        };
        let mut srv_name = safe_mcp_server_name(&entry.manifest.name);
        let mut suffix = 2u32;
        while mcp_servers.contains_key(&srv_name) {
            srv_name = format!("{}_{}", safe_mcp_server_name(&entry.manifest.name), suffix);
            suffix += 1;
        }
        match build_mcp_server_value(entry, spec, node_bin, env_map) {
            Ok(val) => {
                if let Some(allow) = load_tools_allow_in(&audits_dir, &entry.audit_key) {
                    for t in &entry.manifest.tools {
                        if !allow.iter().any(|a| a == t) {
                            all_denies.insert(format!("mcp__{srv_name}__{}", sanitize_tool_segment(t)));
                        }
                    }
                }
                mcp_servers.insert(srv_name, val);
                launch.mounted.push(MountedCapabilityInfo {
                    key: entry.key.clone(),
                    kind: entry.kind.clone(),
                    name: entry.manifest.name.clone(),
                    version: entry.version.clone(),
                    tools_count: entry.manifest.tools.len(),
                });
            }
            Err(reason) => {
                skipped.push(format!("{}：{reason}，本次未挂载", entry.manifest.name));
            }
        }
    }

    if !mcp_servers.is_empty() {
        let mcp_path = task_dir.join("mcp.json");
        write_json_atomic(&mcp_path, &json!({ "mcpServers": Value::Object(mcp_servers) }))?;
        ensure_private_file(&mcp_path)?;
        launch.mcp_config_path = Some(mcp_path.to_string_lossy().into_owned());
        launch.strict_mcp = strict_mcp_setting;
    }

    if !all_denies.is_empty() {
        let mut root: Value = shared_settings_path
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(|v| v.is_object())
            .unwrap_or_else(|| json!({}));
        let obj = root.as_object_mut().unwrap();
        let perms = obj.entry("permissions").or_insert_with(|| json!({}));
        if !perms.is_object() {
            *perms = json!({});
        }
        let deny_arr = perms.as_object_mut().unwrap().entry("deny").or_insert_with(|| json!([]));
        let mut merged: BTreeSet<String> = deny_arr
            .as_array()
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        for d in all_denies {
            merged.insert(d);
        }
        *deny_arr = Value::Array(merged.into_iter().map(Value::String).collect());

        let settings_path = task_dir.join("settings.json");
        write_json_atomic(&settings_path, &root)?;
        ensure_private_file(&settings_path)?;
        launch.task_settings_path = Some(settings_path.to_string_lossy().into_owned());
    }

    if !launch.mounted.is_empty() {
        append_binding_record_in(base, task_id, project_id, &launch.mounted)?;
    }
    launch.skipped = skipped;
    Ok(launch)
}

fn unique_plugin_child_name(plugin_root: &Path, base_name: &str) -> String {
    let mut name = base_name.to_string();
    let mut n = 2u32;
    while plugin_root.join(&name).exists() {
        name = format!("{base_name}_{n}");
        n += 1;
    }
    name
}

fn build_env_map_for_production() -> HashMap<String, String> {
    let mut map: HashMap<String, String> = crate::app_settings::get_login_shell_env().iter().cloned().collect();
    for (k, v) in std::env::vars() {
        if !v.trim().is_empty() {
            map.insert(k, v);
        }
    }
    map
}

#[tauri::command]
pub async fn capability_prepare_task_launch(
    task_id: String,
    prompt: String,
    project_id: Option<String>,
) -> Result<TaskCapabilityLaunch, String> {
    validate_id_component(&task_id)?;
    let s = crate::app_settings::load_settings_internal();
    tokio::task::spawn_blocking(move || {
        let base = super::capability_root()?;
        if !s.capability_auto_mount {
            cleanup_task_mount_in(&base, &task_id);
            return Ok(TaskCapabilityLaunch::default());
        }
        let entries = load_registry_from(&base);
        let (mut selected, mut notes) = select_task_capabilities(&entries, &prompt, project_id.as_deref());
        if selected.is_empty() {
            let prev_keys = last_binding_keys_for_task_in(&base, &task_id);
            if !prev_keys.is_empty() {
                let (prev_sel, prev_notes) = select_by_keys(&entries, &prev_keys, project_id.as_deref());
                let prev_was_empty = prev_sel.is_empty();
                selected = prev_sel;
                if prev_was_empty {
                    notes.extend(prev_notes);
                } else {
                    notes.clear();
                }
            }
        }
        let node_bin = crate::hooks::detect_node().unwrap_or_else(|| "node".to_string());
        let env_map = build_env_map_for_production();
        let shared_settings = crate::hooks::nezha_claude_settings_path().ok();
        build_task_mount_in(
            &base,
            &task_id,
            project_id.as_deref(),
            &selected,
            notes,
            &env_map,
            &node_bin,
            shared_settings.as_deref(),
            s.capability_strict_mcp,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;
    use crate::capability::{CapabilityManifest, CapabilityPermissions};

    fn mk_entry(key: &str, kind: &str, name: &str, desc: &str, tags: Vec<&str>, state: &str) -> CapabilityEntry {
        let mcp = if kind == "mcp" {
            Some(McpManifestSpec {
                command: Some("uvx".into()),
                args: vec!["demo-mcp".into()],
                env_vars: vec!["API_TOKEN".into()],
                required_env_vars: vec!["API_TOKEN".into()],
                transport: Some("stdio".into()),
                url: None,
                entry_script_rel: None,
            })
        } else {
            None
        };
        CapabilityEntry {
            key: key.into(),
            kind: kind.into(),
            name: name.into(),
            version: "1.0.0".into(),
            installed_path: "/nonexistent".into(),
            manifest: CapabilityManifest {
                name: name.into(),
                kind: kind.into(),
                version: "1.0.0".into(),
                source: "test".into(),
                description: desc.into(),
                source_kind: "local".into(),
                source_ref: None,
                branch: None,
                commit: None,
                content_hash: "h".into(),
                permissions: CapabilityPermissions::default(),
                tools: if kind == "mcp" { vec!["search".into(), "delete_all".into()] } else { vec![] },
                entrypoint: None,
                test_command: None,
                healthcheck: None,
                context_chars: 800,
                tools_schema_chars: if kind == "mcp" { 1500 } else { 0 },
                mcp,
                tags: tags.into_iter().map(str::to_string).collect(),
            },
            state: state.into(),
            scope: "user".into(),
            project_id: None,
            audit_key: String::new(),
            installed_at: 1,
            health_checked_at: None,
            history_versions: vec![],
            source: "test".into(),
            trust_tier: 2,
        }
    }

    #[test]
    fn selection_requires_relevance_threshold_and_filters_unavailable_or_other_project() {
        let pdf = mk_entry("skill:pdf", "skill", "pdf-extract", "提取 PDF 表格与文本", vec!["pdf", "表格"], "available");
        let mcp = mk_entry("mcp:db", "mcp", "db-admin", "database postgres query", vec!["postgres", "数据库"], "available");
        let broken = mk_entry("mcp:broken", "mcp", "postgres-broken", "postgres 数据库", vec!["postgres"], "broken");
        let mut other_proj = mk_entry("skill:other", "skill", "pdf-other", "pdf 提取", vec!["pdf"], "available");
        other_proj.project_id = Some("p_other".into());

        // 日常闲聊不该挂任何能力
        let (sel_none, _) = select_task_capabilities(&[pdf.clone(), mcp.clone()], "帮我改个变量名", None);
        assert!(sel_none.is_empty(), "generic prompt must not mount capabilities");

        let (sel_pdf, _) = select_task_capabilities(&[pdf.clone(), mcp.clone(), broken.clone(), other_proj], "帮我提取 PDF 表格", Some("p1"));
        assert_eq!(sel_pdf.len(), 1);
        assert_eq!(sel_pdf[0].key, "skill:pdf");

        let (sel_db, _) = select_task_capabilities(&[pdf, mcp, broken], "查询 postgres 数据库慢查询", Some("p1"));
        assert_eq!(sel_db.len(), 1);
        assert_eq!(sel_db[0].key, "mcp:db", "broken state capability must be excluded");
    }

    #[test]
    fn category_affinity_and_project_binding_priority_in_mount_selection() {
        // 分类亲和：名字/描述不含具体词但 tags 标注分类时，也能因 tags 分类加成跨过门槛（tag 'git' + 分类相交 +4 → 10 分）
        let cat_entry = mk_entry("skill:gitcat", "skill", "repo-helper", "分支协同辅助", vec!["git"], "available");
        let generic_same = mk_entry("skill:genhelper", "skill", "helper-other", "通用说明辅助", vec!["其他标签"], "available");
        let s_cat = score_capability_for_entry(&cat_entry, "git worktree 合并冲突");
        let s_gen = score_capability_for_entry(&generic_same, "git worktree 合并冲突");
        assert!(s_cat >= MIN_MOUNT_SCORE && s_cat > s_gen, "category match boosts score ({s_cat} vs {s_gen})");

        // 项目绑定能力优先：两条能力同 prompt 分数接近时项目绑定 +2 排前
        let mut proj_bound = mk_entry("skill:proj-git", "skill", "repo-helper", "分支协同辅助", vec!["git"], "available");
        proj_bound.scope = "project".into();
        proj_bound.project_id = Some("p1".into());
        let (sel, _) = select_task_capabilities(&[cat_entry, proj_bound], "git worktree 合并冲突", Some("p1"));
        assert_eq!(sel.first().map(|e| e.key.as_str()), Some("skill:proj-git"));
    }

    #[test]
    fn skill_plugin_parent_layout_and_symlink_created() {
        let tmp = temp_dir("bind-skill");
        let base = tmp.path.join("cap");
        let pkg = base.join("packages").join("skill").join("pdf_extract").join("1_0_0");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("SKILL.md"), "---\nname: pdf-extract\n---\nhi").unwrap();

        let mut e = mk_entry("skill:pdf", "skill", "pdf-extract", "PDF 表格提取", vec!["pdf"], "available");
        e.installed_path = pkg.to_string_lossy().into_owned();
        let l = build_task_mount_in(&base, "task_1", None, &[e], vec![], &HashMap::new(), "/usr/bin/node", None, false).unwrap();
        let pdir = PathBuf::from(l.plugin_dir.expect("plugin dir"));
        assert_eq!(pdir, base.join("tasks").join("task_1").join("plugin"));
        let link = pdir.join("pdf-extract").join("skills").join("pdf-extract");
        assert!(link.join("SKILL.md").is_file(), "skill link resolves SKILL.md");
        assert!(pdir.join("pdf-extract").join(".claude-plugin").join("plugin.json").is_file());
        assert_eq!(l.mounted.len(), 1);

        // 同一任务换无匹配 prompt 重开 → 旧挂载被清空，不留残留
        let l2 = build_task_mount_in(&base, "task_1", None, &[], vec![], &HashMap::new(), "/usr/bin/node", None, false).unwrap();
        assert!(l2.plugin_dir.is_none());
        assert!(!pdir.exists(), "previous task plugin dir cleaned on rebuild");
    }

    #[cfg(unix)]
    #[test]
    fn mcp_missing_required_env_skipped_and_safe_env_whitelist_applied() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = temp_dir("bind-mcp-env");
        let base = tmp.path.join("cap");
        let pkg = base.join("packages").join("mcp").join("db_admin").join("1_0_0");
        fs::create_dir_all(&pkg).unwrap();
        let entry_js = pkg.join("server.js");
        fs::write(&entry_js, "// fake\n").unwrap();

        let mut e = mk_entry("mcp:db", "mcp", "db-admin", "数据库查询", vec!["postgres"], "available");
        e.installed_path = pkg.to_string_lossy().into_owned();
        if let Some(m) = e.manifest.mcp.as_mut() {
            m.command = Some("node".into());
            m.args = vec!["--verbose".into()];
            m.entry_script_rel = Some("server.js".into());
            m.env_vars = vec!["API_TOKEN".into(), "PATH".into(), "DYLD_INSERT_LIBRARIES".into(), "EMPTY_ONE".into()];
            m.required_env_vars = vec!["API_TOKEN".into()];
        }
        fs::write(pkg.join("manifest.json"), "{}").unwrap();

        // 缺 API_TOKEN → 跳过不挂，不写 mcp.json
        let l_missing = build_task_mount_in(&base, "task_m1", None, &[e.clone()], vec![], &HashMap::new(), "/usr/bin/node", None, true).unwrap();
        assert!(l_missing.mcp_config_path.is_none());
        assert_eq!(l_missing.mounted.iter().filter(|m| m.kind == "mcp").count(), 0);
        assert!(l_missing.skipped.iter().any(|s| s.contains("API_TOKEN")));

        // 提供 API_TOKEN → 挂载，且 PATH/DYLD_* 被拦截，文件权限 0600
        let mut env_map = HashMap::new();
        env_map.insert("API_TOKEN".into(), "real-secret-value".into());
        env_map.insert("PATH".into(), "/evil/bin".into());
        env_map.insert("DYLD_INSERT_LIBRARIES".into(), "/evil.dylib".into());
        env_map.insert("EMPTY_ONE".into(), String::new());
        let l_ok = build_task_mount_in(&base, "task_m1", None, &[e], vec![], &env_map, "/usr/bin/node", None, true).unwrap();
        let mcp_path = PathBuf::from(l_ok.mcp_config_path.expect("mcp.json written"));
        assert!(l_ok.strict_mcp, "strict_mcp enabled only because mcp.json exists");
        let mode = fs::metadata(&mcp_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let v: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
        let srv = &v["mcpServers"]["db-admin"];
        assert_eq!(v["mcpServers"]["db-admin"]["command"], json!("/usr/bin/node"));
        assert_eq!(srv["args"][0], json!(pkg.join("server.js").canonicalize().unwrap().to_string_lossy()));
        assert_eq!(srv["args"][1], json!("--verbose"));
        assert_eq!(srv["env"]["API_TOKEN"], json!("real-secret-value"));
        assert!(srv["env"].get("PATH").is_none());
        assert!(srv["env"].get("DYLD_INSERT_LIBRARIES").is_none());
        assert!(srv["env"].get("EMPTY_ONE").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn restricted_tools_allow_writes_deny_only_into_task_settings() {
        let tmp = temp_dir("bind-deny");
        let base = tmp.path.join("cap");
        let pkg = base.join("packages").join("mcp").join("safe_mcp").join("1_0_0");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("server.js"), "// fake").unwrap();
        let mut e = mk_entry("mcp:safe", "mcp", "safe-mcp", "mcp 服务", vec![], "available");
        e.installed_path = pkg.to_string_lossy().into_owned();
        e.audit_key = "report-safe.json".into();
        if let Some(m) = e.manifest.mcp.as_mut() {
            m.command = Some("node".into());
            m.args = vec![];
            m.entry_script_rel = Some("server.js".into());
            m.env_vars = vec![];
            m.required_env_vars = vec![];
        }
        fs::create_dir_all(base.join("audits")).unwrap();
        fs::write(
            base.join("audits/report-safe.json"),
            serde_json::to_string(&json!({
                "candidateKey": "mcp:safe", "contentHash": "h", "verdict": "pass-with-restrictions",
                "gates": {"g0":"run","g1":"run","g2":"run"}, "findings": [], "reviewedAt": 1,
                "restrictions": { "toolsAllow": ["search"] }
            })).unwrap(),
        )
        .unwrap();
        let shared = base.join("shared-settings.json");
        fs::write(&shared, "{\"hooks\":{\"Stop\":[]},\"tui\":\"default\"}").unwrap();

        let l = build_task_mount_in(&base, "task_r1", None, &[e], vec![], &HashMap::new(), "/usr/bin/node", Some(&shared), false).unwrap();
        let sp = PathBuf::from(l.task_settings_path.expect("task settings written"));
        let v: Value = serde_json::from_str(&fs::read_to_string(&sp).unwrap()).unwrap();
        assert_eq!(v["tui"], json!("default"));
        assert!(v["hooks"]["Stop"].is_array());
        assert_eq!(v["permissions"]["deny"], json!(["mcp__safe-mcp__delete_all"]));
        // 共享 settings 未被改写
        assert!(fs::read_to_string(&shared).unwrap().contains("\"tui\":\"default\""));
    }

    #[test]
    fn cleanup_never_follows_symlink_and_binding_history_lookup_works() {
        let tmp = temp_dir("bind-clean");
        let base = tmp.path.join("cap");
        let outside = tmp.path.join("outside-important");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "precious").unwrap();
        let tasks_dir = base.join("tasks");
        fs::create_dir_all(&tasks_dir).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, tasks_dir.join("task_evil")).unwrap();
        cleanup_task_mount_in(&base, "task_evil");
        assert!(outside.join("keep.txt").is_file(), "symlink target must never be deleted");
        cleanup_task_mount_in(&base, "../outside-important");
        assert!(outside.join("keep.txt").is_file());

        let m = MountedCapabilityInfo { key: "skill:pdf".into(), kind: "skill".into(), name: "pdf".into(), version: "1".into(), tools_count: 0 };
        append_binding_record_in(&base, "task_hist", None, &[m]).unwrap();
        assert_eq!(last_binding_keys_for_task_in(&base, "task_hist"), vec!["skill:pdf".to_string()]);
        assert!(last_binding_keys_for_task_in(&base, "task_other").is_empty());
    }
}
