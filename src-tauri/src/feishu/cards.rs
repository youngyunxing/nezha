//! 飞书卡片 JSON 2.0 构造纯函数（按钮直接放 `body.elements`，使用 `behaviors` 回传以触发新版 `card.action.trigger`）。

use serde_json::{json, Value};

use super::model::clean_text;

pub(crate) fn action_label_zh(action: &str) -> &'static str {
    match action {
        "continue_active" => "转入会话",
        "resume_inactive" => "唤醒会话",
        "create_new" => "新建会话",
        "fork" => "分叉会话",
        "clarify" => "待澄清/确认",
        _ => "派发",
    }
}

pub(crate) fn model_label_friendly(tier: Option<&str>, model_id: Option<&str>) -> String {
    let tier_zh = match tier {
        Some("deep") => Some("高级 / 复杂"),
        Some("fast") => Some("基础 / 快速"),
        Some("standard") => Some("标准档"),
        _ => None,
    };
    match (tier_zh, model_id.filter(|s| !s.is_empty())) {
        (Some(tz), Some(mid)) => format!("{tz}（{mid}）"),
        (Some(tz), None) => tz.to_string(),
        (None, Some(mid)) => mid.to_string(),
        (None, None) => "按会话默认模型".to_string(),
    }
}

pub(crate) fn exec_result_label_zh(result: &str) -> &str {
    match result {
        "sent" => "已发送到目标会话",
        "created" => "已新建会话并提交需求",
        "resumed_with_prompt" => "已唤醒会话并提交需求",
        "queued" => "已加入排队，会话空闲后自动发送",
        "blocked_input_required" => "目标会话正在等待权限/提问确认，未自动代按（请到桌面处理）",
        "need_trust" => "目录尚未通过 Claude 信任确认，请先在桌面打开该目录完成信任",
        "need_reconnect" => "目标会话进程仍在后台运行但终端断开，请先在分流桌面端重连",
        "failed" => "执行失败（详情见桌面任务与错误提示）",
        other => other,
    }
}

fn button(text: &str, btn_type: &str, value: Value) -> Value {
    json!({
        "tag": "button",
        "type": btn_type,
        "text": { "tag": "plain_text", "content": text },
        "behaviors": [{ "type": "callback", "value": value }]
    })
}

pub(crate) fn build_card_2(title: &str, template: &str, markdown_lines: &[String], buttons: Vec<Value>) -> Value {
    let mut elements: Vec<Value> = Vec::new();
    let joined = truncate_md(&markdown_lines.join("\n\n"), 10_000);
    elements.push(json!({ "tag": "div", "text": { "tag": "lark_md", "content": joined } }));
    for b in buttons.into_iter().take(8) {
        elements.push(b);
    }
    json!({
        "schema": "2.0",
        "config": { "wide_screen_mode": true, "update_multi": true },
        "header": {
            "title": { "tag": "plain_text", "content": truncate_md(title, 80) },
            "template": if template.is_empty() { "blue" } else { template }
        },
        "body": { "elements": elements }
    })
}

fn truncate_md(s: &str, max: usize) -> String {
    // 去掉可能扰乱飞书卡片渲染的控制字符，保留换行与常见 Markdown
    let clean: String = s.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').collect();
    let (t, truncated) = crate::autonomy::store::truncate_chars(&clean, max);
    if truncated { format!("{t}\n…（内容过长已截断）") } else { t }
}

pub(crate) fn card_to_content_string(card: &Value) -> String {
    serde_json::to_string(card).unwrap_or_else(|_| "{\"msg_type\":\"text\"}".to_string())
}

pub(crate) struct RouteCardInfo<'a> {
    pub title: &'a str,
    pub template: &'a str,
    pub project_name: Option<&'a str>,
    pub task_label: Option<&'a str>,
    pub action: &'a str,
    pub reason: &'a str,
    pub model_tier: Option<&'a str>,
    pub model_id: Option<&'a str>,
    pub confidence: f64,
    pub auto_execute: bool,
    pub block_reason: Option<&'a str>,
    pub prompt_excerpt: &'a str,
}

pub(crate) fn build_route_card(info: &RouteCardInfo<'_>, confirm_token: Option<&str>, request_id: &str) -> Value {
    let conf_pct = format!("{:.0}%", (info.confidence * 100.0).clamp(0.0, 100.0));
    let mode_str = if info.auto_execute { "直接执行（高置信自动放行）" } else { "需确认（未自动下发执行）" };
    let mut lines = vec![
        format!("**目标项目**：{}", info.project_name.unwrap_or("待确认")),
        format!("**目标会话**：{}", info.task_label.unwrap_or("（新建/待选）")),
        format!("**动作**：{} · **模型**：{}", action_label_zh(info.action), model_label_friendly(info.model_tier, info.model_id)),
        format!("**置信度**：{conf_pct} · **执行方式**：{mode_str}"),
        format!("**理由**：{}", clean_text(info.reason, 300)),
    ];
    if let Some(br) = info.block_reason.filter(|s| !s.is_empty()) {
        lines.push(format!("**当前未自动执行原因**：`{br}`"));
    }
    lines.push(format!("**需求**：{}", clean_text(info.prompt_excerpt, 300)));
    lines.push("---\n提示：权限确认/AskUserQuestion 仍需回到分流桌面端 处理，飞书不会代批权限。".to_string());

    let mut buttons: Vec<Value> = Vec::new();
    if let Some(tok) = confirm_token.filter(|t| !t.is_empty()) {
        buttons.push(button("确认执行", "primary", json!({ "action": "confirm_route", "token": tok, "requestId": request_id })));
        buttons.push(button("忽略本次", "default", json!({ "action": "ignore_route", "token": tok, "requestId": request_id })));
    }
    if !request_id.is_empty() {
        buttons.push(button("不是这个 / 纠正", "default", json!({ "action": "wrong_route", "requestId": request_id })));
    }
    build_card_2(info.title, info.template, &lines, buttons)
}

pub(crate) fn build_progress_card(action: &str, target_label: &str, note: &str, request_id: &str) -> Value {
    build_card_2(
        "分流 · 已接收与排队进度",
        "blue",
        &[
            format!("**目标**：{target_label}"),
            format!("**动作**：{action}"),
            format!("**进度**：{note}"),
        ],
        vec![button("不是这个 / 纠正", "default", json!({ "action": "wrong_route", "requestId": request_id }))],
    )
}

pub(crate) fn build_final_card(action: &str, result: &str, target_label: &str, detail: Option<&str>, request_id: &str) -> Value {
    let ok = matches!(result, "sent" | "created" | "resumed_with_prompt");
    let queued = result == "queued";
    let tpl = if ok { "green" } else if queued { "blue" } else { "orange" };
    let mut lines = vec![
        format!("**目标会话**：{target_label}"),
        format!("**动作**：{action} · **结果**：{}", exec_result_label_zh(result)),
    ];
    if let Some(d) = detail.filter(|s| !s.trim().is_empty()) {
        lines.push(format!("**说明**：{}", clean_text(d, 400)));
    }
    if result != "queued" {
        lines.push("---\n请到分流桌面端 查看会话最新输出与权限请求。窗口隐藏或未自动跳转时会话仍照常运行。".to_string());
    }
    let buttons = if request_id.is_empty() {
        vec![]
    } else {
        vec![button("不是这个 / 纠正", "default", json!({ "action": "wrong_route", "requestId": request_id }))]
    };
    build_card_2(if result == "queued" { "分流 · 排队进度" } else { "分流 · 执行结果回执" }, tpl, &lines, buttons)
}

pub(crate) fn build_help_card(online_note: &str) -> Value {
    build_card_2(
        "Flow Router（分流）远程入口",
        "indigo",
        &[
            "直接发送自然语言需求即可自动路由到对应项目/会话（与桌面 ⌘K 统一入口同一套路由决策）。".to_string(),
            "**可用指令**：\n`/bind <任务名或ID关键词>`：把当前单聊/话题绑定到指定会话\n`/bind`：绑定到本会话最近一次目标任务\n`/unbind`：解除当前会话绑定\n`/status`：查看连接与绑定状态".to_string(),
            "**支持路由前缀**：`/new`、`@项目名`、`#关键词`、`/fast`、`/deep`。".to_string(),
            "**安全边界**：默认 fail-closed 白名单；权限审批/问答确认只在分流桌面端 处理；卡片确认按钮 10 分钟内有效且一次性使用；分流 App 完全退出后暂停响应，不会离线守护执行。".to_string(),
            format!("**当前状态**：{}", clean_text(online_note, 200)),
        ],
        vec![],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_json2_uses_body_elements_buttons_with_behaviors_callback_no_action_module() {
        let card = build_route_card(
            &RouteCardInfo {
                title: "分流 · 路由回执",
                template: "blue",
                project_name: Some("Nezha"),
                task_label: Some("修登录"),
                action: "continue_active",
                reason: "最近活跃会话",
                model_tier: Some("deep"),
                model_id: Some("kimi-k3"),
                confidence: 0.92,
                auto_execute: false,
                block_reason: Some("low_confidence"),
                prompt_excerpt: "继续修",
            },
            Some("tok_123"),
            "req_1",
        );
        assert_eq!(card["schema"], "2.0");
        let els = card["body"]["elements"].as_array().unwrap();
        assert!(els.iter().all(|e| e["tag"] != "action"), "card 2.0 forbids action tag module");
        let btns: Vec<&Value> = els.iter().filter(|e| e["tag"] == "button").collect();
        assert_eq!(btns.len(), 3);
        for b in &btns {
            assert_eq!(b["behaviors"][0]["type"], "callback");
            assert!(b.get("value").is_none(), "button value must live inside behaviors[].value not legacy value");
        }
        assert_eq!(btns[0]["behaviors"][0]["value"]["action"], "confirm_route");
        assert_eq!(btns[0]["behaviors"][0]["value"]["token"], "tok_123");

        let s = card_to_content_string(&card);
        let roundtrip: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(roundtrip["header"]["title"]["content"], "分流 · 路由回执");
        // 模型档位显示友好名
        assert_eq!(model_label_friendly(Some("fast"), None), "基础 / 快速");
        assert_eq!(model_label_friendly(Some("deep"), Some("k")), "高级 / 复杂（k）");
    }
}
