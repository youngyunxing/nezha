//! `~/.nezha/collab/runs/<runId>.json` 落盘（0600 私有，原子写；不改 `storage::Task` DTO）。

use std::fs;
use std::path::{Path, PathBuf};

use crate::autonomy::store::{ensure_private_dir, read_json_from, validate_id_component, write_json_atomic};

use super::CollabRunRecord;

pub(crate) fn collab_runs_dir_in(home: &Path) -> PathBuf {
    home.join(".nezha").join("collab").join("runs")
}

pub(crate) fn runs_root() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let dir = collab_runs_dir_in(&home);
    ensure_private_dir(&dir)?;
    Ok(dir)
}

pub(crate) fn valid_run_id(run_id: &str) -> bool {
    validate_id_component(run_id).is_ok()
        && run_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub(crate) fn save_run_in(runs_dir: &Path, run: &CollabRunRecord) -> Result<(), String> {
    if !valid_run_id(&run.run_id) {
        return Err("非法 runId".to_string());
    }
    ensure_private_dir(runs_dir)?;
    let path = runs_dir.join(format!("{}.json", run.run_id));
    write_json_atomic(&path, run)
}

pub(crate) fn list_runs_in(runs_dir: &Path, limit: usize) -> Vec<CollabRunRecord> {
    let mut out: Vec<CollabRunRecord> = Vec::new();
    if let Ok(rd) = fs::read_dir(runs_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Some(r) = read_json_from::<Option<CollabRunRecord>>(&p, None) {
                if valid_run_id(&r.run_id) {
                    out.push(r);
                }
            }
        }
    }
    out.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    out.truncate(limit.min(100));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;
    use crate::collab::CollabRunLimits;

    #[test]
    fn run_records_roundtrip_and_path_safety() {
        let tmp = temp_dir("collab-store");
        let dir = tmp.path.join("runs");
        let mut r = CollabRunRecord {
            run_id: "run_abc123".into(),
            project_id: "p1".into(),
            objective: "目标".into(),
            original_prompt: "原始".into(),
            difficulty: Some(4),
            stage: "executing".into(),
            status_note: String::new(),
            limits: CollabRunLimits { max_subtasks: 4, max_fix_rounds: 1, max_duration_minutes: 30, max_total_tokens: 1_000_000, max_estimated_cost_usd: 5.0 },
            parallel_workers: false,
            verify_command: None,
            allow_verify: false,
            permission_mode: "full_access".into(),
            model_id: Some("model-x".into()),
            plan: None,
            executor_task_id: Some("task1".into()),
            worker_task_ids: vec![],
            fix_rounds_completed: 0,
            reviews: vec![],
            started_at: 100,
            updated_at: 200,
            stage_started_at: 100,
            executor_started_at: 100,
            budget_window_started_at: 100,
            budget_pause_reason: None,
            paused_from_stage: None,
            error: None,
            used_total_tokens: 0,
            steer_epoch: 0,
            steer_messages: vec![],
            pending_steers: vec![],
        };
        save_run_in(&dir, &r).unwrap();
        r.updated_at = 500;
        r.stage = "reviewing".into();
        save_run_in(&dir, &r).unwrap();

        assert_eq!(list_runs_in(&dir, 10).iter().find(|r| r.run_id == "run_abc123").unwrap().stage, "reviewing");
        assert_eq!(list_runs_in(&dir, 10).len(), 1);
                r.run_id = "../evil".into();
        assert!(save_run_in(&dir, &r).is_err());
    }
}
