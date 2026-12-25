//! Telemetry 对外入口：业务代码调用 `emit`（仅读内存 AtomicBool 开关 + `try_send` 入队，
//! 零磁盘 I/O、永不 panic），后台写线程落盘并做脱敏、大小截断、轮转、保留期与日聚合。
//! 规范见 `docs/observability-log.md`。

pub(crate) mod catalog;
pub(crate) mod insights;
pub(crate) mod query;
pub(crate) mod redact;
pub(crate) mod rollup;
pub(crate) mod writer;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use chrono::Local;
use serde_json::{json, Value};

use crate::autonomy::store::validate_id_component;

pub(crate) const MAX_EVENT_BYTES: usize = 8192;

struct RuntimeFlags {
    enabled: AtomicBool,
    content_enabled: AtomicBool,
}

struct Runtime {
    flags: RuntimeFlags,
    handle: Arc<writer::TelemetryHandle>,
    root: PathBuf,
    home: Option<String>,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

fn default_root() -> PathBuf {
    crate::platform::home_dir()
        .map(|h| h.join(".nezha").join("telemetry"))
        .unwrap_or_else(|| PathBuf::from(".nezha/telemetry"))
}

pub(crate) fn runtime_root() -> PathBuf {
    RUNTIME
        .get()
        .map(|rt| rt.root.clone())
        .unwrap_or_else(default_root)
}

/// 纯函数构造信封（不访问文件、不访问全局状态，方便直接单测）：
/// - `enabled=false` → `Ok(None)`（完全不产生事件）；
/// - 未登记 kind / 缺必填字段 / 非法枚举 / 非法 id → `Err`；
/// - domain 由 catalog 显式映射；校验通过后做脱敏与内容开关过滤，再封顶 ≤8KB。
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_envelope(
    kind: &str,
    task_id: Option<&str>,
    project_id: Option<&str>,
    session_id: Option<&str>,
    actor: &str,
    mut data: Value,
    now_ms: i64,
    enabled: bool,
    content_enabled: bool,
    home: Option<&str>,
) -> Result<Option<Value>, String> {
    if !enabled {
        return Ok(None);
    }
    let entry = catalog::lookup(kind).ok_or_else(|| format!("unregistered telemetry kind: {kind}"))?;
    catalog::validate(kind, &data)?;
    redact::redact_value_with_home(&mut data, content_enabled, home);

    let mut map = serde_json::Map::new();
    map.insert("v".to_string(), json!(1));
    map.insert("ts".to_string(), json!(now_ms));
    map.insert("id".to_string(), Value::String(uuid::Uuid::new_v4().to_string()));
    map.insert("kind".to_string(), Value::String(kind.to_string()));
    map.insert("domain".to_string(), Value::String(entry.domain.to_string()));
    map.insert("actor".to_string(), Value::String(actor.to_string()));
    for (key, val) in [
        ("projectId", project_id),
        ("taskId", task_id),
        ("sessionId", session_id),
    ] {
        if let Some(raw) = val.map(str::trim).filter(|s| !s.is_empty()) {
            let checked = validate_id_component(raw)?;
            map.insert(key.to_string(), Value::String(checked.to_string()));
        }
    }
    map.insert("data".to_string(), data);
    let mut env = Value::Object(map);
    redact::cap_envelope_size(&mut env, MAX_EVENT_BYTES);
    Ok(Some(env))
}

pub(crate) fn emit(
    kind: &str,
    task_id: Option<&str>,
    project_id: Option<&str>,
    session_id: Option<&str>,
    actor: &str,
    data: Value,
) {
    let Some(rt) = RUNTIME.get() else { return };
    let enabled = rt.flags.enabled.load(Ordering::Relaxed);
    if !enabled {
        return;
    }
    let content_enabled = rt.flags.content_enabled.load(Ordering::Relaxed);
    match build_envelope(
        kind,
        task_id,
        project_id,
        session_id,
        actor,
        data,
        Local::now().timestamp_millis(),
        true,
        content_enabled,
        rt.home.as_deref(),
    ) {
        Ok(Some(env)) => {
            rt.handle.send_event(env);
        }
        Ok(None) => {}
        Err(_) => {
            rt.handle.record_dropped();
        }
    }
}

pub(crate) fn init() {
    if RUNTIME.get().is_some() {
        return;
    }
    let settings = crate::app_settings::load_settings_internal();
    let root = default_root();
    let home = crate::platform::home_dir().map(|p| p.to_string_lossy().into_owned());
    let handle = writer::TelemetryHandle::start(root.clone(), settings.telemetry_retention_days);
    let runtime = Runtime {
        flags: RuntimeFlags {
            enabled: AtomicBool::new(settings.telemetry_enabled),
            content_enabled: AtomicBool::new(settings.telemetry_content_enabled),
        },
        handle,
        root: root.clone(),
        home,
    };
    if RUNTIME.set(runtime).is_err() {
        return;
    }
    if settings.telemetry_enabled {
        // 启动时后台补算昨天日聚合（幂等可重算），不阻塞 App 启动。
        thread::spawn(move || {
            let yesterday = (writer::today_local() - chrono::Duration::days(1))
                .format("%Y-%m-%d")
                .to_string();
            let _ = rollup::rollup_for_date_to_disk(&root, &yesterday);
            insights::maybe_schedule_weekly_review(&root);
        });
    }
}

pub(crate) fn refresh_flags(settings: &crate::app_settings::AppSettings) {
    if let Some(rt) = RUNTIME.get() {
        rt.flags.enabled.store(settings.telemetry_enabled, Ordering::Relaxed);
        rt.flags
            .content_enabled
            .store(settings.telemetry_content_enabled, Ordering::Relaxed);
        rt.handle
            .set_retention_days(settings.telemetry_retention_days);
    }
}

pub(crate) fn flush_and_shutdown(timeout: Duration) {
    if let Some(rt) = RUNTIME.get() {
        let dropped = rt.handle.dropped_count();
        if dropped > 0 && rt.flags.enabled.load(Ordering::Relaxed) {
            let now = Local::now().timestamp_millis();
            if let Ok(Some(env)) = build_envelope(
                catalog::kind::TELEMETRY_DROPPED,
                None,
                None,
                None,
                "host",
                json!({"count": dropped, "reason": "queue_full_invalid_or_io"}),
                now,
                true,
                rt.flags.content_enabled.load(Ordering::Relaxed),
                rt.home.as_deref(),
            ) {
                rt.handle.send_event(env);
            }
        }
        rt.handle.flush(timeout);
        rt.handle.shutdown(timeout);
    }
}

#[tauri::command]
pub async fn telemetry_record_ui(
    kind: String,
    project_id: Option<String>,
    task_id: Option<String>,
    data: Value,
) -> Result<(), String> {
    if kind != catalog::kind::FEEDBACK_UI {
        return Err("telemetry_record_ui only allows feedback.ui".to_string());
    }
    catalog::validate(&kind, &data)?;
    emit(
        &kind,
        task_id.as_deref(),
        project_id.as_deref(),
        None,
        "user",
        data,
    );
    Ok(())
}

#[tauri::command]
pub async fn telemetry_query(
    filter: query::TelemetryQueryFilter,
) -> Result<Vec<Value>, String> {
    let root = runtime_root();
    tokio::task::spawn_blocking(move || query::query_events(&root, &filter))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn telemetry_rollup_daily(date: Option<String>) -> Result<rollup::DailyRollup, String> {
    let root = runtime_root();
    tokio::task::spawn_blocking(move || {
        let date_str = date
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| writer::today_local().format("%Y-%m-%d").to_string());
        rollup::rollup_for_date_to_disk(&root, &date_str)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn telemetry_clear(scope: String) -> Result<(), String> {
    let root = runtime_root();
    tokio::task::spawn_blocking(move || {
        if let Some(rt) = RUNTIME.get() {
            rt.handle.clear(&scope, Duration::from_secs(5))
        } else {
            writer::WriterCore::new(root).clear(&scope)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_flag_returns_none_without_enqueue() {
        let out = build_envelope(
            "task.created",
            Some("t1"),
            None,
            None,
            "host",
            json!({"source":"manual","agent":"claude","permissionMode":"ask"}),
            12345,
            false,
            true,
            None,
        )
        .unwrap();
        assert!(out.is_none(), "disabled telemetry must produce zero envelopes");
    }

    #[test]
    fn envelope_domain_comes_from_catalog_and_has_envelope_fields() {
        let env1 = build_envelope(
            "worklog.generated",
            Some("t1"),
            Some("p1"),
            None,
            "job",
            json!({"worklogId":"w1","trigger":"exit"}),
            777,
            true,
            true,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(env1["domain"], "autonomy", "worklog.* belongs to autonomy domain");
        assert_eq!(env1["v"], 1);
        assert_eq!(env1["ts"], 777);
        assert!(env1["id"].as_str().unwrap().len() >= 32);
        assert_eq!(env1["taskId"], "t1");
        assert_eq!(env1["projectId"], "p1");

        let env2 = build_envelope(
            "hook.error",
            None,
            None,
            None,
            "host",
            json!({"message":"parse failed"}),
            888,
            true,
            true,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(env2["domain"], "system", "hook.error belongs to system domain");
        assert!(env2.get("taskId").is_none(), "absent ids omitted from envelope");
    }

    #[test]
    fn content_flag_and_redaction_applied_before_write() {
        let secret = "sk-abcdefghijklmnop1234";
        let env_full = build_envelope(
            "task.created",
            None,
            None,
            None,
            "host",
            json!({"source":"manual","agent":"claude","permissionMode":"ask","promptExcerpt": format!("帮我用 {secret} 调接口")}),
            100,
            true,
            true,
            None,
        )
        .unwrap()
        .unwrap();
        let p = env_full["data"]["promptExcerpt"].as_str().unwrap();
        assert!(!p.contains(secret), "secret leaked in promptExcerpt");
        assert!(p.contains("[REDACTED]"));

        let env_no_content = build_envelope(
            "task.created",
            None,
            None,
            None,
            "host",
            json!({"source":"manual","agent":"claude","permissionMode":"ask","promptExcerpt":"私密需求原文"}),
            101,
            true,
            false,
            None,
        )
        .unwrap()
        .unwrap();
        assert!(env_no_content["data"].get("promptExcerpt").is_none());
        assert_eq!(env_no_content["data"]["source"], "manual");
    }

    #[test]
    fn invalid_kind_or_id_rejected() {
        assert!(build_envelope(
            "made.up",
            None,
            None,
            None,
            "host",
            json!({}),
            1,
            true,
            true,
            None
        )
        .is_err());
        assert!(build_envelope(
            "task.created",
            Some("../escape"),
            None,
            None,
            "host",
            json!({"source":"manual","agent":"claude","permissionMode":"ask"}),
            1,
            true,
            true,
            None
        )
        .is_err());
    }
}
