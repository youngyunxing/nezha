//! Dispatcher 决策数据结构（serde camelCase 与 `src/types.ts` 一一对应）。

use serde::{Deserialize, Serialize};

pub(crate) const ACT_CONTINUE: &str = "continue_active";
pub(crate) const ACT_RESUME: &str = "resume_inactive";
pub(crate) const ACT_FORK: &str = "fork";
pub(crate) const ACT_NEW: &str = "create_new";
pub(crate) const ACT_CLARIFY: &str = "clarify";

pub(crate) const VALID_ACTIONS: [&str; 5] =
    [ACT_CONTINUE, ACT_RESUME, ACT_FORK, ACT_NEW, ACT_CLARIFY];

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DispatchRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub project_id_hint: Option<String>,
    /// 来源渠道（"desktop" / "wechat" / "feishu"），缺省按桌面处理；用于路由审计遥测与远程默认落点项目
    #[serde(default)]
    pub channel: Option<String>,
    /// 本聊天「上一条」上下文（由调用方按聊天隔离提供，仅窗口期内用于 LLM 判断承接上一条还是新话题）
    #[serde(default)]
    pub followup_context: Option<DispatchFollowupContext>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DispatchFollowupContext {
    #[serde(default)]
    pub last_prompt: String,
    #[serde(default)]
    pub last_task_id: Option<String>,
    #[serde(default)]
    pub last_task_title: String,
    #[serde(default)]
    pub elapsed_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouteCandidate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouteDecision {
    pub request_id: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub confidence: f64,
    pub reason: String,
    pub candidates: Vec<RouteCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    pub auto_execute: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_reason: Option<String>,
    /// 剥离 `/new`、`/fast`、`@项目`、`#会话` 等路由指令后的干净需求文本（前端执行时写入 PTY / 新建任务用，
    /// 避免 `/fast` 等被 Claude TUI 当成自身斜杠命令执行）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_prompt: Option<String>,
}
