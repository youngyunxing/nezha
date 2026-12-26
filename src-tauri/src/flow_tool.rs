//! 内置本地工具 CLI（`flow-tool`）与运行时资产释放：
//! - 作为独立进程供 Claude 会话用 Bash 调用（token/secret 只从 `~/.nezha` 0600 私有配置读取，绝不进命令行参数或 stdout）；
//! - `send-file`：发送本地图片/视频/文件到微信、飞书或原路触发聊天，强制拦截私钥/凭证/配置敏感文件外发（解析 symlink 后判定）；
//! - `audit-skill`：对会话内自造的 Skill 目录运行飞流 G0 静态安全扫描，硬拒绝非零退出；
//! - `install_runtime_assets`：App 启动时纯同步文件操作释放 `flow-tool`、品牌 Logo 固定副本与内置两个 Skill 到 `~/.claude/skills/`。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const REMOTE_SEND_SKILL_MD: &str = include_str!("../assets/skills/flow-remote-send/SKILL.md");
const SKILL_FORGE_SKILL_MD: &str = include_str!("../assets/skills/flow-skill-forge/SKILL.md");
const FLOW_LOGO_PNG: &[u8] = include_bytes!("../icons/icon.png");
const SKILL_MARKER_NAME: &str = ".flow-router-managed";
const SKILL_MARKER_BODY: &str = "flow-router-builtin-v1\n";

const HELP_TEXT: &str = r#"flow-tool — 飞流（FlowRouter）本地内置工具（供 Claude 会话 Bash 调用）

用法：
  flow-tool send-file --path <文件路径> [--channel wechat|feishu|both] [--to auto|origin|self|wechat:<id>|feishu:<chatId>|open_id:<ou_id>] [--caption <说明文字>] [--confirm-external]
  flow-tool audit-skill --dir <Skill目录>

说明：
  • send-file 默认 --to auto：未指定 --channel 时优先原路发回触发本会话的远程聊天（找不到来源则发本人默认私聊）；指定 --channel 时发对应渠道本人私聊。
  • 向非本人目标/外部群发送必须先在聊天中征得用户明确同意，并显式加 --confirm-external（否则退出码 2 拒绝）。
  • 私钥、.env、API 密钥、各平台配置文件等敏感文件一律拒绝外发（含软链接伪装）。
  • audit-skill 对目录执行 G0 静态安全扫描，硬拒绝时 verdict=reject 且退出码非 0。
"#;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SendFileArgs {
    pub path: String,
    pub channel: Option<String>,
    pub to: String,
    pub caption: Option<String>,
    pub confirm_external: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ToolCommand {
    Help,
    SendFile(SendFileArgs),
    AuditSkill { dir: String },
}

pub(crate) fn parse_args(args: &[String]) -> Result<ToolCommand, String> {
    let Some(sub) = args.first().map(String::as_str) else { return Ok(ToolCommand::Help) };
    match sub {
        "help" | "--help" | "-h" => Ok(ToolCommand::Help),
        "send-file" => {
            let mut path: Option<String> = None;
            let mut channel: Option<String> = None;
            let mut to: Option<String> = None;
            let mut caption: Option<String> = None;
            let mut confirm_external = false;
            let mut i = 1;
            while i < args.len() {
                let flag = args[i].as_str();
                let next_val = || -> Result<String, String> {
                    args.get(i + 1)
                        .cloned()
                        .ok_or_else(|| format!("参数 {flag} 缺少值"))
                };
                match flag {
                    "--path" => path = Some(next_val()?),
                    "--channel" => {
                        let v = next_val()?;
                        if !matches!(v.as_str(), "wechat" | "feishu" | "both") {
                            return Err(format!("--channel 仅支持 wechat / feishu / both（收到 {v}）"));
                        }
                        channel = Some(v);
                    }
                    "--to" => to = Some(next_val()?),
                    "--caption" => caption = Some(next_val()?),
                    "--confirm-external" => confirm_external = true,
                    _ => return Err(format!("未知参数 {flag}；运行 `flow-tool help` 查看用法")),
                }
                i += if flag == "--confirm-external" { 1 } else { 2 };
            }
            let path = path.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or_else(|| "缺少必填参数 --path <文件路径>".to_string())?;
            Ok(ToolCommand::SendFile(SendFileArgs {
                path,
                channel,
                to: to.unwrap_or_else(|| "auto".to_string()),
                caption,
                confirm_external,
            }))
        }
        "audit-skill" => {
            let mut dir: Option<String> = None;
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--dir" {
                    let v = args.get(i + 1).cloned().ok_or_else(|| "--dir 缺少路径值".to_string())?;
                    dir = Some(v);
                    i += 2;
                } else {
                    return Err(format!("audit-skill 未知参数 {}", args[i]));
                }
            }
            let dir = dir.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or_else(|| "audit-skill 缺少 --dir <目录>".to_string())?;
            Ok(ToolCommand::AuditSkill { dir })
        }
        _ => Err(format!("未知子命令 {sub}；支持 send-file / audit-skill")),
    }
}

/// 纯函数：敏感文件外发拦截。`canon_path` 必须已经过 canonicalize（解析软链接后的真实路径）。
pub(crate) fn sensitive_send_reason(canon_path: &Path, home: &Path) -> Option<String> {
    let s = canon_path.to_string_lossy().replace('\\', "/");
    let sl = s.to_lowercase();
    let file_name = canon_path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();

    // 1) 私有目录段（密钥、云服务凭证、第三方桥接配置）
    let sensitive_dir_segments = ["/.ssh/", "/.gnupg/", "/.aws/", "/.azure/", "/.kube/", "/.cc-connect/"];
    for seg in sensitive_dir_segments {
        if sl.contains(seg) || sl.ends_with(&seg[..seg.len() - 1]) {
            return Some(format!("路径位于受保护凭证/配置目录 {seg}，禁止外发"));
        }
    }
    let home_sl = home.to_string_lossy().replace('\\', "/").to_lowercase();
    let nezha_channels = format!("{home_sl}/.nezha/channels/");
    if sl.starts_with(&nezha_channels) {
        return Some("飞流渠道凭证配置文件禁止外发".into());
    }
    let claude_dir = format!("{home_sl}/.claude/");
    if sl.starts_with(&claude_dir) && (file_name.starts_with("settings") && file_name.ends_with(".json")) {
        return Some("Claude settings 配置文件可能含令牌，禁止外发".into());
    }

    // 2) 敏感文件名与扩展名
    if file_name == ".env" || file_name.starts_with(".env.") {
        return Some(".env 环境变量文件可能含密钥，禁止外发".into());
    }
    if matches!(
        file_name.as_str(),
        ".netrc" | ".npmrc" | ".pypirc" | "credentials" | "credentials.json" | "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519"
    ) {
        return Some(format!("敏感凭证文件 {file_name} 禁止外发"));
    }
    if let Some(ext) = canon_path.extension().map(|e| e.to_string_lossy().to_lowercase()) {
        if matches!(ext.as_str(), "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "ppk") {
            return Some(format!("密钥/证书私钥文件 .{ext} 禁止外发"));
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetKind {
    OriginReply,
    SelfDm,
    External,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResolvedTarget {
    pub kind: TargetKind,
    pub label: String,
    /// WeChat -> user_id；Feishu -> receive_id
    pub target_id: String,
    pub channel: String,
    /// Feishu 专用：chat_id 或 open_id；WeChat 忽略
    pub feishu_id_type: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SelfDefaults {
    pub wechat_user: Option<String>,
    pub feishu_open_id: Option<String>,
}

fn origin_as_target(ch: &str, chat_key: &str) -> Option<ResolvedTarget> {
    match ch {
        "wechat" => Some(ResolvedTarget {
            kind: TargetKind::OriginReply,
            label: "来源微信聊天".into(),
            target_id: chat_key.to_string(),
            channel: "wechat".into(),
            feishu_id_type: String::new(),
        }),
        "feishu" => Some(ResolvedTarget {
            kind: TargetKind::OriginReply,
            label: "来源飞书聊天".into(),
            target_id: chat_key.to_string(),
            channel: "feishu".into(),
            feishu_id_type: "chat_id".into(),
        }),
        _ => None,
    }
}

fn wechat_self_target(defaults: &SelfDefaults) -> Result<ResolvedTarget, String> {
    let uid = defaults.wechat_user.as_deref().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
        "微信本人目标未确定（未找到白名单用户或 context_token；请先在微信里给机器人发一条消息激活）".to_string()
    })?;
    Ok(ResolvedTarget {
        kind: TargetKind::SelfDm,
        label: "本人微信".into(),
        target_id: uid.to_string(),
        channel: "wechat".into(),
        feishu_id_type: String::new(),
    })
}

fn feishu_self_target(defaults: &SelfDefaults) -> Result<ResolvedTarget, String> {
    let oid = defaults.feishu_open_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
        "飞书本人目标未确定（未找到白名单 open_id；请在飞书给机器人发一条消息完成本人锁定，或传 --to open_id:<你的open_id>）".to_string()
    })?;
    Ok(ResolvedTarget {
        kind: TargetKind::SelfDm,
        label: "本人飞书单聊".into(),
        target_id: oid.to_string(),
        channel: "feishu".into(),
        feishu_id_type: "open_id".into(),
    })
}

/// 纯函数：目标解析。`origin_lookup` 返回当前会话关联的 `(channel, chatKey)`。
pub(crate) fn resolve_targets(
    args: &SendFileArgs,
    origin: Option<(String, String)>,
    defaults: &SelfDefaults,
) -> Result<Vec<ResolvedTarget>, String> {
    let to = args.to.trim();
    if to == "origin" {
        let (ch, key) = origin.ok_or_else(|| "未找到本会话关联的远程来源聊天（当前会话可能不是从微信/飞书发起的）；请改用 --channel wechat|feishu|both 发本人".to_string())?;
        let t = origin_as_target(&ch, &key).ok_or_else(|| format!("未知来源渠道 {ch}"))?;
        return Ok(vec![t]);
    }
    if to != "auto" && to != "self" {
        if let Some(uid) = to.strip_prefix("wechat:") {
            let uid = uid.trim();
            if uid.is_empty() {
                return Err("--to wechat:<user_id> 的 user_id 为空".into());
            }
            let is_self = defaults.wechat_user.as_deref() == Some(uid);
            return Ok(vec![ResolvedTarget {
                kind: if is_self { TargetKind::SelfDm } else { TargetKind::External },
                label: if is_self { "本人微信".into() } else { "指定微信用户".into() },
                target_id: uid.to_string(),
                channel: "wechat".into(),
                feishu_id_type: String::new(),
            }]);
        }
        if let Some(cid) = to.strip_prefix("feishu:") {
            let cid = cid.trim();
            if cid.is_empty() {
                return Err("--to feishu:<chat_id> 的 chat_id 为空".into());
            }
            return Ok(vec![ResolvedTarget {
                kind: TargetKind::External,
                label: "指定飞书会话".into(),
                target_id: cid.to_string(),
                channel: "feishu".into(),
                feishu_id_type: "chat_id".into(),
            }]);
        }
        if let Some(oid) = to.strip_prefix("open_id:") {
            let oid = oid.trim();
            if oid.is_empty() {
                return Err("--to open_id:<ou_id> 的 open_id 为空".into());
            }
            let is_self = defaults.feishu_open_id.as_deref() == Some(oid);
            return Ok(vec![ResolvedTarget {
                kind: if is_self { TargetKind::SelfDm } else { TargetKind::External },
                label: if is_self { "本人飞书单聊".into() } else { "指定飞书用户".into() },
                target_id: oid.to_string(),
                channel: "feishu".into(),
                feishu_id_type: "open_id".into(),
            }]);
        }
        return Err(format!("无法识别 --to {to}；支持 origin / self / wechat:<id> / feishu:<chatId> / open_id:<ou_id>"));
    }

    // self 或 auto：若显式给了 --channel，按 --channel 发本人；auto 且未给 --channel 时优先原路，兜底本人两端
    if let Some(ch) = args.channel.as_deref() {
        return match ch {
            "wechat" => Ok(vec![wechat_self_target(defaults)?]),
            "feishu" => Ok(vec![feishu_self_target(defaults)?]),
            "both" | _ => {
                let mut v = Vec::new();
                let mut errs = Vec::new();
                match wechat_self_target(defaults) {
                    Ok(t) => v.push(t),
                    Err(e) => errs.push(e),
                }
                match feishu_self_target(defaults) {
                    Ok(t) => v.push(t),
                    Err(e) => errs.push(e),
                }
                if v.is_empty() {
                    return Err(format!("双端本人目标均不可用：{}", errs.join("；")));
                }
                Ok(v)
            }
        };
    }

    if to == "self" {
        let mut v = Vec::new();
        if let Ok(t) = wechat_self_target(defaults) { v.push(t); }
        if let Ok(t) = feishu_self_target(defaults) { v.push(t); }
        if v.is_empty() {
            return Err("微信与飞书本人目标都未确定".into());
        }
        return Ok(v);
    }

    // auto 且无 channel：有来源原路发回，否则发本人可用渠道
    if let Some((ch, key)) = origin {
        if let Some(t) = origin_as_target(&ch, &key) {
            return Ok(vec![t]);
        }
    }
    let mut v = Vec::new();
    if let Ok(t) = wechat_self_target(defaults) { v.push(t); }
    if let Ok(t) = feishu_self_target(defaults) { v.push(t); }
    if v.is_empty() {
        return Err("未找到远程来源，且微信/飞书本人默认目标均未配置".into());
    }
    Ok(v)
}

async fn execute_send_file(args: &SendFileArgs) -> (i32, Value) {
    let home = crate::platform::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let raw_path = Path::new(&args.path);
    let canon = match std::fs::canonicalize(raw_path) {
        Ok(p) => p,
        Err(_) => return (2, json!({ "ok": false, "error": format!("文件不存在或不可访问：{}", args.path) })),
    };
    if let Some(reason) = sensitive_send_reason(&canon, &home) {
        return (2, json!({ "ok": false, "blocked": true, "error": reason }));
    }
    let meta = match std::fs::metadata(&canon) {
        Ok(m) if m.is_file() => m,
        _ => return (2, json!({ "ok": false, "error": "目标不是普通文件" })),
    };
    if meta.len() == 0 || meta.len() > 50 * 1024 * 1024 {
        return (2, json!({ "ok": false, "error": "文件大小需在 1B–50MB 之间" }));
    }
    let canon_str = canon.to_string_lossy().into_owned();

    let task_id = std::env::var("NEZHA_TASK_ID").ok();
    let env_origin = match (std::env::var("NEZHA_REPLY_CHANNEL").ok(), std::env::var("NEZHA_REPLY_CHAT_KEY").ok()) {
        (Some(c), Some(k)) if !c.trim().is_empty() && !k.trim().is_empty() => Some((c, k)),
        _ => None,
    };
    let origin = env_origin.or_else(|| task_id.as_deref().and_then(crate::remote_hub::lookup_task_origin_for_env));
    let defaults = SelfDefaults {
        wechat_user: crate::wechat::media::default_self_wechat_user(),
        feishu_open_id: crate::feishu::default_self_feishu_open_id(),
    };

    let targets = match resolve_targets(args, origin, &defaults) {
        Ok(t) => t,
        Err(e) => return (2, json!({ "ok": false, "error": e })),
    };
    let has_external = targets.iter().any(|t| t.kind == TargetKind::External);
    if has_external && !args.confirm_external {
        return (
            2,
            json!({
                "ok": false,
                "needConfirmExternal": true,
                "error": "目标包含非本人私聊（对外/群发送）。请先向用户明确说明要发送的文件名、接收目标与用途，获得用户明确同意后，再加 --confirm-external 重新执行。"
            }),
        );
    }

    let mut results: Vec<Value> = Vec::new();
    let mut all_ok = true;
    for t in &targets {
        let r = match t.channel.as_str() {
            "wechat" => crate::wechat::media::send_wechat_media(&t.target_id, &canon_str, args.caption.as_deref()).await,
            "feishu" => crate::feishu::send_feishu_media_for_tool(&t.feishu_id_type, &t.target_id, &canon_str, args.caption.as_deref()).await,
            other => Err(format!("未知渠道 {other}")),
        };
        match r {
            Ok(detail) => results.push(json!({ "channel": t.channel, "targetLabel": t.label, "ok": true, "detail": detail })),
            Err(e) => {
                all_ok = false;
                results.push(json!({ "channel": t.channel, "targetLabel": t.label, "ok": false, "error": e }));
            }
        }
    }

    append_send_audit_log(&canon_str, has_external, &results);
    (if all_ok { 0 } else { 1 }, json!({ "ok": all_ok, "results": results }))
}

fn append_send_audit_log(path: &str, has_external: bool, results: &[Value]) {
    use std::io::Write as _;
    let Some(home) = crate::platform::home_dir() else { return };
    let dir = home.join(".nezha");
    let p = dir.join("flow-tool-audit.jsonl");
    let fname = Path::new(path).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let line = json!({
        "ts": chrono::Local::now().timestamp_millis(),
        "fileName": fname,
        "external": has_external,
        "results": results,
    })
    .to_string()
        + "\n";
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = f.write_all(line.as_bytes());
        let _ = fs_set_private(&p);
    }
}

fn fs_set_private(p: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = p;
        Ok(())
    }
}

fn execute_audit_skill(dir_str: &str) -> (i32, Value) {
    let dir = match std::fs::canonicalize(dir_str) {
        Ok(d) if d.is_dir() => d,
        _ => return (1, json!({ "ok": false, "verdict": "reject", "reason": format!("目录不存在：{dir_str}") })),
    };
    if !dir.join("SKILL.md").is_file() {
        return (1, json!({ "ok": false, "verdict": "reject", "reason": "缺少入口文件 SKILL.md" }));
    }
    let res = match crate::capability::audit::scan_dir_g0(&dir, "flow-skill-forge") {
        Ok(r) => r,
        Err(e) => return (1, json!({ "ok": false, "verdict": "reject", "reason": format!("G0 扫描失败：{e}") })),
    };
    let mut has_scripts = false;
    collect_script_flag(&dir, &mut has_scripts, 0);
    let findings: Vec<Value> = res
        .findings
        .iter()
        .take(30)
        .map(|f| {
            json!({
                "ruleId": f.rule_id,
                "severity": f.severity,
                "file": f.file,
                "line": f.line,
                "rationale": crate::autonomy::store::truncate_chars(&f.rationale, 160).0,
            })
        })
        .collect();
    if res.hard_reject {
        return (
            1,
            json!({
                "ok": false,
                "verdict": "reject",
                "hardReject": true,
                "fileCount": res.file_count,
                "hasScripts": has_scripts,
                "findings": findings,
                "advice": "存在 G0 硬拒绝风险项，禁止投入使用。请按 findings 中的 ruleId 与 rationale 改写消除风险后重新自测和自检。"
            }),
        );
    }
    let verdict = if res.findings.is_empty() { "pass" } else { "pass_with_notes" };
    let advice = if res.findings.is_empty() {
        if has_scripts { "G0 扫描通过；含脚本文件，请确认已在临时测试目录完成自测。" } else { "G0 扫描通过。" }.to_string()
    } else {
        "G0 无硬拒绝但存在提示项：请逐条核对 findings，确认相关代码确为正常功能用途、不含外泄或破坏行为后再使用。".to_string()
    };
    (
        0,
        json!({
            "ok": true,
            "verdict": verdict,
            "hardReject": false,
            "fileCount": res.file_count,
            "hasScripts": has_scripts,
            "findings": findings,
            "advice": advice,
        }),
    )
}

fn collect_script_flag(dir: &Path, found: &mut bool, depth: usize) {
    if *found || depth > 3 {
        return;
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                collect_script_flag(&p, found, depth + 1);
                if *found { return; }
            } else if let Some(ext) = p.extension().map(|s| s.to_string_lossy().to_lowercase()) {
                if matches!(ext.as_str(), "py" | "sh" | "bash" | "js" | "mjs" | "cjs" | "rb" | "pl") {
                    *found = true;
                    return;
                }
            }
        }
    }
}

pub(crate) fn should_write_skill_dir(dir: &Path, marker_name: &str) -> bool {
    if !dir.exists() {
        return true;
    }
    dir.join(marker_name).is_file()
}

fn write_file_atomic_simple(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent dir"))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".tmp-{}-{}", std::process::id(), path.file_name().map(|s| s.to_string_lossy()).unwrap_or_default()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn locate_sidecar_binary() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("flow-tool");
            // 不要把已释放到 ~/.nezha/bin/flow-tool 的自己当成来源复制自己
            if cand.is_file() {
                return Some(cand);
            }
        }
        if let Some(res_dir) = exe.parent().and_then(Path::parent).map(|p| p.join("Resources")) {
            let cand = res_dir.join("flow-tool");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// App 启动后台纯同步调用：释放 `flow-tool`、Logo 固定副本与内置 Skills。任何失败都静默跳过，绝不 panic。
pub fn install_runtime_assets() {
    let Some(home) = crate::platform::home_dir() else { return };

    // 1) flow-tool 二进制 → ~/.nezha/bin/flow-tool（先写临时文件再原子 rename：保留代码签名且不干扰正在运行的旧 inode）
    if let Some(src) = locate_sidecar_binary() {
        let bin_dir = home.join(".nezha").join("bin");
        if std::fs::create_dir_all(&bin_dir).is_ok() {
            let dst = bin_dir.join("flow-tool");
            let tmp = bin_dir.join(format!(".flow-tool.tmp-{}", std::process::id()));
            if std::fs::copy(&src, &tmp).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
                }
                let _ = std::fs::rename(&tmp, &dst);
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }

    // 2) 飞流品牌 logo 固定副本 → ~/.nezha/assets/flow-logo.png
    let logo_path = home.join(".nezha").join("assets").join("flow-logo.png");
    let need_logo = std::fs::read(&logo_path).map(|b| b != FLOW_LOGO_PNG).unwrap_or(true);
    if need_logo {
        let _ = write_file_atomic_simple(&logo_path, FLOW_LOGO_PNG);
    }

    // 3) 两个内置 Skill → ~/.claude/skills/<name>/SKILL.md（带飞流 marker 才覆盖升级；不碰用户同名目录）
    for (dir_name, body) in [("flow-remote-send", REMOTE_SEND_SKILL_MD), ("flow-skill-forge", SKILL_FORGE_SKILL_MD)] {
        let dir = home.join(".claude").join("skills").join(dir_name);
        if should_write_skill_dir(&dir, SKILL_MARKER_NAME) {
            if write_file_atomic_simple(&dir.join("SKILL.md"), body.as_bytes()).is_ok() {
                let _ = std::fs::write(dir.join(SKILL_MARKER_NAME), SKILL_MARKER_BODY);
            }
        }
    }
}

/// 独立 CLI 进程入口（供 `src/bin/flow_tool.rs` 调用）：自建 current_thread Tokio runtime，不依赖 Tauri。
pub fn run_from_env() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run_with_args(args)
}

pub(crate) fn run_with_args(args: Vec<String>) -> i32 {
    let cmd = match parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            println!("{}", serde_json::to_string_pretty(&json!({ "ok": false, "error": e })).unwrap_or_default());
            eprintln!("{e}");
            return 2;
        }
    };
    match cmd {
        ToolCommand::Help => {
            println!("{HELP_TEXT}");
            0
        }
        ToolCommand::AuditSkill { dir } => {
            let (code, v) = execute_audit_skill(&dir);
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            code
        }
        ToolCommand::SendFile(send_args) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let rt = match rt {
                Ok(r) => r,
                Err(e) => {
                    println!("{}", serde_json::to_string_pretty(&json!({ "ok": false, "error": format!("runtime init failed: {e}") })).unwrap_or_default());
                    return 1;
                }
            };
            let (code, v) = rt.block_on(execute_send_file(&send_args));
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sargs(path: &str) -> SendFileArgs {
        SendFileArgs { path: path.into(), channel: None, to: "auto".into(), caption: None, confirm_external: false }
    }

    #[test]
    fn parse_args_valid_and_invalid_flags() {
        let a = vec!["send-file".into(), "--path".into(), "/tmp/a.png".into(), "--channel".into(), "both".into(), "--confirm-external".into()];
        match parse_args(&a).unwrap() {
            ToolCommand::SendFile(s) => {
                assert_eq!(s.path, "/tmp/a.png");
                assert_eq!(s.channel.as_deref(), Some("both"));
                assert!(s.confirm_external);
                assert_eq!(s.to, "auto");
            }
            _ => panic!("expected send-file"),
        }
        assert!(parse_args(&["send-file".into(), "--channel".into(), "slack".into()]).is_err());
        assert!(parse_args(&["send-file".into()]).is_err());
        assert_eq!(parse_args(&[]).unwrap(), ToolCommand::Help);
        assert_eq!(parse_args(&["audit-skill".into(), "--dir".into(), "/tmp/x".into()]).unwrap(), ToolCommand::AuditSkill { dir: "/tmp/x".into() });
    }

    #[test]
    fn sensitive_path_guard_blocks_keys_env_and_config_even_via_symlink() {
        let tmp = std::env::temp_dir().join(format!("flow-guard-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(tmp.join(".ssh")).unwrap();
        std::fs::write(tmp.join(".ssh/id_rsa"), b"fake-key").unwrap();
        std::fs::write(tmp.join(".env"), b"TOKEN=1").unwrap();
        std::fs::write(tmp.join("icon.png"), b"fakepng").unwrap();
        std::fs::write(tmp.join("report.pdf"), b"pdf").unwrap();

        let home = &tmp;
        assert!(sensitive_send_reason(&std::fs::canonicalize(tmp.join(".ssh/id_rsa")).unwrap(), home).is_some());
        assert!(sensitive_send_reason(&std::fs::canonicalize(tmp.join(".env")).unwrap(), home).is_some());
        assert!(sensitive_send_reason(&std::fs::canonicalize(tmp.join("icon.png")).unwrap(), home).is_none());
        assert!(sensitive_send_reason(&std::fs::canonicalize(tmp.join("report.pdf")).unwrap(), home).is_none());

        // 伪装成 .png 的符号链接指向私钥：canonicalize 解析后同样拦截
        #[cfg(unix)]
        {
            let link = tmp.join("innocent.png");
            std::os::unix::fs::symlink(tmp.join(".ssh/id_rsa"), &link).unwrap();
            let canon = std::fs::canonicalize(&link).unwrap();
            assert!(sensitive_send_reason(&canon, home).is_some(), "symlink to private key must be caught after canonicalize");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn target_resolution_origin_self_and_external_confirm_gate() {
        let defaults = SelfDefaults { wechat_user: Some("wx_me".into()), feishu_open_id: Some("ou_me".into()) };
        let origin = Some(("wechat".to_string(), "wx_chat_1".to_string()));

        // auto 无 channel + 有来源 → 原路发回微信来源
        let t = resolve_targets(&sargs("a.png"), origin.clone(), &defaults).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].kind, TargetKind::OriginReply);
        assert_eq!(t[0].target_id, "wx_chat_1");

        // channel=both → 本人微信 + 本人飞书 open_id
        let mut a_both = sargs("a.png");
        a_both.channel = Some("both".into());
        let tb = resolve_targets(&a_both, origin.clone(), &defaults).unwrap();
        assert_eq!(tb.len(), 2);
        assert!(tb.iter().all(|x| x.kind == TargetKind::SelfDm));
        assert_eq!(tb[1].feishu_id_type, "open_id");

        // 显式他人 open_id → External 需 --confirm-external；本人 open_id 视为 SelfDm
        let a_ext = SendFileArgs { to: "open_id:ou_someone_else".into(), ..sargs("a.png") };
        let te = resolve_targets(&a_ext, origin.clone(), &defaults).unwrap();
        assert_eq!(te[0].kind, TargetKind::External);
        let a_self_explicit = SendFileArgs { to: "open_id:ou_me".into(), ..sargs("a.png") };
        assert_eq!(resolve_targets(&a_self_explicit, origin, &defaults).unwrap()[0].kind, TargetKind::SelfDm);
    }

    #[test]
    fn builtin_skills_pass_g0_static_audit_and_have_valid_frontmatter() {
        let tmp = std::env::temp_dir().join(format!("flow-builtin-skills-{}", uuid::Uuid::new_v4().simple()));
        for (name, body) in [("flow-remote-send", REMOTE_SEND_SKILL_MD), ("flow-skill-forge", SKILL_FORGE_SKILL_MD)] {
            let d = tmp.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("SKILL.md"), body).unwrap();
            assert!(body.starts_with("---\nname: "), "{name} frontmatter name missing");
            assert!(body.contains("\ndescription: "), "{name} frontmatter description missing");
            assert!(should_write_skill_dir(&d, SKILL_MARKER_NAME) == false, "existing dir without marker must NOT be overwritten");
            std::fs::write(d.join(SKILL_MARKER_NAME), SKILL_MARKER_BODY).unwrap();
            assert!(should_write_skill_dir(&d, SKILL_MARKER_NAME), "existing dir WITH marker can be upgraded");
            let scan = crate::capability::audit::scan_dir_g0(&d, name).unwrap();
            assert!(!scan.hard_reject && scan.findings.is_empty(), "builtin skill {name} must pass G0 with 0 findings: {:?}", scan.findings.iter().map(|f| (&f.rule_id, &f.rationale)).collect::<Vec<_>>());
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
