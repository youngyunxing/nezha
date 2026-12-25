use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::storage::atomic_write;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

fn default_send_shortcut() -> String {
    "mod_enter".to_string()
}

fn normalize_send_shortcut(value: String) -> String {
    match value.as_str() {
        "enter" | "mod_enter" => value,
        _ => default_send_shortcut(),
    }
}

fn default_shift_enter_newline() -> bool {
    true
}

fn default_claude_force_default_tui() -> bool {
    true
}

fn default_terminal_scrollback() -> u32 {
    1000
}

fn default_terminal_copy_on_select() -> bool {
    true
}

fn default_telemetry_enabled() -> bool {
    true
}

fn default_telemetry_content_enabled() -> bool {
    true
}

fn default_telemetry_retention_days() -> u32 {
    180
}

fn default_dispatcher_auto_jump() -> bool {
    true
}

fn default_autonomy_worklog_enabled() -> bool {
    true
}

fn default_claude_global_hooks() -> bool {
    true
}

fn default_true_flag() -> bool {
    true
}

fn default_autonomy_worklog_idle_seconds() -> u32 {
    600
}

fn default_autonomy_worklog_max_budget_usd() -> f64 {
    0.5
}

fn clamp_autonomy_worklog_idle_seconds(value: u32) -> u32 {
    value.clamp(60, 3600)
}

fn clamp_autonomy_worklog_budget(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value.clamp(0.05, 10.0)
    } else {
        0.5
    }
}

fn clamp_telemetry_retention_days(value: u32) -> u32 {
    value.clamp(1, 3650)
}

/// scrollback 必须在 [500, 5000] 之间且为 500 的倍数；越界或非整步则就近 snap。
fn clamp_terminal_scrollback(value: u32) -> u32 {
    let clamped = value.clamp(500, 5000);
    ((clamped + 250) / 500) * 500
}

static CACHED_CLAUDE_VERSION: OnceLock<Mutex<Option<Option<String>>>> = OnceLock::new();
static SETTINGS_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub fn get_login_shell_env() -> &'static [(String, String)] {
    crate::platform::login_shell_env()
}

pub fn get_login_shell_path() -> &'static str {
    crate::platform::login_shell_path()
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AppSettings {
    #[serde(default)]
    pub claude_path: String,
    #[serde(default = "default_send_shortcut")]
    pub send_shortcut: String,
    #[serde(default = "default_shift_enter_newline")]
    pub terminal_shift_enter_newline: bool,
    /// 强制 Claude TUI 走 default（classic 主屏渲染）模式：通过 `--settings` 注入
    /// `{"tui":"default"}` 覆盖用户 ~/.claude/settings.json 中的 tui 字段，
    /// 避免 fullscreen 渲染下的部分终端副作用（如 CJK 复制乱码、滚轮被劫持等）。
    #[serde(default = "default_claude_force_default_tui")]
    pub claude_force_default_tui: bool,
    #[serde(default = "default_terminal_scrollback")]
    pub terminal_scrollback: u32,
    /// 终端选中文本并停顿后自动复制（copy-on-select）。默认开启；
    /// 用户可在设置里关闭。
    #[serde(default = "default_terminal_copy_on_select")]
    pub terminal_copy_on_select: bool,
    #[serde(default = "default_telemetry_enabled")]
    pub telemetry_enabled: bool,
    #[serde(default = "default_telemetry_content_enabled")]
    pub telemetry_content_enabled: bool,
    #[serde(default = "default_telemetry_retention_days")]
    pub telemetry_retention_days: u32,
    #[serde(default = "default_dispatcher_auto_jump")]
    pub dispatcher_auto_jump: bool,
    #[serde(default = "default_autonomy_worklog_enabled")]
    pub autonomy_worklog_enabled: bool,
    #[serde(default = "default_autonomy_worklog_idle_seconds")]
    pub autonomy_worklog_idle_seconds: u32,
    #[serde(default = "default_autonomy_worklog_max_budget_usd")]
    pub autonomy_worklog_max_budget_usd: f64,
    #[serde(default = "default_claude_global_hooks")]
    pub claude_global_hooks: bool,
    #[serde(default = "default_true_flag")]
    pub autonomy_rule_capture_enabled: bool,
    #[serde(default = "default_true_flag")]
    pub autonomy_rule_inject_enabled: bool,
    #[serde(default = "default_true_flag")]
    pub autonomy_rule_native_sync: bool,
    #[serde(default = "default_true_flag")]
    pub autonomy_auto_audit_enabled: bool,
    #[serde(default)]
    pub autonomy_external_audit_tool: bool,
    #[serde(default = "default_true_flag")]
    pub autonomy_auto_install_l1: bool,
    #[serde(default)]
    pub autonomy_auto_install_l2: bool,
    #[serde(default = "default_true_flag")]
    pub autonomy_auto_generate_skill: bool,
    #[serde(default = "default_true_flag")]
    pub autonomy_silent_upgrade_when_audited: bool,
    #[serde(default)]
    pub capability_web_search_enabled: bool,
    #[serde(default = "default_true_flag")]
    pub capability_auto_mount: bool,
    #[serde(default)]
    pub capability_strict_mcp: bool,
    #[serde(default = "default_true_flag")]
    pub autonomy_doc_sync_enabled: bool,
    #[serde(default = "default_true_flag")]
    pub telemetry_weekly_review: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            claude_path: String::new(),
            send_shortcut: default_send_shortcut(),
            terminal_shift_enter_newline: default_shift_enter_newline(),
            claude_force_default_tui: default_claude_force_default_tui(),
            terminal_scrollback: default_terminal_scrollback(),
            terminal_copy_on_select: default_terminal_copy_on_select(),
            telemetry_enabled: default_telemetry_enabled(),
            telemetry_content_enabled: default_telemetry_content_enabled(),
            telemetry_retention_days: default_telemetry_retention_days(),
            dispatcher_auto_jump: default_dispatcher_auto_jump(),
            autonomy_worklog_enabled: default_autonomy_worklog_enabled(),
            autonomy_worklog_idle_seconds: default_autonomy_worklog_idle_seconds(),
            autonomy_worklog_max_budget_usd: default_autonomy_worklog_max_budget_usd(),
            claude_global_hooks: default_claude_global_hooks(),
            autonomy_rule_capture_enabled: default_true_flag(),
            autonomy_rule_inject_enabled: default_true_flag(),
            autonomy_rule_native_sync: default_true_flag(),
            autonomy_auto_audit_enabled: default_true_flag(),
            autonomy_external_audit_tool: false,
            autonomy_auto_install_l1: default_true_flag(),
            autonomy_auto_install_l2: false,
            autonomy_auto_generate_skill: default_true_flag(),
            autonomy_silent_upgrade_when_audited: default_true_flag(),
            capability_web_search_enabled: false,
            capability_auto_mount: default_true_flag(),
            capability_strict_mcp: false,
            autonomy_doc_sync_enabled: default_true_flag(),
            telemetry_weekly_review: default_true_flag(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AgentLaunchSpec {
    pub program: String,
    pub extra_env: Vec<(String, String)>,
}

fn get_agent_configured_path(settings: &AppSettings, agent: &str) -> String {
    match agent {
        _ => {
            if settings.claude_path.is_empty() {
                "claude".to_string()
            } else {
                settings.claude_path.clone()
            }
        }
    }
}

fn clear_cached_versions() {
    *CACHED_CLAUDE_VERSION
        .get_or_init(|| Mutex::new(None))
        .lock() = None;
}

fn settings_lock() -> &'static Mutex<()> {
    SETTINGS_LOCK.get_or_init(|| Mutex::new(()))
}

fn nezha_dir() -> Result<PathBuf, String> {
    let home =
        crate::platform::home_dir().ok_or_else(|| "Cannot find home directory".to_string())?;
    Ok(home.join(".nezha"))
}

fn settings_path() -> Result<PathBuf, String> {
    Ok(nezha_dir()?.join("settings.json"))
}

fn detect_path(binary: &str) -> String {
    crate::platform::detect_path(binary)
}

fn resolve_input_path(path: &str, binary: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return detect_path(binary);
    }

    let detected = detect_path(trimmed);
    if detected.is_empty() {
        trimmed.to_string()
    } else {
        detected
    }
}

fn resolve_agent_launch_spec_from_path(agent: &str, path: &str) -> AgentLaunchSpec {
    AgentLaunchSpec {
        program: resolve_input_path(path, agent),
        extra_env: Vec::new(),
    }
}

fn get_agent_launch_spec_from_settings(settings: &AppSettings, agent: &str) -> AgentLaunchSpec {
    resolve_agent_launch_spec_from_path(agent, &get_agent_configured_path(settings, agent))
}

fn normalize_settings(settings: AppSettings) -> AppSettings {
    AppSettings {
        claude_path: resolve_agent_launch_spec_from_path("claude", &settings.claude_path).program,
        send_shortcut: normalize_send_shortcut(settings.send_shortcut),
        terminal_shift_enter_newline: settings.terminal_shift_enter_newline,
        claude_force_default_tui: settings.claude_force_default_tui,
        terminal_scrollback: clamp_terminal_scrollback(settings.terminal_scrollback),
        terminal_copy_on_select: settings.terminal_copy_on_select,
        telemetry_enabled: settings.telemetry_enabled,
        telemetry_content_enabled: settings.telemetry_content_enabled,
        telemetry_retention_days: clamp_telemetry_retention_days(settings.telemetry_retention_days),
        dispatcher_auto_jump: true,
        autonomy_worklog_enabled: settings.autonomy_worklog_enabled,
        autonomy_worklog_idle_seconds: clamp_autonomy_worklog_idle_seconds(settings.autonomy_worklog_idle_seconds),
        autonomy_worklog_max_budget_usd: clamp_autonomy_worklog_budget(settings.autonomy_worklog_max_budget_usd),
        claude_global_hooks: settings.claude_global_hooks,
        autonomy_rule_capture_enabled: settings.autonomy_rule_capture_enabled,
        autonomy_rule_inject_enabled: settings.autonomy_rule_inject_enabled,
        autonomy_rule_native_sync: settings.autonomy_rule_native_sync,
        autonomy_auto_audit_enabled: settings.autonomy_auto_audit_enabled,
        autonomy_external_audit_tool: settings.autonomy_external_audit_tool,
        autonomy_auto_install_l1: settings.autonomy_auto_install_l1,
        autonomy_auto_install_l2: settings.autonomy_auto_install_l2,
        autonomy_auto_generate_skill: settings.autonomy_auto_generate_skill,
        autonomy_silent_upgrade_when_audited: settings.autonomy_silent_upgrade_when_audited,
        capability_web_search_enabled: settings.capability_web_search_enabled,
        capability_auto_mount: settings.capability_auto_mount,
        capability_strict_mcp: settings.capability_strict_mcp,
        autonomy_doc_sync_enabled: settings.autonomy_doc_sync_enabled,
        telemetry_weekly_review: settings.telemetry_weekly_review,
    }
}

fn load_settings_unlocked() -> AppSettings {
    let path = match settings_path() {
        Ok(p) => p,
        Err(_) => return AppSettings::default(),
    };

    if !path.exists() {
        let settings = normalize_settings(AppSettings {
            claude_path: detect_path("claude"),
            send_shortcut: default_send_shortcut(),
            terminal_shift_enter_newline: default_shift_enter_newline(),
            claude_force_default_tui: default_claude_force_default_tui(),
            terminal_scrollback: default_terminal_scrollback(),
            terminal_copy_on_select: default_terminal_copy_on_select(),
            telemetry_enabled: default_telemetry_enabled(),
            telemetry_content_enabled: default_telemetry_content_enabled(),
            telemetry_retention_days: default_telemetry_retention_days(),
            dispatcher_auto_jump: default_dispatcher_auto_jump(),
            autonomy_worklog_enabled: default_autonomy_worklog_enabled(),
            autonomy_worklog_idle_seconds: default_autonomy_worklog_idle_seconds(),
            autonomy_worklog_max_budget_usd: default_autonomy_worklog_max_budget_usd(),
            claude_global_hooks: default_claude_global_hooks(),
            autonomy_rule_capture_enabled: default_true_flag(),
            autonomy_rule_inject_enabled: default_true_flag(),
            autonomy_rule_native_sync: default_true_flag(),
            autonomy_auto_audit_enabled: default_true_flag(),
            autonomy_external_audit_tool: false,
            autonomy_auto_install_l1: default_true_flag(),
            autonomy_auto_install_l2: false,
            autonomy_auto_generate_skill: default_true_flag(),
            autonomy_silent_upgrade_when_audited: default_true_flag(),
            capability_web_search_enabled: false,
            capability_auto_mount: default_true_flag(),
            capability_strict_mcp: false,
            autonomy_doc_sync_enabled: default_true_flag(),
            telemetry_weekly_review: default_true_flag(),
        });
        if let Ok(dir) = nezha_dir() {
            let _ = fs::create_dir_all(&dir);
        }
        if let Ok(raw) = serde_json::to_string_pretty(&settings) {
            let _ = atomic_write(&path, &raw);
        }
        return settings;
    }

    let raw = match fs::read_to_string(&path) {
        Ok(r) => r,
        Err(_) => return AppSettings::default(),
    };
    let settings: AppSettings = serde_json::from_str(&raw).unwrap_or_default();
    let normalized = normalize_settings(settings.clone());
    if normalized != settings {
        if let Ok(raw) = serde_json::to_string_pretty(&normalized) {
            let _ = atomic_write(&path, &raw);
        }
    }
    normalized
}

pub fn load_settings_internal() -> AppSettings {
    let _guard = settings_lock().lock();
    load_settings_unlocked()
}

pub fn get_agent_launch_spec(agent: &str) -> AgentLaunchSpec {
    get_agent_launch_spec_from_settings(&load_settings_internal(), agent)
}

#[tauri::command]
pub async fn load_app_settings() -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(load_settings_internal)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn save_agent_paths(claude_path: String) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let normalized = {
            let _guard = settings_lock().lock();
            let mut settings = load_settings_unlocked();
            settings.claude_path = claude_path;

            let dir = nezha_dir()?;
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let path = settings_path()?;
            let normalized = normalize_settings(settings);
            let raw = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
            atomic_write(&path, &raw)?;
            normalized
        };
        clear_cached_versions();
        // 路径变化会改写 claude_version_gte 的判定结果(tui 字段是否写入),需要重新生成
        // Nezha 自有 settings 文件,否则下次启动任务会拿到与新路径版本不匹配的旧文件。
        crate::hooks::regenerate_claude_settings()?;
        Ok::<AppSettings, String>(normalized)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn save_send_shortcut(send_shortcut: String) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let _guard = settings_lock().lock();
        let mut settings = load_settings_unlocked();
        settings.send_shortcut = normalize_send_shortcut(send_shortcut);

        let dir = nezha_dir()?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = settings_path()?;
        let normalized = normalize_settings(settings);
        let raw = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
        atomic_write(&path, &raw)?;
        Ok::<AppSettings, String>(normalized)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn save_shift_enter_newline(enabled: bool) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let _guard = settings_lock().lock();
        let mut settings = load_settings_unlocked();
        settings.terminal_shift_enter_newline = enabled;

        let dir = nezha_dir()?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = settings_path()?;
        let normalized = normalize_settings(settings);
        let raw = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
        atomic_write(&path, &raw)?;
        Ok::<AppSettings, String>(normalized)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn save_terminal_scrollback(scrollback: u32) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let _guard = settings_lock().lock();
        let mut settings = load_settings_unlocked();
        settings.terminal_scrollback = clamp_terminal_scrollback(scrollback);

        let dir = nezha_dir()?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = settings_path()?;
        let normalized = normalize_settings(settings);
        let raw = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
        atomic_write(&path, &raw)?;
        Ok::<AppSettings, String>(normalized)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn save_terminal_copy_on_select(enabled: bool) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let _guard = settings_lock().lock();
        let mut settings = load_settings_unlocked();
        settings.terminal_copy_on_select = enabled;

        let dir = nezha_dir()?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = settings_path()?;
        let normalized = normalize_settings(settings);
        let raw = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
        atomic_write(&path, &raw)?;
        Ok::<AppSettings, String>(normalized)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn save_claude_force_default_tui(enabled: bool) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let normalized = {
            let _guard = settings_lock().lock();
            let mut settings = load_settings_unlocked();
            settings.claude_force_default_tui = enabled;

            let dir = nezha_dir()?;
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let path = settings_path()?;
            let normalized = normalize_settings(settings);
            let raw = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
            atomic_write(&path, &raw)?;
            normalized
        };
        crate::hooks::regenerate_claude_settings()?;
        Ok::<AppSettings, String>(normalized)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn detect_agent_paths() -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(|| {
        let mut settings = load_settings_internal();
        settings.claude_path = detect_path("claude");
        Ok(normalize_settings(settings))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn detect_version(launch: &AgentLaunchSpec) -> Option<String> {
    let mut cmd = Command::new(&launch.program);
    cmd.arg("--version")
        .env("PATH", get_login_shell_path())
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in &launch.extra_env {
        cmd.env(key, value);
    }
    let output = cmd.output().ok()?;

    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace()
        .find(|s| s.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|s| s.to_string())
}

fn detect_versions_for_settings(settings: &AppSettings) -> AgentVersions {
    AgentVersions {
        claude_version: detect_version(&get_agent_launch_spec_from_settings(settings, "claude"))
            .unwrap_or_default(),
    }
}

fn parse_semver(v: &str) -> (u32, u32, u32) {
    let parts: Vec<&str> = v.split('.').collect();
    (
        parts.first().and_then(|s| s.parse().ok()).unwrap_or(0),
        parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0),
        parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0),
    )
}

pub fn detect_claude_version() -> Option<String> {
    let cache = CACHED_CLAUDE_VERSION.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock();
    if let Some(version) = guard.clone() {
        return version;
    }

    let detected = detect_version(&get_agent_launch_spec("claude"));
    *guard = Some(detected.clone());
    detected
}

/// 版本号统一走全局带缓存的探测；探测失败视为不满足。
pub fn claude_version_gte(min_version: &str) -> bool {
    match detect_claude_version() {
        Some(v) => parse_semver(&v) >= parse_semver(min_version),
        None => false,
    }
}

#[tauri::command]
pub async fn detect_agent_versions_for_settings(
    settings: AppSettings,
) -> Result<AgentVersions, String> {
    tokio::task::spawn_blocking(move || detect_versions_for_settings(&settings))
        .await
        .map_err(|e| e.to_string())
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct AgentVersions {
    pub claude_version: String,
}

static SYSTEM_FONTS: OnceLock<Vec<String>> = OnceLock::new();

#[tauri::command]
pub async fn get_system_fonts() -> Vec<String> {
    tokio::task::spawn_blocking(|| {
        SYSTEM_FONTS
            .get_or_init(|| {
                let source = font_kit::source::SystemSource::new();
                match source.all_families() {
                    Ok(mut families) => {
                        families.sort();
                        families
                    }
                    Err(_) => Vec::new(),
                }
            })
            .clone()
    })
    .await
    .unwrap_or_default()
}

/// 自主/遥测设置的白名单 patch（后续 Step 6–8 在此结构里追加 `autonomy_*` 可选字段）。
/// 前端 `invoke` 传 camelCase 字段名（如 `{ telemetryEnabled: false }`）。
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct AutonomySettingsPatch {
    pub telemetry_enabled: Option<bool>,
    pub telemetry_content_enabled: Option<bool>,
    pub telemetry_retention_days: Option<u32>,
    pub dispatcher_auto_jump: Option<bool>,
    pub autonomy_worklog_enabled: Option<bool>,
    pub autonomy_worklog_idle_seconds: Option<u32>,
    pub autonomy_worklog_max_budget_usd: Option<f64>,
    pub claude_global_hooks: Option<bool>,
    pub autonomy_rule_capture_enabled: Option<bool>,
    pub autonomy_rule_inject_enabled: Option<bool>,
    pub autonomy_rule_native_sync: Option<bool>,
    pub autonomy_auto_audit_enabled: Option<bool>,
    pub autonomy_external_audit_tool: Option<bool>,
    pub autonomy_auto_install_l1: Option<bool>,
    pub autonomy_auto_install_l2: Option<bool>,
    pub autonomy_auto_generate_skill: Option<bool>,
    pub autonomy_silent_upgrade_when_audited: Option<bool>,
    pub capability_web_search_enabled: Option<bool>,
    pub capability_auto_mount: Option<bool>,
    pub capability_strict_mcp: Option<bool>,
    pub autonomy_doc_sync_enabled: Option<bool>,
    pub telemetry_weekly_review: Option<bool>,
}

pub(crate) fn apply_autonomy_patch(settings: &mut AppSettings, patch: &AutonomySettingsPatch) {
    if let Some(v) = patch.telemetry_enabled {
        settings.telemetry_enabled = v;
    }
    if let Some(v) = patch.telemetry_content_enabled {
        settings.telemetry_content_enabled = v;
    }
    if let Some(v) = patch.telemetry_retention_days {
        settings.telemetry_retention_days = clamp_telemetry_retention_days(v);
    }
    // 自动跳转恒开启且无开关：兼容旧 patch 字段但忽略 false，强制保持 true。
    let _ = patch.dispatcher_auto_jump;
    settings.dispatcher_auto_jump = true;
    if let Some(v) = patch.autonomy_worklog_enabled {
        settings.autonomy_worklog_enabled = v;
    }
    if let Some(v) = patch.autonomy_worklog_idle_seconds {
        settings.autonomy_worklog_idle_seconds = clamp_autonomy_worklog_idle_seconds(v);
    }
    if let Some(v) = patch.autonomy_worklog_max_budget_usd {
        settings.autonomy_worklog_max_budget_usd = clamp_autonomy_worklog_budget(v);
    }
    if let Some(v) = patch.claude_global_hooks {
        settings.claude_global_hooks = v;
    }
    if let Some(v) = patch.autonomy_rule_capture_enabled {
        settings.autonomy_rule_capture_enabled = v;
    }
    if let Some(v) = patch.autonomy_rule_inject_enabled {
        settings.autonomy_rule_inject_enabled = v;
    }
    if let Some(v) = patch.autonomy_rule_native_sync {
        settings.autonomy_rule_native_sync = v;
    }
    if let Some(v) = patch.autonomy_auto_audit_enabled {
        settings.autonomy_auto_audit_enabled = v;
    }
    if let Some(v) = patch.autonomy_external_audit_tool {
        settings.autonomy_external_audit_tool = v;
    }
    if let Some(v) = patch.autonomy_auto_install_l1 {
        settings.autonomy_auto_install_l1 = v;
    }
    if let Some(v) = patch.autonomy_auto_install_l2 {
        settings.autonomy_auto_install_l2 = v;
    }
    if let Some(v) = patch.autonomy_auto_generate_skill {
        settings.autonomy_auto_generate_skill = v;
    }
    if let Some(v) = patch.autonomy_silent_upgrade_when_audited {
        settings.autonomy_silent_upgrade_when_audited = v;
    }
    if let Some(v) = patch.capability_web_search_enabled {
        settings.capability_web_search_enabled = v;
    }
    if let Some(v) = patch.capability_auto_mount {
        settings.capability_auto_mount = v;
    }
    if let Some(v) = patch.capability_strict_mcp {
        settings.capability_strict_mcp = v;
    }
    if let Some(v) = patch.autonomy_doc_sync_enabled {
        settings.autonomy_doc_sync_enabled = v;
    }
    if let Some(v) = patch.telemetry_weekly_review {
        settings.telemetry_weekly_review = v;
    }
}

#[tauri::command]
pub async fn save_autonomy_settings(
    patch: AutonomySettingsPatch,
) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let (normalized, old) = {
            let _guard = settings_lock().lock();
            let mut settings = load_settings_unlocked();
            let old = settings.clone();
            apply_autonomy_patch(&mut settings, &patch);

            let dir = nezha_dir()?;
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let path = settings_path()?;
            let normalized = normalize_settings(settings);
            let raw = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
            atomic_write(&path, &raw)?;
            (normalized, old)
        };
        crate::telemetry::refresh_flags(&normalized);
        if old.claude_global_hooks != normalized.claude_global_hooks {
            // true → 注入全局 `_nezha_managed` hooks；false → 从全局精确 uninject，仅保留 Nezha `--settings` 通道。
            let _ = crate::hooks::ensure_installed();
            crate::hooks::regenerate_claude_settings()?;
        }
        if old.autonomy_rule_inject_enabled != normalized.autonomy_rule_inject_enabled
            || old.autonomy_rule_native_sync != normalized.autonomy_rule_native_sync
        {
            crate::autonomy::rules::schedule_rebuild_all();
        }
        Ok::<AppSettings, String>(normalized)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod telemetry_settings_tests {
    use super::*;

    #[test]
    fn old_settings_json_without_new_fields_uses_defaults() {
        let full = serde_json::to_value(AppSettings::default()).unwrap();
        let mut obj = full.as_object().unwrap().clone();
        obj.remove("telemetry_enabled");
        obj.remove("telemetry_content_enabled");
        obj.remove("telemetry_retention_days");
        let parsed: AppSettings =
            serde_json::from_value(serde_json::Value::Object(obj)).unwrap();
        assert!(parsed.telemetry_enabled);
        assert!(parsed.telemetry_content_enabled);
        assert_eq!(parsed.telemetry_retention_days, 180);
        assert_eq!(parsed.send_shortcut, default_send_shortcut());
    }

    #[test]
    fn patch_only_changes_specified_fields_and_preserves_rest() {
        let mut s = AppSettings {
            claude_path: "/custom/bin/claude".to_string(),
            send_shortcut: "enter".to_string(),
            terminal_scrollback: 2000,
            terminal_copy_on_select: false,
            ..Default::default()
        };
        let patch: AutonomySettingsPatch = serde_json::from_value(serde_json::json!({
            "telemetryEnabled": false,
            "telemetryRetentionDays": 45
        }))
        .unwrap();
        apply_autonomy_patch(&mut s, &patch);
        assert!(!s.telemetry_enabled);
        assert_eq!(s.telemetry_retention_days, 45);
        assert!(s.telemetry_content_enabled, "unspecified field must not change");
        assert_eq!(s.claude_path, "/custom/bin/claude");
        assert_eq!(s.send_shortcut, "enter");
        assert_eq!(s.terminal_scrollback, 2000);
        assert!(!s.terminal_copy_on_select);

        let roundtrip: AppSettings =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(roundtrip, s, "serde roundtrip preserves all fields");

        apply_autonomy_patch(
            &mut s,
            &AutonomySettingsPatch {
                telemetry_retention_days: Some(0),
                ..Default::default()
            },
        );
        assert_eq!(s.telemetry_retention_days, 1, "retention days clamped to >=1");
    }

    #[test]
    fn dispatcher_auto_jump_always_true_and_patch_cannot_disable() {
        let mut s = AppSettings::default();
        assert!(s.dispatcher_auto_jump);
        apply_autonomy_patch(
            &mut s,
            &AutonomySettingsPatch {
                dispatcher_auto_jump: Some(false),
                ..Default::default()
            },
        );
        assert!(s.dispatcher_auto_jump, "patch false must be ignored");
        let normalized = normalize_settings(AppSettings { dispatcher_auto_jump: false, ..s.clone() });
        assert!(normalized.dispatcher_auto_jump, "normalize must force true even when stored false");
        let restored: AppSettings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(restored.dispatcher_auto_jump);
        let legacy: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(legacy.dispatcher_auto_jump, "missing field defaults to true");
    }

    #[test]
    fn worklog_settings_defaults_and_patch_clamps() {
        let mut s = AppSettings::default();
        assert!(s.autonomy_worklog_enabled);
        assert_eq!(s.autonomy_worklog_idle_seconds, 600);
        assert!((s.autonomy_worklog_max_budget_usd - 0.5).abs() < f64::EPSILON);
        apply_autonomy_patch(
            &mut s,
            &AutonomySettingsPatch {
                autonomy_worklog_enabled: Some(false),
                autonomy_worklog_idle_seconds: Some(10),
                autonomy_worklog_max_budget_usd: Some(99.0),
                ..Default::default()
            },
        );
        assert!(!s.autonomy_worklog_enabled);
        assert_eq!(s.autonomy_worklog_idle_seconds, 60, "idle seconds clamped to >=60");
        assert!((s.autonomy_worklog_max_budget_usd - 10.0).abs() < f64::EPSILON);
    }

    #[test]
    fn rule_and_global_hook_switches_default_true_and_patchable() {
        let mut s = AppSettings::default();
        assert!(s.claude_global_hooks && s.autonomy_rule_capture_enabled && s.autonomy_rule_inject_enabled && s.autonomy_rule_native_sync);
        apply_autonomy_patch(
            &mut s,
            &AutonomySettingsPatch {
                claude_global_hooks: Some(false),
                autonomy_rule_capture_enabled: Some(false),
                autonomy_rule_inject_enabled: Some(false),
                autonomy_rule_native_sync: Some(false),
                ..Default::default()
            },
        );
        assert!(!s.claude_global_hooks && !s.autonomy_rule_capture_enabled && !s.autonomy_rule_inject_enabled && !s.autonomy_rule_native_sync);
        // 其他设置（如 worklog）不受这次 patch 影响
        assert!(s.autonomy_worklog_enabled);
    }

    #[test]
    fn capability_audit_switches_defaults_and_patch() {
        let mut s = AppSettings::default();
        assert!(s.autonomy_auto_audit_enabled, "auto audit enabled by default");
        assert!(!s.autonomy_external_audit_tool, "external aig-mcp-scan tool off by default (no key dependency)");
        apply_autonomy_patch(
            &mut s,
            &AutonomySettingsPatch {
                autonomy_auto_audit_enabled: Some(false),
                autonomy_external_audit_tool: Some(true),
                ..Default::default()
            },
        );
        assert!(!s.autonomy_auto_audit_enabled && s.autonomy_external_audit_tool);
    }

    #[test]
    fn step11_capability_loop_switches_defaults_and_patch() {
        let mut s = AppSettings::default();
        assert!(s.autonomy_auto_install_l1 && s.autonomy_auto_generate_skill && s.autonomy_silent_upgrade_when_audited && s.capability_auto_mount);
        assert!(!s.autonomy_auto_install_l2 && !s.capability_web_search_enabled && !s.capability_strict_mcp);
        apply_autonomy_patch(
            &mut s,
            &AutonomySettingsPatch {
                autonomy_auto_install_l2: Some(true),
                capability_strict_mcp: Some(true),
                capability_auto_mount: Some(false),
                ..Default::default()
            },
        );
        assert!(s.autonomy_auto_install_l2 && s.capability_strict_mcp);
        assert!(!s.capability_auto_mount);
    }
}

#[cfg(test)]
mod step12_settings_tests {
    use super::*;

    #[test]
    fn step12_doc_sync_and_weekly_review_defaults_and_patch() {
        let s = AppSettings::default();
        assert!(s.autonomy_doc_sync_enabled && s.telemetry_weekly_review);
        let raw = serde_json::to_value(&s).unwrap();
        assert_eq!(raw["autonomy_doc_sync_enabled"], true);
        assert_eq!(raw["telemetry_weekly_review"], true);

        // 老 JSON 缺字段反序列化后走 serde default true
        let mut v = raw.clone();
        v.as_object_mut().unwrap().remove("autonomy_doc_sync_enabled");
        v.as_object_mut().unwrap().remove("telemetry_weekly_review");
        let parsed: AppSettings = serde_json::from_value(v).unwrap();
        assert!(parsed.autonomy_doc_sync_enabled && parsed.telemetry_weekly_review);

        let mut patched = s.clone();
        apply_autonomy_patch(&mut patched, &AutonomySettingsPatch {
            autonomy_doc_sync_enabled: Some(false),
            telemetry_weekly_review: Some(false),
            ..Default::default()
        });
        assert!(!patched.autonomy_doc_sync_enabled && !patched.telemetry_weekly_review);
        let norm = normalize_settings(patched);
        assert!(!norm.autonomy_doc_sync_enabled && !norm.telemetry_weekly_review);
    }
}
