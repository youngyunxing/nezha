use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

use serde_json::Value;

const NAMING_PROMPT_TEMPLATE: &str = r#"You are a task title generator. Given the original task prompt below and (when available) the session execution summary, produce a single short title for this task.

Rules:
1. The output language MUST match the primary language of the task content. Chinese in -> Chinese out. English in -> English out. For mixed input, follow the dominant language.
2. Strictly 120 characters or fewer.
3. Start with a verb. Describe the core work that was actually performed or is being performed (e.g. "Fix login token expiration", "Refactor PTY read buffer", "修复登录页 token 过期").
4. If the session execution summary is present and diverges from the original prompt, follow what was actually done — not what was originally asked.
5. No surrounding quotes, no trailing punctuation, no emoji, no Markdown, no prefixes such as "Task:" or "Title:", no explanations.
6. CRITICAL: Output a single line wrapped exactly in <TITLE> and </TITLE> tags. Example: <TITLE>Fix login token expiration</TITLE>
   Output nothing outside these tags — no extra text, blank lines, code fences, or commentary.

──── Original Task Prompt ────
{prompt}

──── Session Execution Summary ────
{summary}
"#;

const NAMING_FALLBACK_SUMMARY: &str =
    "(No session summary available — generate the title based on the original prompt alone.)";

const NAMING_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_TITLE_CHARS: usize = 120;
const MAX_PROMPT_CHARS: usize = 4000;

fn build_naming_prompt(original_prompt: &str, summary: Option<&str>) -> String {
    let summary_text = summary.unwrap_or(NAMING_FALLBACK_SUMMARY);
    NAMING_PROMPT_TEMPLATE
        .replace("{prompt}", original_prompt)
        .replace("{summary}", summary_text)
}

/// 校验 project_path：必须 absolute、可 canonicalize、且确实是个目录。
/// 避免将任意目录作为 cwd 启动 agent 进程（M-3 修复）。
fn validate_project_path_for_naming(project_path: &str) -> Result<(), String> {
    let path = Path::new(project_path);
    if !path.is_absolute() {
        return Err("project_path must be absolute".into());
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Cannot resolve project_path: {}", e))?;
    if !canonical.is_dir() {
        return Err("project_path is not a directory".into());
    }
    Ok(())
}

async fn read_pipe_to_end<R: AsyncRead + Unpin>(
    mut pipe: R,
    stream_name: &str,
) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    pipe.read_to_end(&mut data)
        .await
        .map_err(|e| format!("Failed to read agent {}: {}", stream_name, e))?;
    Ok(data)
}

/// Claude 一次性辅助调用的参数构造（纯函数，方便单测）：
/// 基础固定为 `-p` + 只读（plan 模式 + 关掉工具）+ 不落会话文件；
/// 可选 `--model <model>`、`--output-format json` + `--json-schema`、`--max-budget-usd`。
fn claude_assist_args(
    prompt: &str,
    model: Option<&str>,
    output_json: bool,
    json_schema: Option<&Value>,
    max_budget_usd: Option<f64>,
) -> Vec<String> {
    let want_json = output_json || json_schema.is_some();
    let mut args = vec![
        "-p".to_string(),
        prompt.to_string(),
    ];
    if let Some(m) = model.filter(|m| crate::model_provider::is_safe_model_arg(m)) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    args.push("--output-format".to_string());
    args.push(if want_json { "json".to_string() } else { "text".to_string() });
    args.extend([
        "--permission-mode".to_string(),
        "plan".to_string(),
        "--tools".to_string(),
        "".to_string(),
        "--no-session-persistence".to_string(),
    ]);
    if let Some(schema) = json_schema {
        args.push("--json-schema".to_string());
        args.push(schema.to_string());
    }
    if let Some(budget) = max_budget_usd.filter(|b| b.is_finite() && *b > 0.0) {
        args.push("--max-budget-usd".to_string());
        args.push(budget.to_string());
    }
    args
}

/// 异步启动辅助 agent 子进程并带超时 kill。所有文件系统校验由调用方完成。
async fn run_assist_command_with_timeout(
    agent: &str,
    project_path: &str,
    args: Vec<String>,
    timeout_dur: Duration,
    timeout_label: &str,
) -> Result<Output, String> {
    let launch = crate::app_settings::get_agent_launch_spec(agent);
    let login_env: Vec<(String, String)> = crate::app_settings::get_login_shell_env().to_vec();

    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(args);
    cmd.current_dir(project_path);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);

    for key in crate::platform::SESSION_SCOPED_AGENT_ENV {
        cmd.env_remove(key);
    }
    for (key, value) in &login_env {
        cmd.env(key, value);
    }
    for (key, value) in &launch.extra_env {
        cmd.env(key, value);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn {agent}: {e}"))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture agent stdout".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Failed to capture agent stderr".to_string())?;

    let stdout_task = tokio::spawn(read_pipe_to_end(stdout, "stdout"));
    let stderr_task = tokio::spawn(read_pipe_to_end(stderr, "stderr"));

    let status = match tokio::time::timeout(timeout_dur, child.wait()).await {
        Ok(result) => result.map_err(|e| format!("Agent wait error: {}", e))?,
        Err(_) => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            stdout_task.abort();
            stderr_task.abort();
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Err(format!("{timeout_label}超时（{} 秒）", timeout_dur.as_secs()));
        }
    };

    let stdout_data = stdout_task
        .await
        .map_err(|e| format!("Agent stdout task failed: {}", e))??;
    let stderr_data = stderr_task
        .await
        .map_err(|e| format!("Agent stderr task failed: {}", e))??;

    Ok(Output {
        status,
        stdout: stdout_data,
        stderr: stderr_data,
    })
}

/// 统一的后台辅助模型调用（供 worklog / 规则提炼 / 路由 / 审计 Reviewer 复用）。
#[derive(Clone, Debug)]
pub(crate) struct HeadlessAssistOpts {
    pub agent: String,
    pub project_path: String,
    pub prompt: String,
    pub model: Option<String>,
    pub timeout: Duration,
    pub json_schema: Option<Value>,
    pub output_json: bool,
    pub max_budget_usd: Option<f64>,
}

#[derive(Clone, Debug)]
pub(crate) struct HeadlessAssistOut {
    pub structured: Option<Value>,
    pub text: String,
    pub is_error: bool,
}

/// 解析 headless 输出：若外层是 `--output-format json` 的 JSON 对象，优先取 `structured_output`，
/// 其次把 `result` 字符串按 JSON 解析（object/array 才算结构化结果），`text` 取 `result` 文本；
/// 外层不是 JSON（如 `--output-format text`）时原样返回文本。
pub(crate) fn parse_headless_output(stdout: &str) -> HeadlessAssistOut {
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(stdout.trim()) {
        let is_error = obj.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        let result_text = obj
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let structured = obj
            .get("structured_output")
            .cloned()
            .filter(|v| !v.is_null())
            .or_else(|| {
                serde_json::from_str::<Value>(result_text.trim())
                    .ok()
                    .filter(|v| v.is_object() || v.is_array())
            });
        let text = if result_text.is_empty() {
            stdout.trim().to_string()
        } else {
            result_text
        };
        HeadlessAssistOut {
            structured,
            text,
            is_error,
        }
    } else {
        HeadlessAssistOut {
            structured: None,
            text: stdout.trim().to_string(),
            is_error: false,
        }
    }
}

/// 纯函数：当带 `--json-schema` 的调用失败时，是否值得去掉 `--json-schema` 重试一次。
/// 超时绝不重试（避免双倍耗时/成本）；schema/结构化输出相关报错允许去掉 schema 重试一次。
pub(crate) fn should_retry_without_schema(is_error: bool, error_text: &str) -> bool {
    if !is_error {
        return false;
    }
    let lower = error_text.to_ascii_lowercase();
    if lower.contains("timeout") || lower.contains("timed out") || error_text.contains("超时") {
        return false;
    }
    lower.contains("schema") || lower.contains("structured") || lower.contains("json_schema")
}

pub(crate) async fn run_headless_assist(
    opts: HeadlessAssistOpts,
) -> Result<HeadlessAssistOut, String> {
    let project_for_check = opts.project_path.clone();
    tokio::task::spawn_blocking(move || {
        validate_project_path_for_naming(&project_for_check)
    })
    .await
    .map_err(|e| format!("project_path check failed: {e}"))??;

    let want_json = opts.output_json || opts.json_schema.is_some();
    let first_args = claude_assist_args(
        &opts.prompt,
        opts.model.as_deref(),
        want_json,
        opts.json_schema.as_ref(),
        opts.max_budget_usd,
    );
    let first = run_assist_command_with_timeout(
        &opts.agent,
        &opts.project_path,
        first_args,
        opts.timeout,
        "辅助模型调用",
    )
    .await;

    let first_out = 'attempt: {
        match first {
            Ok(output) if output.status.success() => {
                let out = parse_headless_output(&String::from_utf8_lossy(&output.stdout));
                if out.is_error
                    && opts.json_schema.is_some()
                    && should_retry_without_schema(true, &out.text)
                {
                    break 'attempt None;
                }
                break 'attempt Some(Ok(out));
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                let combined = format!("{stderr}{stdout}");
                let (short, _) = crate::autonomy::store::truncate_chars(
                    &crate::telemetry::redact::redact_text(&combined),
                    500,
                );
                if opts.json_schema.is_some() && should_retry_without_schema(true, &short) {
                    break 'attempt None;
                }
                break 'attempt Some(Err(format!("Agent failed: {short}")));
            }
            Err(e) => {
                if opts.json_schema.is_some() && should_retry_without_schema(true, &e) {
                    break 'attempt None;
                }
                break 'attempt Some(Err(e));
            }
        }
    };
    if let Some(result) = first_out {
        return result;
    }

    // 带 schema 失败且判定属于 schema 兼容性问题时，去掉 `--json-schema` 重试 1 次。
    let retry_args = claude_assist_args(
        &opts.prompt,
        opts.model.as_deref(),
        true,
        None,
        opts.max_budget_usd,
    );
    let second = run_assist_command_with_timeout(
        &opts.agent,
        &opts.project_path,
        retry_args,
        opts.timeout,
        "辅助模型调用",
    )
    .await?;
    if !second.status.success() {
        let stderr = String::from_utf8_lossy(&second.stderr);
        let stdout = String::from_utf8_lossy(&second.stdout);
        let (short, _) = crate::autonomy::store::truncate_chars(
            &crate::telemetry::redact::redact_text(&format!("{stderr}{stdout}")),
            500,
        );
        return Err(format!("Agent failed: {short}"));
    }
    Ok(parse_headless_output(&String::from_utf8_lossy(&second.stdout)))
}

/// 优先在 stdout 中提取被 `<TITLE>...</TITLE>` 包裹的标题。
/// 取最后一对 `<TITLE>...</TITLE>`，避免同一输出段内更早的示例或解释文本干扰。
fn extract_titled_answer(stdout: &str) -> Option<String> {
    const OPEN: &str = "<TITLE>";
    const CLOSE: &str = "</TITLE>";
    let close_pos = stdout.rfind(CLOSE)?;
    let prefix = &stdout[..close_pos];
    let open_start = prefix.rfind(OPEN)? + OPEN.len();
    let inner = stdout[open_start..close_pos].trim();
    if inner.is_empty() {
        None
    } else {
        Some(inner.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// 取 `<SUMMARY>…</SUMMARY>` 里的正文。**保留换行** —— 摘要是有结构的（分点、代码块），
/// 不能像标题那样把空白压成一行。
fn extract_summary_answer(stdout: &str) -> Option<String> {
    const OPEN: &str = "<SUMMARY>";
    const CLOSE: &str = "</SUMMARY>";
    let close_pos = stdout.rfind(CLOSE)?;
    let open_start = stdout[..close_pos].rfind(OPEN)? + OPEN.len();
    let inner = stdout[open_start..close_pos].trim();
    if inner.is_empty() {
        None
    } else {
        Some(inner.to_string())
    }
}

fn sanitize_title(raw: &str) -> String {
    let trimmed = raw.trim();
    let trimmed = trimmed
        .strip_prefix("<TITLE>")
        .and_then(|value| value.strip_suffix("</TITLE>"))
        .unwrap_or(trimmed)
        .trim();
    let stripped = trimmed.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\''
                | '`'
                | '\u{201C}'
                | '\u{201D}'
                | '\u{2018}'
                | '\u{2019}'
                | '《'
                | '》'
                | '【'
                | '】'
                | '「'
                | '」'
        )
    });
    let stripped = stripped
        .trim_end_matches(|c: char| matches!(c, '.' | '。' | '!' | '！' | '?' | '？'))
        .trim();
    stripped
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

fn truncate_prompt(prompt: String) -> String {
    if prompt.chars().count() <= MAX_PROMPT_CHARS {
        prompt
    } else {
        prompt.chars().take(MAX_PROMPT_CHARS).collect::<String>() + "…"
    }
}

#[tauri::command]
pub async fn generate_task_name(
    project_path: String,
    agent: String,
    session_path: Option<String>,
    original_prompt: String,
) -> Result<String, String> {
    if agent != "claude" {
        return Err(format!("Unsupported agent: {}", agent));
    }

    let project_for_validation = project_path.clone();
    tokio::task::spawn_blocking(move || validate_project_path_for_naming(&project_for_validation))
        .await
        .map_err(|e| format!("project_path 校验线程错误: {}", e))??;

    let summary = if let Some(raw_path) = session_path {
        let project_for_summary = project_path.clone();
        tokio::task::spawn_blocking(move || {
            match crate::session::validate_session_path(&raw_path, &project_for_summary) {
                Ok(canonical) => {
                    crate::session::extract_session_summary_text(&canonical.to_string_lossy(), 7000)
                }
                Err(e) => {
                    eprintln!("[generate_task_name] session_path 校验失败：{}", e);
                    None
                }
            }
        })
        .await
        .map_err(|e| format!("摘要线程错误: {}", e))?
    } else {
        None
    };

    let truncated_prompt = truncate_prompt(original_prompt);
    let full_prompt = build_naming_prompt(&truncated_prompt, summary.as_deref());

    // 命名走 ModelPolicy 的 fast 档（未配置 models.json / fast 时返回 None，不传 --model 保持原样）。
    // 仍用 `--output-format text` 与原 `<TITLE>` 提取，保持既有行为与单测不变。
    let fast_model = tokio::task::spawn_blocking(crate::model_provider::fast_assist_model_arg)
        .await
        .ok()
        .flatten();
    let args = claude_assist_args(&full_prompt, fast_model.as_deref(), false, None, None);
    let output =
        run_assist_command_with_timeout(&agent, &project_path, args, NAMING_TIMEOUT, "生成任务名称").await?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let (msg, _) = crate::autonomy::store::truncate_chars(&format!("{stderr}{stdout}"), 500);
        return Err(format!("Agent failed: {msg}"));
    }

    let raw = String::from_utf8_lossy(&output.stdout).into_owned();
    let answer = extract_titled_answer(&raw).unwrap_or_else(|| raw.trim().to_string());

    let sanitized = sanitize_title(&answer);
    if sanitized.is_empty() {
        return Err("Agent returned empty response.".to_string());
    }
    Ok(sanitized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_assist_args_use_read_only_ephemeral_session() {
        let claude = claude_assist_args("写个摘要", None, false, None, None);
        assert!(claude.contains(&"--permission-mode".to_string()));
        assert!(claude.contains(&"--no-session-persistence".to_string()));
        assert!(!claude.contains(&"--model".to_string()));
        assert!(claude.windows(2).any(|w| w == ["--output-format", "text"]));
    }

    #[test]
    fn extracts_titled_answer_from_wrapped_output() {
        let stdout = "Claude Code v2.1.87\n<TITLE>修复登录页 token 过期</TITLE>\n";
        assert_eq!(
            extract_titled_answer(stdout).as_deref(),
            Some("修复登录页 token 过期")
        );
    }

    #[test]
    fn extract_titled_takes_last_match_avoiding_prompt_echo() {
        let stdout = "user\n...例如：<TITLE>修复登录页 token 过期</TITLE> 是示例\n<TITLE>重构 PTY 缓冲区到 64KB</TITLE>\n";
        assert_eq!(
            extract_titled_answer(stdout).as_deref(),
            Some("重构 PTY 缓冲区到 64KB")
        );
    }

    #[test]
    fn extract_titled_answer_collapses_internal_whitespace() {
        let stdout = "<TITLE>  Fix\n  login\tbug  </TITLE>";
        assert_eq!(
            extract_titled_answer(stdout).as_deref(),
            Some("Fix login bug")
        );
    }

    #[test]
    fn extract_titled_answer_returns_none_when_tag_missing() {
        assert_eq!(extract_titled_answer("plain output without tags"), None);
        assert_eq!(extract_titled_answer("<TITLE></TITLE>"), None);
        assert_eq!(extract_titled_answer("<TITLE>  </TITLE>"), None);
    }

    #[test]
    fn sanitize_strips_quotes_and_trailing_punct() {
        assert_eq!(
            sanitize_title("\"Fix login token expiration!\""),
            "Fix login token expiration"
        );
        assert_eq!(
            sanitize_title("「修复登录 token 过期。」"),
            "修复登录 token 过期"
        );
    }

    #[test]
    fn sanitize_strips_wrapping_title_tags() {
        assert_eq!(
            sanitize_title("<TITLE>熟悉项目 README 和 AGENTS 规范</TITLE>"),
            "熟悉项目 README 和 AGENTS 规范"
        );
    }

    #[test]
    fn sanitize_truncates_to_120_chars() {
        let long = "a".repeat(200);
        assert_eq!(sanitize_title(&long).chars().count(), MAX_TITLE_CHARS);
    }

    #[test]
    fn build_naming_prompt_with_summary() {
        let p = build_naming_prompt("修一下登录 bug", Some("[用户] 登录失败 [AI] 看看 auth.ts"));
        assert!(p.contains("修一下登录 bug"));
        assert!(p.contains("[用户] 登录失败"));
    }

    #[test]
    fn build_naming_prompt_without_summary_uses_fallback() {
        let p = build_naming_prompt("写个 hello world", None);
        assert!(p.contains(NAMING_FALLBACK_SUMMARY));
    }
}

// ── 流转用的上下文压缩 ────────────────────────────────────────────────────────

const COMPRESS_TIMEOUT: Duration = Duration::from_secs(120);
const COMPRESS_SUMMARY_CHARS: usize = 24000;

const COMPRESS_PROMPT_TEMPLATE: &str = r#"下面是一段开发会话的记录。请把它压缩成一份**交接摘要**，给另一个 AI 助手接着干活用。

要求：
- 只输出摘要本身，用 <SUMMARY> 和 </SUMMARY> 包住，不要写任何别的话；
- 结构固定为：1) 目标 2) 已完成 3) 未完成 / 卡在哪 4) 关键决策与原因 5) 关键文件与命令 6) 建议的下一步；
- 保留必要的文件路径、命令、报错原文；删掉闲聊、寒暄和重复内容；
- 用中文，控制在 800 字以内。

<会话记录>
{summary}
</会话记录>"#;

#[tauri::command]
pub async fn compress_session_context(
    project_path: String,
    agent: String,
    session_path: Option<String>,
) -> Result<String, String> {
    if agent != "claude" {
        return Err(format!("Unsupported agent: {}", agent));
    }

    let project_for_validation = project_path.clone();
    tokio::task::spawn_blocking(move || validate_project_path_for_naming(&project_for_validation))
        .await
        .map_err(|e| format!("project_path 校验线程错误: {}", e))??;

    let raw_path = session_path.ok_or_else(|| "缺少会话文件路径".to_string())?;
    let project_for_summary = project_path.clone();
    let transcript =
        tokio::task::spawn_blocking(move || {
            match crate::session::validate_session_path(&raw_path, &project_for_summary) {
                Ok(canonical) => crate::session::extract_session_summary_text(
                    &canonical.to_string_lossy(),
                    COMPRESS_SUMMARY_CHARS,
                ),
                Err(e) => {
                    eprintln!("[compress_session_context] session_path 校验失败：{}", e);
                    None
                }
            }
        })
        .await
        .map_err(|e| format!("摘要线程错误: {}", e))?
        .ok_or_else(|| "读不到会话内容".to_string())?;

    let prompt = COMPRESS_PROMPT_TEMPLATE.replace("{summary}", &transcript);
    let fast_model = tokio::task::spawn_blocking(crate::model_provider::fast_assist_model_arg)
        .await
        .ok()
        .flatten();
    let args = claude_assist_args(&prompt, fast_model.as_deref(), false, None, None);
    let output = run_assist_command_with_timeout(
        &agent,
        &project_path,
        args,
        COMPRESS_TIMEOUT,
        "压缩会话上下文",
    )
    .await?;

    if !output.status.success() {
        let (msg, _) = crate::autonomy::store::truncate_chars(
            &format!(
                "{}{}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&output.stdout)
            ),
            500,
        );
        return Err(format!("Agent failed: {msg}"));
    }

    let raw = String::from_utf8_lossy(&output.stdout).into_owned();
    extract_summary_answer(&raw)
        .or_else(|| {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
        .ok_or_else(|| "压缩没有返回内容".to_string())
}

#[cfg(test)]
mod compress_tests {
    use super::extract_summary_answer;

    #[test]
    fn keeps_line_breaks_and_structure() {
        let out = "废话\n<SUMMARY>\n1) 目标：修登录\n2) 已完成：改了 auth.ts\n</SUMMARY>\n尾巴";
        assert_eq!(
            extract_summary_answer(out).unwrap(),
            "1) 目标：修登录\n2) 已完成：改了 auth.ts"
        );
    }

    #[test]
    fn none_when_missing_or_empty() {
        assert!(extract_summary_answer("没有标签").is_none());
        assert!(extract_summary_answer("<SUMMARY>   </SUMMARY>").is_none());
    }
}

#[cfg(test)]
mod headless_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn assist_args_include_model_schema_and_budget_only_when_requested() {
        let schema = json!({"type": "object", "required": ["difficulty"]});
        let args = claude_assist_args(
            "评估难度",
            Some("ccs-claude-ollama--deepseek-v4.1-flash[1m]"),
            false,
            Some(&schema),
            Some(0.3),
        );
        assert!(args.windows(2).any(|w| w == ["--model", "ccs-claude-ollama--deepseek-v4.1-flash[1m]"]));
        assert!(args.windows(2).any(|w| w == ["--output-format", "json"]));
        assert!(args.contains(&"--json-schema".to_string()));
        assert!(args.windows(2).any(|w| w == ["--max-budget-usd", "0.3"]));
        assert!(args.contains(&"--no-session-persistence".to_string()));

        // 模型参数注入防护：带 - 开头的模型名即使传进来也被忽略
        let bad = claude_assist_args("hi", Some("--dangerously-skip-permissions"), false, None, None);
        assert!(!bad.contains(&"--model".to_string()));
        assert!(!bad.contains(&"--dangerously-skip-permissions".to_string()));
    }

    #[test]
    fn parse_prefers_structured_output_over_result_string() {
        let stdout = r#"{"type":"result","is_error":false,"result":"{\"difficulty\":9}","structured_output":{"difficulty":2,"risk":"low"}}"#;
        let out = parse_headless_output(stdout);
        assert!(!out.is_error);
        assert_eq!(out.structured.as_ref().unwrap()["difficulty"], 2);
        assert_eq!(out.text, "{\"difficulty\":9}");
    }

    #[test]
    fn parse_falls_back_to_result_json_then_text_and_flags_errors() {
        let out_json_str = parse_headless_output(
            r#"{"is_error":false,"result":"{\"a\":1}"}"#,
        );
        assert_eq!(out_json_str.structured.as_ref().unwrap()["a"], 1);

        let out_plain_result = parse_headless_output(
            r#"{"is_error":false,"result":"普通文本答案"}"#,
        );
        assert_eq!(out_plain_result.structured, None);
        assert_eq!(out_plain_result.text, "普通文本答案");

        let out_text_mode = parse_headless_output("<TITLE>标题</TITLE>");
        assert_eq!(out_text_mode.text, "<TITLE>标题</TITLE>");
        assert!(out_text_mode.structured.is_none());

        let err_out = parse_headless_output(
            r#"{"is_error":true,"result":"schema validation failed"}"#,
        );
        assert!(err_out.is_error);
    }

    #[test]
    fn fast_tier_resolution_helper_semantics() {
        // 纯解析验证：fast_assist_model_arg 依赖 models.json 文件存在性，这里用纯函数构造同语义夹具验证 fast 查找。
        let mut policy = crate::model_provider::ModelPolicy::default();
        policy.tiers.fast = "fast-p".to_string();
        let profiles = vec![crate::model_provider::ModelProfile {
            id: "fast-p".to_string(),
            label: "fast-p".to_string(),
            provider: "ollama".to_string(),
            one_m: true,
            context_window: Some(1_000_000),
            supports_tools: Some(true),
            supports_vision: None,
            cost_tier: None,
            source: "manual".to_string(),
            verified_at: None,
            last_probe_error: None,
        }];
        let found = profiles
            .iter()
            .find(|p| p.id == policy.tiers.fast)
            .and_then(crate::model_provider::model_cli_arg);
        assert_eq!(found.as_deref(), Some("fast-p[1m]"));
        policy.tiers.fast = "".to_string();
        assert!(policy.tiers.fast.trim().is_empty());
    }

    #[test]
    fn retry_without_schema_only_for_schema_errors_never_timeout() {
        assert!(should_retry_without_schema(
            true,
            "Invalid JSON schema provided by --json-schema"
        ));
        assert!(should_retry_without_schema(true, "structured_output validation error"));
        assert!(!should_retry_without_schema(true, "辅助模型调用超时（120 秒）"));
        assert!(!should_retry_without_schema(true, "request timed out after 30s"));
        assert!(!should_retry_without_schema(true, "rate limit exceeded 429"));
        assert!(!should_retry_without_schema(false, "schema"));
    }
}
