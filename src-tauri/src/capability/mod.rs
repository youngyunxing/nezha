//! 能力与 Skill/MCP 自给闭环模块（详见 `docs/autonomy-architecture.md` §6 与 `docs/capability-loop-requirements.md`）。
//! 与 Tauri ACL 目录 `src-tauri/capabilities/` 完全无关。落盘统一在 `~/.nezha/capability/`。

pub(crate) mod audit;
pub(crate) mod bindings;
pub(crate) mod catalog;
pub(crate) mod discover;
pub(crate) mod g0_rules;
pub(crate) mod generate;
pub(crate) mod github;
pub(crate) mod install;
pub(crate) mod policy;
pub(crate) mod sandbox;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::autonomy::store::{ensure_private_dir, read_json_from, write_json_atomic};

pub(crate) fn registry_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

/// 目录名/文件名安全片段（包名可能含 `@scope/name` 等字符）。
pub(crate) fn safe_file_part(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() { "pkg".to_string() } else { trimmed.chars().take(80).collect() }
}

pub(crate) fn capability_root() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let dir = home.join(".nezha").join("capability");
    ensure_private_dir(&dir)?;
    Ok(dir)
}


/// 包内 `manifest.json` 结构（绝不把真实密钥 env 值存进 manifest；MCP 只存 `env_vars` 变量名列表，启动任务时才从登录 shell 环境解析到 0600 task mcp.json）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct McpManifestSpec {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env_vars: Vec<String>,
    #[serde(default)]
    pub required_env_vars: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 本地已审 JS 入口相对包目录（`installedPath`）的路径（如 `package/dist/index.js`）；有值时运行期用 `node <installedPath>/<entryScriptRel>` 启动而非 `npx -y`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_script_rel: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityPermissions {
    #[serde(default)]
    pub fs_read: Vec<String>,
    #[serde(default)]
    pub fs_write: Vec<String>,
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub shell: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityManifest {
    pub name: String,
    pub kind: String,
    pub version: String,
    pub source: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub content_hash: String,
    #[serde(default)]
    pub permissions: CapabilityPermissions,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healthcheck: Option<String>,
    #[serde(default)]
    pub context_chars: usize,
    #[serde(default)]
    pub tools_schema_chars: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpManifestSpec>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AuditFinding {
    pub rule_id: String,
    pub severity: String,
    pub category: String,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    pub rationale: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct AuditRestrictions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_allow: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AuditGates {
    pub g0: String,
    pub g1: String,
    pub g2: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AuditReport {
    pub candidate_key: String,
    pub content_hash: String,
    pub verdict: String,
    pub gates: AuditGates,
    pub findings: Vec<AuditFinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restrictions: Option<AuditRestrictions>,
    pub reviewed_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_model: Option<String>,
    #[serde(default)]
    pub unreviewed: bool,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub file_count: usize,
    #[serde(default)]
    pub binary_file_count: usize,
    #[serde(default)]
    pub context_chars: usize,
    #[serde(default)]
    pub hard_reject: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityEntry {
    pub key: String,
    pub kind: String,
    pub name: String,
    pub version: String,
    pub installed_path: String,
    pub manifest: CapabilityManifest,
    pub state: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub audit_key: String,
    pub installed_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_checked_at: Option<i64>,
    #[serde(default)]
    pub history_versions: Vec<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub trust_tier: u8,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityRegistryFile {
    #[serde(default = "default_v1")]
    pub v: u32,
    #[serde(default)]
    pub entries: Vec<CapabilityEntry>,
}

fn default_v1() -> u32 {
    1
}

pub(crate) fn registry_file_path(base: &Path) -> PathBuf {
    base.join("index.json")
}

pub(crate) fn load_registry_from(base: &Path) -> Vec<CapabilityEntry> {
    read_json_from(&registry_file_path(base), CapabilityRegistryFile::default()).entries
}

pub(crate) fn save_registry_to(base: &Path, entries: &[CapabilityEntry]) -> Result<(), String> {
    let file = CapabilityRegistryFile { v: 1, entries: entries.to_vec() };
    write_json_atomic(&registry_file_path(base), &file)
}


/// 保留 `audits/` 报告读写的小锁（供多线程读取一致）。
pub(crate) fn audit_store_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    #[test]
    fn registry_roundtrip_and_safe_filename() {
        let tmp = temp_dir("cap-registry");
        assert!(load_registry_from(&tmp.path).is_empty());
        let entry = CapabilityEntry {
            key: "skill:demo".into(),
            kind: "skill".into(),
            name: "demo".into(),
            version: "0.1.0".into(),
            installed_path: tmp.path.join("packages").to_string_lossy().into_owned(),
            manifest: CapabilityManifest {
                name: "demo".into(), kind: "skill".into(), version: "0.1.0".into(),
                source: "local".into(), commit: None, content_hash: "abc".into(),
                permissions: CapabilityPermissions::default(), tools: vec![], entrypoint: None,
                test_command: None, healthcheck: None, context_chars: 100, tools_schema_chars: 0,
                mcp: None, tags: vec![],
                description: String::new(), source_kind: String::new(), source_ref: None, branch: None,
            },
            state: "available".into(),
            scope: "user".into(),
            project_id: None,
            audit_key: "skill-demo.json".into(),
            installed_at: 100,
            health_checked_at: None,
            history_versions: vec!["0.1.0".into()],
            source: "local".into(),
            trust_tier: 4,
        };
        let raw = serde_json::to_string_pretty(&serde_json::json!({ "v": 1, "entries": [entry.clone()] })).unwrap();
        std::fs::write(registry_file_path(&tmp.path), raw).unwrap();
        assert_eq!(load_registry_from(&tmp.path), vec![entry]);
        assert_eq!(safe_file_part("@scope/name 2.0"), "scope_name_2_0");
    }
}
