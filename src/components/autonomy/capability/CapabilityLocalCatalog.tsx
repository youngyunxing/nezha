import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { History, Loader2, RefreshCw, ShieldCheck } from "lucide-react";
import type { AuditReport, LocalCapabilityItem, LocalCatalogView } from "../../../types";
import { AuditReportView, verdictMeta } from "./AuditReportView";
import { CATEGORY_ORDER, capabilityLayerLabel, categoryLabelZh } from "../../../utils/ruleCategory";

export function CapabilityLocalCatalog({ projectId, runG1, reloadSignal }: { projectId: string; runG1: boolean; reloadSignal: number }) {
  const [catalog, setCatalog] = useState<LocalCatalogView | null>(null);
  const [kindFilter, setKindFilter] = useState<"all" | "skill" | "mcp" | "plugin">("all");
  const [catFilter, setCatFilter] = useState<string>("all");
  const [query, setQuery] = useState("");
  const [showCount, setShowCount] = useState(30);
  const [loading, setLoading] = useState(false);
  const [auditingKey, setAuditingKey] = useState<string | null>(null);
  const [report, setReport] = useState<AuditReport | null>(null);
  const [historyFor, setHistoryFor] = useState<string | null>(null);
  const [historyReports, setHistoryReports] = useState<AuditReport[]>([]);
  const [dirInput, setDirInput] = useState("");
  const [error, setError] = useState("");

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const v = await invoke<LocalCatalogView>("capability_scan_local", { projectId });
      setCatalog(v);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, [projectId]);

  useEffect(() => {
    void load();
  }, [load, reloadSignal]);

  const presentCategories = useMemo(() => {
    const seen = new Set<string>();
    for (const it of catalog?.items ?? []) {
      for (const c of it.categories ?? []) seen.add(c);
    }
    return CATEGORY_ORDER.filter((c) => seen.has(c));
  }, [catalog]);

  const filtered = useMemo(() => {
    const all = catalog?.items ?? [];
    const q = query.trim().toLowerCase();
    return all.filter((i) => {
      if (kindFilter !== "all" && i.kind !== kindFilter) return false;
      if (catFilter !== "all" && !(i.categories ?? []).includes(catFilter)) return false;
      if (q && !`${i.name} ${i.description}`.toLowerCase().includes(q)) return false;
      return true;
    });
  }, [catalog, kindFilter, catFilter, query]);

  const auditItem = async (item: LocalCapabilityItem) => {
    setAuditingKey(item.key);
    setError("");
    try {
      const r = await invoke<AuditReport>("capability_audit_local_item", { key: item.key, runG1 });
      setReport(r);
    } catch (e) {
      setError(String(e));
    } finally {
      setAuditingKey(null);
    }
  };

  const showHistory = async (item: LocalCapabilityItem) => {
    if (historyFor === item.key) {
      setHistoryFor(null);
      return;
    }
    try {
      const list = await invoke<AuditReport[]>("capability_list_audits", { candidateKey: item.key, limit: 10 });
      setHistoryReports(Array.isArray(list) ? list : []);
      setHistoryFor(item.key);
    } catch (e) {
      setError(String(e));
    }
  };

  const auditCustomDir = async () => {
    const p = dirInput.trim();
    if (!p) return;
    setAuditingKey("__custom_dir__");
    setError("");
    try {
      const r = await invoke<AuditReport>("capability_audit_path", { path: p, runG1 });
      setReport(r);
    } catch (e) {
      setError(String(e));
    } finally {
      setAuditingKey(null);
    }
  };

  return (
    <div data-testid="capability-local-catalog">
      <div className="au-toolbar">
        <div className="au-chips">
          {(
            [
              ["all", `全部 ${catalog?.summary.total ?? 0}`],
              ["skill", `Skill ${catalog?.summary.skills ?? 0}`],
              ["mcp", `MCP ${catalog?.summary.mcp ?? 0}`],
              ["plugin", `插件 ${catalog?.summary.plugins ?? 0}`],
            ] as const
          ).map(([k, label]) => (
            <button
              key={k}
              type="button"
              className="au-chip"
              aria-pressed={kindFilter === k}
              onClick={() => setKindFilter(k)}
            >
              {label}
            </button>
          ))}
        </div>
        <button type="button" className="au-icon-btn" aria-label="刷新能力目录" onClick={() => void load()}>
          <RefreshCw size={14} />
        </button>
      </div>

      {presentCategories.length > 0 && (
        <div className="au-toolbar" data-testid="cap-category-filter-row">
          <div className="au-chips">
            <button type="button" className="au-chip" aria-pressed={catFilter === "all"} onClick={() => setCatFilter("all")}>
              全部分类
            </button>
            {presentCategories.map((c) => (
              <button
                key={c}
                type="button"
                className="au-chip"
                aria-pressed={catFilter === c}
                onClick={() => setCatFilter(c)}
              >
                {categoryLabelZh(c)}
              </button>
            ))}
          </div>
        </div>
      )}

      <div className="au-toolbar">
        <input
          className="au-input"
          aria-label="搜索本机能力"
          placeholder="搜索能力名或描述…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </div>

      <details className="au-details">
        <summary>审计指定本地目录…</summary>
        <div className="au-details-body">
          <input
            className="au-input"
            aria-label="待审计目录路径"
            placeholder="输入 Skill/包目录绝对路径（仅限白名单目录内）"
            value={dirInput}
            onChange={(e) => setDirInput(e.target.value)}
          />
          <button
            type="button"
            className="au-btn"
            disabled={auditingKey !== null || !dirInput.trim()}
            onClick={() => void auditCustomDir()}
          >
            {auditingKey === "__custom_dir__" ? <Loader2 size={12} className="au-spin" /> : <ShieldCheck size={12} />}
            审计该目录
          </button>
        </div>
      </details>

      {error && (
        <div className="au-notice" data-tone="error" role="alert">
          {error}
        </div>
      )}

      {report && <AuditReportView report={report} onClose={() => setReport(null)} />}

      {loading && !catalog ? (
        <div className="au-empty">正在扫描本机 Skill / MCP / 插件…</div>
      ) : filtered.length === 0 ? (
        <div className="au-empty">没有匹配的能力项。</div>
      ) : (
        filtered.slice(0, showCount).map((item) => (
          <div key={item.key} className="au-card" data-testid={`cap-item-${item.key}`}>
            <div className="au-card-head">
              <span className="au-card-title">{item.name}</span>
              <span className="au-pill" data-tone={item.needsAuth ? "warn" : "accent"}>
                {item.kind === "skill" ? "Skill" : item.kind === "mcp" ? "MCP" : item.kind === "plugin" ? "插件" : item.kind}
              </span>
            </div>
            <div className="au-meta-row">
              <span className="au-pill" data-testid={`cap-layer-${item.key}`}>
                {item.scope === "plugin" ? "插件源" : capabilityLayerLabel(item)}
              </span>
              {(item.categories ?? []).map((c) => (
                <span key={c} className="au-pill">{categoryLabelZh(c)}</span>
              ))}
              {item.managedByNezha && <span className="au-pill" data-tone="ok">Flow Router 受管</span>}
              {item.needsAuth && <span className="au-pill" data-tone="warn">缺环境变量</span>}
              {item.version && <span className="au-muted">v{item.version}</span>}
            </div>
            <div className="au-muted">{item.description}</div>
            <div className="au-muted">
              {item.kind === "skill" && item.contextChars > 0 ? `SKILL.md 约 ${item.contextChars} 字符` : ""}
              {item.kind === "mcp" && item.envKeys.length > 0 ? `声明 env 键：${item.envKeys.join(", ")}` : ""}
            </div>
            <div className="au-chips">
              <button
                type="button"
                className="au-btn"
                disabled={auditingKey !== null}
                onClick={() => void auditItem(item)}
              >
                {auditingKey === item.key ? <Loader2 size={11} className="au-spin" /> : <ShieldCheck size={11} />}
                {auditingKey === item.key ? "审计中…" : runG1 ? "G0+G1 审计" : "G0 审计"}
              </button>
              <button type="button" className="au-btn au-btn-ghost" onClick={() => void showHistory(item)}>
                <History size={11} />
                {historyFor === item.key ? "收起历史" : "历史报告"}
              </button>
            </div>
            {historyFor === item.key && (
              <div className="au-details-body" data-testid={`cap-history-${item.key}`}>
                {historyReports.length === 0 ? (
                  <span className="au-muted">还没有审计报告，点上方按钮做一次审计。</span>
                ) : (
                  historyReports.map((h, idx) => (
                    <div key={`${h.contentHash}-${idx}`} className="au-list-row">
                      <div className="au-row-main">
                        <div className="au-row-title">
                          {verdictMeta(h.verdict).label} · {new Date(h.reviewedAt).toLocaleString()}
                        </div>
                        <div className="au-row-sub">
                          G1 {h.gates.g1} · 发现 {h.findings.length} 项
                        </div>
                      </div>
                      <button type="button" className="au-btn" onClick={() => setReport(h)}>
                        查看
                      </button>
                    </div>
                  ))
                )}
              </div>
            )}
          </div>
        ))
      )}
      {filtered.length > showCount && (
        <button type="button" className="au-btn" onClick={() => setShowCount((c) => c + 40)}>
          显示更多（已显示 {showCount} / {filtered.length}）
        </button>
      )}
    </div>
  );
}
