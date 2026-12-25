import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Plus,
  RefreshCw,
  Sparkles,
  Trash2,
  Zap,
} from "lucide-react";
import s from "../../styles";
import type {
  ModelPolicy,
  ModelProbeResult,
  ModelProfile,
  ModelsState,
} from "../../types";
import {
  modelShortLabel,
  normalizeModelInput,
} from "../../utils/modelSelection";
import { SelectField } from "../new-task/NewTaskDialog";

const DEFAULT_OPT = "__default__";
const OFF_OPT = "__off__";
const NONE_OPT = "__none__";

function syncTwoTier(p: ModelPolicy): ModelPolicy {
  return { ...p, tiers: { ...p.tiers, standard: p.tiers.fast } };
}

function providerHint(p: ModelProfile): string {
  if (p.label.includes(" · ")) return p.label.split(" · ")[0];
  return p.provider === "manual" ? "自定义" : p.provider;
}

export function ModelRoutingPanel() {
  const [data, setData] = useState<ModelsState | null>(null);
  const [draft, setDraft] = useState<ModelPolicy | null>(null);
  const [manualId, setManualId] = useState("");
  const [saving, setSaving] = useState(false);
  const [savedTip, setSavedTip] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [probing, setProbing] = useState<Record<string, boolean>>({});
  const [probeMap, setProbeMap] = useState<Record<string, ModelProbeResult>>({});

  const applyState = useCallback((next: ModelsState) => {
    setData(next);
    setDraft(syncTwoTier(next.policy));
  }, []);

  const loadState = useCallback(async () => {
    setError(null);
    try {
      const next = await invoke<ModelsState>("models_get_state");
      applyState(next);
    } catch (e) {
      setError(String(e));
    }
  }, [applyState]);

  // 只读取状态，不在挂载时自动跑模型探测（避免无故消耗额度）。
  useEffect(() => {
    void loadState();
  }, [loadState]);

  function flashSaved() {
    setSavedTip(true);
    window.setTimeout(() => setSavedTip(false), 2000);
  }

  async function savePolicy() {
    if (!draft || saving) return;
    setSaving(true);
    setSavedTip(false);
    setError(null);
    try {
      const saved = await invoke<ModelPolicy>("models_save", {
        policy: syncTwoTier(draft),
      });
      const clean = syncTwoTier(saved);
      setDraft(clean);
      setData((prev) => (prev ? { ...prev, policy: clean } : prev));
      flashSaved();
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  }

  function setTierModel(tier: "fast" | "deep", option: string) {
    const val = option === NONE_OPT ? "" : option;
    setDraft((prev) => {
      if (!prev) return prev;
      const tiers = { ...prev.tiers, [tier]: val };
      if (tier === "fast") tiers.standard = val;
      return { ...prev, tiers };
    });
  }

  function setRole(key: "router" | "reviewer" | "subagent", option: string) {
    setDraft((prev) => {
      if (!prev) return prev;
      const roles = { ...prev.roles };
      if (option === DEFAULT_OPT) delete roles[key];
      else if (option === OFF_OPT) roles[key] = "";
      else roles[key] = option;
      return { ...prev, roles };
    });
  }

  async function addManual() {
    const { id, oneM } = normalizeModelInput(manualId);
    if (!id) return;
    setError(null);
    try {
      await invoke<ModelProfile>("models_add_manual", {
        input: { id, oneM, label: null },
      });
      setManualId("");
      await loadState();
    } catch (e) {
      setError(String(e));
    }
  }

  async function removeManual(id: string) {
    setError(null);
    try {
      await invoke("models_remove_manual", { id });
      await loadState();
    } catch (e) {
      setError(String(e));
    }
  }

  async function probe(id: string) {
    if (probing[id]) return;
    setProbing((prev) => ({ ...prev, [id]: true }));
    try {
      const res = await invoke<ModelProbeResult>("models_probe_model", { id });
      setProbeMap((prev) => ({ ...prev, [id]: res }));
    } catch (e) {
      setProbeMap((prev) => ({
        ...prev,
        [id]: { modelId: id, ok: false, latencyMs: 0, error: String(e) },
      }));
    } finally {
      setProbing((prev) => ({ ...prev, [id]: false }));
    }
  }

  const profiles = data?.profiles ?? [];
  const modelPickOptions = [
    { value: NONE_OPT, label: "默认（沿用当前默认模型）" },
    ...profiles.map((p) => ({ value: p.id, label: p.label })),
  ];
  const proxyOk = data?.proxyHealthy ?? false;
  const stackOk = data?.stackModeActive ?? false;

  const roles: Array<{
    key: "subagent" | "router" | "reviewer";
    label: string;
    tip: string;
    defaultText: string;
  }> = [
    { key: "subagent", label: "子代理", tip: "子代理默认模型", defaultText: "跟随基础快速" },
    { key: "router", label: "判断路由", tip: "入口分流判断使用的模型", defaultText: "跟随基础快速" },
    { key: "reviewer", label: "审查模型", tip: "独立复核使用的模型", defaultText: "跟随高级复杂" },
  ];

  return (
    <div style={s.mrRoot}>
      {/* 1. 状态条 */}
      <div style={s.mrStatusBar}>
        <span style={s.mrStatusItem}>
          <span style={proxyOk ? s.mrDotOk : s.mrDotOff} />
          {proxyOk ? "本地代理正常" : "本地代理未连接"}
        </span>
        <span style={s.mrStatusItem}>
          <span style={stackOk ? s.mrDotOk : s.mrDotOff} />
          {stackOk ? "聚合模式已开启" : "非聚合模式"}
        </span>
        <button
          type="button"
          style={s.mrStatusRefresh}
          onClick={() => void loadState()}
          title="刷新状态"
          aria-label="刷新状态"
        >
          <RefreshCw size={13} />
        </button>
      </div>

      {/* 2. 两档分工 */}
      <div style={s.mrSectionHeader}>
        <div>
          <div style={s.mrTitle}>模型分工</div>
          <div style={s.mrSubtitle}>选择哪个模型负责哪一类活</div>
        </div>
        <div style={s.mrHeaderActions}>
          {savedTip && (
            <span style={s.mrSavedWrap}>
              <Check size={13} />
              <span>已保存</span>
            </span>
          )}
          <button
            type="button"
            style={saving ? s.forkDialogPrimaryBtnDisabled : s.forkDialogPrimaryBtn}
            disabled={saving || !draft}
            onClick={() => void savePolicy()}
          >
            保存
          </button>
        </div>
      </div>

      <div style={s.mrTierGrid}>
        <div style={s.mrTierCard}>
          <div style={s.mrTierCardTop}>
            <span style={s.mrTierIconFast}>
              <Zap size={15} strokeWidth={2} />
            </span>
            <div>
              <div style={s.mrTierName}>基础 / 快速</div>
              <div style={s.mrTierDesc}>日常基础活、判断与命名</div>
            </div>
          </div>
          <SelectField
            value={draft?.tiers.fast ? draft.tiers.fast : NONE_OPT}
            label="基础 / 快速模型"
            options={modelPickOptions}
            onChange={(v) => setTierModel("fast", v)}
          />
        </div>

        <div style={s.mrTierCard}>
          <div style={s.mrTierCardTop}>
            <span style={s.mrTierIconDeep}>
              <Sparkles size={15} strokeWidth={2} />
            </span>
            <div>
              <div style={s.mrTierName}>高级 / 复杂</div>
              <div style={s.mrTierDesc}>复杂重构、疑难问题</div>
            </div>
          </div>
          <SelectField
            value={draft?.tiers.deep ? draft.tiers.deep : NONE_OPT}
            label="高级 / 复杂模型"
            options={modelPickOptions}
            onChange={(v) => setTierModel("deep", v)}
          />
        </div>
      </div>

      {/* 3. 高级角色折叠区（默认收起） */}
      <div style={s.mrCollapseCard}>
        <button
          type="button"
          style={s.mrCollapseHeader}
          aria-expanded={showAdvanced}
          onClick={() => setShowAdvanced((v) => !v)}
        >
          <span style={s.mrCollapseTitle}>
            {showAdvanced ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
            <span>高级角色设置</span>
          </span>
          <span style={s.mrCollapseHint}>子代理 / 判断路由 / 审查</span>
        </button>
        {showAdvanced && draft && (
          <div style={s.mrCollapseBody}>
            {roles.map((r) => {
              const cur = draft.roles[r.key];
              const value =
                cur === undefined
                  ? DEFAULT_OPT
                  : cur.trim() === ""
                    ? OFF_OPT
                    : cur;
              const opts = [
                { value: DEFAULT_OPT, label: `默认（${r.defaultText}）` },
                { value: OFF_OPT, label: "关闭覆盖（用系统默认）" },
                { value: "fast", label: "跟随基础 / 快速" },
                { value: "deep", label: "跟随高级 / 复杂" },
                ...profiles.map((p) => ({ value: p.id, label: p.label })),
              ];
              return (
                <div key={r.key} style={s.mrRoleRow}>
                  <span style={s.mrRoleLabel} title={r.tip}>
                    {r.label}
                  </span>
                  <div style={s.mrRoleSelect}>
                    <SelectField
                      value={value}
                      label={r.label}
                      options={opts}
                      onChange={(v) => setRole(r.key, v)}
                    />
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* 4. 可用模型清单 */}
      <div>
        <div style={s.mrCompactHeader}>
          <div style={s.mrTitleSm}>
            可用模型
            <span style={s.mrCountBadge}>{profiles.length}</span>
          </div>
          {error && <span style={s.mrErrorInline}>{error}</span>}
        </div>
        <div style={s.mrModelList}>
          {profiles.map((p) => {
            const pr = probeMap[p.id];
            return (
              <div key={p.id} style={s.mrModelRow}>
                <div style={s.mrModelInfo}>
                  <div style={s.mrModelNameLine}>
                    <span style={s.mrModelName}>{modelShortLabel(p.id)}</span>
                    {p.oneM && <span style={s.mrOneMPill}>1M</span>}
                    {p.source === "manual" && <span style={s.mrManualPill}>手动</span>}
                  </div>
                  <div style={s.mrModelSubLine} title={p.id}>
                    <span>{providerHint(p)}</span>
                    {pr && pr.ok && (
                      <span style={s.mrProbeOk}>
                        <CheckCircle2 size={12} />
                        可用 · {(pr.latencyMs / 1000).toFixed(1)}s
                      </span>
                    )}
                    {pr && !pr.ok && <span> · 暂不可用</span>}
                  </div>
                </div>
                <div style={s.mrModelBtns}>
                  <button
                    type="button"
                    style={s.mrTestBtn}
                    disabled={!!probing[p.id]}
                    onClick={() => void probe(p.id)}
                  >
                    {probing[p.id] ? "测试中…" : "测试"}
                  </button>
                  {p.source === "manual" && (
                    <button
                      type="button"
                      style={s.mrDeleteBtn}
                      aria-label={`删除 ${p.id}`}
                      title="移除该手动模型"
                      onClick={() => void removeManual(p.id)}
                    >
                      <Trash2 size={13} />
                    </button>
                  )}
                </div>
              </div>
            );
          })}
        </div>
        <div style={s.mrAddRow}>
          <div style={s.mrAddInput}>
            <input
              style={s.forkDialogInput}
              aria-label="手动添加模型 ID"
              placeholder="手动添加模型 ID（支持 [1m]）…"
              value={manualId}
              onChange={(e) => setManualId(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  void addManual();
                }
              }}
            />
          </div>
          <button type="button" style={s.mrAddBtn} onClick={() => void addManual()}>
            <Plus size={13} />
            添加
          </button>
        </div>
      </div>
    </div>
  );
}
