import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { History, Pencil, Plus, RotateCcw, ShieldAlert } from "lucide-react";
import type { AutonomyOverview, ErrorLibraryView, Rule, RuleTrigger } from "../../types";
import { ruleKindLabel, ruleMatchesFilter, ruleStatusMeta, formatShortDateTime } from "./autonomyFormat";
import { ruleScopeLabelZh } from "../../utils/ruleCategory";
import { RuleEditDialog } from "./RuleEditDialog";

export function RulesTab({
  projectId,
  onCountsChanged,
}: {
  projectId: string;
  onCountsChanged?: () => void;
}) {
  const [rules, setRules] = useState<Rule[]>([]);
  const [overview, setOverview] = useState<AutonomyOverview | null>(null);
  const [errorsView, setErrorsView] = useState<ErrorLibraryView | null>(null);
  const [filter, setFilter] = useState<"all" | "proposed" | "active" | "inactive">("all");
  const [scopeFilter, setScopeFilter] = useState<"all" | "project" | "category" | "global">("all");
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [dialogOpen, setDialogOpen] = useState(false);
  const [editing, setEditing] = useState<Rule | null>(null);
  const [historyFor, setHistoryFor] = useState<string | null>(null);
  const [historyItems, setHistoryItems] = useState<Rule[]>([]);

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const [r, ov, ev] = await Promise.all([
        invoke<Rule[]>("autonomy_list_rules", { projectId, scope: "all" }),
        invoke<AutonomyOverview>("autonomy_get_overview", { projectId }),
        invoke<ErrorLibraryView>("autonomy_list_errors", { projectId }).catch(() => null),
      ]);
      setRules(Array.isArray(r) ? r : []);
      setOverview(ov ?? null);
      setErrorsView(ev);
      onCountsChanged?.();
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectId]);

  useEffect(() => {
    void load();
  }, [load]);

  const setStatus = async (rule: Rule, status: string) => {
    setBusy(true);
    setError("");
    try {
      await invoke("autonomy_set_rule_status", { ruleId: rule.id, projectId, status });
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const resolveConflict = async (resolution: "use_disk" | "use_rules") => {
    setBusy(true);
    try {
      await invoke("autonomy_resolve_claude_md_conflict", { projectId, resolution });
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const toggleHistory = async (rule: Rule) => {
    if (historyFor === rule.id) {
      setHistoryFor(null);
      return;
    }
    try {
      const items = await invoke<Rule[]>("autonomy_list_rule_history", { ruleId: rule.id });
      setHistoryItems(Array.isArray(items) ? items : []);
      setHistoryFor(rule.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const rollback = async (rule: Rule, targetVersion: number) => {
    setBusy(true);
    try {
      await invoke("autonomy_rollback_rule", { ruleId: rule.id, targetVersion, projectId });
      setHistoryFor(null);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const submitDialog = async (payload: {
    isNew: boolean;
    baseRule: Rule | null;
    title: string;
    statement: string;
    kind: string;
    scope: string;
    triggers: RuleTrigger[];
    rationale: string;
  }) => {
    setBusy(true);
    setError("");
    try {
      if (payload.isNew) {
        await invoke("autonomy_create_rule", {
          input: {
            title: payload.title,
            statement: payload.statement,
            kind: payload.kind,
            triggers: payload.triggers,
            scope: payload.scope,
            projectId: payload.scope === "global" || payload.scope === "category" ? null : projectId,
            rationale: payload.rationale,
            risk: "low",
          },
        });
      } else if (payload.baseRule) {
        const base = payload.baseRule;
        const updated: Rule = {
          ...base,
          title: payload.title,
          statement: payload.statement,
          kind: payload.kind as Rule["kind"],
          triggers: payload.triggers,
          rationale: payload.rationale,
        };
        await invoke("autonomy_update_rule", { rule: updated });
      }
      setDialogOpen(false);
      setEditing(null);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const shown = rules
    .filter((r) => ruleMatchesFilter(r, filter) && (scopeFilter === "all" || r.scope === scopeFilter || (scopeFilter === "project" && r.scope === "task")))
    .sort((a, b) => {
      if (a.status === "proposed" && b.status !== "proposed") return -1;
      if (b.status === "proposed" && a.status !== "proposed") return 1;
      return b.updatedAt - a.updatedAt;
    });
  const proposedCount = rules.filter((r) => r.status === "proposed").length;

  return (
    <div data-testid="rules-tab">
      <div className="au-toolbar">
        <div className="au-chips">
          {(
            [
              ["all", `全部 ${rules.length}`],
              ["proposed", `待确认 ${proposedCount}`],
              ["active", "生效中"],
              ["inactive", "已停用"],
            ] as const
          ).map(([k, label]) => (
            <button
              key={k}
              type="button"
              className="au-chip"
              aria-pressed={filter === k}
              onClick={() => setFilter(k)}
            >
              {label}
            </button>
          ))}
        </div>
        <button
          type="button"
          className="au-btn au-btn-primary"
          onClick={() => {
            setEditing(null);
            setDialogOpen(true);
          }}
        >
          <Plus size={12} />
          新增规则
        </button>
      </div>
      <div className="au-toolbar" data-testid="rule-scope-filter-row">
        <div className="au-chips">
          {(
            [
              ["all", "全部层级"],
              ["project", "项目级"],
              ["category", "分类级"],
              ["global", "全局级"],
            ] as const
          ).map(([k, label]) => (
            <button
              key={k}
              type="button"
              className="au-chip"
              aria-pressed={scopeFilter === k}
              onClick={() => setScopeFilter(k)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      {overview?.conflict && (
        <div className="au-notice" role="alert" data-testid="claude-md-conflict-banner">
          <div>
            <ShieldAlert size={13} /> 检测到项目 CLAUDE.md 托管区块被手动修改过，已停止自动覆盖以保护你的改动。
          </div>
          <div className="au-chips">
            <button type="button" className="au-btn" disabled={busy} onClick={() => void resolveConflict("use_disk")}>
              以磁盘为准
            </button>
            <button type="button" className="au-btn" disabled={busy} onClick={() => void resolveConflict("use_rules")}>
              以规则库为准
            </button>
          </div>
        </div>
      )}

      {error && (
        <div className="au-notice" data-tone="error" role="alert">
          {error}
        </div>
      )}
      {!loading && shown.length === 0 && (
        <div className="au-empty">
          暂无规则。完成工作后会从踩坑和纠正中提炼候选（需确认类会出现在「待确认」）；也可以手动新增一条。
        </div>
      )}

      {shown.map((r) => {
        const meta = ruleStatusMeta(r.status);
        return (
          <div key={r.id} className="au-card" data-testid={`rule-card-${r.id}`}>
            <div className="au-card-head">
              <span className="au-card-title">{r.title || r.statement.slice(0, 18)}</span>
              <span className="au-pill" data-tone={meta.tone}>
                {meta.label}
              </span>
            </div>
            <div className="au-card-body">{r.statement}</div>
            <div className="au-meta-row">
              <span className="au-pill">{ruleKindLabel(r.kind)}</span>
              <span className="au-pill">{ruleScopeLabelZh(r)}</span>
              <span className="au-pill">{r.origin === "manual" ? "手动" : "自动"}</span>
              <span className="au-muted">
                v{r.version} · 命中 {r.stats.hits}
                {r.risk ? ` · ${r.risk}` : ""}
              </span>
            </div>
            <div className="au-chips">
              {r.triggers.map((t, i) => (
                <span key={`${t.value}-${i}`} className="au-trigger-chip">
                  {t.kind !== "keyword" ? `${t.kind}:` : ""}
                  {t.value}
                </span>
              ))}
            </div>
            <div className="au-muted">依据：{r.rationale || "-"}</div>
            <div className="au-chips">
              {r.status === "proposed" && (
                <>
                  <button type="button" className="au-btn au-btn-primary" disabled={busy} onClick={() => void setStatus(r, "active")}>
                    确认启用
                  </button>
                  <button type="button" className="au-btn" disabled={busy} onClick={() => void setStatus(r, "rejected")}>
                    拒绝（30 天内不再自动提）
                  </button>
                </>
              )}
              {r.status === "active" ? (
                <button type="button" className="au-btn" disabled={busy} onClick={() => void setStatus(r, "deprecated")}>
                  停用
                </button>
              ) : (
                r.status !== "proposed" && (
                  <button type="button" className="au-btn" disabled={busy} onClick={() => void setStatus(r, "active")}>
                    重新启用
                  </button>
                )
              )}
              <button
                type="button"
                className="au-btn au-btn-ghost"
                disabled={busy}
                onClick={() => {
                  setEditing(r);
                  setDialogOpen(true);
                }}
              >
                <Pencil size={11} />
                编辑
              </button>
              <button type="button" className="au-btn au-btn-ghost" onClick={() => void toggleHistory(r)}>
                <History size={11} />
                {historyFor === r.id ? "收起历史" : "历史/回滚"}
              </button>
            </div>
            {historyFor === r.id && (
              <div className="au-details-body" data-testid={`rule-history-${r.id}`}>
                {historyItems.map((h) => (
                  <div key={`${h.id}-${h.version}`} className="au-list-row">
                    <div className="au-row-main">
                      <div className="au-row-title">
                        v{h.version} · {h.statement}
                      </div>
                      <div className="au-row-sub">{formatShortDateTime(h.updatedAt)}</div>
                    </div>
                    {h.version !== r.version && (
                      <button type="button" className="au-btn" disabled={busy} onClick={() => void rollback(r, h.version)}>
                        <RotateCcw size={11} />
                        回滚到此版
                      </button>
                    )}
                  </div>
                ))}
              </div>
            )}
          </div>
        );
      })}

      {errorsView && errorsView.records.length > 0 && (
        <details className="au-details">
          <summary>错误指纹与已知踩坑（{errorsView.records.length} 个指纹）</summary>
          <div className="au-details-body">
            {errorsView.pitfalls.map((p) => (
              <div key={p.sig} className="au-card">
                <div className="au-card-title">{p.pattern}</div>
                <div className="au-muted">
                  出现 {p.count} 次{p.fix ? ` · 修复办法：${p.fix}` : ""}
                </div>
              </div>
            ))}
          </div>
        </details>
      )}

      {dialogOpen && (
        <RuleEditDialog
          open={dialogOpen}
          initial={editing}
          busy={busy}
          onClose={() => {
            setDialogOpen(false);
            setEditing(null);
          }}
          onSubmit={(payload) => void submitDialog(payload)}
        />
      )}
    </div>
  );
}
