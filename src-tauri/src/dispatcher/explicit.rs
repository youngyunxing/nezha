//! 显式指令解析（纯函数、0ms、不调模型）：
//! 支持 `/new` `/fork` `/fast` `/deep` `/standard`、`@model:<档位或模型id>`、`@已知项目名`、`#会话关键词`。
//! 安全细节：邮箱 `a@b.com` 不触发 `@`；URL `#fragment` 不触发 `#`；路径 `/tmp/foo` 不触发 `/`；
//! 只有完整命中已知项目名的 `@项目名` 才剥离，未知 `@xxx` 保留原需求文字。

use std::collections::HashSet;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ExplicitParse {
    pub force_new: bool,
    pub force_fork: bool,
    pub model_tier: Option<String>,
    pub model_ref: Option<String>,
    pub project_name: Option<String>,
    pub session_hint: Option<String>,
    pub clean_prompt: String,
}

fn is_cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn is_word_like(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || is_cjk(c)
}

fn prev_char(s: &str, byte_pos: usize) -> Option<char> {
    if byte_pos == 0 {
        return None;
    }
    s[..byte_pos].chars().next_back()
}

fn allowed_at_boundary(s: &str, at_pos: usize) -> bool {
    match prev_char(s, at_pos) {
        None => true,
        Some(c) => {
            c.is_whitespace()
                || matches!(
                    c,
                    '，' | '。' | '：' | '；' | '（' | '(' | '【' | '「' | '、' | '！' | '？' | ',' | ':' | ';'
                )
        }
    }
}

/// 收集以空白分隔的 token 字节区间 `(start, end)`。
fn token_spans(s: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in s.char_indices() {
        if ch.is_whitespace() {
            if let Some(st) = start.take() {
                spans.push((st, idx));
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(st) = start {
        spans.push((st, s.len()));
    }
    spans
}

pub(crate) fn parse_explicit(prompt: &str, project_names: &[String]) -> ExplicitParse {
    let mut out = ExplicitParse::default();
    let mut remove_spans: Vec<(usize, usize)> = Vec::new();

    // 1. 整词斜杠指令与 @model: 指令
    for (st, end) in token_spans(prompt) {
        let tok = &prompt[st..end];
        match tok {
            "/new" => {
                out.force_new = true;
                remove_spans.push((st, end));
            }
            "/fork" => {
                out.force_fork = true;
                remove_spans.push((st, end));
            }
            "/fast" | "/deep" | "/standard" => {
                out.model_tier = Some(tok.trim_start_matches('/').to_string());
                remove_spans.push((st, end));
            }
            _ if tok.starts_with("@model:") => {
                let val = tok.trim_start_matches("@model:").trim();
                if matches!(val, "fast" | "deep" | "standard") {
                    out.model_tier = Some(val.to_string());
                    remove_spans.push((st, end));
                } else if !val.is_empty() && val.chars().count() <= 120 && !val.starts_with('-') {
                    out.model_ref = Some(val.to_string());
                    remove_spans.push((st, end));
                }
            }
            _ => {}
        }
    }

    // 2. 已知项目 @项目名（按名字长度从长到短优先匹配）
    let mut names: Vec<&String> = project_names.iter().filter(|n| !n.trim().is_empty()).collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
    for name in names {
        let needle = format!("@{name}");
        let mut found_span: Option<usize> = None;
        for (pos, _) in prompt.match_indices(&needle) {
            let after_pos = pos + needle.len();
            let after_ok = prompt[after_pos..]
                .chars()
                .next()
                .map(|c| !is_word_like(c))
                .unwrap_or(true);
            if allowed_at_boundary(prompt, pos) && after_ok {
                found_span = Some(pos);
                break;
            }
        }
        if let Some(st) = found_span {
            out.project_name = Some(name.clone());
            remove_spans.push((st, st + needle.len()));
            break;
        }
    }

    // 3. #会话关键词（仅在空白/行首边界后）
    if out.session_hint.is_none() {
        for (st, end) in token_spans(prompt) {
            if prompt[st..end].starts_with('#') && end - st > 1 {
                if allowed_at_boundary(prompt, st) {
                    let hint = prompt[st + 1..end].trim();
                    if !hint.is_empty() && hint.chars().count() <= 80 {
                        out.session_hint = Some(hint.to_string());
                        remove_spans.push((st, end));
                        break;
                    }
                }
            }
        }
    }

    // 去重重叠区间后从后往前删除，避免字节下标漂移
    remove_spans.sort_by_key(|(s, _)| *s);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in remove_spans {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    let mut chars_kept = prompt.to_string();
    for (s, e) in merged.into_iter().rev() {
        if chars_kept.is_char_boundary(s) && chars_kept.is_char_boundary(e) {
            chars_kept.replace_range(s..e, " ");
        }
    }
    out.clean_prompt = chars_kept.split_whitespace().collect::<Vec<_>>().join(" ");
    out
}

/// 把 `@model:` 引用（档位名或具体 profile id）解析成合法的 modelTier / modelId。
/// modelId 只在给定 `valid_profile_ids` 内时才采纳，杜绝自造 id。
pub(crate) fn resolve_explicit_model(
    explicit: &ExplicitParse,
    valid_profile_ids: &[String],
) -> (Option<String>, Option<String>) {
    let tier = explicit.model_tier.clone();
    let id = explicit.model_ref.as_ref().and_then(|r| {
        if matches!(r.as_str(), "fast" | "deep" | "standard") {
            None
        } else {
            let base = r.strip_suffix("[1m]").unwrap_or(r);
            valid_profile_ids
                .iter()
                .find(|pid| pid.as_str() == base)
                .cloned()
        }
    });
    let valid_tiers: HashSet<&str> = ["fast", "standard", "deep"].into_iter().collect();
    let tier = tier.filter(|t| valid_tiers.contains(t.as_str()));
    (tier, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        vec!["nezha".to_string(), "my-proj".to_string(), "回测系统".to_string()]
    }

    #[test]
    fn at_project_strips_mention_and_keeps_demand() {
        let e = parse_explicit("@回测系统 帮我加上 ETF 动量过滤", &names());
        assert_eq!(e.project_name.as_deref(), Some("回测系统"));
        assert_eq!(e.clean_prompt, "帮我加上 ETF 动量过滤");
        let e2 = parse_explicit("在 @my-proj 里修一下登录过期", &names());
        assert_eq!(e2.project_name.as_deref(), Some("my-proj"));
        assert!(e2.clean_prompt.contains("修一下登录过期"));
        assert!(!e2.clean_prompt.contains("@my-proj"));
    }

    #[test]
    fn unknown_at_name_keeps_original_prompt() {
        let e = parse_explicit("@不存在的项目 帮我看看这个报错", &names());
        assert_eq!(e.project_name, None);
        assert!(e.clean_prompt.contains("@不存在的项目"));
        assert!(e.clean_prompt.contains("帮我看看这个报错"));
        // 前缀相近的 @nezhaXYZ 不能误匹配项目 nezha
        let e2 = parse_explicit("@nezhaXYZ 的问题", &names());
        assert_eq!(e2.project_name, None);
    }

    #[test]
    fn hash_session_keyword_extracted() {
        let e = parse_explicit("#登录过期 继续把那个单测补上", &names());
        assert_eq!(e.session_hint.as_deref(), Some("登录过期"));
        assert_eq!(e.clean_prompt, "继续把那个单测补上");
        let url_case = parse_explicit("看这个链接 https://example.com/#frag 里的内容", &names());
        assert_eq!(url_case.session_hint, None);
    }

    #[test]
    fn slash_new_fork_and_model_tiers_parsed() {
        let e = parse_explicit("/new 写个统计脚本", &names());
        assert!(e.force_new);
        assert!(!e.force_fork);
        assert_eq!(e.clean_prompt, "写个统计脚本");

        let f = parse_explicit("/fork 试另一种方案", &names());
        assert!(f.force_fork);

        let fast = parse_explicit("/fast 改下变量名", &names());
        assert_eq!(fast.model_tier.as_deref(), Some("fast"));
        let deep = parse_explicit("/deep 重构鉴权模块", &names());
        assert_eq!(deep.model_tier.as_deref(), Some("deep"));
        let m = parse_explicit("@model:deep 分析一下架构", &names());
        assert_eq!(m.model_tier.as_deref(), Some("deep"));
        let explicit_ref = parse_explicit("@model:my-custom-model 跑个任务", &names());
        assert_eq!(explicit_ref.model_ref.as_deref(), Some("my-custom-model"));
        assert_eq!(explicit_ref.model_tier, None);
    }

    #[test]
    fn multiple_directives_combined_cleanly() {
        let e = parse_explicit("/fast @nezha #PTY读取 把缓冲区改大一点", &names());
        assert_eq!(e.model_tier.as_deref(), Some("fast"));
        assert_eq!(e.project_name.as_deref(), Some("nezha"));
        assert_eq!(e.session_hint.as_deref(), Some("PTY读取"));
        assert_eq!(e.clean_prompt, "把缓冲区改大一点");
    }

    #[test]
    fn email_and_paths_do_not_trigger_directives() {
        let e = parse_explicit("把联系邮箱改成 a@b.com，并检查 /tmp/foo 目录", &names());
        assert_eq!(e.project_name, None);
        assert!(!e.force_new && !e.force_fork);
        assert!(e.clean_prompt.contains("a@b.com"));
        assert!(e.clean_prompt.contains("/tmp/foo"));

        // 显式 model_ref 只允许白名单内 profile id
        let (t, id) = resolve_explicit_model(
            &ExplicitParse {
                model_ref: Some("evil-model".to_string()),
                ..Default::default()
            },
            &["good-model".to_string()],
        );
        assert_eq!(t, None);
        assert_eq!(id, None);
    }
}
