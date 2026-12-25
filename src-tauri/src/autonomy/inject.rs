//! 规则 → `inject-index/<projectId>.json`（以及 `inject-index/global.json`）预计算索引。
//! 纯函数构建 + 预算裁剪（≤20KB）与薄原子写分离，hook 端只读索引文件做轻量打分。
//! `nativeSynced`（已实际写进项目 `CLAUDE.md` 托管区块）的规则**不进 `rules` 数组**，与常驻区块严格互斥不重不漏。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::dispatcher::index::sanitize_snippet;

use super::error_sig::{pitfall_summaries, ErrorSignatureRecord, PitfallSummary};
use super::store::{ensure_private_dir, ensure_private_file, validate_id_component};

pub(crate) const MAX_INDEX_BYTES: usize = 20_000;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct IndexRuleInput {
    pub id: String,
    pub statement: String,
    pub scope: String,
    pub origin: String,
    pub keywords: Vec<String>,
    pub category: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InjectRule {
    pub id: String,
    pub statement: String,
    pub scope: String,
    pub origin: String,
    pub keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InjectIndex {
    pub v: u32,
    pub project_id: String,
    pub updated_at: i64,
    pub rules: Vec<InjectRule>,
    pub pitfalls: Vec<PitfallSummary>,
}

fn compact_bytes(index: &InjectIndex) -> usize {
    serde_json::to_vec(index).map(|b| b.len()).unwrap_or(usize::MAX)
}

/// 预算内裁剪：优先保留排在前面的规则（调用方已按优先级排好），必要时从尾部丢低优先级规则直到 ≤ max_bytes。
/// `pitfalls` 已是 Top ≤5，同样若极端超预算从尾部裁剪。
pub(crate) fn fit_index_to_budget(index: &mut InjectIndex, max_bytes: usize) {
    while compact_bytes(index) > max_bytes && !index.rules.is_empty() {
        index.rules.pop();
    }
    while compact_bytes(index) > max_bytes && !index.pitfalls.is_empty() {
        index.pitfalls.pop();
    }
}

/// 纯函数构建索引：`synced_rule_ids` 中的规则已在 `CLAUDE.md` 常驻 → 排除出 `rules`（并同样跳过空 statement）。
pub(crate) fn build_index(
    project_id: &str,
    entries: &[IndexRuleInput],
    pitfalls_records: &[ErrorSignatureRecord],
    synced_rule_ids: &HashSet<String>,
    now_ms: i64,
) -> InjectIndex {
    let mut out_rules = Vec::new();
    let mut seen_ids = HashSet::new();
    for e in entries {
        if synced_rule_ids.contains(&e.id) || !seen_ids.insert(e.id.clone()) {
            continue;
        }
        let stmt = sanitize_snippet(&e.statement, 200);
        if stmt.is_empty() {
            continue;
        }
        let mut kws: Vec<String> = Vec::new();
        for kw in &e.keywords {
            let k = kw.trim().to_lowercase();
            if !k.is_empty() && k.chars().count() <= 80 && !kws.contains(&k) && kws.len() < 12 {
                kws.push(k);
            }
        }
        out_rules.push(InjectRule {
            id: e.id.clone(),
            statement: stmt,
            scope: match e.scope.as_str() {
                "global" => "global".into(),
                "category" => "category".into(),
                _ => "project".into(),
            },
            origin: if e.origin == "manual" { "manual".into() } else { "auto".into() },
            keywords: kws,
            category: e.category.clone(),
        });
    }
    let pitfalls = pitfall_summaries(pitfalls_records, 5);
    let mut index = InjectIndex {
        v: 1,
        project_id: project_id.to_string(),
        updated_at: now_ms,
        rules: out_rules,
        pitfalls,
    };
    fit_index_to_budget(&mut index, MAX_INDEX_BYTES);
    index
}

pub(crate) fn index_path_in(base_autonomy_dir: &Path, project_or_global: &str) -> Result<PathBuf, String> {
    validate_id_component(project_or_global)?;
    Ok(base_autonomy_dir.join("inject-index").join(format!("{project_or_global}.json")))
}

/// 紧凑 JSON 原子写（预算检查按紧凑字节数算，因此落盘字节数 ≤ 预算上限）。
pub(crate) fn write_index_atomic(path: &Path, index: &InjectIndex) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    let raw = serde_json::to_string(index).map_err(|e| e.to_string())?;
    crate::storage::atomic_write(path, &raw)?;
    ensure_private_file(path)
}

/// 空索引（用于 `autonomy_rule_inject_enabled=false` 时让 hook 自然不输出）。
pub(crate) fn empty_index(project_id: &str, now_ms: i64) -> InjectIndex {
    InjectIndex {
        v: 1,
        project_id: project_id.to_string(),
        updated_at: now_ms,
        rules: Vec::new(),
        pitfalls: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    fn entry(id: &str, stmt: &str, scope: &str, origin: &str, kws: &[&str]) -> IndexRuleInput {
        IndexRuleInput {
            id: id.into(),
            statement: stmt.into(),
            scope: scope.into(),
            origin: origin.into(),
            keywords: kws.iter().map(|s| s.to_string()).collect(),
            category: None,
        }
    }

    #[test]
    fn category_scope_and_category_field_preserved_in_index() {
        let mut e = entry("r_cat", "飞书卡片审批规则", "category", "auto", &["飞书"]);
        e.category = Some("feishu".into());
        let idx = build_index("p1", &[e], &[], &HashSet::new(), 1);
        assert_eq!(idx.rules[0].scope, "category");
        assert_eq!(idx.rules[0].category.as_deref(), Some("feishu"));
    }

    #[test]
    fn native_synced_rules_are_excluded_and_keywords_lowercased_deduped() {
        let synced: HashSet<String> = ["r_synced".to_string()].into_iter().collect();
        let entries = vec![
            entry("r_synced", "已在 CLAUDE.md 常驻", "project", "auto", &["Build"]),
            entry("r_dyn", "构建用临时目录\n<!-- 注入 -->", "project", "manual", &["PNPM", "pnpm", "OutDir"]),
            entry("r_empty", "   ", "project", "auto", &["x"]),
        ];
        let idx = build_index("p1", &entries, &[], &synced, 1000);
        assert_eq!(idx.v, 1);
        assert_eq!(idx.rules.len(), 1);
        assert_eq!(idx.rules[0].id, "r_dyn");
        assert_eq!(idx.rules[0].statement, "构建用临时目录");
        assert_eq!(idx.rules[0].keywords, vec!["pnpm", "outdir"]);
        assert_eq!(idx.rules[0].origin, "manual");
    }

    #[test]
    fn budget_trimming_drops_tail_rules_until_under_20kb() {
        let entries: Vec<IndexRuleInput> = (0..200)
            .map(|i| entry(&format!("r{i:03}"), &format!("规则 {i}：{}", "很".repeat(80)), "project", "auto", &["build"]))
            .collect();
        let idx = build_index("p1", &entries, &[], &HashSet::new(), 1000);
        assert!(idx.rules.len() < 200, "oversize rules list must be trimmed");
        assert!(serde_json::to_vec(&idx).unwrap().len() <= MAX_INDEX_BYTES);
        assert!(idx.rules.first().map(|r| r.id.as_str()) == Some("r000"), "earlier priority rules kept first");

        // 空索引写出来 hook 自然不输出
        let tmp = temp_dir("inject-empty");
        let p = index_path_in(&tmp.path, "p1").unwrap();
        write_index_atomic(&p, &empty_index("p1", 1)).unwrap();
        let raw: InjectIndex = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert!(raw.rules.is_empty() && raw.pitfalls.is_empty());
        assert!(index_path_in(&tmp.path, "../bad").is_err());
    }
}
