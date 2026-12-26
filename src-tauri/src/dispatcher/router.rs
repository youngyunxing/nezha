//! Router LLM prompt、JSON Schema 与输出解析防编造（解析为纯函数，不调模型也能全量单测）。

use std::collections::HashSet;

use serde_json::{json, Value};

use crate::autonomy::store::truncate_chars;

use super::index::{sanitize_snippet, ScoredCard};
use super::types::{DispatchFollowupContext, VALID_ACTIONS};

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
        "required": ["action", "confidence", "reason", "difficulty", "taskName"]
    })
}

/// 构造紧凑 Router prompt：候选编号 + 真实状态 + 意图摘要，项目列表供 create_new 选 projectId。
pub(crate) fn build_router_prompt(
    user_input: &str,
    candidates: &[ScoredCard],
    projects: &[(String, String)],
    context_project_id: Option<&str>,
    followup: Option<&DispatchFollowupContext>,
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
         reason 用一句简短中文解释理由；difficulty 必填 1~5 整数（1 极简命令/问答，2 小改，3 常规功能或排查，4 复杂跨模块/方案设计，5 架构级重构；评估需求实现难度，选已有会话时也要给）；\
         taskName 必填字符串（仅 create_new 给 8~20 字概括短标题，其余动作统一填空字符串 \"\"）。\n\n",
    );
    // 静态指令在前、动态候选居中、用户输入放末尾：保持前缀稳定以命中服务端 KV cache 降延迟。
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
    prompt.push_str("\n【候选已有会话（按相关度排序，最多列前 8 个）】\n");
    if candidates.is_empty() {
        prompt.push_str("（无相关已有会话候选）\n");
    }
    // 只把 top 8 最相关候选送给 LLM（实测 20 条×3 意图会造成约 10KB 中文输入，直接拉高 prefill 延迟）；
    // 策略层 GateParams.candidates 仍保留完整召回集，parse/gate 防编造校验不受影响。
    let mut budget_left = 4500usize;
    for (idx, sc) in candidates.iter().take(8).enumerate() {
        let c = &sc.card;
        let intents = c
            .recent_user_intents
            .iter()
            .take(2)
            .map(|s| sanitize_snippet(s, 40))
            .collect::<Vec<_>>()
            .join(" / ");
        let line = format!(
            "{}. taskId={} | projectId={} | 标题={} | 状态={} processAlive={} | 最近意图={}\n",
            idx + 1,
            c.task_id,
            c.project_id,
            sanitize_snippet(&c.title, 36),
            c.status,
            c.process_alive,
            intents
        );
        if budget_left < line.len() {
            break;
        }
        budget_left -= line.len();
        prompt.push_str(&line);
    }
    if let Some(f) = followup.filter(|f| !f.last_prompt.trim().is_empty()) {
        let mins = (f.elapsed_ms.max(0) / 60_000).max(1);
        let lp = sanitize_snippet(&f.last_prompt, 160);
        prompt.push_str(&format!("\n【本聊天上一条上下文（仅用于判断是否承接上一条）】\n- 用户上一条输入：「{lp}」（约 {mins} 分钟前）\n"));
        if let Some(ltid) = f.last_task_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let lt = sanitize_snippet(&f.last_task_title, 40);
            prompt.push_str(&format!("- 上一条目标会话：「{lt}」，taskId={ltid}\n"));
            prompt.push_str(
                "关联判断规则：若【用户本次需求】是对上面上一条的**追问、补充、修改意见、解释要求或继续**（哪怕很短、带指代如「那个」「那…呢」「为什么」「改成…」「再…」），且属于同一件事：请选 continue_active 或 resume_inactive（按该会话 processAlive），taskId 用上面的上一条 taskId，confidence 给 0.92~0.98；若【用户本次需求】是**新话题、独立新需求、明确指定别的会话/项目/新建**，或与上一条**没有实质关联**：不要勉强粘上一条，正常选择其他目标或 create_new。\n",
            );
        }
    }
    prompt.push_str(&format!("\n【用户本次需求】\n{input_short}\n"));
    prompt
}

/// 兼容 LLM 偶发把整数难度写成 `2.0` 或 `"2"` 的情况（越界与非整数一律 None 交给本地启发式兜底）。
fn parse_difficulty_value(v: &Value) -> Option<u32> {
    let raw: Option<u64> = if let Some(n) = v.as_u64() {
        Some(n)
    } else if let Some(f) = v.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0 && *f >= 1.0 && *f <= 5.0) {
        Some(f as u64)
    } else if let Some(s) = v.as_str() {
        s.trim().parse::<u64>().ok()
    } else {
        None
    };
    raw.filter(|d| (1..=5).contains(d)).map(|d| d as u32)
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
    let difficulty = val.get("difficulty").and_then(parse_difficulty_value);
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
        let prompt = build_router_prompt(&"需求内容".repeat(2000), &scored(), &projects, Some("p1"), None);
        assert!(prompt.contains("用户当前正在项目「nezha」"));
        assert!(prompt.contains("taskId=t-login") && prompt.contains("taskId=t-backtest"));
        assert!(prompt.contains("状态=idle") && prompt.contains("processAlive=true"));
        assert!(prompt.contains("p1：nezha"));
        assert!(prompt.chars().count() < 14000, "prompt bounded under budget, got {}", prompt.chars().count());
    }

    #[test]
    fn router_prompt_followup_block_appears_only_with_context_and_states_both_rules() {
        let projects = vec![("p1".to_string(), "JQuanStrategy".to_string())];
        let none_p = build_router_prompt("那二级呢", &scored(), &projects, Some("p1"), None);
        assert!(!none_p.contains("本聊天上一条上下文"));

        let fc = DispatchFollowupContext {
            last_prompt: "期权一级超跌会发飞书通知吗".into(),
            last_task_id: Some("t-login".into()),
            last_task_title: "期权辅助面板".into(),
            elapsed_ms: 120_000,
        };
        let p = build_router_prompt("那二级超跌呢？", &scored(), &projects, Some("p1"), Some(&fc));
        assert!(p.contains("本聊天上一条上下文") && p.contains("期权一级超跌会发飞书通知吗"));
        assert!(p.contains("taskId=t-login") && p.contains("上一条目标会话"));
        assert!(p.contains("没有实质关联") && p.contains("create_new"));
    }

    #[test]
    fn router_schema_requires_difficulty_and_task_name_and_prompt_caps_at_8_candidates() {
        let schema = route_schema();
        let required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        for k in ["action", "confidence", "reason", "difficulty", "taskName"] {
            assert!(required.contains(&k), "schema required missing {k}");
        }
        // 生成 20 个长意图候选：prompt 只出现前 8 个且整体更紧凑
        let many: Vec<ScoredCard> = (0..20)
            .map(|i| {
                let mut c = card(&format!("task-{i}"), "p1", &format!("标题{i}").repeat(10));
                c.recent_user_intents = vec!["意图甲".repeat(30), "意图乙".repeat(30), "意图丙".repeat(30)];
                ScoredCard { card: c, score: 20.0 - i as f64, reason: "召回".into() }
            })
            .collect();
        let projects = vec![("p1".to_string(), "JQuanStrategy".to_string())];
        let p = build_router_prompt("接着改二级超跌提醒", &many, &projects, Some("p1"), None);
        assert!(p.contains("taskId=task-0") && p.contains("taskId=task-7"));
        assert!(!p.contains("taskId=task-8"), "prompt 不应塞入第 9 个候选");
        assert!(!p.contains("意图丙"), "每条候选最多带 2 条意图");
        assert!(p.contains("difficulty 必填 1~5") && p.contains("taskName 必填字符串"));
        assert!(p.chars().count() < 4500, "压缩后 prompt 字符数应远小于旧版万字符，实际 {}", p.chars().count());
    }

    #[test]
    fn parse_difficulty_accepts_float_string_and_rejects_out_of_range() {
        let projects: HashSet<String> = ["p1".to_string()].into_iter().collect();
        for (raw, expect) in [
            (json!(4), Some(4)),
            (json!(3.0), Some(3)),
            (json!(" 2 "), Some(2)),
            (json!(0), None),
            (json!(7), None),
            (json!(2.5), None),
            (json!("abc"), None),
        ] {
            let out = parse_llm_route_json(
                Some(&json!({"action":"create_new","confidence":0.9,"reason":"r","difficulty":raw,"taskName":"短标题"})),
                "",
                &scored(),
                &projects,
            )
            .unwrap();
            assert_eq!(out.difficulty, expect, "difficulty input {raw}");
        }
        let empty_name = parse_llm_route_json(
            Some(&json!({"action":"continue_active","confidence":0.9,"reason":"r","difficulty":2,"taskName":"  "})),
            "",
            &scored(),
            &projects,
        )
        .unwrap();
        assert_eq!(empty_name.task_name, None, "空 taskName 归一为 None");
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
