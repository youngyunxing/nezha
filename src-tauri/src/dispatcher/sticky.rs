//! 5 分钟 Sticky 短跟进判定（纯函数，0ms）。

use std::collections::HashSet;

use super::audit::{RecentDispatch, RECENT_OK};

pub(crate) const DEFAULT_STICKY_WINDOW_MS: i64 = 5 * 60 * 1000;
/// 远程聊天「上一条关联上下文」窗口：15 分钟（窗口内带追问由 LLM 判关联；超过窗口默认按新需求走原路由）
pub(crate) const FOLLOWUP_CONTEXT_WINDOW_MS: i64 = 15 * 60 * 1000;

fn normalize_short(text: &str) -> String {
    text.trim()
        .trim_end_matches(['。', '！', '!', '？', '?', '，', ',', '.', '～', '~'])
        .trim()
        .to_ascii_lowercase()
}

pub(crate) fn is_short_followup(
    prompt: &str,
    window_ms: i64,
    last_ts: i64,
    now_ms: i64,
) -> bool {
    let elapsed = now_ms - last_ts;
    if elapsed < 0 || elapsed > window_ms {
        return false;
    }
    let raw_len = prompt.trim().chars().count();
    if raw_len == 0 || raw_len > 30 {
        return false;
    }
    let norm = normalize_short(prompt);
    const EXACT: [&str; 20] = [
        "继续", "继续吧", "接着", "接着做", "接着来", "ok", "okay", "好的", "好", "可以", "行",
        "是的", "对", "嗯", "go on", "continue", "go", "再来一次", "再试一次", "再跑一次",
    ];
    if EXACT.contains(&norm.as_str()) {
        return true;
    }
    // 短动作延续句：如「继续改那个函数」「再改一下颜色」长度 ≤12 字
    if norm.chars().count() <= 12
        && (norm.starts_with("继续") || norm.starts_with("接着") || norm.starts_with("再改一下"))
    {
        return true;
    }
    false
}

/// 纯函数：明确的「继续干」动作指令（0ms 快路径用；刻意不含裸「好/OK/可以」，防把简单回执当成继续干活指令）。
pub(crate) fn is_explicit_continue_prompt(prompt: &str) -> bool {
    let raw_len = prompt.trim().chars().count();
    if raw_len == 0 || raw_len > 30 {
        return false;
    }
    let norm = normalize_short(prompt);
    const EXACT: [&str; 19] = [
        "继续", "继续吧", "接着", "接着做", "接着来", "接着干", "继续做", "继续做吧", "接着做吧",
        "继续往下做", "往下做", "按你说的做", "按你说的来", "就这么办", "就这么做", "再来一次",
        "再试一次", "再跑一次", "continue",
    ];
    if EXACT.contains(&norm.as_str()) {
        return true;
    }
    norm.chars().count() <= 12 && norm.starts_with("继续")
}

/// 取最近一次**已成功执行**的派发目标（状态为 RECENT_OK、任务仍存在未删、非 cancelled 由调用方过滤）。
pub(crate) fn find_sticky_target(
    recent: &[RecentDispatch],
    prompt: &str,
    now_ms: i64,
    valid_task_ids: &HashSet<String>,
    window_ms: i64,
) -> Option<String> {
    let last_ok = recent
        .iter()
        .find(|r| r.status == RECENT_OK && r.target_task_id.is_some())?;
    let tid = last_ok.target_task_id.as_deref()?;
    if !valid_task_ids.contains(tid) {
        return None;
    }
    if is_short_followup(prompt, window_ms, last_ok.ts, now_ms) {
        Some(tid.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(ts: i64, status: &str, tid: Option<&str>) -> RecentDispatch {
        RecentDispatch {
            request_id: format!("r-{ts}"),
            ts,
            prompt_excerpt: "原需求".to_string(),
            action: "continue_active".to_string(),
            target_task_id: tid.map(str::to_string),
            target_project_id: Some("p1".to_string()),
            status: status.to_string(),
            reason: "test".to_string(),
            block_reason: None,
            auto_execute: true,
            channel: None,
        }
    }

    #[test]
    fn short_followup_within_window_matches() {
        let now = 1_000_000i64;
        assert!(is_short_followup("继续", 300_000, now - 60_000, now));
        assert!(is_short_followup("好的！", 300_000, now - 10_000, now));
        assert!(is_short_followup("OK", 300_000, now - 299_000, now));
        assert!(is_short_followup("继续改一下颜色", 300_000, now - 1000, now));
    }

    #[test]
    fn explicit_continue_prompt_matches_action_words_only() {
        assert!(is_explicit_continue_prompt("继续"));
        assert!(is_explicit_continue_prompt("接着做吧！"));
        assert!(is_explicit_continue_prompt("按你说的做"));
        assert!(is_explicit_continue_prompt("继续改一下颜色"));
        assert!(!is_explicit_continue_prompt("好的"));
        assert!(!is_explicit_continue_prompt("ok"));
        assert!(!is_explicit_continue_prompt("再帮我写一个新脚本"));
        assert!(!is_explicit_continue_prompt(""));
    }

    #[test]
    fn stale_or_long_specific_request_does_not_match() {
        let now = 1_000_000i64;
        assert!(!is_short_followup("继续", 300_000, now - 301_000, now));
        assert!(!is_short_followup("再改一下登录页的 token 刷新逻辑并补单测", 300_000, now - 1000, now));
        assert!(!is_short_followup("好的", 300_000, now + 10_000, now), "未来时间戳不命中");
    }

    #[test]
    fn sticky_requires_recent_executed_ok_and_valid_target() {
        let now = 1_000_000i64;
        let valid = HashSet::from(["t-live".to_string()]);
        let items_ok = vec![rec(now - 5000, RECENT_OK, Some("t-live"))];
        assert_eq!(
            find_sticky_target(&items_ok, "继续", now, &valid, 300_000).as_deref(),
            Some("t-live")
        );

        // 状态还是 decided（前端尚未执行成功）不触发 sticky
        let items_decided = vec![rec(now - 5000, "decided", Some("t-live"))];
        assert_eq!(find_sticky_target(&items_decided, "继续", now, &valid, 300_000), None);

        // 目标已删除（不在 valid 集合）不触发 sticky
        assert_eq!(find_sticky_target(&items_ok, "继续", now, &HashSet::new(), 300_000), None);
        assert_eq!(find_sticky_target(&[], "继续", now, &valid, 300_000), None);
    }
}
