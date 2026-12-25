import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { RefreshCw } from "lucide-react";
import type { AutonomyJob } from "../../types";
import { formatHm, summarizeEventData } from "./autonomyFormat";

const DOMAIN_OPTIONS: Array<{ value: string; label: string }> = [
  { value: "", label: "全部" },
  { value: "autonomy", label: "规则/记录/作业" },
  { value: "routing", label: "路由分流" },
  { value: "model", label: "模型" },
  { value: "capability", label: "能力" },
  { value: "feedback", label: "用户反馈" },
  { value: "task", label: "任务状态" },
  { value: "system", label: "系统异常" },
];

interface TelemetryEnvelope {
  id?: string;
  ts?: number;
  kind?: string;
  domain?: string;
  actor?: string;
  taskId?: string;
  projectId?: string;
  data?: Record<string, unknown>;
}

export function AuditTab({ projectId }: { projectId: string }) {
  const [domain, setDomain] = useState("autonomy");
  const [onlyCurrentProject, setOnlyCurrentProject] = useState(false);
  const [events, setEvents] = useState<TelemetryEnvelope[]>([]);
  const [jobs, setJobs] = useState<AutonomyJob[]>([]);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const [evs, jbs] = await Promise.all([
        invoke<TelemetryEnvelope[]>("telemetry_query", {
          filter: {
            domain: domain || null,
            projectId: onlyCurrentProject ? projectId : null,
            days: 3,
            limit: 150,
          },
        }),
        invoke<AutonomyJob[]>("autonomy_list_jobs", { projectId, limit: 30 }),
      ]);
      setEvents(Array.isArray(evs) ? evs : []);
      setJobs(Array.isArray(jbs) ? jbs : []);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, [domain, onlyCurrentProject, projectId]);

  useEffect(() => {
    void load();
  }, [load]);

  const pendingJobs = jobs.filter((j) => j.state === "pending").length;
  const runningJobs = jobs.filter((j) => j.state === "running").length;
  const failedJobs = jobs.filter((j) => j.state === "failed").slice(0, 5);

  return (
    <div data-testid="audit-tab">
      <div className="au-toolbar">
        <div className="au-chips">
          {DOMAIN_OPTIONS.map((d) => (
            <button
              key={d.value || "all"}
              type="button"
              className="au-chip"
              aria-pressed={domain === d.value}
              onClick={() => setDomain(d.value)}
            >
              {d.label}
            </button>
          ))}
        </div>
        <button type="button" className="au-icon-btn" aria-label="刷新审计日志" onClick={() => void load()}>
          <RefreshCw size={14} />
        </button>
      </div>

      <div className="au-toolbar">
        <label className="au-muted">
          <input
            type="checkbox"
            checked={onlyCurrentProject}
            onChange={(e) => setOnlyCurrentProject(e.target.checked)}
          />{" "}
          只看当前项目
        </label>
        <span className="au-muted">{loading ? "加载中…" : `最近 ${events.length} 条`}</span>
      </div>

      {error && (
        <div className="au-notice" data-tone="error" role="alert">
          {error}
        </div>
      )}

      <details className="au-details" open={runningJobs + pendingJobs + failedJobs.length > 0}>
        <summary>
          后台作业队列（运行 {runningJobs} · 排队 {pendingJobs} · 最近失败 {failedJobs.length}）
        </summary>
        <div className="au-details-body" data-testid="audit-jobs-summary">
          {jobs.length === 0 && <div className="au-muted">当前没有在途或近期作业。</div>}
          {jobs.slice(0, 8).map((j) => (
            <div key={j.id} className="au-list-row">
              <div className="au-row-main">
                <div className="au-row-title">
                  {j.kind} · {j.taskId ? `任务 ${j.taskId.slice(-6)}` : "全局"}
                </div>
                <div className="au-row-sub">{j.error ? `错误：${j.error}` : `尝试 ${j.attempts} 次`}</div>
              </div>
              <span
                className="au-pill"
                data-tone={j.state === "failed" ? "danger" : j.state === "done" ? "ok" : "warn"}
              >
                {j.state}
              </span>
            </div>
          ))}
        </div>
      </details>

      {events.length === 0 && !loading ? (
        <div className="au-empty">该筛选条件下暂无日志事件。</div>
      ) : (
        events.map((ev, idx) => {
          const key = ev.id || `${ev.ts}-${idx}`;
          const open = expandedId === key;
          return (
            <div key={key} className="au-card">
              <button
                type="button"
                className="au-btn au-btn-ghost au-event-head"
                aria-expanded={open}
                onClick={() => setExpandedId(open ? null : key)}
              >
                <span className="au-row-main">
                  <span className="au-row-title">
                    {ev.kind || "event"}{" "}
                    <span className="au-muted">{ev.ts ? formatHm(ev.ts) : ""}</span>
                  </span>
                  <span className="au-row-sub">{summarizeEventData(ev.data)}</span>
                </span>
              </button>
              {open && <pre className="au-pre">{JSON.stringify(ev, null, 2).slice(0, 5000)}</pre>}
            </div>
          );
        })
      )}
    </div>
  );
}
