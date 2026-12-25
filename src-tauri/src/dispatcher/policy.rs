//! Dispatcher 置信门控与真实状态映射（纯函数；门控规则只在这一处实现，显式/Sticky/LLM 共用同一内核）。

use std::collections::HashSet;

use serde_json::Value;

use super::explicit::ExplicitParse;
use super::index::{sanitize_snippet, ScoredCard, SessionCard};
use super::router::LlmRouteOut;
use super::types::{
    RouteCandidate, RouteDecision, ACT_CLARIFY, ACT_CONTINUE, ACT_FORK, ACT_NEW, ACT_RESUME,
};

pub(crate) const AUTO_CONFIDENCE: f64 = 0.85;

pub(crate) struct GateParams<'a> {
    pub explicit: &'a ExplicitParse,
    pub explicit_project_id: Option<String>,
    pub context_project_id: Option<String>,
    pub model_tier: Option<String>,
    pub model_id: Option<String>,
    pub candidates: &'a [ScoredCard],
    pub all_cards: &'a [SessionCard],
    pub known_project_ids: &'a HashSet<String>,
    pub trusted_project_ids: &'a HashSet<String>,
}

/// 根据真实 `status` 与 `processAlive` 决定可执行动作（不信任 LLM 动作名与状态不符的判断）。
/// 返回 `None` 表示不可自动触发：`interrupted` 但 `process_alive=true`（需重连防双进程）或 `cancelled`。
pub(crate) fn action_for_status(status: &str, process_alive: bool) -> Option<&'static str> {
    match status {
        "idle" | "awaiting_review" | "running" | "pending" | "input_required" => Some(ACT_CONTINUE),
        "interrupted" if process_alive => None,
        "interrupted" => Some(ACT_RESUME),
        "done" | "failed" => Some(ACT_RESUME),
        _ => None,
    }
}

/// 只读解析 `~/.claude.json` 内容提取已通过信任确认的目录路径集合（只取布尔字段）。
pub(crate) fn trusted_paths_from_claude_json(raw: &str) -> HashSet<String> {
    let Ok(root) = serde_json::from_str::<Value>(raw) else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    if let Some(projects) = root.get("projects").and_then(Value::as_object) {
        for (path, entry) in projects {
            if entry.get("hasTrustDialogAccepted").and_then(Value::as_bool) == Some(true) {
                out.insert(path.clone());
            }
        }
    }
    out
}

fn top_session_candidates(candidates: &[ScoredCard], limit: usize) -> Vec<RouteCandidate> {
    candidates
        .iter()
        .take(limit)
        .map(|sc| RouteCandidate {
            task_id: Some(sc.card.task_id.clone()),
            project_id: Some(sc.card.project_id.clone()),
            score: sc.score,
            reason: Some(sc.reason.clone()),
        })
        .collect()
}

fn project_candidates(known_project_ids: &HashSet<String>, limit: usize) -> Vec<RouteCandidate> {
    let mut ids: Vec<String> = known_project_ids.iter().cloned().collect();
    ids.sort();
    ids.into_iter()
        .take(limit)
        .map(|pid| RouteCandidate {
            task_id: None,
            project_id: Some(pid),
            score: 1.0,
            reason: Some("可选项目".to_string()),
        })
        .collect()
}

fn base_decision(
    request_id: &str,
    action: &str,
    confidence: f64,
    reason: &str,
    candidates: Vec<RouteCandidate>,
    p: &GateParams<'_>,
) -> RouteDecision {
    RouteDecision {
        request_id: request_id.to_string(),
        action: action.to_string(),
        task_id: None,
        project_id: None,
        confidence: (confidence * 1000.0).round() / 1000.0,
        reason: sanitize_snippet(reason, 200),
        candidates,
        task_name: None,
        model_tier: p.model_tier.clone(),
        model_id: p.model_id.clone(),
        difficulty: None,
        risk: None,
        auto_execute: false,
        block_reason: None,
        clean_prompt: None,
    }
}

fn gate_target(
    request_id: &str,
    target_task_id: Option<&str>,
    confidence: f64,
    reason: &str,
    p: &GateParams<'_>,
) -> RouteDecision {
    let cands = top_session_candidates(p.candidates, 5);

    if p.explicit.force_fork {
        if let Some(target) = target_task_id.and_then(|tid| p.all_cards.iter().find(|c| c.task_id == tid)) {
            let mut d = base_decision(request_id, ACT_FORK, 1.0, reason, cands, p);
            d.task_id = Some(target.task_id.clone());
            d.project_id = Some(target.project_id.clone());
            d.auto_execute = false;
            d.block_reason = Some("fork_confirm".to_string());
            return d;
        }
        let mut d = base_decision(request_id, ACT_CLARIFY, 1.0, "请选择要分叉的会话", cands, p);
        d.block_reason = Some("target_missing".to_string());
        return d;
    }

    let Some(target) = target_task_id.and_then(|tid| p.all_cards.iter().find(|c| c.task_id == tid)) else {
        let mut d = base_decision(request_id, ACT_CLARIFY, confidence, "目标会话不存在或已删除，请选择其他会话或新建", cands, p);
        d.block_reason = Some("target_missing".to_string());
        return d;
    };

    // 目标当前真实状态优先于 LLM 给的动作名（避免对 done 会话误判 continue 或对活会话误 resume）
    let Some(real_act) = action_for_status(&target.status, target.process_alive) else {
        let reason_txt = if target.process_alive {
            "目标进程仍在运行但连接已断开，请先在界面「重连」后再发送"
        } else {
            "目标会话已取消，请选择其他会话或新建"
        };
        let mut d = base_decision(request_id, ACT_CLARIFY, confidence, reason_txt, cands, p);
        d.block_reason = Some(if target.process_alive { "process_alive" } else { "target_cancelled" }.to_string());
        return d;
    };

    let mut d = base_decision(request_id, real_act, confidence, reason, cands, p);
    d.task_id = Some(target.task_id.clone());
    d.project_id = Some(target.project_id.clone());

    let block = if target.status == "input_required" {
        Some("target_input_required")
    } else if !p.trusted_project_ids.contains(&target.project_id) {
        Some("untrusted_dir")
    } else if confidence < AUTO_CONFIDENCE {
        Some("low_confidence")
    } else {
        None
    };
    match block {
        None => {
            d.auto_execute = true;
        }
        Some(b) => {
            d.auto_execute = false;
            d.block_reason = Some(b.to_string());
            if b == "target_input_required" {
                d.reason = format!("{}（目标正在等待权限/提问确认，跳转后请先处理）", d.reason);
            }
        }
    }
    d
}

fn gate_new(
    request_id: &str,
    llm_project_id: Option<&str>,
    confidence: f64,
    reason: &str,
    task_name: Option<String>,
    difficulty: Option<u32>,
    risk: Option<String>,
    p: &GateParams<'_>,
) -> RouteDecision {
    let cands = top_session_candidates(p.candidates, 5);
    // 项目优先级：显式 @项目 → LLM 明确选出的已知项目 → 入口上下文 hint（仅兜底默认，绝不盖掉 LLM 判断）
    let effective_pid = p
        .explicit_project_id
        .clone()
        .or_else(|| {
            llm_project_id
                .map(str::trim)
                .filter(|pid| p.known_project_ids.contains(*pid))
                .map(str::to_string)
        })
        .or_else(|| p.context_project_id.clone());

    let Some(pid) = effective_pid.filter(|pid| p.known_project_ids.contains(pid)) else {
        let mut d = base_decision(
            request_id,
            ACT_CLARIFY,
            confidence,
            "还没有确定要在哪个项目新建，请选择一个项目",
            project_candidates(p.known_project_ids, 8),
            p,
        );
        d.block_reason = Some("project_unresolved".to_string());
        return d;
    };

    let mut d = base_decision(request_id, ACT_NEW, confidence, reason, cands, p);
    d.project_id = Some(pid.clone());
    d.task_name = task_name.map(|s| sanitize_snippet(&s, 120)).filter(|s| !s.is_empty());
    d.difficulty = difficulty;
    d.risk = risk;

    if !p.trusted_project_ids.contains(&pid) {
        d.auto_execute = false;
        d.block_reason = Some("untrusted_dir".to_string());
    } else if confidence < AUTO_CONFIDENCE {
        d.auto_execute = false;
        d.block_reason = Some("low_confidence".to_string());
    } else {
        d.auto_execute = true;
    }
    d
}

pub(crate) fn decide_direct_target(
    request_id: &str,
    target_task_id: Option<&str>,
    confidence: f64,
    reason: &str,
    p: &GateParams<'_>,
) -> RouteDecision {
    gate_target(request_id, target_task_id, confidence, reason, p)
}

pub(crate) fn decide_direct_new(
    request_id: &str,
    project_id: Option<&str>,
    confidence: f64,
    reason: &str,
    p: &GateParams<'_>,
) -> RouteDecision {
    gate_new(request_id, project_id, confidence, reason, None, None, None, p)
}

pub(crate) fn decide_clarify_manual(
    request_id: &str,
    reason: &str,
    block_reason: &str,
    p: &GateParams<'_>,
) -> RouteDecision {
    let mut d = base_decision(
        request_id,
        ACT_CLARIFY,
        0.0,
        reason,
        top_session_candidates(p.candidates, 5),
        p,
    );
    if p.candidates.is_empty() && block_reason == "project_unresolved" {
        d.candidates = project_candidates(p.known_project_ids, 8);
    }
    d.block_reason = Some(block_reason.to_string());
    d
}

pub(crate) fn gate_llm(
    request_id: &str,
    llm_res: Result<LlmRouteOut, String>,
    p: &GateParams<'_>,
) -> RouteDecision {
    let Ok(out) = llm_res else {
        return decide_clarify_manual(
            request_id,
            "路由模型暂时不可用或超时，请确认目标会话或选择新建",
            "router_error",
            p,
        );
    };
    match out.action.as_str() {
        ACT_CLARIFY => {
            let mut d = base_decision(
                request_id,
                ACT_CLARIFY,
                out.confidence,
                &out.reason,
                top_session_candidates(p.candidates, 5),
                p,
            );
            d.block_reason = Some("low_confidence".to_string());
            d
        }
        ACT_CONTINUE | ACT_RESUME => gate_target(
            request_id,
            out.task_id.as_deref(),
            out.confidence,
            &out.reason,
            p,
        ),
        ACT_FORK => {
            // LLM 建议 fork 默认不自动执行（PRD 决策：fork 只作显式/确认中间档）
            let mut p2_explicit = p.explicit.clone();
            p2_explicit.force_fork = true;
            let p2 = GateParams {
                explicit: &p2_explicit,
                explicit_project_id: p.explicit_project_id.clone(),
                context_project_id: p.context_project_id.clone(),
                model_tier: p.model_tier.clone(),
                model_id: p.model_id.clone(),
                candidates: p.candidates,
                all_cards: p.all_cards,
                known_project_ids: p.known_project_ids,
                trusted_project_ids: p.trusted_project_ids,
            };
            gate_target(request_id, out.task_id.as_deref(), out.confidence, &out.reason, &p2)
        }
        ACT_NEW => gate_new(
            request_id,
            out.project_id.as_deref(),
            out.confidence,
            &out.reason,
            out.task_name.clone(),
            out.difficulty,
            out.risk,
            p,
        ),
        _ => decide_clarify_manual(request_id, &out.reason, "low_confidence", p),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatcher::types::ACT_CONTINUE;

    fn card(task_id: &str, project_id: &str, status: &str, alive: bool) -> SessionCard {
        SessionCard {
            task_id: task_id.into(),
            project_id: project_id.into(),
            title: format!("会话-{task_id}"),
            status: status.into(),
            process_alive: alive,
            last_active_at: 100,
            first_prompt: None,
            recent_user_intents: vec![],
            last_assistant_digest: None,
            keywords: vec![],
            touched_files: vec![],
            turn_count: 0,
            claude_session_id: None,
            claude_session_path: None,
        }
    }

    struct Fixture {
        explicit: ExplicitParse,
        candidates: Vec<ScoredCard>,
        all_cards: Vec<SessionCard>,
        known: HashSet<String>,
        trusted: HashSet<String>,
    }

    impl Fixture {
        fn params(&self) -> GateParams<'_> {
            GateParams {
                explicit: &self.explicit,
                explicit_project_id: self.explicit.project_name.clone().map(|_| "p1".to_string()),
                context_project_id: None,
                model_tier: self.explicit.model_tier.clone(),
                model_id: None,
                candidates: &self.candidates,
                all_cards: &self.all_cards,
                known_project_ids: &self.known,
                trusted_project_ids: &self.trusted,
            }
        }
    }

    fn fixture(status: &str, alive: bool) -> Fixture {
        let sc = ScoredCard {
            card: card("t1", "p1", status, alive),
            score: 20.0,
            reason: "命中".into(),
        };
        Fixture {
            explicit: ExplicitParse::default(),
            candidates: vec![sc.clone()],
            all_cards: vec![sc.card.clone(), card("t-input", "p1", "input_required", true), card("t-dead-link", "p1", "interrupted", true)],
            known: ["p1".to_string(), "p2".to_string()].into_iter().collect(),
            trusted: ["p1".to_string(), "p2".to_string()].into_iter().collect(),
        }
    }

    fn llm(action: &str, tid: Option<&str>, pid: Option<&str>, conf: f64) -> Result<LlmRouteOut, String> {
        Ok(LlmRouteOut {
            action: action.into(),
            task_id: tid.map(str::to_string),
            project_id: pid.map(str::to_string),
            confidence: conf,
            reason: "模型给出的理由".into(),
            task_name: None,
            difficulty: None,
            risk: None,
        })
    }

    #[test]
    fn high_confidence_continue_on_idle_autoxecutes_and_done_status_corrected() {
        let f = fixture("idle", true);
        let d = gate_llm("r1", llm(ACT_CONTINUE, Some("t1"), None, 0.92), &f.params());
        assert_eq!(d.action, ACT_CONTINUE);
        assert!(d.auto_execute);
        assert_eq!(d.task_id.as_deref(), Some("t1"));

        // LLM 对 done 任务说 continue_active，状态机纠正为 resume_inactive
        let f_done = fixture("done", false);
        let d2 = gate_llm("r2", llm(ACT_CONTINUE, Some("t1"), None, 0.92), &f_done.params());
        assert_eq!(d2.action, ACT_RESUME, "status machine corrects mismatched action");
        assert!(d2.auto_execute);
    }

    #[test]
    fn medium_confidence_needs_confirm_with_candidates() {
        let f = fixture("idle", true);
        let d = gate_llm("r", llm(ACT_CONTINUE, Some("t1"), None, 0.7), &f.params());
        assert!(!d.auto_execute);
        assert_eq!(d.block_reason.as_deref(), Some("low_confidence"));
        assert!(!d.candidates.is_empty());
    }

    #[test]
    fn input_required_target_never_auto_sends() {
        let f = fixture("idle", true);
        let d = gate_llm("r", llm(ACT_CONTINUE, Some("t-input"), None, 0.99), &f.params());
        assert!(!d.auto_execute);
        assert_eq!(d.block_reason.as_deref(), Some("target_input_required"));
        assert_eq!(d.task_id.as_deref(), Some("t-input"));
    }

    #[test]
    fn interrupted_with_process_alive_becomes_clarify_process_alive() {
        let f = fixture("idle", true);
        let d = gate_llm("r", llm(ACT_RESUME, Some("t-dead-link"), None, 0.99), &f.params());
        assert_eq!(d.action, ACT_CLARIFY);
        assert!(!d.auto_execute);
        assert_eq!(d.block_reason.as_deref(), Some("process_alive"));
    }

    #[test]
    fn create_new_without_project_is_clarify_and_valid_project_autoxecutes() {
        let f = fixture("idle", true);
        let d = gate_llm("r", llm(ACT_NEW, None, None, 0.95), &f.params());
        assert_eq!(d.action, ACT_CLARIFY);
        assert!(!d.auto_execute);
        assert_eq!(d.block_reason.as_deref(), Some("project_unresolved"));
        assert!(d.candidates.iter().any(|c| c.project_id.is_some()));

        let d2 = gate_llm("r2", llm(ACT_NEW, None, Some("p2"), 0.92), &f.params());
        assert_eq!(d2.action, ACT_NEW);
        assert!(d2.auto_execute);
        assert_eq!(d2.project_id.as_deref(), Some("p2"));

        let d3 = gate_llm("r3", llm(ACT_NEW, None, Some("p2"), 0.6), &f.params());
        assert_eq!(d3.action, ACT_NEW);
        assert!(!d3.auto_execute, "low confidence create_new needs confirmation");
    }

    #[test]
    fn llm_chosen_project_beats_context_hint_while_explicit_at_wins() {
        let mut f = fixture("idle", true);
        // 场景：人在 p1 项目里输入「去 p2 项目新建…」，projectIdHint=p1，LLM 选 p2 → 必须落 p2
        let mut p = f.params();
        p.context_project_id = Some("p1".to_string());
        let d = gate_llm("r", llm(ACT_NEW, None, Some("p2"), 0.92), &p);
        assert_eq!(d.action, ACT_NEW);
        assert_eq!(d.project_id.as_deref(), Some("p2"), "LLM chosen project must not be overridden by context hint");
        assert!(d.auto_execute);

        // LLM 没给项目时，回落到入口上下文 hint p1
        let d_fallback = gate_llm("r2", llm(ACT_NEW, None, None, 0.92), &p);
        assert_eq!(d_fallback.project_id.as_deref(), Some("p1"), "context hint used as fallback when LLM gives none");
        assert!(d_fallback.auto_execute);

        // 用户显式 @项目 始终最高优先
        f.explicit.project_name = Some("项目一".to_string());
        let mut p_explicit = f.params();
        p_explicit.context_project_id = Some("p2".to_string());
        let d_explicit = gate_llm("r3", llm(ACT_NEW, None, Some("p2"), 0.95), &p_explicit);
        assert_eq!(d_explicit.project_id.as_deref(), Some("p1"), "explicit @project always wins");
    }

    #[test]
    fn explicit_model_tier_overrides_and_unknown_model_id_ignored() {
        let mut f = fixture("idle", true);
        f.explicit.model_tier = Some("deep".to_string());
        f.explicit.model_ref = Some("not-in-whitelist".to_string());
        let p_base = f.params();
        assert_eq!(p_base.model_tier.as_deref(), Some("deep"));
        assert_eq!(p_base.model_id, None);
        let d = gate_llm("r", llm(ACT_CONTINUE, Some("t1"), None, 0.95), &p_base);
        assert_eq!(d.model_tier.as_deref(), Some("deep"));
        assert_eq!(d.model_id, None, "model id never taken from LLM or unverified string");
    }

    #[test]
    fn llm_error_and_untrusted_dir_fail_closed_to_confirm() {
        let f = fixture("idle", true);
        let d = gate_llm("r", Err("辅助模型调用超时（20 秒）".to_string()), &f.params());
        assert_eq!(d.action, ACT_CLARIFY);
        assert!(!d.auto_execute);
        assert_eq!(d.block_reason.as_deref(), Some("router_error"));

        let mut untrusted = fixture("idle", true);
        untrusted.trusted.clear();
        let d2 = gate_llm("r2", llm(ACT_CONTINUE, Some("t1"), None, 0.99), &untrusted.params());
        assert!(!d2.auto_execute);
        assert_eq!(d2.block_reason.as_deref(), Some("untrusted_dir"));
    }

    #[test]
    fn trusted_paths_parser_only_checks_has_trust_accepted_bool() {
        let raw = r#"{"projects":{"/a/b":{"hasTrustDialogAccepted":true,"history":["x"]},"/c/d":{"hasTrustDialogAccepted":false},"/e/f":{}}}"#;
        let set = trusted_paths_from_claude_json(raw);
        assert_eq!(set.len(), 1);
        assert!(set.contains("/a/b"));
        assert!(trusted_paths_from_claude_json("bad").is_empty());
    }
}
