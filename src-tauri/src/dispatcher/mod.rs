//! Dispatcher 后端纯决策入口（绝不执行 PTY、绝不写 tasks.json）。
//! 产出 `RouteDecision` 由前端 `useDispatcher`（Step 5）复用手动任务编排函数执行。

pub(crate) mod audit;
pub(crate) mod explicit;
pub(crate) mod index;
pub(crate) mod policy;
pub(crate) mod router;
pub(crate) mod sticky;
pub(crate) mod types;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use chrono::Local;
use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::agent_assist::{run_headless_assist, HeadlessAssistOpts};
use crate::autonomy::store::validate_id_component;
use crate::model_provider::{load_models_internal, model_cli_arg, resolve_profile_for_role};
use crate::storage::{load_project_tasks, load_projects, Project, Task};
use crate::TaskManager;

use self::audit::RecentDispatch;
use self::explicit::{parse_explicit, resolve_explicit_model};
use self::index::{
    card_from_task, coarse_candidate_task_ids, is_indexable_task, load_facts_for_task,
    recall_candidates, ScoredCard, SessionCard,
};
use self::policy::{decide_direct_new, decide_direct_target, gate_llm, trusted_paths_from_claude_json, GateParams};
use self::router::{build_router_prompt, parse_llm_route_json, route_schema};
use self::types::{DispatchFollowupContext, DispatchRequest, RouteDecision, VALID_ACTIONS};

const MAX_ROUTER_CARDS: usize = 20;
const COARSE_READ_LIMIT: usize = 30;

struct LoadedDecisionData {
    projects: Vec<Project>,
    all_tasks: Vec<Task>,
    recent: Vec<RecentDispatch>,
    trusted_paths: HashSet<String>,
    models_file: crate::model_provider::ModelsFile,
}

fn load_decision_data_sync() -> LoadedDecisionData {
    let projects = load_projects().unwrap_or_default();
    let mut all_tasks: Vec<Task> = Vec::new();
    for p in &projects {
        if let Ok(tasks) = load_project_tasks(p.id.clone()) {
            for t in tasks {
                if is_indexable_task(&t) {
                    all_tasks.push(t);
                }
            }
        }
    }
    let recent = audit::recent_snapshot();
    let home = crate::platform::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let claude_json = fs::read_to_string(home.join(".claude").join(".claude.json"))
        .or_else(|_| fs::read_to_string(home.join(".claude.json")))
        .unwrap_or_default();
    let trusted_paths = trusted_paths_from_claude_json(&claude_json);
    LoadedDecisionData {
        projects,
        all_tasks,
        recent,
        trusted_paths,
        models_file: load_models_internal(),
    }
}

/// 判断某项目路径是否已通过 Claude Code 信任确认（canonicalize 兼容 `/tmp` → `/private/tmp`）。
fn is_project_trusted(project_path: &str, trusted_paths: &HashSet<String>) -> bool {
    if trusted_paths.contains(project_path) {
        return true;
    }
    std::fs::canonicalize(project_path)
        .ok()
        .and_then(|p| p.to_str().map(str::to_string))
        .map(|canon| trusted_paths.contains(&canon))
        .unwrap_or(false)
}

#[tauri::command]
pub async fn dispatcher_decide(
    app: tauri::AppHandle,
    request: DispatchRequest,
) -> Result<RouteDecision, String> {
    let started = Instant::now();
    let now_ms = Local::now().timestamp_millis();
    let request_id = request
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && validate_id_component(s).is_ok())
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    let raw_prompt = request.prompt.clone();
    let prompt_trim = request.prompt.trim().to_string();
    let project_hint = request.project_id_hint.clone().filter(|s| !s.is_empty());
    let source_channel = request
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("desktop")
        .to_string();

    let data = tokio::task::spawn_blocking(load_decision_data_sync)
        .await
        .map_err(|e| format!("load decision data failed: {e}"))?;

    let project_names: Vec<String> = data.projects.iter().map(|p| p.name.clone()).collect();
    let project_id_to_path: HashMap<String, String> =
        data.projects.iter().map(|p| (p.id.clone(), p.path.clone())).collect();
    let known_project_ids: HashSet<String> =
        data.projects.iter().map(|p| p.id.clone()).collect();
    let projects_id_name: Vec<(String, String)> = data
        .projects
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();

    let explicit = parse_explicit(&prompt_trim, &project_names);
    let explicit_project_id: Option<String> = explicit.project_name.as_ref().and_then(|name| {
        data.projects
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .map(|p| p.id.clone())
    });
    let context_project_id: Option<String> = project_hint
        .as_ref()
        .filter(|pid| known_project_ids.contains(*pid))
        .cloned();

    let valid_profile_ids: Vec<String> =
        data.models_file.profiles.iter().map(|p| p.id.clone()).collect();
    let (explicit_tier, explicit_model_id) =
        resolve_explicit_model(&explicit, &valid_profile_ids);

    let trusted_project_ids: HashSet<String> = data
        .projects
        .iter()
        .filter(|p| is_project_trusted(&p.path, &data.trusted_paths))
        .map(|p| p.id.clone())
        .collect();

    // 只读拿当前存活子进程 taskId 集合（只锁 child_handles 一次即释放）
    let alive_ids: HashSet<String> = app
        .state::<TaskManager>()
        .child_handles
        .lock()
        .keys()
        .cloned()
        .collect();

    // 默认新建兜底项目：已信任项目优先 → last_opened_at 降序（最近活跃）→ id 字典序保证确定性
    let default_project_id = {
        let mut pool: Vec<&crate::storage::Project> = data.projects.iter().collect();
        pool.sort_by(|a, b| {
            let ta = trusted_project_ids.contains(&a.id);
            let tb = trusted_project_ids.contains(&b.id);
            tb.cmp(&ta)
                .then_with(|| b.last_opened_at.cmp(&a.last_opened_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        pool.first().map(|p| p.id.clone())
    };
    // 远程（微信/飞书）若配置了固定默认落点项目，优先于「最近活跃 lastOpenedAt」自动猜测，避免跑到无关目录
    let default_project_id = if matches!(source_channel.as_str(), "wechat" | "feishu") {
        match crate::remote_hub::configured_default_project_id() {
            Some(custom) if known_project_ids.contains(&custom) && trusted_project_ids.contains(&custom) => Some(custom),
            _ => default_project_id,
        }
    } else {
        default_project_id
    };

    // 空输入不调用模型
    if prompt_trim.is_empty() {
        let params = GateParams {
            explicit: &explicit,
            explicit_project_id: explicit_project_id.clone(),
            context_project_id: context_project_id.clone(),
            model_tier: explicit_tier.clone(),
            model_id: explicit_model_id.clone(),
            candidates: &[],
            all_cards: &[],
            known_project_ids: &known_project_ids,
            trusted_project_ids: &trusted_project_ids,
            default_project_id: default_project_id.clone(),
        };
        let mut d = policy::decide_clarify_manual(
            &request_id,
            "请先输入你的需求",
            "empty_prompt",
            &params,
        );
        d.clean_prompt = None;
        audit::emit_decision_telemetry(&d, 0, None, None, started.elapsed().as_millis() as u64, &source_channel);
        return Ok(d);
    }

    let query_text = if explicit.clean_prompt.is_empty() {
        prompt_trim.clone()
    } else {
        explicit.clean_prompt.clone()
    };

    // 第一阶段：纯元数据粗筛决定哪些任务值得读 JSONL（限制 ≤30 个文件）
    let valid_task_ids: HashSet<String> = data.all_tasks.iter().map(|t| t.id.clone()).collect();
    let project_paths_for_cards = project_id_to_path.clone();
    let (light_cards, detail_cards) = {
        let tasks = data.all_tasks;
        let query_for_coarse = query_text.clone();
        let hint_for_coarse = explicit.session_hint.clone();
        let pid_for_coarse = explicit_project_id.clone();
        tokio::task::spawn_blocking(move || {
            let coarse_ids = coarse_candidate_task_ids(
                &tasks,
                &query_for_coarse,
                hint_for_coarse.as_deref(),
                pid_for_coarse.as_deref(),
                &alive_ids,
                COARSE_READ_LIMIT,
            );
            let project_path_of = |pid: &str| {
                project_paths_for_cards.get(pid).map(String::as_str).unwrap_or("")
            };
            let mut light: Vec<SessionCard> = tasks
                .iter()
                .map(|t| card_from_task(t, None, alive_ids.contains(&t.id), project_path_of(&t.project_id)))
                .collect();
            let coarse_set: HashSet<&str> = coarse_ids.iter().map(String::as_str).collect();
            let detail: Vec<SessionCard> = tasks
                .iter()
                .filter(|t| coarse_set.contains(t.id.as_str()))
                .map(|t| {
                    card_from_task(
                        t,
                        load_facts_for_task(t),
                        alive_ids.contains(&t.id),
                        project_path_of(&t.project_id),
                    )
                })
                .collect();
            // light 按 updated_at 降序便于查看，detail 保持原顺序由 recall 重排
            light.sort_by(|a, b| b.last_active_at.cmp(&a.last_active_at));
            (light, detail)
        })
        .await
        .map_err(|e| format!("build session cards failed: {e}"))?
    };
    let light_cards = light_cards;
    let detail_cards = detail_cards;

    let mut scored: Vec<ScoredCard> = recall_candidates(
        &query_text,
        explicit.session_hint.as_deref(),
        &detail_cards,
        explicit_project_id.as_deref(),
        now_ms,
        MAX_ROUTER_CARDS,
    );

    // Sticky 目标即使粗筛没排进 detail 也追加进候选展示与上下文
    let sticky_tid = sticky::find_sticky_target(
        &data.recent,
        &prompt_trim,
        now_ms,
        &valid_task_ids,
        sticky::DEFAULT_STICKY_WINDOW_MS,
    );

    if let Some(stid) = sticky_tid.as_deref() {
        if !scored.iter().any(|sc| sc.card.task_id == stid) {
            if let Some(lc) = light_cards.iter().find(|c| c.task_id == stid).cloned() {
                scored.insert(
                    0,
                    ScoredCard {
                        card: lc,
                        score: 99.0,
                        reason: "上次跟进的目标会话".to_string(),
                    },
                );
            }
        }
    }

    // 本聊天「上一条」关联上下文（由 remote_hub 按 channel+chatKey 隔离传入）：显式 /new、分叉、#会话 指令时不启用
    let followup: Option<DispatchFollowupContext> = if explicit.force_new || explicit.force_fork || explicit.session_hint.is_some() {
        None
    } else {
        request.followup_context.clone().and_then(|mut f| {
            if f.last_prompt.trim().is_empty() || f.elapsed_ms < 0 || f.elapsed_ms > sticky::FOLLOWUP_CONTEXT_WINDOW_MS {
                return None;
            }
            // last_task_id 必须在有效候选卡内（未删除、非 cancelled 由 light_cards 保证）
            if let Some(tid) = f.last_task_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !light_cards.iter().any(|c| c.task_id == tid) {
                    f.last_task_id = None;
                } else if f.last_task_title.trim().is_empty() {
                    if let Some(c) = light_cards.iter().find(|c| c.task_id == tid) {
                        f.last_task_title = c.title.clone();
                    }
                }
            }
            Some(f)
        })
    };

    // 确保上一条目标会话一定在送给 LLM 的前 8 个候选中（短代词「那…呢」字面上召不回长标题也能被看到）
    if let Some(ftid) = followup.as_ref().and_then(|f| f.last_task_id.as_deref()) {
        if !scored.iter().any(|sc| sc.card.task_id == ftid) {
            if let Some(lc) = light_cards.iter().find(|c| c.task_id == ftid).cloned() {
                scored.insert(
                    0,
                    ScoredCard { card: lc, score: 99.0, reason: "本聊天上一条目标会话".to_string() },
                );
            }
        }
    }

    // 0ms 明确继续指令快路径：目标不在 input_required 时直接沿用本聊天上一条会话（不经 LLM、不弹确认）
    let followup_fast_target: Option<String> = followup
        .as_ref()
        .and_then(|f| f.last_task_id.as_deref())
        .filter(|tid| {
            let status_ok = light_cards.iter().find(|c| &c.task_id == tid).map(|c| c.status.as_str()) != Some("input_required");
            status_ok && sticky::is_explicit_continue_prompt(&prompt_trim)
        })
        .map(str::to_string);

    let params = GateParams {
        explicit: &explicit,
        explicit_project_id: explicit_project_id.clone(),
        context_project_id: context_project_id.clone(),
        model_tier: explicit_tier.clone(),
        model_id: explicit_model_id.clone(),
        candidates: &scored,
        all_cards: &light_cards,
        known_project_ids: &known_project_ids,
        trusted_project_ids: &trusted_project_ids,
        default_project_id: default_project_id.clone(),
    };

    let mut from_llm_router = false;
    let (decision, router_model_base, explicit_rule): (
        RouteDecision,
        Option<String>,
        Option<&'static str>,
    ) = if explicit.force_new {
        let target_pid = explicit_project_id.clone().or_else(|| context_project_id.clone());
        (
            decide_direct_new(&request_id, target_pid.as_deref(), 1.0, "显式 /new 新建任务", &params),
            None,
            Some("slash"),
        )
    } else if explicit.force_fork {
        let fork_tid = explicit.session_hint.as_ref().and_then(|hint| {
            let matches: Vec<&SessionCard> =
                light_cards.iter().filter(|c| c.title.contains(hint.as_str())).collect();
            if matches.len() == 1 { Some(matches[0].task_id.clone()) } else { None }
        });
        (
            decide_direct_target(&request_id, fork_tid.as_deref(), 1.0, "显式请求分叉会话", &params),
            None,
            Some("slash"),
        )
    } else if let Some(ftid) = followup_fast_target.as_deref() {
        (
            decide_direct_target(
                &request_id,
                Some(ftid),
                1.0,
                "本聊天 15 分钟内明确继续指令，沿用上一条会话",
                &params,
            ),
            None,
            Some("followup_sticky"),
        )
    } else if let Some(stid) = sticky_tid.as_deref() {
        (
            decide_direct_target(
                &request_id,
                Some(stid),
                1.0,
                "5 分钟内短跟进，沿用上次的会话",
                &params,
            ),
            None,
            Some("sticky"),
        )
    } else if let Some(hint) = explicit.session_hint.as_deref() {
        let hint_matches: Vec<&SessionCard> =
            light_cards.iter().filter(|c| c.title.contains(hint)).collect();
        if hint_matches.len() == 1 {
            (
                decide_direct_target(
                    &request_id,
                    Some(&hint_matches[0].task_id),
                    1.0,
                    &format!("指定 #{} 匹配会话「{}」", hint, hint_matches[0].title),
                    &params,
                ),
                None,
                Some("mention"),
            )
        } else if scored.is_empty() {
            (
                decide_direct_new(
                    &request_id,
                    explicit_project_id.as_deref().or(context_project_id.as_deref()),
                    0.7,
                    "# 指定的会话未唯一命中，建议确认目标或新建",
                    &params,
                ),
                None,
                Some("mention"),
            )
        } else {
            from_llm_router = true;
            let (d, rm) = run_llm_router(
                &request_id, &prompt_trim, &scored, &projects_id_name, &project_id_to_path,
                &data.models_file, &known_project_ids, &params, followup.as_ref(),
            )
            .await;
            (d, rm, Some("mention"))
        }
    } else if scored.is_empty() && policy::is_casual_greeting(&prompt_trim) {
        // 纯寒暄不新建空 Claude 会话（尤其避免远程「你好」落到无关默认目录跑一个 prompt 为「你好」的进程）
        (
            policy::decide_clarify_manual(
                &request_id,
                "你好！我在线～直接说要做什么就行，我会帮你转给对应会话或新建处理。",
                "casual_greeting",
                &params,
            ),
            None,
            Some("casual"),
        )
    } else if scored.is_empty() {
        (
            decide_direct_new(
                &request_id,
                explicit_project_id.as_deref().or(context_project_id.as_deref()),
                1.0,
                "没有找到相关的已有会话",
                &params,
            ),
            None,
            explicit_project_id.as_ref().map(|_| "mention"),
        )
    } else {
        from_llm_router = true;
        let (d, rm) = run_llm_router(
            &request_id, &prompt_trim, &scored, &projects_id_name, &project_id_to_path,
            &data.models_file, &known_project_ids, &params, followup.as_ref(),
        )
        .await;
        (d, rm, explicit_project_id.as_ref().map(|_| "mention"))
    };

    let mut decision = decision;
    decision.clean_prompt = Some(if explicit.clean_prompt.is_empty() {
        prompt_trim.clone()
    } else {
        explicit.clean_prompt.clone()
    });

    // Step 9：新建会话（create_new）且用户未显式指定 `/fast` `/deep` `@model:` 时按难度自动选两档模型。
    // 已有会话 continue/resume 不在此改 model_id（沿用原会话模型，不在长会话中途硬切）。
    if decision.action == crate::dispatcher::types::ACT_NEW
        && decision.model_id.is_none()
        && decision.model_tier.is_none()
    {
        let diff_for_telemetry = apply_auto_tier_to_new_decision(
            &mut decision,
            &prompt_trim,
            from_llm_router,
            &data.models_file.policy,
        );
        crate::telemetry::emit(
            "model.routed",
            None,
            decision.project_id.as_deref(),
            None,
            "dispatcher",
            serde_json::json!({
                "reason": "difficulty_auto",
                "modelId": decision.model_id,
                "modelTier": decision.model_tier,
                "difficulty": diff_for_telemetry,
            }),
        );
    }
    audit::emit_decision_telemetry(
        &decision,
        scored.len(),
        explicit_rule,
        router_model_base.as_deref(),
        started.elapsed().as_millis() as u64,
        &source_channel,
    );
    let d_for_audit = decision.clone();
    let channel_for_audit = source_channel.clone();
    let _ = tokio::task::spawn_blocking(move || {
        audit::record_decision_to_recent(&d_for_audit, &raw_prompt, now_ms, &channel_for_audit)
    })
    .await;

    Ok(decision)
}

#[allow(clippy::too_many_arguments)]
/// 纯逻辑：为未显式指定模型的 `create_new` 决策按难度选档并回写模型字段。
/// 非 `router_error` 时即使 LLM 漏给 `difficulty`（走了本地启发式难度兜底），也把算出的 `choice.difficulty`
/// 写回 `decision.difficulty`，保证 `routing.decision` 遥测与审计看到的是实际生效难度，而不是误导性的 `None`。
/// 返回用于 `model.routed` 遥测的 `difficulty` 值。
fn apply_auto_tier_to_new_decision(
    decision: &mut RouteDecision,
    prompt_trim: &str,
    from_llm_router: bool,
    policy: &crate::model_provider::ModelPolicy,
) -> Option<u32> {
    let llm_failed = decision.block_reason.as_deref() == Some("router_error");
    let diff_input: Option<u32> = if llm_failed {
        None // 路由异常默认回 standard 不上 deep
    } else if decision.difficulty.is_some() {
        decision.difficulty
    } else if !from_llm_router {
        // /new 短路或无候选直接新建未调 Router → 0ms 本地保守启发式
        Some(crate::model_provider::heuristic_difficulty(
            decision.clean_prompt.as_deref().unwrap_or(prompt_trim),
        ))
    } else {
        None
    };
    // 非路由异常但 difficulty 缺失（如 LLM 未给难度）时传 prompt 走本地启发式难度，不再一律掉回 standard
    let fallback_prompt = if llm_failed {
        None
    } else {
        decision.clean_prompt.as_deref().or(Some(prompt_trim))
    };
    let choice = crate::model_provider::resolve_difficulty_choice(diff_input, fallback_prompt, policy);
    decision.model_tier = Some(choice.tier.clone());
    decision.model_id = choice.model_id.clone();
    if !llm_failed {
        decision.difficulty = choice.difficulty;
    }
    decision.reason =
        crate::dispatcher::index::sanitize_snippet(&format!("{}；{}", decision.reason, choice.reason), 200);
    choice.difficulty
}

async fn run_llm_router(
    request_id: &str,
    user_input: &str,
    scored: &[ScoredCard],
    projects_id_name: &[(String, String)],
    project_id_to_path: &HashMap<String, String>,
    models_file: &crate::model_provider::ModelsFile,
    known_project_ids: &HashSet<String>,
    params: &GateParams<'_>,
    followup: Option<&DispatchFollowupContext>,
) -> (RouteDecision, Option<String>) {
    let router_profile = resolve_profile_for_role(&models_file.policy, "router", &models_file.profiles, None);
    let router_cli_model = router_profile.as_ref().and_then(model_cli_arg);
    let router_base = router_profile.map(|p| p.id);

    let cwd = scored
        .first()
        .and_then(|sc| project_id_to_path.get(&sc.card.project_id).cloned())
        .or_else(|| crate::platform::home_dir().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| std::env::temp_dir().to_string_lossy().into_owned());

    let prompt = build_router_prompt(
        user_input,
        scored,
        projects_id_name,
        params.context_project_id.as_deref(),
        followup,
    );
    let out = run_headless_assist(HeadlessAssistOpts {
        agent: "claude".to_string(),
        project_path: cwd,
        prompt,
        model: router_cli_model,
        timeout: std::time::Duration::from_secs(20),
        json_schema: Some(route_schema()),
        output_json: true,
        max_budget_usd: Some(0.3),
    })
    .await;

    let parsed = match out {
        Ok(o) if !o.is_error => {
            parse_llm_route_json(o.structured.as_ref(), &o.text, scored, known_project_ids)
        }
        Ok(o) => Err(format!("router model error: {}", o.text.chars().take(80).collect::<String>())),
        Err(e) => Err(e),
    };
    (gate_llm(request_id, parsed, params), router_base)
}

#[tauri::command]
pub async fn dispatcher_recent() -> Result<Vec<RecentDispatch>, String> {
    tokio::task::spawn_blocking(audit::recent_snapshot)
        .await
        .map_err(|e| e.to_string())
}

const FEEDBACK_KINDS: [&str; 4] = ["reassign", "new_session", "edit_prompt", "revert_jump"];

#[tauri::command]
pub async fn dispatcher_feedback(request_id: String, correction: String) -> Result<(), String> {
    if !FEEDBACK_KINDS.contains(&correction.as_str()) {
        return Err(format!("invalid feedback correction: {correction}"));
    }
    validate_id_component(&request_id)?;
    tokio::task::spawn_blocking(move || {
        let _ = audit::mark_recent_rejected(&request_id);
        crate::telemetry::emit(
            "routing.feedback",
            None,
            None,
            None,
            "user",
            serde_json::json!({ "requestId": request_id, "correction": correction }),
        );
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RecordExecutionInput {
    pub request_id: String,
    pub action: String,
    pub result: String,
    #[serde(default)]
    pub target_task_id: Option<String>,
    #[serde(default)]
    pub target_project_id: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub queue_position: Option<u32>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub navigated: Option<bool>,
    #[serde(default)]
    pub blocked_reason: Option<String>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RouteAck {
    pub ok: bool,
}

#[tauri::command]
pub async fn dispatcher_record_execution(
    input: RecordExecutionInput,
) -> Result<RouteAck, String> {
    validate_id_component(&input.request_id)?;
    if !VALID_ACTIONS.contains(&input.action.as_str()) {
        return Err(format!("invalid action in record_execution: {}", input.action));
    }
    if input.result.is_empty()
        || input.result.chars().count() > 40
        || !input.result.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err("invalid result tag in record_execution".to_string());
    }

    tokio::task::spawn_blocking(move || {
        let mut exec_map = serde_json::Map::new();
        exec_map.insert("requestId".into(), serde_json::json!(input.request_id));
        exec_map.insert("action".into(), serde_json::json!(input.action));
        exec_map.insert("result".into(), serde_json::json!(input.result));
        if let Some(ref t) = input.target_task_id {
            exec_map.insert("targetTaskId".into(), serde_json::json!(t));
        }
        if let Some(ref p) = input.target_project_id {
            exec_map.insert("targetProjectId".into(), serde_json::json!(p));
        }
        if let Some(d) = input.duration_ms {
            exec_map.insert("durationMs".into(), serde_json::json!(d));
        }
        if let Some(q) = input.queue_position {
            exec_map.insert("queuePosition".into(), serde_json::json!(q));
        }
        if let Some(ref e) = input.error {
            let clean = crate::telemetry::redact::redact_text(e);
            let (short, _) = crate::autonomy::store::truncate_chars(&clean, 300);
            exec_map.insert("error".into(), serde_json::json!(short));
        }
        crate::telemetry::emit(
            "routing.executed",
            input.target_task_id.as_deref(),
            input.target_project_id.as_deref(),
            None,
            "dispatcher",
            serde_json::Value::Object(exec_map),
        );

        if input.navigated.is_some() || input.blocked_reason.is_some() {
            let mut nav_map = serde_json::Map::new();
            nav_map.insert("requestId".into(), serde_json::json!(input.request_id));
            nav_map.insert("action".into(), serde_json::json!(input.action));
            if let Some(ref t) = input.target_task_id {
                nav_map.insert("targetTaskId".into(), serde_json::json!(t));
            }
            if let Some(ref p) = input.target_project_id {
                nav_map.insert("targetProjectId".into(), serde_json::json!(p));
            }
            if let Some(ms) = input.elapsed_ms {
                nav_map.insert("elapsedMs".into(), serde_json::json!(ms));
            }
            if let Some(ref b) = input.blocked_reason {
                nav_map.insert("blockedReason".into(), serde_json::json!(b));
            }
            crate::telemetry::emit(
                "routing.navigated",
                input.target_task_id.as_deref(),
                input.target_project_id.as_deref(),
                None,
                "dispatcher",
                serde_json::Value::Object(nav_map),
            );
        }

        let _ = audit::update_recent_execution(
            &input.request_id,
            &input.result,
            input.target_task_id.as_deref(),
            input.target_project_id.as_deref(),
        );
    })
    .await
    .map_err(|e| e.to_string())?;

    Ok(RouteAck { ok: true })
}

#[cfg(test)]
mod tests {
    use super::explicit::ExplicitParse;
    use super::types::ACT_CLARIFY;
    use super::*;

    #[test]
    fn auto_tier_backfills_heuristic_difficulty_and_keeps_router_error_standard() {
        let mut policy = crate::model_provider::ModelPolicy::default();
        policy.tiers.fast = "m-fast".into();
        policy.tiers.standard = "m-std".into();
        policy.tiers.deep = "m-deep".into();
        policy.thresholds.fast_up_to_difficulty = 3;
        policy.thresholds.deep_at_difficulty = 4;

        let mut d = RouteDecision {
            request_id: "r-diff".into(),
            action: crate::dispatcher::types::ACT_NEW.into(),
            task_id: None,
            project_id: Some("p1".into()),
            confidence: 0.55,
            reason: "LLM 新建但未给难度".into(),
            candidates: vec![],
            task_name: None,
            model_tier: None,
            model_id: None,
            difficulty: None,
            risk: None,
            auto_execute: true,
            block_reason: None,
            clean_prompt: Some("帮我写一个复杂的多模块量化回测与报告生成系统，包含并发调度和完整容错测试".into()),
        };
        let reported = apply_auto_tier_to_new_decision(&mut d, "fallback prompt", true, &policy);
        assert!(d.difficulty.is_some(), "启发式难度必须回写到 decision.difficulty");
        assert_eq!(d.difficulty, reported, "遥测与 decision 难度一致");
        assert!(d.reason.contains("难度"), "reason 附难度选档说明");

        // router_error 保守回 standard 且 difficulty 保持 None（不猜难度乱上 deep）
        let mut err_d = RouteDecision { block_reason: Some("router_error".into()), ..d.clone() };
        err_d.model_id = None;
        err_d.model_tier = None;
        err_d.difficulty = None;
        apply_auto_tier_to_new_decision(&mut err_d, "任何 prompt", true, &policy);
        assert_eq!(err_d.model_tier.as_deref(), Some("standard"));
        assert_eq!(err_d.model_id.as_deref(), Some("m-std"));
        assert_eq!(err_d.difficulty, None);
    }

    #[test]
    fn project_trust_check_handles_canonical_paths() {
        let trusted: HashSet<String> = ["/Users/example/Downloads/GitCode/nezha".to_string()].into_iter().collect();
        assert!(is_project_trusted("/Users/example/Downloads/GitCode/nezha", &trusted));
        assert!(!is_project_trusted("/tmp/definitely-untrusted-nonexistent-xyz", &trusted));
    }

    #[test]
    fn record_execution_input_accepts_camel_case_and_queue_position() {
        let input: RecordExecutionInput = serde_json::from_value(serde_json::json!({
            "requestId": "req-1",
            "action": "continue_active",
            "result": "queued",
            "targetTaskId": "t1",
            "targetProjectId": "p1",
            "durationMs": 12,
            "queuePosition": 2
        }))
        .unwrap();
        assert_eq!(input.request_id, "req-1");
        assert_eq!(input.queue_position, Some(2));
        assert_eq!(input.duration_ms, Some(12));
    }

    #[test]
    fn module_has_no_pty_or_storage_mutation_calls_in_dispatcher_sources() {
        // 静态防线：dispatcher 目录里绝不能出现调 PTY 或写 tasks.json 的命令调用（决策与执行分离铁律）
        let files = [
            include_str!("mod.rs"),
            include_str!("index.rs"),
            include_str!("router.rs"),
            include_str!("policy.rs"),
            include_str!("audit.rs"),
            include_str!("explicit.rs"),
            include_str!("sticky.rs"),
            include_str!("types.rs"),
        ];
        for content in files {
            // 排除注释行与测试常量拼接行（forbidden 用 concat! 拆开写，源码里不出现完整字面量）
            let non_comment: String = content
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .filter(|l| !l.contains("forbidden in"))
                .collect::<Vec<_>>()
                .join("\n");
            for forbidden in [
                concat!("\"run_", "task\""),
                concat!("\"resume_", "task\""),
                concat!("\"send_", "input\""),
                concat!("\"save_project_", "tasks\""),
            ] {
                assert!(
                    !non_comment.contains(forbidden),
                    "dispatcher pure-decision file must not call {forbidden}"
                );
            }
        }
    }

    #[tokio::test]
    #[ignore = "calls real fast router model via CC Switch (~15-40s) on virtual cards; run explicitly with --ignored"]
    async fn live_router_llm_smoke_on_virtual_cards() {
        let mk_card = |id: &str, pid: &str, title: &str, status: &str, alive: bool, intents: Vec<&str>| {
            SessionCard {
                task_id: id.into(),
                project_id: pid.into(),
                title: title.into(),
                status: status.into(),
                process_alive: alive,
                last_active_at: 1_700_000_000_000,
                first_prompt: intents.first().map(|s| s.to_string()),
                recent_user_intents: intents.into_iter().map(str::to_string).collect(),
                last_assistant_digest: None,
                keywords: vec![],
                touched_files: vec![],
                turn_count: 3,
                claude_session_id: Some(format!("s-{id}")),
                claude_session_path: None,
            }
        };
        let cards = vec![
            mk_card("t-login", "p-nezha", "修复登录 token 刷新", "idle", true, vec!["登录态半小时过期", "看 auth.ts 的刷新逻辑"]),
            mk_card("t-etf", "p-quant", "ETF 动量回测策略", "done", false, vec!["跑一下沪深300动量回测", "调仓周期改成周频"]),
            mk_card("t-build", "p-nezha", "终端打包构建脚本", "running", true, vec!["vite 构建到临时目录", "tauri 签名"]),
        ];
        let scored: Vec<ScoredCard> = cards
            .iter()
            .enumerate()
            .map(|(i, c)| ScoredCard {
                card: c.clone(),
                score: 20.0 - i as f64,
                reason: "测试候选".into(),
            })
            .collect();
        let projects = vec![
            ("p-nezha".to_string(), "Nezha 编辑器".to_string()),
            ("p-quant".to_string(), "量化策略研究".to_string()),
        ];
        let known: HashSet<String> = ["p-nezha".to_string(), "p-quant".to_string()].into_iter().collect();
        let trusted = known.clone();
        let explicit = ExplicitParse::default();
        let params = GateParams {
            explicit: &explicit,
            explicit_project_id: None,
            context_project_id: Some("p-nezha".to_string()),
            model_tier: None,
            model_id: None,
            candidates: &scored,
            all_cards: &cards,
            known_project_ids: &known,
            trusted_project_ids: &trusted,
            default_project_id: Some("p-nezha".to_string()),
        };

        let probes = [
            "登录过期的问题再补一个单元测试",
            "在量化策略研究里写个脚本统计每月 ETF 收益",
            "帮我弄一下那个",
            "去量化策略研究项目新建个任务，写一个统计各行业股息率的全新脚本",
        ];
        for text in probes {
            let p = build_router_prompt(text, &scored, &projects, params.context_project_id.as_deref(), None);
            let models_file = load_models_internal();
            let rp = resolve_profile_for_role(&models_file.policy, "router", &models_file.profiles, None);
            let model_arg = rp.as_ref().and_then(model_cli_arg);
            let cwd = std::env::temp_dir().to_string_lossy().into_owned();
            let out = run_headless_assist(HeadlessAssistOpts {
                agent: "claude".to_string(),
                project_path: cwd,
                prompt: p,
                model: model_arg,
                timeout: std::time::Duration::from_secs(30),
                json_schema: Some(route_schema()),
                output_json: true,
                max_budget_usd: Some(0.3),
            })
            .await;
            let parsed = match out {
                Ok(o) => parse_llm_route_json(o.structured.as_ref(), &o.text, &scored, &known),
                Err(e) => Err(e),
            };
            let d = gate_llm("live-smoke", parsed, &params);
            println!(
                "LIVE_ROUTE_INPUT={} => {}",
                text,
                serde_json::to_string(&d).unwrap()
            );
            assert!(VALID_ACTIONS.contains(&d.action.as_str()));
            if let Some(ref tid) = d.task_id {
                assert!(cards.iter().any(|c| &c.task_id == tid), "never executes fabricated task id");
            }
            if d.action == ACT_CLARIFY {
                assert!(!d.auto_execute, "clarify never auto-executes");
            }
        }
    }
}
