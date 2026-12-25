//! Insights 看板与复盘（Step 12 / `docs/observability-log.md` §5–6）：
//! - `telemetry_get_insights`：流式读原始事件做**纯确定性**聚合（不调模型），面板数字与 hand-count 完全一致；支持最近 1–30 天与 `projectId` 过滤。
//! - `telemetry_run_review`：只把**聚合数字摘要 JSON**（不含原始 prompt、不含会话全文）交给 `fast` 档模型产复盘候选，
//!   写 `telemetry/insights/proposals/<date>-<id>.md` + 同名 `.json` sidecar，初始状态 `pending`。
//! - 用户「采纳 / 忽略 / 稍后」才更新状态；采纳写 `action-backlog.json`（绝不自动改代码/提 PR），`rule_update` 类额外入库一条
//!   `risk="medium"` 的 `proposed` 规则候选（仍需规则页确认），并发 `feedback.ui {target:"insight"}`。
//! - `telemetry_export` 仅在用户显式点击时写 `telemetry/exports/`（0600）；每周自动复盘默认开关 `telemetry_weekly_review`（7 天最多尝试一次）。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent_assist::{run_headless_assist, HeadlessAssistOpts};
use crate::autonomy::store::{write_json_atomic, write_text_atomic};

use super::{catalog, writer};

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelPerf {
    pub model_id: String,
    pub routed: u64,
    pub done: u64,
    pub failed: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InsightErrorCount {
    pub signature: String,
    pub count: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DailyPoint {
    pub date: String,
    pub created: u64,
    pub done: u64,
    pub failed: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InsightsSummary {
    pub days: u32,
    pub project_id: Option<String>,
    pub date_from: String,
    pub date_to: String,
    pub events_scanned: usize,
    pub tasks_created: u64,
    pub tasks_done: u64,
    pub tasks_failed: u64,
    pub tasks_cancelled: u64,
    pub completion_rate: f64,
    pub avg_duration_ms: u64,
    pub avg_turns: f64,
    pub prompt_submissions: u64,
    pub corrections: u64,
    pub reasks: u64,
    pub thumbs_up: u64,
    pub thumbs_down: u64,
    pub route_decisions: u64,
    pub route_auto: u64,
    pub route_confirm: u64,
    pub route_corrections: u64,
    pub route_accuracy_rate: f64,
    pub models: Vec<ModelPerf>,
    pub by_tier_routed: BTreeMap<String, u64>,
    pub rules_proposed: u64,
    pub rules_activated: u64,
    pub rules_injected: u64,
    pub rules_deprecated: u64,
    pub rules_rolled_back: u64,
    pub cap_gaps: u64,
    pub cap_searched: u64,
    pub cap_audited: u64,
    pub cap_rejected: u64,
    pub cap_installed: u64,
    pub cap_generated: u64,
    pub docs_updated_files: u64,
    pub doc_suggestions: u64,
    pub drift_found: u64,
    pub top_errors: Vec<InsightErrorCount>,
    pub daily: Vec<DailyPoint>,
}

/// 纯函数：给定确定性日期列表与事件切片聚合指标（不读时钟、不读盘，同输入必得同输出）。
pub(crate) fn aggregate_events_for_dates(events: &[Value], project_id: Option<&str>, dates: &[String]) -> InsightsSummary {
    let mut tasks_created = 0u64;
    let mut tasks_done = 0u64;
    let mut tasks_failed = 0u64;
    let mut tasks_cancelled = 0u64;
    let mut dur_sum = 0u64;
    let mut dur_cnt = 0u64;
    let mut turns_sum = 0u64;
    let mut turns_cnt = 0u64;
    let mut prompt_submissions = 0u64;
    let mut corrections = 0u64;
    let mut reasks = 0u64;
    let mut thumbs_up = 0u64;
    let mut thumbs_down = 0u64;

    let mut route_decisions = 0u64;
    let mut route_auto = 0u64;
    let mut route_confirm = 0u64;
    let mut route_corrections = 0u64;

    let mut models_map: HashMap<String, (u64, u64, u64)> = HashMap::new();
    let mut by_tier: BTreeMap<String, u64> = BTreeMap::new();
    let mut task_model: HashMap<String, String> = HashMap::new();

    let mut r_proposed = 0u64;
    let mut r_activated = 0u64;
    let mut r_injected = 0u64;
    let mut r_deprecated = 0u64;
    let mut r_rolled_back = 0u64;

    let mut cap_gaps = 0u64;
    let mut cap_searched = 0u64;
    let mut cap_audited = 0u64;
    let mut cap_rejected = 0u64;
    let mut cap_installed = 0u64;
    let mut cap_generated = 0u64;

    let mut docs_files = 0u64;
    let mut doc_suggestions = 0u64;
    let mut drift_found = 0u64;

    let mut error_map: HashMap<String, u64> = HashMap::new();
    let mut daily_map: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    for d in dates {
        daily_map.insert(d.clone(), (0, 0, 0));
    }

    let mut scanned = 0usize;
    for e in events {
        if let Some(pid) = project_id {
            if e.get("projectId").and_then(Value::as_str) != Some(pid) {
                continue;
            }
        }
        let Some(kind) = e.get("kind").and_then(Value::as_str) else { continue };
        if catalog::lookup(kind).is_none() {
            continue;
        }
        scanned += 1;
        let data = e.get("data").unwrap_or(&Value::Null);
        let u64f = |k: &str| data.get(k).and_then(Value::as_u64).unwrap_or(0);
        let strf = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
        let ts = e.get("ts").and_then(Value::as_i64).unwrap_or(0);
        let date = writer::local_date_for_ts(ts);

        match kind {
            "task.created" => {
                tasks_created += 1;
                if let Some(entry) = daily_map.get_mut(&date) {
                    entry.0 += 1;
                }
                if let Some(tid) = e.get("taskId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    let mid = strf("modelId");
                    if !mid.is_empty() {
                        task_model.insert(tid.to_string(), mid.to_string());
                    }
                }
            }
            "task.finished" => {
                match strf("status") {
                    "done" => {
                        tasks_done += 1;
                        if let Some(entry) = daily_map.get_mut(&date) {
                            entry.1 += 1;
                        }
                    }
                    "failed" => {
                        tasks_failed += 1;
                        if let Some(entry) = daily_map.get_mut(&date) {
                            entry.2 += 1;
                        }
                    }
                    _ => {}
                }
                let d = u64f("durationMs");
                if d > 0 {
                    dur_sum += d;
                    dur_cnt += 1;
                }
                let t = u64f("turns");
                if t > 0 {
                    turns_sum += t;
                    turns_cnt += 1;
                }
                let sig = strf("errorSignature");
                if !sig.is_empty() {
                    *error_map.entry(sig.to_string()).or_insert(0) += 1;
                }
                if let Some(tid) = e.get("taskId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    if let Some(mid) = task_model.get(tid) {
                        let m = models_map.entry(mid.clone()).or_insert((0, 0, 0));
                        if strf("status") == "done" {
                            m.1 += 1;
                        } else if strf("status") == "failed" {
                            m.2 += 1;
                        }
                    }
                }
            }
            "task.cancelled" => {
                tasks_cancelled += 1;
            }
            "task.prompt_submitted" => prompt_submissions += 1,
            "feedback.correction" => corrections += 1,
            "feedback.reask" => reasks += 1,
            "feedback.ui" => match strf("rating") {
                "up" => thumbs_up += 1,
                "down" => thumbs_down += 1,
                _ => {}
            },
            "routing.decision" => {
                route_decisions += 1;
                match strf("outcome") {
                    "auto" => route_auto += 1,
                    "confirm" => route_confirm += 1,
                    _ => {}
                }
            }
            "routing.feedback" => route_corrections += 1,
            "model.routed" => {
                let mid = strf("modelId");
                if !mid.is_empty() {
                    let m = models_map.entry(mid.to_string()).or_insert((0, 0, 0));
                    m.0 += 1;
                    if let Some(tid) = e.get("taskId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        task_model.insert(tid.to_string(), mid.to_string());
                    }
                }
                let tier = strf("modelTier");
                if !tier.is_empty() {
                    *by_tier.entry(tier.to_string()).or_insert(0) += 1;
                }
            }
            "rule.proposed" => r_proposed += 1,
            "rule.activated" => r_activated += 1,
            "rule.injected" => r_injected += 1,
            "rule.deprecated" => r_deprecated += 1,
            "rule.rolled_back" => r_rolled_back += 1,
            "capability.gap" => cap_gaps += 1,
            "capability.searched" => cap_searched += 1,
            "capability.audited" => {
                cap_audited += 1;
                if strf("verdict") == "reject" {
                    cap_rejected += 1;
                }
            }
            "capability.installed" => cap_installed += 1,
            "capability.generated" => cap_generated += 1,
            "doc.updated" => {
                let n = data.get("files").and_then(Value::as_array).map(|a| a.len() as u64).unwrap_or(0);
                docs_files += if n > 0 { n } else { 1 };
            }
            "doc.suggestion" => doc_suggestions += 1,
            "drift.found" => drift_found += 1,
            _ => {}
        }
    }

    let finished_total = tasks_done + tasks_failed + tasks_cancelled;
    let completion_rate = if finished_total > 0 { (tasks_done as f64 / finished_total as f64 * 1000.0).round() / 1000.0 } else { 0.0 };
    let avg_duration_ms = if dur_cnt > 0 { dur_sum / dur_cnt } else { 0 };
    let avg_turns = if turns_cnt > 0 { ((turns_sum as f64 / turns_cnt as f64) * 10.0).round() / 10.0 } else { 0.0 };
    let route_accuracy_rate = if route_decisions > 0 {
        let acc = 1.0 - (route_corrections as f64 / route_decisions as f64);
        (acc.max(0.0) * 1000.0).round() / 1000.0
    } else {
        1.0
    };

    let mut models: Vec<ModelPerf> = models_map
        .into_iter()
        .map(|(model_id, (routed, done, failed))| ModelPerf { model_id, routed, done, failed })
        .collect();
    models.sort_by(|a, b| (b.done + b.failed + b.routed).cmp(&(a.done + a.failed + a.routed)).then_with(|| a.model_id.cmp(&b.model_id)));
    models.truncate(12);

    let mut top_errors: Vec<InsightErrorCount> = error_map
        .into_iter()
        .map(|(signature, count)| InsightErrorCount { signature, count })
        .collect();
    top_errors.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.signature.cmp(&b.signature)));
    top_errors.truncate(10);

    let daily: Vec<DailyPoint> = dates
        .iter()
        .filter_map(|d| {
            daily_map.get(d).map(|(c, dn, f)| DailyPoint { date: d.clone(), created: *c, done: *dn, failed: *f })
        })
        .collect();

    InsightsSummary {
        days: dates.len() as u32,
        project_id: project_id.map(str::to_string),
        date_from: dates.first().cloned().unwrap_or_default(),
        date_to: dates.last().cloned().unwrap_or_default(),
        events_scanned: scanned,
        tasks_created,
        tasks_done,
        tasks_failed,
        tasks_cancelled,
        completion_rate,
        avg_duration_ms,
        avg_turns,
        prompt_submissions,
        corrections,
        reasks,
        thumbs_up,
        thumbs_down,
        route_decisions,
        route_auto,
        route_confirm,
        route_corrections,
        route_accuracy_rate,
        models,
        by_tier_routed: by_tier,
        rules_proposed: r_proposed,
        rules_activated: r_activated,
        rules_injected: r_injected,
        rules_deprecated: r_deprecated,
        rules_rolled_back: r_rolled_back,
        cap_gaps,
        cap_searched,
        cap_audited,
        cap_rejected,
        cap_installed,
        cap_generated,
        docs_updated_files: docs_files,
        doc_suggestions,
        drift_found,
        top_errors,
        daily,
    }
}

fn window_dates(days: u32) -> Vec<String> {
    let n = days.clamp(1, 30) as i64;
    let today = writer::today_local();
    (0..n)
        .rev()
        .map(|i| (today - chrono::Duration::days(i)).format("%Y-%m-%d").to_string())
        .collect()
}

fn validate_domains(domains: Option<&Vec<String>>) -> Result<Option<Vec<String>>, String> {
    match domains.filter(|d| !d.is_empty()) {
        None => Ok(None),
        Some(list) => {
            for d in list {
                if !catalog::is_valid_domain(d) {
                    return Err(format!("非法 telemetry domain：{d}"));
                }
            }
            Ok(Some(list.clone()))
        }
    }
}

/// 流式读取指定日期与 domain 的文件（坏行跳过），返回按 `ts` 升序排列的事件（过滤 `project_id` 如提供）。
fn read_events_for_dates_in(
    root: &Path,
    dates: &[String],
    domains: Option<&Vec<String>>,
    project_id: Option<&str>,
    max_events: usize,
) -> Result<Vec<Value>, String> {
    let domain_list: Vec<String> = domains
        .filter(|d| !d.is_empty())
        .cloned()
        .unwrap_or_else(|| catalog::VALID_DOMAINS.iter().map(|s| s.to_string()).collect());
    let mut out: Vec<Value> = Vec::new();
    for date in dates {
        for domain in &domain_list {
            for path in writer::list_log_files_for_date(root, domain, date) {
                let Ok(file) = fs::File::open(&path) else { continue };
                let reader = BufReader::new(file);
                for line in reader.lines() {
                    let Ok(l) = line else { break };
                    if l.trim().is_empty() {
                        continue;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                    if let Some(pid) = project_id {
                        if v.get("projectId").and_then(Value::as_str) != Some(pid) {
                            continue;
                        }
                    }
                    out.push(v);
                    if out.len() >= max_events {
                        out.sort_by_key(|e| e.get("ts").and_then(Value::as_i64).unwrap_or(0));
                        return Ok(out);
                    }
                }
            }
        }
    }
    out.sort_by_key(|e| e.get("ts").and_then(Value::as_i64).unwrap_or(0));
    Ok(out)
}

fn compute_insights_in(root: &Path, project_id: Option<&str>, days: u32) -> Result<InsightsSummary, String> {
    let dates = window_dates(days);
    let events = read_events_for_dates_in(root, &dates, None, project_id, 200_000)?;
    Ok(aggregate_events_for_dates(&events, None, &dates))
}

// ── 复盘候选（proposals）与导出 ───────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InsightProposal {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub project_id: Option<String>,
    pub days: u32,
    pub title: String,
    pub evidence: String,
    pub hypothesis: String,
    pub action_type: String,
    pub priority: String,
    pub effort: String,
    pub suggestion: String,
    pub status: String,
    pub status_note: String,
}

fn review_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string" },
            "evidence": { "type": "string", "description": "引用聚合摘要里的具体数字与指标作为证据" },
            "hypothesis": { "type": "string" },
            "actionType": { "type": "string", "enum": ["rule_update", "capability_gap", "doc_update", "product_backlog"] },
            "priority": { "type": "string", "enum": ["P0", "P1", "P2"] },
            "effort": { "type": "string" },
            "suggestion": { "type": "string", "description": "具体可执行的一条建议（不改代码，仅行动建议）" }
        },
        "required": ["title", "evidence", "hypothesis", "actionType", "priority", "suggestion"]
    })
}

fn proposal_id_valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !id.contains("..")
}

fn parse_json_loose(structured: Option<&Value>, text: &str) -> Option<Value> {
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

fn clean_field(v: &Value, key: &str, fallback: &str, max: usize) -> String {
    let raw = v.get(key).and_then(Value::as_str).unwrap_or("").trim();
    let src = if raw.is_empty() { fallback } else { raw };
    crate::telemetry::redact::redact_text(&crate::autonomy::store::truncate_chars(src, max).0)
}

pub(crate) fn proposal_from_llm_output(
    structured: Option<&Value>,
    text: &str,
    project_id: Option<&str>,
    days: u32,
    now_ms: i64,
) -> Result<InsightProposal, String> {
    let v = parse_json_loose(structured, text).ok_or_else(|| "复盘模型未返回合法 JSON".to_string())?;
    let action_type = match v.get("actionType").and_then(Value::as_str).unwrap_or("") {
        "rule_update" => "rule_update",
        "capability_gap" => "capability_gap",
        "doc_update" => "doc_update",
        _ => "product_backlog",
    };
    let priority = match v.get("priority").and_then(Value::as_str).unwrap_or("") {
        "P0" => "P0",
        "P2" => "P2",
        _ => "P1",
    };

    let title = clean_field(&v, "title", "需求候选：复盘改进建议", 120);
    let evidence = clean_field(&v, "evidence", "近窗口聚合指标显示存在可改进信号（详见聚合摘要）", 500);
    let hypothesis = clean_field(&v, "hypothesis", "现有规则/能力/文档未充分覆盖该场景", 500);
    let suggestion = clean_field(&v, "suggestion", "在规则或能力页人工审阅并补充针对性条目", 800);
    Ok(InsightProposal {
        id: format!("pr_{}", &uuid::Uuid::new_v4().simple().to_string()[..16]),
        created_at: now_ms,
        updated_at: now_ms,
        project_id: project_id.map(str::to_string),
        days,
        title,
        evidence,
        hypothesis,
        action_type: action_type.to_string(),
        priority: priority.to_string(),
        effort: clean_field(&v, "effort", "中", 20),
        suggestion,
        status: "pending".to_string(),
        status_note: String::new(),
    })
}

pub(crate) fn render_proposal_markdown(p: &InsightProposal) -> String {
    let status_label = match p.status.as_str() {
        "adopted" => "已采纳",
        "ignored" => "已忽略",
        "later" => "稍后处理",
        _ => "待处理",
    };
    let mut s = format!(
        "# 需求候选：{}\n- 证据：{}\n- 假设：{}\n- 建议动作：{} — {}\n- 优先级：{} / 工作量：{}\n\n- 提案 ID：{}\n- 创建时间(ms)：{}\n- 状态：{}\n",
        p.title,
        p.evidence,
        p.hypothesis,
        p.action_type,
        p.suggestion,
        p.priority,
        p.effort,
        p.id,
        p.created_at,
        status_label,
    );
    if !p.status_note.is_empty() {
        s.push_str(&format!("- 处理备注：{}\n", p.status_note));
    }
    s
}

fn proposals_dir_in(telemetry_root: &Path) -> PathBuf {
    telemetry_root.join("insights").join("proposals")
}

fn save_proposal_in(telemetry_root: &Path, p: &InsightProposal) -> Result<(), String> {
    if !proposal_id_valid(&p.id) {
        return Err("非法 proposal id".to_string());
    }
    let dir = proposals_dir_in(telemetry_root);
    let base = dir.join(&p.id);
    let json_path = base.with_extension("json");
    let md_path = base.with_extension("md");
    write_json_atomic(&json_path, p)?;
    write_text_atomic(&md_path, &render_proposal_markdown(p))?;
    Ok(())
}

async fn run_llm_review_from_summary(
    summary: &InsightsSummary,
    project_id: Option<String>,
) -> Result<InsightProposal, String> {
    if summary.events_scanned == 0 {
        return Err("所选时间范围内还没有可复盘的事件数据（请先确认已开启 telemetry 并跑过任务）".to_string());
    }
    let model_arg = tokio::task::spawn_blocking(|| {
        let f = crate::model_provider::load_models_internal();
        crate::model_provider::cli_arg_for_model_id(&f.policy.tiers.fast, &f.profiles)
    })
    .await
    .map_err(|e| e.to_string())?;

    let summary_json = serde_json::to_string(summary).map_err(|e| e.to_string())?;
    let prompt = format!(
        "你是研发效能与工具链复盘分析师。下面是一段本机 AI 编程任务的**聚合统计 JSON**（不含会话原文）。\n\
         请只基于这些聚合指标找出最值得人工关注的一个改进机会（如重复错误未沉淀规则、路由纠错偏高、能力审计拒绝率高、模型成功率差异等）。\n\
         只输出结构化 JSON：`evidence` 必须引用摘要中的具体数字，`suggestion` 给一条具体可人工采纳的建议，不要编造摘要之外的数字。\n\n{}",
        crate::autonomy::store::truncate_chars(&summary_json, 14_000).0
    );
    let out = run_headless_assist(HeadlessAssistOpts {
        agent: "claude".to_string(),
        project_path: std::env::temp_dir().to_string_lossy().into_owned(),
        prompt,
        model: model_arg,
        timeout: Duration::from_secs(90),
        json_schema: Some(review_schema()),
        output_json: true,
        max_budget_usd: Some(0.5),
    })
    .await?;
    if out.is_error {
        return Err(format!("复盘模型返回错误：{}", crate::autonomy::store::truncate_chars(&out.text, 120).0));
    }
    let now_ms = chrono::Local::now().timestamp_millis();
    proposal_from_llm_output(out.structured.as_ref(), &out.text, project_id.as_deref(), summary.days, now_ms)
}

static WEEKLY_ATTEMPTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn maybe_schedule_weekly_review(telemetry_root: &Path) {
    if WEEKLY_ATTEMPTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let root = telemetry_root.to_path_buf();
    tauri::async_runtime::spawn(async move {
        let s = crate::app_settings::load_settings_internal();
        if !s.telemetry_weekly_review || !s.telemetry_enabled {
            return;
        }
        let root_c = root.clone();
        let should_run = tokio::task::spawn_blocking(move || -> bool {
            let insights_dir = root_c.join("insights");
            let marker = insights_dir.join(".last-weekly-review");
            let now_ms = chrono::Local::now().timestamp_millis();
            if let Ok(raw) = fs::read_to_string(&marker) {
                if let Ok(last) = raw.trim().parse::<i64>() {
                    if now_ms - last >= 0 && now_ms - last < 7 * 24 * 3600 * 1000 {
                        return false;
                    }
                }
            }
            let _ = crate::autonomy::store::ensure_private_dir(&insights_dir);
            let _ = write_text_atomic(&marker, &now_ms.to_string());
            true
        })
        .await
        .unwrap_or(false);
        if !should_run {
            return;
        }

        let root_c2 = root.clone();
        let summary_res = tokio::task::spawn_blocking(move || compute_insights_in(&root_c2, None, 7)).await;
        let Ok(Ok(summary)) = summary_res else { return };
        if summary.tasks_created == 0 && summary.events_scanned < 5 {
            return;
        }
        if let Ok(mut proposal) = run_llm_review_from_summary(&summary, None).await {
            let root_w = root.clone();
            let _ = tokio::task::spawn_blocking(move || {
                proposal.status_note = "每周自动生成（仅聚合摘要，待人工审阅）".to_string();
                save_proposal_in(&root_w, &proposal)
            })
            .await;
        }
    });
}

// ── Tauri 命令 ────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn telemetry_get_insights(project_id: Option<String>, days: Option<u32>) -> Result<InsightsSummary, String> {
    let root = super::runtime_root();
    let pid = project_id.filter(|s| !s.trim().is_empty());
    tokio::task::spawn_blocking(move || compute_insights_in(&root, pid.as_deref(), days.unwrap_or(7)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn telemetry_run_review(project_id: Option<String>, days: Option<u32>) -> Result<InsightProposal, String> {
    let root = super::runtime_root();
    let pid = project_id.filter(|s| !s.trim().is_empty());
    let days_c = days.unwrap_or(7).clamp(1, 30);
    let root_c = root.clone();
    let pid_c = pid.clone();
    let summary = tokio::task::spawn_blocking(move || compute_insights_in(&root_c, pid_c.as_deref(), days_c))
        .await
        .map_err(|e| e.to_string())??;
    let proposal = run_llm_review_from_summary(&summary, pid).await?;
    let to_save = proposal.clone();
    tokio::task::spawn_blocking(move || save_proposal_in(&root, &to_save))
        .await
        .map_err(|e| e.to_string())??;
    Ok(proposal)
}

#[tauri::command]
pub async fn telemetry_list_proposals(status: Option<String>, limit: Option<u32>) -> Result<Vec<InsightProposal>, String> {
    let root = super::runtime_root();
    tokio::task::spawn_blocking(move || {
        let dir = proposals_dir_in(&root);
        let mut list: Vec<InsightProposal> = Vec::new();
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(item) = serde_json::from_str::<InsightProposal>(&raw) {
                        if status.as_deref().filter(|s| !s.trim().is_empty()).map(|st| item.status == st).unwrap_or(true) {
                            list.push(item);
                        }
                    }
                }
            }
        }
        list.sort_by_key(|p| std::cmp::Reverse(p.created_at));
        list.truncate(limit.unwrap_or(50).min(200) as usize);
        list
    })
    .await
    .map_err(|e| e.to_string())
}

pub(crate) fn apply_proposal_status_in(telemetry_root: &Path, proposal_id: &str, status: &str) -> Result<InsightProposal, String> {
    if !proposal_id_valid(proposal_id) {
        return Err("非法 proposalId".to_string());
    }
    if !matches!(status, "pending" | "adopted" | "ignored" | "later") {
        return Err(format!("非法提案状态：{status}"));
    }
    let path = proposals_dir_in(telemetry_root).join(format!("{proposal_id}.json"));
    let mut p: InsightProposal = crate::autonomy::store::read_json_from(
        &path,
        // 用临时哨兵检测不存在
        InsightProposal {
            id: String::new(),
            created_at: 0,
            updated_at: 0,
            project_id: None,
            days: 0,
            title: String::new(),
            evidence: String::new(),
            hypothesis: String::new(),
            action_type: String::new(),
            priority: String::new(),
            effort: String::new(),
            suggestion: String::new(),
            status: String::new(),
            status_note: String::new(),
        },
    );
    if p.id.is_empty() {
        return Err(format!("找不到提案 {proposal_id}"));
    }

    p.status = status.to_string();
    p.updated_at = chrono::Local::now().timestamp_millis();

    if status == "adopted" {
        // 1. 写 action-backlog.json（只记录建议，绝不改代码/提 PR）
        let backlog_path = telemetry_root.join("insights").join("action-backlog.json");
        let mut backlog: Vec<Value> = crate::autonomy::store::read_json_from(&backlog_path, Vec::new());
        backlog.retain(|v| v.get("proposalId").and_then(Value::as_str) != Some(&p.id));
        backlog.push(json!({
            "proposalId": p.id,
            "title": p.title,
            "actionType": p.action_type,
            "suggestion": p.suggestion,
            "priority": p.priority,
            "projectId": p.project_id,
            "adoptedAt": p.updated_at,
            "done": false,
        }));
        if backlog.len() > 200 {
            let extra = backlog.len() - 200;
            backlog.drain(0..extra);
        }
        write_json_atomic(&backlog_path, &backlog)?;

        p.status_note = "已采纳并写入洞察行动待办（insights/action-backlog.json），未自动修改代码".to_string();

        // 2. rule_update 类额外生成 proposed 规则候选（risk=medium 保证不直接 active）
        if p.action_type == "rule_update" {
            let scope = if p.project_id.is_some() { "project" } else { "global" };
            let mut kw: String = p.title.chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_').take(20).collect();
            if kw.chars().count() < 2 {
                kw = "复盘改进".to_string();
            }
            let input = crate::autonomy::rules::RuleCandidateInput {
                title: Some(crate::autonomy::store::truncate_chars(&p.title, 60).0),
                statement: crate::autonomy::store::truncate_chars(&p.suggestion, 200).0,
                kind: "process".to_string(),
                triggers: vec![crate::autonomy::rules::RuleTrigger { kind: "keyword".into(), value: kw }],
                scope: Some(scope.to_string()),
                project_id: if scope == "global" { None } else { p.project_id.clone() },
                category: None,
                rationale: format!("来自洞察复盘提案 {}（用户手动采纳，仍需规则页确认）", p.id),
                risk: Some("medium".to_string()),
                evidence: None,
                confidence: Some(0.6),
                conflicts_with: None,
            };
            let ids = crate::autonomy::rules::consider_candidates_production(
                &[input],
                p.project_id.as_deref().unwrap_or("global"),
            );
            if !ids.is_empty() {
                p.status_note = format!("已写入洞察待办，并生成 {} 条「待确认」规则候选（需在规则页确认后才生效）", ids.len());
            } else {
                p.status_note = "已写入洞察待办（规则候选未生成：规则捕获开关可能已关闭）".to_string();
            }
        }
        super::emit(
            "feedback.ui",
            None,
            p.project_id.as_deref(),
            None,
            "user",
            json!({ "target": "insight", "targetId": p.id, "rating": "up", "note": "proposal_adopted" }),
        );
    } else if status == "ignored" {
        p.status_note = "用户已忽略".to_string();
        super::emit(
            "feedback.ui",
            None,
            p.project_id.as_deref(),
            None,
            "user",
            json!({ "target": "insight", "targetId": p.id, "rating": "down", "note": "proposal_ignored" }),
        );
    } else if status == "later" {
        p.status_note = "标记稍后处理".to_string();
    }

    save_proposal_in(telemetry_root, &p)?;
    Ok(p)
}

#[tauri::command]
pub async fn telemetry_set_proposal_status(proposal_id: String, status: String) -> Result<InsightProposal, String> {
    let root = super::runtime_root();
    tokio::task::spawn_blocking(move || apply_proposal_status_in(&root, &proposal_id, &status))
        .await
        .map_err(|e| e.to_string())?
}

pub(crate) fn export_telemetry_in(
    root: &Path,
    range_days: Option<u32>,
    domains: Option<Vec<String>>,
    project_id: Option<&str>,
    format: &str,
) -> Result<Value, String> {
    if !matches!(format, "jsonl" | "md") {
        return Err(format!("非法导出格式：{format}（仅支持 jsonl | md）"));
    }
    let valid_domains = validate_domains(domains.as_ref())?;
    let days = range_days.unwrap_or(7).clamp(1, 30);
    let dates = window_dates(days);
    let events = read_events_for_dates_in(root, &dates, valid_domains.as_ref(), project_id, 200_000)?;

    let exports_dir = root.join("exports");
    crate::autonomy::store::ensure_private_dir(&exports_dir)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];

    let (path, bytes, count) = if format == "jsonl" {
        let mut buf = String::new();
        for e in &events {
            let mut line = serde_json::to_string(e).map_err(|e| e.to_string())?;
            line.push('\n');
            buf.push_str(&line);
        }
        let p = exports_dir.join(format!("{stamp}-{suffix}.jsonl"));
        write_text_atomic(&p, &buf)?;
        (p, buf.len(), events.len())
    } else {
        let summary = aggregate_events_for_dates(&events, None, &dates);
        let md = render_insights_markdown(&summary);
        let p = exports_dir.join(format!("{stamp}-{suffix}.md"));
        write_text_atomic(&p, &md)?;
        (p, md.len(), events.len())
    };

    Ok(json!({
        "path": path.to_string_lossy(),
        "count": count,
        "bytes": bytes,
        "format": format,
    }))
}

fn render_insights_markdown(s: &InsightsSummary) -> String {
    let mut models_md = String::new();
    for m in &s.models {
        models_md.push_str(&format!("| {} | {} | {} | {} |\n", m.model_id, m.routed, m.done, m.failed));
    }
    format!(
        "# Nezha Telemetry 聚合导出报告\n\n- 范围：{} ~ {}（{} 天）\n- 项目过滤：{}\n- 扫描事件数：{}\n\n## 任务与质量\n\n| 指标 | 值 |\n|---|---|\n| 新建任务 | {} |\n| 完成 / 失败 / 取消 | {} / {} / {} |\n| 完成率 | {:.1}% |\n| 平均耗时（ms） | {} |\n| 用户纠正 / 重复提问 | {} / {} |\n| 路由决策数 / 纠正数 / 准确率 | {} / {} / {:.1}% |\n\n## 模型表现（A/B 参考）\n\n| 模型 | 路由次数 | 完成 | 失败 |\n|---|---|---|---|\n{}\n",
        s.date_from,
        s.date_to,
        s.days,
        s.project_id.as_deref().unwrap_or("全部"),
        s.events_scanned,
        s.tasks_created,
        s.tasks_done,
        s.tasks_failed,
        s.tasks_cancelled,
        s.completion_rate * 100.0,
        s.avg_duration_ms,
        s.corrections,
        s.reasks,
        s.route_decisions,
        s.route_corrections,
        s.route_accuracy_rate * 100.0,
        models_md
    )
}

#[tauri::command]
pub async fn telemetry_export(
    range_days: Option<u32>,
    domains: Option<Vec<String>>,
    project_id: Option<String>,
    format: Option<String>,
) -> Result<Value, String> {
    let root = super::runtime_root();
    tokio::task::spawn_blocking(move || {
        export_telemetry_in(
            &root,
            range_days,
            domains,
            project_id.as_deref().filter(|s| !s.trim().is_empty()),
            format.as_deref().unwrap_or("jsonl"),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;
    use crate::telemetry::build_envelope;

    fn env(kind: &str, task_id: Option<&str>, project_id: Option<&str>, data: Value, ts: i64) -> Value {
        build_envelope(kind, task_id, project_id, None, "test", data, ts, true, true, None).unwrap().unwrap()
    }

    #[test]
    fn aggregate_matches_hand_count_and_project_filter() {
        let dates = vec!["2026-12-25".to_string()];
        let target_day = chrono::NaiveDate::parse_from_str("2026-12-25", "%Y-%m-%d").unwrap();
        let base_ts = target_day.and_hms_opt(12, 0, 0).unwrap().and_local_timezone(chrono::Local).single().unwrap().timestamp_millis();

        let mut events = vec![
            env("task.created", Some("t1"), Some("p1"), json!({"source":"manual","agent":"claude","permissionMode":"ask","modelId":"deepseek-a"}), 0),
            env("model.routed", Some("t1"), Some("p1"), json!({"reason":"difficulty_auto","modelId":"deepseek-a","modelTier":"fast"}), 0),
            env("task.finished", Some("t1"), Some("p1"), json!({"status":"done","durationMs":2000,"turns":4}), 0),
            env("task.created", Some("t2"), Some("p1"), json!({"source":"dispatcher","agent":"claude","permissionMode":"ask"}), 0),
            env("model.routed", Some("t2"), Some("p1"), json!({"reason":"explicit","modelId":"kimi-b","modelTier":"deep"}), 0),
            env("task.finished", Some("t2"), Some("p1"), json!({"status":"failed","durationMs":4000,"turns":8,"errorSignature":"es_abc"}), 0),
            env("routing.decision", None, Some("p1"), json!({"requestId":"r1","chosenAction":"create_new","confidence":0.9,"outcome":"auto"}), 0),
            env("routing.decision", None, Some("p1"), json!({"requestId":"r2","chosenAction":"clarify","confidence":0.4,"outcome":"confirm"}), 0),
            env("routing.feedback", None, Some("p1"), json!({"requestId":"r1","correction":"reassign"}), 0),
            env("rule.injected", Some("t1"), Some("p1"), json!({"ruleIds":["r_x"],"chars":120}), 0),
            env("doc.updated", None, Some("p1"), json!({"files":["README.md","docs/a.md"]}), 0),
            env("capability.audited", None, Some("p1"), json!({"capabilityKey":"skill:x","verdict":"reject"}), 0),
            env("capability.audited", None, Some("p1"), json!({"capabilityKey":"skill:y","verdict":"pass"}), 0),
            // p2 的 2 条（在 p1 过滤下排除）
            env("task.created", Some("t9"), Some("p2"), json!({"source":"manual","agent":"claude","permissionMode":"ask"}), 0),
            env("task.finished", Some("t9"), Some("p2"), json!({"status":"done"}), 0),
            // 未登记 kind 的脏行（无任何 projectId，两种查询下都不计入）
            json!({"kind":"unknown.kind","ts":0,"data":{"status":"done"}}),
        ];
        for (i, e) in events.iter_mut().enumerate() {
            if let Some(obj) = e.as_object_mut() {
                obj.insert("ts".into(), json!(base_ts + i as i64 * 1000));
            }
        }

        // p1 手算：前 13 条全部属于 p1 → events_scanned=13
        let s = aggregate_events_for_dates(&events, Some("p1"), &dates);
        assert_eq!(s.events_scanned, 13);
        assert_eq!((s.tasks_created, s.tasks_done, s.tasks_failed, s.tasks_cancelled), (2, 1, 1, 0));
        assert_eq!(s.completion_rate, 0.5);
        assert_eq!(s.avg_duration_ms, 3000);
        assert_eq!(s.avg_turns, 6.0);
        assert_eq!((s.route_decisions, s.route_auto, s.route_confirm, s.route_corrections), (2, 1, 1, 1));
        assert_eq!(s.route_accuracy_rate, 0.5);
        assert_eq!(s.models.len(), 2);
        assert_eq!(s.models[0].model_id, "deepseek-a");
        assert_eq!((s.models[0].routed, s.models[0].done, s.models[0].failed), (1, 1, 0));
        assert_eq!(s.models[1].model_id, "kimi-b");
        assert_eq!((s.models[1].routed, s.models[1].done, s.models[1].failed), (1, 0, 1));
        assert_eq!(s.by_tier_routed.get("fast"), Some(&1));
        assert_eq!(s.by_tier_routed.get("deep"), Some(&1));
        assert_eq!(s.rules_injected, 1);
        assert_eq!(s.docs_updated_files, 2);
        assert_eq!(s.cap_audited, 2);
        assert_eq!(s.cap_rejected, 1);
        assert_eq!(s.top_errors, vec![InsightErrorCount { signature: "es_abc".to_string(), count: 1 }]);
        assert_eq!(s.daily.len(), 1);
        assert_eq!((s.daily[0].created, s.daily[0].done, s.daily[0].failed), (2, 1, 1));

        // 不过滤项目：16 条减去 1 条未登记 kind = 15 条；tasks_created = 2(p1)+1(p2) = 3，done = 2
        let all = aggregate_events_for_dates(&events, None, &dates);
        assert_eq!(all.events_scanned, 15);
        assert_eq!((all.tasks_created, all.tasks_done), (3, 2));

        // 空窗口：分母为 0 不 panic，完成率与路由准确率有定义
        let empty = aggregate_events_for_dates(&[], None, &dates);
        assert_eq!(empty.events_scanned, 0);
        assert_eq!(empty.completion_rate, 0.0);
    }

    #[test]
    fn proposal_parse_and_markdown_and_status_transitions_in_temp_dir() {
        let now = chrono::Local::now().timestamp_millis();
        let out = proposal_from_llm_output(
            Some(&json!({
                "title": "  重复构建失败需要一键重试提示  ",
                "evidence": "近 7 天 es_abc 出现 5 次",
                "hypothesis": "缺少命令模板",
                "actionType": "rule_update",
                "priority": "P1",
                "effort": "小",
                "suggestion": "沉淀构建失败先检查临时 outDir 的规则"
            })),
            "",
            Some("p1"),
            7,
            now,
        )
        .unwrap();
        let pid = out.id.clone();
        assert!(proposal_id_valid(&pid));

        let tmp = temp_dir("insights-proposals");
        save_proposal_in(&tmp.path, &out).unwrap();
        let list_ok = proposal_id_valid(&pid);
        assert!(list_ok);

        // 读取文件存在
        let p_json = tmp.path.join("insights").join("proposals").join(format!("{pid}.json"));
        assert!(p_json.is_file());
        let md_raw = fs::read_to_string(tmp.path.join("insights").join("proposals").join(format!("{pid}.md"))).unwrap();
        assert!(md_raw.contains("# 需求候选：重复构建失败需要一键重试提示"));
        assert!(md_raw.contains("证据：近 7 天 es_abc 出现 5 次"));

        // 忽略与采纳（rule_update 会调 consider_candidates_production -> 走真实 autonomy_root，在单测中避免真实目录写入，只测非 rule_update 的 adopted/ignored/later）
        let mut p_nonrule = out.clone();
        p_nonrule.id = "pr_test_nonrule".into();
        p_nonrule.action_type = "product_backlog".into();
        save_proposal_in(&tmp.path, &p_nonrule).unwrap();
        let adopted = apply_proposal_status_in(&tmp.path, "pr_test_nonrule", "adopted").unwrap();
        assert_eq!(adopted.status, "adopted");
        let backlog_raw = fs::read_to_string(tmp.path.join("insights").join("action-backlog.json")).unwrap();
        assert!(backlog_raw.contains("pr_test_nonrule"));

        let later = apply_proposal_status_in(&tmp.path, &pid, "later").unwrap();
        assert_eq!(later.status, "later");
        assert!(apply_proposal_status_in(&tmp.path, &pid, "bogus_status").is_err());
        assert!(apply_proposal_status_in(&tmp.path, "../escape", "ignored").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn export_jsonl_and_md_writes_0600_files_into_temp_root() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = temp_dir("insights-export");
        let today = writer::today_local().format("%Y-%m-%d").to_string();
        let ev_dir = tmp.path.join("events").join("task");
        fs::create_dir_all(&ev_dir).unwrap();
        let line1 = env("task.created", Some("t1"), Some("p1"), json!({"source":"manual","agent":"claude","permissionMode":"ask"}), 1000);
        let line2 = env("task.finished", Some("t1"), Some("p1"), json!({"status":"done"}), 2000);
        fs::write(
            ev_dir.join(format!("{today}.jsonl")),
            format!("{}\n{}\nnot-json-line\n", line1, line2),
        )
        .unwrap();

        let r_jsonl = export_telemetry_in(&tmp.path, Some(1), None, Some("p1"), "jsonl").unwrap();
        let p1 = PathBuf::from(r_jsonl["path"].as_str().unwrap());
        assert_eq!(r_jsonl["count"], json!(2));
        assert!(p1.starts_with(&tmp.path.join("exports")));
        assert_eq!(fs::metadata(&p1).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&p1).unwrap().lines().count(), 2);

        let r_md = export_telemetry_in(&tmp.path, Some(1), None, None, "md").unwrap();
        assert_eq!(r_md["format"], json!("md"));
        assert!(fs::read_to_string(r_md["path"].as_str().unwrap()).unwrap().contains("Nezha Telemetry 聚合导出报告"));

        assert!(export_telemetry_in(&tmp.path, Some(1), Some(vec!["bad_domain".into()]), None, "jsonl").is_err());
        assert!(export_telemetry_in(&tmp.path, Some(1), None, None, "csv").is_err());
    }
}
