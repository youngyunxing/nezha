//! 模型路由与 CC Switch 对接（调度层）：ModelProfile / ModelPolicy 存 `~/.nezha/models.json`。
//! 边界：只读白名单字段，不读任何 token / `settings_config` / `contract.key`，不改
//! `~/.claude/settings.json`。传参时 `--model` 与 `CLAUDE_CODE_SUBAGENT_MODEL` 统一经
//! `model_cli_arg`（`oneM=true` 时拼 `[1m]` 后缀，S0 G0.4 实测客户端拿 1M 窗口、代理剥后缀路由）。

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::autonomy::store::{truncate_chars, write_json_atomic};

const DEFAULT_FAST_UP_TO_DIFFICULTY: u32 = 3;
const DEFAULT_DEEP_AT_DIFFICULTY: u32 = 4;

fn default_true() -> bool {
    true
}
fn default_max_depth() -> u32 {
    1
}
fn default_max_subtasks() -> u32 {
    4
}
fn default_fast_up() -> u32 {
    DEFAULT_FAST_UP_TO_DIFFICULTY
}
fn default_deep_at() -> u32 {
    DEFAULT_DEEP_AT_DIFFICULTY
}

// ── 数据类型（TS 对应在 src/types.ts） ─────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelProfile {
    pub id: String,
    pub label: String,
    pub provider: String,
    #[serde(default, rename = "oneM")]
    pub one_m: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_tier: Option<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_probe_error: Option<String>,
}

impl ModelProfile {
    fn simple(id: String, label: String, provider: String, one_m: bool, source: &str) -> Self {
        Self {
            id,
            label,
            provider,
            one_m,
            context_window: Some(if one_m { 1_000_000 } else { 200_000 }),
            supports_tools: Some(true),
            supports_vision: None,
            cost_tier: None,
            source: source.to_string(),
            verified_at: None,
            last_probe_error: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TierMap {
    pub fast: String,
    pub standard: String,
    pub deep: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoleMap {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Thresholds {
    #[serde(default = "default_fast_up")]
    pub fast_up_to_difficulty: u32,
    #[serde(default = "default_deep_at")]
    pub deep_at_difficulty: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            fast_up_to_difficulty: DEFAULT_FAST_UP_TO_DIFFICULTY,
            deep_at_difficulty: DEFAULT_DEEP_AT_DIFFICULTY,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelPolicy {
    #[serde(default)]
    pub tiers: TierMap,
    #[serde(default)]
    pub roles: RoleMap,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallbacks: Option<HashMap<String, String>>,
    #[serde(default)]
    pub thresholds: Thresholds,
    #[serde(default = "default_true")]
    pub review_cross_model: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_deep_limit: Option<u32>,
    #[serde(default = "default_max_depth")]
    pub max_delegation_depth: u32,
    #[serde(default = "default_max_subtasks")]
    pub max_subtasks: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_task_cost_usd: Option<f64>,
}

impl Default for ModelPolicy {
    fn default() -> Self {
        Self {
            tiers: TierMap::default(),
            roles: RoleMap {
                router: Some("fast".to_string()),
                planner: Some("deep".to_string()),
                reviewer: Some("deep".to_string()),
                subagent: Some("fast".to_string()),
            },
            fallbacks: None,
            thresholds: Thresholds::default(),
            review_cross_model: true,
            daily_deep_limit: None,
            max_delegation_depth: 1,
            max_subtasks: 4,
            max_task_cost_usd: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ModelsFile {
    #[serde(default)]
    pub profiles: Vec<ModelProfile>,
    #[serde(default)]
    pub policy: ModelPolicy,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ModelsState {
    pub profiles: Vec<ModelProfile>,
    pub policy: ModelPolicy,
    pub proxy_healthy: bool,
    pub stack_mode_active: bool,
    pub base_url: String,
    pub cc_switch_auto_import_error: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ModelProbeResult {
    pub model_id: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub error: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AddManualModelInput {
    pub id: String,
    #[serde(default)]
    pub one_m: Option<bool>,
    #[serde(default)]
    pub label: Option<String>,
}

// ── 纯函数：参数安全、id 归一、角色与档位解析 ─────────────────────────────────

pub(crate) fn is_safe_model_arg(s: &str) -> bool {
    !s.is_empty()
        && s == s.trim()
        && !s.starts_with('-')
        && s.chars().count() <= 200
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub(crate) fn normalize_model_id(
    raw: &str,
    default_one_m: bool,
) -> Result<(String, bool), String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("model id must not be empty".to_string());
    }
    let (base, one_m) = match t.strip_suffix("[1m]") {
        Some(b) => (b, true),
        None => (t, default_one_m),
    };
    if !is_safe_model_arg(base) {
        return Err(format!("unsafe model id: {base:?}"));
    }
    Ok((base.to_string(), one_m))
}

pub(crate) fn cli_arg_for_id(id: &str, one_m: bool) -> Option<String> {
    let base = id.strip_suffix("[1m]").unwrap_or(id);
    if !is_safe_model_arg(base) {
        return None;
    }
    let candidate = if one_m {
        format!("{base}[1m]")
    } else {
        base.to_string()
    };
    if is_safe_model_arg(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

pub(crate) fn model_cli_arg(profile: &ModelProfile) -> Option<String> {
    cli_arg_for_id(&profile.id, profile.one_m)
}

/// 根据基础 modelId 和 profiles 列表解析实际传给 `--model` 的字符串（含 oneM 的 `[1m]` 后缀）。
/// 查不到 profile 时保守使用归一后的原 id（不臆造 oneM）。
pub(crate) fn cli_arg_for_model_id(
    model_id: &str,
    profiles: &[ModelProfile],
) -> Option<String> {
    let (base, explicit_one_m) = normalize_model_id(model_id, false).ok()?;
    if let Some(p) = profiles.iter().find(|p| p.id == base) {
        model_cli_arg(p)
    } else {
        cli_arg_for_id(&base, explicit_one_m)
    }
}

/// 组装 `--model` 参数列表（供 `pty.rs` 使用，纯函数易单测）。
pub(crate) fn model_args(cli_model_arg: Option<&str>) -> Vec<String> {
    cli_model_arg
        .filter(|s| is_safe_model_arg(s))
        .map(|s| vec!["--model".to_string(), s.to_string()])
        .unwrap_or_default()
}

fn tier_value<'a>(tiers: &'a TierMap, name: &str) -> Option<&'a str> {
    match name {
        "fast" => Some(tiers.fast.as_str()),
        "standard" => Some(tiers.standard.as_str()),
        "deep" => Some(tiers.deep.as_str()),
        _ => None,
    }
}

/// 解析某角色的具体 ModelProfile：
/// - `roles[role]` 为 `None`（未设置）→ 用该角色的默认档位（router/subagent→fast，planner/reviewer→deep，其余 standard）；
/// - `roles[role]` 为显式空串 `Some("")` → 返回 `None`（用户显式关闭该角色模型覆盖，如子代理不注入 env）；
/// - 值为档位名则查 `tiers`，否则视为 profile id（兼容带 `[1m]`）；
/// - 找不到对应 profile 时按 `tiers.standard` → `tiers.fast` → `None` 回落；
/// - `reviewer` 且 `reviewCrossModel` 时若与 `current_executor_id` 相同则尝试换其它可用 profile。
pub(crate) fn resolve_profile_for_role(
    policy: &ModelPolicy,
    role: &str,
    profiles: &[ModelProfile],
    current_executor_id: Option<&str>,
) -> Option<ModelProfile> {
    let role_value = match role {
        "router" => policy.roles.router.as_ref(),
        "planner" => policy.roles.planner.as_ref(),
        "reviewer" => policy.roles.reviewer.as_ref(),
        "subagent" => policy.roles.subagent.as_ref(),
        _ => None,
    };
    if let Some(rv) = role_value {
        if rv.trim().is_empty() {
            return None;
        }
    }
    let default_tier = match role {
        "router" | "subagent" => "fast",
        "planner" | "reviewer" => "deep",
        _ => "standard",
    };
    let raw_ref = role_value
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_tier);
    let target_tier_or_id = match raw_ref {
        "fast" => policy.tiers.fast.as_str(),
        "standard" => policy.tiers.standard.as_str(),
        "deep" => policy.tiers.deep.as_str(),
        other => other.strip_suffix("[1m]").unwrap_or(other),
    };

    let find_by_id = |id: &str| {
        if id.is_empty() || !is_safe_model_arg(id) {
            None
        } else {
            profiles.iter().find(|p| p.id == id).cloned()
        }
    };

    let mut found = find_by_id(target_tier_or_id);
    if found.is_none() {
        for fallback_tier in ["standard", "fast"] {
            if let Some(v) = tier_value(&policy.tiers, fallback_tier) {
                if let Some(p) = find_by_id(v) {
                    found = Some(p);
                    break;
                }
            }
        }
    }

    if role == "reviewer" && policy.review_cross_model {
        if let (Some(cur), Some(p)) = (current_executor_id, found.as_ref()) {
            if p.id == cur {
                if let Some(alt) = profiles
                    .iter()
                    .find(|alt| alt.id != cur && alt.supports_tools != Some(false))
                {
                    found = Some(alt.clone());
                }
            }
        }
    }
    found
}

/// `switchedInSession` 判断辅助：剥 `[1m]` 后不同基础模型数 > 1 才算会话内切过模型。
pub(crate) fn has_model_switch(models: &[String]) -> bool {
    let mut bases: Vec<&str> = Vec::new();
    for m in models {
        let b = m.strip_suffix("[1m]").unwrap_or(m);
        if !bases.contains(&b) {
            bases.push(b);
        }
    }
    bases.len() > 1
}

pub(crate) fn subagent_env_for_policy(
    policy: &ModelPolicy,
    profiles: &[ModelProfile],
) -> Option<String> {
    resolve_profile_for_role(policy, "subagent", profiles, None)
        .and_then(|p| model_cli_arg(&p))
        .filter(|s| is_safe_model_arg(s))
}

/// 首次无 `models.json` 时按候选动态生成默认 policy（不写死具体模型名）。
pub(crate) fn default_policy_for_candidates(profiles: &[ModelProfile]) -> ModelPolicy {
    let usable: Vec<&ModelProfile> = profiles
        .iter()
        .filter(|p| p.supports_tools != Some(false))
        .collect();
    let fast_profile = usable
        .iter()
        .find(|p| p.provider == "ollama")
        .copied()
        .or_else(|| usable.first().copied());
    let fast_id = fast_profile.map(|p| p.id.clone()).unwrap_or_default();
    let standard_id = fast_id.clone();
    let deep_id = usable
        .iter()
        .find(|p| {
            p.id != fast_id
                && fast_profile
                    .map(|fp| fp.provider != p.provider)
                    .unwrap_or(true)
        })
        .map(|p| p.id.clone())
        .unwrap_or_else(|| fast_id.clone());

    let mut policy = ModelPolicy::default();
    policy.tiers = TierMap {
        fast: fast_id,
        standard: standard_id,
        deep: deep_id,
    };
    policy
}

pub(crate) fn normalize_policy(mut policy: ModelPolicy) -> ModelPolicy {
    let clean_tier = |s: &str| {
        let t = s.trim().strip_suffix("[1m]").unwrap_or(s.trim());
        if t.is_empty() || is_safe_model_arg(t) {
            t.to_string()
        } else {
            String::new()
        }
    };
    policy.tiers = TierMap {
        fast: clean_tier(&policy.tiers.fast),
        standard: clean_tier(&policy.tiers.standard),
        deep: clean_tier(&policy.tiers.deep),
    };
    if policy.thresholds.fast_up_to_difficulty >= policy.thresholds.deep_at_difficulty {
        policy.thresholds = Thresholds::default();
    }
    for r in [
        &mut policy.roles.router,
        &mut policy.roles.planner,
        &mut policy.roles.reviewer,
        &mut policy.roles.subagent,
    ] {
        if let Some(v) = r.as_mut() {
            let t = v.trim().to_string();
            if t.is_empty() {
                // 显式 Some("") = 关闭该角色覆盖，必须保留不能被改成 None（None 会走角色默认）
                *v = String::new();
            } else if !is_safe_model_arg(&t) {
                *r = None;
            } else {
                *v = t;
            }
        }
    }
    policy
}

pub(crate) fn merge_profiles(
    saved: &[ModelProfile],
    discovered: &[ModelProfile],
) -> Vec<ModelProfile> {
    let mut out: Vec<ModelProfile> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for s in saved {
        if ids.contains(&s.id) {
            continue;
        }
        let chosen = if s.source == "manual" {
            s.clone()
        } else if let Some(d) = discovered.iter().find(|d| d.id == s.id) {
            let mut merged = d.clone();
            if merged.verified_at.is_none() {
                merged.verified_at = s.verified_at;
            }
            if merged.last_probe_error.is_none() {
                merged.last_probe_error = s.last_probe_error.clone();
            }
            merged
        } else {
            s.clone()
        };
        ids.push(chosen.id.clone());
        out.push(chosen);
    }
    for d in discovered {
        if !ids.contains(&d.id) {
            ids.push(d.id.clone());
            out.push(d.clone());
        }
    }
    out
}

pub(crate) fn add_manual_profile_to(
    file: &mut ModelsFile,
    input: &AddManualModelInput,
) -> Result<ModelProfile, String> {
    let default_one_m = input.one_m.unwrap_or(false);
    let (base_id, one_m) = normalize_model_id(&input.id, default_one_m)?;
    let label = input
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| derive_short_label(&base_id));
    let provider = extract_stack_key_from_aggregate_id(&base_id).unwrap_or_else(|| "manual".to_string());
    let profile = ModelProfile::simple(base_id.clone(), label, provider, one_m, "manual");
    if let Some(existing) = file.profiles.iter_mut().find(|p| p.id == base_id) {
        *existing = profile.clone();
    } else {
        file.profiles.push(profile.clone());
    }
    Ok(profile)
}

fn extract_stack_key_from_aggregate_id(id: &str) -> Option<String> {
    let rest = id.strip_prefix("ccs-claude-")?;
    let key = rest.split("--").next()?.trim();
    if key.is_empty() {
        None
    } else {
        Some(key.to_string())
    }
}

fn derive_short_label(id: &str) -> String {
    if let Some(rest) = id.strip_prefix("ccs-claude-") {
        if let Some((key, model)) = rest.split_once("--") {
            if !key.is_empty() && !model.is_empty() {
                return format!("{key} · {model}");
            }
        }
    }
    id.to_string()
}

// ── CC Switch 与 settings.json 只读白名单解析（纯函数 + 薄 IO） ─────────────────

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct StackState {
    pub mode: String,
    pub keys: HashMap<String, String>,
}

#[derive(Deserialize, Default)]
struct LiveRoot {
    #[serde(default)]
    apps: HashMap<String, LiveApp>,
}
#[derive(Deserialize, Default)]
struct LiveApp {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    stack: Option<LiveStack>,
}
#[derive(Deserialize, Default)]
struct LiveStack {
    #[serde(default)]
    keys: HashMap<String, String>,
}

pub(crate) fn parse_live_state(raw: &str) -> StackState {
    let parsed: LiveRoot = serde_json::from_str(raw).unwrap_or_default();
    if let Some(app) = parsed.apps.get("claude") {
        StackState {
            mode: app.mode.clone().unwrap_or_default(),
            keys: app
                .stack
                .as_ref()
                .map(|s| s.keys.clone())
                .unwrap_or_default(),
        }
    } else {
        StackState::default()
    }
}

#[derive(Deserialize)]
struct ProviderSqlRow {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    stack_models: Option<String>,
    #[serde(default)]
    api_format: Option<String>,
}

/// 解析 `sqlite3 -readonly -json` 输出（已用 `json_extract` 限定只含 4 个白名单列）构造聚合候选。
/// 只保留 `stack_keys` 值集合内的 provider，`apiFormat` 非 anthropic 时跳过；只解析 `stack_models` 列。
pub(crate) fn build_stack_profiles(
    stack_keys: &HashMap<String, String>,
    rows_json: &str,
) -> Vec<ModelProfile> {
    let rows: Vec<ProviderSqlRow> = serde_json::from_str(rows_json).unwrap_or_default();
    let mut out: Vec<ModelProfile> = Vec::new();
    for row in rows {
        let provider_id = row.id.trim();
        let Some((stack_key, _)) = stack_keys
            .iter()
            .find(|(_, pid)| pid.as_str() == provider_id)
        else {
            continue;
        };
        if let Some(fmt) = row.api_format.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if fmt != "anthropic" {
                continue;
            }
        }
        let Some(sm_raw) = row.stack_models.as_deref() else {
            continue;
        };
        let Ok(Value::Array(models)) = serde_json::from_str::<Value>(sm_raw) else {
            continue;
        };
        for item in models {
            let Some(model_name) = item
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && is_safe_model_arg(s))
            else {
                continue;
            };
            let one_m = item.get("oneM").and_then(Value::as_bool).unwrap_or(false);
            let id = format!("ccs-claude-{stack_key}--{model_name}");
            if out.iter().any(|p: &ModelProfile| p.id == id) {
                continue;
            }
            out.push(ModelProfile::simple(
                id,
                format!("{} · {}", row.name.trim(), model_name),
                stack_key.clone(),
                one_m,
                "cc-switch-stack",
            ));
        }
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SafeClaudeEnv {
    pub base_url: String,
    pub default_models_with_hints: Vec<(String, Option<String>)>,
    pub subagent_model_raw: Option<String>,
}

/// 只按白名单键名读取 `settings.json` 的 `env`，绝不遍历 env 全表（从根上杜绝读到 token）。
pub(crate) fn parse_safe_claude_env(raw_settings_json: &str) -> SafeClaudeEnv {
    let Ok(root) = serde_json::from_str::<Value>(raw_settings_json) else {
        return SafeClaudeEnv::default();
    };
    let Some(env) = root.get("env").and_then(Value::as_object) else {
        return SafeClaudeEnv::default();
    };
    let get_str = |key: &str| {
        env.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let base_url = get_str("ANTHROPIC_BASE_URL").unwrap_or_default();
    let mut default_models_with_hints = Vec::new();
    for (model_key, name_key) in [
        ("ANTHROPIC_MODEL", ""),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME"),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME"),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME"),
        ("ANTHROPIC_DEFAULT_FABLE_MODEL", "ANTHROPIC_DEFAULT_FABLE_MODEL_NAME"),
    ] {
        if let Some(m) = get_str(model_key) {
            let hint = if name_key.is_empty() {
                None
            } else {
                get_str(name_key)
            };
            default_models_with_hints.push((m, hint));
        }
    }
    SafeClaudeEnv {
        base_url,
        default_models_with_hints,
        subagent_model_raw: get_str("CLAUDE_CODE_SUBAGENT_MODEL"),
    }
}

fn env_profiles_from_safe_env(env: &SafeClaudeEnv) -> Vec<ModelProfile> {
    let mut out: Vec<ModelProfile> = Vec::new();
    for (raw, hint) in &env.default_models_with_hints {
        if !raw.starts_with("ccs-claude-") {
            continue;
        }
        let Ok((base_id, one_m)) = normalize_model_id(raw, false) else {
            continue;
        };
        if out.iter().any(|p| p.id == base_id) {
            continue;
        }
        let label = hint
            .clone()
            .filter(|s| !s.is_empty())
            .map(|h| format!("{h}（别名默认）"))
            .unwrap_or_else(|| format!("别名默认 · {base_id}"));
        out.push(ModelProfile::simple(
            base_id,
            label,
            "settings-env".to_string(),
            one_m,
            "settings-env",
        ));
    }
    out
}

pub(crate) fn local_proxy_socket_addr(base_url: &str) -> Option<String> {
    let rest = base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))?;
    let authority = rest.split('/').next().unwrap_or("").trim();
    let authority = authority.split('@').next_back().unwrap_or(authority);
    let (host, port) = authority.rsplit_once(':')?;
    if !matches!(host, "127.0.0.1" | "localhost") {
        return None;
    }
    let port_num: u16 = port.parse().ok()?;
    Some(format!("{host}:{port_num}"))
}

pub(crate) fn is_local_proxy_healthy(base_url: &str, timeout: Duration) -> bool {
    let Some(addr_str) = local_proxy_socket_addr(base_url) else {
        return false;
    };
    let Ok(mut addrs) = addr_str.to_socket_addrs() else {
        return false;
    };
    addrs.any(|addr| TcpStream::connect_timeout(&addr, timeout).is_ok())
}

fn query_sqlite_providers(db_path: &Path, timeout: Duration) -> Result<String, String> {
    // 用 -json 输出 + SQL 内 json_extract 只取 stackModels/apiFormat 两列：
    // 1) sqlite3 3.51 默认文本模式会把控制字符（如 \x1f）转义成可见文本 ^_；
    // 2) 连整段 meta 都不拉出数据库，隐私白名单在 SQL 层就生效。
    let sql = "SELECT id, name, json_extract(meta, '$.stackModels') AS stack_models, json_extract(meta, '$.apiFormat') AS api_format FROM providers WHERE app_type = 'claude';";
    let mut child = Command::new("sqlite3")
        .arg("-readonly")
        .arg("-json")
        .arg(db_path)
        .arg(sql)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("sqlite3 unavailable: {e}"))?;

    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "sqlite3 stdout missing".to_string())?;
    let reader = thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout_pipe.read_to_string(&mut s);
        s
    });

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let _ = child.wait();
                    return Err("sqlite3 read-only query failed".to_string());
                }
                break;
            }
            Ok(None) => {
                if started.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("sqlite3 query timed out".to_string());
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("sqlite3 wait error: {e}"));
            }
        }
    }
    reader
        .join()
        .map_err(|_| "sqlite3 stdout reader failed".to_string())
}

fn models_json_path() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    Ok(home.join(".nezha").join("models.json"))
}

pub(crate) fn load_models_from(path: &Path) -> ModelsFile {
    let Ok(raw) = fs::read_to_string(path) else {
        return ModelsFile {
            profiles: Vec::new(),
            policy: ModelPolicy::default(),
        };
    };
    match serde_json::from_str::<ModelsFile>(&raw) {
        Ok(mut f) => {
            f.policy = normalize_policy(f.policy);
            f
        }
        Err(_) => ModelsFile {
            profiles: Vec::new(),
            policy: ModelPolicy::default(),
        },
    }
}

fn save_models_to(path: &Path, file: &ModelsFile) -> Result<(), String> {
    write_json_atomic(path, file)
}

pub(crate) fn load_models_internal() -> ModelsFile {
    models_json_path()
        .map(|p| load_models_from(&p))
        .unwrap_or_else(|_| ModelsFile {
            profiles: Vec::new(),
            policy: ModelPolicy::default(),
        })
}

// ── 启动任务时的模型解析（纯函数 + 薄读盘包装） ───────────────────────────────

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LaunchModelResolution {
    pub cli_model_arg: Option<String>,
    pub subagent_env: Option<String>,
    pub base_model_id: Option<String>,
    pub invalid_requested_model: bool,
}

pub(crate) fn build_launch_resolution(
    model_id: Option<&str>,
    file: &ModelsFile,
) -> LaunchModelResolution {
    let subagent_env = subagent_env_for_policy(&file.policy, &file.profiles);
    let requested = model_id.map(str::trim).filter(|s| !s.is_empty());
    match requested {
        None => LaunchModelResolution {
            cli_model_arg: None,
            subagent_env,
            base_model_id: None,
            invalid_requested_model: false,
        },
        Some(req) => {
            let cli = cli_arg_for_model_id(req, &file.profiles);
            match &cli {
                Some(_) => {
                    let base = normalize_model_id(req, false)
                        .map(|(b, _)| b)
                        .unwrap_or_else(|_| req.to_string());
                    LaunchModelResolution {
                        cli_model_arg: cli,
                        subagent_env,
                        base_model_id: Some(base),
                        invalid_requested_model: false,
                    }
                }
                None => LaunchModelResolution {
                    cli_model_arg: None,
                    subagent_env,
                    base_model_id: None,
                    invalid_requested_model: true,
                },
            }
        }
    }
}

pub(crate) fn resolve_for_task_launch(model_id: Option<&str>) -> LaunchModelResolution {
    let file = load_models_internal();
    build_launch_resolution(model_id, &file)
}

/// 辅助调用（任务命名、会话压缩）使用的 `fast` 档模型 CLI 参数。
/// 仅在 `models.json` 存在且配置了非空 `tiers.fast` 时返回 Some；否则 None（保持原行为不传 `--model`）。
pub(crate) fn fast_assist_model_arg() -> Option<String> {
    let path = models_json_path().ok()?;
    if !path.exists() {
        return None;
    }
    let file = load_models_from(&path);
    let fast_id = file.policy.tiers.fast.trim();
    if fast_id.is_empty() {
        return None;
    }
    file.profiles
        .iter()
        .find(|p| p.id == fast_id)
        .and_then(model_cli_arg)
        .filter(|s| is_safe_model_arg(s))
}

// ── Tauri 命令 ─────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn models_get_state() -> Result<ModelsState, String> {
    tokio::task::spawn_blocking(|| -> Result<ModelsState, String> {
        let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
        let cc_dir = home.join(".cc-switch");
        let live_raw = fs::read_to_string(cc_dir.join("live-state.json")).unwrap_or_default();
        let stack = parse_live_state(&live_raw);

        let mut import_error: Option<String> = None;
        let mut stack_profiles = Vec::new();
        if !stack.keys.is_empty() {
            match query_sqlite_providers(&cc_dir.join("cc-switch.db"), Duration::from_secs(2)) {
                Ok(rows) => stack_profiles = build_stack_profiles(&stack.keys, &rows),
                Err(e) => import_error = Some(e),
            }
        }

        let settings_raw =
            fs::read_to_string(home.join(".claude").join("settings.json")).unwrap_or_default();
        let safe_env = parse_safe_claude_env(&settings_raw);
        let env_profiles = env_profiles_from_safe_env(&safe_env);

        let mut discovered = stack_profiles;
        for ep in env_profiles {
            if !discovered.iter().any(|p| p.id == ep.id) {
                discovered.push(ep);
            }
        }

        let mpath = models_json_path()?;
        let existed = mpath.exists();
        let saved = load_models_from(&mpath);
        let (profiles, policy) = if !existed {
            let merged = merge_profiles(&saved.profiles, &discovered);
            let policy = default_policy_for_candidates(&merged);
            let file = ModelsFile {
                profiles: merged.clone(),
                policy: policy.clone(),
            };
            save_models_to(&mpath, &file)?;
            (merged, policy)
        } else {
            (merge_profiles(&saved.profiles, &discovered), saved.policy)
        };

        let proxy_healthy = is_local_proxy_healthy(&safe_env.base_url, Duration::from_secs(1));
        if !proxy_healthy && !safe_env.base_url.is_empty() {
            if let Some(addr) = local_proxy_socket_addr(&safe_env.base_url) {
                crate::telemetry::emit(
                    "model.proxy_unhealthy",
                    None,
                    None,
                    None,
                    "host",
                    serde_json::json!({"host": addr, "mode": "proxy"}),
                );
            }
        }

        Ok(ModelsState {
            profiles,
            policy,
            proxy_healthy,
            stack_mode_active: stack.mode == "proxy" && !stack.keys.is_empty(),
            base_url: safe_env.base_url,
            cc_switch_auto_import_error: import_error,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn models_save(policy: ModelPolicy) -> Result<ModelPolicy, String> {
    tokio::task::spawn_blocking(move || -> Result<ModelPolicy, String> {
        let path = models_json_path()?;
        let mut file = load_models_from(&path);
        let normalized = normalize_policy(policy);
        file.policy = normalized.clone();
        save_models_to(&path, &file)?;
        Ok(normalized)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn models_add_manual(
    input: AddManualModelInput,
) -> Result<ModelProfile, String> {
    tokio::task::spawn_blocking(move || -> Result<ModelProfile, String> {
        let path = models_json_path()?;
        let mut file = load_models_from(&path);
        let profile = add_manual_profile_to(&mut file, &input)?;
        save_models_to(&path, &file)?;
        Ok(profile)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn models_remove_manual(id: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let path = models_json_path()?;
        let mut file = load_models_from(&path);
        file.profiles.retain(|p| !(p.id == id && p.source == "manual"));
        save_models_to(&path, &file)?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

// ── Step 9：难度自动选模型（两档制阈值映射纯函数） ────────────────────────────

/// 难度阈值 → 档位名（`fast` / `standard` / `deep`）与可解释原因。
/// 默认两档阈值 `fastUpToDifficulty=3` / `deepAtDifficulty=4`：1–3 走 `fast`（基础/快速），≥4 走 `deep`（高级）。
/// `None` 或越界（路由异常/未评估）一律回 `standard`（两档下 standard==fast），绝不盲上 `deep`。
pub(crate) fn tier_for_difficulty(difficulty: Option<u32>, policy: &ModelPolicy) -> (&'static str, String) {
    let fast_up = policy.thresholds.fast_up_to_difficulty.clamp(1, 5);
    let deep_at = policy.thresholds.deep_at_difficulty.clamp(1, 5);
    match difficulty.filter(|d| (1..=5).contains(d)) {
        Some(d) if d <= fast_up => (
            "fast",
            format!("难度 {d} ≤ {fast_up}，走基础/快速模型"),
        ),
        Some(d) if deep_at <= fast_up || d >= deep_at => (
            "deep",
            if deep_at <= fast_up {
                format!("难度 {d} 超过阈值 {fast_up}，走高级/复杂模型")
            } else {
                format!("难度 {d} ≥ {deep_at}，走高级/复杂模型")
            },
        ),
        Some(d) => (
            "standard",
            format!("难度 {d} 介于 {fast_up} 与 {deep_at} 之间，走标准/基础模型"),
        ),
        None => (
            "standard",
            "难度未评估或路由异常，默认回 standard（不自动上高级模型）".to_string(),
        ),
    }
}

/// 档位名 → 基础 `ModelProfile.id`（剥 `[1m]`，回落链：指定档 → standard → fast → None）。
pub(crate) fn model_id_for_tier(policy: &ModelPolicy, tier: &str) -> Option<String> {
    let mut candidates = Vec::new();
    match tier {
        "fast" => candidates.push(policy.tiers.fast.as_str()),
        "deep" => candidates.push(policy.tiers.deep.as_str()),
        _ => candidates.push(policy.tiers.standard.as_str()),
    }
    candidates.push(policy.tiers.standard.as_str());
    candidates.push(policy.tiers.fast.as_str());
    for raw in candidates {
        let t = raw.trim().trim_end_matches("[1m]").trim();
        if !t.is_empty() && is_safe_model_arg(t) {
            return Some(t.to_string());
        }
    }
    None
}

/// 0ms 本地保守难度启发式（供 `/new` 短路、无候选直接新建等未调 LLM 的分支使用）。
/// 两档偏好「只有特别高级的才用高级模型」：日常短需求 1–2 分走基础快速；多个复杂信号叠加才 ≥4。
pub(crate) fn heuristic_difficulty(prompt: &str) -> u32 {
    let p = prompt.to_lowercase();
    let len = p.chars().count();
    let mut score: u32 = 1;
    if len > 500 {
        score += 1;
    }
    if len > 1400 {
        score += 1;
    }
    let heavy_groups: [&[&str]; 5] = [
        &["重构", "refactor", "重写", "架构调整", "架构改造"],
        &["迁移", "migrate", "migration", "升级框架"],
        &["并发", "竞态", "死锁", "concurrency", "deadlock", "race condition"],
        &["跨模块", "跨仓库", "多服务", "分布式", "一致性", "事务"],
        &["安全漏洞", "提权", "渗透", "security audit", "鉴权绕过"],
    ];
    let group_hits = heavy_groups.iter().filter(|g| g.iter().any(|k| p.contains(k))).count() as u32;
    score += group_hits.min(3);
    if p.contains("全仓库") || p.contains("所有模块") || p.contains("批量迁移") {
        score += 1;
    }
    score.clamp(1, 5)
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DifficultyModelChoice {
    pub difficulty: Option<u32>,
    pub tier: String,
    pub model_id: Option<String>,
    pub reason: String,
}

pub(crate) fn resolve_difficulty_choice(
    difficulty: Option<u32>,
    prompt_fallback: Option<&str>,
    policy: &ModelPolicy,
) -> DifficultyModelChoice {
    let effective_d = difficulty
        .filter(|d| (1..=5).contains(d))
        .or_else(|| prompt_fallback.map(heuristic_difficulty));
    let (tier, reason) = tier_for_difficulty(effective_d, policy);
    let model_id = model_id_for_tier(policy, tier);
    DifficultyModelChoice {
        difficulty: effective_d,
        tier: tier.to_string(),
        model_id,
        reason,
    }
}

#[tauri::command]
pub async fn models_evaluate_difficulty(
    prompt: String,
    difficulty: Option<u32>,
) -> Result<DifficultyModelChoice, String> {
    tokio::task::spawn_blocking(move || {
        let policy = load_models_internal().policy;
        Ok(resolve_difficulty_choice(difficulty, Some(&prompt), &policy))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn models_probe_model(id: String) -> Result<ModelProbeResult, String> {
    let (cli_arg, base_id) = tokio::task::spawn_blocking({
        let id = id.clone();
        move || {
            let file = load_models_internal();
            let cli = cli_arg_for_model_id(&id, &file.profiles);
            let base = normalize_model_id(&id, false)
                .map(|(b, _)| b)
                .unwrap_or_else(|_| id.clone());
            (cli, base)
        }
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(model_arg) = cli_arg else {
        return Ok(ModelProbeResult {
            model_id: base_id,
            ok: false,
            latency_ms: 0,
            error: Some("invalid model id".to_string()),
        });
    };

    let cwd = crate::platform::home_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| std::env::temp_dir().to_string_lossy().into_owned());
    let started = Instant::now();
    let probe_schema = serde_json::json!({
        "type": "object",
        "properties": { "reply": { "type": "string" } },
        "required": ["reply"]
    });
    let result = crate::agent_assist::run_headless_assist(
        crate::agent_assist::HeadlessAssistOpts {
            agent: "claude".to_string(),
            project_path: cwd,
            prompt: "请回复 OK。只按给定 schema 输出。".to_string(),
            model: Some(model_arg),
            timeout: Duration::from_secs(25),
            json_schema: Some(probe_schema),
            output_json: true,
            max_budget_usd: Some(0.2),
        },
    )
    .await;
    let latency_ms = started.elapsed().as_millis() as u64;

    let (ok, error) = match result {
        Ok(out) if !out.is_error && (out.structured.is_some() || out.text.contains("OK")) => {
            (true, None)
        }
        Ok(out) if !out.is_error => (true, None),
        Ok(out) => {
            let reason = out
                .text
                .chars()
                .take(200)
                .collect::<String>();
            (false, Some(if reason.is_empty() { "model returned error".to_string() } else { reason }))
        }
        Err(e) => {
            let (short, _) = truncate_chars(&crate::telemetry::redact::redact_text(&e), 200);
            (false, Some(short))
        }
    };

    crate::telemetry::emit(
        "model.probe",
        None,
        None,
        None,
        "host",
        serde_json::json!({"modelId": base_id, "ok": ok, "latencyMs": latency_ms}),
    );

    // 若该模型已在 models.json 中，记录 verifiedAt / lastProbeError（失败不阻塞返回结果）。
    let base_for_save = base_id.clone();
    let err_for_save = error.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(path) = models_json_path() {
            if !path.exists() {
                return;
            }
            let mut file = load_models_from(&path);
            if let Some(p) = file.profiles.iter_mut().find(|p| p.id == base_for_save) {
                if ok {
                    p.verified_at = Some(chrono::Local::now().timestamp_millis());
                    p.last_probe_error = None;
                } else {
                    p.last_probe_error = err_for_save.clone();
                }
                let _ = save_models_to(&path, &file);
            }
        }
    })
    .await;

    Ok(ModelProbeResult {
        model_id: base_id,
        ok,
        latency_ms,
        error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    fn prof(id: &str, provider: &str, one_m: bool) -> ModelProfile {
        ModelProfile::simple(id.to_string(), id.to_string(), provider.to_string(), one_m, "cc-switch-stack")
    }

    #[test]
    fn normalize_model_id_strips_1m_suffix_and_sets_flag() {
        assert_eq!(
            normalize_model_id(" ccs-claude-kimi--k3.2-flash[1m] ", false).unwrap(),
            ("ccs-claude-kimi--k3.2-flash".to_string(), true)
        );
        assert_eq!(
            normalize_model_id("plain-model", true).unwrap(),
            ("plain-model".to_string(), true)
        );
        assert!(normalize_model_id("  ", false).is_err());
    }

    #[test]
    fn tier_for_difficulty_two_tier_thresholds_and_unknown_defaults_standard() {
        let mut p = ModelPolicy::default();
        p.thresholds.fast_up_to_difficulty = 3;
        p.thresholds.deep_at_difficulty = 4;
        assert_eq!(tier_for_difficulty(Some(1), &p).0, "fast");
        assert_eq!(tier_for_difficulty(Some(3), &p).0, "fast");
        assert_eq!(tier_for_difficulty(Some(4), &p).0, "deep");
        assert_eq!(tier_for_difficulty(Some(5), &p).0, "deep");
        assert_eq!(tier_for_difficulty(None, &p).0, "standard", "router failure/unknown never auto-picks deep");
        assert_eq!(tier_for_difficulty(Some(0), &p).0, "standard");
        assert_eq!(tier_for_difficulty(Some(99), &p).0, "standard");

        // 自定义留出中间档 → standard（两档 standard==fast）
        p.thresholds.fast_up_to_difficulty = 2;
        p.thresholds.deep_at_difficulty = 4;
        assert_eq!(tier_for_difficulty(Some(3), &p).0, "standard");
        // 异常倒挂阈值不 panic 且保守可读
        p.thresholds.fast_up_to_difficulty = 4;
        p.thresholds.deep_at_difficulty = 2;
        assert_eq!(tier_for_difficulty(Some(2), &p).0, "fast");
        assert_eq!(tier_for_difficulty(Some(5), &p).0, "deep");
    }

    #[test]
    fn model_id_for_tier_fallback_chain_and_strips_suffix() {
        let mut p = ModelPolicy::default();
        p.tiers.fast = "model-fast".into();
        p.tiers.standard = "model-standard[1m]".into();
        p.tiers.deep = String::new();
        assert_eq!(model_id_for_tier(&p, "fast").as_deref(), Some("model-fast"));
        assert_eq!(model_id_for_tier(&p, "standard").as_deref(), Some("model-standard"));
        assert_eq!(model_id_for_tier(&p, "deep").as_deref(), Some("model-standard"), "empty deep falls back to standard");
        p.tiers.standard = String::new();
        assert_eq!(model_id_for_tier(&p, "deep").as_deref(), Some("model-fast"), "then falls back to fast");
        p.tiers.fast = "bad model with spaces".into();
        assert_eq!(model_id_for_tier(&p, "deep"), None, "unsafe model id never emitted as CLI arg");
    }

    #[test]
    fn heuristic_difficulty_conservative_for_daily_tasks_deep_for_complex_signals() {
        assert_eq!(heuristic_difficulty("解释一下这个函数是什么意思"), 1);
        assert!(heuristic_difficulty("帮我写个脚本统计每月销量并导出 csv") <= 3);
        let complex = "请重构鉴权与支付模块，处理分布式事务一致性、并发竞态和跨仓库数据迁移";
        assert!(heuristic_difficulty(complex) >= 4, "complex cross-cutting signals must score >=4, got {}", heuristic_difficulty(complex));
        assert_eq!(heuristic_difficulty(complex), heuristic_difficulty(complex), "pure deterministic");
    }

    #[test]
    fn resolve_difficulty_choice_and_reviewer_cross_model() {
        let mut p = ModelPolicy::default();
        p.tiers.fast = "ds-fast".into();
        p.tiers.standard = "ds-fast".into();
        p.tiers.deep = "kimi-deep".into();
        p.thresholds.fast_up_to_difficulty = 3;
        p.thresholds.deep_at_difficulty = 4;
        let easy = resolve_difficulty_choice(Some(2), None, &p);
        assert_eq!(easy.tier, "fast");
        assert_eq!(easy.model_id.as_deref(), Some("ds-fast"));
        let hard = resolve_difficulty_choice(Some(5), None, &p);
        assert_eq!(hard.tier, "deep");
        assert_eq!(hard.model_id.as_deref(), Some("kimi-deep"));
        let unknown = resolve_difficulty_choice(None, None, &p);
        assert_eq!(unknown.tier, "standard", "unknown difficulty falls back to standard");
        assert_eq!(unknown.difficulty, None);

        // reviewer 交叉模型：默认 reviewer=deep 且 Executor 也是 kimi-deep 时，reviewCrossModel=true 自动换其他支持工具的模型
        p.roles.reviewer = None;
        p.review_cross_model = true;
        let profiles = vec![prof("ds-fast", "ollama", true), prof("kimi-deep", "kimi", true)];
        let rev_cross = resolve_profile_for_role(&p, "reviewer", &profiles, Some("kimi-deep")).unwrap();
        assert_eq!(rev_cross.id, "ds-fast", "reviewer cross-switches away from executor model");
        p.review_cross_model = false;
        let rev_same = resolve_profile_for_role(&p, "reviewer", &profiles, Some("kimi-deep")).unwrap();
        assert_eq!(rev_same.id, "kimi-deep", "reviewCrossModel=false keeps configured reviewer");
    }

    #[test]
    fn model_cli_arg_appends_suffix_once_and_validates() {
        let p = prof("ccs-claude-kimi--k3.2-flash", "kimi", true);
        assert_eq!(model_cli_arg(&p).as_deref(), Some("ccs-claude-kimi--k3.2-flash[1m]"));
        let p_dirty = prof("ccs-claude-kimi--k3.2-flash[1m]", "kimi", true);
        assert_eq!(model_cli_arg(&p_dirty).as_deref(), Some("ccs-claude-kimi--k3.2-flash[1m]"));
        let p2 = prof("deepseek-v4.1-flash", "ollama", false);
        assert_eq!(model_cli_arg(&p2).as_deref(), Some("deepseek-v4.1-flash"));
    }

    #[test]
    fn resolve_profile_for_role_resolution_and_fallback_chain() {
        let profiles = vec![
            prof("fast-id", "ollama", true),
            prof("std-id", "kimi", true),
            prof("deep-id", "kimi", false),
        ];
        let mut policy = ModelPolicy::default();
        policy.tiers = TierMap {
            fast: "fast-id".into(),
            standard: "std-id".into(),
            deep: "deep-id".into(),
        };
        assert_eq!(
            resolve_profile_for_role(&policy, "router", &profiles, None).map(|p| p.id),
            Some("fast-id".to_string())
        );
        policy.roles.reviewer = Some("fast-id".to_string());
        assert_eq!(
            resolve_profile_for_role(&policy, "reviewer", &profiles, None).map(|p| p.id),
            Some("fast-id".to_string())
        );
        policy.roles.planner = Some("missing-id".to_string());
        policy.tiers.standard = "std-id".to_string();
        assert_eq!(
            resolve_profile_for_role(&policy, "planner", &profiles, None).map(|p| p.id),
            Some("std-id".to_string()),
            "missing profile falls back to tiers.standard"
        );
        policy.roles.subagent = Some("".to_string());
        assert_eq!(
            resolve_profile_for_role(&policy, "subagent", &profiles, None),
            None,
            "explicit empty string disables role override"
        );
    }

    #[test]
    fn reviewer_cross_model_picks_alternative_when_same_executor() {
        let profiles = vec![prof("kimi-1", "kimi", true), prof("ollama-1", "ollama", true)];
        let mut policy = ModelPolicy::default();
        policy.tiers.deep = "kimi-1".to_string();
        policy.tiers.standard = "kimi-1".to_string();
        policy.tiers.fast = "ollama-1".to_string();
        policy.review_cross_model = true;
        let got = resolve_profile_for_role(&policy, "reviewer", &profiles, Some("kimi-1"));
        assert_eq!(got.map(|p| p.id), Some("ollama-1".to_string()));
        policy.review_cross_model = false;
        let got_same = resolve_profile_for_role(&policy, "reviewer", &profiles, Some("kimi-1"));
        assert_eq!(got_same.map(|p| p.id), Some("kimi-1".to_string()));
        // 只有 1 个模型时不报错，回落同一个
        let got_single = resolve_profile_for_role(&policy, "reviewer", &profiles[..1], Some("kimi-1"));
        assert_eq!(got_single.map(|p| p.id), Some("kimi-1".to_string()));
    }

    #[test]
    fn default_policy_from_candidates_dynamic_and_empty_safe() {
        let candidates = vec![
            prof("ccs-claude-ollama--m-flash", "ollama", true),
            prof("ccs-claude-kimi--k-x", "kimi", true),
        ];
        let p = default_policy_for_candidates(&candidates);
        assert_eq!(p.tiers.fast, "ccs-claude-ollama--m-flash");
        assert_eq!(p.tiers.standard, p.tiers.fast, "two-tier mode: standard follows fast (DeepSeek)");
        assert_eq!(p.tiers.deep, "ccs-claude-kimi--k-x");
        assert_eq!(p.thresholds.fast_up_to_difficulty, 3, "difficulty 1-3 go to basic DeepSeek by default");
        assert_eq!(p.thresholds.deep_at_difficulty, 4);

        let empty = default_policy_for_candidates(&[]);
        assert_eq!(empty.tiers.fast, "");
        assert_eq!(empty.tiers.standard, "");
        assert_eq!(empty.tiers.deep, "");

        let one = default_policy_for_candidates(&candidates[1..]);
        assert_eq!(one.tiers.fast, "ccs-claude-kimi--k-x");
        assert_eq!(one.tiers.standard, "ccs-claude-kimi--k-x");
    }

    #[test]
    fn whitelist_parsing_never_leaks_meta_or_config_secrets() {
        let rows = serde_json::json!([{
            "id": "pid-kimi",
            "name": "Kimi",
            "stack_models": r#"[{"model":"m1","oneM":true}]"#,
            "api_format": "anthropic",
            "settings_config": "sk-LEAKME-IN-META-123456",
            "extra_token": "sk-ALSO-SHOULD-NOT-APPEAR"
        }])
        .to_string();
        let profiles = build_stack_profiles(
            &HashMap::from([("kimi".to_string(), "pid-kimi".to_string())]),
            &rows,
        );
        let ser = serde_json::to_string(&profiles).unwrap();
        assert!(!ser.contains("sk-LEAKME-IN-META-123456"));
        assert!(!ser.contains("sk-ALSO-SHOULD-NOT-APPEAR"));
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "ccs-claude-kimi--m1");
    }

    #[test]
    fn stack_candidates_only_include_stack_members_and_anthropic_format() {
        let keys_all = HashMap::from([
            ("kimi".to_string(), "p1".to_string()),
            ("ollama".to_string(), "p2".to_string()),
            ("oai".to_string(), "p5".to_string()),
        ]);
        let rows = serde_json::json!([
            {"id":"p1","name":"Kimi For Coding","api_format":"anthropic","stack_models":r#"[{"model":"k3.2-flash","oneM":true}]"#},
            {"id":"p2","name":"ollama","stack_models":r#"[{"model":"deepseek-v4.1-flash","oneM":true}]"#},
            {"id":"p3-not-in-stack","name":"OtherProvider","api_format":"anthropic","stack_models":r#"[{"model":"should-not-appear","oneM":true}]"#},
            {"id":"p5","name":"OpenAICompat","api_format":"openai","stack_models":r#"[{"model":"openai-model-should-skip"}]"#}
        ])
        .to_string();

        let profiles = build_stack_profiles(&keys_all, &rows);
        let ids: Vec<&str> = profiles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["ccs-claude-kimi--k3.2-flash", "ccs-claude-ollama--deepseek-v4.1-flash"],
            "non-stack member and non-anthropic provider both excluded"
        );

        let live = r#"{"apps":{"claude":{"mode":"proxy","stack":{"keys":{"kimi":"p1"}},"contract":{"key":"SECRET-CONTRACT-KEY"}}}}"#;
        let st = parse_live_state(live);
        assert_eq!(st.mode, "proxy");
        assert_eq!(st.keys.get("kimi").map(String::as_str), Some("p1"));
        assert!(!format!("{st:?}").contains("SECRET-CONTRACT-KEY"));
    }

    #[test]
    fn settings_env_fallback_parses_1m_alias_and_ignores_tokens() {
        let raw = r#"{"env":{
            "ANTHROPIC_BASE_URL":"http://127.0.0.1:15721",
            "ANTHROPIC_DEFAULT_OPUS_MODEL":"ccs-claude-ollama--deepseek-v4.1-flash[1m]",
            "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME":"deepseek-v4.1-flash",
            "ANTHROPIC_AUTH_TOKEN":"sk-ANTHROPIC-TOKEN-SHOULD-IGNORE",
            "SOME_API_KEY":"sk-ANOTHER-KEY"
        }}"#;
        let safe = parse_safe_claude_env(raw);
        assert_eq!(safe.base_url, "http://127.0.0.1:15721");
        assert!(!format!("{safe:?}").contains("sk-ANTHROPIC-TOKEN-SHOULD-IGNORE"));
        assert!(!format!("{safe:?}").contains("sk-ANOTHER-KEY"));
        let profiles = env_profiles_from_safe_env(&safe);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "ccs-claude-ollama--deepseek-v4.1-flash");
        assert!(profiles[0].one_m);
    }

    #[test]
    fn model_arg_validation_rejects_flag_like_values() {
        for bad in ["--dangerously-skip-permissions", "-m", "a b", "a\nb", ""] {
            assert!(!is_safe_model_arg(bad), "should reject {bad:?}");
            assert!(model_args(Some(bad)).is_empty(), "model_args must be empty for {bad:?}");
        }
        assert_eq!(
            model_args(Some("ccs-claude-kimi--k3.2-flash[1m]")),
            vec!["--model".to_string(), "ccs-claude-kimi--k3.2-flash[1m]".to_string()]
        );
        assert!(model_args(None).is_empty());
    }

    #[test]
    fn models_file_roundtrip_preserves_one_m_and_roles() {
        let tmp = temp_dir("models-roundtrip");
        let path = tmp.path.join(".nezha").join("models.json");
        let mut file = ModelsFile {
            profiles: vec![prof("ccs-claude-kimi--m", "kimi", true)],
            policy: ModelPolicy::default(),
        };
        file.policy.tiers.fast = "ccs-claude-kimi--m".to_string();
        file.policy.roles.subagent = Some("fast".to_string());
        save_models_to(&path, &file).unwrap();
        let loaded = load_models_from(&path);
        assert_eq!(loaded, file);
        assert!(loaded.profiles[0].one_m);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn corrupt_models_json_returns_default_without_overwriting() {
        let tmp = temp_dir("models-corrupt");
        let path = tmp.path.join("models.json");
        fs::write(&path, "{broken json").unwrap();
        let loaded = load_models_from(&path);
        assert_eq!(loaded.profiles.len(), 0);
        assert_eq!(loaded.policy.tiers.fast, "");
        assert_eq!(fs::read_to_string(&path).unwrap(), "{broken json", "corrupt file left untouched for forensics");
        let missing = load_models_from(&tmp.path.join("does-not-exist.json"));
        assert_eq!(missing.policy.tiers.fast, "");
    }

    #[test]
    fn merge_profiles_manual_wins_and_dedups() {
        let mut manual = prof("shared-id", "kimi", false);
        manual.source = "manual".to_string();
        manual.label = "我的自定义标签".to_string();
        let auto = prof("shared-id", "kimi", true);
        let extra = prof("new-id", "ollama", true);
        let merged = merge_profiles(&[manual], &[auto.clone(), extra.clone()]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].label, "我的自定义标签");
        assert!(!merged[0].one_m, "manual profile fields preserved");
        assert_eq!(merged[1].id, "new-id");

        let saved_auto = prof("shared-id", "kimi", false);
        let merged_auto = merge_profiles(&[saved_auto], &[auto, extra]);
        assert_eq!(merged_auto.len(), 2);
        assert!(merged_auto[0].one_m, "non-manual saved profile refreshes from discovery");
    }

    #[test]
    fn local_proxy_addr_only_accepts_localhost() {
        assert_eq!(
            local_proxy_socket_addr("http://127.0.0.1:15721").as_deref(),
            Some("127.0.0.1:15721")
        );
        assert_eq!(
            local_proxy_socket_addr("http://localhost:8080/v1").as_deref(),
            Some("localhost:8080")
        );
        assert_eq!(local_proxy_socket_addr("https://api.kimi.com/coding/"), None);
        assert_eq!(local_proxy_socket_addr("not-a-url"), None);
    }

    #[test]
    fn launch_resolution_subagent_and_cli_lookup() {
        let mut file = ModelsFile {
            profiles: vec![
                prof("kimi-base", "kimi", true),
                prof("ollama-base", "ollama", true),
            ],
            policy: ModelPolicy::default(),
        };
        file.policy.tiers.fast = "ollama-base".into();
        file.policy.roles.subagent = Some("fast".into());

        let r = build_launch_resolution(Some("kimi-base"), &file);
        assert_eq!(r.cli_model_arg.as_deref(), Some("kimi-base[1m]"));
        assert_eq!(r.base_model_id.as_deref(), Some("kimi-base"));
        assert_eq!(r.subagent_env.as_deref(), Some("ollama-base[1m]"));
        assert!(!r.invalid_requested_model);

        let none_req = build_launch_resolution(None, &file);
        assert_eq!(none_req.cli_model_arg, None, "no modelId means no --model even if tiers configured");
        assert_eq!(none_req.subagent_env.as_deref(), Some("ollama-base[1m]"));

        let invalid = build_launch_resolution(Some("--bad-flag"), &file);
        assert_eq!(invalid.cli_model_arg, None);
        assert!(invalid.invalid_requested_model);

        // 查不到 profile 的普通 id 保守原样传
        assert_eq!(
            cli_arg_for_model_id("custom-x", &file.profiles).as_deref(),
            Some("custom-x")
        );
        assert_eq!(
            cli_arg_for_model_id("custom-y[1m]", &file.profiles).as_deref(),
            Some("custom-y[1m]")
        );
        // 显式关闭 subagent → 不注入 env
        file.policy.roles.subagent = Some("".to_string());
        assert_eq!(subagent_env_for_policy(&file.policy, &file.profiles), None);
        // normalize_policy 不能把显式空串 Some("") 抹成 None（否则重新走角色默认 fast 注入 env）
        let normalized = normalize_policy(file.policy.clone());
        assert_eq!(normalized.roles.subagent.as_deref(), Some(""));
        assert_eq!(subagent_env_for_policy(&normalized, &file.profiles), None);

        assert!(!has_model_switch(&[
            "m1".to_string(),
            "m1[1m]".to_string()
        ]), "same base model differing only by [1m] is not a model switch");
        assert!(has_model_switch(&["m1".to_string(), "m2".to_string()]));
    }

    #[tokio::test]
    #[ignore = "spawns real claude headless probes via CC Switch (~10-40s); run explicitly with --ignored"]
    async fn live_probe_all_stack_models_via_production_command() {
        let home = crate::platform::home_dir().expect("home dir");
        let cc_dir = home.join(".cc-switch");
        let live = fs::read_to_string(cc_dir.join("live-state.json")).unwrap_or_default();
        let stack = parse_live_state(&live);
        let rows = query_sqlite_providers(&cc_dir.join("cc-switch.db"), Duration::from_secs(2))
            .expect("sqlite readonly");
        let candidates = build_stack_profiles(&stack.keys, &rows);
        assert!(!candidates.is_empty(), "stack models must not be empty");
        for c in &candidates {
            let cli = cli_arg_for_model_id(&c.id, &candidates).unwrap();
            assert!(is_safe_model_arg(&cli));
            let res = models_probe_model(c.id.clone()).await.unwrap();
            println!(
                "LIVE_PROBE model={} cli_ok={} ok={} latencyMs={} error={:?}",
                c.id, cli, res.ok, res.latency_ms, res.error
            );
            assert!(res.ok, "probe should succeed for {} (err {:?})", c.id, res.error);
        }
    }

    #[test]
    #[ignore = "live local check against CC Switch sqlite; run explicitly with --ignored"]
    fn live_cc_switch_readonly_discovery_smoke() {
        let home = crate::platform::home_dir().expect("home dir");
        let cc_dir = home.join(".cc-switch");
        let live = fs::read_to_string(cc_dir.join("live-state.json")).unwrap_or_default();
        let stack = parse_live_state(&live);
        let rows = query_sqlite_providers(&cc_dir.join("cc-switch.db"), Duration::from_secs(2))
            .expect("sqlite read-only query should succeed on this machine");
        let profiles = build_stack_profiles(&stack.keys, &rows);
        assert!(!profiles.is_empty(), "expected stack profiles on this machine");
        for p in &profiles {
            println!("LIVE_PROFILE id={} oneM={} label={}", p.id, p.one_m, p.label);
        }
    }
}
