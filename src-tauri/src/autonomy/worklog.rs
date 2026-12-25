//! Worklog 增量生成（`~/.nezha/autonomy/worklog/`）：
//! - 触发：`finalize_task_exit`（done/failed 非 cancelled）、`Stop` 后空闲防抖（默认 600s，新事件取消）、手动「立即生成」；
//! - **在途去重 + 游标 dirty 判定**：`worklog-state/<taskId>.json` 记录上次生成的 turn/文件变更/错误/时间游标，
//!   无变化且非手动/force 直接跳过不调模型；极简任务只写确定性一行记录不调模型；
//! - **fail-open**：模型超时/解析失败退回确定性草稿照样落盘；历史快照 `worklog/history/<taskId>/v<n>.md` + `index.jsonl` 按 taskId upsert。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::Local;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent_assist::{run_headless_assist, HeadlessAssistOpts};
use crate::session::TaskFacts;
use crate::storage::{load_project_tasks, load_projects, Task};

use super::error_sig::{error_signature, record_errors_for_version_in, ErrorObservation};
use super::jobs::{enqueue_job, register_job_handler};
use super::store::{
    autonomy_root, ensure_private_dir, read_json_from, truncate_chars, validate_id_component,
    write_json_atomic, write_text_atomic,
};

const PROMPT_TEMPLATE: &str = include_str!("prompts/worklog.md");
const WRITE_TOOL_NAMES: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorklogState {
    pub last_event_ts: i64,
    pub last_user_turn_count: usize,
    pub last_file_change_count: usize,
    #[serde(default)]
    pub last_error_count: usize,
    pub version: u32,
    pub dirty: bool,
    #[serde(default)]
    pub counted_fingerprints: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileChangeItem {
    pub path: String,
    pub change: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommandItem {
    pub cmd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ErrorItem {
    pub signature: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorklogIndexRow {
    pub task_id: String,
    pub project_id: String,
    pub title: String,
    pub status: String,
    pub version: u32,
    pub started_at: i64,
    pub ended_at: i64,
    pub updated_at: i64,
    pub file_count: usize,
    pub error_count: usize,
    pub open_items_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub model_used: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct WorklogContent {
    pub title: String,
    pub goal: String,
    pub summary: String,
    pub status: String,
    pub files_changed: Vec<FileChangeItem>,
    pub commands: Vec<CommandItem>,
    pub errors: Vec<ErrorItem>,
    pub user_corrections: Vec<String>,
    pub decisions: Vec<String>,
    pub open_items: Vec<String>,
    pub model: Option<String>,
    pub version: u32,
}

/// 极简判定（§5.2）：用户轮次 ≤1、assistant 轮次 <2、无文件写入、无错误 → 不调模型。
pub(crate) fn is_minimal_task(f: &TaskFacts) -> bool {
    f.user_turn_count <= 1 && f.turn_count < 2 && !f.had_file_writes && f.error_count == 0
}

/// 游标判 dirty：只有相对上次已生成版本有新变化才调模型（手动 force 恒 dirty）。
pub(crate) fn is_dirty_since(
    prev: Option<&WorklogState>,
    user_turns: usize,
    file_changes: usize,
    error_count: usize,
    last_event_ts: i64,
    force: bool,
) -> bool {
    if force {
        return true;
    }
    let Some(p) = prev else { return true };
    if p.version == 0 || p.dirty {
        return true;
    }
    user_turns != p.last_user_turn_count
        || file_changes != p.last_file_change_count
        || error_count != p.last_error_count
        || last_event_ts > p.last_event_ts
}

/// 解析 `git status --porcelain` 行为 `(changeKind, path)` 列表（纯函数）。
pub(crate) fn parse_git_porcelain(raw: &str) -> Vec<FileChangeItem> {
    let mut out = Vec::new();
    for line in raw.lines() {
        if line.len() < 4 {
            continue;
        }
        let x = line.as_bytes()[0] as char;
        let y = line.as_bytes()[1] as char;
        let mut rest = line[3..].trim().to_string();
        let mut change = match (x, y) {
            ('R', _) | (_, 'R') => "renamed",
            ('A', _) | (_, 'A') | ('?', '?') => "added",
            ('D', _) | (_, 'D') => "deleted",
            _ => "modified",
        };
        if let Some((_, new_p)) = rest.split_once(" -> ") {
            rest = new_p.to_string();
            if change != "renamed" {
                change = "modified";
            }
        }
        let cleaned = rest.trim_matches('"').trim().to_string();
        if !cleaned.is_empty() {
            out.push(FileChangeItem { path: cleaned, change: change.to_string() });
        }
    }
    out
}

pub(crate) fn collect_file_changes(facts: &TaskFacts, porcelain: &[FileChangeItem]) -> Vec<FileChangeItem> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for tc in &facts.tool_calls {
        if WRITE_TOOL_NAMES.iter().any(|w| tc.name.eq_ignore_ascii_case(w)) && !tc.target.trim().is_empty() {
            let p = tc.target.trim().to_string();
            map.entry(p).or_insert_with(|| "modified".to_string());
        }
    }
    for pc in porcelain {
        map.insert(pc.path.clone(), pc.change.clone());
    }
    map.into_iter()
        .take(40)
        .map(|(path, change)| FileChangeItem { path, change })
        .collect()
}

/// 构造确定性基础草稿 + 与 `errors` 下标对齐的 `ErrorObservation` 列表。
pub(crate) fn build_draft(
    task: &Task,
    facts: &TaskFacts,
    porcelain: &[FileChangeItem],
    prev_version: u32,
) -> (WorklogContent, Vec<ErrorObservation>) {
    let clean_prompt = crate::telemetry::redact::redact_text(task.prompt.trim());
    let goal = truncate_chars(&clean_prompt, 240).0;
    let title_src = task
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| truncate_chars(&clean_prompt, 40).0);
    let title = if title_src.is_empty() { "未命名任务".into() } else { truncate_chars(&crate::telemetry::redact::redact_text(&title_src), 80).0 };
    let fallback_summary = {
        let tail = truncate_chars(facts.final_assistant_text.trim(), 500).0;
        if tail.is_empty() {
            format!("用户围绕「{}」开展工作，共 {} 次真实输入、{} 轮助手回复、{} 次工具调用。", goal, facts.user_turn_count, facts.turn_count, facts.tool_calls.len())
        } else {
            truncate_chars(&crate::telemetry::redact::redact_text(&tail), 600).0
        }
    };
    let commands: Vec<CommandItem> = facts
        .commands
        .iter()
        .take(20)
        .map(|c| CommandItem {
            cmd: truncate_chars(&crate::telemetry::redact::redact_text(c.trim()), 180).0,
            exit_code: None,
        })
        .collect();

    // 从 facts 收集去重错误（按错误指纹去重，取前 15 个）
    let mut seen_sigs = Vec::new();
    let mut errors = Vec::new();
    let mut obs = Vec::new();
    for ex in &facts.error_excerpts {
        let sig_and_pat = error_signature(ex, None, None);
        if seen_sigs.contains(&sig_and_pat.0) {
            continue;
        }
        seen_sigs.push(sig_and_pat.0.clone());
        let msg = truncate_chars(&crate::telemetry::redact::redact_text(ex), 200).0;
        errors.push(ErrorItem { signature: sig_and_pat.0, message: msg, root_cause: None, fix: None });
        obs.push(ErrorObservation { raw: ex.clone(), root_cause: None, fix: None });
        if errors.len() >= 15 {
            break;
        }
    }

    let status = match task.status.as_str() {
        "failed" => "failed",
        "cancelled" => "cancelled",
        _ => "done",
    }
    .to_string();
    let model = facts.models.last().cloned().or_else(|| task.model_id.clone());

    (
        WorklogContent {
            title,
            goal,
            summary: fallback_summary,
            status,
            files_changed: collect_file_changes(facts, porcelain),
            commands,
            errors,
            user_corrections: Vec::new(),
            decisions: Vec::new(),
            open_items: Vec::new(),
            model,
            version: prev_version.max(0) + 1,
        },
        obs,
    )
}

pub(crate) fn worklog_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "title": { "type": "string" },
            "goal": { "type": "string" },
            "summary": { "type": "string" },
            "decisions": { "type": "array", "maxItems": 6, "items": { "type": "string" } },
            "openItems": { "type": "array", "maxItems": 6, "items": { "type": "string" } },
            "userCorrections": { "type": "array", "maxItems": 6, "items": { "type": "string" } },
            "errorFixes": {
                "type": "array",
                "maxItems": 15,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["errorIndex"],
                    "properties": {
                        "errorIndex": { "type": "integer", "minimum": 0 },
                        "rootCause": { "type": "string" },
                        "fix": { "type": "string" }
                    }
                }
            },
            "ruleCandidates": {
                "type": "array",
                "maxItems": 5,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["statement", "kind", "triggers", "rationale", "risk"],
                    "properties": {
                        "title": { "type": "string" },
                        "statement": { "type": "string" },
                        "kind": { "type": "string", "enum": ["preference", "pitfall", "fact", "decision", "process", "safety"] },
                        "triggers": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 4,
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["kind", "value"],
                                "properties": {
                                    "kind": { "type": "string", "enum": ["keyword", "path", "command", "error_signature"] },
                                    "value": { "type": "string" }
                                }
                            }
                        },
                        "rationale": { "type": "string" },
                        "risk": { "type": "string", "enum": ["low", "medium", "high"] },
                        "conflictsWith": { "type": "array", "items": { "type": "string" } }
                    }
                }
            }
        },
        "required": ["summary"]
    })
}

pub(crate) fn build_worklog_prompt(
    task: &Task,
    facts: &TaskFacts,
    porcelain: &[FileChangeItem],
    diff_stat: &str,
    prev: Option<&WorklogContent>,
    error_count_for_prompt: usize,
) -> String {
    let mut p = String::with_capacity(16_000);
    p.push_str(PROMPT_TEMPLATE);
    p.push_str("\n\n【任务元数据】\n");
    p.push_str(&format!(
        "- 标题：{}\n- 当前状态：{}\n- 初始 prompt：{}\n",
        truncate_chars(&crate::telemetry::redact::redact_text(&task.title_or_prompt()), 80).0,
        task.status,
        truncate_chars(&crate::telemetry::redact::redact_text(&task.prompt), 1200).0,
    ));
    p.push_str("\n【错误列表（errorFixes 只能用这里的 errorIndex）】\n");
    for i in 0..error_count_for_prompt {
        if let Some(ex) = facts.error_excerpts.get(i) {
            p.push_str(&format!("- errorIndex={}: {}\n", i, truncate_chars(&crate::telemetry::redact::redact_text(ex), 180).0));
        }
    }
    if error_count_for_prompt == 0 {
        p.push_str("（本次无错误）\n");
    }

    let recent_users: Vec<String> = facts
        .user_messages
        .iter()
        .rev()
        .take(8)
        .rev()
        .map(|s| truncate_chars(&crate::telemetry::redact::redact_text(s), 300).0)
        .collect();
    let fact_json = json!({
        "userTurnCount": facts.user_turn_count,
        "turnCount": facts.turn_count,
        "hadFileWrites": facts.had_file_writes,
        "errorCount": facts.error_count,
        "recentUserMessages": recent_users,
        "finalAssistantText": truncate_chars(&crate::telemetry::redact::redact_text(&facts.final_assistant_text), 1800).0,
        "commands": facts.commands.iter().take(20).map(|c| truncate_chars(&crate::telemetry::redact::redact_text(c), 160).0).collect::<Vec<_>>(),
    });
    p.push_str("\n【会话事实 JSON】\n");
    p.push_str(&truncate_chars(&fact_json.to_string(), 8_000).0);

    p.push_str("\n【文件变更】\n");
    for pc in porcelain.iter().take(40) {
        p.push_str(&format!("- [{}] {}\n", pc.change, pc.path));
    }
    if !diff_stat.trim().is_empty() {
        p.push_str("\n【git diff --stat】\n");
        p.push_str(&truncate_chars(diff_stat, 2000).0);
        p.push('\n');
    }

    if let Some(prev) = prev {
        p.push_str("\n【上一版 worklog（增量更新：保留仍成立的结论，把新进展合并进去输出完整新版）】\n");
        p.push_str(&truncate_chars(&prev.summary, 1000).0);
        p.push('\n');
        for d in prev.decisions.iter().take(5) {
            p.push_str(&format!("- 决策：{d}\n"));
        }
        for o in prev.open_items.iter().take(5) {
            p.push_str(&format!("- 待办：{o}\n"));
        }
    }
    truncate_chars(&p, 24_000).0
}

trait TaskTitleExt {
    fn title_or_prompt(&self) -> String;
}
impl TaskTitleExt for Task {
    fn title_or_prompt(&self) -> String {
        self.name.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| self.prompt.clone())
    }
}

fn extract_json_from_text(text: &str, tag: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(text.trim()) {
        if v.is_object() {
            return Some(v);
        }
    }
    let open_tag = format!("<{tag}>");
    let close_tag = format!("</{tag}>");
    if let (Some(end_pos), Some(start_pos)) = (text.rfind(&close_tag), text.find(&open_tag)) {
        if end_pos > start_pos {
            let inner = text[start_pos + open_tag.len()..end_pos].trim();
            if let Ok(v) = serde_json::from_str::<Value>(inner) {
                if v.is_object() {
                    return Some(v);
                }
            }
        }
    }
    // 退化：剥掉 Markdown 代码围栏后找首个 '{' 到末个 '}'
    if let (Some(st), Some(en)) = (text.find('{'), text.rfind('}')) {
        if en > st {
            if let Ok(v) = serde_json::from_str::<Value>(&text[st..=en]) {
                if v.is_object() {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn clean_str_list(val: Option<&Value>, max_items: usize, max_chars: usize) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(max_items)
                .map(|s| truncate_chars(&crate::telemetry::redact::redact_text(s), max_chars).0)
                .collect()
        })
        .unwrap_or_default()
}

/// 把 LLM 结构化 JSON 合并到确定性草稿上（绝不改 taskId/files/commands/签名）；返回是否有有效内容被采用。
/// `obs` 与 `draft.errors` 下标一一对应；`rule_candidates` 输出预筛后的候选（Step 7 再过完整校验/去重/生效策略）。
pub(crate) fn apply_llm_output(
    structured: Option<&Value>,
    text: &str,
    draft: &mut WorklogContent,
    obs: &mut [ErrorObservation],
    rule_candidates: &mut Vec<Value>,
) -> bool {
    let root = structured
        .filter(|v| v.is_object())
        .cloned()
        .or_else(|| extract_json_from_text(text, "WORKLOG"));
    let Some(root) = root else { return false };
    let obj = root.get("worklog").filter(|v| v.is_object()).unwrap_or(&root);

    let summary = obj.get("summary").and_then(Value::as_str).map(str::trim).unwrap_or("");
    let mut used = false;
    if !summary.is_empty() {
        draft.summary = truncate_chars(&crate::telemetry::redact::redact_text(summary), 1200).0;
        used = true;
    }
    if let Some(t) = obj.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        draft.title = truncate_chars(&crate::telemetry::redact::redact_text(t), 80).0;
    }
    if let Some(g) = obj.get("goal").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        draft.goal = truncate_chars(&crate::telemetry::redact::redact_text(g), 240).0;
    }
    let decisions = clean_str_list(obj.get("decisions"), 6, 160);
    if !decisions.is_empty() {
        draft.decisions = decisions;
    }
    let open_items = clean_str_list(obj.get("openItems"), 6, 160);
    if !open_items.is_empty() {
        draft.open_items = open_items;
    }
    let corrections = clean_str_list(obj.get("userCorrections"), 6, 200);
    if !corrections.is_empty() {
        draft.user_corrections = corrections;
    }

    if let Some(fixes) = obj.get("errorFixes").and_then(Value::as_array) {
        for f in fixes {
            let Some(idx) = f.get("errorIndex").and_then(Value::as_u64).map(|n| n as usize) else { continue };
            if idx >= obs.len() || idx >= draft.errors.len() {
                continue;
            }
            let rc = f.get("rootCause").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(|s| truncate_chars(&crate::telemetry::redact::redact_text(s), 200).0);
            let fx = f.get("fix").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(|s| truncate_chars(&crate::telemetry::redact::redact_text(s), 200).0);
            if rc.is_some() || fx.is_some() {
                used = true;
            }
            if let Some(r) = rc {
                obs[idx].root_cause = Some(r.clone());
                draft.errors[idx].root_cause = Some(r);
            }
            if let Some(x) = fx {
                obs[idx].fix = Some(x.clone());
                draft.errors[idx].fix = Some(x);
            }
        }
    }

    if let Some(cands) = obj.get("ruleCandidates").and_then(Value::as_array) {
        for c in cands.iter().take(5) {
            let statement = c.get("statement").and_then(Value::as_str).map(str::trim).unwrap_or("");
            let rationale = c.get("rationale").and_then(Value::as_str).map(str::trim).unwrap_or("");
            let triggers_ok = c
                .get("triggers")
                .and_then(Value::as_array)
                .map(|t| {
                    !t.is_empty()
                        && t.iter().all(|item| {
                            item.get("value").and_then(Value::as_str).map(str::trim).unwrap_or("").chars().count() > 0
                        })
                })
                .unwrap_or(false);
            if !statement.is_empty() && statement.chars().count() <= 200 && !rationale.is_empty() && triggers_ok {
                rule_candidates.push(c.clone());
            }
        }
    }
    used
}

pub(crate) fn render_worklog_markdown(
    entry: &WorklogContent,
    task: &Task,
    model_used: bool,
    injected_rule_ids: &[String],
) -> String {
    let mut s = String::with_capacity(2400);
    s.push_str("---\n");
    s.push_str(&format!("taskId: {}\nprojectId: {}\n", task.id, task.project_id));
    if let Some(sid) = &task.claude_session_id {
        s.push_str(&format!("sessionId: {sid}\n"));
    }
    s.push_str(&format!(
        "status: {}\nversion: {}\nmodelUsed: {}\nmodel: {}\nupdatedAt: {}\n---\n\n",
        entry.status,
        entry.version,
        model_used,
        entry.model.as_deref().unwrap_or("-"),
        Local::now().to_rfc3339()
    ));
    s.push_str(&format!("# {}\n\n", entry.title));
    s.push_str(&format!("## 目标\n\n{}\n\n", entry.goal));
    s.push_str(&format!("## 总结\n\n{}\n\n", entry.summary));
    if !entry.files_changed.is_empty() {
        s.push_str("## 变更文件\n\n");
        for f in &entry.files_changed {
            s.push_str(&format!("- `{}`（{}）\n", f.path, f.change));
        }
        s.push('\n');
    }
    if !entry.commands.is_empty() {
        s.push_str("## 执行命令\n\n");
        for c in entry.commands.iter().take(20) {
            s.push_str(&format!("- `{}`\n", c.cmd.replace('`', "'")));
        }
        s.push('\n');
    }
    if !entry.errors.is_empty() {
        s.push_str("## 错误与修复\n\n");
        for e in &entry.errors {
            s.push_str(&format!("- `{}` {}", e.signature, e.message));
            if let Some(rc) = &e.root_cause {
                s.push_str(&format!("（原因：{rc}）"));
            }
            if let Some(fx) = &e.fix {
                s.push_str(&format!(" → 修复：{fx}"));
            }
            s.push('\n');
        }
        s.push('\n');
    }
    if !entry.user_corrections.is_empty() {
        s.push_str("## 用户纠正\n\n");
        for c in &entry.user_corrections {
            s.push_str(&format!("- {c}\n"));
        }
        s.push('\n');
    }
    if !entry.decisions.is_empty() {
        s.push_str("## 关键决策\n\n");
        for d in &entry.decisions {
            s.push_str(&format!("- {d}\n"));
        }
        s.push('\n');
    }
    if !entry.open_items.is_empty() {
        s.push_str("## 待办事项\n\n");
        for o in &entry.open_items {
            s.push_str(&format!("- {o}\n"));
        }
        s.push('\n');
    }
    if !injected_rule_ids.is_empty() {
        s.push_str(&format!("## 本次会话注入过的规则\n\n{}\n", injected_rule_ids.join(", ")));
    }
    s
}

pub(crate) fn upsert_index_rows(list: &[WorklogIndexRow], row: WorklogIndexRow) -> Vec<WorklogIndexRow> {
    let mut out: Vec<WorklogIndexRow> = list.iter().filter(|r| r.task_id != row.task_id).cloned().collect();
    out.push(row);
    out.sort_by_key(|r| std::cmp::Reverse(r.ended_at.max(r.updated_at)));
    out
}

fn load_index_rows(path: &Path) -> Vec<WorklogIndexRow> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|l| serde_json::from_str::<WorklogIndexRow>(l.trim()).ok())
        .collect()
}

fn write_index_rows(path: &Path, rows: &[WorklogIndexRow]) -> Result<(), String> {
    let mut content = String::new();
    for r in rows {
        content.push_str(&serde_json::to_string(r).map_err(|e| e.to_string())?);
        content.push('\n');
    }
    write_text_atomic(path, &content)
}

fn worklog_state_path(base: &Path, task_id: &str) -> Result<PathBuf, String> {
    validate_id_component(task_id)?;
    Ok(base.join("worklog-state").join(format!("{task_id}.json")))
}

fn worklog_md_path(base: &Path, project_id: &str, task_id: &str) -> Result<PathBuf, String> {
    validate_id_component(project_id)?;
    validate_id_component(task_id)?;
    Ok(base.join("worklog").join(project_id).join(format!("{task_id}.md")))
}

fn worklog_index_path(base: &Path, project_id: &str) -> Result<PathBuf, String> {
    validate_id_component(project_id)?;
    Ok(base.join("worklog").join(project_id).join("index.jsonl"))
}

fn load_prev_worklog_content(md_path: &Path, prev_state: &WorklogState) -> Option<WorklogContent> {
    if prev_state.version == 0 || !md_path.exists() {
        return None;
    }
    let raw = std::fs::read_to_string(md_path).ok()?;
    // 从上一版 Markdown 里提取「总结」段供增量合并参考（无需再调模型）
    let summary = raw
        .split_once("## 总结\n\n")
        .and_then(|(_, tail)| tail.split_once("\n\n## ").map(|(head, _)| head.to_string()).or_else(|| Some(tail.trim().to_string())))
        .unwrap_or_default();
    Some(WorklogContent { summary, ..Default::default() })
}

fn injected_rule_ids_for(base: &Path, task_id: &str) -> Vec<String> {
    let snap = base.join("worklog-state").join(format!("inject-snapshot-{task_id}.json"));
    let live = crate::hooks::events_dir_for(task_id)
        .map(|d| d.join("inject-state.json"))
        .unwrap_or_default();
    for p in [snap, live] {
        if !p.as_os_str().is_empty() && p.exists() {
            let v = read_json_from::<Value>(&p, Value::Null);
            if let Some(arr) = v.get("ruleIds").and_then(Value::as_array) {
                return arr.iter().filter_map(Value::as_str).take(30).map(str::to_string).collect();
            }
        }
    }
    Vec::new()
}

struct PersistWorklogInput<'a> {
    base: &'a Path,
    task: &'a Task,
    entry: &'a WorklogContent,
    obs: &'a [ErrorObservation],
    facts: &'a TaskFacts,
    project_root: &'a str,
    file_change_count: usize,
    model_used: bool,
    now_ms: i64,
}

fn persist_worklog(input: PersistWorklogInput<'_>) -> Result<(WorklogState, usize), String> {
    let PersistWorklogInput { base, task, entry, obs, facts, project_root, file_change_count, model_used, now_ms } = input;
    let prev_state: WorklogState = read_json_from(&worklog_state_path(base, &task.id)?, WorklogState::default());
    let md_path = worklog_md_path(base, &task.project_id, &task.id)?;
    if prev_state.version >= 1 && md_path.exists() {
        if let Ok(old_raw) = std::fs::read_to_string(&md_path) {
            let hist = base.join("worklog").join("history").join(&task.id).join(format!("v{}.md", prev_state.version));
            write_text_atomic(&hist, &old_raw)?;
        }
    }
    let injected_ids = injected_rule_ids_for(base, &task.id);
    let md = render_worklog_markdown(entry, task, model_used, &injected_ids);
    write_text_atomic(&md_path, &md)?;

    let index_path = worklog_index_path(base, &task.project_id)?;
    let rows = load_index_rows(&index_path);
    let next_rows = upsert_index_rows(
        &rows,
        WorklogIndexRow {
            task_id: task.id.clone(),
            project_id: task.project_id.clone(),
            title: entry.title.clone(),
            status: entry.status.clone(),
            version: entry.version,
            started_at: if facts.first_event_ts_ms > 0 { facts.first_event_ts_ms } else { task.created_at },
            ended_at: if facts.last_event_ts_ms > 0 { facts.last_event_ts_ms } else { now_ms },
            updated_at: now_ms,
            file_count: entry.files_changed.len(),
            error_count: entry.errors.len(),
            open_items_count: entry.open_items.len(),
            model: entry.model.clone(),
            model_used,
        },
    );
    write_index_rows(&index_path, &next_rows)?;

    // 新 worklog 版本重新计算指纹计数；同版本重试沿用 state.counted_fingerprints 不重复累加。
    let mut counted = if prev_state.version != entry.version { Vec::new() } else { prev_state.counted_fingerprints.clone() };
    let effective_root = task.worktree_path.as_deref().filter(|s| !s.is_empty()).unwrap_or(project_root);
    record_errors_for_version_in(
        base,
        &task.project_id,
        &task.id,
        obs,
        if effective_root.is_empty() { None } else { Some(effective_root) },
        &mut counted,
        now_ms,
    )?;

    let state = WorklogState {
        last_event_ts: facts.last_event_ts_ms.max(now_ms),
        last_user_turn_count: facts.user_turn_count,
        last_file_change_count: file_change_count,
        last_error_count: facts.error_count,
        version: entry.version,
        dirty: false,
        counted_fingerprints: counted,
    };
    write_json_atomic(&worklog_state_path(base, &task.id)?, &state)?;
    Ok((state, injected_ids.len()))
}

fn find_task_and_project(task_id: &str, project_id_hint: &str) -> Result<(Task, String, String), String> {
    validate_id_component(task_id)?;
    let projects = load_projects().map_err(|e| e.to_string())?;
    // 先查 hint 项目（通常 1 个文件就命中）
    let mut ordered_pids: Vec<String> = Vec::new();
    if !project_id_hint.is_empty() {
        ordered_pids.push(project_id_hint.to_string());
    }
    for p in &projects {
        if !ordered_pids.contains(&p.id) {
            ordered_pids.push(p.id.clone());
        }
    }
    for pid in ordered_pids {
        if let Ok(tasks) = load_project_tasks(pid.clone()) {
            if let Some(t) = tasks.into_iter().find(|t| t.id == task_id) {
                let path = projects
                    .iter()
                    .find(|p| p.id == t.project_id)
                    .map(|p| p.path.clone())
                    .unwrap_or_default();
                let proj_id = if t.project_id.is_empty() { pid } else { t.project_id.clone() };
                return Ok((t, proj_id, path));
            }
        }
    }
    Err("task not found".to_string())
}

async fn git_output(cwd: &str, args: &[&str]) -> String {
    let fut = tokio::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(8), fut).await {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    }
}

fn session_jsonl_path_for(task: &Task, project_root: &str) -> Option<String> {
    if let Some(p) = task.claude_session_path.as_deref().filter(|p| !p.trim().is_empty() && Path::new(p).exists()) {
        return Some(p.to_string());
    }
    let sid = task.claude_session_id.as_deref().filter(|s| !s.is_empty())?;
    let cwd = task.worktree_path.as_deref().unwrap_or(project_root);
    crate::session::claude_sessions_dir_for_project(cwd)
        .or_else(|| crate::session::claude_sessions_dir_for_project(project_root))
        .map(|dir| dir.join(format!("{sid}.jsonl")))
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().into_owned())
}

pub(crate) struct WorklogRunSummary {
    pub version: u32,
    pub model_used: bool,
    pub skipped: bool,
    pub rule_candidates: Vec<Value>,
}

pub(crate) async fn run_worklog_for_task(
    task_id: &str,
    project_id_hint: &str,
    force: bool,
    trigger: &str,
    base_override: Option<&Path>,
) -> Result<WorklogRunSummary, String> {
    let started = std::time::Instant::now();
    let base_tmp;
    let base: &Path = match base_override {
        Some(b) => b,
        None => {
            base_tmp = autonomy_root()?;
            &base_tmp
        }
    };
    ensure_private_dir(base)?;

    let (task, proj_id, project_root) = tokio::task::spawn_blocking({
        let tid = task_id.to_string();
        let pid = project_id_hint.to_string();
        move || find_task_and_project(&tid, &pid)
    })
    .await
    .map_err(|e| e.to_string())??;

    let session_path = session_jsonl_path_for(&task, &project_root).ok_or_else(|| "没有会话文件可总结".to_string())?;
    let facts = tokio::task::spawn_blocking({
        let sp = session_path.clone();
        move || crate::session::extract_task_facts(&sp)
    })
    .await
    .map_err(|e| e.to_string())??;

    let git_cwd = task.worktree_path.clone().unwrap_or_else(|| project_root.clone());
    let (porcelain_raw, diff_stat) = tokio::join!(
        git_output(&git_cwd, &["status", "--porcelain"]),
        git_output(&git_cwd, &["diff", "--stat"]),
    );
    let porcelain = parse_git_porcelain(&porcelain_raw);
    let file_change_count = if !porcelain.is_empty() {
        porcelain.len()
    } else {
        collect_file_changes(&facts, &[]).len()
    };

    let state_path = worklog_state_path(base, &task.id)?;
    let prev_state: WorklogState = tokio::task::spawn_blocking({
        let p = state_path.clone();
        move || read_json_from(&p, WorklogState::default())
    })
    .await
    .map_err(|e| e.to_string())?;

    if !is_dirty_since(Some(&prev_state), facts.user_turn_count, file_change_count, facts.error_count, facts.last_event_ts_ms, force) {
        return Ok(WorklogRunSummary { version: prev_state.version, model_used: false, skipped: true, rule_candidates: Vec::new() });
    }

    let now_ms = Local::now().timestamp_millis();
    let md_path = worklog_md_path(base, &task.project_id, &task.id)?;
    let prev_content = load_prev_worklog_content(&md_path, &prev_state);

    // 极简任务不调模型
    if is_minimal_task(&facts) && !force {
        let (draft, obs) = build_draft(&task, &facts, &porcelain, prev_state.version);
        let (st, _) = persist_worklog(PersistWorklogInput {
            base, task: &task, entry: &draft, obs: &obs, facts: &facts, project_root: &project_root, file_change_count, model_used: false, now_ms,
        })?;
        emit_worklog_generated(&task, &proj_id, trigger, false, st.version, started.elapsed().as_millis() as u64, &draft);
        return Ok(WorklogRunSummary { version: st.version, model_used: false, skipped: false, rule_candidates: Vec::new() });
    }

    // 完整生成：先确定性草稿保底，再尝试 fast 档模型增强
    let (mut draft, mut obs) = build_draft(&task, &facts, &porcelain, prev_state.version);
    let prompt = build_worklog_prompt(&task, &facts, &porcelain, &diff_stat, prev_content.as_ref(), draft.errors.len());
    let budget = crate::app_settings::load_settings_internal().autonomy_worklog_max_budget_usd;
    let model_arg = crate::model_provider::fast_assist_model_arg();
    let cwd_for_assist = if Path::new(&git_cwd).is_dir() { git_cwd } else { project_root.clone() };

    let llm_out = run_headless_assist(HeadlessAssistOpts {
        agent: "claude".to_string(),
        project_path: cwd_for_assist,
        prompt,
        model: model_arg,
        timeout: Duration::from_secs(120),
        json_schema: Some(worklog_schema()),
        output_json: true,
        max_budget_usd: Some(budget),
    })
    .await;

    let mut rule_candidates: Vec<Value> = Vec::new();
    let mut model_used = false;
    if let Ok(o) = llm_out {
        if !o.is_error {
            model_used = apply_llm_output(o.structured.as_ref(), &o.text, &mut draft, &mut obs, &mut rule_candidates);
        }
    }

    // 错误根因/修复同步回 obs（供指纹库合并 fix）
    for (i, e) in draft.errors.iter().enumerate() {
        if let Some(o) = obs.get_mut(i) {
            if o.fix.is_none() {
                o.fix = e.fix.clone();
            }
            if o.root_cause.is_none() {
                o.root_cause = e.root_cause.clone();
            }
        }
    }

    let (st, _) = persist_worklog(PersistWorklogInput {
        base, task: &task, entry: &draft, obs: &obs, facts: &facts, project_root: &project_root, file_change_count, model_used, now_ms,
    })?;
    emit_worklog_generated(&task, &proj_id, trigger, model_used, st.version, started.elapsed().as_millis() as u64, &draft);

    Ok(WorklogRunSummary { version: st.version, model_used, skipped: false, rule_candidates })
}

fn emit_worklog_generated(task: &Task, proj_id: &str, trigger: &str, model_used: bool, version: u32, duration_ms: u64, draft: &WorklogContent) {
    crate::telemetry::emit(
        "worklog.generated",
        Some(&task.id),
        Some(proj_id),
        task.claude_session_id.as_deref(),
        "job",
        json!({
            "worklogId": task.id,
            "trigger": trigger,
            "modelUsed": model_used,
            "version": version,
            "durationMs": duration_ms,
            "fileCount": draft.files_changed.len(),
            "errorCount": draft.errors.len(),
        }),
    );
}

pub(crate) fn register_worklog_job_handler() {
    register_job_handler(
        "worklog",
        Arc::new(|job| {
            Box::pin(async move {
                let trigger = job.payload.get("trigger").and_then(Value::as_str).unwrap_or("job").to_string();
                let force = job.payload.get("forceDirty").and_then(Value::as_bool).unwrap_or(false);
                let tid = job.task_id.clone().unwrap_or_default();
                if tid.is_empty() {
                    return Err("invalid worklog job: missing taskId".to_string());
                }
                let summary = run_worklog_for_task(&tid, &job.project_id, force, &trigger, None).await?;
                let mut rule_out_count = 0usize;
                // worklog 尾部同链路喂入规则候选（不再另调模型）+ 复现 ≥2 次错误指纹候选
                let capture_on = crate::app_settings::load_settings_internal().autonomy_rule_capture_enabled;
                if capture_on {
                    let proj_id = job.project_id.clone();
                    let task_id_c = tid.clone();
                    let mut inputs: Vec<super::rules::RuleCandidateInput> = summary
                        .rule_candidates
                        .iter()
                        .filter_map(|v| serde_json::from_value::<super::rules::RuleCandidateInput>(v.clone()).ok())
                        .collect();
                    let out = tokio::task::spawn_blocking(move || {
                        for c in &mut inputs {
                            if c.scope.is_none() {
                                c.scope = Some("project".to_string());
                            }
                            if matches!(c.scope.as_deref(), Some("global") | Some("category")) {
                                c.project_id = None;
                            } else if c.project_id.is_none() {
                                c.project_id = Some(proj_id.clone());
                            }
                            let ev = c.evidence.get_or_insert_with(Default::default);
                            if ev.worklog_ids.is_empty() {
                                ev.worklog_ids.push(task_id_c.clone());
                            }
                        }
                        let mut all = inputs;
                        all.extend(super::rules::candidates_from_recurring_errors(&proj_id));
                        all.extend(super::rules::candidates_from_cross_project_errors_production());
                        super::rules::consider_candidates_production(&all, &proj_id).len()
                    })
                    .await
                    .unwrap_or(0);
                    rule_out_count = out;
                }
                // 活文档旁路：开关开启时按确定性判据决定是否入队 doc_update（入队本身极轻量，不在锁内做模型调用）
                if crate::app_settings::load_settings_internal().autonomy_doc_sync_enabled {
                    let pid_for_doc = job.project_id.clone();
                    let tid_for_doc = tid.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        super::docs::enqueue_doc_update_from_worklog(&pid_for_doc, &tid_for_doc)
                    })
                    .await;
                }
                Ok(json!({
                    "worklogId": tid,
                    "version": summary.version,
                    "modelUsed": summary.model_used,
                    "skipped": summary.skipped,
                    "ruleCandidateCount": rule_out_count,
                }))
            })
        }),
    );
}

// ── 触发入口（退出 / Stop 空闲防抖 / SessionEnd / 手动） ─────────────────────────

struct IdlePending {
    project_id: String,
    due_at_ms: i64,
}

fn idle_map() -> &'static Mutex<HashMap<String, IdlePending>> {
    static M: OnceLock<Mutex<HashMap<String, IdlePending>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn cancel_idle_timer(task_id: &str) {
    idle_map().lock().remove(task_id);
}

/// 在 `finalize_task_exit` 清理 `~/.nezha/events/<taskId>` 前保留注入过的规则 id 快照供 worklog 统计。
pub(crate) fn preserve_inject_state(task_id: &str) {
    let Ok(base) = autonomy_root() else { return };
    let Ok(live_dir) = crate::hooks::events_dir_for(task_id) else { return };
    let live = live_dir.join("inject-state.json");
    if live.exists() {
        if let Ok(raw) = std::fs::read_to_string(&live) {
            let dest = base.join("worklog-state").join(format!("inject-snapshot-{task_id}.json"));
            let _ = write_text_atomic(&dest, &raw);
        }
    }
}

pub(crate) fn enqueue_worklog(task_id: &str, project_id: &str, trigger: &str, force: bool, manual_override: bool) -> Result<String, String> {
    let s = crate::app_settings::load_settings_internal();
    if !s.autonomy_worklog_enabled && !manual_override {
        return Err("autonomy_worklog_enabled is off".to_string());
    }
    enqueue_job(
        "worklog",
        project_id,
        Some(task_id.to_string()),
        json!({ "taskId": task_id, "trigger": trigger, "forceDirty": force }),
    )
}

pub(crate) fn on_task_exit(task_id: &str, project_id: Option<&str>, has_session: bool, status: &str) {
    preserve_inject_state(task_id);
    if status != "done" && status != "failed" {
        return;
    }
    if !has_session {
        return;
    }
    let s = crate::app_settings::load_settings_internal();
    if !s.autonomy_worklog_enabled {
        return;
    }
    let tid = task_id.to_string();
    let pid = project_id.map(str::to_string);
    std::thread::spawn(move || {
        let resolved_pid = match pid.filter(|p| !p.is_empty()) {
            Some(p) => Some(p),
            None => crate::storage::load_projects().ok().and_then(|projects| {
                projects.into_iter().find(|p| {
                    crate::storage::load_project_tasks(p.id.clone())
                        .map(|ts| ts.iter().any(|t| t.id == tid))
                        .unwrap_or(false)
                }).map(|p| p.id)
            }),
        };
        if let Some(pid) = resolved_pid {
            let _ = enqueue_worklog(&tid, &pid, "exit", false, false);
        }
    });
}

/// `SessionEnd` hook 事件旁路触发（不改任务状态机）：独立线程解析 projectId 并入队 worklog。
pub(crate) fn on_session_end(task_id: &str, cwd: &str) {
    if !crate::app_settings::load_settings_internal().autonomy_worklog_enabled {
        return;
    }
    let tid = task_id.to_string();
    let cwd_c = cwd.to_string();
    std::thread::spawn(move || {
        let mut found: Option<(String, Task)> = None;
        if let Ok(Some(pid)) = crate::storage::find_project_id_by_path(cwd_c.clone()) {
            if let Ok(ts) = crate::storage::load_project_tasks(pid.clone()) {
                if let Some(t) = ts.into_iter().find(|t| t.id == tid) {
                    found = Some((t.project_id.clone(), t));
                }
            }
        }
        let (pid, t) = match found {
            Some(v) => v,
            None => {
                let projects = crate::storage::load_projects().unwrap_or_default();
                let mut hit = None;
                for p in projects {
                    if let Ok(ts) = crate::storage::load_project_tasks(p.id.clone()) {
                        if let Some(t) = ts.into_iter().find(|t| t.id == tid) {
                            hit = Some((t.project_id.clone(), t));
                            break;
                        }
                    }
                }
                match hit {
                    Some(v) => v,
                    None => return,
                }
            }
        };
        if t.deleted.unwrap_or(false) {
            return;
        }
        let proj_root = crate::storage::load_projects()
            .ok()
            .and_then(|ps| ps.into_iter().find(|p| p.id == pid).map(|p| p.path))
            .unwrap_or_default();
        if session_jsonl_path_for(&t, &proj_root).is_none() {
            return;
        }
        let _ = enqueue_worklog(&tid, &pid, "session_end", false, false);
    });
}

/// `Stop` 转为 `awaiting_review` 后调用（已在独立后台线程上）：注册空闲防抖到期时间；新事件经 `cancel_idle_timer` 取消。
pub(crate) fn on_task_stop_idle(cwd: &str, task_id: &str) {
    let s = crate::app_settings::load_settings_internal();
    if !s.autonomy_worklog_enabled || cwd.trim().is_empty() {
        return;
    }
    let pid = crate::storage::find_project_id_by_path(cwd.to_string())
        .ok()
        .flatten()
        .or_else(|| {
            crate::storage::load_projects().ok().and_then(|ps| {
                ps.into_iter()
                    .filter(|p| !p.path.is_empty() && (cwd == p.path || cwd.starts_with(&format!("{}/", p.path))))
                    .max_by_key(|p| p.path.len())
                    .map(|p| p.id)
            })
        });
    if let Some(pid) = pid {
        let now = Local::now().timestamp_millis();
        idle_map().lock().insert(
            task_id.to_string(),
            IdlePending {
                project_id: pid,
                due_at_ms: now + i64::from(s.autonomy_worklog_idle_seconds) * 1000,
            },
        );
    }
}

pub(crate) fn collect_due_idle_jobs() {
    let now = Local::now().timestamp_millis();
    let due: Vec<(String, String)> = {
        let mut map = idle_map().lock();
        let keys: Vec<String> = map.iter().filter(|(_, v)| v.due_at_ms <= now).map(|(k, _)| k.clone()).collect();
        keys.into_iter()
            .filter_map(|k| map.remove(&k).map(|v| (k, v.project_id)))
            .collect()
    };
    for (task_id, pid) in due {
        let _ = enqueue_worklog(&task_id, &pid, "idle", false, false);
    }
}

// ── Tauri 命令（供 Step 8 记录/审计 UI 与手动补生成） ─────────────────────────────

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct WorklogDetail {
    pub task_id: String,
    pub project_id: String,
    pub markdown: String,
}

#[tauri::command]
pub async fn autonomy_list_worklogs(project_id: String, limit: Option<usize>, offset: Option<usize>) -> Result<Vec<WorklogIndexRow>, String> {
    validate_id_component(&project_id)?;
    tokio::task::spawn_blocking(move || {
        let base = autonomy_root()?;
        let rows = load_index_rows(&worklog_index_path(&base, &project_id)?);
        let off = offset.unwrap_or(0);
        Ok(rows.into_iter().skip(off).take(limit.unwrap_or(50).min(200)).collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn autonomy_get_worklog(project_id: String, task_id: String) -> Result<WorklogDetail, String> {
    validate_id_component(&project_id)?;
    validate_id_component(&task_id)?;
    tokio::task::spawn_blocking(move || {
        let base = autonomy_root()?;
        let p = worklog_md_path(&base, &project_id, &task_id)?;
        let markdown = std::fs::read_to_string(&p).map_err(|e| format!("read worklog: {e}"))?;
        Ok(WorklogDetail { task_id, project_id, markdown })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RunWorklogAck {
    pub queued: bool,
    pub job_id: Option<String>,
    pub note: Option<String>,
}

#[tauri::command]
pub async fn autonomy_run_worklog_now(project_id: String, task_id: String) -> Result<RunWorklogAck, String> {
    validate_id_component(&project_id)?;
    validate_id_component(&task_id)?;
    let enabled = crate::app_settings::load_settings_internal().autonomy_worklog_enabled;
    let job_id = tokio::task::spawn_blocking({
        let pid = project_id.clone();
        let tid = task_id.clone();
        move || enqueue_worklog(&tid, &pid, "manual", true, true)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(RunWorklogAck {
        queued: true,
        job_id: Some(job_id),
        note: if !enabled { Some("已手动触发一次（覆盖了自动 worklog 关闭开关）".to_string()) } else { None },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;
    use crate::session::ToolCallFact;

    fn fixture_task(status: &str) -> Task {
        let v = json!({
            "id": "task-w1", "projectId": "proj-w1", "name": "修复登录过期", "prompt": "处理 token 过期刷新",
            "agent": "claude", "permissionMode": "full_access", "status": status, "createdAt": 1000, "updatedAt": 2000
        });
        serde_json::from_value(v).unwrap()
    }

    fn rich_facts() -> TaskFacts {
        TaskFacts {
            tool_calls: vec![
                ToolCallFact { id: "1".into(), name: "Edit".into(), target: "/p/src/auth.ts".into(), is_error: false, error_excerpt: String::new() },
                ToolCallFact { id: "2".into(), name: "Bash".into(), target: "pnpm test".into(), is_error: false, error_excerpt: String::new() },
            ],
            user_messages: vec!["处理 token 过期".into(), "别忘了加单元测试".into()],
            user_turn_count: 2,
            commands: vec!["pnpm test".into(), "pnpm test".into()],
            error_excerpts: vec!["Test failed at auth.test.ts:12".into()],
            error_count: 1,
            final_assistant_text: "已补上 token 刷新逻辑并通过测试。".into(),
            had_file_writes: true,
            models: vec!["ccs-claude-ollama--deepseek-v4.1-flash".into()],
            first_event_ts_ms: 100,
            last_event_ts_ms: 500,
            turn_count: 5,
        }
    }

    #[test]
    fn minimal_detection_boundaries_exact() {
        let mut f = rich_facts();
        f.user_turn_count = 1;
        f.turn_count = 1;
        f.had_file_writes = false;
        f.error_count = 0;
        assert!(is_minimal_task(&f), "pure 1-turn QA without writes/errors is minimal");
        f.had_file_writes = true;
        assert!(!is_minimal_task(&f));
        f.had_file_writes = false;
        f.user_turn_count = 2;
        assert!(!is_minimal_task(&f));
    }

    #[test]
    fn dirty_cursor_logic_respects_force_and_version_zero() {
        let prev = WorklogState { last_event_ts: 500, last_user_turn_count: 3, last_file_change_count: 2, last_error_count: 1, version: 1, dirty: false, counted_fingerprints: vec![] };
        assert!(!is_dirty_since(Some(&prev), 3, 2, 1, 500, false), "identical cursor not dirty");
        assert!(is_dirty_since(Some(&prev), 4, 2, 1, 600, false), "new user turn is dirty");
        assert!(is_dirty_since(Some(&prev), 3, 3, 1, 500, false), "new file change is dirty");
        assert!(is_dirty_since(Some(&prev), 3, 2, 1, 500, true), "manual/force always dirty");
        let v0 = WorklogState { version: 0, ..prev.clone() };
        assert!(is_dirty_since(Some(&v0), 3, 2, 1, 500, false), "minimal v0 placeholder upgradeable when dirty cursor set");
        assert!(is_dirty_since(None, 0, 0, 0, 0, false), "first run is dirty");
    }

    #[test]
    fn git_porcelain_and_file_merge_work() {
        let raw = " M src/a.rs\n?? src/new.rs\nR  old.rs -> new_path.rs\nD  src/gone.rs\n";
        let p = parse_git_porcelain(raw);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0].change, "modified");
        assert_eq!(p[1].change, "added");
        assert_eq!(p[2].change, "renamed");
        assert_eq!(p[2].path, "new_path.rs");
        assert_eq!(p[3].change, "deleted");
        let merged = collect_file_changes(&rich_facts(), &p);
        assert!(merged.iter().any(|f| f.path == "src/a.rs") && merged.iter().any(|f| f.path.contains("auth.ts")));
    }

    #[test]
    fn llm_output_parsing_fallback_and_error_index_bounds() {
        let task = fixture_task("done");
        let (mut draft, mut obs) = build_draft(&task, &rich_facts(), &[], 0);
        let mut cands = Vec::new();
        assert!(!apply_llm_output(None, "not json", &mut draft, &mut obs, &mut cands), "garbage falls back to draft");

        let structured = json!({
            "title": "登录刷新已完成",
            "summary": "补全了 token 过期自动刷新，并增加单测。",
            "decisions": ["在拦截器里统一刷新"],
            "openItems": ["观察线上错误率"],
            "errorFixes": [
                { "errorIndex": 0, "rootCause": "过期 token 未重试", "fix": "401 后先 refresh 再重放" },
                { "errorIndex": 999, "rootCause": "越界编造", "fix": "不应生效" }
            ],
            "ruleCandidates": [
                { "title": "401处理", "statement": "请求收到 401 先刷新 token 再重放一次", "kind": "process", "triggers": [{"kind":"keyword","value":"401"}], "rationale": "本次踩坑", "risk": "low" },
                { "statement": "", "kind": "process", "triggers": [], "rationale": "", "risk": "low" }
            ]
        });
        let used = apply_llm_output(Some(&structured), "", &mut draft, &mut obs, &mut cands);
        assert!(used);
        assert_eq!(draft.title, "登录刷新已完成");
        assert_eq!(draft.errors.len(), 1, "out-of-range errorIndex ignored, error count unchanged");
        assert_eq!(draft.errors[0].fix.as_deref(), Some("401 后先 refresh 再重放"));
        assert_eq!(cands.len(), 1, "empty statement / no-trigger candidate dropped");

        // `<WORKLOG>` 标签降级解析
        let mut d2 = build_draft(&task, &rich_facts(), &[], 0).0;
        let tagged = "<WORKLOG>{\"summary\":\"标签里的总结\"}</WORKLOG>";
        assert!(apply_llm_output(None, tagged, &mut d2, &mut build_draft(&task, &rich_facts(), &[], 0).1, &mut Vec::new()));
        assert_eq!(d2.summary, "标签里的总结");
    }

    #[test]
    fn index_upsert_updates_in_place_and_history_snapshot_kept() {
        let tmp = temp_dir("worklog-persist");
        let base = tmp.path.join("autonomy");
        let mut task = fixture_task("done");
        task.project_id = "proj-w1".into();
        let facts = rich_facts();

        let porcelain = parse_git_porcelain(" M src/a.rs\n?? src/auth2.ts\n");
        let (d1, o1) = build_draft(&task, &facts, &porcelain, 0);
        persist_worklog(PersistWorklogInput { base: &base, task: &task, entry: &d1, obs: &o1, facts: &facts, project_root: "/p", file_change_count: d1.files_changed.len(), model_used: false, now_ms: 1000 }).unwrap();

        let mut d2 = d1.clone();
        d2.version = 2;
        d2.summary = "第二轮更新后的总结".into();
        persist_worklog(PersistWorklogInput { base: &base, task: &task, entry: &d2, obs: &o1, facts: &facts, project_root: "/p", file_change_count: 3, model_used: true, now_ms: 2000 }).unwrap();

        let rows = load_index_rows(&worklog_index_path(&base, "proj-w1").unwrap());
        assert_eq!(rows.len(), 1, "index.jsonl upserts by taskId without duplicate rows");
        assert_eq!(rows[0].version, 2);
        assert_eq!(rows[0].file_count, d1.files_changed.len(), "index file_count reflects distinct files in entry");
        assert!(rows[0].file_count >= 2);

        let hist = base.join("worklog").join("history").join("task-w1").join("v1.md");
        assert!(hist.exists(), "previous version backed up before overwrite");
        let latest = std::fs::read_to_string(worklog_md_path(&base, "proj-w1", "task-w1").unwrap()).unwrap();
        assert!(latest.contains("第二轮更新后的总结") && latest.contains("version: 2"));
        assert!(latest.contains("处理 token 过期刷新") && !latest.contains("[REDACTED]"));

        // 指纹按版本去重：v1 和 v2 各计一次（错误在同一 worklog 版本重试不翻倍）；只读临时目录
        let local_errs = crate::autonomy::error_sig::load_errors_from(&base.join("errors").join("proj-w1.json"));
        assert_eq!(local_errs.len(), 1);
        assert_eq!(local_errs[0].count, 2, "two distinct worklog versions each count once");

        // 状态游标写盘后 version == 2 且 dirty=false
        let st: WorklogState = read_json_from(&worklog_state_path(&base, "task-w1").unwrap(), WorklogState::default());
        assert_eq!(st.version, 2);
        assert!(!st.dirty);
        assert!(!st.counted_fingerprints.is_empty());
    }

    #[test]
    fn redaction_scrubs_api_keys_from_worklog_output() {
        let task = fixture_task("done");
        let mut f = rich_facts();
        f.final_assistant_text = "使用 sk-1234567890abcdefghijklmnop 调通了接口".into();
        let (d, _) = build_draft(&task, &f, &[], 0);
        let md = render_worklog_markdown(&d, &task, false, &[]);
        assert!(!md.contains("sk-1234567890"), "secret token redacted before writing disk");
        assert!(md.contains("[REDACTED]"));
    }

    #[test]
    fn idle_debounce_map_reset_and_due_collection_logic() {
        idle_map().lock().clear();
        let now = Local::now().timestamp_millis();
        idle_map().lock().insert("t-idle-1".into(), IdlePending { project_id: "p1".into(), due_at_ms: now - 1 });
        idle_map().lock().insert("t-idle-2".into(), IdlePending { project_id: "p1".into(), due_at_ms: now + 60_000 });
        // 模拟新事件取消 t-idle-1 的旧定时器：先重置再验证集合
        cancel_idle_timer("t-idle-1");
        assert!(!idle_map().lock().contains_key("t-idle-1"), "new activity cancels pending idle timer");
        assert!(idle_map().lock().contains_key("t-idle-2"));
        idle_map().lock().clear();
    }

    #[tokio::test]
    #[ignore = "calls real fast headless model on a real local JSONL fixture to verify worklog schema end-to-end; writes to temp dir only"]
    async fn live_worklog_llm_smoke_writes_to_temp_dir() {
        // 从真实 ~/.claude/projects 里找一个非空 JSONL 生成合成 task（只在内存构造，不写真实 tasks.json），直接走内部生成逻辑落临时目录。
        let home = crate::platform::home_dir().unwrap();
        let projects_dir = home.join(".claude").join("projects");
        let mut found: Option<String> = None;
        'outer: for d in std::fs::read_dir(&projects_dir).unwrap().flatten() {
            if !d.path().is_dir() { continue; }
            for f in std::fs::read_dir(d.path()).unwrap().flatten() {
                if f.path().extension().and_then(|s| s.to_str()) == Some("jsonl") {
                    let meta = f.metadata().unwrap();
                    if meta.len() > 8_000 && meta.len() < 3_000_000 {
                        let p = f.path().to_string_lossy().into_owned();
                        let facts = crate::session::extract_task_facts(&p).unwrap_or_default();
                        if facts.user_turn_count >= 2 && facts.turn_count >= 3 {
                            found = Some(p);
                            break 'outer;
                        }
                    }
                }
            }
        }
        let Some(jsonl) = found else { panic!("no suitable local JSONL fixture found"); };
        let facts = crate::session::extract_task_facts(&jsonl).unwrap();
        println!("LIVE_WORKLOG_FACTS=turns:{} userTurns:{} files:{} errs:{}", facts.turn_count, facts.user_turn_count, facts.had_file_writes, facts.error_count);
        let tmp = temp_dir("worklog-live");
        let task = fixture_task("done");
        let (mut draft, mut obs) = build_draft(&task, &facts, &[], 0);
        let prompt = build_worklog_prompt(&task, &facts, &[], "", None, draft.errors.len());
        let out = run_headless_assist(HeadlessAssistOpts {
            agent: "claude".to_string(),
            project_path: tmp.path.to_string_lossy().into_owned(),
            prompt,
            model: crate::model_provider::fast_assist_model_arg(),
            timeout: Duration::from_secs(120),
            json_schema: Some(worklog_schema()),
            output_json: true,
            max_budget_usd: Some(0.5),
        }).await;
        assert!(out.is_ok(), "live headless assist failed: {:?}", out.err());
        let o = out.unwrap();
        let mut cands = Vec::new();
        let used = apply_llm_output(o.structured.as_ref(), &o.text, &mut draft, &mut obs, &mut cands);
        assert!(used, "live LLM output must parse into worklog fields: text={}", o.text.chars().take(400).collect::<String>());
        let md = render_worklog_markdown(&draft, &task, true, &[]);
        write_text_atomic(&tmp.path.join("sample.md"), &md).unwrap();
        println!("LIVE_WORKLOG_MD_PREVIEW={}", md.chars().take(700).collect::<String>());
        println!("LIVE_WORKLOG_CANDIDATES={}", cands.len());
    }
}
