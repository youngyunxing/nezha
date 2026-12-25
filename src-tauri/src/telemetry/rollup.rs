//! 日聚合（rollups）：纯函数从原始事件计算确定性统计（同输入必得完全相同 JSON，
//! 可重复重算覆盖写），薄 IO 负责读取当日（含轮转分片）文件并原子写入 `rollups/daily/<date>.json`。

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::autonomy::store::write_json_atomic;

use super::catalog;
use super::writer::{list_log_files_for_date, local_date_for_ts};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskStats {
    pub created: u64,
    pub done: u64,
    pub failed: u64,
    pub cancelled: u64,
    pub avg_duration_ms: u64,
    pub avg_turns: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelStats {
    pub total_routed: u64,
    pub by_model: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QualityStats {
    pub prompt_submissions: u64,
    pub corrections: u64,
    pub ui_feedback_up: u64,
    pub ui_feedback_down: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RoutingStats {
    pub decisions: u64,
    pub auto: u64,
    pub confirm: u64,
    pub executed_ok: u64,
    pub executed_failed: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuleStats {
    pub proposed: u64,
    pub activated: u64,
    pub injected: u64,
    pub deprecated: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CapabilityStats {
    pub audited: u64,
    pub rejected: u64,
    pub installed: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct ErrorCount {
    pub signature: String,
    pub count: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DailyRollup {
    pub date: String,
    pub event_count: usize,
    pub max_event_ts: i64,
    pub tasks: TaskStats,
    pub models: ModelStats,
    pub quality: QualityStats,
    pub routing: RoutingStats,
    pub rules: RuleStats,
    pub capabilities: CapabilityStats,
    pub top_errors: Vec<ErrorCount>,
}

pub(crate) fn compute_daily_rollup(date: &str, events: &[Value]) -> DailyRollup {
    let mut created = 0u64;
    let mut done = 0u64;
    let mut failed = 0u64;
    let mut cancelled = 0u64;
    let mut duration_sum = 0u64;
    let mut duration_count = 0u64;
    let mut turns_sum = 0u64;
    let mut turns_count = 0u64;

    let mut total_routed = 0u64;
    let mut by_model: BTreeMap<String, u64> = BTreeMap::new();

    let mut prompt_submissions = 0u64;
    let mut corrections = 0u64;
    let mut ui_up = 0u64;
    let mut ui_down = 0u64;

    let mut r_decisions = 0u64;
    let mut r_auto = 0u64;
    let mut r_confirm = 0u64;
    let mut r_exec_ok = 0u64;
    let mut r_exec_failed = 0u64;

    let mut rule_proposed = 0u64;
    let mut rule_activated = 0u64;
    let mut rule_injected = 0u64;
    let mut rule_deprecated = 0u64;

    let mut cap_audited = 0u64;
    let mut cap_rejected = 0u64;
    let mut cap_installed = 0u64;

    let mut error_map: HashMap<String, u64> = HashMap::new();

    let mut event_count = 0usize;
    let mut max_event_ts = 0i64;

    for e in events {
        let Some(ts) = e.get("ts").and_then(Value::as_i64) else {
            continue;
        };
        if local_date_for_ts(ts) != date {
            continue;
        }
        let Some(kind) = e.get("kind").and_then(Value::as_str) else {
            continue;
        };
        event_count += 1;
        if ts > max_event_ts {
            max_event_ts = ts;
        }
        let data = e.get("data").cloned().unwrap_or(Value::Null);
        let get_u64 = |key: &str| data.get(key).and_then(Value::as_u64).unwrap_or(0);
        let get_str = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or("");

        match kind {
            "task.created" => created += 1,
            "task.finished" => match get_str("status") {
                "done" => {
                    done += 1;
                    let d = get_u64("durationMs");
                    if d > 0 {
                        duration_sum += d;
                        duration_count += 1;
                    }
                    let t = get_u64("turns");
                    if t > 0 {
                        turns_sum += t;
                        turns_count += 1;
                    }
                    let sig = get_str("errorSignature");
                    if !sig.is_empty() {
                        *error_map.entry(sig.to_string()).or_insert(0) += 1;
                    }
                }
                "failed" => {
                    failed += 1;
                    let d = get_u64("durationMs");
                    if d > 0 {
                        duration_sum += d;
                        duration_count += 1;
                    }
                    let t = get_u64("turns");
                    if t > 0 {
                        turns_sum += t;
                        turns_count += 1;
                    }
                    let sig = get_str("errorSignature");
                    if !sig.is_empty() {
                        *error_map.entry(sig.to_string()).or_insert(0) += 1;
                    }
                }
                _ => {}
            },
            "task.cancelled" => cancelled += 1,
            "model.routed" => {
                total_routed += 1;
                let mid = get_str("modelId");
                if !mid.is_empty() {
                    *by_model.entry(mid.to_string()).or_insert(0) += 1;
                }
            }
            "task.prompt_submitted" => prompt_submissions += 1,
            "feedback.correction" => corrections += 1,
            "feedback.ui" => match get_str("rating") {
                "up" => ui_up += 1,
                "down" => ui_down += 1,
                _ => {}
            },
            "routing.decision" => {
                r_decisions += 1;
                match get_str("outcome") {
                    "auto" => r_auto += 1,
                    "confirm" => r_confirm += 1,
                    _ => {}
                }
            }
            "routing.executed" => {
                if get_str("result") == "failed" {
                    r_exec_failed += 1;
                } else {
                    r_exec_ok += 1;
                }
            }
            "rule.proposed" => rule_proposed += 1,
            "rule.activated" => rule_activated += 1,
            "rule.injected" => rule_injected += 1,
            "rule.deprecated" => rule_deprecated += 1,
            "capability.audited" => {
                cap_audited += 1;
                if get_str("verdict") == "reject" {
                    cap_rejected += 1;
                }
            }
            "capability.installed" => cap_installed += 1,
            _ => {}
        }
    }

    let avg_duration_ms = if duration_count > 0 {
        duration_sum / duration_count
    } else {
        0
    };
    let avg_turns = if turns_count > 0 {
        ((turns_sum as f64 / turns_count as f64) * 10.0).round() / 10.0
    } else {
        0.0
    };

    let mut top_errors: Vec<ErrorCount> = error_map
        .into_iter()
        .map(|(signature, count)| ErrorCount { signature, count })
        .collect();
    top_errors.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.signature.cmp(&b.signature)));
    top_errors.truncate(10);

    DailyRollup {
        date: date.to_string(),
        event_count,
        max_event_ts,
        tasks: TaskStats {
            created,
            done,
            failed,
            cancelled,
            avg_duration_ms,
            avg_turns,
        },
        models: ModelStats {
            total_routed,
            by_model,
        },
        quality: QualityStats {
            prompt_submissions,
            corrections,
            ui_feedback_up: ui_up,
            ui_feedback_down: ui_down,
        },
        routing: RoutingStats {
            decisions: r_decisions,
            auto: r_auto,
            confirm: r_confirm,
            executed_ok: r_exec_ok,
            executed_failed: r_exec_failed,
        },
        rules: RuleStats {
            proposed: rule_proposed,
            activated: rule_activated,
            injected: rule_injected,
            deprecated: rule_deprecated,
        },
        capabilities: CapabilityStats {
            audited: cap_audited,
            rejected: cap_rejected,
            installed: cap_installed,
        },
        top_errors,
    }
}

pub(crate) fn rollup_for_date_to_disk(root: &Path, date_str: &str) -> Result<DailyRollup, String> {
    chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .map_err(|_| format!("invalid date {date_str:?}, expected YYYY-MM-DD"))?;
    let mut events: Vec<Value> = Vec::new();
    for domain in catalog::VALID_DOMAINS {
        for path in list_log_files_for_date(root, domain, date_str) {
            let Ok(file) = std::fs::File::open(&path) else {
                continue;
            };
            let reader = BufReader::new(file);
            for line in reader.lines().map_while(Result::ok) {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    events.push(v);
                }
            }
        }
    }
    let rollup = compute_daily_rollup(date_str, &events);
    let out_path = root
        .join("rollups")
        .join("daily")
        .join(format!("{date_str}.json"));
    write_json_atomic(&out_path, &rollup)?;
    Ok(rollup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use crate::autonomy::store::test_support::temp_dir;
    use crate::telemetry::writer::WriterCore;
    use serde_json::json;

    fn ts_at(date: &str, hour: u32) -> i64 {
        use chrono::{Local, NaiveDate, TimeZone};
        let d = NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap();
        Local
            .from_local_datetime(&d.and_hms_opt(hour, 0, 0).unwrap())
            .single()
            .unwrap()
            .timestamp_millis()
    }

    fn sample_events() -> Vec<Value> {
        let ts = ts_at("2026-12-24", 12);
        vec![
            json!({"ts": ts, "kind": "task.created", "domain": "task", "data": {}}),
            json!({"ts": ts, "kind": "task.created", "domain": "task", "data": {}}),
            json!({"ts": ts, "kind": "task.created", "domain": "task", "data": {}}),
            json!({"ts": ts, "kind": "task.finished", "domain": "task", "data": {"status":"done","durationMs":1000,"turns":2}}),
            json!({"ts": ts, "kind": "task.finished", "domain": "task", "data": {"status":"done","durationMs":3000,"turns":4,"errorSignature":"es_a"}}),
            json!({"ts": ts, "kind": "task.finished", "domain": "task", "data": {"status":"failed","durationMs":2000,"errorSignature":"es_b"}}),
            json!({"ts": ts, "kind": "task.cancelled", "domain": "task", "data": {"stage":"running"}}),
            json!({"ts": ts, "kind": "model.routed", "domain": "model", "data": {"modelId":"m1","reason":"default"}}),
            json!({"ts": ts, "kind": "model.routed", "domain": "model", "data": {"modelId":"m1","reason":"explicit"}}),
            json!({"ts": ts, "kind": "model.routed", "domain": "model", "data": {"modelId":"m2","reason":"difficulty"}}),
            json!({"ts": ts, "kind": "feedback.ui", "domain": "feedback", "data": {"target":"worklog","targetId":"w1","rating":"up"}}),
            json!({"ts": ts, "kind": "feedback.ui", "domain": "feedback", "data": {"target":"worklog","targetId":"w2","rating":"down"}}),
            json!({"ts": ts, "kind": "feedback.correction", "domain": "feedback", "data": {"category":"other"}}),
            json!({"ts": ts, "kind": "routing.decision", "domain": "routing", "data": {"outcome":"auto"}}),
            json!({"ts": ts, "kind": "routing.decision", "domain": "routing", "data": {"outcome":"confirm"}}),
            json!({"ts": ts, "kind": "routing.executed", "domain": "routing", "data": {"result":"failed"}}),
        ]
    }

    #[test]
    fn rollup_counts_match_hand_computed_and_idempotent() {
        let tmp = temp_dir("rollup-idem");
        let core = WriterCore::new(tmp.path.clone());
        for e in sample_events() {
            let mut e = e;
            e["ts"] = json!(ts_at("2026-12-24", 12));
            core.write_event_at(&e, e["ts"].as_i64().unwrap()).unwrap();
        }
        let r1 = rollup_for_date_to_disk(&tmp.path, "2026-12-24").unwrap();
        let file = tmp.path.join("rollups/daily/2026-12-24.json");
        let bytes1 = fs::read(&file).unwrap();
        let r2 = rollup_for_date_to_disk(&tmp.path, "2026-12-24").unwrap();
        let bytes2 = fs::read(&file).unwrap();

        assert_eq!(r1, r2);
        assert_eq!(bytes1, bytes2, "rollup write must be byte-identical on recompute");
        assert_eq!(r1.tasks.created, 3);
        assert_eq!(r1.tasks.done, 2);
        assert_eq!(r1.tasks.failed, 1);
        assert_eq!(r1.tasks.cancelled, 1);
        assert_eq!(r1.tasks.avg_duration_ms, 2000);
        assert_eq!(r1.tasks.avg_turns, 3.0);
        assert_eq!(r1.models.total_routed, 3);
        assert_eq!(r1.models.by_model.get("m1"), Some(&2));
        assert_eq!(r1.models.by_model.get("m2"), Some(&1));
        assert_eq!(r1.quality.ui_feedback_up, 1);
        assert_eq!(r1.quality.ui_feedback_down, 1);
        assert_eq!(r1.quality.corrections, 1);
        assert_eq!(r1.routing.decisions, 2);
        assert_eq!(r1.routing.auto, 1);
        assert_eq!(r1.routing.confirm, 1);
        assert_eq!(r1.routing.executed_failed, 1);
        assert_eq!(r1.top_errors.len(), 2);
        assert_eq!(r1.top_errors[0].signature, "es_a");
        assert_eq!(r1.top_errors[1].signature, "es_b");
        assert_eq!(r1.event_count, 16);
    }

    #[test]
    fn rollup_skips_corrupt_lines_and_handles_empty_day() {
        let tmp = temp_dir("rollup-corrupt");
        let empty = rollup_for_date_to_disk(&tmp.path, "2026-12-24").unwrap();
        assert_eq!(empty.event_count, 0);
        assert_eq!(empty.tasks.created, 0);

        let task_dir = tmp.path.join("events/task");
        fs::create_dir_all(&task_dir).unwrap();
        let ts = ts_at("2026-12-24", 9);
        let content = format!(
            "{{\"ts\":{ts},\"kind\":\"task.created\",\"domain\":\"task\",\"data\":{{}}}}\n{{broken-line\n\n{{\"ts\":{ts},\"kind\":\"task.cancelled\",\"domain\":\"task\",\"data\":{{\"stage\":\"running\"}}}}\n"
        );
        fs::write(task_dir.join("2026-12-24.jsonl"), content).unwrap();
        let r = rollup_for_date_to_disk(&tmp.path, "2026-12-24").unwrap();
        assert_eq!(r.tasks.created, 1);
        assert_eq!(r.tasks.cancelled, 1);
        assert_eq!(r.event_count, 2);
    }

    #[test]
    fn rollup_filters_by_ts_and_includes_rotated_segments() {
        let ts23 = ts_at("2026-12-23", 23);
        let ts24 = ts_at("2026-12-24", 1);
        let mixed = vec![
            json!({"ts": ts23, "kind": "task.created"}),
            json!({"ts": ts24, "kind": "task.created"}),
        ];
        let pure = compute_daily_rollup("2026-12-24", &mixed);
        assert_eq!(pure.tasks.created, 1, "Dec 23 ts must not count in Dec 24 rollup");

        let tmp = temp_dir("rollup-rotated");
        let dir = tmp.path.join("events/task");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("2026-12-24.jsonl"),
            format!("{{\"ts\":{ts24},\"kind\":\"task.created\",\"domain\":\"task\",\"data\":{{}}}}\n"),
        )
        .unwrap();
        fs::write(
            dir.join("2026-12-24-2.jsonl"),
            format!("{{\"ts\":{ts24},\"kind\":\"task.created\",\"domain\":\"task\",\"data\":{{}}}}\n"),
        )
        .unwrap();
        // 干扰文件：另一天与看似前缀匹配但非法命名的文件
        fs::write(
            dir.join("2026-12-24-notes.jsonl"),
            format!("{{\"ts\":{ts24},\"kind\":\"task.created\"}}\n"),
        )
        .unwrap();
        let r = rollup_for_date_to_disk(&tmp.path, "2026-12-24").unwrap();
        assert_eq!(r.tasks.created, 2, "base + -2 rotated files counted, non-log suffix ignored");
    }
}
