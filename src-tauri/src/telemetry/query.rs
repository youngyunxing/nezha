//! `telemetry_query` 的有界查询实现：日期最多回溯 7 天，domain 白名单校验，
//! 结果条数封顶（默认 200，最大 1000），流式逐行读取 + 环形保留最新 N 条（内存有界）。

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::Path;

use chrono::{Duration as ChronoDuration, NaiveDate};
use serde::Deserialize;
use serde_json::Value;

use super::catalog;
use super::writer::{list_log_files_for_date, today_local};

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct TelemetryQueryFilter {
    pub domain: Option<String>,
    pub kind: Option<String>,
    pub project_id: Option<String>,
    pub task_id: Option<String>,
    pub date: Option<String>,
    pub days: Option<u32>,
    pub limit: Option<usize>,
}

fn parse_strict_date(s: &str) -> Result<NaiveDate, String> {
    let d = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| format!("invalid date {s:?}, expected YYYY-MM-DD"))?;
    if d.format("%Y-%m-%d").to_string() != s {
        return Err(format!("date {s:?} must use exact YYYY-MM-DD format"));
    }
    Ok(d)
}

pub(crate) fn query_events(root: &Path, filter: &TelemetryQueryFilter) -> Result<Vec<Value>, String> {
    let limit = filter.limit.unwrap_or(200).min(1000);
    if limit == 0 {
        return Ok(Vec::new());
    }

    let mut dates: Vec<String> = Vec::new();
    if let Some(d) = filter.date.as_deref().filter(|s| !s.trim().is_empty()) {
        parse_strict_date(d)?;
        dates.push(d.to_string());
    } else {
        let days = filter.days.unwrap_or(1).clamp(1, 7);
        let today = today_local();
        // 升序（最旧 → 最新）扫描，保证环形缓冲里留下的是最新的 limit 条。
        for i in (0..days).rev() {
            let date = today - ChronoDuration::days(i as i64);
            dates.push(date.format("%Y-%m-%d").to_string());
        }
    }

    let domains: Vec<&str> = match filter.domain.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(d) => {
            if !catalog::is_valid_domain(d) {
                return Err(format!("invalid telemetry domain: {d}"));
            }
            vec![d]
        }
        None => catalog::VALID_DOMAINS.to_vec(),
    };

    let mut ring: VecDeque<Value> = VecDeque::new();
    for date in &dates {
        for domain in &domains {
            for path in list_log_files_for_date(root, domain, date) {
                let Ok(file) = std::fs::File::open(&path) else {
                    continue;
                };
                let reader = BufReader::new(file);
                for line in reader.lines().map_while(Result::ok) {
                    if line.trim().is_empty() || line.len() > 2 * 1024 * 1024 {
                        continue;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Some(k) = filter.kind.as_deref().filter(|s| !s.is_empty()) {
                        if v.get("kind").and_then(Value::as_str) != Some(k) {
                            continue;
                        }
                    }
                    if let Some(pid) = filter.project_id.as_deref().filter(|s| !s.is_empty()) {
                        if v.get("projectId").and_then(Value::as_str) != Some(pid) {
                            continue;
                        }
                    }
                    if let Some(tid) = filter.task_id.as_deref().filter(|s| !s.is_empty()) {
                        if v.get("taskId").and_then(Value::as_str) != Some(tid) {
                            continue;
                        }
                    }
                    if ring.len() >= limit {
                        ring.pop_front();
                    }
                    ring.push_back(v);
                }
            }
        }
    }

    Ok(ring.into_iter().rev().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;
    use crate::telemetry::writer::WriterCore;
    use chrono::Local;
    use serde_json::json;

    #[test]
    fn query_filters_and_returns_newest_first_within_limit() {
        let tmp = temp_dir("query-filter");
        let core = WriterCore::new(tmp.path.clone());
        // 用当前时间作为基准 ts，确保默认查今天的过滤能命中。
        let now_base = Local::now().timestamp_millis();
        for i in 0..8u64 {
            let ts = now_base + i as i64 * 1000;
            let env = json!({
                "v": 1, "ts": ts, "kind": if i % 2 == 0 { "task.created" } else { "task.finished" },
                "domain": "task", "actor": "host", "projectId": "p1",
                "taskId": if i % 2 == 0 { "t-even" } else { "t-odd" },
                "data": {"i": i}
            });
            core.write_event_at(&env, ts).unwrap();
        }

        let q_finished = query_events(
            &tmp.path,
            &TelemetryQueryFilter {
                kind: Some("task.finished".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(q_finished.len(), 4);
        assert!(q_finished.iter().all(|v| v["kind"] == "task.finished"));
        assert_eq!(q_finished[0]["data"]["i"], 7, "newest first");
        assert_eq!(q_finished[3]["data"]["i"], 1);

        let q_limit = query_events(
            &tmp.path,
            &TelemetryQueryFilter {
                task_id: Some("t-odd".into()),
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(q_limit.len(), 2);
        assert_eq!(q_limit[0]["data"]["i"], 7, "keeps newest matching before limit");
        assert_eq!(q_limit[1]["data"]["i"], 5);

        let q_proj = query_events(
            &tmp.path,
            &TelemetryQueryFilter {
                project_id: Some("nonexistent".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(q_proj.is_empty());
    }

    #[test]
    fn query_rejects_bad_domain_and_date_and_clamps_limit() {
        let tmp = temp_dir("query-clamp");
        for bad_date in ["../etc", "2026-13-99", "2026-12-4"] {
            let res = query_events(
                &tmp.path,
                &TelemetryQueryFilter {
                    date: Some(bad_date.to_string()),
                    ..Default::default()
                },
            );
            assert!(res.is_err(), "bad date {bad_date} must be rejected");
        }
        let bad_dom = query_events(
            &tmp.path,
            &TelemetryQueryFilter {
                domain: Some("secrets".into()),
                ..Default::default()
            },
        );
        assert!(bad_dom.is_err());

        let core = WriterCore::new(tmp.path.clone());
        let ts = Local::now().timestamp_millis();
        for i in 0..1050 {
            core.write_event_at(
                &json!({
                    "v": 1, "ts": ts, "kind": "task.created", "domain": "task",
                    "actor": "host", "data": {"i": i}
                }),
                ts,
            )
            .unwrap();
        }
        let out = query_events(
            &tmp.path,
            &TelemetryQueryFilter {
                limit: Some(5000),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.len(), 1000, "limit clamped to hard maximum 1000");
        assert_eq!(out[0]["data"]["i"], 1049);
    }
}
