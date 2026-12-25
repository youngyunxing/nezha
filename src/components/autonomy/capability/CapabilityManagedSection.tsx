import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { HeartPulse, Loader2, RefreshCw, RotateCcw, Sparkles, Trash2, TrendingUp } from "lucide-react";
import type { CapabilityEntry, CapabilityInstallCard, UpgradeCheckResult } from "../../../types";

function stateMeta(state: string): { label: string; tone: string } {
  switch (state) {
    case "available":
      return { label: "可用", tone: "ok" };
    case "needs_auth":
      return { label: "缺环境变量", tone: "warn" };
    case "broken":
      return { label: "损坏", tone: "danger" };
    case "degraded":
      return { label: "降级", tone: "warn" };
    default:
      return { label: state, tone: "accent" };
  }
}

export function CapabilityManagedSection({
  projectId,
  reloadSignal,
  onOpenCard,
  onChanged,
}: {
  projectId: string;
  reloadSignal: number;
  onOpenCard: (card: CapabilityInstallCard) => void;
  onChanged: () => void;
}) {
  const [entries, setEntries] = useState<CapabilityEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [confirmUninstall, setConfirmUninstall] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<Record<string, string>>({});
  const [error, setError] = useState("");

  const [genOpen, setGenOpen] = useState(false);
  const [genGoal, setGenGoal] = useState("");
  const [genName, setGenName] = useState("");
  const [generating, setGenerating] = useState(false);
  const [genNotice, setGenNotice] = useState("");

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const list = await invoke<CapabilityEntry[]>("capability_list_installed");
      setEntries(Array.isArray(list) ? list : []);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load, reloadSignal]);

  const runAction = async (key: string, fn: () => Promise<string>) => {
    setBusyKey(key);
    setError("");
    try {
      const note = await fn();
      if (note) setFeedback((prev) => ({ ...prev, [key]: note }));
      await load();
      onChanged();
    } catch (e) {
      setFeedback((prev) => ({ ...prev, [key]: `操作失败：${String(e)}` }));
    } finally {
      setBusyKey(null);
    }
  };

  const healthCheck = (entry: CapabilityEntry) =>
    runAction(entry.key, async () => {
      const next = await invoke<CapabilityEntry>("capability_health_check", { key: entry.key });
      const st = stateMeta(next.state);
      return `健康检查结果：${st.label}（${next.state === "available" ? "包与配置正常" : "请查看是否需要补环境变量或重新安装"}）`;
    });

  const checkUpgrade = (entry: CapabilityEntry) =>
    runAction(entry.key, async () => {
      const res = await invoke<UpgradeCheckResult>("capability_check_upgrade", { key: entry.key });
      if (res.card) {
        onOpenCard(res.card);
      }
      return res.reason || (res.upgraded ? "已升级完成" : "已检查");
    });

  const rollback = (entry: CapabilityEntry, toVersion: string | null) =>
    runAction(entry.key, async () => {
      const next = await invoke<CapabilityEntry>("capability_rollback", { key: entry.key, toVersion });
      return `已回滚到版本 ${next.version}（正在运行的会话不热插拔，下次启动任务生效）`;
    });

  const pinProject = (entry: CapabilityEntry) =>
    runAction(entry.key, async () => {
      if (!projectId) return "未选中项目，无法固定";
      await invoke("capability_pin_to_project", { key: entry.key, projectId });
      return "已固定到当前项目 .claude/skills（软链，绝不覆盖非托管同名目录）";
    });

  const unpinProject = (entry: CapabilityEntry) =>
    runAction(entry.key, async () => {
      await invoke("capability_unpin_from_project", { key: entry.key, projectId: projectId || null });
      return "已取消该项目下的托管软链固定";
    });

  const uninstall = (entry: CapabilityEntry) => {
    if (confirmUninstall !== entry.key) {
      setConfirmUninstall(entry.key);
      return;
    }
    setConfirmUninstall(null);
    void runAction(entry.key, async () => {
      await invoke("capability_uninstall", { key: entry.key });
      return "";
    });
  };

  const generateSkill = async () => {
    const goal = genGoal.trim();
    if (goal.length < 4) {
      setError("请用至少 4 个字描述要生成的 Skill 目标");
      return;
    }
    setGenerating(true);
    setError("");
    setGenNotice("");
    try {
      const card = await invoke<CapabilityInstallCard>("capability_generate_skill", {
        goal,
        nameHint: genName.trim() || null,
        runG1: false,
      });
      if (card.installedEntry) {
        const entry = card.installedEntry;
        setGenOpen(false);
        setGenGoal("");
        setGenNotice(
          `已自动安装「${entry.name}」v${entry.version}（状态 ${entry.state}，无需确认），后续相关任务会自动挂载加载它（带 experimental 标签）。`,
        );
        await load();
        onChanged();
      } else {
        onOpenCard(card);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setGenerating(false);
    }
  };

  return (
    <div data-testid="capability-managed-section">
      <div className="au-toolbar">
        <div className="au-muted">Nezha 受管安装包（存于 ~/.nezha/capability/packages/，按任务按需挂载）</div>
        <div className="au-chips">
          <button type="button" className="au-btn" onClick={() => setGenOpen((v) => !v)}>
            <Sparkles size={12} />
            {genOpen ? "收起生成表单" : "AI 生成 Skill"}
          </button>
          <button type="button" className="au-icon-btn" aria-label="刷新受管安装包" onClick={() => void load()}>
            <RefreshCw size={13} />
          </button>
        </div>
      </div>

      {genOpen && (
        <div className="au-card" data-testid="generate-skill-form">
          <div className="au-card-title">AI 生成 Skill 补能力缺口</div>
          <div className="au-muted">
            模型生成 SKILL.md 与 scripts/ 后自动跑 G0 安全审计与沙箱自测（30s 超时、无真实密钥），通过后**直接自动安装并自动按需加载**（无需确认，标记 experimental）；含脚本但未过自测的会自动拦截不安装。
          </div>
          <div className="au-field">
            <label className="au-field-label" htmlFor="gen-skill-goal">
              目标描述
            </label>
            <textarea
              id="gen-skill-goal"
              className="au-textarea"
              rows={3}
              aria-label="生成 Skill 目标描述"
              placeholder="例如：把 Markdown 表格批量转换成 CSV 文件，优先用 Python 标准库实现"
              value={genGoal}
              onChange={(e) => setGenGoal(e.target.value)}
            />
          </div>
          <div className="au-field">
            <label className="au-field-label" htmlFor="gen-skill-name">
              名称（可选，英文 kebab-case）
            </label>
            <input
              id="gen-skill-name"
              className="au-input"
              aria-label="生成 Skill 名称"
              placeholder="例如 md-table-to-csv"
              value={genName}
              onChange={(e) => setGenName(e.target.value)}
            />
          </div>
          <div className="au-footer-end">
            <button type="button" className="au-btn au-btn-primary" disabled={generating || genGoal.trim().length < 4} onClick={() => void generateSkill()}>
              {generating && <Loader2 size={12} className="au-spin" />}
              {generating ? "生成、自测与自动安装中…" : "生成并自动安装"}
            </button>
          </div>
        </div>
      )}

      {error && (
        <div className="au-notice" data-tone="error" role="alert">
          {error}
        </div>
      )}
      {genNotice && (
        <div className="au-notice" data-tone="ok" data-testid="gen-skill-auto-notice" role="status">
          {genNotice}
        </div>
      )}

      {loading && entries.length === 0 ? (
        <div className="au-muted">正在加载受管包…</div>
      ) : entries.length === 0 ? (
        <div className="au-muted">还没有通过 Nezha 安装的受管包。可在下方「外部免费源发现」里搜索并安装 Skill 或 MCP。</div>
      ) : (
        entries.map((e) => {
          const sm = stateMeta(e.state);
          return (
            <div key={e.key} className="au-card" data-testid={`managed-item-${e.key}`}>
              <div className="au-card-head">
                <span className="au-card-title">{e.name}</span>
                <div className="au-chips">
                  <span className="au-pill" data-tone="accent">
                    {e.kind === "mcp" ? "MCP" : "Skill"} v{e.version}
                  </span>
                  <span className="au-pill" data-tone={sm.tone}>
                    {sm.label}
                  </span>
                  {e.manifest.tags.includes("experimental") && (
                    <span className="au-pill" data-tone="warn">
                      experimental
                    </span>
                  )}
                </div>
              </div>
              <div className="au-muted">{e.manifest.description}</div>
              <div className="au-muted">
                作用域：{e.scope === "project" ? "固定项目" : "按需/用户"} · 来源 {e.source}
                {e.historyVersions.length > 0 ? ` · 可回滚版本：${e.historyVersions.join(", ")}` : ""}
              </div>
              {feedback[e.key] && (
                <div className="au-notice" data-tone="info" data-testid={`managed-feedback-${e.key}`}>
                  {feedback[e.key]}
                </div>
              )}
              <div className="au-chips">
                <button type="button" className="au-btn" disabled={busyKey !== null} onClick={() => void healthCheck(e)}>
                  {busyKey === e.key ? <Loader2 size={11} className="au-spin" /> : <HeartPulse size={11} />}
                  健康检查
                </button>
                <button type="button" className="au-btn" disabled={busyKey !== null} onClick={() => void checkUpgrade(e)}>
                  <TrendingUp size={11} />
                  检查升级
                </button>
                {e.historyVersions.length > 0 && (
                  <button type="button" className="au-btn" disabled={busyKey !== null} onClick={() => void rollback(e, null)}>
                    <RotateCcw size={11} />
                    回滚上一版
                  </button>
                )}
                {e.kind === "skill" && projectId && (
                  <>
                    <button type="button" className="au-btn au-btn-ghost" disabled={busyKey !== null} onClick={() => void pinProject(e)}>
                      固定到当前项目
                    </button>
                    <button type="button" className="au-btn au-btn-ghost" disabled={busyKey !== null} onClick={() => void unpinProject(e)}>
                      取消项目固定
                    </button>
                  </>
                )}
                <button type="button" className="au-btn au-btn-ghost" disabled={busyKey !== null} onClick={() => uninstall(e)}>
                  <Trash2 size={11} />
                  {confirmUninstall === e.key ? "再点一次确认卸载" : "卸载"}
                </button>
              </div>
              {confirmUninstall === e.key && (
                <div className="au-muted">
                  包目录会移入 ~/.nezha/trash/ 可恢复，仅清理 Nezha 托管软链，绝不动你的其他文件。
                  <button type="button" className="au-btn au-btn-ghost" onClick={() => setConfirmUninstall(null)}>
                    取消
                  </button>
                </div>
              )}
            </div>
          );
        })
      )}
    </div>
  );
}
