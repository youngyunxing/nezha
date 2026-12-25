import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Download, Loader2, RefreshCw, Sparkles } from "lucide-react";
import type { InsightProposal, InsightsSummary } from "../../types";
import {
  actionTypeLabel,
  formatDurationShort,
  formatRate,
  modelSuccessRate,
  proposalStatusMeta,
} from "../../utils/insightsFormat";
import { formatShortDateTime } from "./autonomyFormat";

function TrendChart({ daily }: { daily: InsightsSummary["daily"] }) {
  const width = 320;
  const height = 76;
  const maxVal = Math.max(1, ...daily.map((d) => Math.max(d.done, d.failed, d.created)));
  const groupW = daily.length > 0 ? width / daily.length : width;
  const barW = Math.max(2, Math.min(12, groupW * 0.5));

  return (
    <div className="au-card" data-testid="insights-trend-chart">
      <div className="au-card-head">
        <span className="au-card-title">每日任务完成趋势</span>
        <span className="au-muted">蓝柱 = 完成 · 红柱 = 失败</span>
      </div>
      <svg viewBox={`0 0 ${width} ${height}`} className="au-trend-svg" role="img" aria-label="每日完成与失败任务柱状图">
        {daily.map((d, i) => {
          const cx = i * groupW + groupW / 2;
          const hDone = (d.done / maxVal) * 52;
          const hFail = (d.failed / maxVal) * 52;
          const showLabel = daily.length <= 7 || i % Math.ceil(daily.length / 7) === 0 || i === daily.length - 1;
          return (
            <g key={d.date}>
              <rect className="au-svg-bar-done" x={cx - barW / 2} y={60 - hDone} width={barW} height={hDone} rx={1} />
              {d.failed > 0 && (
                <rect className="au-svg-bar-fail" x={cx + barW / 2} y={60 - hFail} width={barW * 0.7} height={hFail} rx={1} />
              )}
              {showLabel && (
                <text className="au-svg-label" x={cx} y={71} textAnchor="middle">
                  {d.date.slice(5)}
                </text>
              )}
            </g>
          );
        })}
      </svg>
    </div>
  );
}

export function InsightsTab({ projectId }: { projectId: string }) {
  const [days, setDays] = useState(7);
  const [onlyCurrentProject, setOnlyCurrentProject] = useState(false);
  const [summary, setSummary] = useState<InsightsSummary | null>(null);
  const [proposals, setProposals] = useState<InsightProposal[]>([]);
  const [loading, setLoading] = useState(false);
  const [reviewing, setReviewing] = useState(false);
  const [statusBusy, setStatusBusy] = useState<string | null>(null);
  const [exporting, setExporting] = useState<string | null>(null);
  const [notice, setNotice] = useState("");
  const [exportInfo, setExportInfo] = useState<{ path: string; count: number; format: string } | null>(null);
  const [error, setError] = useState("");

  const effectiveProjectId = onlyCurrentProject ? projectId : null;

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const [s, list] = await Promise.all([
        invoke<InsightsSummary>("telemetry_get_insights", { projectId: effectiveProjectId, days }),
        invoke<InsightProposal[]>("telemetry_list_proposals", { status: null, limit: 50 }),
      ]);
      setSummary(s);
      setProposals(Array.isArray(list) ? list : []);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, [effectiveProjectId, days]);

  useEffect(() => {
    void load();
  }, [load]);

  const runReview = async () => {
    setReviewing(true);
    setError("");
    setNotice("");
    try {
      const p = await invoke<InsightProposal>("telemetry_run_review", {
        projectId: effectiveProjectId,
        days,
      });
      setProposals((prev) => [p, ...prev.filter((x) => x.id !== p.id)]);
      setNotice("已生成一条复盘候选（基于聚合摘要，待人工审阅）；采纳不会自动修改代码。");
    } catch (e) {
      setError(String(e));
    } finally {
      setReviewing(false);
    }
  };

  const setStatus = async (p: InsightProposal, status: string) => {
    setStatusBusy(p.id);
    setError("");
    try {
      const next = await invoke<InsightProposal>("telemetry_set_proposal_status", {
        proposalId: p.id,
        status,
      });
      setProposals((prev) => prev.map((x) => (x.id === next.id ? next : x)));
    } catch (e) {
      setError(String(e));
    } finally {
      setStatusBusy(null);
    }
  };

  const doExport = async (format: "jsonl" | "md") => {
    setExporting(format);
    setError("");
    setExportInfo(null);
    try {
      const res = await invoke<{ path: string; count: number; format: string }>("telemetry_export", {
        rangeDays: days,
        domains: null,
        projectId: effectiveProjectId,
        format,
      });
      if (res?.path) {
        setExportInfo(res);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setExporting(null);
    }
  };

  const s = summary;
  const tierEntries = useMemo(() => Object.entries(s?.byTierRouted ?? {}), [s]);

  return (
    <div data-testid="insights-tab">
      <div className="au-toolbar">
        <div className="au-chips">
          {[7, 14, 30].map((d) => (
            <button key={d} type="button" className="au-chip" aria-pressed={days === d} onClick={() => setDays(d)}>
              {d} 天
            </button>
          ))}
        </div>
        <button type="button" className="au-icon-btn" aria-label="刷新洞察数据" onClick={() => void load()}>
          <RefreshCw size={14} />
        </button>
      </div>
      <div className="au-toolbar">
        <div className="au-chips">
          <button
            type="button"
            className="au-chip"
            aria-pressed={!onlyCurrentProject}
            onClick={() => setOnlyCurrentProject(false)}
          >
            全部项目
          </button>
          <button
            type="button"
            className="au-chip"
            aria-label="只看当前项目"
            aria-pressed={onlyCurrentProject}
            onClick={() => setOnlyCurrentProject(true)}
          >
            只看当前项目
          </button>
        </div>
      </div>

      {error && (
        <div className="au-notice" data-tone="error" role="alert">
          {error}
        </div>
      )}
      {notice && (
        <div className="au-notice" data-tone="info" role="status">
          {notice}
        </div>
      )}
      {loading && !s && <div className="au-empty">正在聚合事件数据…</div>}

      {s && (
        <>
          <div className="au-muted">
            {s.dateFrom} ~ {s.dateTo} · 扫描 {s.eventsScanned} 条事件（纯本地确定性聚合，与原始事件手算一致）
          </div>
          <div className="au-kpi-grid" data-testid="insights-kpi-grid">
            <div className="au-card">
              <div className="au-muted">任务完成率</div>
              <div className="au-kpi-value" data-testid="kpi-completion-rate">
                {formatRate(s.completionRate)}
              </div>
              <div className="au-muted">
                建 {s.tasksCreated} / 完 {s.tasksDone} / 败 {s.tasksFailed} / 取消 {s.tasksCancelled}
              </div>
            </div>
            <div className="au-card">
              <div className="au-muted">路由准确率</div>
              <div className="au-kpi-value" data-testid="kpi-route-accuracy">{formatRate(s.routeAccuracyRate)}</div>
              <div className="au-muted">
                决策 {s.routeDecisions}（自动 {s.routeAuto} / 确认 {s.routeConfirm}）· 纠错 {s.routeCorrections}
              </div>
            </div>
            <div className="au-card">
              <div className="au-muted">平均耗时 / 轮次</div>
              <div className="au-kpi-value">{formatDurationShort(s.avgDurationMs)}</div>
              <div className="au-muted">平均 {s.avgTurns} 轮 · 输入 {s.promptSubmissions} 次</div>
            </div>
            <div className="au-card">
              <div className="au-muted">返工与评价信号</div>
              <div className="au-kpi-value">{s.corrections + s.reasks}</div>
              <div className="au-muted">
                纠正 {s.corrections} · 重问 {s.reasks} · 👍{s.thumbsUp} 👎{s.thumbsDown}
              </div>
            </div>
          </div>

          <TrendChart daily={s.daily} />

          <div className="au-card">
            <div className="au-card-title">规则与活文档效果</div>
            <div className="au-muted">
              规则：候选 {s.rulesProposed} → 生效 {s.rulesActivated} → 注入 {s.rulesInjected} 次 · 废弃 {s.rulesDeprecated} · 回滚 {s.rulesRolledBack}
            </div>
            <div className="au-muted">
              活文档：更新 {s.docsUpdatedFiles} 个文件 · 仅建议未落 {s.docSuggestions} 次 · 漂移告警 {s.driftFound}
            </div>
          </div>

          <div className="au-card">
            <div className="au-card-title">能力自给漏斗</div>
            <div className="au-muted">
              缺口 {s.capGaps} → 检索 {s.capSearched} → 审计 {s.capAudited}（拒 {s.capRejected}）→ 安装 {s.capInstalled} / AI 生成 {s.capGenerated}
            </div>
            {tierEntries.length > 0 && (
              <div className="au-meta-row">
                {tierEntries.map(([tier, n]) => (
                  <span key={tier} className="au-pill">
                    档位 {tier}：{n}
                  </span>
                ))}
              </div>
            )}
          </div>

          <div className="au-card" data-testid="insights-models-card">
            <div className="au-card-title">模型表现对比（model.routed 关联 task.finished）</div>
            {s.models.length === 0 ? (
              <div className="au-muted">窗口内还没有模型路由记录。</div>
            ) : (
              s.models.map((m) => {
                const rate = modelSuccessRate(m);
                return (
                  <div key={m.modelId} className="au-list-row">
                    <div className="au-row-main">
                      <div className="au-row-title">{m.modelId}</div>
                      <div className="au-row-sub">
                        路由 {m.routed} · 完成 {m.done} · 失败 {m.failed}
                      </div>
                    </div>
                    <span className="au-pill" data-tone={rate == null ? "accent" : rate >= 0.7 ? "ok" : "warn"}>
                      {rate == null ? "未结束" : `成功率 ${formatRate(rate)}`}
                    </span>
                  </div>
                );
              })
            )}
          </div>

          {s.topErrors.length > 0 && (
            <div className="au-card" data-testid="insights-top-errors">
              <div className="au-card-title">高频错误指纹 Top {s.topErrors.length}</div>
              {s.topErrors.map((e) => (
                <div key={e.signature} className="au-list-row">
                  <code>{e.signature}</code>
                  <span className="au-pill" data-tone="warn">
                    {e.count} 次
                  </span>
                </div>
              ))}
            </div>
          )}
        </>
      )}

      <div className="au-set-group">
        <div className="au-set-group-title">复盘候选与导出</div>
        <div className="au-muted">只把聚合摘要（数字与错误指纹，不含会话原文）发给快速档模型，产出建议候选；采纳只记入待办/待确认规则候选。</div>
        <div className="au-chips">
          <button type="button" className="au-btn au-btn-primary" disabled={reviewing} onClick={() => void runReview()}>
            {reviewing ? <Loader2 size={12} className="au-spin" /> : <Sparkles size={12} />}
            {reviewing ? "复盘分析中…" : "生成复盘候选"}
          </button>
          <button type="button" className="au-btn" disabled={exporting !== null} onClick={() => void doExport("jsonl")}>
            <Download size={11} />
            {exporting === "jsonl" ? "导出中…" : "导出 JSONL"}
          </button>
          <button type="button" className="au-btn" disabled={exporting !== null} onClick={() => void doExport("md")}>
            <Download size={11} />
            {exporting === "md" ? "导出中…" : "导出 MD 报告"}
          </button>
        </div>
        {exportInfo && (
          <div className="au-notice" data-tone="info" data-testid="export-result">
            已导出 {exportInfo.count} 条事件（{exportInfo.format}）到：{exportInfo.path}
          </div>
        )}

        {proposals.length === 0 ? (
          <div className="au-muted" data-testid="proposals-empty">
            暂无复盘候选。点上方「生成复盘候选」手动生成，或开启设置里的「每周自动生成洞察复盘候选」。
          </div>
        ) : (
          proposals.map((p) => {
            const sm = proposalStatusMeta(p.status);
            const busy = statusBusy === p.id;
            return (
              <div key={p.id} className="au-card" data-testid={`proposal-${p.id}`}>
                <div className="au-card-head">
                  <span className="au-card-title">{p.title}</span>
                  <span className="au-pill" data-tone={sm.tone}>
                    {sm.label}
                  </span>
                </div>
                <div className="au-meta-row">
                  <span className="au-pill">{p.priority}</span>
                  <span className="au-pill">工作量 {p.effort}</span>
                  <span className="au-pill">{actionTypeLabel(p.actionType)}</span>
                  <span className="au-muted">{formatShortDateTime(p.createdAt)}</span>
                </div>
                <div className="au-muted">证据：{p.evidence}</div>
                <div className="au-muted">假设：{p.hypothesis}</div>
                <div className="au-muted">建议：{p.suggestion}</div>
                {p.statusNote && <div className="au-notice" data-tone="info">{p.statusNote}</div>}
                <div className="au-chips">
                  {p.status !== "adopted" && (
                    <button type="button" className="au-btn" disabled={busy} onClick={() => void setStatus(p, "adopted")}>
                      采纳
                    </button>
                  )}
                  {p.status !== "later" && (
                    <button type="button" className="au-btn au-btn-ghost" disabled={busy} onClick={() => void setStatus(p, "later")}>
                      稍后
                    </button>
                  )}
                  {p.status !== "ignored" && (
                    <button type="button" className="au-btn au-btn-ghost" disabled={busy} onClick={() => void setStatus(p, "ignored")}>
                      忽略
                    </button>
                  )}
                </div>
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
