//! Telemetry 事件目录：kind → domain 显式映射 + 必填字段与枚举校验。
//! 与 `docs/observability-log.md` §4 保持一致；新增 kind 先改文档再改本表。

use serde_json::Value;

pub(crate) const VALID_DOMAINS: [&str; 7] = [
    "task",
    "routing",
    "model",
    "autonomy",
    "capability",
    "feedback",
    "system",
];

pub(crate) mod kind {
    pub(crate) const TASK_CREATED: &str = "task.created";
    pub(crate) const TASK_RESUMED: &str = "task.resumed";
    pub(crate) const TASK_FORKED: &str = "task.forked";
    pub(crate) const TASK_STATUS_CHANGED: &str = "task.status_changed";
    pub(crate) const TASK_PROMPT_SUBMITTED: &str = "task.prompt_submitted";
    pub(crate) const TASK_FINISHED: &str = "task.finished";
    pub(crate) const TASK_CANCELLED: &str = "task.cancelled";
    pub(crate) const HOOK_ERROR: &str = "hook.error";
    pub(crate) const TELEMETRY_DROPPED: &str = "telemetry.dropped";
    pub(crate) const FEEDBACK_UI: &str = "feedback.ui";
}

pub(crate) struct CatalogEntry {
    pub kind: &'static str,
    pub domain: &'static str,
    pub required: &'static [&'static str],
}

macro_rules! entry {
    ($kind:expr, $domain:expr, [$($req:expr),* $(,)?]) => {
        CatalogEntry {
            kind: $kind,
            domain: $domain,
            required: &[$($req),*],
        }
    };
}

pub(crate) static CATALOG: &[CatalogEntry] = &[
    // ── task ──
    entry!("task.created", "task", ["source", "agent", "permissionMode"]),
    entry!("task.resumed", "task", ["source"]),
    entry!("task.forked", "task", ["source"]),
    entry!("task.status_changed", "task", ["to", "source"]),
    entry!("task.prompt_submitted", "task", ["chars"]),
    entry!("task.finished", "task", ["status"]),
    entry!("task.cancelled", "task", ["stage"]),
    // ── routing ──
    entry!("routing.decision", "routing", ["requestId", "chosenAction", "confidence", "outcome"]),
    entry!("routing.executed", "routing", ["requestId", "action", "result"]),
    entry!("routing.sticky_followup", "routing", ["requestId", "action"]),
    entry!("routing.feedback", "routing", ["requestId", "correction"]),
    entry!("routing.navigated", "routing", ["requestId", "action"]),
    // ── model ──
    entry!("model.routed", "model", ["reason"]),
    entry!("model.actual_used", "model", ["modelIds", "switchedInSession"]),
    entry!("model.fallback", "model", ["fromModel", "toModel", "reason"]),
    entry!("model.proxy_unhealthy", "model", ["host", "mode"]),
    entry!("model.probe", "model", ["modelId", "ok"]),
    // ── autonomy（domain = autonomy，尽管 kind 前缀是 worklog/rule/doc/job）──
    entry!("worklog.generated", "autonomy", ["worklogId", "trigger"]),
    entry!("rule.proposed", "autonomy", ["ruleId"]),
    entry!("rule.activated", "autonomy", ["ruleId"]),
    entry!("rule.updated", "autonomy", ["ruleId", "version"]),
    entry!("rule.deprecated", "autonomy", ["ruleId"]),
    entry!("rule.rolled_back", "autonomy", ["ruleId", "version"]),
    entry!("rule.injected", "autonomy", ["ruleIds", "chars"]),
    entry!("rule.hit", "autonomy", ["ruleId"]),
    entry!("rule.violated", "autonomy", ["ruleId"]),
    entry!("rule.rejected", "autonomy", ["ruleId", "reason"]),
    entry!("doc.updated", "autonomy", ["files"]),
    entry!("doc.suggestion", "autonomy", ["file", "reason"]),
    entry!("drift.found", "autonomy", ["file", "issue"]),
    entry!("job.failed", "autonomy", ["jobKind", "jobId", "attempts"]),
    // ── capability ──
    entry!("capability.gap", "capability", ["capabilities"]),
    entry!("capability.searched", "capability", ["query", "sources", "resultCount"]),
    entry!("capability.candidate_selected", "capability", ["capabilityKey"]),
    entry!("capability.audited", "capability", ["capabilityKey", "verdict"]),
    entry!("capability.install_requested", "capability", ["capabilityKey"]),
    entry!("capability.installed", "capability", ["capabilityKey", "version"]),
    entry!("capability.install_failed", "capability", ["capabilityKey"]),
    entry!("capability.uninstalled", "capability", ["capabilityKey"]),
    entry!("capability.health_checked", "capability", ["capabilityKey", "ok"]),
    entry!("capability.upgraded", "capability", ["capabilityKey", "fromVersion", "toVersion"]),
    entry!("capability.rolled_back", "capability", ["capabilityKey", "toVersion"]),
    entry!("capability.degraded", "capability", ["capabilityKey", "reason"]),
    entry!("capability.sandbox_denied", "capability", ["capabilityKey", "action"]),
    entry!("capability.generated", "capability", ["capabilityKey", "kind"]),
    // ── feedback ──
    entry!("feedback.ui", "feedback", ["target", "targetId", "rating"]),
    entry!("feedback.correction", "feedback", ["category"]),
    entry!("feedback.reask", "feedback", ["priorTaskId", "similarity"]),
    entry!("feedback.auto_negative", "feedback", ["kind", "refId"]),
    // ── system（domain = system，尽管 kind 前缀是 hook/telemetry/job）──
    entry!("hook.error", "system", ["message"]),
    entry!("telemetry.dropped", "system", ["count", "reason"]),
    entry!("job.retry", "system", ["jobKind", "jobId", "attempt"]),
];

pub(crate) fn lookup(kind: &str) -> Option<&'static CatalogEntry> {
    CATALOG.iter().find(|e| e.kind == kind)
}

pub(crate) fn is_valid_domain(domain: &str) -> bool {
    VALID_DOMAINS.contains(&domain)
}

pub(crate) fn validate(kind: &str, data: &Value) -> Result<(), String> {
    let entry = lookup(kind).ok_or_else(|| format!("unregistered telemetry kind: {kind}"))?;
    let obj = data
        .as_object()
        .ok_or_else(|| format!("data for {kind} must be a JSON object"))?;
    for field in entry.required {
        match obj.get(*field) {
            Some(v) if !v.is_null() => {}
            _ => return Err(format!("missing required field `{field}` for {kind}")),
        }
    }
    match kind {
        "task.finished" => {
            let status = obj.get("status").and_then(Value::as_str).unwrap_or("");
            if !matches!(status, "done" | "failed") {
                return Err(format!("task.finished status must be done|failed, got {status:?}"));
            }
        }
        "feedback.ui" => {
            let target = obj.get("target").and_then(Value::as_str).unwrap_or("");
            if !matches!(
                target,
                "worklog" | "rule" | "doc" | "install" | "dispatch" | "insight"
            ) {
                return Err(format!("invalid feedback.ui target: {target:?}"));
            }
            let rating = obj.get("rating").and_then(Value::as_str).unwrap_or("");
            if !matches!(rating, "up" | "down") {
                return Err(format!("invalid feedback.ui rating: {rating:?}"));
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_kinds_unique_and_domain_explicit() {
        let mut seen = HashSet::new();
        for e in CATALOG {
            assert!(seen.insert(e.kind), "duplicate kind {}", e.kind);
            assert!(is_valid_domain(e.domain), "invalid domain {}", e.domain);
            let prefix_domain = e.kind.split('.').next().unwrap_or("");
            if is_valid_domain(prefix_domain) {
                // 若前缀本身是 domain 名（task/routing/model/capability/feedback），必须与 domain 一致。
                assert_eq!(
                    prefix_domain, e.domain,
                    "kind {} prefix domain mismatch",
                    e.kind
                );
            }
            for req in e.required {
                assert!(!req.is_empty());
            }
        }
        assert_eq!(domain_for("worklog.generated"), Some("autonomy"));
        assert_eq!(domain_for("rule.injected"), Some("autonomy"));
        assert_eq!(domain_for("hook.error"), Some("system"));
        assert_eq!(domain_for("job.retry"), Some("system"));
        assert_eq!(domain_for("task.created"), Some("task"));
    }

    fn domain_for(kind: &str) -> Option<&'static str> {
        lookup(kind).map(|e| e.domain)
    }

    #[test]
    fn validate_rejects_unregistered_kind() {
        assert!(validate("unknown.kind", &serde_json::json!({})).is_err());
        assert!(validate("task.created", &serde_json::json!("not-an-object")).is_err());
    }

    #[test]
    fn validate_required_fields_and_enums() {
        let cases = [
            (
                "task.created",
                serde_json::json!({"source":"manual","agent":"claude","permissionMode":"ask"}),
                serde_json::json!({"source":"manual"}),
            ),
            (
                "task.finished",
                serde_json::json!({"status":"done"}),
                serde_json::json!({"status":"running"}),
            ),
            (
                "model.routed",
                serde_json::json!({"reason":"explicit","modelId":"m"}),
                serde_json::json!({"modelId":"m"}),
            ),
            (
                "feedback.ui",
                serde_json::json!({"target":"worklog","targetId":"w1","rating":"up"}),
                serde_json::json!({"target":"worklog","targetId":"w1"}),
            ),
            (
                "routing.decision",
                serde_json::json!({"requestId":"r1","chosenAction":"create_new","confidence":0.9,"outcome":"auto"}),
                serde_json::json!({"requestId":"r1"}),
            ),
        ];
        for (kind, good, bad) in cases {
            assert!(validate(kind, &good).is_ok(), "{kind} good payload failed");
            assert!(validate(kind, &bad).is_err(), "{kind} bad payload accepted");
        }
        assert!(validate(
            "feedback.ui",
            &serde_json::json!({"target":"worklog","targetId":"w1","rating":"sideways"})
        )
        .is_err());
        assert!(validate("task.finished", &serde_json::json!({"status": null})).is_err());
    }
}
