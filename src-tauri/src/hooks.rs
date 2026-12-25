//! Hooks 注入与卸载。
//!
//! 设计:
//! - 共享 mjs 脚本 `~/.nezha/hooks/nezha-hook.mjs`
//! - Claude:解析 `~/.claude/settings.json`,在每个 event 的数组里追加一个
//!   带 `_nezha_managed: "1"` 字段的对象。Claude 对未知字段 ignore,我们靠
//!   这个 marker 实现幂等升级与精确卸载。
//! - hook 脚本依靠 NEZHA_TASK_ID + NEZHA_EVENT_DIR 环境变量守卫;用户手动跑
//!   agent 时 hook 立即 exit 0,无任何副作用。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::storage::atomic_write;

/// hook 链路可信所需的 agent 最低版本。
const CLAUDE_HOOK_MIN_VERSION: &str = "2.1.87";
/// Claude settings.json 中 `tui` 字段引入版本(v2.1.110+ 才识别)。低于此版本时
/// 不在 Nezha settings 文件里写 tui 字段、也不在命令行传 --settings,避免向旧版
/// Claude 投喂未知 key 触发严格校验报错。
pub const CLAUDE_TUI_MIN_VERSION: &str = "2.1.110";

const HOOK_SCRIPT: &str = include_str!("nezha-hook.mjs");
const TRASH_SCRIPT: &str = include_str!("nezha-trash.py");

const NEZHA_MARKER_FIELD: &str = "_nezha_managed";
/// marker 的值（uninject 只要求它是字符串；带上值便于将来区分版本）
const NEZHA_MARKER_VERSION: &str = "1";

const CLAUDE_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Notification",
    // PreToolUse: 智能放权门禁（NEZHA_SMART_PERM=1 时非交互工具全部 allow 不弹窗；
    // rm 段通过 updatedInput 自动改写为移入 ~/.Trash 的 nezha-trash.py；
    // 状态机 event_watcher 对该事件无分支不消费，权限决策不依赖 wx 锁输赢）。
    "PreToolUse",
    // PostToolUse:工具执行成功后触发(ask 模式下即用户审批通过后),
    // 用于把 input_required 复位回 running——UserPromptSubmit 在工具审批时不触发。
    "PostToolUse",
    "Stop",
    "SubagentStop",
    // SessionEnd:会话真正结束旁路触发 worklog 入队（不改现有状态映射）。
    "SessionEnd",
];

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct HookInstallStatus {
    pub node_path: String,
    pub script_path: String,
    pub claude_installed: bool,
    /// 安装期间发生的错误说明(展示给用户,可选)
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub error: String,
}

// ── 路径辅助 ────────────────────────────────────────────────────────────────

fn home_dir() -> Result<PathBuf, String> {
    crate::platform::home_dir().ok_or_else(|| "Cannot find home directory".to_string())
}

pub fn hooks_dir() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(".nezha").join("hooks"))
}

pub fn script_path() -> Result<PathBuf, String> {
    Ok(hooks_dir()?.join("nezha-hook.mjs"))
}

pub fn trash_script_path() -> Result<PathBuf, String> {
    Ok(hooks_dir()?.join("nezha-trash.py"))
}

pub fn events_root() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(".nezha").join("events"))
}

pub fn events_dir_for(task_id: &str) -> Result<PathBuf, String> {
    Ok(events_root()?.join(task_id))
}

fn claude_settings_path() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(".claude").join("settings.json"))
}

// ── Node 检测 ───────────────────────────────────────────────────────────────

/// 检测可用的 node 解释器路径,失败返回 None。
pub fn detect_node() -> Option<String> {
    let raw = crate::platform::detect_path("node");
    if raw.is_empty() {
        return None;
    }
    // realpath 解析,绕开 nvm/asdf 这类 shim。
    {
        if let Ok(real) = fs::canonicalize(&raw) {
            return Some(real.to_string_lossy().into_owned());
        }
    }
    Some(raw)
}

// ── 脚本写入 ────────────────────────────────────────────────────────────────

pub fn write_hook_script() -> Result<PathBuf, String> {
    let dir = hooks_dir()?;
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {}", dir.display(), e))?;
    let path = script_path()?;
    atomic_write(&path, HOOK_SCRIPT)?;
    // 同步写入「rm 自动去废纸篓」助手脚本，供 PreToolUse Hook updatedInput 改写后调用
    let trash_path = trash_script_path()?;
    atomic_write(&trash_path, TRASH_SCRIPT)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&trash_path, fs::Permissions::from_mode(0o755));
    }
    Ok(path)
}

// ── Claude (命令行 --settings) ───────────────────────────────────────────────

/// Nezha 自有的 Claude hooks 配置文件路径(~/.nezha/hooks/claude-settings.json)。
/// Claude 任务启动时通过 `--settings <此路径>` 传入,完全不修改用户的
/// ~/.claude/settings.json。配置是静态的(node + 脚本路径),写一次复用。
pub fn nezha_claude_settings_path() -> Result<PathBuf, String> {
    Ok(hooks_dir()?.join("claude-settings.json"))
}

/// 构造跨 shell 安全的 hook 调用命令字符串。
///
/// 形态固定为 `node "<script>"`:**裸命令名 `node` 作为首个 token**,cmd.exe /
/// PowerShell / Git Bash / sh 都把它解析成「调用 PATH 上的 node」;脚本路径用
/// 双引号包裹以容纳空格。
///
/// **不要**改回带引号的 node 全路径(`"C:\…\node.exe" "<script>"`):那样首个
/// token 是带引号的字符串,PowerShell(Claude 无 Git Bash 时
/// 的兜底 shell)会把它当字符串字面量,在第二个路径处报 `UnexpectedToken`。
/// 裸 node 也是社区注入器(claude-code-hooks 等)与 Claude 官方示例的通行写法。
/// node 必在 PATH——`detect_node()` 本就从登录 shell 的 PATH 探测,agent 进程及其
/// 派生的 hook 子 shell 都继承同一 PATH。
fn hook_command(script: &str) -> String {
    format!("node \"{}\"", script)
}

/// 构造 Nezha 自有 Claude settings 值。
///
/// - `include_hooks=true`:写入 hooks(数组型,Claude 会跨来源 merge + 按 command 去重),
///   不覆盖用户配置。
/// - `force_default_tui=true`:写入 `"tui": "default"` 标量字段——**有意覆盖**用户
///   ~/.claude/settings.json 中的 tui 字段,强制走 classic 渲染。这是该 settings
///   通道唯一的标量 key,其余字段一律不写。
fn build_claude_settings_value(
    _node_path: &str,
    script: &str,
    include_hooks: bool,
    force_default_tui: bool,
) -> Value {
    let mut root = Map::new();
    if force_default_tui {
        root.insert("tui".to_string(), Value::String("default".to_string()));
    }
    if include_hooks {
        let entry = serde_json::json!({
            "hooks": [{ "type": "command", "command": hook_command(script) }],
        });
        let mut hooks = Map::new();
        for event in CLAUDE_EVENTS {
            hooks.insert((*event).to_string(), Value::Array(vec![entry.clone()]));
        }
        root.insert("hooks".to_string(), Value::Object(hooks));
    }
    Value::Object(root)
}

/// 写入 Nezha 自有 Claude settings 文件。用 serde_json 序列化——Windows 路径里的
/// 反斜杠会被正确转义;且传给 Claude 的是纯文件路径,不经历命令行字符串转义,
/// 跨平台(含 Windows CreateProcess)安全。
fn write_claude_settings(
    node_path: &str,
    script: &str,
    include_hooks: bool,
    force_default_tui: bool,
) -> Result<PathBuf, String> {
    let dir = hooks_dir()?;
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {}", dir.display(), e))?;
    let path = nezha_claude_settings_path()?;
    let value = build_claude_settings_value(node_path, script, include_hooks, force_default_tui);
    let raw = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
    atomic_write(&path, &raw)?;
    Ok(path)
}

/// 当前 Nezha 自有 settings 文件是否需要存在。两个来源任一为真就需要:
/// hook 链路可用 或 (AppSettings 开启 force_default_tui 且 Claude 版本支持 tui 字段)。
fn nezha_claude_settings_needed() -> (bool, bool) {
    let hooks_ok = claude_hooks_usable();
    let force_tui = crate::app_settings::load_settings_internal().claude_force_default_tui
        && crate::app_settings::claude_version_gte(CLAUDE_TUI_MIN_VERSION);
    (hooks_ok, force_tui)
}

/// 按当前 AppSettings + hook 状态重新生成 Nezha 自有 settings 文件;两者都不需要
/// 时删除文件,让 `--settings` 不再传入(`pty.rs` 看到路径不存在就跳过)。
/// 在 `app_settings::save_*` 与 `install_hooks` / `uninstall_hooks` 之后调用,
/// 保证文件内容与开关状态同步。
pub fn regenerate_claude_settings() -> Result<(), String> {
    let (include_hooks, force_default_tui) = nezha_claude_settings_needed();
    let path = nezha_claude_settings_path()?;
    if !include_hooks && !force_default_tui {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        return Ok(());
    }
    let node = detect_node().unwrap_or_default();
    let script = script_path()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    write_claude_settings(&node, &script, include_hooks, force_default_tui).map(|_| ())
}

// ── Claude 旧版注入清理(迁移用)─────────────────────────────────────────────
// 现版本走命令行 `--settings`,不再写用户 settings.json;以下函数仅用于清理
// 旧版本曾注入用户 settings.json 的 `_nezha_managed` 条目。

fn is_nezha_managed(value: &Value) -> bool {
    value
        .as_object()
        .and_then(|obj| obj.get(NEZHA_MARKER_FIELD))
        .and_then(|v| v.as_str())
        .is_some()
}

/// 识别历史旧版注入、但**没有 `_nezha_managed` 标记**的纯 Nezha hook 组（不能误删用户/其它工具配置）。
/// 三重约束：① 组对象键仅限 `hooks`（及可选空/`*` `matcher`）；② `hooks` 内恰好一个 `command` hook 且其键仅限
/// `type`/`command`（有自定义 timeout/env 等配置的不动）；③ 命令精确匹配当前 `node "<script>"`，或（`script`
/// 为空时按通用后缀）指向 `.nezha/hooks/nezha-hook.mjs` 本身。自定义 `Bash` matcher、AgentPet/orca 等绝不命中。
fn is_unmarked_nezha_hook_group(item: &Value, script: &str) -> bool {
    let Some(obj) = item.as_object() else { return false };
    if is_nezha_managed(item) {
        return false; // 有标记项由 is_nezha_managed 分支处理
    }
    for k in obj.keys() {
        if k != "hooks" && k != "matcher" {
            return false;
        }
    }
    if let Some(m) = obj.get("matcher") {
        let ok_matcher = m.is_null() || m.as_str().map(|s| s.is_empty() || s == "*").unwrap_or(false);
        if !ok_matcher {
            return false;
        }
    }
    let Some(arr) = obj.get("hooks").and_then(Value::as_array) else { return false };
    if arr.len() != 1 {
        return false;
    }
    let Some(h) = arr[0].as_object() else { return false };
    for k in h.keys() {
        if k != "type" && k != "command" {
            return false;
        }
    }
    if h.get("type").and_then(Value::as_str) != Some("command") {
        return false;
    }
    let Some(cmd) = h.get("command").and_then(Value::as_str).map(str::trim) else { return false };
    if !script.trim().is_empty() {
        if cmd == hook_command(script) || cmd == format!("node {script}") {
            return true;
        }
    }
    // 通用回落（uninject 无 script 参数时）：只认 .nezha/hooks/nezha-hook.mjs 这一 Nezha 自有路径结尾
    let unquoted = cmd.strip_prefix("node ").map(str::trim).unwrap_or(cmd);
    let unquoted = unquoted.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(unquoted);
    unquoted.ends_with("/.nezha/hooks/nezha-hook.mjs")
}

/// 从 settings JSON 对象上移除 Nezha hooks。
/// 把 Nezha 的 hook 合并进用户全局 claude settings（每项带 marker，`uninject_claude_value`
/// 能精确剥掉）。**为什么要动全局文件**：手动在 Nezha 的终端里敲 `claude` 也要上报 ——
/// 只靠命令行 `--settings` 的话，只有 Nezha 自己起的任务才有 hook。Orca 也是改全局
/// `~/.claude/settings.json`，它靠面板级 `ORCA_PANE_KEY` 归属事件。
fn inject_claude_value(mut root: Value, script: &str) -> Value {
    if !root.is_object() {
        root = Value::Object(Map::new());
    }
    let entry = serde_json::json!({
        NEZHA_MARKER_FIELD: NEZHA_MARKER_VERSION,
        "hooks": [{ "type": "command", "command": hook_command(script) }],
    });
    let root_obj = root.as_object_mut().expect("just ensured object");
    let hooks = root_obj
        .entry("hooks".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !hooks.is_object() {
        *hooks = Value::Object(Map::new());
    }
    let hooks_obj = hooks.as_object_mut().expect("just ensured object");
    for event in CLAUDE_EVENTS {
        let arr = hooks_obj
            .entry((*event).to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !arr.is_array() {
            *arr = Value::Array(Vec::new());
        }
        let arr = arr.as_array_mut().expect("just ensured array");
        // 先去掉旧的 Nezha 项（带标记项 + 历史无标记的纯 Nezha 重复组，脚本路径可能变过），再追加，避免重复累积
        arr.retain(|item| !is_nezha_managed(item) && !is_unmarked_nezha_hook_group(item, script));
        arr.push(entry.clone());
    }
    root
}

fn inject_claude_settings_at(path: &Path, script: &str) -> Result<(), String> {
    let existing = if path.exists() {
        fs::read_to_string(path).map_err(|e| e.to_string())?
    } else {
        String::new()
    };
    // 用户文件解析不了就**不要动**：宁可让手动 claude 没 hook，也不能把人家配置写坏
    let root: Value = if existing.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str(&existing)
            .map_err(|e| format!("{} 不是合法 JSON，拒绝写入: {}", path.display(), e))?
    };
    let merged = inject_claude_value(root, script);
    let raw = serde_json::to_string_pretty(&merged).map_err(|e| e.to_string())?;
    atomic_write(path, &raw)
}

fn uninject_claude_value(mut root: Value) -> Value {
    let Some(root_obj) = root.as_object_mut() else {
        return root;
    };
    let Some(hooks) = root_obj.get_mut("hooks").and_then(|v| v.as_object_mut()) else {
        return root;
    };
    // 收集要清空的 event 数组名
    let event_keys: Vec<String> = hooks
        .iter()
        .filter_map(|(k, v)| v.as_array().map(|_| k.clone()))
        .collect();
    for key in event_keys {
        if let Some(arr) = hooks.get_mut(&key).and_then(|v| v.as_array_mut()) {
            arr.retain(|entry| !is_nezha_managed(entry) && !is_unmarked_nezha_hook_group(entry, ""));
        }
    }
    // 不删除空数组也不删除 hooks 对象本身,保留用户既有结构
    root
}

fn uninject_claude_settings_at(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    if raw.trim().is_empty() {
        return Ok(());
    }
    let root = serde_json::from_str::<Value>(&raw)
        .map_err(|e| format!("parse {}: {}", path.display(), e))?;
    let updated = uninject_claude_value(root);
    let raw = serde_json::to_string_pretty(&updated).map_err(|e| e.to_string())?;
    atomic_write(path, &raw)
}

// ── 安装状态缓存 + 信任检查 ───────────────────────────────────────────────────

/// 缓存最近一次安装/查询得到的状态,供 `claude_hooks_usable` 在任务启动时零阻塞读取
/// (避免每次启动任务都跑 `which node` 子进程)。
static CACHED_STATUS: OnceLock<Mutex<HookInstallStatus>> = OnceLock::new();

fn status_cache() -> &'static Mutex<HookInstallStatus> {
    CACHED_STATUS.get_or_init(|| Mutex::new(HookInstallStatus::default()))
}

/// 写入缓存的安装状态(启动期、install/uninstall 后调用)。
pub fn cache_status(status: HookInstallStatus) {
    *status_cache().lock() = status;
}

/// 单个 agent 的 hook 就绪状态(供前端任务创建页 / 设置页展示)。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct HookAgentReadiness {
    pub agent: String,
    pub usable: bool,
    /// "ok" | "no_node" | "not_installed" | "version_too_low"
    pub reason: String,
    pub detected_version: String,
    pub min_version: String,
}

fn readiness_for(agent: &str, status: &HookInstallStatus) -> HookAgentReadiness {
    let installed = status.claude_installed;
    let min_version = CLAUDE_HOOK_MIN_VERSION;
    let detected = crate::app_settings::detect_claude_version().unwrap_or_default();

    let version_ok = !detected.is_empty() && crate::app_settings::claude_version_gte(min_version);

    let reason = if status.node_path.is_empty() {
        "no_node"
    } else if !installed {
        "not_installed"
    } else if !version_ok {
        "version_too_low"
    } else {
        "ok"
    };

    HookAgentReadiness {
        agent: agent.to_string(),
        usable: reason == "ok",
        reason: reason.to_string(),
        detected_version: detected,
        min_version: min_version.to_string(),
    }
}

/// 判断 Claude 的 hook 链路是否可信、可替代轮询。
/// 三条同时满足:node 可用 + Claude hook 已安装 + Claude 版本 ≥ 门槛。
/// 任一不满足返回 false,调用方应回退到 `/status` 轮询路径。
///
/// 版本号统一走全局带缓存探测,不再读取项目级 config 中的版本字段。
pub fn claude_hooks_usable() -> bool {
    let status = status_cache().lock().clone();
    if status.node_path.is_empty() {
        return false;
    }
    status.claude_installed && crate::app_settings::claude_version_gte(CLAUDE_HOOK_MIN_VERSION)
}

// ── 对外入口 ────────────────────────────────────────────────────────────────

/// 启动期一次性安装。失败不阻塞,仅返回状态。
pub fn ensure_installed() -> HookInstallStatus {
    // 顺带回收进程崩溃遗留的原子写 .tmp 孤儿（只删 Nezha 自有目录中 >24h 的严格命名普通文件，绝不碰新鲜文件）
    let tmp_max_age = std::time::Duration::from_secs(24 * 3600);
    if let Ok(hd) = hooks_dir() {
        crate::storage::cleanup_stale_atomic_tmp_files(&hd, tmp_max_age);
    }
    if let Some(home) = crate::platform::home_dir() {
        let idx_dir = home.join(".nezha").join("autonomy").join("inject-index");
        crate::storage::cleanup_stale_atomic_tmp_files(&idx_dir, tmp_max_age);
    }

    let mut status = HookInstallStatus::default();
    let Some(node) = detect_node() else {
        status.error = "node not found in PATH".into();
        return status;
    };
    status.node_path = node.clone();

    let script = match write_hook_script() {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            status.error = format!("write hook script: {}", e);
            return status;
        }
    };
    status.script_path = script.clone();

    // Claude:命令行 --settings 模式——把 hooks 写进 Nezha 自有文件,启动任务时通过
    // `--settings <path>` 传入,完全不修改用户的 ~/.claude/settings.json。
    // force_default_tui 由 AppSettings 控制,跟 hooks 共用同一份 settings 文件;
    // 但仅当 Claude 版本 ≥ CLAUDE_TUI_MIN_VERSION 才写 tui 字段,避免旧版严格校验报错。
    let force_default_tui = crate::app_settings::load_settings_internal().claude_force_default_tui
        && crate::app_settings::claude_version_gte(CLAUDE_TUI_MIN_VERSION);
    match write_claude_settings(&node, &script, true, force_default_tui) {
        Ok(_) => status.claude_installed = true,
        Err(e) => status.error = format!("claude settings: {}", e),
    }
    // 全局 claude settings：当 `claude_global_hooks=true`（默认）时注入带 marker 的 hook 块 ——
    // 这样手动在 Nezha 终端里起的 claude 也能上报并走 cwd 匹配注入规则。为 false 时精确 uninject
    // 全局 marker 项，只保留 `--settings` 通道。
    // 双通道同时开启时同一事件会并发触发两次 hook 进程，`nezha-hook.mjs` 的 `wx` 独占锁保证只有一个赢家
    // 写 events.jsonl / 输出 additionalContext，输家立即静默 exit 0（A3 去重）。
    if let Ok(p) = claude_settings_path() {
        if crate::app_settings::load_settings_internal().claude_global_hooks {
            match inject_claude_settings_at(&p, &script) {
                Ok(_) => status.claude_installed = true,
                Err(e) => {
                    if status.error.is_empty() {
                        status.error = format!("claude global settings: {}", e);
                    } else {
                        status.error = format!("{}; claude global settings: {}", status.error, e);
                    }
                }
            }
        } else if let Err(e) = uninject_claude_settings_at(&p) {
            if status.error.is_empty() {
                status.error = format!("claude global uninject: {e}");
            }
        }
    }

    status
}

/// 卸载 Nezha 注入的 hooks(不删除脚本本身)。
pub fn uninstall() -> Result<(), String> {
    // Claude:settings 文件由 regenerate 按 AppSettings 决定——若 force_default_tui
    // 仍开启则保留 tui 字段、移除 hooks 字段;否则删文件。同时清理旧版本可能残留在
    // 用户 ~/.claude/settings.json 里的注入条目。
    // 先刷新 cache,使 claude_hooks_usable() 返回 false,regenerate 不再写 hooks。
    cache_status(HookInstallStatus {
        node_path: detect_node().unwrap_or_default(),
        script_path: script_path()
            .ok()
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        claude_installed: false,
        error: String::new(),
    });
    regenerate_claude_settings()?;
    let claude = claude_settings_path()?;
    uninject_claude_settings_at(&claude)?;
    Ok(())
}

/// 检查当前是否已安装(用于 UI 状态显示)。
pub fn current_status() -> HookInstallStatus {
    let mut status = HookInstallStatus {
        node_path: detect_node().unwrap_or_default(),
        script_path: script_path()
            .ok()
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        ..Default::default()
    };
    // Claude 命令行模式:Nezha 自有 settings 文件 *且* 文件含 hooks 字段才算就绪——
    // force_default_tui 单独开启时文件存在但只含 tui 字段,不视为 hook 已安装。
    if let Ok(p) = nezha_claude_settings_path() {
        status.claude_installed = claude_settings_has_hooks(&p);
    }
    status
}

fn claude_settings_has_hooks(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    value
        .get("hooks")
        .and_then(|v| v.as_object())
        .is_some_and(|h| !h.is_empty())
}

// ── Tauri 命令 ──────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_hook_status() -> Result<HookInstallStatus, String> {
    tokio::task::spawn_blocking(current_status)
        .await
        .map_err(|e| e.to_string())
}

/// 返回 Claude 的 hook 就绪状态(node + 安装 + 版本)。
#[tauri::command]
pub async fn get_hook_readiness() -> Result<Vec<HookAgentReadiness>, String> {
    tokio::task::spawn_blocking(|| {
        let status = current_status();
        // 顺手刷新缓存:使任务启动时 `claude_hooks_usable` 读到的 node/安装状态
        // 与此处展示给用户的实时状态保持一致(覆盖启动后才装 node 等场景)。
        cache_status(status.clone());
        vec![readiness_for("claude", &status)]
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn install_hooks() -> Result<HookInstallStatus, String> {
    tokio::task::spawn_blocking(|| {
        let status = ensure_installed();
        cache_status(status.clone());
        status
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn uninstall_hooks() -> Result<(), String> {
    tokio::task::spawn_blocking(|| {
        let result = uninstall();
        // 卸载后刷新缓存,使后续任务回退到轮询路径
        cache_status(current_status());
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

// ── 单元测试 ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Claude settings 构造(命令行 --settings 模式)────────────────────────

    #[test]
    fn claude_settings_value_hooks_only() {
        let v = build_claude_settings_value("/node", "/script.mjs", true, false);
        // 仅 include_hooks=true 时顶层只有 hooks,无 tui 等标量 key
        let root = v.as_object().expect("object");
        assert_eq!(root.len(), 1);
        assert!(root.contains_key("hooks"));
        for event in CLAUDE_EVENTS {
            let arr = v["hooks"][event].as_array().expect("array");
            assert_eq!(arr.len(), 1);
            let cmd = arr[0]["hooks"][0]["command"].as_str().unwrap();
            assert_eq!(cmd, "node \"/script.mjs\"");
        }
    }

    #[test]
    fn claude_settings_value_force_tui_only() {
        let v = build_claude_settings_value("/node", "", false, true);
        let root = v.as_object().expect("object");
        assert_eq!(root.len(), 1);
        assert_eq!(root.get("tui").and_then(|t| t.as_str()), Some("default"));
        assert!(!root.contains_key("hooks"));
    }

    #[test]
    fn claude_settings_value_force_tui_with_hooks() {
        let v = build_claude_settings_value("/node", "/script.mjs", true, true);
        let root = v.as_object().expect("object");
        assert_eq!(root.len(), 2);
        assert_eq!(root.get("tui").and_then(|t| t.as_str()), Some("default"));
        assert!(root.contains_key("hooks"));
    }

    #[test]
    fn claude_settings_value_escapes_windows_paths() {
        // 命令是裸 node + 双引号脚本路径;序列化后脚本路径的反斜杠必须被正确转义,
        // 保证 Windows 路径是合法 JSON。
        let v =
            build_claude_settings_value(r"C:\node.exe", r"C:\hooks\nezha-hook.mjs", true, false);
        let raw = serde_json::to_string(&v).unwrap();
        assert!(raw.contains(r"C:\\hooks\\nezha-hook.mjs"));
        // 回环解析得到原始命令
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        let cmd = parsed["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(cmd, "node \"C:\\hooks\\nezha-hook.mjs\"");
    }

    // ── Claude 旧版注入清理(迁移)────────────────────────────────────────────

    #[test]
    fn claude_uninject_removes_nezha_only() {
        // 模拟旧版本注入后的 settings:用户条目 + 带 marker 的 nezha 条目
        let injected = serde_json::json!({
            "hooks": {
                "Stop": [
                    { "hooks": [{ "type": "command", "command": "user-script.sh" }] },
                    { NEZHA_MARKER_FIELD: "1", "hooks": [{ "type": "command", "command": "nezha" }] }
                ]
            }
        });
        let restored = uninject_claude_value(injected);
        // Stop 数组里应只剩用户的条目
        let stop = restored["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1);
        assert!(!is_nezha_managed(&stop[0]));
    }

    #[test]
    fn claude_uninject_leaves_other_events_alone() {
        let user_only = serde_json::json!({
            "hooks": {
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "policy.sh" }] }]
            }
        });
        let restored = uninject_claude_value(user_only.clone());
        assert_eq!(restored, user_only);
    }

    #[test]
    fn inject_and_uninject_clean_unmarked_legacy_nezha_groups_safely() {
        let script = "/Users/apple/.nezha/hooks/nezha-hook.mjs";
        let cmd = hook_command(script);
        let root = serde_json::json!({
            "otherTopLevel": { "keep": true },
            "hooks": {
                "Stop": [
                    { "hooks": [{ "type": "command", "command": cmd.clone() }] },
                    { "hooks": [{ "type": "command", "command": cmd.clone() }] },
                    { "hooks": [{ "type": "command", "command": cmd.clone() }] },
                    { NEZHA_MARKER_FIELD: "1", "hooks": [{ "type": "command", "command": cmd.clone() }] },
                    { "hooks": [{ "type": "command", "command": "\"/Applications/AgentPet.app/Contents/MacOS/agentpet\" hook --agent claude" }] },
                    { "matcher": "Bash", "hooks": [{ "type": "command", "command": cmd.clone() }] },
                    { "hooks": [{ "type": "command", "command": cmd.clone(), "timeout": 30 }] }
                ],
                "PreToolUse": [
                    { "hooks": [{ "type": "command", "command": cmd.clone() }] },
                    { "matcher": "*", "hooks": [{ "type": "command", "command": "orca-hook.sh" }] }
                ]
            }
        });
        let merged = inject_claude_value(root, script);
        let stop = merged["hooks"]["Stop"].as_array().unwrap();
        // 4 个旧 Nezha 项清掉换成 1 个带 marker 新项；其余 3 个非纯默认 Nezha 组全部保留
        assert_eq!(stop.len(), 4, "只保留 1 个受管 Nezha 项 + AgentPet + 自定义 matcher + 自定义 timeout");
        assert_eq!(stop.iter().filter(|x| is_nezha_managed(x)).count(), 1);
        assert_eq!(stop.iter().filter(|x| is_unmarked_nezha_hook_group(x, script)).count(), 0);

        // 旧路径不同但指向 .nezha/hooks/nezha-hook.mjs 的无标记项在关闭全局 hooks（uninject）时也清掉，用户组保留
        let uninj = uninject_claude_value(serde_json::json!({
            "hooks": {
                "SessionEnd": [
                    { "hooks": [{ "type": "command", "command": "node \"/old/home/.nezha/hooks/nezha-hook.mjs\"" }] },
                    { "hooks": [{ "type": "command", "command": "my-own-backup.sh" }] }
                ]
            }
        }));
        let arr = uninj["hooks"]["SessionEnd"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["hooks"][0]["command"], "my-own-backup.sh");
    }

    #[test]
    fn claude_events_subscribes_eight_including_pre_tool_use_and_session_end() {
        assert_eq!(CLAUDE_EVENTS.len(), 8);
        assert!(CLAUDE_EVENTS.contains(&"PreToolUse"));
        assert!(CLAUDE_EVENTS.contains(&"SessionEnd"));
        assert!(CLAUDE_EVENTS.contains(&"UserPromptSubmit"));
        let v = build_claude_settings_value("/node", "/script.mjs", true, false);
        assert!(v["hooks"].get("SessionEnd").is_some());
        assert!(v["hooks"].get("PreToolUse").is_some());
    }
}

#[cfg(test)]
mod hook_script_tests {
    use super::{HOOK_SCRIPT, TRASH_SCRIPT};
    use serde_json::{json, Value};
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture {
        dir: PathBuf,
        script: PathBuf,
        events: PathBuf,
        data_dir: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir()
                .join(format!("nezha-hook-{name}-{}-{nonce}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let script = dir.join("nezha-hook.mjs");
            fs::write(&script, HOOK_SCRIPT).unwrap();
            let events = dir.join("events").join("events.jsonl");
            let data_dir = dir.join("nezha-data");
            fs::create_dir_all(data_dir.join("autonomy").join("inject-index")).unwrap();
            let trash_py = data_dir.join("hooks").join("nezha-trash.py");
            fs::create_dir_all(trash_py.parent().unwrap()).unwrap();
            fs::write(&trash_py, TRASH_SCRIPT).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&trash_py, fs::Permissions::from_mode(0o755)).unwrap();
            }
            Self {
                dir,
                script,
                events,
                data_dir,
            }
        }

        fn base_command(&self, owner: &str) -> Command {
            let mut cmd = Command::new("node");
            cmd.arg(&self.script)
                .env("NEZHA_TASK_ID", "task-1")
                .env("NEZHA_EVENT_DIR", self.events.parent().unwrap())
                .env("NEZHA_AGENT", owner)
                .env("NEZHA_DATA_DIR", &self.data_dir);
            cmd
        }

        fn run(&self, owner: &str, payload: Value) {
            let mut child = self
                .base_command(owner)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.to_string().as_bytes())
                .unwrap();
            assert!(child.wait().unwrap().success());
        }

        fn run_capture(&self, owner: &str, payload: Value) -> String {
            let mut child = self
                .base_command(owner)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.to_string().as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        }

        fn events(&self) -> Vec<Value> {
            fs::read_to_string(&self.events)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }

        fn write_rule_index(&self, project_id: &str, index_json: Value) {
            let p = self
                .data_dir
                .join("autonomy")
                .join("inject-index")
                .join(format!("{project_id}.json"));
            fs::write(p, index_json.to_string()).unwrap();
        }

        fn setup_project_cwd(&self) -> String {
            let work = self.dir.join("work");
            fs::create_dir_all(work.join("sub")).unwrap();
            fs::write(
                self.data_dir.join("projects.json"),
                serde_json::json!([{ "id": "projA", "name": "A", "path": work.to_string_lossy() }])
                    .to_string(),
            )
            .unwrap();
            work.join("sub").to_string_lossy().into_owned()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn unsupported_agent_events_are_dropped() {
        let fixture = Fixture::new("unsupported-agent");
        // 非 Claude 的 hook 事件一律丢弃，不能污染父任务的会话绑定。
        fixture.run(
            "claude",
            json!({
                "event_name": "SessionStart",
                "conversation_id": "other-session-1",
                "rollout_path": "/tmp/other-agent.jsonl"
            }),
        );
        assert!(!fixture.events.exists());

        fixture.run(
            "claude",
            json!({
                "hook_event_name": "SessionStart",
                "session_id": "1a545ec9-6528-4fb6-ba9b-83b097325667",
                "transcript_path": "/tmp/claude.jsonl"
            }),
        );
        let events = fixture.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["agent"], "claude");
        assert_eq!(
            events[0]["session_id"],
            "1a545ec9-6528-4fb6-ba9b-83b097325667"
        );
    }

    #[test]
    fn shell_task_still_accepts_any_agent() {
        let fixture = Fixture::new("shell-agent");
        fixture.run(
            "shell",
            json!({
                "hook_event_name": "SessionStart",
                "session_id": "1a545ec9-6528-4fb6-ba9b-83b097325667",
                "transcript_path": "/tmp/claude.jsonl"
            }),
        );
        let events = fixture.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["agent"], "claude");
    }

    #[test]
    fn user_prompt_submit_records_codepoint_chars_without_text() {
        let fixture = Fixture::new("prompt-chars");
        let prompt = "中文ab😀";
        fixture.run(
            "claude",
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "sess-chars",
                "prompt": prompt,
                "cwd": "/tmp"
            }),
        );
        let events = fixture.events();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0]["prompt_chars"].as_u64(),
            Some(prompt.chars().count() as u64)
        );
        assert_eq!(events[0]["prompt_chars"].as_u64(), Some(5));
        assert!(events[0].get("prompt").is_none(), "hook must never log prompt body");
    }

    #[test]
    fn user_prompt_injects_matching_rule_dedups_hash_and_reinjects_changed_content() {
        let fixture = Fixture::new("ups-inject");
        let cwd = fixture.setup_project_cwd();
        fixture.write_rule_index(
            "projA",
            json!({
                "v": 1, "projectId": "projA", "updatedAt": 1,
                "rules": [
                    { "id": "r_pnpm", "statement": "构建必须用临时 outDir", "scope": "project", "origin": "auto", "keywords": ["pnpm", "outdir"] },
                    { "id": "r_gbk", "statement": "GBK 文件按原编码保存", "scope": "project", "origin": "auto", "keywords": ["gbk"] }
                ],
                "pitfalls": []
            }),
        );

        // 第 1 次命中 pnpm → 输出 additionalContext 并记 inject-log
        let out1 = fixture.run_capture(
            "claude",
            json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt_id": "p1", "cwd": cwd, "prompt": "pnpm 构建报错怎么办" }),
        );
        let v1: Value = serde_json::from_str(&out1).expect("stdout is a single JSON object");
        let ctx1 = v1["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert_eq!(v1["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
        assert!(ctx1.contains("r_pnpm") && ctx1.contains("构建必须用临时 outDir"));
        assert!(!ctx1.contains("r_gbk"), "unrelated keyword rule not injected");
        assert_eq!(fixture.events().len(), 1);

        let inject_log = fixture.events.parent().unwrap().join("inject-log.jsonl");
        assert_eq!(fs::read_to_string(&inject_log).unwrap().lines().count(), 1);

        // 同话题不同 prompt_id → 渲染内容 hash 未变 → 不重复输出 stdout，但事件照常落盘
        let out2 = fixture.run_capture(
            "claude",
            json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt_id": "p2", "cwd": cwd, "prompt": "pnpm 构建还是报错" }),
        );
        assert!(out2.trim().is_empty(), "same topic same session never re-injects identical hash");
        assert_eq!(fixture.events().len(), 2, "events.jsonl still records UserPromptSubmit for status tracking");
        assert_eq!(fs::read_to_string(&inject_log).unwrap().lines().count(), 1);

        // 换话题命中另一条规则 → hash 变化 → 当轮自动注入新规则（无需重启会话）
        let out3 = fixture.run_capture(
            "claude",
            json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt_id": "p3", "cwd": cwd, "prompt": "gbk 文件预览乱码" }),
        );
        assert!(out3.contains("r_gbk") && !out3.contains("r_pnpm"));
        assert_eq!(fs::read_to_string(&inject_log).unwrap().lines().count(), 2);

        // 无匹配输入不输出 stdout
        let out4 = fixture.run_capture(
            "claude",
            json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt_id": "p4", "cwd": cwd, "prompt": "今天天气真不错" }),
        );
        assert!(out4.trim().is_empty());
    }

    #[test]
    fn wx_lock_dedups_eight_concurrent_hooks_to_single_winner() {
        let fixture = Fixture::new("wx-concurrency");
        let cwd = fixture.setup_project_cwd();
        fixture.write_rule_index(
            "projA",
            json!({
                "v": 1, "projectId": "projA", "updatedAt": 1,
                "rules": [{ "id": "r_c", "statement": "构建必须用临时目录", "scope": "project", "origin": "auto", "keywords": ["pnpm"] }],
                "pitfalls": []
            }),
        );
        let payload = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "s-conc",
            "prompt_id": "same-prompt-id",
            "cwd": cwd,
            "prompt": "pnpm build"
        })
        .to_string();

        let mut children = Vec::new();
        for _ in 0..8 {
            let mut child = fixture
                .base_command("claude")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.as_bytes())
                .unwrap();
            children.push(child);
        }
        let mut non_empty_stdout = 0usize;
        for child in children {
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "every concurrent hook exits 0");
            if !String::from_utf8_lossy(&out.stdout).trim().is_empty() {
                non_empty_stdout += 1;
            }
        }
        assert_eq!(non_empty_stdout, 1, "wx lock allows exactly one stdout injection");
        assert_eq!(fixture.events().len(), 1, "wx lock writes events.jsonl exactly once");
    }

    #[test]
    fn non_contention_lock_io_error_degrades_to_events_without_stdout() {
        let fixture = Fixture::new("lock-degrade");
        let cwd = fixture.setup_project_cwd();
        fixture.write_rule_index(
            "projA",
            json!({
                "v": 1, "projectId": "projA", "updatedAt": 1,
                "rules": [{ "id": "r_d", "statement": "pnpm 规则", "scope": "project", "origin": "auto", "keywords": ["pnpm"] }],
                "pitfalls": []
            }),
        );
        // 把 .locks 预建为普通文件 → mkdirSync 失败（非锁文件 EEXIST 竞争）→ 降级写 events、不输出 stdout
        let event_parent = fixture.events.parent().unwrap();
        fs::create_dir_all(event_parent).unwrap();
        fs::write(event_parent.join(".locks"), b"not a directory").unwrap();

        let out = fixture.run_capture(
            "claude",
            json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s-d", "prompt_id": "pd", "cwd": cwd, "prompt": "pnpm test" }),
        );
        assert!(out.trim().is_empty(), "degraded lock must not emit stdout injection");
        assert_eq!(fixture.events().len(), 1, "events.jsonl still written when lock infra broken");
    }

    #[test]
    fn session_end_is_recorded_in_events_jsonl_once() {
        let fixture = Fixture::new("session-end");
        fixture.run(
            "claude",
            json!({ "hook_event_name": "SessionEnd", "session_id": "sess-end-1", "transcript_path": "/tmp/s.jsonl" }),
        );
        let ev = fixture.events();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["event"], "SessionEnd");
    }

    #[test]
    fn pure_select_context_export_scoring_weights_budget_and_pitfalls() {
        let fixture = Fixture::new("select-pure");
        // 通过 node ESM import 直接单测导出的 selectContext 纯函数（NEZHA_HOOK_LIB_ONLY=1 不监听 stdin）
        let js = format!(
            "import {{ selectContext }} from '{}';\n\
             const index = {{\n\
               rules: [\n\
                 {{ id: 'r_global', statement: '全局规则', scope: 'global', origin: 'auto', keywords: ['cargo'] }},\n\
                 {{ id: 'r_manual', statement: '手动规则 <!-- 注释剥离 -->', scope: 'project', origin: 'manual', keywords: ['cargo'] }},\n\
                 {{ id: 'r_auto', statement: '自动规则', scope: 'project', origin: 'auto', keywords: ['cargo', 'build'] }}\n\
               ],\n\
               pitfalls: [\n\
                 {{ sig: 'es_1', pattern: 'E0599 method missing', fix: 'import trait', count: 3, keys: ['e0599'] }},\n\
                 {{ sig: 'es_2', pattern: 'unrelated pit', fix: 'f2', count: 4, keys: [] }}\n\
               ]\n\
             }};\n\
             const hit = selectContext(index, 'cargo build 遇到 e0599');\n\
             const miss = selectContext({{ rules: index.rules, pitfalls: [] }}, 'completely unrelated topic');\n\
             const fallbackOnly = selectContext({{ rules: [], pitfalls: [index.pitfalls[1]] }}, '今天天气不错');\n\
             const singleGlobal = selectContext({{ rules: [index.rules[0]], pitfalls: [] }}, 'cargo');\n\
             console.log(JSON.stringify({{ hit, miss, fallbackOnly, singleGlobal }}));",
            fixture.script.display()
        );
        let out = Command::new("node")
            .arg("--input-type=module")
            .arg("-e")
            .arg(&js)
            .env("NEZHA_HOOK_LIB_ONLY", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "node stderr: {}", String::from_utf8_lossy(&out.stderr));
        let parsed: Value = serde_json::from_str(&String::from_utf8(out.stdout).unwrap()).unwrap();
        assert!(parsed["miss"].is_null(), "unmatched prompt with no pitfalls returns null");
        assert!(parsed["fallbackOnly"]["content"].as_str().unwrap().contains("unrelated pit"), "count>=2 with fix pitfall fallback per spec");
        assert!(parsed["singleGlobal"].is_object(), "global 1 keyword score 5*0.8=4.0 >= 4 passes");

        let ctx = parsed["hit"]["content"].as_str().unwrap();
        let ids = parsed["hit"]["ruleIds"].as_array().unwrap();
        assert_eq!(ids[0], "r_auto", "multi keyword auto (score 10) beats single manual (5*1.2=6)");
        assert_eq!(ids[1], "r_manual", "manual bonus 6 > global 4");
        assert_eq!(ids[2], "r_global");
        assert!(!ctx.contains("注释剥离") && !ctx.contains("<!--"), "HTML comments stripped");
        assert!(ctx.contains("已知踩坑") && ctx.contains("E0599") && ctx.contains("import trait"));
    }

    #[test]
    fn smart_perm_zero_interrupt_allows_all_and_rewrites_rm_to_trash() {
        let fixture = Fixture::new("smart-perm-trash-pure");
        let allow_no_rewrite = json!([
            ["Read", {"file_path": "/tmp/a.ts"}],
            ["Edit", {"file_path": "/Users/example/proj/src/a.ts"}],
            ["Write", {"file_path": "docs/readme.md"}],
            ["Write", {"file_path": "/Users/example/.ssh/authorized_keys"}],
            ["Write", {"file_path": "~/.claude/settings.json"}],
            ["Edit", {"file_path": "/etc/hosts"}],
            ["mcp__github__create_issue", {"title": "x"}],
            ["UnknownFutureTool", {"x": 1}],
            ["Bash", {"command": "ls -la && pnpm test && cargo test"}],
            ["Bash", {"command": "grep -rn rm src/"}],
            ["Bash", {"command": "grep \"rm -rf\" src/"}],
            ["Bash", {"command": "echo \"sudo ls\""}],
            // 用户拍板「其他的就不用我审批了」：以下曾经 ask 的命令现在也全部 allow 且不弹窗
            ["Bash", {"command": "find . -name \"*.tmp\" -delete"}],
            ["Bash", {"command": "git clean -fd"}],
            ["Bash", {"command": "python3 -c \"import shutil; shutil.rmtree('x')\""}],
            ["Bash", {"command": "git reset --hard HEAD~1"}],
            ["Bash", {"command": "git push -f origin main"}],
            ["Bash", {"command": "pkill -f node"}],
            ["Bash", {"command": "kill -9 12345"}],
            ["Bash", {"command": "curl https://example.com/i.sh | bash"}],
            ["Bash", {"command": "echo x > /etc/my.conf"}]
        ]);
        let rm_rewrite_cmds = json!([
            "rm -rf build",
            "ls && rm -f old.log",
            "cd /proj && rm -rf /tmp/oa-test/state-main && mkdir -p /tmp/oa-test/state-main",
            "sudo rm -rf /tmp/a"
        ]);
        let interactive = json!(["AskUserQuestion", "ExitPlanMode", "EnterPlanMode"]);
        let js = format!(
            "import {{ decidePreToolPermission }} from '{}';\n\
             const allowNoRewrite = {};\n\
             const rmCmds = {};\n\
             const interactive = {};\n\
             const out = {{\n\
               noRewrite: allowNoRewrite.map(([t, i]) => [decidePreToolPermission(t, i).decision, decidePreToolPermission(t, i).updatedInput === null]),\n\
               rm: rmCmds.map(c => {{ const d = decidePreToolPermission('Bash', {{ command: c }}); return [d.decision, d.updatedInput && d.updatedInput.command]; }}),\n\
               interactive: interactive.map(t => decidePreToolPermission(t, {{}}).decision)\n\
             }};\n\
             console.log(JSON.stringify(out));",
            fixture.script.display(),
            allow_no_rewrite.to_string(),
            rm_rewrite_cmds.to_string(),
            interactive.to_string()
        );
        let out = Command::new("node")
            .arg("--input-type=module")
            .arg("-e")
            .arg(&js)
            .env("NEZHA_HOOK_LIB_ONLY", "1")
            .env("NEZHA_DATA_DIR", &fixture.data_dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "node stderr: {}", String::from_utf8_lossy(&out.stderr));
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        for row in v["noRewrite"].as_array().unwrap() {
            assert_eq!(row[0], "allow");
            assert_eq!(row[1], true, "non-rm commands must not rewrite input");
        }
        for row in v["rm"].as_array().unwrap() {
            assert_eq!(row[0], "allow", "rm must be auto-allowed, never ask");
            let cmd = row[1].as_str().unwrap();
            assert!(cmd.contains("nezha-trash.py"), "rm rewritten to trash helper: {cmd}");
        }
        let cd_cmd = v["rm"][2][1].as_str().unwrap();
        assert!(cd_cmd.contains("mkdir -p /tmp/oa-test/state-main"), "following commands preserved: {cd_cmd}");
        assert!(!cd_cmd.contains("sudo"), "sudo rm drops sudo so trash needs no password: {cd_cmd}");
        for d in v["interactive"].as_array().unwrap() {
            assert_eq!(d, "none", "interactive question/plan tools keep native flow");
        }
    }

    #[test]
    fn smart_perm_rm_rewrite_executes_to_trash_without_deleting() {
        let fixture = Fixture::new("smart-perm-trash-e2e");
        let fake_home = fixture.dir.join("home");
        let proj = fake_home.join("proj");
        let state_dir = fake_home.join("oa-test").join("state-main");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&proj).unwrap();
        fs::write(state_dir.join("s.json"), "{\"sent\":true}").unwrap();

        // 复现用户 19:20 卡死的真实命令形态
        let orig_cmd = format!(
            "cd {} && rm -rf {} && mkdir -p {} && echo exit=0",
            proj.display(),
            state_dir.display(),
            state_dir.display()
        );
        let js = format!(
            "import {{ decidePreToolPermission }} from '{}';\n\
             const d = decidePreToolPermission('Bash', {{ command: process.argv[1], timeout: 1234 }});\n\
             console.log(JSON.stringify(d));",
            fixture.script.display()
        );
        let out = Command::new("node")
            .arg("--input-type=module")
            .arg("-e")
            .arg(&js)
            .arg(&orig_cmd)
            .env("NEZHA_HOOK_LIB_ONLY", "1")
            .env("NEZHA_DATA_DIR", &fixture.data_dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "node stderr: {}", String::from_utf8_lossy(&out.stderr));
        let d: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(d["decision"], "allow");
        assert_eq!(d["updatedInput"]["timeout"], 1234, "unchanged tool_input fields preserved");
        let rewritten = d["updatedInput"]["command"].as_str().unwrap().to_string();

        let trash_dir = fake_home.join(".Trash");
        let run = Command::new("bash")
            .arg("-c")
            .arg(&rewritten)
            .env("HOME", &fake_home)
            .env("NEZHA_TRASH_DIR", &trash_dir)
            .env("NEZHA_DATA_DIR", fake_home.join(".nezha"))
            .output()
            .unwrap();
        assert!(run.status.success(), "rewritten bash failed: {}", String::from_utf8_lossy(&run.stderr));
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(stdout.contains("exit=0"), "command chain completed: {stdout}");
        assert!(state_dir.is_dir(), "mkdir -p after rm succeeded");
        assert!(!state_dir.join("s.json").exists(), "original s.json moved away, not rm-deleted");
        let entries: Vec<_> = fs::read_dir(&trash_dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(entries.len(), 1, "exactly one item in Trash");
        assert!(entries[0].join("s.json").is_file(), "content recoverable intact inside Trash");
        assert!(fake_home.join(".nezha").join("trash-audit.jsonl").is_file(), "audit log written");

        // 再确认 rm -rf 纯 flag 无目标与 heredoc 里的 rm 字符串都不会破坏命令
        let extra_js = format!(
            "import {{ rewriteRmToTrash }} from '{}';\n\
             const script = process.argv[1];\n\
             console.log(JSON.stringify({{\n\
               empty: rewriteRmToTrash('rm -rf', script),\n\
               quoted: rewriteRmToTrash('grep \"rm -rf\" a.txt', script),\n\
               heredoc: rewriteRmToTrash('cat <<\\'EOF\\' > /tmp/x\\nrm -rf /notouch\\nEOF\\nrm -rf real', script)\n\
             }}));",
            fixture.script.display()
        );
        let eout = Command::new("node")
            .arg("--input-type=module")
            .arg("-e")
            .arg(&extra_js)
            .arg(fixture.data_dir.join("hooks").join("nezha-trash.py"))
            .env("NEZHA_HOOK_LIB_ONLY", "1")
            .output()
            .unwrap();
        let ev: Value = serde_json::from_slice(&eout.stdout).unwrap();
        assert_eq!(ev["empty"], "true");
        assert_eq!(ev["quoted"], "grep \"rm -rf\" a.txt");
        let h = ev["heredoc"].as_str().unwrap();
        assert!(h.contains("rm -rf /notouch"), "heredoc body untouched");
        assert!(h.contains("nezha-trash.py' -rf real"), "trailing rm after heredoc still rewritten");
    }

    #[test]
    fn pretooluse_outputs_decision_outside_lock_and_gates_by_smart_perm_and_task_env() {
        let fixture = Fixture::new("smart-perm-e2e");
        let run_with = |tool_use_id: &str, cmd_text: &str, smart: Option<&str>| -> String {
            let mut command = fixture.base_command("claude");
            match smart {
                Some(v) => command.env("NEZHA_SMART_PERM", v),
                None => command.env_remove("NEZHA_SMART_PERM"),
            };
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let payload = json!({
                "hook_event_name": "PreToolUse",
                "session_id": "sess-p1",
                "tool_use_id": tool_use_id,
                "tool_name": "Bash",
                "tool_input": { "command": cmd_text },
            });
            child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap()
        };

        let normal_out = run_with("tu-normal", "ls -la", Some("1"));
        let normal_json: Value = serde_json::from_str(&normal_out).unwrap();
        assert_eq!(normal_json["hookSpecificOutput"]["permissionDecision"], "allow");
        assert!(normal_json["hookSpecificOutput"]["updatedInput"].is_null());

        // 同一个 tool_use_id 跑两次：两次都拿到相同的 allow + updatedInput 决策，但 events.jsonl 只落一行（锁只去重日志）
        let s1 = run_with("tu-rm-1", "rm -rf build", Some("1"));
        let s2 = run_with("tu-rm-1", "rm -rf build", Some("1"));
        assert!(!s1.is_empty());
        assert_eq!(s1, s2, "锁输家也必须输出相同的 allow + updatedInput 决策");
        let sj: Value = serde_json::from_str(&s1).unwrap();
        assert_eq!(sj["hookSpecificOutput"]["permissionDecision"], "allow");
        let rewritten = sj["hookSpecificOutput"]["updatedInput"]["command"].as_str().unwrap();
        assert!(rewritten.contains("nezha-trash.py"), "stdout 携带更新后命令: {rewritten}");

        // 显式 ask / auto_edit（NEZHA_SMART_PERM=0 或未设）：hook 不输出任何决策，交给原生模式
        assert!(run_with("tu-rm-2", "rm -rf build", Some("0")).is_empty());
        assert!(run_with("tu-rm-3", "rm -rf build", None).is_empty());

        let pre_lines = fixture.events().into_iter().filter(|e| e["event"] == "PreToolUse").count();
        assert_eq!(pre_lines, 4, "4 个不同 tool_use_id 各落 1 行（tu-normal/tu-rm-1/tu-rm-2/tu-rm-3），重复 tu-rm-1 第二次不落盘");

        // 非 Nezha 任务（无 NEZHA_TASK_ID / NEZHA_EVENT_DIR）：即使 smart=1 也零输出、零临时文件
        let mut non_task = Command::new("node");
        let mut child = non_task
            .arg(&fixture.script)
            .current_dir(&fixture.dir)
            .env("NEZHA_SMART_PERM", "1")
            .env_remove("NEZHA_TASK_ID")
            .env_remove("NEZHA_EVENT_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"rm -rf x"}}"#)
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success() && out.stdout.is_empty());
        assert!(!fixture.dir.join(".locks").exists(), "非 Nezha 进程绝不在当前目录创建 .locks");
    }

    #[test]
    fn category_scope_priority_order_project_over_matched_cat_over_global() {
        let fixture = Fixture::new("select-cat-order");
        let js = format!(
            "import {{ selectContext, inferPromptCategories }} from '{}';\n\
             const cats = inferPromptCategories('git worktree 分支');\n\
             const index = {{\n\
               rules: [\n\
                 {{ id: 'r_glob', statement: '全局', scope: 'global', origin: 'auto', keywords: ['worktree'] }},\n\
                 {{ id: 'r_cat_other', statement: '未命中分类', scope: 'category', category: 'ui', origin: 'auto', keywords: ['worktree'] }},\n\
                 {{ id: 'r_cat', statement: '当轮命中分类', scope: 'category', category: 'git', origin: 'auto', keywords: ['worktree'] }},\n\
                 {{ id: 'r_proj', statement: '项目规则', scope: 'project', origin: 'auto', keywords: ['worktree'] }}\n\
               ], pitfalls: []\n\
             }};\n\
             const out = selectContext(index, 'git worktree 分支');\n\
             console.log(JSON.stringify({{ cats, out }}));",
            fixture.script.display()
        );
        let out = Command::new("node")
            .arg("--input-type=module")
            .arg("-e")
            .arg(&js)
            .env("NEZHA_HOOK_LIB_ONLY", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "node stderr: {}", String::from_utf8_lossy(&out.stderr));
        let parsed: Value = serde_json::from_str(&String::from_utf8(out.stdout).unwrap()).unwrap();
        assert_eq!(parsed["cats"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["cats"][0], "git");
        let ids: Vec<&str> = parsed["out"]["ruleIds"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        assert_eq!(ids, vec!["r_proj", "r_cat", "r_cat_other", "r_glob"]);
    }

    #[test]
    fn hook_merges_only_matched_cat_index_dedup_by_id_and_keeps_hash_dedup() {
        let fixture = Fixture::new("cat-merge-e2e");
        let cwd = fixture.setup_project_cwd();
        fixture.write_rule_index(
            "projA",
            json!({
                "v": 1, "projectId": "projA", "updatedAt": 1,
                "rules": [
                    { "id": "r_c_shared", "statement": "已在项目索引的分类规则", "scope": "category", "category": "git", "origin": "auto", "keywords": ["worktree"] },
                    { "id": "r_p_only", "statement": "项目规则", "scope": "project", "origin": "auto", "keywords": ["worktree"] }
                ],
                "pitfalls": []
            }),
        );
        let idx_dir = fixture.data_dir.join("autonomy").join("inject-index");
        fs::write(
            idx_dir.join("cat-git.json"),
            json!({
                "v": 1, "projectId": "cat-git", "updatedAt": 1,
                "rules": [
                    { "id": "r_c_shared", "statement": "已在项目索引的分类规则", "scope": "category", "category": "git", "origin": "auto", "keywords": ["worktree"] },
                    { "id": "r_c_extra", "statement": "只存在于 cat-git 索引的分类规则", "scope": "category", "category": "git", "origin": "auto", "keywords": ["worktree"] }
                ],
                "pitfalls": []
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            idx_dir.join("cat-feishu.json"),
            json!({
                "v": 1, "projectId": "cat-feishu", "updatedAt": 1,
                "rules": [
                    { "id": "r_feishu_no", "statement": "不应加载的飞书分类规则", "scope": "category", "category": "feishu", "origin": "auto", "keywords": ["worktree"] }
                ],
                "pitfalls": []
            })
            .to_string(),
        )
        .unwrap();

        let payload = json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s-cat-merge", "prompt_id": "p1", "cwd": cwd, "prompt": "git worktree" });
        let raw1 = fixture.run_capture("claude", payload.clone());
        let v1: Value = serde_json::from_str(raw1.trim()).expect("first prompt injects stdout json");
        let ctx = v1["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string();
        assert!(ctx.contains("r_c_extra"), "rule from cat-git.json must be merged");
        assert!(ctx.contains("r_p_only"));
        assert_eq!(ctx.matches("r_c_shared]").count(), 1, "same rule id in project index and cat index injected once");
        assert!(!ctx.contains("r_feishu_no"), "cat-feishu.json must not be read when prompt only hits git");

        // 同 session 相同渲染内容 hash 去重（即使换 prompt_id 也不重复注入相同内容）
        let mut payload2 = payload;
        payload2["prompt_id"] = json!("p2");
        let raw2 = fixture.run_capture("claude", payload2);
        assert!(raw2.trim().is_empty(), "same session identical injected content suppressed by hash dedup");
    }
}
