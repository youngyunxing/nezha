//! 会话空闲自动停进程与后续用到自动恢复（`docs/状态机.md` 空闲自动休眠、`docs/dispatcher-prd.md` FR-16 后条款）：
//! - 默认开启、无开关：连续 `idle`/`awaiting_review` 满 30 分钟才向 Claude PTY 发送 `/exit` + `\r` 优雅退出；
//! - 绝不停 `running`/`pending`/`input_required` 与 shell 终端；进入非空闲状态立即重置连续空闲计时；
//! - 不伪造 task-status：真实子进程退出后由既有 `pty.rs` `finalize_task_exit` 置 `done` 并清理句柄/挂载；
//! - 后续 Dispatcher 分类（`done` / `idle`+`processAlive=false`）自动 `resume_task --resume` 恢复并发送新需求。

use std::collections::HashMap;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use parking_lot::Mutex;
use tauri::{AppHandle, Manager};

use crate::TaskManager;

pub(crate) const IDLE_TIMEOUT_SECS: u64 = 30 * 60;
const SCAN_INTERVAL_SECS: u64 = 15;
const EXIT_RESEND_COOLDOWN_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct IdleTrackState {
    pub idle_since_ms: Option<i64>,
    pub last_exit_sent_at_ms: Option<i64>,
}

static IDLE_MAP: OnceLock<Mutex<HashMap<String, IdleTrackState>>> = OnceLock::new();

fn idle_map() -> &'static Mutex<HashMap<String, IdleTrackState>> {
    IDLE_MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn is_idle_stoppable_status(status: &str) -> bool {
    matches!(status, "idle" | "awaiting_review")
}

pub(crate) fn next_idle_track(prev: IdleTrackState, status: &str, now_ms: i64) -> IdleTrackState {
    if is_idle_stoppable_status(status) {
        IdleTrackState { idle_since_ms: Some(prev.idle_since_ms.unwrap_or(now_ms)), last_exit_sent_at_ms: prev.last_exit_sent_at_ms }
    } else {
        IdleTrackState { idle_since_ms: None, last_exit_sent_at_ms: prev.last_exit_sent_at_ms }
    }
}

pub(crate) fn should_send_idle_exit(
    track: IdleTrackState,
    agent: &str,
    status: &str,
    has_live_child: bool,
    now_ms: i64,
    timeout_secs: u64,
) -> bool {
    if agent != "claude" || !has_live_child || !is_idle_stoppable_status(status) {
        return false;
    }
    let Some(since) = track.idle_since_ms else { return false };
    if now_ms.saturating_sub(since) < (timeout_secs as i64).saturating_mul(1000) {
        return false;
    }
    if let Some(last_sent) = track.last_exit_sent_at_ms {
        if now_ms.saturating_sub(last_sent) < EXIT_RESEND_COOLDOWN_MS {
            return false;
        }
    }
    true
}

fn write_pty_chunk(app: &AppHandle, task_id: &str, data: &str) -> bool {
    let tm = app.state::<TaskManager>();
    let mut writers = tm.pty_writers.lock();
    if let Some(writer) = writers.get_mut(task_id) {
        return writer.write_all(data.as_bytes()).is_ok() && writer.flush().is_ok();
    }
    false
}

fn is_live_child(tm: &TaskManager, task_id: &str) -> bool {
    let handles = tm.child_handles.lock();
    let Some(arc) = handles.get(task_id) else { return false };
    let mut guard = match arc.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    matches!(guard.try_wait(), Ok(None))
}

fn current_live_status(task_id: &str, fallback: &str) -> String {
    crate::event_watcher::last_status()
        .lock()
        .get(task_id)
        .cloned()
        .unwrap_or_else(|| fallback.to_string())
}

/// 发 `/exit` 序列：写命令前再次核对实时状态仍是空闲，避免恰有新需求刚进来被当成命令敲进去。
pub(crate) fn send_idle_exit_sequence(app: &AppHandle, task_id: &str) -> bool {
    let st1 = current_live_status(task_id, "running");
    if !is_idle_stoppable_status(&st1) {
        return false;
    }
    if !write_pty_chunk(app, task_id, "/exit") {
        return false;
    }
    thread::sleep(Duration::from_millis(120));
    let st2 = current_live_status(task_id, "running");
    if !is_idle_stoppable_status(&st2) {
        // 状态刚好变了：只发 Ctrl+C 清掉输入框里的 /exit 残字，绝不按回车执行
        let _ = write_pty_chunk(app, task_id, "\u{3}");
        return false;
    }
    write_pty_chunk(app, task_id, "\r")
}

fn run_idle_reaper_tick(app: &AppHandle, now_ms: i64, timeout_secs: u64) {
    // 1) 收集有活子进程的任务 id（短时持锁）
    let candidate_ids: Vec<String> = {
        let tm = app.state::<TaskManager>();
        let handles = tm.child_handles.lock();
        handles.keys().cloned().collect()
    };
    if candidate_ids.is_empty() {
        idle_map().lock().clear();
        return;
    }

    // 2) 只从 storage Task 记录确认 agent == "claude" 且未删除（嵌入式 shell 终端不在考虑内）
    let mut task_agents: HashMap<String, (String, String)> = HashMap::new();
    if let Ok(projects) = crate::storage::load_projects() {
        for p in projects {
            if let Ok(tasks) = crate::storage::load_project_tasks(p.id) {
                for t in tasks {
                    if t.deleted.unwrap_or(false) {
                        continue;
                    }
                    task_agents.insert(t.id.clone(), (t.agent.clone(), t.status.clone()));
                }
            }
        }
    }

    let mut to_exit: Vec<String> = Vec::new();
    {
        let tm = app.state::<TaskManager>();
        let mut map = idle_map().lock();
        for tid in &candidate_ids {
            let Some((agent, fallback_status)) = task_agents.get(tid) else {
                map.remove(tid);
                continue;
            };
            let alive = is_live_child(&tm, tid);
            let status = current_live_status(tid, fallback_status);
            let next = next_idle_track(map.get(tid).copied().unwrap_or_default(), &status, now_ms);
            if should_send_idle_exit(next, agent, &status, alive, now_ms, timeout_secs) {
                to_exit.push(tid.clone());
            }
            map.insert(tid.clone(), next);
        }
        // 清理已经没有活子进程的旧跟踪项
        let live_set: std::collections::HashSet<&str> = candidate_ids.iter().map(String::as_str).collect();
        map.retain(|k, _| live_set.contains(k.as_str()));
    }

    // 3) 锁外发送（写命令期间不持任何管理器锁）
    for tid in to_exit {
        if send_idle_exit_sequence(app, &tid) {
            let mut map = idle_map().lock();
            let entry = map.entry(tid).or_default();
            entry.last_exit_sent_at_ms = Some(now_ms);
        }
    }
}

pub(crate) fn init_idle_reaper(app: AppHandle) {
    thread::Builder::new()
        .name("session-idle-reaper".to_string())
        .spawn(move || {
            // 启动后先等一个扫描周期再开始记录空闲（避免 App 刚起来时把正在恢复的会话误算空闲时长）
            loop {
                thread::sleep(Duration::from_secs(SCAN_INTERVAL_SECS));
                let now_ms = chrono::Local::now().timestamp_millis();
                run_idle_reaper_tick(&app, now_ms, IDLE_TIMEOUT_SECS);
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_exit_only_for_idle_claude_with_live_child_after_full_timeout() {
        let t0 = 1_000_000i64;
        let tr = next_idle_track(IdleTrackState::default(), "idle", t0);
        assert!(should_send_idle_exit(tr, "claude", "idle", true, t0 + 1799_000, 1800) == false);
        assert!(should_send_idle_exit(tr, "claude", "idle", true, t0 + 1800_000, 1800));

        // awaiting_review 同样算已结束待查看可停
        let tr_ar = next_idle_track(IdleTrackState::default(), "awaiting_review", t0);
        assert!(should_send_idle_exit(tr_ar, "claude", "awaiting_review", true, t0 + 1800_000, 1800));

        // 忙碌 / 等权限 / shell / 无子进程 绝不停
        for bad_status in ["running", "pending", "input_required", "done", "interrupted"] {
            assert!(!should_send_idle_exit(tr, "claude", bad_status, true, t0 + 9999_000, 1800));
        }
        assert!(!should_send_idle_exit(tr, "shell", "idle", true, t0 + 9999_000, 1800));
        assert!(!should_send_idle_exit(tr, "claude", "idle", false, t0 + 9999_000, 1800));
    }

    #[test]
    fn busy_or_input_required_resets_continuous_idle_clock_and_cooldown_prevents_spam() {
        let t0 = 1_000_000i64;
        let tr1 = next_idle_track(IdleTrackState::default(), "idle", t0);
        // 中途开始干活（running）→ idle_since 清空；干活完再 idle 重新从 t1 计 30 分钟
        let busy = next_idle_track(tr1, "running", t0 + 600_000);
        assert_eq!(busy.idle_since_ms, None);
        let tr2 = next_idle_track(busy, "idle", t0 + 900_000);
        assert_eq!(tr2.idle_since_ms, Some(t0 + 900_000));
        assert!(!should_send_idle_exit(tr2, "claude", "idle", true, t0 + 1800_000, 1800), "clock reset by busy period");

        // input_required 卡住同样重置计时（即使卡很久，审批后重新计满 30 分钟）
        let ir = next_idle_track(tr2, "input_required", t0 + 2_000_000);
        assert_eq!(ir.idle_since_ms, None);

        // 发过 /exit 后 5 分钟冷却内不重复发
        let sent = IdleTrackState { idle_since_ms: Some(t0), last_exit_sent_at_ms: Some(t0 + 1800_000) };
        assert!(!should_send_idle_exit(sent, "claude", "idle", true, t0 + 1800_000 + 60_000, 1800));
        assert!(should_send_idle_exit(sent, "claude", "idle", true, t0 + 1800_000 + EXIT_RESEND_COOLDOWN_MS + 1, 1800));
    }
}
