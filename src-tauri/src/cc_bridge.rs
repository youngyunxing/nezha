//! 本地 `cc-connect` 微信同款桥 → 飞书远程入口（`docs/dispatcher-prd.md` §9.0）：
//! - 零配置读 `~/.cc-connect/config.toml`（management port/token 绝不 Serialize 到前端、绝不写日志），HTTP 只打 `127.0.0.1` 回环且禁重定向；
//! - 官方 `/setup/feishu/begin|poll|save` 授权流：追加 `feishu` 平台到目标微信桥项目（保留原 `weixin` 不动、`allow_from` 锁本人 open_id）；
//! - 保存前自动备份原配置到私有目录；保存后走官方 `/restart`（exec 原地自重启，用 `uptime_seconds` 回落确认重启真实发生）并轮询到飞书实例上线；
//! - 远程权限与问答审批由 cc-connect `claudecode` + `mode="default"` 原生权限按钮卡承担（`perm:allow`/`perm:deny`/`perm:allow_all`）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use crate::autonomy::store::{ensure_private_dir, ensure_private_file, truncate_chars, write_text_atomic};

const DEFAULT_MGMT_PORT: u16 = 9820;
const MAX_MGMT_BODY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub(crate) struct CcConfigInfo {
    pub management_enabled: bool,
    pub management_port: u16,
    pub management_token: String,
    pub target_project_name: Option<String>,
    pub target_has_feishu_platform: bool,
    pub target_has_weixin_platform: bool,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CcBindSnapshot {
    pub in_progress: bool,
    pub status: String,
    pub message: String,
    pub qr_url: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CcBridgeStatus {
    pub config_found: bool,
    pub management_enabled: bool,
    pub management_reachable: bool,
    pub version: String,
    pub target_project_name: Option<String>,
    pub weixin_platform_present: bool,
    pub feishu_configured: bool,
    pub feishu_running: bool,
    pub agent_mode: String,
    pub remote_approval_supported: bool,
    pub bind: CcBindSnapshot,
}

fn bind_slot() -> &'static Mutex<CcBindSnapshot> {
    static SLOT: OnceLock<Mutex<CcBindSnapshot>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(CcBindSnapshot { in_progress: false, status: "idle".into(), message: String::new(), qr_url: None }))
}

static BIND_RUNNING: AtomicBool = AtomicBool::new(false);

fn update_bind_state<F: FnOnce(&mut CcBindSnapshot)>(f: F) -> CcBindSnapshot {
    // 同步短块内完成加锁、修改与克隆，绝不跨 await 持锁
    let mut guard = bind_slot().lock();
    f(&mut guard);
    guard.clone()
}

fn read_bind_state() -> CcBindSnapshot {
    bind_slot().lock().clone()
}

fn emit_bind(app: &AppHandle, snap: &CcBindSnapshot) {
    let _ = app.emit("cc-bridge:bind-progress", snap.clone());
}

fn set_bind_and_emit(app: &AppHandle, status: &str, in_progress: bool, qr_url: Option<String>, message: String) {
    let snap = update_bind_state(|b| {
        b.status = status.to_string();
        b.in_progress = in_progress;
        b.qr_url = qr_url;
        b.message = message;
    });
    emit_bind(app, &snap);
}

fn platform_types_of_project(proj: &toml::Value) -> Vec<String> {
    proj.get("platforms")
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p.get("type").and_then(|t| t.as_str()).map(|s| s.trim().to_lowercase()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

pub(crate) fn parse_cc_config_toml(raw: &str) -> Result<CcConfigInfo, String> {
    // 不回显 toml 解析错误原文（避免报错片段引用含 secret 的行）
    let v: toml::Value = toml::from_str(raw).map_err(|_| "cc-connect config.toml TOML 语法解析失败".to_string())?;
    let mgmt = v.get("management");
    let management_enabled = mgmt.and_then(|m| m.get("enabled")).and_then(|x| x.as_bool()).unwrap_or(false);
    let management_port = mgmt
        .and_then(|m| m.get("port"))
        .and_then(|x| x.as_integer())
        .filter(|p| *p >= 1 && *p <= 65535)
        .map(|p| p as u16)
        .unwrap_or(DEFAULT_MGMT_PORT);
    let management_token = mgmt
        .and_then(|m| m.get("token"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let projects = v.get("projects").and_then(|p| p.as_array()).cloned().unwrap_or_default();
    let is_feishu_type = |t: &str| t == "feishu" || t == "lark";
    let mut chosen: Option<(Option<String>, Vec<String>)> = None;

    // 优先精确名 claude-weixin
    for p in &projects {
        if p.get("name").and_then(|n| n.as_str()) == Some("claude-weixin") {
            let name = p.get("name").and_then(|n| n.as_str()).map(str::to_string);
            chosen = Some((name, platform_types_of_project(p)));
            break;
        }
    }
    // 否则第一个平台含 weixin 的项目
    if chosen.is_none() {
        for p in &projects {
            let types = platform_types_of_project(p);
            if types.iter().any(|t| t == "weixin") {
                let name = p.get("name").and_then(|n| n.as_str()).map(str::to_string);
                chosen = Some((name, types));
                break;
            }
        }
    }

    let (target_project_name, target_types) = chosen.unwrap_or((None, Vec::new()));
    let target_has_feishu_platform = target_types.iter().any(|t| is_feishu_type(t));
    let target_has_weixin_platform = target_types.iter().any(|t| t == "weixin");

    Ok(CcConfigInfo {
        management_enabled,
        management_port,
        management_token,
        target_project_name,
        target_has_feishu_platform,
        target_has_weixin_platform,
    })
}

fn cc_config_path() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "找不到用户 home 目录".to_string())?;
    Ok(home.join(".cc-connect").join("config.toml"))
}

pub(crate) fn percent_encode_path_seg(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn is_official_feishu_auth_url(url: &str) -> bool {
    url.starts_with("https://accounts.feishu.cn/") || url.starts_with("https://accounts.larksuite.com/")
}

fn mgmt_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("HTTP 客户端初始化失败：{}", e.without_url()))
}

/// 仅向 127.0.0.1 回环 cc-connect 管理端口发请求（禁重定向防 token 外泄）；解析 `{ok,data,error}` 信封。
async fn mgmt_request(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let url = format!("http://127.0.0.1:{port}{path}");
    let mut req = client.request(method, url);
    if !token.trim().is_empty() {
        req = req.bearer_auth(token.trim());
    }
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().await.map_err(|e| format!("cc-connect 连接失败：{}", e.without_url()))?;
    let status = resp.status();
    if let Some(len) = resp.content_length() {
        if len > MAX_MGMT_BODY_BYTES as u64 {
            return Err("cc-connect 响应体积超限".into());
        }
    }
    let bytes = resp.bytes().await.map_err(|e| format!("cc-connect 读取响应失败：{}", e.without_url()))?;
    if bytes.len() > MAX_MGMT_BODY_BYTES {
        return Err("cc-connect 响应体积超限".into());
    }
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| format!("cc-connect 响应非 JSON（HTTP {}）", status.as_u16()))?;
    let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(status.is_success());
    if !status.is_success() || !ok {
        let err_msg = v.get("error").and_then(Value::as_str).unwrap_or("请求未成功");
        return Err(truncate_chars(err_msg, 160).0);
    }
    Ok(v.get("data").cloned().unwrap_or(v))
}

struct LiveProbe {
    reachable: bool,
    version: String,
    feishu_running: bool,
    agent_mode: String,
}

async fn probe_live(client: &reqwest::Client, cfg: &CcConfigInfo) -> LiveProbe {
    if !cfg.management_enabled {
        return LiveProbe { reachable: false, version: String::new(), feishu_running: false, agent_mode: String::new() };
    }
    let status_res = mgmt_request(
        client,
        cfg.management_port,
        &cfg.management_token,
        reqwest::Method::GET,
        "/api/v1/status",
        None,
    )
    .await;
    let Ok(st) = status_res else {
        return LiveProbe { reachable: false, version: String::new(), feishu_running: false, agent_mode: String::new() };
    };
    let version = st.get("version").and_then(Value::as_str).unwrap_or("").to_string();
    let mut feishu_running = false;
    let mut agent_mode = String::new();
    if let Some(pname) = cfg.target_project_name.as_deref() {
        let path = format!("/api/v1/projects/{}", percent_encode_path_seg(pname));
        if let Ok(d) = mgmt_request(client, cfg.management_port, &cfg.management_token, reqwest::Method::GET, &path, None).await {
            agent_mode = d.get("agent_mode").and_then(Value::as_str).unwrap_or("").to_string();
            if let Some(plats) = d.get("platforms").and_then(Value::as_array) {
                feishu_running = plats.iter().any(|p| {
                    matches!(p.get("type").and_then(Value::as_str), Some("feishu") | Some("lark"))
                        && p.get("connected").and_then(Value::as_bool).unwrap_or(true)
                });
            }
        }
    }
    LiveProbe { reachable: true, version, feishu_running, agent_mode }
}

#[tauri::command]
pub async fn cc_bridge_get_status() -> Result<CcBridgeStatus, String> {
    let path = cc_config_path()?;
    let raw = match tokio::fs::read_to_string(&path).await {
        Ok(s) => s,
        Err(_) => {
            return Ok(CcBridgeStatus {
                config_found: false,
                management_enabled: false,
                management_reachable: false,
                version: String::new(),
                target_project_name: None,
                weixin_platform_present: false,
                feishu_configured: false,
                feishu_running: false,
                agent_mode: String::new(),
                remote_approval_supported: false,
                bind: read_bind_state(),
            });
        }
    };
    let cfg = parse_cc_config_toml(&raw)?;
    let client = mgmt_client()?;
    let probe = probe_live(&client, &cfg).await;
    let remote_approval_supported = probe.feishu_running && probe.agent_mode == "default";
    Ok(CcBridgeStatus {
        config_found: true,
        management_enabled: cfg.management_enabled,
        management_reachable: probe.reachable,
        version: probe.version,
        target_project_name: cfg.target_project_name,
        weixin_platform_present: cfg.target_has_weixin_platform,
        feishu_configured: cfg.target_has_feishu_platform,
        feishu_running: probe.feishu_running,
        agent_mode: probe.agent_mode,
        remote_approval_supported,
        bind: read_bind_state(),
    })
}

#[tauri::command]
pub async fn cc_bridge_open_auth_page(app: AppHandle) -> Result<(), String> {
    let snap = read_bind_state();
    let url = snap.qr_url.filter(|u| !u.trim().is_empty()).ok_or_else(|| "授权链接尚未生成或已失效，请先点击「一键接入飞书」".to_string())?;
    if !is_official_feishu_auth_url(&url) {
        return Err("授权链接非飞书/Lark 官方域名，已拒绝打开".into());
    }
    use tauri_plugin_opener::OpenerExt;
    app.opener().open_url(url, None::<&str>).map_err(|e| format!("打开系统浏览器失败：{e}"))
}

struct BindRunningGuard;
impl Drop for BindRunningGuard {
    fn drop(&mut self) {
        BIND_RUNNING.store(false, Ordering::SeqCst);
    }
}

#[tauri::command]
pub async fn cc_bridge_start_feishu_bind(app: AppHandle) -> Result<(), String> {
    let path = cc_config_path()?;
    let raw = tokio::fs::read_to_string(&path).await.map_err(|_| "未找到本地 ~/.cc-connect/config.toml".to_string())?;
    let cfg = parse_cc_config_toml(&raw)?;
    if !cfg.management_enabled {
        return Err("本地 cc-connect 的 management API 未启用（需 [management] enabled = true）".into());
    }
    let target_name = cfg.target_project_name.clone().ok_or_else(|| "未在 cc-connect 找到给微信用的项目（claude-weixin 或含 weixin 平台的项目）".to_string())?;

    // 已配置飞书平台：绝不覆盖已有机器人凭证；若运行实例尚未加载则优雅重启使其上线
    if cfg.target_has_feishu_platform {
        let client = mgmt_client()?;
        let probe = probe_live(&client, &cfg).await;
        if probe.feishu_running {
            set_bind_and_emit(&app, "connected", false, None, "飞书平台已在线运行（原配置未改动），可直接在飞书与机器人对话并远程审批权限。".into());
            return Ok(());
        }
        if BIND_RUNNING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Ok(());
        }
        set_bind_and_emit(&app, "restarting", true, None, "飞书配置已存在但运行实例未加载，正在优雅重启本地 cc-connect 使其上线…".into());
        tauri::async_runtime::spawn(async move {
            let _guard = BindRunningGuard;
            match restart_cc_and_wait_online(&app, &client, cfg.management_port, &cfg.management_token, &target_name).await {
                Ok(msg) => set_bind_and_emit(&app, "connected", false, None, msg),
                Err(e) => set_bind_and_emit(&app, "failed", false, None, e),
            }
        });
        return Ok(());
    }

    if BIND_RUNNING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return Err("飞书绑定任务正在进行中，请按下方进度提示操作或稍候".into());
    }

    set_bind_and_emit(&app, "starting", true, None, "正在向本地 cc-connect 请求飞书官方授权链接…".into());
    tauri::async_runtime::spawn(async move {
        let _guard = BindRunningGuard;
        let result = run_feishu_bind_flow(&app, cfg, target_name).await;
        match result {
            Ok(msg) => set_bind_and_emit(&app, "connected", false, None, msg),
            Err(e) => set_bind_and_emit(&app, "failed", false, None, e),
        }
    });
    Ok(())
}

async fn run_feishu_bind_flow(app: &AppHandle, cfg: CcConfigInfo, target_name: String) -> Result<String, String> {
    let client = mgmt_client()?;
    // 1) begin
    let begin = mgmt_request(&client, cfg.management_port, &cfg.management_token, reqwest::Method::POST, "/api/v1/setup/feishu/begin", Some(json!({}))).await?;
    let device_code = begin.get("device_code").and_then(Value::as_str).unwrap_or("").to_string();
    let qr_url = begin.get("qr_url").and_then(Value::as_str).unwrap_or("").to_string();
    if device_code.is_empty() || qr_url.is_empty() || !is_official_feishu_auth_url(&qr_url) {
        return Err("cc-connect 返回的飞书授权信息不完整或域名非官方域名，已终止".into());
    }
    let interval_secs = begin.get("interval").and_then(Value::as_u64).unwrap_or(3).max(2);
    let expires_secs = begin.get("expires_in").and_then(Value::as_u64).unwrap_or(300).clamp(60, 900);

    set_bind_and_emit(
        app,
        "qr_ready",
        true,
        Some(qr_url),
        "请点击下方「打开飞书授权页」在官方页确认（或手机飞书扫页面二维码）；确认后这里自动保存并上线，无需再点按钮。".into(),
    );

    // 2) poll
    let deadline = Instant::now() + Duration::from_secs(expires_secs);
    let mut poll_base_url = String::new();
    let mut poll_round = 0u32;
    let completed = loop {
        if Instant::now() >= deadline {
            return Err("飞书授权超时未完成，请重新点击「一键接入飞书」获取新的授权链接".into());
        }
        tokio::time::sleep(Duration::from_secs(interval_secs)).await;
        poll_round += 1;
        let body = json!({ "device_code": device_code, "base_url": poll_base_url });
        let polled = match mgmt_request(&client, cfg.management_port, &cfg.management_token, reqwest::Method::POST, "/api/v1/setup/feishu/poll", Some(body)).await {
            Ok(v) => v,
            Err(_) => continue, // 单次网络抖动不终止整个轮询，下轮继续直到 deadline
        };
        if let Some(bu) = polled.get("base_url").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            poll_base_url = bu.to_string();
        }
        let st = polled.get("status").and_then(Value::as_str).unwrap_or("pending");
        match st {
            "completed" => {
                let app_id = polled.get("app_id").and_then(Value::as_str).unwrap_or("").to_string();
                let app_secret = polled.get("app_secret").and_then(Value::as_str).unwrap_or("").to_string();
                if app_id.is_empty() || app_secret.is_empty() {
                    return Err("飞书授权完成但未返回完整应用凭证，未写入任何配置".into());
                }
                let owner = polled.get("owner_open_id").and_then(Value::as_str).unwrap_or("").to_string();
                let ptype = if polled.get("platform").and_then(Value::as_str) == Some("lark") { "lark" } else { "feishu" };
                break (app_id, app_secret, owner, ptype.to_string());
            }
            "denied" => return Err("飞书授权被取消/拒绝，未修改任何配置".into()),
            "expired" | "expired_token" => return Err("飞书授权链接已过期，未修改任何配置；请重新发起绑定".into()),
            "error" => {
                let e = polled.get("error").and_then(Value::as_str).unwrap_or("未知错误");
                return Err(format!("飞书授权返回错误：{}", truncate_chars(e, 120).0));
            }
            _ => {
                if poll_round % 4 == 1 {
                    set_bind_and_emit(
                        app,
                        "polling",
                        true,
                        read_bind_state().qr_url,
                        "正在等待你在飞书官方页完成授权确认…（确认后将自动写入并上线）".into(),
                    );
                }
            }
        }
    };
    let (app_id, app_secret, owner_open_id, platform_type) = completed;

    // 3) 备份原配置 + save
    set_bind_and_emit(app, "saving", true, None, "授权成功！正在备份原 cc-connect 配置并把飞书追加到微信同款桥项目…".into());
    let config_path = cc_config_path()?;
    let raw_backup = tokio::fs::read_to_string(&config_path).await.map_err(|_| "读取原 cc-connect 配置失败，未执行写入".to_string())?;
    let home = crate::platform::home_dir().ok_or_else(|| "找不到 home 目录".to_string())?;
    let backup_dir = home.join(".nezha").join("backups").join("cc-connect");
    ensure_private_dir(&backup_dir)?;
    let backup_file = backup_dir.join(format!("config-{}.toml", chrono::Local::now().timestamp_millis()));
    write_text_atomic(&backup_file, &raw_backup)?;
    ensure_private_file(&backup_file)?;

    let save_body = json!({
        "project": target_name,
        "app_id": app_id,
        "app_secret": app_secret,
        "platform_type": platform_type,
        "owner_open_id": owner_open_id,
        "work_dir": "",
        "agent_type": "",
    });
    mgmt_request(&client, cfg.management_port, &cfg.management_token, reqwest::Method::POST, "/api/v1/setup/feishu/save", Some(save_body))
        .await
        .map_err(|e| format!("写入 cc-connect 配置失败（原配置已备份未丢）：{e}"))?;

    // 确认磁盘配置里目标项目确有飞书平台
    let after_raw = tokio::fs::read_to_string(&config_path).await.map_err(|_| "保存后读取配置失败".to_string())?;
    let after_cfg = parse_cc_config_toml(&after_raw)?;
    if !after_cfg.target_has_feishu_platform {
        return Err("保存接口返回成功但配置中未找到新飞书平台（原配置已备份），已停止重启".into());
    }

    // 4) 优雅重启 cc-connect 并确认 uptime 回落，再等新飞书平台实例上线
    restart_cc_and_wait_online(app, &client, cfg.management_port, &cfg.management_token, &target_name).await
}

async fn restart_cc_and_wait_online(
    app: &AppHandle,
    client: &reqwest::Client,
    port: u16,
    token: &str,
    target_name: &str,
) -> Result<String, String> {
    set_bind_and_emit(app, "restarting", true, None, "正在优雅重启本地 cc-connect（定时任务自动恢复、微信桥原样保留）并等待飞书上线…".into());
    let uptime_before = mgmt_request(client, port, token, reqwest::Method::GET, "/api/v1/status", None)
        .await
        .ok()
        .and_then(|d| d.get("uptime_seconds").and_then(Value::as_u64))
        .unwrap_or(0);

    let _ = mgmt_request(client, port, token, reqwest::Method::POST, "/api/v1/restart", Some(json!({}))).await;

    let restart_deadline = Instant::now() + Duration::from_secs(60);
    let mut restarted_ok = false;
    while Instant::now() < restart_deadline {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if let Ok(d) = mgmt_request(client, port, token, reqwest::Method::GET, "/api/v1/status", None).await {
            let up = d.get("uptime_seconds").and_then(Value::as_u64).unwrap_or(u64::MAX);
            if uptime_before == 0 || up < uptime_before {
                restarted_ok = true;
                break;
            }
        }
    }
    if !restarted_ok {
        return Err("60 秒内未确认 cc-connect 完成自重启（配置与原配置备份均已保留）；可稍后手动重启 cc-connect 使飞书生效".into());
    }

    let proj_deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < proj_deadline {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let path = format!("/api/v1/projects/{}", percent_encode_path_seg(target_name));
        if let Ok(d) = mgmt_request(client, port, token, reqwest::Method::GET, &path, None).await {
            let online = d.get("platforms").and_then(Value::as_array).map(|arr| {
                arr.iter().any(|p| matches!(p.get("type").and_then(Value::as_str), Some("feishu") | Some("lark")))
            }).unwrap_or(false);
            if online {
                return Ok(format!(
                    "飞书已上线并接入「{target_name}」（原微信通道未改动）！在飞书 App 给新授权的机器人发消息即可远程指挥 Claude Code；权限请求会推成「允许 / 拒绝 / 全部允许」按钮卡可直接远程审批，提问也会推选项卡。"
                ));
            }
        }
    }

    Err("cc-connect 已重启，但 45 秒内未在运行实例中确认到飞书平台；可点「刷新状态」继续观察".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn parse_config_prefers_claude_weixin_and_never_confuses_other_feishu_projects() {
        let toml = r#"
[management]
enabled = true
port = 9820
token = "super-secret-mgmt-token-value"

[[projects]]
name = "claude-work"
[[projects.platforms]]
type = "feishu"
[projects.platforms.options]
app_id = "cli_xxx"
app_secret = "do-not-touch"

[[projects]]
name = "claude-weixin"
[projects.agent]
type = "claudecode"
[projects.agent.options]
mode = "default"
work_dir = "/Users/a/wx"
[[projects.platforms]]
type = "weixin"
"#;
        let info = parse_cc_config_toml(toml).unwrap();
        assert!(info.management_enabled);
        assert_eq!(info.management_port, 9820);
        assert_eq!(info.management_token, "super-secret-mgmt-token-value");
        assert_eq!(info.target_project_name.as_deref(), Some("claude-weixin"));
        assert!(info.target_has_weixin_platform);
        assert!(!info.target_has_feishu_platform, "must inspect target project's platforms, not other project's feishu");

        let toml2 = toml.replace("name = \"claude-weixin\"", "name = \"my-wx\"");
        let info2 = parse_cc_config_toml(&toml2).unwrap();
        assert_eq!(info2.target_project_name.as_deref(), Some("my-wx"), "falls back to first project with weixin platform");

        // 已在目标项目配了 feishu 时能识别
        let toml3 = toml.replace("[[projects.platforms]]\ntype = \"weixin\"", "[[projects.platforms]]\ntype = \"weixin\"\n[[projects.platforms]]\ntype = \"feishu\"");
        assert!(parse_cc_config_toml(&toml3).unwrap().target_has_feishu_platform);

        assert!(parse_cc_config_toml("management = [broken").is_err());
    }

    #[test]
    fn path_encoding_and_official_url_guard() {
        assert_eq!(percent_encode_path_seg("claude-weixin"), "claude-weixin");
        assert_eq!(percent_encode_path_seg("项目 A"), "%E9%A1%B9%E7%9B%AE%20A");
        assert!(is_official_feishu_auth_url("https://accounts.feishu.cn/oauth/verify?code=x"));
        assert!(is_official_feishu_auth_url("https://accounts.larksuite.com/oauth/verify"));
        for bad in [
            "http://accounts.feishu.cn/x",
            "https://accounts.feishu.cn.evil.com/x",
            "https://evil.com/accounts.feishu.cn/",
            "file:///etc/passwd",
        ] {
            assert!(!is_official_feishu_auth_url(bad), "reject {bad}");
        }
    }

    /// loopback 测试：验证 Bearer header 发送、信封解析、DTO 序列化绝不包含 management token。
    #[test]
    fn loopback_mgmt_http_envelope_auth_and_no_secret_leak() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let secret = "loopback-secret-token-abcdef1234567890";

        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if raw.windows(4).any(|w| w == b"\r\n\r\n") || raw.len() > 16384 {
                        break;
                    }
                }
                let req_text = String::from_utf8_lossy(&raw).to_string();
                let header_lower = req_text.to_ascii_lowercase();
                let has_auth = header_lower.contains(&format!("authorization: bearer {secret}").to_ascii_lowercase());
                let body = if has_auth {
                    r#"{"ok":true,"data":{"version":"v1.4.1-test","uptime_seconds":123}}"#.to_string()
                } else {
                    r#"{"ok":false,"error":"unauthorized: missing or invalid token"}"#.to_string()
                };
                let code = if has_auth { "200 OK" } else { "401 Unauthorized" };
                let resp = format!(
                    "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let client = mgmt_client().unwrap();
            let ok = mgmt_request(&client, port, secret, reqwest::Method::GET, "/api/v1/status", None).await.unwrap();
            assert_eq!(ok["version"], "v1.4.1-test");
            assert_eq!(ok["uptime_seconds"], 123);

            let bad = mgmt_request(&client, port, "wrong-token", reqwest::Method::GET, "/api/v1/status", None).await.unwrap_err();
            assert!(bad.contains("unauthorized"));
            assert!(!bad.contains(secret));

            // 验证 DTO 序列化不含 token 字段值
            let status = CcBridgeStatus {
                config_found: true,
                management_enabled: true,
                management_reachable: true,
                version: ok["version"].as_str().unwrap().to_string(),
                target_project_name: Some("claude-weixin".into()),
                weixin_platform_present: true,
                feishu_configured: true,
                feishu_running: true,
                agent_mode: "default".into(),
                remote_approval_supported: true,
                bind: read_bind_state(),
            };
            let ser = serde_json::to_string(&status).unwrap();
            assert!(!ser.contains(secret), "status DTO must never contain management token");
            assert!(ser.contains("\"remoteApprovalSupported\":true"));
        });
        let _ = handle.join();
    }

    /// 只读实机验证：对正在运行的生产 cc-connect 做 GET 探测（不改配置、不重启），并确认 token 不出现在 DTO 中。
    #[test]
    #[ignore]
    fn live_cc_connect_readonly_status_probe_matches_machine() {
        let cfg_raw = std::fs::read_to_string(cc_config_path().unwrap()).unwrap();
        let real_token = parse_cc_config_toml(&cfg_raw).unwrap().management_token;
        assert!(!real_token.is_empty());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let st = cc_bridge_get_status().await.unwrap();
            assert!(st.config_found && st.management_reachable, "cc-connect management should be reachable");
            assert_eq!(st.target_project_name.as_deref(), Some("claude-weixin"));
            assert!(st.weixin_platform_present);
            assert_eq!(st.agent_mode, "default");
            let ser = serde_json::to_string(&st).unwrap();
            assert!(!ser.contains(&real_token), "serialized status must never contain real management token");
            println!(
                "live cc_bridge status OK: reachable={}, feishu_configured={}, feishu_running={}, version={}",
                st.management_reachable, st.feishu_configured, st.feishu_running, st.version
            );
        });
    }
}
