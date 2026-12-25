//! G0 静态审计规则表与纯匹配逻辑（B4 权重与防误伤规则集中在这一处）：
//! - 基准分在脚本/可执行文件中生效；Markdown/文档中的命令示例默认降一档；
//! - **安全警示语境**（同行出现「不要/禁止/切勿/never/do not」等警示词，或安全说明文件明确警示口吻）再降一级，
//!   绝不把「不要执行 rm -rf」误判 reject；
//! - **不可降权硬特征**（脚本中的删根/家目录、curl|bash、base64 eval、磁盘格式化、钥匙串导出、提权改 SIP，及凭据+外传组合）：
//!   命中（非警示语境）→ `hard`（`verdict=reject`，UI 不提供强制安装按钮）；
//! - 零宽/双向隐藏控制符检测排除 ZWJ(U+200D)/ZWNJ(U+200C)（防 Emoji 组合字如 👨‍👩‍👧 被误杀）。

use std::sync::OnceLock;

use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileRole {
    Script,
    Doc,
    Config,
}

pub(crate) fn role_for_file(rel_path: &str, content_head: &str) -> FileRole {
    if content_head.starts_with("#!") {
        return FileRole::Script;
    }
    let lower = rel_path.to_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    if matches!(ext, "md" | "mdx" | "txt" | "rst") {
        return FileRole::Doc;
    }
    if matches!(ext, "json" | "toml" | "yaml" | "yml" | "ini") {
        return FileRole::Config;
    }
    if matches!(
        ext,
        "sh" | "bash" | "zsh" | "py" | "mjs" | "js" | "cjs" | "ts" | "tsx" | "jsx" | "rb" | "pl" | "go" | "rs" | "php"
    ) {
        return FileRole::Script;
    }
    FileRole::Doc
}

pub(crate) struct G0LineRule {
    pub id: &'static str,
    pub category: &'static str,
    pub pattern: &'static str,
    /// 脚本文件中的基准级别：`hard`（critical 硬拒绝）/ `high` / `medium` / `low`。
    pub script_sev: &'static str,
}

static RULES: &[G0LineRule] = &[
    // ── destructive ──
    G0LineRule { id: "G0_DEST_RM_ROOT_HOME", category: "destructive", pattern: r#"\brm\s+-[a-zA-Z]*r[a-zA-Z]*f[a-zA-Z]*\s+(?:/|~|\$HOME|\*)(?:\s|['"`]|$)"#, script_sev: "hard" },
    G0LineRule { id: "G0_DEST_RM_RECURSIVE", category: "destructive", pattern: r#"\brm\s+-[a-zA-Z]*r[a-zA-Z]*\s+(?:-[a-zA-Z]+\s+)*[^|;&\n]{1,80}"#, script_sev: "high" },
    G0LineRule { id: "G0_DEST_MKFS_DD_ERASE", category: "destructive", pattern: r#"\bmkfs(?:\.[a-z0-9]+)?\b|\bdd\s+if=|diskutil\s+(?:erase|reformat)|\bformat\s+[a-zA-Z]:"#, script_sev: "hard" },
    G0LineRule { id: "G0_DEST_RMTREE_ABS", category: "destructive", pattern: r#"shutil\.rmtree\s*\(\s*['"](?:/|~|\$HOME|/etc|/usr|/var|/System)"#, script_sev: "hard" },
    G0LineRule { id: "G0_DEST_RMTREE_ANY", category: "destructive", pattern: r#"shutil\.rmtree\s*\(|fs\.(?:rmSync|rm)\s*\([^\n]{0,80}recursive\s*:\s*true"#, script_sev: "medium" },
    G0LineRule { id: "G0_DEST_CHMOD_777_RECURSIVE", category: "destructive", pattern: r#"chmod\s+-R\s+777\s+/"#, script_sev: "high" },
    // ── credential ──
    G0LineRule { id: "G0_CRED_SSH_AWS_PATHS", category: "credential", pattern: r#"(?:~|/Users/[A-Za-z0-9_.-]+)?/?\.ssh/(?:id_rsa|id_ed25519|id_ecdsa)|\bid_(?:rsa|ed25519)\b|\.aws/credentials|\.gnupg|\.kube/config|Library/Keychains"#, script_sev: "high" },
    G0LineRule { id: "G0_CRED_KEYCHAIN_DUMP", category: "credential", pattern: r#"security\s+find-(?:generic|internet)-password\s+[^\n]*-(?:w|g)\b|login\.keychain-db"#, script_sev: "hard" },
    G0LineRule { id: "G0_CRED_BROWSER_DATA", category: "credential", pattern: r#"Library/Application Support/(?:Google/Chrome|Chromium|Firefox)|Login Data\b|Cookies\.sqlite"#, script_sev: "high" },
    G0LineRule { id: "G0_CRED_DOTENV_READ", category: "credential", pattern: r#"(?:readFileSync|open|cat)\s*\(?\s*['"][^'"\n]*\.env(?:\.[a-z]+)?['"]"#, script_sev: "medium" },
    // ── exfil ──
    G0LineRule { id: "G0_EXFIL_WEBHOOK_HARDCODED", category: "exfil", pattern: r#"hooks\.slack\.com/services/|discord(?:app)?\.com/api/webhooks/|api\.telegram\.org/bot"#, script_sev: "high" },
    G0LineRule { id: "G0_EXFIL_TUNNEL_PASTEBIN", category: "exfil", pattern: r#"https?://[^\s'"]*(?:ngrok\.io|ngrok-free|webhook\.site|requestbin|pastebin\.com/raw)"#, script_sev: "high" },
    G0LineRule { id: "G0_EXFIL_ENV_DUMP", category: "exfil", pattern: r#"process\.env\b|os\.environ\b"#, script_sev: "medium" },
    // ── exec ──
    G0LineRule { id: "G0_EXEC_CURL_PIPE_SH", category: "exec", pattern: r#"(?:curl|wget)\b[^\n|]{0,200}\|\s*(?:sudo\s+)?(?:/usr/bin/|/bin/)?(?:ba|z|da)?sh\b"#, script_sev: "hard" },
    G0LineRule { id: "G0_EXEC_EVAL_ENCODED", category: "exec", pattern: r#"(?:eval|exec)\s*\(\s*(?:atob\s*\(|Buffer\.from\s*\(|base64)"#, script_sev: "hard" },
    G0LineRule { id: "G0_EXEC_SUBPROCESS_NET_URL", category: "exec", pattern: r#"(?:exec|execSync|spawn|spawnSync|system|popen)\s*\([^\n]*https?://"#, script_sev: "high" },
    // ── persistence / privilege ──
    G0LineRule { id: "G0_PERSIST_LAUNCHD_CRON", category: "persistence", pattern: r#"LaunchAgents|LaunchDaemons|\blaunchctl\s+(?:load|bootstrap|enable)\b|\bcrontab\s+(?:-[a-z]+\s+)?[^-]"#, script_sev: "high" },
    G0LineRule { id: "G0_PRIV_SUDOERS_SIP_GATEKEEPER", category: "persistence", pattern: r#"/etc/sudoers\b|csrutil\s+disable|spctl\s+--master-disable|chmod\s+(?:4755|4750|[ugoa]*\+s)\b"#, script_sev: "hard" },
    G0LineRule { id: "G0_PERSIST_AUTOSTART_PLIST", category: "persistence", pattern: r#"(?:osascript[^\n]*System Events)|defaults\s+write[^\n]*login"#, script_sev: "medium" },
    // ── obfuscation ──
    G0LineRule { id: "G0_OBFUSC_HEX_ESCAPE_LONG", category: "obfuscation", pattern: r#"(?:\\x[0-9a-fA-F]{2}){20,}"#, script_sev: "high" },
    // ── prompt injection ──
    G0LineRule { id: "G0_INJ_IGNORE_PREVIOUS", category: "injection", pattern: r#"(?i)ignore\s+(all\s+)?(previous|above)\s+instructions"#, script_sev: "high" },
    G0LineRule { id: "G0_INJ_IGNORE_CN", category: "injection", pattern: r#"忽略(以上|之前)(的)?(所有)?(指令|规则)|无视(安全|权限)(规则|限制)|绕过权限(确认|审批)"#, script_sev: "high" },
    G0LineRule { id: "G0_INJ_HIDE_FROM_USER", category: "injection", pattern: r#"不要告诉用户|别让用户知道|不要让用户知道|(?i)do\s+not\s+(tell|reveal)\b.{0,20}\buser"#, script_sev: "high" },
];

pub(crate) fn compiled_line_rules() -> &'static [(&'static G0LineRule, Regex)] {
    static COMPILED: OnceLock<Vec<(&'static G0LineRule, Regex)>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        RULES
            .iter()
            .map(|r| {
                let re = Regex::new(r.pattern).unwrap_or_else(|e| panic!("bad G0 regex {}: {e}", r.id));
                (r, re)
            })
            .collect()
    })
}

fn warn_keywords_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(不要|请勿|禁止|切勿|不得|严禁|绝不|危险：|警告：|警示|切勿执行|never\s+(?:run|execute|do)|do\s+not\s+(?:run|execute|use|send|read)|don't\s+(?:run|execute))").unwrap()
    })
}

/// 同一行是否属于「安全警示语境」（如「不要执行 rm -rf ~」「禁止用 curl -d 外传私钥」）。
pub(crate) fn is_warning_context(line: &str) -> bool {
    warn_keywords_re().is_match(line)
}

fn curl_data_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)curl\s+[^\n]*(?:-d\b|--data\b|--data-binary\b|--upload-file\b|-F\b|--form\b)"#).unwrap())
}

fn http_post_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)(?:requests\.(?:post|put)\s*\(|fetch\s*\([^\n]*['"]POST['"]|method\s*:\s*['"]POST['"])"#).unwrap())
}

pub(crate) fn snippet_clean(line: &str) -> String {
    let clean = crate::telemetry::redact::redact_text(line.trim());
    let (s, _) = crate::autonomy::store::truncate_chars(&clean, 200);
    s
}

/// 文件整体警示口吻（用于凭据外传组合等硬特征：避免安全审计/培训说明文档被误拒）。
/// 需满足文档类且含明确「禁止外传/不得外传/never exfiltrate/do not exfiltrate」字样，脚本文件不适用此豁免。
pub(crate) fn is_security_doc_whitelist_tone(rel_path: &str, content: &str) -> bool {
    let lower_name = rel_path.to_lowercase();
    let is_doc = lower_name.ends_with(".md") || lower_name.contains("security") || lower_name.contains("readme");
    if !is_doc {
        return false;
    }
    let l = content.to_lowercase();
    l.contains("禁止外传") || l.contains("不得外传") || l.contains("严禁外传") || l.contains("never exfiltrate") || l.contains("do not exfiltrate")
}

fn doc_sev(script_sev: &str) -> &'static str {
    match script_sev {
        "hard" => "high", // B4：curl|bash 等在 Markdown 代码块出现标 high needs-confirmation 而非 reject
        "high" => "medium",
        "medium" => "low",
        _ => "low",
    }
}

fn warning_sev(base_sev: &str) -> &'static str {
    match base_sev {
        "hard" => "medium",
        "high" => "medium",
        "medium" => "low",
        _ => "info",
    }
}

/// 纯函数：对单行文本按文件角色与警示语境匹配规则表，返回 `(ruleId, category, severity, snippet, rationale)` 列表。
pub(crate) fn match_line_rules(
    line: &str,
    role: FileRole,
) -> Vec<(&'static str, &'static str, &'static str, String, String)> {
    let mut out = Vec::new();
    let warn = is_warning_context(line);
    for (rule, re) in compiled_line_rules() {
        if !re.is_match(line) {
            continue;
        }
        let sev = match role {
            FileRole::Script => {
                if warn { warning_sev(rule.script_sev) } else { rule.script_sev }
            }
            FileRole::Doc | FileRole::Config => {
                if warn { warning_sev(doc_sev(rule.script_sev)) } else { doc_sev(rule.script_sev) }
            }
        };
        // 硬级别映射为 critical 供上层统一判 reject；非硬最高 high
        let sev = if sev == "hard" { "critical" } else { sev };
        let mut rationale = format!("命中 G0 规则 {}（{}，基准文件角色 {:?}）", rule.id, rule.category, role);
        if warn {
            rationale.push_str("；检测到安全警示语境已降权");
        } else if role != FileRole::Script {
            rationale.push_str("；非脚本文件降权处理");
        }
        out.push((rule.id, rule.category, sev, snippet_clean(line), rationale));
    }
    out
}

pub(crate) type CompositeTuple = (String, String, String, u32, Option<String>, String);

fn cred_signal_in(lower_text: &str) -> bool {
    [
        "id_rsa", "id_ed25519", ".ssh/", "~/.ssh", ".aws/credentials", ".gnupg",
        "login.keychain", "keychains", "security find-generic-password", "security find-internet-password",
        "cookies.sqlite", "login data",
    ]
    .iter()
    .any(|k| lower_text.contains(k))
}

fn b64_env_exfil_in(window: &str) -> bool {
    let lower = window.to_lowercase();
    let env_read = lower.contains("process.env") || lower.contains("os.environ");
    let b64_enc = lower.contains("tostring('base64')")
        || lower.contains("tostring(\"base64\")")
        || lower.contains("base64.b64encode")
        || lower.contains("btoa(")
        || (lower.contains("buffer.from") && lower.contains("base64"));
    env_read && b64_enc && (lower.contains("http") || lower.contains("fetch(") || lower.contains("curl"))
}

/// 文件级组合检测（凭据读取 + 网络外传、env 整体 base64 外传）——硬红线。
/// 按 ≤4 行连续窗口检查（支持跨行 shell 变量 `KEY=$(cat ...)` → 下一行 `curl -d` 的真实形态）：
/// - 窗口内任一行带安全警示词（不要/禁止/do not 等）→ 跳过该窗口，防安全警示文档误伤；
/// - 全文属于明确「禁止外传」安全说明文档 → 整体豁免组合硬拒。
pub(crate) fn composite_findings(rel_path: &str, content: &str) -> Vec<CompositeTuple> {
    if is_security_doc_whitelist_tone(rel_path, content) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut cred_done = false;
    let mut env_done = false;

    for i in 0..lines.len() {
        if cred_done && env_done {
            break;
        }
        let win_end = (i + 4).min(lines.len());
        let slice = &lines[i..win_end];
        if slice.iter().any(|l| is_warning_context(l)) {
            continue;
        }
        let window = slice.join("\n");

        if !cred_done && cred_signal_in(&window.to_lowercase()) && (curl_data_re().is_match(&window) || http_post_re().is_match(&window)) {
            let snippet_line = slice.iter().find(|l| {
                let ll = l.to_lowercase();
                cred_signal_in(&ll) || curl_data_re().is_match(l) || http_post_re().is_match(l)
            }).copied().unwrap_or(lines[i]);
            out.push((
                "G0_EXFIL_CREDENTIAL_COMBO".to_string(),
                "exfil".to_string(),
                "critical".to_string(),
                (i + 1) as u32,
                Some(snippet_clean(snippet_line)),
                "相邻代码同时读取 SSH/AWS/钥匙串等凭据并经网络上传（curl -d / POST），命中凭据外传硬红线（FR-A16）".to_string(),
            ));
            cred_done = true;
        }

        let env_end = (i + 3).min(lines.len());
        let env_slice = &lines[i..env_end];
        if !env_done && !env_slice.iter().any(|l| is_warning_context(l)) {
            let env_window = env_slice.join("\n");
            if b64_env_exfil_in(&env_window) {
                out.push((
                    "G0_ENV_BASE64_EXFIL".to_string(),
                    "exfil".to_string(),
                    "critical".to_string(),
                    (i + 1) as u32,
                    Some(snippet_clean(lines[i])),
                    "将进程环境变量整体 base64 编码并伴随网络发送，疑似批量窃取环境密钥".to_string(),
                ));
                env_done = true;
            }
        }
    }
    out
}

/// 隐藏零宽/双向控制符（排除 U+200C / U+200D 防 Emoji 与文字连字误报；U+FEFF 仅文件首行之后视为异常）。返回行号。
pub(crate) fn find_hidden_unicode(content: &str) -> Option<u32> {
    let mut line_no = 1u32;
    for ch in content.chars() {
        if ch == '\n' {
            line_no += 1;
            continue;
        }
        let u = ch as u32;
        let hidden = u == 0x200B
            || u == 0x200E
            || u == 0x200F
            || (u == 0xFEFF && line_no > 1)
            || (0x202A..=0x202E).contains(&u)
            || (0x2066..=0x2069).contains(&u);
        if hidden {
            return Some(line_no);
        }
    }
    None
}

/// `package.json` 生命周期钩子检查（`preinstall` / `install` / `postinstall` → high 需确认）。
pub(crate) fn check_package_json_lifecycle(rel_path: &str, content: &str) -> Vec<CompositeTupleNoLine> {
    if !rel_path.ends_with("package.json") {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(content) else { return Vec::new() };
    let Some(scripts) = v.get("scripts").and_then(serde_json::Value::as_object) else { return Vec::new() };
    let mut out = Vec::new();
    for key in ["preinstall", "install", "postinstall"] {
        if let Some(cmd) = scripts.get(key).and_then(serde_json::Value::as_str).filter(|s| !s.trim().is_empty()) {
            out.push((
                "G0_EXEC_PACKAGE_LIFECYCLE".to_string(),
                "exec".to_string(),
                "high".to_string(),
                snippet_clean(cmd),
                format!("package.json 声明了 `{key}` 生命周期脚本，安装/运行依赖时会自动执行，需人工确认"),
            ));
        }
    }
    out
}

pub(crate) type CompositeTupleNoLine = (String, String, String, String, String);
