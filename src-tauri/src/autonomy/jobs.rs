//! 自主后台作业队列（`~/.nezha/autonomy/jobs/<jobId>.json`）：
//! - **只对在途（pending/running）去重**：历史 `done`/`failed` 绝不阻止后续轮次入队（A6 铁律）；
//! - 已有 `pending` 同键作业时合并并标 `forceDirty = true`；已有 `running` 时置 `rerunRequested = true`，
//!   本轮完成后自动补排一次 `pending`（不丢运行期间到达的新活动）；
//! - 单消费者线程全局串行执行；失败按 `attempts < max_attempts` 退避重试（worklog ≤2 次）；
//! - handler 由各业务模块（worklog / docs / capability）通过 `register_job_handler` 注册，避免循环依赖。

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{mpsc, Arc, Mutex as StdMutex, OnceLock};
use std::thread;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::store::{ensure_private_dir, validate_id_component, write_json_atomic};

pub(crate) const STATE_PENDING: &str = "pending";
pub(crate) const STATE_RUNNING: &str = "running";
pub(crate) const STATE_DONE: &str = "done";
pub(crate) const STATE_FAILED: &str = "failed";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AutonomyJob {
    pub id: String,
    pub kind: String,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default)]
    pub payload: Value,
    pub state: String,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl AutonomyJob {
    pub(crate) fn new(kind: &str, project_id: &str, task_id: Option<String>, payload: Value, now_ms: i64) -> Self {
        Self {
            id: format!("job_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
            kind: kind.to_string(),
            project_id: project_id.to_string(),
            task_id,
            payload,
            state: STATE_PENDING.to_string(),
            attempts: 0,
            error: None,
            created_at: now_ms,
            updated_at: now_ms,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FinishOutcome {
    pub state: String,
    pub will_retry: bool,
    pub requeued_for_rerun: bool,
    pub attempts: u32,
}

fn is_inflight(state: &str) -> bool {
    state == STATE_PENDING || state == STATE_RUNNING
}

fn payload_bool(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn same_inflight_scope(a: &AutonomyJob, b: &AutonomyJob) -> bool {
    if a.kind != b.kind {
        return false;
    }
    match (a.task_id.as_deref().filter(|s| !s.is_empty()), b.task_id.as_deref().filter(|s| !s.is_empty())) {
        (Some(ta), Some(tb)) => ta == tb,
        (None, None) => {
            let ka = a.payload.get("dedupeKey").and_then(Value::as_str).filter(|s| !s.is_empty());
            let kb = b.payload.get("dedupeKey").and_then(Value::as_str).filter(|s| !s.is_empty());
            match (ka, kb) {
                (Some(x), Some(y)) => a.project_id == b.project_id && x == y,
                _ => false,
            }
        }
        _ => false,
    }
}

/// 纯函数入队合并：返回 `(jobId, 是否新建了 pending 作业)`。直接修改 `jobs` 列表。
pub(crate) fn enqueue_into(jobs: &mut Vec<AutonomyJob>, mut new_job: AutonomyJob, now_ms: i64) -> (String, bool) {
    if let Some(found) = jobs
        .iter_mut()
        .find(|j| is_inflight(&j.state) && same_inflight_scope(j, &new_job))
    {
        if found.state == STATE_PENDING {
            let new_trigger = new_job.payload.get("trigger").and_then(Value::as_str).map(str::to_string);
            if let Some(obj) = found.payload.as_object_mut() {
                // 合并触发即视为 dirty，避免漏掉合并进来的新意图（cursor 判 dirty 用于非合并场景）
                obj.insert("forceDirty".into(), json!(true));
                if new_trigger.as_deref() == Some("manual") {
                    obj.insert("trigger".into(), json!("manual"));
                }
            }
        } else {
            // running：本轮结束后补跑一次 pending，不堆并发消费者
            let force_next = payload_bool(&found.payload, "forceDirtyNext") || payload_bool(&new_job.payload, "forceDirty");
            if let Some(obj) = found.payload.as_object_mut() {
                obj.insert("rerunRequested".into(), json!(true));
                obj.insert("forceDirtyNext".into(), json!(force_next));
            }
        }
        found.updated_at = now_ms;
        return (found.id.clone(), false);
    }
    new_job.state = STATE_PENDING.to_string();
    new_job.attempts = 0;
    new_job.error = None;
    new_job.created_at = now_ms;
    new_job.updated_at = now_ms;
    let id = new_job.id.clone();
    jobs.push(new_job);
    (id, true)
}

/// 领取下一个到期的 `pending` 作业并标为 `running`（`attempts += 1`）。返回被领取作业的 id。
pub(crate) fn claim_next_due(jobs: &mut [AutonomyJob], now_ms: i64) -> Option<String> {
    let pick_idx = jobs
        .iter()
        .enumerate()
        .filter(|(_, j)| {
            if j.state != STATE_PENDING {
                return false;
            }
            let next_at = j.payload.get("nextAttemptAt").and_then(Value::as_u64).unwrap_or(0) as i64;
            next_at <= now_ms
        })
        .min_by_key(|(_, j)| j.created_at)
        .map(|(idx, _)| idx)?;
    let j = &mut jobs[pick_idx];
    j.state = STATE_RUNNING.to_string();
    j.attempts += 1;
    j.updated_at = now_ms;
    if let Some(obj) = j.payload.as_object_mut() {
        obj.remove("nextAttemptAt");
    }
    Some(j.id.clone())
}

pub(crate) fn is_retryable_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    ![
        "not found", "不存在", "invalid", "非法", "参数错误", "no handler", "project not found", "没有会话",
    ]
    .iter()
    .any(|needle| m.contains(needle))
}

pub(crate) fn backoff_ms(attempt: u32) -> i64 {
    let exp = attempt.clamp(1, 5);
    (1000i64 * 2i64.pow(exp)).min(30_000)
}

/// 完成作业（成功或失败）并更新内存状态（不写盘，薄 IO 由调用方同步文件）。
pub(crate) fn finish_job(
    jobs: &mut Vec<AutonomyJob>,
    id: &str,
    ok: bool,
    error: Option<String>,
    now_ms: i64,
    max_attempts: u32,
) -> Option<FinishOutcome> {
    let max_attempts = if max_attempts == 0 { 2 } else { max_attempts };
    let j = jobs.iter_mut().find(|j| j.id == id)?;
    let rerun = payload_bool(&j.payload, "rerunRequested");
    let force_next = payload_bool(&j.payload, "forceDirtyNext");
    if let Some(obj) = j.payload.as_object_mut() {
        obj.remove("rerunRequested");
        obj.remove("forceDirtyNext");
    }

    if ok {
        if rerun {
            j.state = STATE_PENDING.to_string();
            j.attempts = 0;
            j.error = None;
            if force_next {
                if let Some(obj) = j.payload.as_object_mut() {
                    obj.insert("forceDirty".into(), json!(true));
                }
            }
            j.updated_at = now_ms;
            return Some(FinishOutcome {
                state: j.state.clone(),
                will_retry: false,
                requeued_for_rerun: true,
                attempts: j.attempts,
            });
        }
        j.state = STATE_DONE.to_string();
        j.error = None;
        j.updated_at = now_ms;
        return Some(FinishOutcome {
            state: j.state.clone(),
            will_retry: false,
            requeued_for_rerun: false,
            attempts: j.attempts,
        });
    }

    let err_msg = error.unwrap_or_else(|| "unknown job error".to_string());
    if j.attempts < max_attempts && is_retryable_error(&err_msg) {
        j.state = STATE_PENDING.to_string();
        let next_at = now_ms + backoff_ms(j.attempts);
        if let Some(obj) = j.payload.as_object_mut() {
            obj.insert("nextAttemptAt".into(), json!(next_at));
        }
        j.updated_at = now_ms;
        return Some(FinishOutcome {
            state: j.state.clone(),
            will_retry: true,
            requeued_for_rerun: false,
            attempts: j.attempts,
        });
    }

    j.state = STATE_FAILED.to_string();
    j.error = Some(err_msg.chars().take(300).collect());
    j.updated_at = now_ms;
    Some(FinishOutcome {
        state: j.state.clone(),
        will_retry: false,
        requeued_for_rerun: false,
        attempts: j.attempts,
    })
}

/// 进程重启恢复：上次进程遗留的 `running` 全部置回 `pending`（视为中断后重来一次）。
pub(crate) fn recover_running_to_pending(jobs: &mut [AutonomyJob], now_ms: i64) -> usize {
    let mut n = 0;
    for j in jobs {
        if j.state == STATE_RUNNING {
            j.state = STATE_PENDING.to_string();
            j.attempts = j.attempts.min(1);
            j.updated_at = now_ms;
            n += 1;
        }
    }
    n
}

/// 清理超出保留数的历史终态作业（不动 pending/running），返回被移除的 jobId。
pub(crate) fn prune_terminal(jobs: &mut Vec<AutonomyJob>, keep_terminal: usize, now_ms: i64) -> Vec<String> {
    // 顺便清理超过 24h 的孤儿 .json 由 IO 层负责；这里按条数收敛。
    let mut terminal_idx: Vec<(usize, i64)> = jobs
        .iter()
        .enumerate()
        .filter(|(_, j)| !is_inflight(&j.state))
        .map(|(i, j)| (i, j.updated_at))
        .collect();
    if terminal_idx.len() <= keep_terminal {
        let _ = now_ms;
        return Vec::new();
    }
    terminal_idx.sort_by_key(|(_, ts)| std::cmp::Reverse(*ts));
    let drop_set: std::collections::HashSet<usize> =
        terminal_idx.into_iter().skip(keep_terminal).map(|(i, _)| i).collect();
    let mut removed = Vec::new();
    let mut idx = 0usize;
    jobs.retain(|j| {
        let keep = !drop_set.contains(&idx);
        if !keep {
            removed.push(j.id.clone());
        }
        idx += 1;
        keep
    });
    removed
}

pub(crate) fn max_attempts_for_kind(kind: &str) -> u32 {
    match kind {
        "rule_extract" => 3,
        _ => 2,
    }
}

fn jobs_default_dir() -> Result<PathBuf, String> {
    let dir = super::store::autonomy_root()?.join("jobs");
    ensure_private_dir(&dir)?;
    Ok(dir)
}

fn job_file_path(dir: &Path, job_id: &str) -> Result<PathBuf, String> {
    validate_id_component(job_id)?;
    Ok(dir.join(format!("{job_id}.json")))
}

pub(crate) fn save_job_file(dir: &Path, job: &AutonomyJob) -> Result<(), String> {
    let p = job_file_path(dir, &job.id)?;
    write_json_atomic(&p, job)
}

pub(crate) fn load_jobs_from_dir(dir: &Path) -> Vec<AutonomyJob> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(j) = serde_json::from_str::<AutonomyJob>(&raw) {
                out.push(j);
            }
        }
    }
    out.sort_by_key(|j| j.created_at);
    out
}

// ── 后台单消费者运行时 ────────────────────────────────────────────────────────

pub(crate) type JobFuture = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;
pub(crate) type JobHandler = Arc<dyn Fn(AutonomyJob) -> JobFuture + Send + Sync>;

fn handlers() -> &'static Mutex<HashMap<String, JobHandler>> {
    static H: OnceLock<Mutex<HashMap<String, JobHandler>>> = OnceLock::new();
    H.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn register_job_handler(kind: &str, handler: JobHandler) {
    handlers().lock().insert(kind.to_string(), handler);
}

struct QueueStore {
    jobs: Vec<AutonomyJob>,
    dir: PathBuf,
    dirty_ids: std::collections::HashSet<String>,
}

impl QueueStore {
    fn sync_dirty_to_disk(&mut self) {
        let dirty: Vec<String> = self.dirty_ids.drain().collect();
        for id in dirty {
            if let Some(job) = self.jobs.iter().find(|j| j.id == id) {
                let _ = save_job_file(&self.dir, job);
            }
        }
    }

    fn mark_touched(&mut self, ids: &[String]) {
        for id in ids {
            self.dirty_ids.insert(id.clone());
        }
    }
}

static QUEUE_STORE: OnceLock<Arc<Mutex<QueueStore>>> = OnceLock::new();
static WORKER_WAKE: OnceLock<StdMutex<mpsc::SyncSender<()>>> = OnceLock::new();
static START_LOCK: StdMutex<()> = StdMutex::new(());

fn queue_store() -> Arc<Mutex<QueueStore>> {
    if let Some(s) = QUEUE_STORE.get() {
        return Arc::clone(s);
    }
    ensure_worker_started();
    QUEUE_STORE
        .get()
        .cloned()
        .expect("queue store initialized after ensure_worker_started")
}

pub(crate) fn ensure_worker_started() {
    if QUEUE_STORE.get().is_some() {
        return;
    }
    let _guard = START_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if QUEUE_STORE.get().is_some() {
        return;
    }
    let dir = jobs_default_dir().unwrap_or_else(|_| PathBuf::from(".nezha-autonomy-jobs"));
    let mut jobs = load_jobs_from_dir(&dir);
    let now = chrono::Local::now().timestamp_millis();
    recover_running_to_pending(&mut jobs, now);
    let removed = prune_terminal(&mut jobs, 80, now);
    for id in removed {
        if let Ok(p) = job_file_path(&dir, &id) {
            let _ = std::fs::remove_file(p);
        }
    }
    for j in &jobs {
        if is_inflight(&j.state) {
            let _ = save_job_file(&dir, j);
        }
    }
    let store = Arc::new(Mutex::new(QueueStore {
        jobs,
        dir,
        dirty_ids: Default::default(),
    }));
    let _ = QUEUE_STORE.set(Arc::clone(&store));

    let (tx, rx) = mpsc::sync_channel::<()>(64);
    let _ = WORKER_WAKE.set(StdMutex::new(tx));
    thread::Builder::new()
        .name("nezha-autonomy-jobs".to_string())
        .spawn(move || worker_loop(store, rx))
        .expect("spawn autonomy jobs worker thread");
}

fn worker_loop(store: Arc<Mutex<QueueStore>>, rx: mpsc::Receiver<()>) {
    loop {
        // 非阻塞领取一个到期作业
        let claimed: Option<AutonomyJob> = {
            let mut guard = store.lock();
            let now = chrono::Local::now().timestamp_millis();
            claim_next_due(&mut guard.jobs, now).and_then(|id| {
                guard.mark_touched(std::slice::from_ref(&id));
                guard.sync_dirty_to_disk();
                guard.jobs.iter().find(|j| j.id == id).cloned()
            })
        };

        if let Some(job) = claimed {
            let kind = job.kind.clone();
            let handler = handlers().lock().get(&kind).cloned();
            let res: Result<Value, String> = match handler {
                Some(h) => tauri::async_runtime::block_on(h(job.clone())),
                None => Err(format!("invalid job kind: no handler for {kind}")),
            };
            {
                let mut guard = store.lock();
                let now = chrono::Local::now().timestamp_millis();
                let outcome = finish_job(&mut guard.jobs, &job.id, res.is_ok(), res.as_ref().err().cloned(), now, max_attempts_for_kind(&kind));
                guard.mark_touched(std::slice::from_ref(&job.id));
                if let Some(o) = &outcome {
                    if o.state == STATE_FAILED {
                        guard.sync_dirty_to_disk();
                        crate::telemetry::emit(
                            "job.failed",
                            job.task_id.as_deref(),
                            Some(&job.project_id),
                            None,
                            "job",
                            json!({
                                "jobKind": kind,
                                "jobId": job.id,
                                "attempts": o.attempts,
                                "error": res.as_ref().err().map(|e| e.chars().take(200).collect::<String>()),
                            }),
                        );
                    } else {
                        guard.sync_dirty_to_disk();
                    }
                    if o.will_retry {
                        crate::telemetry::emit(
                            "job.retry",
                            job.task_id.as_deref(),
                            Some(&job.project_id),
                            None,
                            "job",
                            json!({ "jobKind": kind, "jobId": job.id, "attempt": o.attempts }),
                        );
                    }
                }
                let removed = prune_terminal(&mut guard.jobs, 80, now);
                for rid in removed {
                    if let Ok(p) = job_file_path(&guard.dir, &rid) {
                        let _ = std::fs::remove_file(p);
                    }
                }
            }
            // 干完一个立刻检查队列里下一个，不空等超时
            continue;
        }

        // 没有可立即执行作业时顺便收集到期的空闲 worklog 防抖任务，再短暂休眠等唤醒
        super::worklog::collect_due_idle_jobs();
        match rx.recv_timeout(Duration::from_millis(800)) {
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {
                while rx.try_recv().is_ok() {}
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

pub(crate) fn enqueue_job(
    kind: &str,
    project_id: &str,
    task_id: Option<String>,
    payload: Value,
) -> Result<String, String> {
    validate_id_component(project_id)?;
    if let Some(tid) = task_id.as_deref().filter(|s| !s.is_empty()) {
        validate_id_component(tid)?;
    }
    ensure_worker_started();
    let store = queue_store();
    let mut guard = store.lock();
    let now = chrono::Local::now().timestamp_millis();
    let (job_id, _created) = enqueue_into(&mut guard.jobs, AutonomyJob::new(kind, project_id, task_id, payload, now), now);
    guard.mark_touched(std::slice::from_ref(&job_id));
    guard.sync_dirty_to_disk();
    drop(guard);
    if let Some(sender) = WORKER_WAKE.get() {
        if let Ok(tx) = sender.lock() {
            let _ = tx.try_send(());
        }
    }
    Ok(job_id)
}

/// 从内存队列快照列出作业（供前端排查队列积压/状态；按 updatedAt 降序）。
pub(crate) fn list_jobs_snapshot(project_id: Option<&str>, limit: usize) -> Vec<AutonomyJob> {
    ensure_worker_started();
    let store = queue_store();
    let mut jobs: Vec<AutonomyJob> = {
        let guard = store.lock();
        guard
            .jobs
            .iter()
            .filter(|j| project_id.map(|pid| j.project_id == pid).unwrap_or(true))
            .cloned()
            .collect()
    };
    jobs.sort_by_key(|j| std::cmp::Reverse(j.updated_at));
    jobs.truncate(limit.min(200));
    jobs
}

#[tauri::command]
pub async fn autonomy_list_jobs(project_id: Option<String>, limit: Option<usize>) -> Result<Vec<AutonomyJob>, String> {
    tokio::task::spawn_blocking(move || list_jobs_snapshot(project_id.as_deref(), limit.unwrap_or(50)))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    fn job(id: &str, kind: &str, tid: Option<&str>, ts: i64) -> AutonomyJob {
        let mut j = AutonomyJob::new(kind, "p1", tid.map(str::to_string), json!({}), ts);
        j.id = id.to_string();
        j
    }

    #[test]
    fn inflight_dedup_merges_pending_and_never_blocks_after_done() {
        let mut jobs = Vec::new();
        let (_, c1) = enqueue_into(&mut jobs, job("j1", "worklog", Some("t1"), 100), 100);
        assert!(c1);
        // 已有 pending → 合并，不新建，标 forceDirty
        let (id2, c2) = enqueue_into(&mut jobs, job("j2", "worklog", Some("t1"), 200), 200);
        assert!(!c2 && id2 == "j1");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].payload["forceDirty"], json!(true));

        // 不同 taskId 或不同 kind 不合并
        enqueue_into(&mut jobs, job("j3", "worklog", Some("t2"), 300), 300);
        enqueue_into(&mut jobs, job("j4", "doc_update", Some("t1"), 300), 300);
        assert_eq!(jobs.iter().filter(|j| j.state == STATE_PENDING).count(), 3);

        // 关键 A6：done 不阻止新入队！
        finish_job(&mut jobs, "j1", true, None, 400, 2).unwrap();
        assert_eq!(jobs.iter().find(|j| j.id == "j1").unwrap().state, "done");
        let (id5, c5) = enqueue_into(&mut jobs, job("j5", "worklog", Some("t1"), 500), 500);
        assert!(c5 && id5 == "j5", "done job must not block a new round enqueue");
    }

    #[test]
    fn running_job_sets_rerun_requested_and_requeues_after_finish() {
        let mut jobs = vec![job("j1", "worklog", Some("t1"), 100)];
        claim_next_due(&mut jobs, 110).unwrap();
        assert_eq!(jobs[0].state, STATE_RUNNING);
        assert_eq!(jobs[0].attempts, 1);

        let (_, created) = enqueue_into(&mut jobs, job("j2", "worklog", Some("t1"), 200), 200);
        assert!(!created, "running 同键作业不并发再起一个");
        assert_eq!(jobs.len(), 1);

        let outcome = finish_job(&mut jobs, "j1", true, None, 300, 2).unwrap();
        assert!(outcome.requeued_for_rerun && outcome.state == STATE_PENDING);
        assert_eq!(jobs[0].attempts, 0, "补跑重置 attempts 不消耗重试预算");
        assert_eq!(jobs[0].payload.get("rerunRequested"), None);

        // 再完成且无新触发才真正 done
        claim_next_due(&mut jobs, 400).unwrap();
        let end = finish_job(&mut jobs, "j1", true, None, 500, 2).unwrap();
        assert_eq!(end.state, "done");
    }

    #[test]
    fn claim_respects_fifo_and_backoff_and_failure_retries_up_to_cap() {
        let mut jobs = vec![job("a", "worklog", Some("t1"), 100), job("b", "worklog", Some("t2"), 200)];
        assert_eq!(claim_next_due(&mut jobs, 50).as_deref(), Some("a"));
        // a 失败可重试 → pending + nextAttemptAt = now + 2000
        let out = finish_job(&mut jobs, "a", false, Some("timeout".to_string()), 1000, 2).unwrap();
        assert!(out.will_retry);
        // 未到退避时间只领取 b，不重复领 a
        assert_eq!(claim_next_due(&mut jobs, 1500).as_deref(), Some("b"));
        assert_eq!(claim_next_due(&mut jobs, 2900), None);
        assert_eq!(claim_next_due(&mut jobs, 3000).as_deref(), Some("a"));
        // a 第二次失败（attempts=2 达到上限）→ failed 不再重试
        let out2 = finish_job(&mut jobs, "a", false, Some("timeout".to_string()), 3100, 2).unwrap();
        assert!(!out2.will_retry && out2.state == STATE_FAILED);

        // 参数/校验类错误即使 attempts=1 也不重试
        let mut jobs2 = vec![job("v", "worklog", Some("t9"), 10)];
        claim_next_due(&mut jobs2, 20);
        let outv = finish_job(&mut jobs2, "v", false, Some("task not found".to_string()), 30, 2).unwrap();
        assert!(!outv.will_retry && outv.state == STATE_FAILED);
    }

    #[test]
    fn recovery_and_prune_only_touch_expected_states() {
        let mut jobs = vec![
            job("p", "worklog", Some("t1"), 1),
            job("r", "worklog", Some("t2"), 2),
            job("d1", "worklog", Some("t3"), 3),
        ];
        jobs[2].state = STATE_DONE.to_string();
        claim_next_due(&mut jobs, 3);
        assert_eq!(recover_running_to_pending(&mut jobs, 10), 1);
        assert!(jobs.iter().all(|j| j.state != STATE_RUNNING));
        assert_eq!(jobs.iter().filter(|j| j.state == STATE_PENDING).count(), 2);

        let removed = prune_terminal(&mut jobs, 0, 100);
        assert_eq!(removed, vec!["d1".to_string()]);
        assert_eq!(jobs.len(), 2, "prune never removes pending jobs");
    }

    #[test]
    fn per_job_json_files_roundtrip_and_only_valid_files_loaded() {
        let tmp = temp_dir("jobs-io");
        let j = AutonomyJob::new("worklog", "p1", Some("t1".into()), json!({"forceDirty": true}), 123);
        save_job_file(&tmp.path, &j).unwrap();
        std::fs::write(tmp.path.join("broken.json"), "{not json").unwrap();
        std::fs::write(tmp.path.join("notes.txt"), "ignore").unwrap();
        let loaded = load_jobs_from_dir(&tmp.path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], j);
        assert!(job_file_path(&tmp.path, "../escape").is_err());
    }
}
