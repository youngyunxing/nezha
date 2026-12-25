//! `CLAUDE.md` 托管区块同步（A4 两条硬护栏 + 与动态注入严格互斥）：
//! 1. **纯引用指针保护**：全文 trim 后匹配 `^@\S+\s*$`（如本仓库 `@AGENTS.md`）→ 零字节改动，规则全走 hook 动态注入；
//! 2. **手改冲突保护**：存在 `sync-state` 且磁盘区块 hash 与上次写入不一致 → 停写不覆盖，保留磁盘内容并标冲突；
//! 3. **互斥不重不漏**：`nativeSynced` 取「同步后磁盘托管区块里实际存在的 ruleId 集合」，这些规则不进 `inject-index` 的
//!    `rules` 数组；其余 active 规则全部进 `inject-index`。开关关闭或跳过写入 → 自动回落纯动态注入。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::Local;
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::error_sig::ErrorSignatureRecord;
use super::inject::{build_index, empty_index, index_path_in, write_index_atomic, IndexRuleInput};
use super::rules::Rule;
use super::store::{hash16_hex, read_json_from, validate_id_component, write_json_atomic, write_text_atomic};

pub(crate) const START_FULL: &str = "<!-- nezha:rules:start:v1 (managed by Nezha; do not edit inside) -->";
pub(crate) const START_PREFIX: &str = "<!-- nezha:rules:start:";
pub(crate) const END_FULL: &str = "<!-- nezha:rules:end:v1 -->";
const MAX_CLAUDE_MD_READ: u64 = 2 * 1024 * 1024;
const MAX_NATIVE_CHARS: usize = 2500;
const MAX_NATIVE_RULES: usize = 30;

fn pointer_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?s)^\s*@\S+\s*$").unwrap())
}

fn rule_id_in_block_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?m)^- \[(r_[A-Za-z0-9]+)\]").unwrap())
}

/// 纯引用指针判定（§5.4 护栏 1）：`^@\S+\s*$`（允许多行空白/尾部换行，但正文只有一个 `@路径` token）。
pub(crate) fn is_pure_pointer_claude_md(content: &str) -> bool {
    pointer_re().is_match(content)
}

/// 找托管区块字节范围 `(start, end)`（`end` 为 `END_FULL` 末尾，不含其后换行）。
/// 与写入侧约定一致：写入时插入的 span 恰好是 `s[start..end]`，因此 round-trip hash 完全一致。
pub(crate) fn find_managed_span(text: &str) -> Option<(usize, usize)> {
    let st = text.find(START_PREFIX)?;
    let start_marker_close = text[st..].find("-->")? + st + 3;
    let end_rel = text[start_marker_close..].find(END_FULL)?;
    let end = start_marker_close + end_rel + END_FULL.len();
    Some((st, end))
}

pub(crate) fn extract_managed_span(text: &str) -> Option<&str> {
    find_managed_span(text).map(|(s, e)| &text[s..e])
}

pub(crate) fn extract_rule_ids_from_span(span: &str) -> HashSet<String> {
    rule_id_in_block_re().captures_iter(span).map(|c| c[1].to_string()).collect()
}

pub(crate) fn active_project_rules_for_native(rules: &[Rule]) -> Vec<&Rule> {
    let mut list: Vec<&Rule> = rules
        .iter()
        .filter(|r| r.status == "active" && r.scope == "project")
        .collect();
    list.sort_by(|a, b| {
        let rank = |k: &str| match k {
            "safety" => 0,
            "preference" => 1,
            "pitfall" => 2,
            _ => 3,
        };
        rank(&a.kind)
            .cmp(&rank(&b.kind))
            .then(b.updated_at.cmp(&a.updated_at))
            .then(a.id.cmp(&b.id))
    });
    list.truncate(MAX_NATIVE_RULES);
    list
}

/// 渲染托管区块 span（不含尾部换行）：`START_FULL\nbody\nEND_FULL`。
pub(crate) fn render_managed_block_span(rules: &[Rule]) -> String {
    let sorted = active_project_rules_for_native(rules);
    let mut body = String::from("## 项目规则（Nezha 自动维护）\n");
    for r in sorted {
        let line = format!(
            "- [{}] {}（原因：{}）\n",
            r.id,
            crate::dispatcher::index::sanitize_snippet(&r.statement, 160),
            crate::dispatcher::index::sanitize_snippet(&r.rationale, 48)
        );
        let prospective = body.chars().count() + line.chars().count();
        if prospective > MAX_NATIVE_CHARS {
            continue;
        }
        body.push_str(&line);
    }
    format!("{START_FULL}\n{body}{END_FULL}")
}

/// 纯函数：替换/追加（`Some(span)`）或移除（`None`）托管区块，用户手写内容永不移动或删除。
pub(crate) fn apply_managed_block(existing: &str, new_span: Option<&str>) -> String {
    match (find_managed_span(existing), new_span) {
        (Some((s, e)), Some(span)) => format!("{}{}{}", &existing[..s], span, &existing[e..]),
        (Some((s, e)), None) => {
            let head = existing[..s].trim_end_matches('\n');
            let tail = existing[e..].trim_start_matches('\n');
            let tail_clean = tail.trim_end_matches('\n');
            if head.trim().is_empty() && tail_clean.is_empty() {
                String::new()
            } else if head.trim().is_empty() {
                format!("{tail_clean}\n")
            } else if tail_clean.is_empty() {
                format!("{head}\n")
            } else {
                format!("{head}\n\n{tail_clean}\n")
            }
        }
        (None, Some(span)) => {
            if existing.trim().is_empty() {
                format!("{span}\n")
            } else {
                format!("{}\n\n{span}\n", existing.trim_end_matches('\n'))
            }
        }
        (None, None) => existing.to_string(),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
struct ClaudeMdSyncState {
    block_hash: String,
    synced_rule_ids: Vec<String>,
    updated_at: i64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SyncOutcome {
    pub wrote: bool,
    pub skipped_reason: Option<String>,
    pub conflict: bool,
    pub synced_rule_ids: HashSet<String>,
}

fn sync_state_path(base: &Path, project_id: &str) -> Result<PathBuf, String> {
    validate_id_component(project_id)?;
    Ok(base.join("rules").join("sync-state").join(format!("{project_id}.json")))
}

fn write_backup_before_change(base: &Path, project_id: &str, previous_content: &str) -> Result<(), String> {
    validate_id_component(project_id)?;
    let ts = Local::now().format("%Y%m%d%H%M%S%3f");
    let p = base.join("rules").join("sync").join(project_id).join(format!("{ts}.md"));
    write_text_atomic(&p, previous_content)
}

fn write_claude_md_preserving_mode(path: &Path, content: &str, existed_before: bool) -> Result<(), String> {
    let prev_mode = if existed_before {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(path).ok().map(|m| m.permissions().mode() & 0o777)
        }
        #[cfg(not(unix))]
        {
            None::<u32>
        }
    } else {
        None
    };
    write_text_atomic(path, content)?;
    #[cfg(unix)]
    if let Some(mode) = prev_mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }
    Ok(())
}

fn read_claude_md_if_safe(path: &Path, project_root: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    // symlink 逃逸检查：CLAUDE.md 软链指到项目外时拒绝读写
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            let canon_target = fs::canonicalize(path).map_err(|e| format!("canonicalize CLAUDE.md symlink: {e}"))?;
            let canon_root = fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
            if !canon_target.starts_with(&canon_root) {
                return Err("CLAUDE.md symlink points outside project root".to_string());
            }
        }
    }
    let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len > MAX_CLAUDE_MD_READ {
        return Err("CLAUDE.md exceeds 2MB limit for auto sync".to_string());
    }
    fs::read_to_string(path).map(Some).map_err(|e| format!("read CLAUDE.md: {e}"))
}

fn disk_synced_ids(existing: Option<&str>) -> HashSet<String> {
    existing
        .and_then(extract_managed_span)
        .map(extract_rule_ids_from_span)
        .unwrap_or_default()
}

fn save_sync_state(base: &Path, project_id: &str, block_hash: &str, ids: &HashSet<String>) -> Result<(), String> {
    let mut sorted: Vec<String> = ids.iter().cloned().collect();
    sorted.sort();
    let st = ClaudeMdSyncState {
        block_hash: block_hash.to_string(),
        synced_rule_ids: sorted,
        updated_at: Local::now().timestamp_millis(),
    };
    write_json_atomic(&sync_state_path(base, project_id)?, &st)
}

/// 同步单个项目的 `CLAUDE.md` 托管区块（调用方需持有 rules 写锁或测试串行调用）。
pub(crate) fn sync_project_claude_md_in(
    base: &Path,
    project_id: &str,
    project_root: &str,
    rules: &[Rule],
    native_sync_enabled: bool,
    force_overwrite: bool,
) -> SyncOutcome {
    let mut out = SyncOutcome::default();
    if project_root.trim().is_empty() {
        out.skipped_reason = Some("project_root_unknown".into());
        return out;
    }
    let root_path = Path::new(project_root);
    let md_path = root_path.join("CLAUDE.md");
    let existed_before = md_path.exists();
    let existing: Option<String> = match read_claude_md_if_safe(&md_path, root_path) {
        Ok(v) => v,
        Err(e) => {
            out.skipped_reason = Some(e);
            return out;
        }
    };

    // 开关关闭：移除我们自己的托管区块，所有规则回动态注入（纯指针文件本来就不写，不动）。
    if !native_sync_enabled {
        if let Some(text) = existing.as_deref() {
            if find_managed_span(text).is_some() {
                let sst: ClaudeMdSyncState = read_json_from(&sync_state_path(base, project_id).unwrap_or_default(), ClaudeMdSyncState::default());
                let disk_hash = extract_managed_span(text).map(hash16_hex).unwrap_or_default();
                let hand_edited = !sst.block_hash.is_empty() && disk_hash != sst.block_hash && !force_overwrite;
                if hand_edited {
                    out.conflict = true;
                    out.synced_rule_ids = disk_synced_ids(existing.as_deref());
                    return out;
                }
                let next = apply_managed_block(text, None);
                if next != text {
                    let _ = write_backup_before_change(base, project_id, text);
                    if write_claude_md_preserving_mode(&md_path, &next, true).is_ok() {
                        out.wrote = true;
                    }
                }
                let _ = save_sync_state(base, project_id, "", &HashSet::new());
            }
        }
        let final_text = fs::read_to_string(&md_path).ok();
        out.synced_rule_ids = disk_synced_ids(final_text.as_deref());
        return out;
    }

    // 护栏 1：纯 @指针 文件永不写入（0 字节改动）
    if let Some(text) = existing.as_deref() {
        if is_pure_pointer_claude_md(text) {
            out.skipped_reason = Some("pointer_only".to_string());
            let _ = save_sync_state(base, project_id, "", &HashSet::new());
            out.synced_rule_ids = HashSet::new(); // 指针文件无托管区块 → 全部走动态注入
            return out;
        }
    }

    let active_project_rules: Vec<Rule> = active_project_rules_for_native(rules).into_iter().cloned().collect();
    if active_project_rules.is_empty() {
        // 无需要常驻的规则：若磁盘有旧托管区块且无手改冲突则移除
        if let Some(text) = existing.as_deref() {
            if find_managed_span(text).is_some() {
                let sst: ClaudeMdSyncState = read_json_from(&sync_state_path(base, project_id).unwrap_or_default(), ClaudeMdSyncState::default());
                let disk_hash = extract_managed_span(text).map(hash16_hex).unwrap_or_default();
                if !sst.block_hash.is_empty() && disk_hash != sst.block_hash && !force_overwrite {
                    out.conflict = true;
                    out.synced_rule_ids = disk_synced_ids(Some(text));
                    return out;
                }
                let next = apply_managed_block(text, None);
                if next != text {
                    let _ = write_backup_before_change(base, project_id, text);
                    if write_claude_md_preserving_mode(&md_path, &next, true).is_ok() {
                        out.wrote = true;
                    }
                }
            }
        }
        let _ = save_sync_state(base, project_id, "", &HashSet::new());
        let final_text = fs::read_to_string(&md_path).ok();
        out.synced_rule_ids = disk_synced_ids(final_text.as_deref());
        return out;
    }

    let new_span = render_managed_block_span(&active_project_rules);

    // 护栏 2：手改冲突保护
    let disk_span = existing.as_deref().and_then(extract_managed_span);
    if let Some(span_on_disk) = disk_span {
        let sst_path = sync_state_path(base, project_id).unwrap_or_default();
        let sst: ClaudeMdSyncState = read_json_from(&sst_path, ClaudeMdSyncState::default());
        let disk_hash = hash16_hex(span_on_disk);
        if sst_path.exists() && !sst.block_hash.is_empty() && disk_hash != sst.block_hash && !force_overwrite {
            out.conflict = true;
            out.synced_rule_ids = extract_rule_ids_from_span(span_on_disk);
            if let Some(first) = active_project_rules.first() {
                crate::telemetry::emit(
                    "rule.rejected",
                    None,
                    Some(project_id),
                    None,
                    "host",
                    serde_json::json!({ "ruleId": first.id, "reason": "claude_md_manual_edit_conflict" }),
                );
            }
            return out;
        }
    }

    let current = existing.clone().unwrap_or_default();
    let next = apply_managed_block(&current, Some(&new_span));
    let new_hash = hash16_hex(&new_span);
    if next != current {
        if existed_before {
            let _ = write_backup_before_change(base, project_id, &current);
        }
        if write_claude_md_preserving_mode(&md_path, &next, existed_before).is_err() {
            out.skipped_reason = Some("write_failed".to_string());
            out.synced_rule_ids = disk_synced_ids(existing.as_deref());
            return out;
        }
        out.wrote = true;
    }
    let desired_ids: HashSet<String> = active_project_rules.iter().map(|r| r.id.clone()).collect();
    let _ = save_sync_state(base, project_id, &new_hash, &desired_ids);
    out.synced_rule_ids = desired_ids;
    out
}

fn rule_to_index_input(r: &Rule) -> IndexRuleInput {
    IndexRuleInput {
        id: r.id.clone(),
        statement: r.statement.clone(),
        scope: match r.scope.as_str() {
            "global" => "global".into(),
            "category" => "category".into(),
            _ => "project".into(),
        },
        origin: if r.origin == "manual" { "manual".into() } else { "auto".into() },
        keywords: r.triggers.iter().map(|t| t.value.clone()).collect(),
        category: r.category.clone(),
    }
}

/// 完整重建单个项目的托管区块 + `inject-index`（先 sync 拿最终落盘 synced ids，再排除它们构建动态索引）。
/// `category_rules` 为与该项目技术栈分类匹配的 category 规则（只取 active 入动态索引，不进 CLAUDE.md 常驻区块）。
pub(crate) fn rebuild_project_index_in(
    base: &Path,
    project_id: &str,
    project_root: &str,
    project_rules: &[Rule],
    global_rules: &[Rule],
    pitfalls: &[ErrorSignatureRecord],
    inject_enabled: bool,
    native_sync_enabled: bool,
    category_rules: &[Rule],
) -> Result<(), String> {
    validate_id_component(project_id)?;
    let sync = sync_project_claude_md_in(base, project_id, project_root, project_rules, native_sync_enabled, false);
    let path = index_path_in(base, project_id)?;
    if !inject_enabled {
        return write_index_atomic(&path, &empty_index(project_id, Local::now().timestamp_millis()));
    }
    let mut entries: Vec<IndexRuleInput> = Vec::new();
    for r in project_rules {
        if r.status == "active" && r.scope == "project" {
            entries.push(rule_to_index_input(r));
        }
    }
    for r in global_rules {
        if r.status == "active" && r.scope == "global" {
            entries.push(rule_to_index_input(r));
        }
    }
    for r in category_rules {
        if r.status == "active" && r.scope == "category" {
            entries.push(rule_to_index_input(r));
        }
    }
    let idx = build_index(project_id, &entries, pitfalls, &sync.synced_rule_ids, Local::now().timestamp_millis());
    write_index_atomic(&path, &idx)
}

/// 分类独立索引 `inject-index/cat-<slug>.json`（≤20KB 独立预算，不含 pitfalls；0 条写空索引清陈旧文件）。
pub(crate) fn rebuild_category_index_in(
    base: &Path,
    slug: &str,
    category_rules: &[Rule],
    inject_enabled: bool,
) -> Result<(), String> {
    let clean_slug = super::categories::validate_category_slug(slug)?;
    let key = format!("cat-{clean_slug}");
    let path = index_path_in(base, &key)?;
    if !inject_enabled {
        return write_index_atomic(&path, &empty_index(&key, Local::now().timestamp_millis()));
    }
    let entries: Vec<IndexRuleInput> = category_rules
        .iter()
        .filter(|r| {
            r.status == "active"
                && r.scope == "category"
                && r.category.as_deref().map(|c| c == clean_slug).unwrap_or(false)
        })
        .map(rule_to_index_input)
        .collect();
    let idx = build_index(&key, &entries, &[], &HashSet::new(), Local::now().timestamp_millis());
    write_index_atomic(&path, &idx)
}

pub(crate) fn rebuild_global_index_in(
    base: &Path,
    global_rules: &[Rule],
    inject_enabled: bool,
) -> Result<(), String> {
    let path = index_path_in(base, "global")?;
    if !inject_enabled {
        return write_index_atomic(&path, &empty_index("global", Local::now().timestamp_millis()));
    }
    let entries: Vec<IndexRuleInput> = global_rules
        .iter()
        .filter(|r| r.status == "active" && r.scope == "global")
        .map(rule_to_index_input)
        .collect();
    let idx = build_index("global", &entries, &[], &HashSet::new(), Local::now().timestamp_millis());
    write_index_atomic(&path, &idx)
}

/// 只读检查当前项目 `CLAUDE.md` 托管区块是否处于手改冲突状态（供概览角标展示，不写任何文件）。
pub(crate) fn has_claude_md_conflict_in(base: &Path, project_id: &str, project_root: &str) -> bool {
    if project_root.trim().is_empty() {
        return false;
    }
    let Ok(sst_path) = sync_state_path(base, project_id) else { return false };
    if !sst_path.exists() {
        return false;
    }
    let sst: ClaudeMdSyncState = read_json_from(&sst_path, ClaudeMdSyncState::default());
    if sst.block_hash.is_empty() {
        return false;
    }
    let Ok(Some(text)) = read_claude_md_if_safe(&Path::new(project_root).join("CLAUDE.md"), Path::new(project_root)) else {
        return false;
    };
    match extract_managed_span(&text) {
        Some(span) => hash16_hex(span) != sst.block_hash,
        None => false,
    }
}

/// 冲突处理：`use_disk` 接受当前磁盘托管区块为新基线（更新 sync-state hash，不改动 CLAUDE.md）；
/// `use_rules` 用规则库覆盖托管区块（先备份，传 `force_overwrite=true` 跳过一次护栏 2 后恢复护栏）。
pub(crate) fn resolve_conflict_in(
    base: &Path,
    project_id: &str,
    project_root: &str,
    rules: &[Rule],
    resolution: &str,
) -> Result<(), String> {
    match resolution {
        "use_disk" => {
            let md_path = Path::new(project_root).join("CLAUDE.md");
            let text = fs::read_to_string(&md_path).map_err(|e| format!("read CLAUDE.md: {e}"))?;
            let span = extract_managed_span(&text).unwrap_or("");
            let ids = extract_rule_ids_from_span(span);
            save_sync_state(base, project_id, &hash16_hex(span), &ids)
        }
        "use_rules" => {
            let out = sync_project_claude_md_in(base, project_id, project_root, rules, true, true);
            if out.conflict || out.skipped_reason.is_some() {
                return Err(out.skipped_reason.unwrap_or_else(|| "resolve conflict failed".to_string()));
            }
            Ok(())
        }
        _ => Err("invalid conflict resolution".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::rules::{RuleEvidence, RuleStats, RuleTrigger};
    use crate::autonomy::store::test_support::temp_dir;

    fn rule(id: &str, stmt: &str, kind: &str, status: &str, scope: &str, updated: i64) -> Rule {
        Rule {
            id: id.into(),
            title: stmt.into(),
            statement: stmt.into(),
            kind: kind.into(),
            triggers: vec![RuleTrigger { kind: "keyword".into(), value: "build".into() }],
            scope: scope.into(),
            project_id: Some("p1".into()),
            category: None,
            rationale: "测试依据".into(),
            evidence: RuleEvidence { worklog_ids: vec!["w1".into()], error_signatures: None, session_ids: None, user_quote: None, commit: None },
            version: 1,
            status: status.into(),
            origin: "auto".into(),
            confidence: 0.8,
            stats: RuleStats { hits: 0, good_hits: 0, violations: 0, last_hit_at: None },
            created_at: 1,
            updated_at: updated,
            activated_at: None,
            activated_by: None,
            risk: Some("low".into()),
            conflicts_with: Vec::new(),
        }
    }

    #[test]
    fn pointer_detection_matches_exact_rule() {
        assert!(is_pure_pointer_claude_md("@AGENTS.md\n"));
        assert!(is_pure_pointer_claude_md("  @docs/AGENTS.md  "));
        assert!(!is_pure_pointer_claude_md("# 项目\n@AGENTS.md\n"));
        assert!(!is_pure_pointer_claude_md("@a.md @b.md"));
        assert!(!is_pure_pointer_claude_md(""));
    }

    #[test]
    fn block_render_replace_remove_roundtrip_keeps_user_prose() {
        let rules = vec![rule("r_a1", "构建用临时 outDir", "preference", "active", "project", 10)];
        let orig = "# 手写标题\n\n这里是用户自己的说明。\n";
        let added = apply_managed_block(orig, Some(&render_managed_block_span(&rules)));
        assert!(added.contains("## 项目规则（Nezha 自动维护）"));
        assert!(added.contains("这里是用户自己的说明。"));
        let span1 = extract_managed_span(&added).unwrap().to_string();
        assert_eq!(hash16_hex(&span1), hash16_hex(&render_managed_block_span(&rules)));

        let removed = apply_managed_block(&added, None);
        assert_eq!(removed, orig, "append then remove returns exact original user bytes");
        assert_eq!(apply_managed_block(&removed, None), removed, "idempotent remove");
    }

    #[test]
    fn pure_pointer_file_never_modified_and_rules_go_dynamic() {
        let tmp = temp_dir("claude-ptr");
        let base = tmp.path.join("autonomy");
        let proj = tmp.path.join("proj");
        fs::create_dir_all(&proj).unwrap();
        fs::write(proj.join("CLAUDE.md"), "@AGENTS.md\n").unwrap();
        let rules = vec![rule("r_ptr", "构建要用临时目录", "process", "active", "project", 10)];
        let sync = sync_project_claude_md_in(&base, "p1", &proj.to_string_lossy(), &rules, true, false);
        assert_eq!(sync.skipped_reason.as_deref(), Some("pointer_only"));
        assert!(!sync.wrote);
        assert_eq!(fs::read_to_string(proj.join("CLAUDE.md")).unwrap(), "@AGENTS.md\n");

        rebuild_project_index_in(&base, "p1", &proj.to_string_lossy(), &rules, &[], &[], true, true, &[]).unwrap();
        let idx_raw = fs::read_to_string(index_path_in(&base, "p1").unwrap()).unwrap();
        assert!(idx_raw.contains("r_ptr"), "pointer-skipped rule falls back to dynamic index");
    }

    #[test]
    fn normal_sync_writes_block_marks_native_synced_and_disabling_removes_block() {
        let tmp = temp_dir("claude-sync");
        let base = tmp.path.join("autonomy");
        let proj = tmp.path.join("proj");
        fs::create_dir_all(&proj).unwrap();
        fs::write(proj.join("CLAUDE.md"), "# 项目说明\n").unwrap();
        let r1 = rule("r_sync1", "构建用临时目录", "process", "active", "project", 10);
        let rules = vec![r1];

        rebuild_project_index_in(&base, "p1", &proj.to_string_lossy(), &rules, &[], &[], true, true, &[]).unwrap();
        let md1 = fs::read_to_string(proj.join("CLAUDE.md")).unwrap();
        assert!(md1.contains("r_sync1") && md1.contains("# 项目说明"));
        let idx1 = fs::read_to_string(index_path_in(&base, "p1").unwrap()).unwrap();
        assert!(!idx1.contains("r_sync1"), "nativeSynced rule excluded from dynamic rules");

        // 关闭 native_sync → 移除托管区块、保留用户原文，规则回到动态索引
        rebuild_project_index_in(&base, "p1", &proj.to_string_lossy(), &rules, &[], &[], true, false, &[]).unwrap();
        let md2 = fs::read_to_string(proj.join("CLAUDE.md")).unwrap();
        assert!(!md2.contains("nezha:rules:start") && md2.contains("# 项目说明"));
        let idx2 = fs::read_to_string(index_path_in(&base, "p1").unwrap()).unwrap();
        assert!(idx2.contains("r_sync1"), "rule returns to dynamic injection when native sync off");
    }

    #[test]
    fn hand_edit_conflict_stops_write_and_use_disk_or_use_rules_resolves() {
        let tmp = temp_dir("claude-conflict");
        let base = tmp.path.join("autonomy");
        let proj = tmp.path.join("proj");
        fs::create_dir_all(&proj).unwrap();
        let rules = vec![rule("r_c1", "原始规则内容", "process", "active", "project", 10)];
        rebuild_project_index_in(&base, "p1", &proj.to_string_lossy(), &rules, &[], &[], true, true, &[]).unwrap();

        // 用户手动改了托管区块里的文字
        let md = fs::read_to_string(proj.join("CLAUDE.md")).unwrap();
        let tampered = md.replace("原始规则内容", "用户手改的规则内容");
        fs::write(proj.join("CLAUDE.md"), &tampered).unwrap();

        let sync = sync_project_claude_md_in(&base, "p1", &proj.to_string_lossy(), &rules, true, false);
        assert!(sync.conflict);
        assert!(!sync.wrote);
        assert_eq!(fs::read_to_string(proj.join("CLAUDE.md")).unwrap(), tampered, "hand-edited block never overwritten");

        // use_disk 采纳磁盘基线后，再次 sync 仍保留磁盘内容
        resolve_conflict_in(&base, "p1", &proj.to_string_lossy(), &rules, "use_disk").unwrap();
        let sync2 = sync_project_claude_md_in(&base, "p1", &proj.to_string_lossy(), &rules, true, false);
        assert!(!sync2.conflict);

        // 再改成规则库覆盖（先再触发一次冲突再 force）
        fs::write(proj.join("CLAUDE.md"), fs::read_to_string(proj.join("CLAUDE.md")).unwrap().replace("用户手改的规则内容", "又手改")).unwrap();
        resolve_conflict_in(&base, "p1", &proj.to_string_lossy(), &rules, "use_rules").unwrap();
        let final_md = fs::read_to_string(proj.join("CLAUDE.md")).unwrap();
        assert!(final_md.contains("原始规则内容"));
    }

    #[test]
    fn inject_disabled_writes_empty_index_even_with_active_rules() {
        let tmp = temp_dir("inject-off");
        let base = tmp.path.join("autonomy");
        let proj = tmp.path.join("proj");
        fs::create_dir_all(&proj).unwrap();
        let rules = vec![rule("r_off1", "某条激活规则", "process", "active", "project", 10)];
        rebuild_project_index_in(&base, "p1", &proj.to_string_lossy(), &rules, &[], &[], false, false, &[]).unwrap();
        let raw = fs::read_to_string(index_path_in(&base, "p1").unwrap()).unwrap();
        assert!(!raw.contains("r_off1"));
    }

    #[test]
    fn category_rules_go_to_dynamic_and_cat_index_not_claude_md_block() {
        let tmp = temp_dir("cat-sync");
        let base = tmp.path.join("autonomy");
        let proj = tmp.path.join("proj");
        fs::create_dir_all(&proj).unwrap();
        let mut rc = rule("r_cat1", "git worktree 合并前先提交或暂存", "process", "active", "category", 10);
        rc.project_id = None;
        rc.category = Some("git".into());
        let cats = vec![rc.clone()];
        rebuild_project_index_in(&base, "p1", &proj.to_string_lossy(), &[], &[], &[], true, true, &cats).unwrap();
        rebuild_category_index_in(&base, "git", &cats, true).unwrap();

        let idx_raw = fs::read_to_string(index_path_in(&base, "p1").unwrap()).unwrap();
        assert!(idx_raw.contains("r_cat1") && idx_raw.contains("\"scope\":\"category\""));
        let cat_idx = fs::read_to_string(index_path_in(&base, "cat-git").unwrap()).unwrap();
        assert!(cat_idx.contains("r_cat1") && cat_idx.contains("\"pitfalls\":[]"));
        assert!(!proj.join("CLAUDE.md").exists() || !fs::read_to_string(proj.join("CLAUDE.md")).unwrap().contains("r_cat1"));

        // 关闭注入 → cat 索引写空
        rebuild_category_index_in(&base, "git", &cats, false).unwrap();
        let cat_off = fs::read_to_string(index_path_in(&base, "cat-git").unwrap()).unwrap();
        assert!(!cat_off.contains("r_cat1"));
    }
}
