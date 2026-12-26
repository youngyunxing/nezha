//! 有界多模型协同后端（Step 13 / `docs/dispatcher-prd.md` §11）：
//! - 本模块**绝不创建 PTY / 不写 `tasks.json`**：Executor 真实任务由前端 `useCollabWorkflow` 调 `App.tsx` 编排函数创建；
//! - Planner / Reviewer 均走 `run_headless_assist`（内部固定 `--permission-mode plan --tools "" --no-session-persistence`），只读无工具；
//! - Reviewer 只接收原文、验收标准、计划摘要、git diff、命令与工具错误事实（+ 用户显式授权的验证命令输出），
//!   **绝不包含 `final_assistant_text` / 思维链 / 会话全文**；交叉模型经 `resolve_profile_for_role`；
//! - `effectivePass` 由 Rust 硬复核（`verdict=="pass"` 且无 high/medium findings），Reviewer 只输出 findings 不改代码。

pub(crate) mod policy;
pub(crate) mod store;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

use crate::agent_assist::{run_headless_assist, HeadlessAssistOpts};
use crate::autonomy::store::{truncate_chars, validate_id_component};
use crate::model_provider::{model_cli_arg, resolve_profile_for_role};

/// Planner/Reviewer 无流式 JSON 调用的单次响应防挂死超时（秒）。不是协同总时长限制：只防模型 API 死等无限挂起，超时即暂停可重试/跳过。
pub(crate) const HEADLESS_PLAN_REVIEW_TIMEOUT_SECS: u64 = 300;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabPlanItem {
    pub title: String,
    pub detail: String,
    pub files_hint: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabSubtaskPlan {
    pub title: String,
    pub prompt: String,
    pub files_hint: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabPlan {
    pub goal: String,
    pub acceptance_criteria: Vec<String>,
    pub steps: Vec<CollabPlanItem>,
    pub suggested_subtasks: Vec<CollabSubtaskPlan>,
    pub risks: Vec<String>,
    pub model_label: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabReviewFinding {
    pub severity: String,
    pub file: Option<String>,
    pub issue: String,
    pub suggestion: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabCriterionCheck {
    pub criterion: String,
    pub passed: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabReview {
    pub verdict: String,
    pub effective_pass: bool,
    pub summary: String,
    pub findings: Vec<CollabReviewFinding>,
    pub checked_criteria: Vec<CollabCriterionCheck>,
    pub model_label: Option<String>,
    pub reviewer_model_id: Option<String>,
    pub cross_model_applied: Option<bool>,
    pub verify_output: Option<String>,
    pub round: u32,
    pub duration_ms: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabRunLimits {
    pub max_subtasks: u32,
    pub max_fix_rounds: u32,
    pub max_duration_minutes: u32,
    pub max_total_tokens: u64,
    pub max_estimated_cost_usd: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabRunRecord {
    pub run_id: String,
    pub project_id: String,
    pub objective: String,
    pub original_prompt: String,
    #[serde(default)]
    pub difficulty: Option<u32>,
    pub stage: String,
    #[serde(default)]
    pub status_note: String,
    pub limits: CollabRunLimits,
    #[serde(default)]
    pub parallel_workers: bool,
    #[serde(default)]
    pub verify_command: Option<String>,
    #[serde(default)]
    pub allow_verify: bool,
    #[serde(default = "default_permission_mode")]
    pub permission_mode: String,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub plan: Option<CollabPlan>,
    #[serde(default)]
    pub executor_task_id: Option<String>,
    #[serde(default)]
    pub worker_task_ids: Vec<String>,
    #[serde(default)]
    pub fix_rounds_completed: u32,
    #[serde(default)]
    pub reviews: Vec<CollabReview>,
    pub started_at: i64,
    pub updated_at: i64,
    pub stage_started_at: i64,
    #[serde(default)]
    pub executor_started_at: i64,
    #[serde(default)]
    pub budget_window_started_at: i64,
    #[serde(default)]
    pub budget_pause_reason: Option<String>,
    #[serde(default)]
    pub paused_from_stage: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub used_total_tokens: u64,
    #[serde(default)]
    pub steer_epoch: u64,
    #[serde(default)]
    pub steer_messages: Vec<CollabSteerMessage>,
    #[serde(default)]
    pub pending_steers: Vec<CollabPendingSteer>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabSteerMessage {
    pub id: String,
    pub role: String,
    pub text: String,
    pub created_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabPendingSteer {
    pub task_id: String,
    pub instruction: String,
    pub urgency: String,
    pub created_at: i64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabConfigView {
    pub max_subtasks: u32,
    pub max_depth: u32,
    pub default_max_fix_rounds: u32,
    pub default_max_duration_minutes: u32,
    pub default_max_total_tokens: u64,
    pub default_max_estimated_cost_usd: f64,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ReviewerInput {
    pub objective: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub plan_titles: Vec<String>,
    pub project_root: String,
    #[serde(default)]
    pub worktree_roots: Vec<String>,
    #[serde(default)]
    pub session_path: Option<String>,
    #[serde(default)]
    pub session_cwd: Option<String>,
    #[serde(default)]
    pub verify_command: Option<String>,
    #[serde(default)]
    pub allow_verify: bool,
    #[serde(default)]
    pub verify_cwd: Option<String>,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub round: u32,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionUsage {
    pub total_tokens: u64,
    pub context_tokens: u64,
    pub duration_secs: f64,
}

fn default_permission_mode() -> String {
    "full_access".to_string()
}

// ── Schema 与纯解析 / prompt 拼装（可精确单测） ────────────────────────────────

fn planner_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "goal": { "type": "string" },
            "acceptanceCriteria": { "type": "array", "items": { "type": "string" }, "maxItems": 12 },
            "steps": {
                "type": "array", "maxItems": 20,
                "items": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "detail": { "type": "string" },
                        "filesHint": { "type": "string" }
                    },
                    "required": ["title"]
                }
            },
            "suggestedSubtasks": {
                "type": "array", "maxItems": 4,
                "items": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "prompt": { "type": "string" },
                        "filesHint": { "type": "string" }
                    },
                    "required": ["title"]
                }
            },
            "risks": { "type": "array", "items": { "type": "string" }, "maxItems": 10 }
        },
        "required": ["goal", "acceptanceCriteria", "steps"]
    })
}

fn review_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "verdict": { "type": "string", "enum": ["pass", "changes_requested"] },
            "summary": { "type": "string" },
            "findings": {
                "type": "array", "maxItems": 30,
                "items": {
                    "type": "object",
                    "properties": {
                        "severity": { "type": "string", "enum": ["high", "medium", "low"] },
                        "file": { "type": "string" },
                        "issue": { "type": "string" },
                        "suggestion": { "type": "string" }
                    },
                    "required": ["severity", "issue"]
                }
            },
            "checkedCriteria": {
                "type": "array", "maxItems": 20,
                "items": {
                    "type": "object",
                    "properties": { "criterion": { "type": "string" }, "passed": { "type": "boolean" } },
                    "required": ["criterion", "passed"]
                }
            }
        },
        "required": ["verdict", "summary", "findings"]
    })
}

fn clean_line(s: &str, max: usize) -> String {
    let filtered: String = s
        .chars()
        .filter(|c| (!c.is_control() || *c == ' ') && !matches!(c, '\u{200b}' | '\u{202a}'..='\u{202e}'))
        .collect();
    let redacted = crate::telemetry::redact::redact_text(&filtered);
    truncate_chars(redacted.trim(), max).0
}

fn parse_loose_object(structured: Option<&Value>, text: &str) -> Option<Value> {
    if let Some(v) = structured {
        if v.is_object() {
            return Some(v.clone());
        }
    }
    if let Ok(v) = serde_json::from_str::<Value>(text.trim()) {
        if v.is_object() {
            return Some(v);
        }
    }
    let (a, b) = (text.find('{')?, text.rfind('}')?);
    if b > a {
        serde_json::from_str::<Value>(&text[a..=b]).ok().filter(|v| v.is_object())
    } else {
        None
    }
}

pub(crate) fn parse_plan_output(
    structured: Option<&Value>,
    text: &str,
    max_subtasks: u32,
    model_label: Option<String>,
) -> Result<CollabPlan, String> {
    let v = parse_loose_object(structured, text).ok_or_else(|| "Planner 未输出合法 JSON 对象".to_string())?;
    let goal = v
        .get("goal")
        .and_then(Value::as_str)
        .map(|s| clean_line(s, 300))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "按用户原始需求完成实现".to_string());

    let mut criteria: Vec<String> = v
        .get("acceptanceCriteria")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| clean_line(s, 300))
                .filter(|s| !s.is_empty())
                .take(12)
                .collect()
        })
        .unwrap_or_default();
    if criteria.is_empty() {
        criteria.push("实现满足原始需求意图，未破坏现有功能与测试".to_string());
    }

    let mut steps: Vec<CollabPlanItem> = Vec::new();
    if let Some(arr) = v.get("steps").and_then(Value::as_array) {
        for item in arr.iter().take(20) {
            if let Some(s) = item.as_str() {
                let t = clean_line(s, 120);
                if !t.is_empty() {
                    steps.push(CollabPlanItem { title: t, detail: String::new(), files_hint: String::new() });
                }
            } else if item.is_object() {
                let title = item.get("title").and_then(Value::as_str).map(|s| clean_line(s, 120)).unwrap_or_default();
                if title.is_empty() {
                    continue;
                }
                let detail = item.get("detail").and_then(Value::as_str).map(|s| clean_line(s, 600)).unwrap_or_default();
                let files_hint = item
                    .get("filesHint")
                    .or_else(|| item.get("files_hint"))
                    .and_then(Value::as_str)
                    .map(|s| clean_line(s, 200))
                    .unwrap_or_default();
                steps.push(CollabPlanItem { title, detail, files_hint });
            }
        }
    }

    let cap_sub = policy::effective_max_subtasks(max_subtasks) as usize;
    let mut suggested_subtasks: Vec<CollabSubtaskPlan> = Vec::new();
    if let Some(arr) = v.get("suggestedSubtasks").and_then(Value::as_array) {
        for item in arr.iter().take(cap_sub) {
            let (title, prompt, files_hint) = if let Some(s) = item.as_str() {
                let t = clean_line(s, 120);
                (t.clone(), truncate_chars(s, 1500).0, String::new())
            } else {
                let t = item.get("title").and_then(Value::as_str).map(|s| clean_line(s, 120)).unwrap_or_default();
                let p = item.get("prompt").and_then(Value::as_str).map(|s| clean_line(s, 1500)).unwrap_or_else(|| t.clone());
                let fh = item
                    .get("filesHint")
                    .or_else(|| item.get("files_hint"))
                    .and_then(Value::as_str)
                    .map(|s| clean_line(s, 200))
                    .unwrap_or_default();
                (t, p, fh)
            };
            if !title.is_empty() {
                suggested_subtasks.push(CollabSubtaskPlan { title, prompt, files_hint });
            }
        }
    }
    suggested_subtasks.truncate(cap_sub);

    let risks: Vec<String> = v
        .get("risks")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(|s| clean_line(s, 200)).filter(|s| !s.is_empty()).take(10).collect())
        .unwrap_or_default();

    Ok(CollabPlan {
        goal,
        acceptance_criteria: criteria,
        steps,
        suggested_subtasks,
        risks,
        model_label,
    })
}

pub(crate) fn parse_review_output(
    structured: Option<&Value>,
    text: &str,
    round: u32,
    duration_ms: u64,
) -> Result<CollabReview, String> {
    let v = parse_loose_object(structured, text).ok_or_else(|| "Reviewer 未输出合法 JSON".to_string())?;
    let raw_verdict = v.get("verdict").and_then(Value::as_str).unwrap_or("").trim().to_lowercase();
    let verdict = if raw_verdict == "pass" { "pass".to_string() } else { "changes_requested".to_string() };

    let mut findings: Vec<CollabReviewFinding> = Vec::new();
    if let Some(arr) = v.get("findings").and_then(Value::as_array) {
        for f in arr.iter().take(30) {
            let issue = f.get("issue").and_then(Value::as_str).map(|s| clean_line(s, 300)).unwrap_or_default();
            if issue.is_empty() {
                continue;
            }
            let sev_raw = f.get("severity").and_then(Value::as_str).unwrap_or("").to_lowercase();
            let severity = match sev_raw.as_str() {
                "high" | "critical" => "high",
                "low" => "low",
                _ => "medium", // 非法/缺失 severity 保守按 medium（绝不放水让 pass 过关）
            };
            let file = f
                .get("file")
                .and_then(Value::as_str)
                .map(|s| clean_line(s, 160))
                .filter(|s| !s.is_empty());
            let suggestion = f
                .get("suggestion")
                .and_then(Value::as_str)
                .map(|s| clean_line(s, 300))
                .filter(|s| !s.is_empty());
            findings.push(CollabReviewFinding {
                severity: severity.to_string(),
                file,
                issue,
                suggestion,
            });
        }
    }

    let effective_pass = policy::compute_effective_pass(&verdict, &findings);
    let summary = v.get("summary").and_then(Value::as_str).map(|s| clean_line(s, 400)).unwrap_or_default();
    let checked_criteria: Vec<CollabCriterionCheck> = v
        .get("checkedCriteria")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(20)
                .filter_map(|c| {
                    let criterion = c.get("criterion")?.as_str().map(|s| clean_line(s, 200))?;
                    if criterion.is_empty() {
                        return None;
                    }
                    let passed = c.get("passed").and_then(Value::as_bool).unwrap_or(false);
                    Some(CollabCriterionCheck { criterion, passed })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(CollabReview {
        verdict,
        effective_pass,
        summary,
        findings,
        checked_criteria,
        model_label: None,
        reviewer_model_id: None,
        cross_model_applied: None,
        verify_output: None,
        round,
        duration_ms,
    })
}

/// 纯函数：把会话事实压缩成「测试与命令证据」文本——**签名与内部实现均绝不读取 `final_assistant_text` 或 `user_messages`**。
pub(crate) fn facts_to_test_evidence(
    facts: &crate::session::TaskFacts,
    verify_output: Option<&str>,
) -> String {
    let mut s = String::new();
    let recent_cmds: Vec<&String> = facts.commands.iter().rev().take(30).collect();
    s.push_str(&format!("工具调用总错误数：{}，是否发生文件写入：{}\n", facts.error_count, facts.had_file_writes));
    if !recent_cmds.is_empty() {
        s.push_str("最近执行的命令（旧→新最多 30 条）：\n");
        for c in recent_cmds.iter().rev() {
            s.push_str(&format!("- {}\n", clean_line(c, 200)));
        }
    }
    let errs: Vec<&crate::session::ToolCallFact> = facts.tool_calls.iter().filter(|t| t.is_error).take(12).collect();
    if !errs.is_empty() {
        s.push_str("工具报错摘录（真实 stderr/错误返回截断）：\n");
        for t in errs {
            s.push_str(&format!("- {} [{}]：{}\n", t.name, clean_line(&t.target, 100), clean_line(&t.error_excerpt, 300)));
        }
    }
    if let Some(v) = verify_output.filter(|s| !s.is_empty()) {
        s.push_str("\n用户显式授权运行的验证命令输出：\n");
        s.push_str(v);
        s.push('\n');
    }
    s
}

pub(crate) fn build_reviewer_prompt(
    objective: &str,
    acceptance_criteria: &[String],
    plan_titles: &[String],
    diff_text: &str,
    test_evidence: &str,
) -> String {
    let criteria_text = acceptance_criteria
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{}. {}", i + 1, c))
        .collect::<Vec<_>>()
        .join("\n");
    let plan_text = plan_titles
        .iter()
        .enumerate()
        .map(|(i, t)| format!("{}. {}", i + 1, t))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "你是独立的代码验收 Reviewer。你与执行该任务的模型相互独立、只读验收，**不要**也不允许修改任何代码或文件。\n\
         你只依据下方 5 项客观材料进行判断（你不会看到 Executor 的思维链或自述总结，请独立核实代码差异与测试证据）。\n\n\
         【1. 任务原文（原始需求）】\n{}\n\n\
         【2. 验收标准】\n{}\n\n\
         【3. 实施计划摘要】\n{}\n\n\
         【4. 代码 git diff（含新增未跟踪文本文件，已截断）】\n{}\n\n\
         【5. 测试与命令事实证据】\n{}\n\n\
         审查重点：功能是否满足原始需求与验收标准、边界条件/空值/并发安全、是否误改无关逻辑、测试证据是否充分、是否引入明显 bug 或安全风险。\n\
         输出要求：`verdict` 仅当没有 high/medium 问题且主要验收标准达成时才为 `\"pass\"`，否则为 `\"changes_requested\"`；\
         `findings` 逐条列出具体可定位的问题（`severity` 取 high|medium|low，`file` 可空，`issue` 具体，`suggestion` 简短修复方向）；`checkedCriteria` 逐条给出验收标准通过与否。",
        truncate_chars(objective, 6000).0,
        truncate_chars(&criteria_text, 3000).0,
        truncate_chars(&plan_text, 2000).0,
        truncate_chars(diff_text, 80_000).0,
        truncate_chars(test_evidence, 16_000).0,
    )
}

pub(crate) fn build_planner_prompt_with_context(objective: &str, max_subtasks: u32, context_brief: &str) -> String {
    let ctx = if context_brief.trim().is_empty() {
        "（未采集到额外项目画像，按通用工程实践规划）".to_string()
    } else {
        truncate_chars(context_brief, 4000).0
    };
    format!(
        "你是资深技术方案 Planner。请针对下方任务产出一份简洁、可执行、可验收的实现计划。\n\
         注意：你是只读规划角色且当前不开放文件工具，请结合下方提供的项目画像进行规划，不要臆造不存在的脚本命令；不要修改文件。\n\n\
         【任务原文】\n{}\n\n【项目简要画像（宿主只读采集）】\n{}\n\n\
         要求：\n\
         - `goal` 一句话概括目标；`acceptanceCriteria` 给 3–8 条可检验标准；`steps` 给 3–12 个有序执行步骤（含关键文件提示 `filesHint`）。\n\
         - 若任务可拆成相互独立、适合交给不同子会话并行实现的子任务，给 `suggestedSubtasks`（最多 {} 个，各自写明完整可执行 `prompt`）；不适合拆或耦合紧则返回空数组。\n\
         - `risks` 列出最多 5 个主要风险点。",
        truncate_chars(objective, 10_000).0,
        ctx,
        policy::effective_max_subtasks(max_subtasks)
    )
}

fn collect_project_context_brief_sync(root: &Path) -> String {
    let mut s = String::new();
    if let Ok(entries) = fs::read_dir(root) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name == "node_modules" || name == "target" {
                    None
                } else {
                    Some(if e.path().is_dir() { format!("{name}/") } else { name })
                }
            })
            .collect();
        names.sort();
        names.truncate(40);
        s.push_str(&format!("顶层目录/文件：{}\n", names.join(", ")));
    }
    if let Ok(pkg_raw) = fs::read_to_string(root.join("package.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&pkg_raw) {
            if let Some(name) = v.get("name").and_then(Value::as_str) {
                s.push_str(&format!("package.json name: {}\n", clean_line(name, 80)));
            }
            if let Some(scripts) = v.get("scripts").and_then(Value::as_object) {
                let keys: Vec<&str> = scripts.keys().take(20).map(String::as_str).collect();
                s.push_str(&format!("可用 npm scripts: {}\n", keys.join(", ")));
            }
        }
    }
    if let Ok(readme) = fs::read_to_string(root.join("README.md")) {
        s.push_str(&format!("README 摘要：\n{}\n", truncate_chars(&readme, 1500).0));
    }
    s
}

// ── 有界子进程与 git/diff 收集（异步带超时，stdout/stderr 字节封顶） ───────────

async fn run_capped_process(
    program: &str,
    args: &[String],
    cwd: &Path,
    timeout_dur: Duration,
    max_stdout_bytes: u64,
    clear_env_whitelist: Option<Vec<(String, String)>>,
) -> (Option<i32>, String, String, bool) {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(envs) = clear_env_whitelist {
        cmd.env_clear().envs(envs);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (None, String::new(), format!("启动失败：{e}"), false),
    };
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();

    let work = async {
        let out_read = async {
            let mut b = Vec::new();
            if let Some(p) = out_pipe.take() {
                let _ = p.take(max_stdout_bytes).read_to_end(&mut b).await;
            }
            b
        };
        let err_read = async {
            let mut b = Vec::new();
            if let Some(p) = err_pipe.take() {
                let _ = p.take(32 * 1024).read_to_end(&mut b).await;
            }
            b
        };
        let (o, e, st) = tokio::join!(out_read, err_read, child.wait());
        let status = st.ok();
        (status.and_then(|s| s.code()), o, e)
    };

    match tokio::time::timeout(timeout_dur, work).await {
        Ok((code, out_b, err_b)) => (
            code,
            String::from_utf8_lossy(&out_b).into_owned(),
            String::from_utf8_lossy(&err_b).into_owned(),
            false,
        ),
        Err(_) => {
            crate::capability::sandbox::kill_child_group(&mut child).await;
            (None, String::new(), format!("执行超时（{}s），已按进程组终止", timeout_dur.as_secs()), true)
        }
    }
}

pub(crate) fn is_safe_git_ref(raw: &str) -> bool {
    let t = raw.trim();
    !t.is_empty()
        && t.len() <= 120
        && !t.starts_with('-')
        && !t.contains("..")
        && t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.'))
}

async fn git_output_bounded(cwd: &Path, args: &[&str], max_bytes: u64) -> String {
    let arg_owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (code, out, _, _) = run_capped_process("git", &arg_owned, cwd, Duration::from_secs(8), max_bytes, None).await;
    if code == Some(0) { out } else { String::new() }
}

async fn collect_git_diff_section(root: &Path, base_ref: Option<&str>, max_chars: usize, label: &str) -> String {
    let mut diff_target = "HEAD".to_string();
    if let Some(br) = base_ref.filter(|b| is_safe_git_ref(b)) {
        let mb = git_output_bounded(root, &["merge-base", "HEAD", br], 4096).await;
        let sha = mb.trim().to_string();
        if sha.len() >= 7 && sha.len() <= 64 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
            diff_target = sha;
        }
    }
    let stat_args: Vec<&str> = vec!["diff", "--stat", diff_target.as_str()];
    let diff_args: Vec<&str> = vec!["diff", "--no-ext-diff", "--no-color", diff_target.as_str()];
    let stat = git_output_bounded(root, &stat_args, 32_000).await;
    let diff = git_output_bounded(root, &diff_args, 120_000).await;
    let untracked_list = git_output_bounded(root, &["ls-files", "--others", "--exclude-standard", "-z"], 64_000).await;

    let mut section = format!("--- 范围：{label} ---\n[diff --stat]\n{stat}\n[diff]\n{diff}\n");
    let mut count_files = 0usize;
    for rel_bytes in untracked_list.split('\0').filter(|s| !s.trim().is_empty()).take(15) {
        let rel = rel_bytes.trim();
        if rel.contains("..") || rel.starts_with('/') {
            continue;
        }
        let full = root.join(rel);
        let Ok(meta) = fs::metadata(&full) else { continue };
        if !meta.is_file() || meta.len() > 256 * 1024 {
            continue;
        }
        if let Ok(bytes) = fs::read(&full) {
            if bytes.iter().take(8000).any(|b| *b == 0) {
                continue; // 二进制文件跳过内容只列路径
            }
            let txt: String = String::from_utf8_lossy(&bytes).lines().take(80).collect::<Vec<_>>().join("\n");
            section.push_str(&format!("[新增文件 {}]\n{}\n", rel, txt));
            count_files += 1;
            if count_files >= 15 {
                break;
            }
        }
    }
    truncate_chars(&crate::telemetry::redact::redact_text(&section), max_chars).0
}

fn known_worktree_paths_for_project(project_id: &str, project_root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Ok(tasks) = crate::storage::load_project_tasks(project_id.to_string()) {
        for t in tasks {
            if let Some(wt) = t.worktree_path.as_deref().filter(|w| !w.trim().is_empty()) {
                if let Ok(c) = Path::new(wt).canonicalize() {
                    out.push(c);
                }
            }
        }
    }
    // 同时收集同根下其他项目的 worktree 目录（如多仓子目录）——仅 canonicalize 存在的目录
    if let Ok(rd) = fs::read_dir(project_root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.file_name().map(|n| n == ".nezha").unwrap_or(false) && p.join("worktrees").is_dir() {
                if let Ok(wrd) = fs::read_dir(p.join("worktrees")) {
                    for we in wrd.flatten() {
                        if let Ok(c) = we.path().canonicalize() {
                            out.push(c);
                        }
                    }
                }
            }
        }
    }
    out
}

fn build_verify_whitelist_env() -> Vec<(String, String)> {
    let login = crate::app_settings::get_login_shell_env();
    let path_val = login
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".to_string());
    let home_val = crate::platform::home_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "/tmp".to_string());
    let tmp_val = std::env::temp_dir().to_string_lossy().into_owned();
    vec![
        ("PATH".into(), path_val),
        ("HOME".into(), home_val),
        ("TMPDIR".into(), tmp_val),
        ("LANG".into(), "en_US.UTF-8".to_string()),
    ]
}

// ── Tauri 命令 ────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn collab_get_config() -> Result<CollabConfigView, String> {
    tokio::task::spawn_blocking(|| {
        let f = crate::model_provider::load_models_internal();
        Ok(CollabConfigView {
            max_subtasks: policy::effective_max_subtasks(f.policy.max_subtasks),
            max_depth: policy::effective_max_depth(f.policy.max_delegation_depth),
            default_max_fix_rounds: 10,
            default_max_duration_minutes: policy::DEFAULT_MAX_DURATION_MIN,
            default_max_total_tokens: policy::DEFAULT_MAX_TOTAL_TOKENS,
            default_max_estimated_cost_usd: policy::DEFAULT_MAX_COST_USD,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn collab_run_planner(
    run_id: String,
    objective: String,
    project_root: String,
    max_subtasks: u32,
) -> Result<CollabPlan, String> {
    validate_id_component(&run_id)?;
    if !store::valid_run_id(&run_id) {
        return Err("runId 格式不合法".to_string());
    }
    let obj = objective.trim().to_string();
    if obj.is_empty() || obj.chars().count() > 12_000 {
        return Err("协同目标为空或过长（≤12000 字）".to_string());
    }
    let root_canon = Path::new(&project_root).canonicalize().map_err(|e| format!("项目目录无效：{e}"))?;
    if !root_canon.is_dir() {
        return Err("项目路径不是目录".to_string());
    }
    let cap_sub = policy::effective_max_subtasks(max_subtasks);
    let context_brief = tokio::task::spawn_blocking({
        let r = root_canon.clone();
        move || collect_project_context_brief_sync(&r)
    })
    .await
    .unwrap_or_default();

    let (model_arg, model_label, model_base_id) = tokio::task::spawn_blocking(|| {
        let f = crate::model_provider::load_models_internal();
        if let Some(p) = resolve_profile_for_role(&f.policy, "planner", &f.profiles, None) {
            let cli = model_cli_arg(&p);
            let base = p.id.clone();
            (cli, Some(p.label), Some(base))
        } else {
            let cli = crate::model_provider::cli_arg_for_model_id(&f.policy.tiers.deep, &f.profiles);
            let base = f.policy.tiers.deep.strip_suffix("[1m]").unwrap_or(&f.policy.tiers.deep).to_string();
            (cli, Some("deep".to_string()), Some(base))
        }
    })
    .await
    .map_err(|e| e.to_string())?;

    crate::telemetry::emit(
        "model.routed",
        None,
        None,
        None,
        "collab",
        json!({ "reason": "job", "role": "planner", "modelId": model_base_id, "modelTier": "deep", "jobKind": "collab_planner" }),
    );

    let out = run_headless_assist(HeadlessAssistOpts {
        agent: "claude".to_string(),
        project_path: root_canon.to_string_lossy().into_owned(),
        prompt: build_planner_prompt_with_context(&obj, cap_sub, &context_brief),
        model: model_arg,
        timeout: Duration::from_secs(HEADLESS_PLAN_REVIEW_TIMEOUT_SECS),
        json_schema: Some(planner_schema()),
        output_json: true,
        max_budget_usd: Some(1.5),
    })
    .await?;

    if out.is_error {
        return Err(format!("Planner 调用返回错误：{}", truncate_chars(&out.text, 160).0));
    }
    parse_plan_output(out.structured.as_ref(), &out.text, cap_sub, model_label)
}

// ── 协同总入口「总控裁决」：把用户自然语言意图翻译成对目标子 Agent 的分派指令（只做分析，不碰 PTY） ──

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CollabSteerWorkerBrief {
    pub task_id: String,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub latest_reply_excerpt: String,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CollabSteerInput {
    pub objective: String,
    pub instruction: String,
    #[serde(default)]
    pub plan_summary: String,
    pub project_root: String,
    #[serde(default)]
    pub workers: Vec<CollabSteerWorkerBrief>,
    #[serde(default)]
    pub allowed_task_ids: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabSteerAction {
    pub target_task_id: String,
    pub instruction: String,
    pub urgency: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabSteerDecision {
    pub reply_to_user: String,
    pub actions: Vec<CollabSteerAction>,
}

fn clean_block(s: &str, max: usize) -> String {
    let filtered: String = s
        .chars()
        .filter(|c| (!c.is_control() || *c == '\n' || *c == '\t') && !matches!(c, '\u{200b}' | '\u{202a}'..='\u{202e}'))
        .collect();
    let redacted = crate::telemetry::redact::redact_text(&filtered);
    truncate_chars(redacted.trim(), max).0
}

fn steer_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "replyToUser": { "type": "string" },
            "actions": {
                "type": "array",
                "maxItems": 8,
                "items": {
                    "type": "object",
                    "properties": {
                        "targetTaskId": { "type": "string" },
                        "instruction": { "type": "string" },
                        "urgency": { "type": "string", "enum": ["checkpoint", "now"] }
                    },
                    "required": ["targetTaskId", "instruction", "urgency"]
                }
            }
        },
        "required": ["replyToUser", "actions"]
    })
}

/// 纯函数：解析并净化总控裁决输出。
/// - 只保留 `allowed_task_ids` 白名单内的 targetTaskId（`"all"`/`"*"` 展开为全部白名单任务），幻觉 id 直接丢弃；
/// - 同一目标任务去重合并指令（急话 `now` 优先级最高）；urgency 非 `"now"` 一律收敛为 `"checkpoint"`（温和安全默认）。
pub(crate) fn parse_and_sanitize_steer(
    structured: Option<&Value>,
    text: &str,
    allowed_task_ids: &[String],
) -> Result<CollabSteerDecision, String> {
    let v = parse_loose_object(structured, text).ok_or_else(|| "总控裁决未输出合法 JSON 对象".to_string())?;
    let allowed: Vec<String> = allowed_task_ids
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let is_allowed = |tid: &str| allowed.iter().any(|a| a == tid);

    let reply_to_user = v
        .get("replyToUser")
        .and_then(Value::as_str)
        .map(|s| clean_block(s, 1600))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "我已收到你的要求。".to_string());

    let mut actions: Vec<CollabSteerAction> = Vec::new();
    if let Some(arr) = v.get("actions").and_then(Value::as_array) {
        for item in arr.iter().take(12) {
            let Some(obj) = item.as_object() else { continue };
            let raw_tid = obj.get("targetTaskId").and_then(Value::as_str).unwrap_or("").trim();
            let ins = obj
                .get("instruction")
                .and_then(Value::as_str)
                .map(|s| clean_block(s, 4000))
                .unwrap_or_default();
            if ins.is_empty() || raw_tid.is_empty() {
                continue;
            }
            let urg_raw = obj.get("urgency").and_then(Value::as_str).unwrap_or("checkpoint").trim().to_lowercase();
            let urgency = if urg_raw == "now" { "now" } else { "checkpoint" }.to_string();

            let targets: Vec<String> = if raw_tid == "all" || raw_tid == "*" {
                allowed.clone()
            } else if is_allowed(raw_tid) {
                vec![raw_tid.to_string()]
            } else {
                vec![]
            };
            for tid in targets {
                if let Some(existing) = actions.iter_mut().find(|a| a.target_task_id == tid) {
                    if !existing.instruction.contains(&ins) {
                        existing.instruction = truncate_chars(&format!("{}\n{}", existing.instruction, ins), 4000).0;
                    }
                    if urgency == "now" {
                        existing.urgency = "now".to_string();
                    }
                } else {
                    actions.push(CollabSteerAction { target_task_id: tid, instruction: ins.clone(), urgency: urgency.clone() });
                }
            }
        }
    }
    actions.truncate(8);
    Ok(CollabSteerDecision { reply_to_user, actions })
}

fn build_steer_prompt(input: &CollabSteerInput) -> String {
    let allowed_str = if input.allowed_task_ids.is_empty() {
        "（当前还没有已启动的子 Agent taskId 可选，actions 请返回空数组）".to_string()
    } else {
        input.allowed_task_ids.join(", ")
    };
    let mut w_lines = String::new();
    for w in input.workers.iter().take(8) {
        let name = clean_line(&w.name, 80);
        let st = clean_line(&w.status, 30);
        let excerpt = clean_block(&w.latest_reply_excerpt, 500);
        w_lines.push_str(&format!(
            "- taskId={} | 名称={} | 状态={} | 最近回复摘要={}\n",
            clean_line(&w.task_id, 60),
            if name.is_empty() { "未命名" } else { &name },
            st,
            if excerpt.is_empty() { "暂无摘要".to_string() } else { excerpt }
        ));
    }
    if w_lines.is_empty() {
        w_lines.push_str("（子 Agent 尚未启动）\n");
    }
    let objective = clean_block(&input.objective, 1500);
    let plan = clean_block(&input.plan_summary, 1500);
    let instruction = clean_block(&input.instruction, 4000);
    format!(
        "你是「协同总控」的意图裁决器。用户正在跟协同总入口对话，你负责把用户的话翻译成给子 Agent（Worker/Executor，各自在独立 git worktree 写代码）的精准分派。\n\
         规则：\n\
         1. 输出 JSON：replyToUser（给用户看的中文说明）、actions（数组，每项含 targetTaskId、instruction、urgency）。\n\
         2. targetTaskId 只能严格使用给定白名单中的 id，或字面量 \"all\"（表示所有子 Agent），绝不编造 id。\n\
         3. urgency 默认一律用 \"checkpoint\"（温和纠偏：编排器会等目标子任务当前这一轮说完再写入，不打断代码）。只有用户明确要求「立刻停 / 马上改 / 打断 / 现在就停 / 别跑了」时才填 \"now\"。\n\
         4. 如果用户只是问进度、问状态、问计划等咨询问题（不需要给子 Agent 下达新工作指令）：actions 返回空数组 []，并在 replyToUser 里根据下方各子 Agent 最近回复摘要如实回答（摘要里没有的信息不要编造）。\n\
         5. 如果需要调整子 Agent 行为、改变优先级或暂停某方向后续工作（例如「发布那块先别跑」→ 给对应子任务的 instruction 写清「完成最小必要收尾后停下待命，不再推进发布联调，等下一步通知」），在 actions 里给出具体可执行的指令（把用户意图说明白、带必要背景，不要只丢一句指代不清的原话）。replyToUser 里用简短清楚的几点告诉用户你的调整安排。\n\n\
         【协同原始目标】\n{objective}\n\n\
         【当前计划摘要】\n{plan}\n\n\
         【可选子 Agent 白名单 taskId】\n{allowed_str}\n\n\
         【各子 Agent 实时状态与最近回复摘要】\n{w_lines}\n\
         【用户刚对总入口说的话】\n{instruction}\n"
    )
}

#[tauri::command]
pub async fn collab_steer_decide(run_id: String, input: CollabSteerInput) -> Result<CollabSteerDecision, String> {
    validate_id_component(&run_id)?;
    if !store::valid_run_id(&run_id) {
        return Err("runId 格式不合法".to_string());
    }
    if input.instruction.trim().is_empty() || input.instruction.chars().count() > 4000 {
        return Err("总入口指令为空或过长（≤4000 字）".to_string());
    }
    let root_canon = Path::new(&input.project_root)
        .canonicalize()
        .map_err(|e| format!("项目目录无效：{e}"))?;

    let (model_arg, model_base_id) = tokio::task::spawn_blocking(|| {
        let f = crate::model_provider::load_models_internal();
        if let Some(p) = resolve_profile_for_role(&f.policy, "planner", &f.profiles, None) {
            let cli = model_cli_arg(&p);
            let base = p.id.clone();
            (cli, Some(base))
        } else {
            (crate::model_provider::cli_arg_for_model_id(&f.policy.tiers.deep, &f.profiles), Some("deep".to_string()))
        }
    })
    .await
    .map_err(|e| e.to_string())?;

    crate::telemetry::emit(
        "model.routed",
        None,
        None,
        None,
        "collab",
        json!({ "reason": "job", "role": "planner", "modelId": model_base_id, "modelTier": "deep", "jobKind": "collab_steer" }),
    );

    let prompt = build_steer_prompt(&input);
    let out = run_headless_assist(HeadlessAssistOpts {
        agent: "claude".to_string(),
        project_path: root_canon.to_string_lossy().into_owned(),
        prompt,
        model: model_arg,
        timeout: Duration::from_secs(180),
        json_schema: Some(steer_schema()),
        output_json: true,
        max_budget_usd: Some(1.0),
    })
    .await?;

    if out.is_error {
        return Err(format!("总控分析调用返回错误：{}", truncate_chars(&out.text, 160).0));
    }
    parse_and_sanitize_steer(out.structured.as_ref(), &out.text, &input.allowed_task_ids)
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CollabClassifyCandidate {
    pub run_id: String,
    pub objective: String,
    pub stage: String,
    #[serde(default)]
    pub status_note: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CollabClassifyDecision {
    pub route: String,
    pub run_id: Option<String>,
}

fn classify_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "route": { "type": "string", "enum": ["steer", "normal"] },
            "runId": { "type": "string" }
        },
        "required": ["route", "runId"]
    })
}

fn build_classify_prompt(text: &str, candidates: &[CollabClassifyCandidate]) -> String {
    let mut c_lines = String::new();
    for c in candidates.iter().take(5) {
        c_lines.push_str(&format!(
            "- runId={} | 目标={} | 当前阶段={} | 最新状态={}\n",
            clean_line(&c.run_id, 80),
            clean_block(&c.objective, 240),
            clean_line(&c.stage, 30),
            clean_block(&c.status_note, 120),
        ));
    }
    format!(
        "你是统一聊天输入框的「协同分拣员」。用户在一个通用对话框里输入了一句话。请判断这句话是否是在**对下面某条已经存在的协同团队（多子 Agent 协同任务/协同总控）说话或问它**。\n\
         输出 JSON：route（只能是 \"steer\" 或 \"normal\"）、runId（route=steer 时填目标协同 runId，否则填空字符串 \"\"）。\n\
         判定规则：\n\
         1. route=\"steer\"：用户在询问已有协同/子 Agent 的进度、状态、卡在哪，或者指挥/调整/暂停/追加/修改已有协同或其子 Agent（例如「小红书那个协同进度怎样」「先别发视频了」「让模型那个先停下」「把图文卡片先发了」「总控现在谁在跑」「机器学习的先别动线上」）。若提到小红书/视频/QMT 等指向视频协同，提到机器学习/双模型/模型上线等指向模型协同，按内容匹配最相关的 runId；有多个相似 runId 时优先选正在运行（executing/reviewing/fixing）的。\n\
         2. route=\"normal\"：\n\
            - 一个全新的独立编程/文件/知识/查询需求（例如「帮我写一个排序函数」「修一下这个报错」「查一下今天汇率」「给项目新增一个 QMT 导出脚本」），即使它和协同项目领域有关，只要是在提新活而不是指挥已有协同，就归 normal。\n\
            - 明确要求「新开一个协同 / 新建一个协同 / 新做一个多 Agent 协同」，归 normal（交给统一入口新建协同流程）。\n\
            - 普通闲聊、打招呼，归 normal。\n\
         3. runId 只能严格照抄下方候选列表中的 runId，绝不编造。\n\n\
         【候选协同列表】\n{c_lines}\n【用户输入的话】\n{input}\n",
        c_lines = c_lines,
        input = clean_block(text, 2000),
    )
}

pub(crate) fn parse_and_sanitize_classify(
    structured: Option<&Value>,
    text: &str,
    allowed_run_ids: &[String],
) -> Result<CollabClassifyDecision, String> {
    let v = parse_loose_object(structured, text).ok_or_else(|| "协同分拣未输出合法 JSON".to_string())?;
    let route_raw = v.get("route").and_then(Value::as_str).unwrap_or("normal").trim();
    let rid_raw = v.get("runId").and_then(Value::as_str).unwrap_or("").trim();
    if route_raw == "steer" && !allowed_run_ids.is_empty() {
        let matched = allowed_run_ids.iter().find(|id| id.as_str() == rid_raw).cloned().or_else(|| {
            if allowed_run_ids.len() == 1 { Some(allowed_run_ids[0].clone()) } else { None }
        });
        if let Some(rid) = matched {
            return Ok(CollabClassifyDecision { route: "steer".into(), run_id: Some(rid) });
        }
    }
    // fail-safe：任何不明确/幻觉 runId 一律回落 normal（交给原统一入口，绝不把无关消息误发给子 Agent）
    Ok(CollabClassifyDecision { route: "normal".into(), run_id: None })
}

/// 右侧统一会话输入框轻量分拣：判断用户的话是否要转给某条已有协同总控（使用 router 档模型，20s 超时；异常安全回落 normal）。
#[tauri::command]
pub async fn collab_classify_input(
    text: String,
    project_root: String,
    candidates: Vec<CollabClassifyCandidate>,
) -> Result<CollabClassifyDecision, String> {
    let clean_input = text.trim();
    if clean_input.is_empty() || clean_input.chars().count() > 4000 {
        return Err("分拣输入为空或过长".to_string());
    }
    let clean_cands: Vec<CollabClassifyCandidate> = candidates
        .into_iter()
        .filter(|c| store::valid_run_id(&c.run_id) && !c.objective.trim().is_empty())
        .take(5)
        .collect();
    if clean_cands.is_empty() {
        return Ok(CollabClassifyDecision { route: "normal".into(), run_id: None });
    }
    let allowed_run_ids: Vec<String> = clean_cands.iter().map(|c| c.run_id.clone()).collect();

    let model_arg = tokio::task::spawn_blocking(|| {
        let f = crate::model_provider::load_models_internal();
        if let Some(p) = resolve_profile_for_role(&f.policy, "router", &f.profiles, None) {
            model_cli_arg(&p)
        } else {
            None
        }
    })
    .await
    .map_err(|e| e.to_string())?;

    let cwd = Path::new(&project_root)
        .canonicalize()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| crate::platform::home_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "/tmp".into()));

    let out = run_headless_assist(HeadlessAssistOpts {
        agent: "claude".to_string(),
        project_path: cwd,
        prompt: build_classify_prompt(clean_input, &clean_cands),
        model: model_arg,
        timeout: Duration::from_secs(20),
        json_schema: Some(classify_schema()),
        output_json: true,
        max_budget_usd: Some(0.2),
    })
    .await;

    match out {
        Ok(o) if !o.is_error => {
            Ok(parse_and_sanitize_classify(o.structured.as_ref(), &o.text, &allowed_run_ids)
                .unwrap_or(CollabClassifyDecision { route: "normal".into(), run_id: None }))
        }
        _ => Ok(CollabClassifyDecision { route: "normal".into(), run_id: None }),
    }
}

#[tauri::command]
pub async fn collab_run_reviewer(
    run_id: String,
    executor_model_id: Option<String>,
    input: ReviewerInput,
) -> Result<CollabReview, String> {
    validate_id_component(&run_id)?;
    if !store::valid_run_id(&run_id) {
        return Err("runId 格式不合法".to_string());
    }
    if input.objective.trim().is_empty() {
        return Err("Reviewer 缺少原始需求原文".to_string());
    }
    let started = Instant::now();
    let project_root_canon = Path::new(&input.project_root).canonicalize().map_err(|e| format!("项目目录无效：{e}"))?;

    let project_id_for_wt = crate::storage::load_projects()
        .ok()
        .and_then(|ps| ps.into_iter().find(|p| Path::new(&p.path) == project_root_canon).map(|p| p.id))
        .unwrap_or_default();
    let known_wts = if project_id_for_wt.is_empty() { Vec::new() } else { known_worktree_paths_for_project(&project_id_for_wt, &project_root_canon) };

    // 收集各 worktree 根目录（白名单校验，去重）
    let mut diff_roots: Vec<PathBuf> = vec![project_root_canon.clone()];
    let mut seen_roots: HashSet<PathBuf> = HashSet::from([project_root_canon.clone()]);
    for wr in input.worktree_roots.iter().take(4) {
        let Ok(canon) = Path::new(wr).canonicalize() else { continue };
        if canon.is_dir() && seen_roots.insert(canon.clone()) && policy::is_allowed_worktree_dir(&canon, &project_root_canon, &known_wts) {
            diff_roots.push(canon);
        }
    }

    let mut diff_text = String::new();
    for r in &diff_roots {
        let label = if r == &project_root_canon { format!("主目录 {}", r.display()) } else { format!("Worktree {}", r.display()) };
        let remaining = 80_000usize.saturating_sub(diff_text.chars().count());
        if remaining < 500 {
            break;
        }
        diff_text.push_str(&collect_git_diff_section(r, input.base_ref.as_deref(), remaining, &label).await);
        diff_text.push('\n');
    }

    // 验证命令（仅 allow_verify=true 且命令非空才运行；直接 exec 不经 shell；cwd 必须在允许根内）
    let mut verify_output: Option<String> = None;
    if input.allow_verify {
        if let Some(vcmd) = input.verify_command.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            match policy::parse_direct_command(vcmd) {
                Ok((prog, args)) => {
                    let v_cwd_raw = input.verify_cwd.as_deref().unwrap_or(&input.project_root);
                    let v_cwd = Path::new(v_cwd_raw).canonicalize().map_err(|e| format!("验证工作目录无效：{e}"))?;
                    if !policy::is_allowed_worktree_dir(&v_cwd, &project_root_canon, &known_wts) {
                        return Err("验证命令工作目录不在项目/已知 worktree 白名单内".to_string());
                    }
                    let (code, out, err, timed_out) = run_capped_process(
                        &prog,
                        &args,
                        &v_cwd,
                        Duration::from_secs(60),
                        120_000,
                        Some(build_verify_whitelist_env()),
                    )
                    .await;
                    let combined = format!("{}\n{}", out, err);
                    let tail = truncate_chars(&crate::telemetry::redact::redact_text(&combined), 12_000).0;
                    verify_output = Some(if timed_out {
                        format!("验证命令超时（60s 已终止进程组）\n{tail}")
                    } else {
                        format!("验证命令 `{vcmd}` 退出码 {:?}\n{tail}", code)
                    });
                }
                Err(e) => {
                    verify_output = Some(format!("验证命令未执行（不符合直接 exec 安全格式）：{e}"));
                }
            }
        }
    }

    // 会话命令与工具错误事实（严格白名单会话路径；不取 final_assistant_text）
    let session_path_clone = input.session_path.clone();
    let session_cwd_clone = input.session_cwd.clone();
    let root_for_sess = project_root_canon.clone();
    let test_evidence = tokio::task::spawn_blocking(move || -> String {
        let Some(sp) = session_path_clone.as_deref().filter(|s| !s.trim().is_empty()) else {
            return "未提供会话文件路径（仅依据 git diff 与计划审查）\n".to_string();
        };
        let root_str = root_for_sess.to_string_lossy().into_owned();
        let cwd_guess = session_cwd_clone.as_deref().unwrap_or(&root_str);
        let canon_res = crate::session::validate_session_path(sp, cwd_guess)
            .or_else(|_| crate::session::validate_session_path(sp, &root_str));
        match canon_res {
            Ok(canon) => match crate::session::extract_task_facts(&canon.to_string_lossy()) {
                Ok(facts) => facts_to_test_evidence(&facts, None),
                Err(e) => format!("会话事实读取失败：{}\n", clean_line(&e, 120)),
            },
            Err(e) => format!("会话路径未通过归属校验，未读取（{}）\n", clean_line(&e, 100)),
        }
    })
    .await
    .unwrap_or_else(|_| "会话事实抽取任务异常\n".to_string());

    let verify_evidence_only = verify_output
        .as_deref()
        .map(|v| format!("用户显式授权运行的验证命令输出：\n{}\n", truncate_chars(v, 12_000).0))
        .unwrap_or_default();
    let full_test_evidence = format!("{test_evidence}\n{verify_evidence_only}");

    let exec_base = executor_model_id.as_deref().map(|s| s.trim().strip_suffix("[1m]").unwrap_or(s.trim()).to_string()).filter(|s| !s.is_empty());
    let review_cfg = tokio::task::spawn_blocking({
        let exec_base = exec_base.clone();
        move || {
            let f = crate::model_provider::load_models_internal();
            if let Some(p) = resolve_profile_for_role(&f.policy, "reviewer", &f.profiles, exec_base.as_deref()) {
                let cli = model_cli_arg(&p);
                let cross = exec_base.as_deref().map(|eb| p.id != eb);
                (cli, Some(p.label), Some(p.id), cross)
            } else {
                let cli = crate::model_provider::cli_arg_for_model_id(&f.policy.tiers.deep, &f.profiles);
                let base = f.policy.tiers.deep.strip_suffix("[1m]").unwrap_or(&f.policy.tiers.deep).to_string();
                let cross = exec_base.as_deref().map(|eb| base.as_str() != eb);
                (cli, Some("deep".to_string()), Some(base), cross)
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    let (model_arg, model_label, model_base_id, cross_applied) = review_cfg;

    crate::telemetry::emit(
        "model.routed",
        None,
        None,
        None,
        "collab",
        json!({ "reason": "job", "role": "reviewer", "modelId": model_base_id, "modelTier": "deep", "jobKind": "collab_reviewer" }),
    );

    let plan_titles: Vec<String> = input.plan_titles.iter().take(20).map(|t| clean_line(t, 160)).filter(|t| !t.is_empty()).collect();
    let criteria: Vec<String> = input.acceptance_criteria.iter().take(12).map(|c| clean_line(c, 250)).filter(|c| !c.is_empty()).collect();
    let prompt = build_reviewer_prompt(&input.objective, &criteria, &plan_titles, &diff_text, &full_test_evidence);

    let out = run_headless_assist(HeadlessAssistOpts {
        agent: "claude".to_string(),
        project_path: std::env::temp_dir().to_string_lossy().into_owned(),
        prompt,
        model: model_arg,
        timeout: Duration::from_secs(HEADLESS_PLAN_REVIEW_TIMEOUT_SECS),
        json_schema: Some(review_schema()),
        output_json: true,
        max_budget_usd: Some(1.5),
    })
    .await?;

    if out.is_error {
        return Err(format!("Reviewer 调用返回错误：{}", truncate_chars(&out.text, 160).0));
    }
    let round_num = input.round.max(1);
    let mut review = parse_review_output(out.structured.as_ref(), &out.text, round_num, started.elapsed().as_millis() as u64)?;
    review.model_label = model_label;
    review.reviewer_model_id = model_base_id;
    review.cross_model_applied = cross_applied;
    review.verify_output = verify_output;
    Ok(review)
}

#[tauri::command]
pub async fn collab_get_session_usage(session_path: String, project_path: String) -> Result<SessionUsage, String> {
    tokio::task::spawn_blocking(move || {
        let canon = crate::session::validate_session_path(&session_path, &project_path)?;
        let m = crate::analytics::parse_session_metrics_cached(&canon);
        Ok(SessionUsage { total_tokens: m.total_tokens, context_tokens: m.context_tokens, duration_secs: m.duration_secs })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 执行器/Worker 实质进展信号：会话 JSONL 文件字节数与修改时间（每次工具调用/结果/消息落盘都会变化）。
/// 不用 PTY 原始字节增量：Claude TUI 的 spinner 动画在模型 API 挂死时仍会高频重绘，属于假活跃。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TaskProgressSignal {
    pub task_id: String,
    pub session_bytes: u64,
    pub session_mtime_ms: i64,
    pub has_session_file: bool,
}

pub(crate) fn progress_signal_for_session(task_id: &str, path: Option<&Path>) -> TaskProgressSignal {
    let meta = path.and_then(|p| fs::metadata(p).ok()).filter(|m| m.is_file());
    let Some(m) = meta else {
        return TaskProgressSignal { task_id: task_id.to_string(), session_bytes: 0, session_mtime_ms: 0, has_session_file: false };
    };
    let mtime_ms = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0);
    TaskProgressSignal {
        task_id: task_id.to_string(),
        session_bytes: m.len(),
        session_mtime_ms: mtime_ms,
        has_session_file: true,
    }
}

/// 看门狗只读采样：后端按 `task_ids` 查 `tasks.json` 定位 `claude_session_path`（不信任前端传任意路径），最多 8 个任务。
#[tauri::command]
pub async fn collab_task_progress_signals(task_ids: Vec<String>) -> Result<Vec<TaskProgressSignal>, String> {
    tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        let projects = crate::storage::load_projects().unwrap_or_default();
        for tid in task_ids.into_iter().take(8) {
            let tid = tid.trim().to_string();
            if tid.is_empty() {
                continue;
            }
            let mut path: Option<PathBuf> = None;
            'find_task: for p in &projects {
                if let Ok(tasks) = crate::storage::load_project_tasks(p.id.clone()) {
                    for t in tasks {
                        if t.id == tid {
                            path = t.claude_session_path.map(PathBuf::from);
                            break 'find_task;
                        }
                    }
                }
            }
            out.push(progress_signal_for_session(&tid, path.as_deref()));
        }
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) fn sanitize_run_for_save(mut run: CollabRunRecord) -> Result<CollabRunRecord, String> {
    if !store::valid_run_id(&run.run_id) {
        return Err("runId 格式不合法".to_string());
    }
    validate_id_component(&run.project_id)?;
    run.limits = policy::sanitize_limits(
        run.limits.max_subtasks,
        run.limits.max_fix_rounds,
        run.limits.max_duration_minutes,
        run.limits.max_total_tokens,
        run.limits.max_estimated_cost_usd,
    );
    run.parallel_workers = policy::resolve_parallel_allowed(run.difficulty, run.parallel_workers);
    Ok(run)
}

#[tauri::command]
pub async fn collab_save_run(run: CollabRunRecord) -> Result<CollabRunRecord, String> {
    tokio::task::spawn_blocking(move || {
        let clean = sanitize_run_for_save(run)?;
        let dir = store::runs_root()?;
        store::save_run_in(&dir, &clean)?;
        Ok(clean)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 供前端或外部查询做同源预算判定（使用与 `policy` 完全一致的口径与追加规则）。
#[tauri::command]
pub async fn collab_check_budget(
    limits: CollabRunLimits,
    window_started_at: i64,
    used_total_tokens: u64,
    for_resume: Option<bool>,
) -> Value {
    let now_ms = chrono::Local::now().timestamp_millis();
    let clean = policy::sanitize_limits(
        limits.max_subtasks,
        limits.max_fix_rounds,
        limits.max_duration_minutes,
        limits.max_total_tokens,
        limits.max_estimated_cost_usd,
    );
    let reason = policy::check_budget_window(&clean, window_started_at, now_ms, used_total_tokens);
    let next_limits = if reason.is_some() && for_resume.unwrap_or(false) {
        policy::extend_limits_for_resume(&clean)
    } else {
        clean.clone()
    };
    json!({
        "paused": reason.is_some(),
        "reason": reason,
        "estimatedCostUsd": policy::estimate_cost_usd(used_total_tokens),
        "limits": next_limits,
    })
}

#[tauri::command]
pub async fn collab_list_runs(limit: Option<u32>) -> Result<Vec<CollabRunRecord>, String> {
    tokio::task::spawn_blocking(move || {
        let dir = store::runs_root()?;
        Ok(store::list_runs_in(&dir, limit.unwrap_or(30) as usize))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    #[test]
    fn progress_signal_reads_session_jsonl_size_and_mtime_safely() {
        let tmp = std::env::temp_dir().join(format!("nezha-prog-sig-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let f = tmp.join("s.jsonl");
        let missing = super::progress_signal_for_session("t1", Some(&f));
        assert!(!missing.has_session_file && missing.session_bytes == 0);

        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(&f, b"{}\n").unwrap();
        let s1 = super::progress_signal_for_session("t1", Some(&f));
        assert!(s1.has_session_file && s1.session_bytes == 3 && s1.session_mtime_ms > 0);

        std::fs::write(&f, b"{}\n{\"a\":1}\n").unwrap();
        let s2 = super::progress_signal_for_session("t1", Some(&f));
        assert!(s2.session_bytes > s1.session_bytes, "JSONL 追加后字节数增长");
        std::fs::remove_dir_all(&tmp).ok();
        assert_eq!(super::HEADLESS_PLAN_REVIEW_TIMEOUT_SECS, 300, "单次防挂死超时放宽为 300s，避免 120s 误杀正常规划");
    }

    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    #[test]
    fn plan_parser_tolerates_strings_objects_and_caps_subtasks_and_injection_cleanup() {
        let v = json!({
            "goal": "重构鉴权中间件",
            "acceptanceCriteria": ["单测全过", "401 行为不变"],
            "steps": [
                { "title": "梳理调用点", "detail": "全局搜索", "filesHint": "src/auth/" },
                "补充边界测试"
            ],
            "suggestedSubtasks": [
                { "title": "子任务1", "prompt": "做模块A" },
                { "title": "子任务2", "prompt": "做模块B" },
                { "title": "子任务3", "prompt": "做模块C" },
                { "title": "子任务4", "prompt": "做模块D" },
                { "title": "超额的子任务5", "prompt": "不应保留" }
            ],
            "risks": ["并发回归"]
        });
        let plan = parse_plan_output(Some(&v), "", 2, Some("Kimi".into())).unwrap();
        assert_eq!(plan.goal, "重构鉴权中间件");
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[1].title, "补充边界测试");
        assert_eq!(plan.suggested_subtasks.len(), 2, "subtasks capped to max_subtasks=2");

        let bad_text = parse_plan_output(None, "不是 json", 4, None);
        assert!(bad_text.is_err());
        let embedded = parse_plan_output(None, "前言 {\"goal\":\"目标\",\"steps\":[]} 后记", 4, None).unwrap();
        assert_eq!(embedded.goal, "目标");
    }

    #[test]
    fn review_parser_hard_gates_pass_and_sanitizes_severities() {
        let r1 = parse_review_output(
            Some(&json!({
                "verdict": "pass", "summary": "看着没问题",
                "findings": [{ "severity": "medium", "issue": "边界未处理" }]
            })),
            "",
            1,
            100,
        )
        .unwrap();
        assert_eq!(r1.verdict, "pass");
        assert!(!r1.effective_pass, "medium finding must force effective_pass=false");

        let r2 = parse_review_output(
            Some(&json!({
                "verdict": "pass", "summary": "ok",
                "findings": [{ "severity": "critical", "issue": "SQL 注入" }, { "severity": "bogus", "issue": "未知级别按 medium", "file": "a.rs" }, { "issue": "" }]
            })),
            "",
            2,
            200,
        )
        .unwrap();
        assert_eq!(r2.findings.len(), 2);
        assert_eq!(r2.findings[0].severity, "high", "critical mapped to high");
        assert_eq!(r2.findings[1].severity, "medium", "invalid severity conservatively medium");
        assert!(!r2.effective_pass);

        let r3 = parse_review_output(Some(&json!({ "verdict": "pass", "summary": "通过", "findings": [] })), "", 3, 50).unwrap();
        assert!(r3.effective_pass);
    }

    #[test]
    fn reviewer_never_receives_executor_chain_of_thought_or_final_summary() {
        let facts = crate::session::TaskFacts {
            tool_calls: vec![crate::session::ToolCallFact {
                id: "t1".into(),
                name: "Bash".into(),
                target: "cargo test".into(),
                is_error: true,
                error_excerpt: "test result: FAILED. 1 failed".into(),
            }],
            user_messages: vec!["USER_MSG_SENTINEL_DO_NOT_SEND".into()],
            user_turn_count: 1,
            commands: vec!["cargo test --lib".into()],
            error_excerpts: vec![],
            error_count: 1,
            final_assistant_text: "COT_SECRET_SENTINEL 我已经修好了请相信我的自述".into(),
            had_file_writes: true,
            models: vec![],
            first_event_ts_ms: 0,
            last_event_ts_ms: 0,
            turn_count: 1,
        };
        let evidence = facts_to_test_evidence(&facts, Some("用户授权验证：exit 0"));
        assert!(evidence.contains("cargo test --lib"));
        assert!(evidence.contains("FAILED. 1 failed"));
        assert!(evidence.contains("用户授权验证"));
        assert!(!evidence.contains("COT_SECRET_SENTINEL"), "final_assistant_text must NEVER enter reviewer evidence");
        assert!(!evidence.contains("USER_MSG_SENTINEL_DO_NOT_SEND"), "session user messages must NOT be forwarded");

        let prompt = build_reviewer_prompt(
            "原始需求：修复登录 bug",
            &["登录成功返回 token".to_string()],
            &["定位 session 校验".to_string()],
            "diff --git a/src/auth.rs b/src/auth.rs",
            &evidence,
        );
        assert!(prompt.contains("原始需求：修复登录 bug"));
        assert!(prompt.contains("登录成功返回 token"));
        assert!(prompt.contains("diff --git"));
        assert!(!prompt.contains("COT_SECRET_SENTINEL"));
        assert!(!prompt.contains("USER_MSG_SENTINEL_DO_NOT_SEND"));
    }

    #[test]
    fn sanitize_run_for_save_enforces_parallel_system_rule_and_limits() {
        let mut r = CollabRunRecord {
            run_id: "run_ok".into(),
            project_id: "p1".into(),
            objective: "o".into(),
            original_prompt: "o".into(),
            difficulty: Some(4),
            stage: "planning".into(),
            status_note: String::new(),
            limits: CollabRunLimits { max_subtasks: 99, max_fix_rounds: 10, max_duration_minutes: 1, max_total_tokens: 10, max_estimated_cost_usd: 99.0 },
            parallel_workers: true,
            verify_command: None,
            allow_verify: false,
            permission_mode: "full_access".into(),
            model_id: None,
            plan: None,
            executor_task_id: None,
            worker_task_ids: vec![],
            fix_rounds_completed: 0,
            reviews: vec![],
            started_at: 1,
            updated_at: 1,
            stage_started_at: 1,
            executor_started_at: 1,
            budget_window_started_at: 1,
            budget_pause_reason: None,
            paused_from_stage: None,
            error: None,
            used_total_tokens: 0,
            steer_epoch: 0,
            steer_messages: vec![],
            pending_steers: vec![],
        };
        let clean = sanitize_run_for_save(r.clone()).unwrap();
        assert!(clean.parallel_workers, "difficulty 4 parallel_workers allowed by system rule on save");
        assert_eq!(clean.limits.max_subtasks, 4);
        assert_eq!(clean.limits.max_fix_rounds, 10);

        r.difficulty = Some(2);
        assert!(!sanitize_run_for_save(r.clone()).unwrap().parallel_workers, "difficulty <=2 parallel off");
        r.difficulty = Some(5);
        assert!(sanitize_run_for_save(r).unwrap().parallel_workers);
    }

    #[tokio::test]
    async fn collect_git_diff_includes_tracked_changes_and_untracked_files_with_redaction() {
        let tmp = temp_dir("collab-git-diff");
        let repo = tmp.path.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git_init = std::process::Command::new("git").args(["init", "-q"]).current_dir(&repo).output().unwrap();
        assert!(git_init.status.success());
        let _ = std::process::Command::new("git").args(["config", "user.email", "t@example.com"]).current_dir(&repo).output();
        let _ = std::process::Command::new("git").args(["config", "user.name", "Test"]).current_dir(&repo).output();
        fs::write(repo.join("app.ts"), "export const value = 1;\n").unwrap();
        let _ = std::process::Command::new("git").args(["add", "app.ts"]).current_dir(&repo).output();
        let commit = std::process::Command::new("git").args(["commit", "-q", "-m", "init"]).current_dir(&repo).output().unwrap();
        assert!(commit.status.success());

        fs::write(repo.join("app.ts"), "export const value = 2;\n").unwrap();
        fs::write(repo.join("new_helper.ts"), "export function helper() { return 42; }\n").unwrap();
        fs::write(repo.join(".secret-key.txt"), "sk-abcdefghijklmnop123456\n").unwrap();

        let section = collect_git_diff_section(&repo, None, 80_000, "test").await;
        assert!(section.contains("value = 2"), "tracked diff included: {section}");
        assert!(section.contains("new_helper.ts") && section.contains("return 42"), "untracked text content included");
        assert!(!section.contains("sk-abcdefghijklmnop123456"), "api key in untracked file redacted");

        // 模拟 worker 在分支上 commit 了新改动：基于 base_ref merge-base 的 diff 必须仍能看见 committed 改动
        let commit2 = std::process::Command::new("git")
            .args(["commit", "-q", "-am", "second"])
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap();
        assert!(commit2.status.success());
        assert!(!git_output_bounded(&repo, &["diff", "HEAD"], 4000).await.contains("value = 2"), "HEAD diff is empty after commit");
        let with_base = collect_git_diff_section(&repo, Some("main"), 80_000, "branch").await;
        // 默认分支可能是 master 或 main：merge-base 对不存在的分支名失败会回退 HEAD，因此再用当前分支名验证
        let head_branch = git_output_bounded(&repo, &["rev-parse", "--abbrev-ref", "HEAD"], 256).await.trim().to_string();
        let first_sha = git_output_bounded(&repo, &["rev-parse", "HEAD~1"], 256).await.trim().to_string();
        assert_eq!(first_sha.len(), 40);
        let with_base2 = collect_git_diff_section(&repo, Some(&first_sha), 80_000, "branch").await;
        assert!(with_base2.contains("value = 2"), "merge-base/base sha diff includes committed changes");
        let _ = with_base;
        assert!(is_safe_git_ref(&head_branch));
        assert!(!is_safe_git_ref("--output=/tmp/evil"));
        assert!(!is_safe_git_ref("../evil"));
    }

    #[tokio::test]
    async fn capped_process_timeout_kills_process_group_fast() {
        let tmp = temp_dir("collab-timeout");
        let started = Instant::now();
        let (code, _out, err, timed_out) = run_capped_process(
            "/bin/sh",
            &["-c".to_string(), "sleep 30".to_string()],
            &tmp.path,
            Duration::from_millis(700),
            4096,
            None,
        )
        .await;
        assert!(timed_out, "expected timeout flag, got code={code:?} err={err}");
        assert!(code.is_none());
        assert!(started.elapsed() < Duration::from_secs(5), "killed promptly instead of waiting 30s");
    }

    #[test]
    fn planner_prompt_embeds_project_context_brief() {
        let tmp = temp_dir("planner-ctx");
        fs::write(tmp.path.join("package.json"), r#"{"name":"demo-pkg","scripts":{"build":"vite build","test":"vitest"}}"#).unwrap();
        fs::write(tmp.path.join("README.md"), "# Demo 项目说明").unwrap();
        fs::create_dir_all(tmp.path.join("src")).unwrap();
        let brief = collect_project_context_brief_sync(&tmp.path);
        assert!(brief.contains("demo-pkg") && brief.contains("build, ") || brief.contains("test"));
        let prompt = build_planner_prompt_with_context("优化构建速度", 4, &brief);
        assert!(prompt.contains("demo-pkg"));
        assert!(prompt.contains("当前不开放文件工具"));
        assert!(prompt.contains("优化构建速度"));
    }

    #[tokio::test]
    #[ignore = "live LLM planner + cross-model reviewer smoke using isolated temp dirs"]
    async fn live_collab_planner_and_reviewer_smoke() {
        let tmp = temp_dir("live-collab-smoke");
        let proj = tmp.path.join("proj");
        fs::create_dir_all(&proj).unwrap();
        fs::write(proj.join("package.json"), r#"{"name":"demo-collab","scripts":{"test":"node test.js"}}"#).unwrap();
        let _ = std::process::Command::new("git").args(["init", "-q"]).current_dir(&proj).output();
        fs::write(proj.join("calc.js"), "function add(a, b) { return a + b; }\nmodule.exports = { add };\n").unwrap();
        let _ = std::process::Command::new("git").args(["add", "calc.js"]).current_dir(&proj).output();
        let _ = std::process::Command::new("git").args(["-c", "user.name=T", "-c", "user.email=t@t", "commit", "-q", "-m", "init"]).current_dir(&proj).output();

        let t0 = std::time::Instant::now();
        let plan = collab_run_planner(
            "run_live_smoke01".into(),
            "给 calc.js 的 add 函数增加对非数字参数的校验（抛 TypeError），并补充 node assert 自测脚本".into(),
            proj.to_string_lossy().into_owned(),
            3,
        )
        .await
        .expect("planner live call succeeds");
        println!("LIVE planner ok in {:?}: goal={} steps={} criteria={}", t0.elapsed(), plan.goal, plan.steps.len(), plan.acceptance_criteria.len());
        assert!(!plan.goal.is_empty());
        assert!(!plan.acceptance_criteria.is_empty());

        // 模拟 Executor 改了一行代码但未处理非数字校验 → Reviewer 应能看出或未审 G1，此处验证真实返回结构与 effectivePass 一致性
        fs::write(proj.join("calc.js"), "function add(a, b) { return Number(a) + Number(b); }\nmodule.exports = { add };\n").unwrap();
        let f = crate::model_provider::load_models_internal();
        let exec_model = f.policy.tiers.fast.clone();
        let t1 = std::time::Instant::now();
        let review = collab_run_reviewer(
            "run_live_smoke01".into(),
            Some(exec_model.clone()),
            ReviewerInput {
                objective: "给 calc.js 的 add 函数增加对非数字参数的校验（非数字必须抛 TypeError，不能隐式 Number() 转换）".into(),
                acceptance_criteria: vec!["非数字参数抛出 TypeError".into(), "正常数字相加正确".into()],
                plan_titles: plan.steps.iter().map(|s| s.title.clone()).collect(),
                project_root: proj.to_string_lossy().into_owned(),
                worktree_roots: vec![],
                session_path: None,
                session_cwd: None,
                verify_command: Some("node -e process.exit(0)".into()),
                allow_verify: true,
                verify_cwd: Some(proj.to_string_lossy().into_owned()),
                base_ref: None,
                round: 1,
            },
        )
        .await
        .expect("reviewer live call succeeds");
        println!(
            "LIVE reviewer ok in {:?}: verdict={} effectivePass={} findings={} model={:?} revId={:?} cross={:?} verify={:?}",
            t1.elapsed(), review.verdict, review.effective_pass, review.findings.len(),
            review.model_label, review.reviewer_model_id, review.cross_model_applied,
            review.verify_output.as_ref().map(|s| truncate_chars(s, 80).0),
        );
        assert!(matches!(review.verdict.as_str(), "pass" | "changes_requested"));
        assert_eq!(review.effective_pass, compute_effective_pass_public_check(&review));
    }

    fn compute_effective_pass_public_check(review: &CollabReview) -> bool {
        policy::compute_effective_pass(&review.verdict, &review.findings)
    }
}

#[cfg(test)]
mod steer_tests {
    use super::*;

    #[test]
    fn steer_parser_filters_hallucinated_ids_expands_all_and_defaults_checkpoint() {
        let allowed = vec!["t1".to_string(), "t2".to_string()];
        let raw = json!({
            "replyToUser": "收到，已安排图文优先，发布先收尾待命。",
            "actions": [
                { "targetTaskId": "hallucinated-id", "instruction": "不应写入", "urgency": "now" },
                { "targetTaskId": "t1", "instruction": "优先打磨图文卡片排版", "urgency": "checkpoint" },
                { "targetTaskId": "t1", "instruction": "注意移动端宽度适配", "urgency": "now" },
                { "targetTaskId": "t2", "instruction": "完成最小收尾后停下待命", "urgency": "unexpected-value" }
            ]
        });
        let d = parse_and_sanitize_steer(Some(&raw), "", &allowed).unwrap();
        assert_eq!(d.actions.len(), 2, "幻觉 taskId 被剔除且同目标合并为 1 条");
        assert_eq!(d.actions[0].target_task_id, "t1");
        assert!(d.actions[0].instruction.contains("优先打磨") && d.actions[0].instruction.contains("移动端宽度"));
        assert_eq!(d.actions[0].urgency, "now", "任一 now 合并后保持急话");
        assert_eq!(d.actions[1].urgency, "checkpoint", "未知 urgency 收敛为温和 checkpoint");

        // "all" 展开到全部白名单
        let raw_all = json!({
            "replyToUser": "全部同步",
            "actions": [{ "targetTaskId": "all", "instruction": "统一检查类型错误", "urgency": "checkpoint" }]
        });
        let d_all = parse_and_sanitize_steer(Some(&raw_all), "", &allowed).unwrap();
        assert_eq!(d_all.actions.len(), 2);
        assert_eq!(d_all.actions[0].target_task_id, "t1");
        assert_eq!(d_all.actions[1].target_task_id, "t2");
    }

    #[test]
    fn steer_parser_supports_pure_qa_empty_actions_and_strips_control_chars() {
        let raw = json!({
            "replyToUser": "目前截图采集在跑第 2 张，\u{0000}排版已写好一半。",
            "actions": []
        });
        let d = parse_and_sanitize_steer(Some(&raw), &serde_json::to_string(&raw).unwrap(), &["t1".into()]).unwrap();
        assert!(d.actions.is_empty());
        assert!(!d.reply_to_user.contains('\u{0}'));
        assert!(d.reply_to_user.contains("截图采集"));
        // 空回复给兜底文案
        let empty = json!({ "replyToUser": "  ", "actions": [] });
        let d2 = parse_and_sanitize_steer(Some(&empty), "", &[]).unwrap();
        assert!(!d2.reply_to_user.is_empty());
    }

    #[test]
    fn classify_parser_enforces_run_whitelist_and_fails_safe_to_normal() {
        let allowed = vec!["run_video".to_string(), "run_ml".to_string()];
        let ok = parse_and_sanitize_classify(None, "好的\n```json\n{\"route\":\"steer\",\"runId\":\"run_video\"}\n```", &allowed).unwrap();
        assert_eq!(ok, CollabClassifyDecision { route: "steer".into(), run_id: Some("run_video".into()) });

        // 幻觉 runId 在多候选时绝不盲选，回落 normal
        let bad_id = json!({ "route": "steer", "runId": "run_fake" });
        let d_bad = parse_and_sanitize_classify(Some(&bad_id), "", &allowed).unwrap();
        assert_eq!(d_bad.route, "normal");
        assert_eq!(d_bad.run_id, None);

        // 幻觉 runId 但只有一个候选时安全落到唯一候选
        let d_single = parse_and_sanitize_classify(Some(&bad_id), "", &["run_only".into()]).unwrap();
        assert_eq!(d_single.route, "steer");
        assert_eq!(d_single.run_id.as_deref(), Some("run_only"));

        // 显式 normal 原样返回 normal
        let normal = json!({ "route": "normal", "runId": "run_video" });
        let d_norm = parse_and_sanitize_classify(Some(&normal), "", &allowed).unwrap();
        assert_eq!(d_norm.route, "normal");
        assert_eq!(d_norm.run_id, None);
    }
}
