//! 错误指纹（`autonomy/errors/<projectId>.json`）：
//! 归一化去时间戳/UUID/行号/hex 地址/绝对路径 → `sha256` 前 16 hex `es_<hex>`。
//! 复现 `count >= 2` 的指纹可喂给规则候选（Step 7）与「已知踩坑」注入摘要（Step 7 `inject-index`）。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::store::{hash16_hex, read_json_from, truncate_chars, validate_id_component, write_json_atomic};

static ANSI_RE: OnceLock<Regex> = OnceLock::new();
static ISO_TS_RE: OnceLock<Regex> = OnceLock::new();
static HMS_RE: OnceLock<Regex> = OnceLock::new();
static UUID_RE: OnceLock<Regex> = OnceLock::new();
static HEXADDR_RE: OnceLock<Regex> = OnceLock::new();
static LONG_HEX_RE: OnceLock<Regex> = OnceLock::new();
static LINE_COL_RE: OnceLock<Regex> = OnceLock::new();
static DURATION_RE: OnceLock<Regex> = OnceLock::new();
static SPACE_RE: OnceLock<Regex> = OnceLock::new();

fn ansi_re() -> &'static Regex {
    ANSI_RE.get_or_init(|| Regex::new(r"(?:\x1b\][^\x07]*(?:\x07|\x1b\\)|\x1b\[[0-9;?]*[ -/]*[@-~])").unwrap())
}
fn iso_ts_re() -> &'static Regex {
    ISO_TS_RE.get_or_init(|| Regex::new(r"\d{4}-\d{2}-\d{2}[T ][0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?").unwrap())
}
fn hms_re() -> &'static Regex {
    HMS_RE.get_or_init(|| Regex::new(r"\b\d{2}:\d{2}:\d{2}(?:\.\d+)?\b").unwrap())
}
fn uuid_re() -> &'static Regex {
    UUID_RE.get_or_init(|| Regex::new(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b").unwrap())
}
fn hexaddr_re() -> &'static Regex {
    HEXADDR_RE.get_or_init(|| Regex::new(r"0x[0-9a-fA-F]+").unwrap())
}
fn long_hex_re() -> &'static Regex {
    LONG_HEX_RE.get_or_init(|| Regex::new(r"\b[0-9a-fA-F]{8,}\b").unwrap())
}
fn line_col_re() -> &'static Regex {
    LINE_COL_RE.get_or_init(|| Regex::new(r":\d+(?::\d+)?\b").unwrap())
}
fn duration_re() -> &'static Regex {
    DURATION_RE.get_or_init(|| Regex::new(r"duration=[^\s,;]+|\b\d+(?:\.\d+)?\s*ms\b").unwrap())
}
fn space_re() -> &'static Regex {
    SPACE_RE.get_or_init(|| Regex::new(r"\s+").unwrap())
}

fn is_path_boundary(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '<' | '>' | '=' | ',' | ';')
}

fn normalize_path_tokens_in_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut token = String::new();
    let flush = |tok: &mut String, out: &mut String| {
        if tok.is_empty() {
            return;
        }
        if tok.starts_with("$HOME") && tok.contains('/') {
            out.push_str(tok);
        } else if tok.starts_with("./") && tok.len() > 2 {
            out.push_str(tok);
        } else if tok.starts_with('/') && tok.matches('/').count() >= 2 {
            // 保留尾部已归一化的 :N 或尾缀标点之外的主体 basename
            let (trail_punct, core) = split_trailing_punct(tok);
            let base = core.rsplit('/').next().unwrap_or(core);
            out.push_str(base);
            out.push_str(trail_punct);
        } else {
            out.push_str(tok);
        }
        tok.clear();
    };
    for ch in line.chars() {
        if is_path_boundary(ch) {
            flush(&mut token, &mut out);
            out.push(ch);
        } else {
            token.push(ch);
        }
    }
    flush(&mut token, &mut out);
    out
}

fn split_trailing_punct(s: &str) -> (&str, &str) {
    let end = s.trim_end_matches([':', '.', '!', '?']).len();
    (&s[end..], &s[..end])
}

pub(crate) fn strip_ansi(s: &str) -> String {
    ansi_re().replace_all(s, "").into_owned()
}

/// 归一化错误文本为稳定的代表模式串（前 3 个非空行、压缩空白、小写）。
pub(crate) fn normalize_error_text(raw: &str, project_root: Option<&str>, home: Option<&str>) -> String {
    let mut text = strip_ansi(raw).replace('\r', "");
    // 先去行号前注意：ISO 时间里的 `:` 若先被行号规则替换会坏，所以严格按 ISO → 时间 → UUID/hex → 行号 顺序。
    text = iso_ts_re().replace_all(&text, "<TS>").into_owned();
    text = hms_re().replace_all(&text, "<TS>").into_owned();
    text = uuid_re().replace_all(&text, "<UUID>").into_owned();
    text = hexaddr_re().replace_all(&text, "0xH").into_owned();
    text = long_hex_re().replace_all(&text, "<HEX>").into_owned();
    text = line_col_re().replace_all(&text, ":N").into_owned();
    text = duration_re().replace_all(&text, "<DUR>").into_owned();

    if let Some(root) = project_root.map(str::trim).filter(|s| !s.is_empty()) {
        let trimmed_root = root.trim_end_matches('/');
        text = text.replace(&format!("{trimmed_root}/"), "./");
        text = text.replace(trimmed_root, ".");
        if let Ok(canon) = std::fs::canonicalize(trimmed_root) {
            let canon_s = canon.to_string_lossy().trim_end_matches('/').to_string();
            if canon_s != trimmed_root && !canon_s.is_empty() {
                text = text.replace(&format!("{canon_s}/"), "./");
                text = text.replace(&canon_s, ".");
            }
        }
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        text = text.replace(h.trim_end_matches('/'), "$HOME");
    }
    // token 级处理路径（避免正则把 $HOME/.ssh 截成 $HOME + id_rsa 拼歪）：
    // $HOME/... 与 ./... 相对路径完整保留；其余以 / 开头的绝对路径取 basename。
    text = text
        .lines()
        .map(normalize_path_tokens_in_line)
        .collect::<Vec<_>>()
        .join("\n");

    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(3)
        .map(|l| space_re().replace_all(l, " ").into_owned().to_lowercase())
        .collect();
    lines.join(" | ")
}

pub(crate) fn error_signature(raw: &str, project_root: Option<&str>, home: Option<&str>) -> (String, String) {
    let norm = normalize_error_text(raw, project_root, home);
    let sig = format!("es_{}", hash16_hex(&norm));
    let (pattern, _) = truncate_chars(&norm, 160);
    (sig, pattern)
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ErrorSignatureRecord {
    pub signature: String,
    pub pattern: String,
    pub sample: String,
    pub count: u32,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub worklog_ids: Vec<String>,
    pub status: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ErrorObservation {
    pub raw: String,
    pub root_cause: Option<String>,
    pub fix: Option<String>,
}

/// 纯内存去重入库：`already_counted` 记录本次 worklog 版本已计数的指纹，重试同一版本不会把 count 刷翻倍。
/// 返回本次新计数的指纹列表。
pub(crate) fn upsert_errors_dedup(
    list: &mut Vec<ErrorSignatureRecord>,
    items: &[ErrorObservation],
    project_root: Option<&str>,
    home: Option<&str>,
    worklog_id: &str,
    already_counted: &mut Vec<String>,
    now_ms: i64,
) -> Vec<String> {
    let mut newly = Vec::new();
    for item in items {
        if item.raw.trim().is_empty() {
            continue;
        }
        let (sig, pattern) = error_signature(&item.raw, project_root, home);
        if already_counted.contains(&sig) || newly.contains(&sig) {
            // 同一指纹在本 worklog 内多条出现合并样本修复信息到同一条，但只计 1 次 count
            if let Some(existing) = list.iter_mut().find(|r| r.signature == sig) {
                merge_fix_fields(existing, item);
            }
            continue;
        }
        let clean_sample = crate::telemetry::redact::redact_text(&strip_ansi(&item.raw));
        let (sample, _) = truncate_chars(&clean_sample, 500);
        if let Some(rec) = list.iter_mut().find(|r| r.signature == sig) {
            rec.count += 1;
            rec.last_seen_at = now_ms;
            if !rec.worklog_ids.iter().any(|id| id == worklog_id) {
                rec.worklog_ids.push(worklog_id.to_string());
            }
            merge_fix_fields(rec, item);
        } else {
            let fix = item.fix.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| truncate_chars(&crate::telemetry::redact::redact_text(s), 300).0);
            let root_cause = item.root_cause.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| truncate_chars(&crate::telemetry::redact::redact_text(s), 300).0);
            list.push(ErrorSignatureRecord {
                signature: sig.clone(),
                pattern,
                sample,
                count: 1,
                first_seen_at: now_ms,
                last_seen_at: now_ms,
                root_cause,
                fix,
                rule_id: None,
                worklog_ids: vec![worklog_id.to_string()],
                status: if item.fix.as_deref().map(str::trim).unwrap_or("").is_empty() { "open".into() } else { "known_fixed".into() },
            });
        }
        newly.push(sig);
    }
    already_counted.extend(newly.iter().cloned());
    newly
}

fn merge_fix_fields(rec: &mut ErrorSignatureRecord, item: &ErrorObservation) {
    if rec.fix.is_none() {
        if let Some(f) = item.fix.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            rec.fix = Some(truncate_chars(&crate::telemetry::redact::redact_text(f), 300).0);
            if rec.status == "open" {
                rec.status = "known_fixed".to_string();
            }
        }
    }
    if rec.root_cause.is_none() {
        if let Some(r) = item.root_cause.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            rec.root_cause = Some(truncate_chars(&crate::telemetry::redact::redact_text(r), 300).0);
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PitfallSummary {
    pub sig: String,
    pub pattern: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    pub count: u32,
    pub keys: Vec<String>,
}

/// 给 `inject-index` 的已知踩坑摘要：优先有 `fix` 的（known_fixed），其次复现 ≥2 次的，按 count / 最近排序。
pub(crate) fn pitfall_summaries(records: &[ErrorSignatureRecord], limit: usize) -> Vec<PitfallSummary> {
    let mut pool: Vec<&ErrorSignatureRecord> = records
        .iter()
        .filter(|r| r.status != "wontfix" && (r.fix.is_some() || r.count >= 2))
        .collect();
    pool.sort_by(|a, b| {
        b.fix
            .is_some()
            .cmp(&a.fix.is_some())
            .then(b.count.cmp(&a.count))
            .then(b.last_seen_at.cmp(&a.last_seen_at))
    });
    pool.into_iter()
        .take(limit)
        .map(|r| {
            let (pat, _) = truncate_chars(&r.pattern, 120);
            let fix = r.fix.as_ref().map(|f| truncate_chars(f, 120).0);
            let keys: Vec<String> = crate::dispatcher::index::extract_keywords(&r.pattern)
                .into_iter()
                .take(8)
                .collect();
            PitfallSummary { sig: r.signature.clone(), pattern: pat, fix, count: r.count, keys }
        })
        .collect()
}

fn errors_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

pub(crate) fn load_errors_from(path: &Path) -> Vec<ErrorSignatureRecord> {
    read_json_from(path, Vec::new())
}

pub(crate) fn save_errors_to(path: &Path, list: &[ErrorSignatureRecord]) -> Result<(), String> {
    write_json_atomic(path, &list.to_vec())
}

pub(crate) fn errors_file_in(base_autonomy_dir: &Path, project_id: &str) -> Result<PathBuf, String> {
    validate_id_component(project_id)?;
    Ok(base_autonomy_dir.join("errors").join(format!("{project_id}.json")))
}

/// 在指定 `autonomy/` 根目录下做去重入库（IO 薄壳，测试传 temp 目录，生产传 `autonomy_root()`）。
pub(crate) fn record_errors_for_version_in(
    base_autonomy_dir: &Path,
    project_id: &str,
    worklog_id: &str,
    items: &[ErrorObservation],
    project_root: Option<&str>,
    counted: &mut Vec<String>,
    now_ms: i64,
) -> Result<usize, String> {
    let _guard = errors_lock().lock();
    let path = errors_file_in(base_autonomy_dir, project_id)?;
    let mut list = load_errors_from(&path);
    let home = crate::platform::home_dir().map(|p| p.to_string_lossy().into_owned());
    let newly = upsert_errors_dedup(&mut list, items, project_root, home.as_deref(), worklog_id, counted, now_ms);
    save_errors_to(&path, &list)?;
    Ok(newly.len())
}

pub(crate) fn list_errors(project_id: &str) -> Result<Vec<ErrorSignatureRecord>, String> {
    let base = super::store::autonomy_root()?;
    Ok(load_errors_from(&errors_file_in(&base, project_id)?))
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ErrorLibraryView {
    pub records: Vec<ErrorSignatureRecord>,
    pub pitfalls: Vec<PitfallSummary>,
}

#[tauri::command]
pub async fn autonomy_list_errors(project_id: String) -> Result<ErrorLibraryView, String> {
    validate_id_component(&project_id)?;
    tokio::task::spawn_blocking(move || {
        let records = list_errors(&project_id)?;
        let pitfalls = pitfall_summaries(&records, 5);
        Ok(ErrorLibraryView { records, pitfalls })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    #[test]
    fn same_error_with_different_ts_uuid_lines_paths_and_ansi_gets_same_signature() {
        let e1 = "\x1b[31mError[E0599]\x1b[0m: no method named `foo` at /Users/me/proj/src/lib.rs:142:5 (2026-12-25T10:00:01Z, id=550e8400-e29b-41d4-a716-446655440000, addr=0x7f8a3b, 128ms)";
        let e2 = "Error[E0599]: no method named `foo` at /Users/me/proj/src/lib.rs:987:12 (2026-12-26T11:22:33Z, id=123e4567-e89b-12d3-a456-426614174000, addr=0xdeadbeef, 99ms)";
        let (s1, p1) = error_signature(e1, Some("/Users/me/proj"), Some("/Users/me"));
        let (s2, p2) = error_signature(e2, Some("/Users/me/proj"), Some("/Users/me"));
        assert_eq!(s1, s2, "same normalized error must share fingerprint");
        assert_eq!(p1, p2);
        assert!(s1.starts_with("es_") && s1.len() == 19);
        assert!(p1.contains("e0599") && p1.contains(":n") && !p1.contains("2026"));
    }

    #[test]
    fn path_normalization_keeps_home_var_and_basename_and_project_relative() {
        let norm = normalize_error_text(
            "open /Users/me/.ssh/id_rsa failed; also /opt/other/pkg/mod.rs:9 and /Users/me/proj/src/main.rs:12",
            Some("/Users/me/proj"),
            Some("/Users/me"),
        );
        assert!(norm.contains("$home/.ssh/id_rsa"), "home path kept intact, got: {norm}");
        assert!(norm.contains("mod.rs"), "external abs path reduced to basename, got: {norm}");
        assert!(!norm.contains("other/pkg"), "external parent dirs removed, got: {norm}");
        assert!(norm.contains("./src/main.rs"), "project-relative path kept, got: {norm}");
        assert!(!norm.contains("/users/me/"), "user abs root removed, got: {norm}");
    }

    #[test]
    fn different_errors_have_different_signatures_and_strip_ansi() {
        let (a, _) = error_signature("Connection refused to database", None, None);
        let (b, _) = error_signature("Type mismatch in schema", None, None);
        assert_ne!(a, b);
        assert!(!strip_ansi("\x1b]0;title\x07hello\x1b[32mok\x1b[0m").contains('\x1b'));
    }

    #[test]
    fn upsert_dedup_does_not_double_count_retries_and_merges_fix() {
        let mut list = Vec::new();
        let mut counted = Vec::new();
        let items = vec![
            ErrorObservation { raw: "E100 fail at a.rs:10".into(), root_cause: Some("缺配置".into()), fix: Some("补配置文件".into()) },
            ErrorObservation { raw: "E100 fail at a.rs:10".into(), root_cause: None, fix: None },
        ];
        let n1 = upsert_errors_dedup(&mut list, &items, None, None, "t1", &mut counted, 1000);
        assert_eq!(n1.len(), 1, "duplicate within same batch counted once");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].count, 1);
        assert_eq!(list[0].fix.as_deref(), Some("补配置文件"));
        assert_eq!(list[0].status, "known_fixed");

        // 模拟作业重试同一 worklog 版本：同一 sig 已在 counted → count 不变
        let n2 = upsert_errors_dedup(&mut list, &items[..1], None, None, "t1", &mut counted, 1200);
        assert!(n2.is_empty());
        assert_eq!(list[0].count, 1, "retry of same worklog version must not bump count");

        // 新一次 worklog 版本（新 counted 集合）再次出现同一错误 → count 累加到 2
        let mut counted_v2 = Vec::new();
        upsert_errors_dedup(&mut list, &items[..1], None, None, "t1", &mut counted_v2, 2000);
        assert_eq!(list[0].count, 2);
    }

    #[test]
    fn pitfall_summaries_rank_fix_first_and_extract_keys() {
        let mut list = Vec::new();
        let mut c = Vec::new();
        for i in 0..3 {
            upsert_errors_dedup(
                &mut list,
                &[ErrorObservation { raw: format!("E0599 no method named foo at src/lib.rs:{}", 10 + i), root_cause: None, fix: None }],
                None, None, &format!("w{i}"), &mut c, 100 + i,
            );
            c.clear(); // 模拟不同版本各自计数
        }
        upsert_errors_dedup(
            &mut list,
            &[ErrorObservation { raw: "Port 8080 already bound EADDRINUSE".into(), root_cause: None, fix: Some("换端口 18080".into()) }],
            None, None, "w-fix", &mut c, 500,
        );
        let sums = pitfall_summaries(&list, 5);
        assert!(sums.len() >= 1);
        assert!(sums[0].fix.is_some(), "known fix comes first");
        let repeated = sums.iter().find(|s| s.count >= 3).expect("repeated error present");
        assert!(repeated.keys.iter().any(|k| k.contains("e0599") || k.contains("method")));
    }

    #[test]
    fn error_store_roundtrip_in_temp_dir() {
        let tmp = temp_dir("errors-store");
        let mut counted = Vec::new();
        record_errors_for_version_in(
            &tmp.path,
            "p1",
            "task-1",
            &[ErrorObservation { raw: "boom E42 at x.rs:1".into(), root_cause: None, fix: Some("do y".into()) }],
            None,
            &mut counted,
            1000,
        )
        .unwrap();
        let all = list_errors_in(&tmp.path, "p1").unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].count, 1);
        assert!(errors_file_in(&tmp.path, "../bad").is_err());
    }

    fn list_errors_in(base: &Path, project_id: &str) -> Result<Vec<ErrorSignatureRecord>, String> {
        Ok(load_errors_from(&errors_file_in(base, project_id)?))
    }
}
