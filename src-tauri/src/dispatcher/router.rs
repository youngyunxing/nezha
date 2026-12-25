//! Router LLM prompt、JSON Schema 与输出解析防编造（解析为纯函数，不调模型也能全量单测）。

use std::collections::HashSet;

use serde_json::{json, Value};

use crate::autonomy::store::truncate_chars;

use super::index::{sanitize_snippet, ScoredCard};
use super::types::VALID_ACTIONS;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LlmRouteOut {
    pub action: String,
    pub task_id: Option<String>,
    pub project_id: Option<String>,
    pub confidence: f64,
    pub reason: String,
    pub task_name: Option<String>,
    pub difficulty: Option<u32>,
    pub risk: Option<String>,
}

pub(crate) fn route_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "action": { "type": "string", "enum": VALID_ACTIONS },
            "taskId": { "type": "string" },
            "projectId": { "type": "string" },
            "confidence": { "type": "number", "minimum": 0, "maximum": 1 },
            "reason": { "type": "string" },
            "taskName": { "type": "string" },
            "difficulty": { "type": "integer", "minimum": 1, "maximum": 5 },
            "risk": { "type": "string", "enum": ["low", "medium", "high"] }
        },
        "required": ["action", "confidence", "reason"]
    })
}

/// 构造紧凑 Router prompt：候选编号 + 真实状态 + 意图摘要，项目列表供 create_new 选 projectId。
pub(crate) fn build_router_prompt(
    user_input: &str,
    candidates: &[ScoredCard],
    projects: &[(String, String)],
    context_project_id: Option<&str>,
) -> String {
    let (input_short, _) = truncate_chars(user_input, 2000);
    let mut prompt = String::from(
        "你是 Nezha 的会话路由判断器（只判断路由，不执行任何操作、不调用工具）。\n\
         判断用户的新需求应该：\n\
         - continue_active：交给一个已活着的相关会话继续（taskId 必须来自候选）；\n\
         - resume_inactive：唤醒一个休眠但主题相关的会话继续做（taskId 必须来自候选）；\n\
         - fork：仅当用户明确想从某个已有会话分叉出新分支时（taskId 必须来自候选，执行前仍需用户确认）；\n\
         - create_new：没有合适的已有会话，新建任务（projectId 必须来自下方项目列表）；\n\
         - clarify：有 2 个及以上可能目标分不清，或缺少关键信息，需要用户确认。\n\
         注意：不要编造 taskId / projectId，不要输出任何模型名称字段；confidence 填 0~1 的小数表示你对目标判断的把握；\
         reason 用一句简短中文解释理由。\n\n",
    );
    prompt.push_str("【项目列表（id → 名称）】\n");
    for (id, name) in projects.iter().take(20) {
        prompt.push_str(&format!("- {id}：{}\n", sanitize_snippet(name, 40)));
    }
    if let Some(cpid) = context_project_id {
        if let Some((id, name)) = projects.iter().find(|(id, _)| id == cpid) {
            prompt.push_str(&format!(
                "（用户当前正在项目「{}」（id={}）中输入；需求没指明其他项目时可优先选它，需求明确属于其他项目时必须选其他项目的 id）\n",
                sanitize_snippet(name, 40),
                id
            ));
        }
    }
    prompt.push_str("\n【候选已有会话（按相关度排序）】\n");
    if candidates.is_empty() {
        prompt.push_str("（无相关已有会话候选）\n");
    }
    let mut budget_left = 9000usize;
    for (idx, sc) in candidates.iter().take(20).enumerate() {
        let c = &sc.card;
        let intents = c
            .recent_user_intents
            .iter()
            .take(3)
            .map(|s| sanitize_snippet(s, 60))
            .collect::<Vec<_>>()
            .join(" / ");
        let line = format!(
            "{}. taskId={} | projectId={} | 标题={} | 状态={} processAlive={} | 召回={}({:.0}) | 最近意图={}\n",
            idx + 1,
            c.task_id,
            c.project_id,
            sanitize_snippet(&c.title, 50),
            c.status,
            c.process_alive,
            sanitize_snippet(&sc.reason, 20),
            sc.score,
            intents
        );
        if budget_left < line.len() {
            break;
        }
        budget_left -= line.len();
        prompt.push_str(&line);
    }
    prompt.push_str(&format!("\n【用户本次需求】\n{input_short}\n"));
    prompt
}

fn extract_tagged_json(text: &str) -> Option<Value> {
    const OPEN: &str = "<ROUTE>";
    const CLOSE: &str = "</ROUTE>";
    let close_pos = text.rfind(CLOSE)?;
    let open_pos = text[..close_pos].rfind(OPEN)? + OPEN.len();
    serde_json::from_str::<Value>(text[open_pos..close_pos].trim()).ok()
}

/// 解析并清洗 LLM 输出（纯函数）：
/// - action 必须白名单；taskId 必须在候选内（编造的一律置 None）；projectId 以候选归属项目为准或须在已知项目列表；
/// - 只提取白名单字段（schema 中根本没有模型字段，即使 LLM 多输出 modelId 也会被忽略）；
/// - 支持 structured_output、result 文本 JSON 与 `<ROUTE>` 标签三种形态。
pub(crate) fn parse_llm_route_json(
    structured: Option<&Value>,
    text: &str,
    candidates: &[ScoredCard],
    known_project_ids: &HashSet<String>,
) -> Result<LlmRouteOut, String> {
    let val = structured
        .cloned()
        .filter(Value::is_object)
        .or_else(|| serde_json::from_str::<Value>(text.trim()).ok().filter(Value::is_object))
        .or_else(|| extract_tagged_json(text))
        .ok_or_else(|| "router output is not valid JSON object".to_string())?;

    let action = val
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !VALID_ACTIONS.contains(&action.as_str()) {
        return Err(format!("router action not in whitelist: {action:?}"));
    }

    let raw_conf = val.get("confidence").and_then(Value::as_f64).unwrap_or(0.0);
    let confidence = if raw_conf.is_finite() { raw_conf.clamp(0.0, 1.0) } else { 0.0 };
    let reason_raw = val.get("reason").and_then(Value::as_str).unwrap_or("");
    let reason = if reason_raw.trim().is_empty() {
        "模型路由判断".to_string()
    } else {
        sanitize_snippet(reason_raw, 200)
    };

    let candidate_for_task = |tid: &str| candidates.iter().find(|c| c.card.task_id == tid);

    let task_id = val
        .get("taskId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && candidate_for_task(s).is_some())
        .map(str::to_string);

    let mut project_id: Option<String> = None;
    if let Some(tid) = task_id.as_deref() {
        if let Some(sc) = candidate_for_task(tid) {
            // 任务的归属项目以候选事实为准，纠正 LLM 可能的搭配错误
            project_id = Some(sc.card.project_id.clone());
        }
    } else if let Some(pid) = val.get("projectId").and_then(Value::as_str).map(str::trim) {
        if known_project_ids.contains(pid) {
            project_id = Some(pid.to_string());
        }
    }

    let task_name = val
        .get("taskName")
        .and_then(Value::as_str)
        .map(|s| sanitize_snippet(s, 120))
        .filter(|s| !s.is_empty());
    let difficulty = val
        .get("difficulty")
        .and_then(Value::as_u64)
        .filter(|d| (1..=5).contains(d))
        .map(|d| d as u32);
    let risk = val
        .get("risk")
        .and_then(Value::as_str)
        .filter(|r| matches!(*r, "low" | "medium" | "high"))
        .map(str::to_string);

    Ok(LlmRouteOut {
        action,
        task_id,
        project_id,
        confidence,
        reason,
        task_name,
        difficulty,
        risk,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatcher::index::SessionCard;

    fn card(task_id: &str, project_id: &str, title: &str) -> SessionCard {
        SessionCard {
            task_id: task_id.into(),
            project_id: project_id.into(),
            title: title.into(),
            status: "idle".into(),
            process_alive: true,
            last_active_at: 100,
            first_prompt: None,
            recent_user_intents: vec!["登录问题排查".into()],
            last_assistant_digest: None,
            keywords: vec!["登录".into()],
            touched_files: vec![],
            turn_count: 2,
            claude_session_id: Some("s1".into()),
            claude_session_path: Some("/tmp/s1.jsonl".into()),
        }
    }

    fn scored() -> Vec<ScoredCard> {
        vec![
            ScoredCard { card: card("t-login", "p1", "登录修复"), score: 20.0, reason: "命中标题".into() },
            ScoredCard { card: card("t-backtest", "p1", "ETF 回测"), score: 10.0, reason: "命中标题".into() },
        ]
    }

    #[test]
    fn router_prompt_contains_candidates_status_and_budgeted_input() {
        let projects = vec![("p1".to_string(), "nezha".to_string())];
        let prompt = build_router_prompt(&"需求内容".repeat(2000), &scored(), &projects, Some("p1"));
        assert!(prompt.contains("用户当前正在项目「nezha」"));
        assert!(prompt.contains("taskId=t-login") && prompt.contains("taskId=t-backtest"));
        assert!(prompt.contains("状态=idle") && prompt.contains("processAlive=true"));
        assert!(prompt.contains("p1：nezha"));
        assert!(prompt.chars().count() < 14000, "prompt bounded under budget, got {}", prompt.chars().count());
    }

    #[test]
    fn parse_valid_structured_json_and_tagged_fallback() {
        let projects: HashSet<String> = ["p1".to_string(), "p2".to_string()].into_iter().collect();
        let structured = json!({
            "action": "continue_active", "taskId": "t-login", "projectId": "p1",
            "confidence": 0.93, "reason": "就是刚才那个登录任务", "difficulty": 2, "risk": "low"
        });
        let out = parse_llm_route_json(Some(&structured), "", &scored(), &projects).unwrap();
        assert_eq!(out.action, "continue_active");
        assert_eq!(out.task_id.as_deref(), Some("t-login"));
        assert_eq!(out.confidence, 0.93);

        let tagged = "解释文字 <ROUTE>{\"action\":\"create_new\",\"projectId\":\"p2\",\"confidence\":0.88,\"reason\":\"全新话题\"}</ROUTE>";
        let out2 = parse_llm_route_json(None, tagged, &scored(), &projects).unwrap();
        assert_eq!(out2.action, "create_new");
        assert_eq!(out2.project_id.as_deref(), Some("p2"));
        assert_eq!(out2.task_id, None);
    }

    #[test]
    fn rejects_invalid_action_and_strips_fabricated_ids_and_model_fields() {
        let projects: HashSet<String> = ["p1".to_string()].into_iter().collect();
        assert!(parse_llm_route_json(
            Some(&json!({"action":"launch_nuke","confidence":1.0,"reason":"x"})),
            "",
            &scored(),
            &projects
        )
        .is_err());
        assert!(parse_llm_route_json(None, "not json at all", &scored(), &projects).is_err());

        let out = parse_llm_route_json(
            Some(&json!({
                "action": "continue_active", "taskId": "nonexistent-task-id", "projectId": "p999-unknown",
                "modelId": "evil-self-chosen-model", "model": "gpt-whatever",
                "confidence": 0.99, "reason": "test"
            })),
            "",
            &scored(),
            &projects,
        )
        .unwrap();
        assert_eq!(out.task_id, None, "fabricated taskId stripped");
        assert_eq!(out.project_id, None, "unknown projectId stripped");
        assert!(!format!("{out:?}").contains("evil-self-chosen-model"));

        // 候选里 taskId 与 projectId 搭配错时，以候选事实 project_id 为准
        let fixed = parse_llm_route_json(
            Some(&json!({"action":"continue_active","taskId":"t-login","projectId":"p2","confidence":0.9,"reason":"ok"})),
            "",
            &scored(),
            &HashSet::from(["p1".to_string(), "p2".to_string()]),
        )
        .unwrap();
        assert_eq!(fixed.project_id.as_deref(), Some("p1"));
    }
}
