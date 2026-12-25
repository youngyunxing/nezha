import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Eraser, ExternalLink, Loader2, Search, ShieldCheck } from "lucide-react";
import type { AppSettings } from "../../app-settings/types";
import type { CapabilityCandidate, CapabilityInstallCard, DiscoverOutcome } from "../../../types";

const SOURCE_META: Record<string, string> = {
  "mcp-registry": "官方 MCP Registry",
  npm: "npm registry",
  github: "GitHub 仓库",
  "claude-marketplace": "本地市场缓存",
  web: "网页搜索",
};

const DEFAULT_SOURCES = ["mcp-registry", "npm", "github", "claude-marketplace"];

function sourceBadgeLabel(c: CapabilityCandidate): string {
  return SOURCE_META[c.source] ?? c.source;
}

export function CapabilityDiscoverSection({
  runG1,
  onOpenCard,
  onAutoInstalled,
}: {
  projectId: string;
  runG1: boolean;
  onOpenCard: (card: CapabilityInstallCard) => void;
  onAutoInstalled: () => void;
}) {
  const [query, setQuery] = useState("");
  const [sources, setSources] = useState<string[]>(DEFAULT_SOURCES);
  const [webEnabled, setWebEnabled] = useState(false);
  const [outcome, setOutcome] = useState<DiscoverOutcome | null>(null);
  const [searching, setSearching] = useState(false);
  const [preparingKey, setPreparingKey] = useState<string | null>(null);
  const [error, setError] = useState("");

  useEffect(() => {
    let alive = true;
    const load = () => {
      invoke<AppSettings>("load_app_settings")
        .then((s) => {
          if (alive) setWebEnabled(Boolean(s?.capability_web_search_enabled));
        })
        .catch(() => {});
    };
    load();
    window.addEventListener("nezha:app-settings-changed", load);
    return () => {
      alive = false;
      window.removeEventListener("nezha:app-settings-changed", load);
    };
  }, []);

  const toggleSource = (key: string) => {
    if (key === "web" && !webEnabled) {
      setError("网页 HTML 搜索源默认关闭，请先在「设置 → 自主与记忆 → 能力获取」中开启。");
      return;
    }
    setSources((prev) => (prev.includes(key) ? prev.filter((s) => s !== key) : [...prev, key]));
  };

  const doSearch = useCallback(async () => {
    const q = query.trim();
    if (!q) {
      setError("请输入要查找的能力关键词，例如 pdf、playwright、postgres");
      return;
    }
    setSearching(true);
    setError("");
    try {
      const res = await invoke<DiscoverOutcome>("capability_discover", { query: q, sources });
      setOutcome(res);
    } catch (e) {
      setError(String(e));
    } finally {
      setSearching(false);
    }
  }, [query, sources]);

  const clearCache = async () => {
    try {
      await invoke<number>("capability_discover_clear_cache");
      setOutcome(null);
      setError("");
    } catch (e) {
      setError(String(e));
    }
  };

  const prepareCandidate = async (c: CapabilityCandidate) => {
    const k = `${c.source}:${c.sourceRef}:${c.name}`;
    setPreparingKey(k);
    setError("");
    try {
      const card = await invoke<CapabilityInstallCard>("capability_prepare_install", {
        candidate: c,
        runG1,
        autoInstallL1: false,
      });
      if (card.installedEntry) {
        onAutoInstalled();
      }
      onOpenCard(card);
    } catch (e) {
      setError(String(e));
    } finally {
      setPreparingKey(null);
    }
  };

  const candidates = outcome?.candidates ?? [];

  return (
    <div data-testid="capability-discover-section">
      <div className="au-muted">
        免费源匿名并发检索（单源失败不影响其他源，缓存 24h）。进入安装前统一走 G0 → G1 → 安全闸后的 G2 → G3 评估卡。
      </div>
      <div className="au-chips">
        {Object.entries(SOURCE_META).map(([k, label]) => (
          <button
            key={k}
            type="button"
            className="au-chip"
            aria-pressed={sources.includes(k)}
            data-testid={`source-chip-${k}`}
            onClick={() => toggleSource(k)}
          >
            {label}
            {k === "web" && !webEnabled ? "（关）" : ""}
          </button>
        ))}
      </div>
      <div className="au-toolbar">
        <input
          className="au-input"
          aria-label="外部能力搜索关键词"
          placeholder="输入关键词搜 Skill / MCP（如 pdf、postgres）…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !searching) void doSearch();
          }}
        />
        <button type="button" className="au-btn" disabled={searching || !query.trim()} onClick={() => void doSearch()}>
          {searching ? <Loader2 size={12} className="au-spin" /> : <Search size={12} />}
          {searching ? "检索中…" : "搜索外部源"}
        </button>
        <button type="button" className="au-icon-btn" aria-label="清空外部搜索缓存" onClick={() => void clearCache()}>
          <Eraser size={13} />
        </button>
      </div>

      {error && (
        <div className="au-notice" data-tone="error" role="alert">
          {error}
        </div>
      )}

      {outcome && (
        <div className="au-meta-row" data-testid="discover-summary">
          <span className="au-muted">
            共 {candidates.length} 个候选{outcome.fromCache ? "（24h 缓存）" : ""}
          </span>
        </div>
      )}
      {outcome?.warnings.map((w, i) => (
        <div key={`warn-${i}`} className="au-notice" data-tone="info">
          {w}
        </div>
      ))}

      {candidates.map((c, idx) => {
        const k = `${c.source}:${c.sourceRef}:${c.name}`;
        return (
          <div key={`${k}-${idx}`} className="au-card" data-testid={`discover-item-${idx}`}>
            <div className="au-card-head">
              <span className="au-card-title">{c.name}</span>
              <div className="au-chips">
                <span className="au-pill" data-tone="accent">
                  {c.kindHint === "mcp" ? "MCP" : "Skill"}
                </span>
                <span className="au-pill">{sourceBadgeLabel(c)}</span>
                <span className="au-pill" data-tone={c.trustTier === 1 ? "ok" : c.trustTier === 2 ? "accent" : "warn"}>
                  T{c.trustTier}
                </span>
              </div>
            </div>
            <div className="au-muted">{c.description || "（来源未提供描述）"}</div>
            <div className="au-muted">
              {c.version ? `版本 ${c.version} · ` : ""}
              {c.stars != null ? `★ ${c.stars} · ` : ""}
              {c.license ? `许可 ${c.license}` : ""}
            </div>
            <div className="au-chips">
              {c.installable ? (
                <button
                  type="button"
                  className="au-btn"
                  disabled={preparingKey !== null}
                  onClick={() => void prepareCandidate(c)}
                >
                  {preparingKey === k ? <Loader2 size={11} className="au-spin" /> : <ShieldCheck size={11} />}
                  {preparingKey === k ? "下载与审计中…" : runG1 ? "审计评估（G0+G1+G2）" : "审计评估（G0）"}
                </button>
              ) : (
                <span className="au-muted">不可自动获取安装</span>
              )}
              {c.sourceUrl.startsWith("http") && (
                <button
                  type="button"
                  className="au-btn au-btn-ghost"
                  onClick={() => void openUrl(c.sourceUrl).catch(() => {})}
                >
                  <ExternalLink size={11} />
                  打开来源
                </button>
              )}
            </div>
          </div>
        );
      })}
    </div>
  );
}
