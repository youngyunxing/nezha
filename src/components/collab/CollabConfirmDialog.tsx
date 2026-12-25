import { useEffect, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { invoke } from "@tauri-apps/api/core";
import { GitBranch, Loader2, X } from "lucide-react";
import type { CollabConfigView, CollabRunRecord, Project } from "../../types";
import type { CollabStartConfig } from "../../utils/collabRunner";
import {
  collabStageLabel,
  matchProjectMention,
  sanitizeRunLimitsJs,
  stripCollabFlags,
} from "../../utils/collabLogic";

interface DifficultyEval {
  difficulty?: number | null;
  modelId?: string | null;
  tier?: string;
  reason?: string;
}

export function CollabConfirmDialog({
  open,
  prefillPrompt,
  projectIdHint,
  activeProjectId,
  projects,
  runs,
  onClose,
  onStart,
  onShowRun,
}: {
  open: boolean;
  prefillPrompt: string;
  projectIdHint?: string | null;
  activeProjectId: string | null;
  projects: Project[];
  runs: CollabRunRecord[];
  onClose: () => void;
  onStart: (cfg: CollabStartConfig) => void;
  onShowRun: (runId: string) => void;
}) {
  const [projectId, setProjectId] = useState("");
  const [prompt, setPrompt] = useState("");
  const [tierChoice, setTierChoice] = useState<"auto" | "deep" | "fast">("auto");
  const [difficulty, setDifficulty] = useState<number | null>(null);
  const [resolvedModelId, setResolvedModelId] = useState<string | null>(null);
  const [modelReason, setModelReason] = useState("");
  const [evaluating, setEvaluating] = useState(false);

  const [maxSubtasks, setMaxSubtasks] = useState("4");
  const [maxFixRounds, setMaxFixRounds] = useState("10");
  const [maxDurationMinutes, setMaxDurationMinutes] = useState("0");
  const [maxTotalTokens, setMaxTotalTokens] = useState("1500000");
  const [maxCostUsd, setMaxCostUsd] = useState("5");

  const [permissionMode, setPermissionMode] = useState("full_access");
  const [parallelWorkers, setParallelWorkers] = useState(false);
  const [allowVerify, setAllowVerify] = useState(false);
  const [verifyCommand, setVerifyCommand] = useState("");
  const [defaultsLoaded, setDefaultsLoaded] = useState(false);

  // 读取后端 ModelPolicy 上限默认值（一次）
  useEffect(() => {
    if (defaultsLoaded) return;
    invoke<CollabConfigView>("collab_get_config")
      .then((c) => {
        if (!c) return;
        setMaxSubtasks(String(c.maxSubtasks ?? 4));
        setMaxFixRounds(String(c.defaultMaxFixRounds ?? 1));
        setMaxDurationMinutes(String(c.defaultMaxDurationMinutes ?? 30));
        setMaxTotalTokens(String(c.defaultMaxTotalTokens ?? 1_500_000));
        setMaxCostUsd(String(c.defaultMaxEstimatedCostUsd ?? 5));
        setDefaultsLoaded(true);
      })
      .catch(() => setDefaultsLoaded(true));
  }, [defaultsLoaded]);

  // 仅在弹窗从关闭变打开时初始化草稿（避免输入时被父组件重渲染覆盖）
  useEffect(() => {
    if (!open) return;
    const cleaned = stripCollabFlags(prefillPrompt);
    setPrompt(cleaned.cleanPrompt);
    const mentioned = matchProjectMention(prefillPrompt, projects);
    setProjectId(mentioned?.id ?? projectIdHint ?? activeProjectId ?? projects[0]?.id ?? "");
    setTierChoice("auto");
    setParallelWorkers(false);
    setAllowVerify(false);
    setVerifyCommand("");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  // 评估难度与对应档模型（auto 按真实难度；手动选档按难度 4/2 拿该档模型 id）
  useEffect(() => {
    if (!open || !prompt.trim()) {
      setResolvedModelId(null);
      setModelReason("");
      return;
    }
    let alive = true;
    setEvaluating(true);
    const timer = window.setTimeout(() => {
      const diffInput = tierChoice === "deep" ? 4 : tierChoice === "fast" ? 2 : null;
      invoke<DifficultyEval>("models_evaluate_difficulty", { prompt: prompt.trim(), difficulty: diffInput })
        .then((res) => {
          if (!alive || !res) return;
          setDifficulty(res.difficulty ?? null);
          setResolvedModelId(res.modelId ?? null);
          setModelReason(res.reason ?? "");
          if ((res.difficulty ?? 0) < 5) setParallelWorkers(false);
        })
        .catch(() => {})
        .finally(() => {
          if (alive) setEvaluating(false);
        });
    }, 350);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [open, prompt, tierChoice]);

  const submit = () => {
    const objective = stripCollabFlags(prompt).cleanPrompt.trim();
    if (!objective || !projectId) return;
    const limits = sanitizeRunLimitsJs({
      maxSubtasks: Number(maxSubtasks),
      maxFixRounds: Number(maxFixRounds),
      maxDurationMinutes: Number(maxDurationMinutes),
      maxTotalTokens: Number(maxTotalTokens),
      maxEstimatedCostUsd: Number(maxCostUsd),
    });
    onStart({
      projectId,
      objective,
      originalPrompt: prompt,
      difficulty,
      limits,
      parallelWorkers: (difficulty ?? 0) >= 5 && parallelWorkers,
      verifyCommand: allowVerify && verifyCommand.trim() ? verifyCommand.trim() : null,
      allowVerify: allowVerify && verifyCommand.trim().length > 0,
      modelId: resolvedModelId,
      permissionMode,
    });
  };

  const selectedProject = projects.find((p) => p.id === projectId);

  return (
    <Dialog.Root open={open} onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="au-overlay" />
        <Dialog.Content className="au-dialog-content au-dialog-content-wide" aria-describedby={undefined}>
          <div className="au-card-head">
            <Dialog.Title asChild>
              <span className="au-card-title">多模型协同：预算与范围确认（Planner → Executor → 交叉 Reviewer）</span>
            </Dialog.Title>
            <button type="button" className="au-icon-btn" aria-label="关闭协同确认卡" onClick={onClose}>
              <X size={14} />
            </button>
          </div>

          <div className="au-muted">
            只有点「确认启动协同」后才会执行。Executor 会创建真实执行任务（左侧可见、可接管）；Planner/Reviewer 是无工具只读 headless 调用。
          </div>

          <div className="au-card">
            <div className="au-card-title">目标项目（协同任务在该项目下创建）</div>
            <div className="au-chips" data-testid="collab-project-chips">
              {projects.map((p) => (
                <button
                  key={p.id}
                  type="button"
                  className="au-chip"
                  aria-pressed={projectId === p.id}
                  onClick={() => setProjectId(p.id)}
                >
                  {p.name}
                </button>
              ))}
            </div>
            {selectedProject && <div className="au-muted">{selectedProject.path}</div>}
          </div>

          <div className="au-field">
            <label className="au-field-label" htmlFor="collab-objective">
              任务需求原文（已剥离 /collab 与 --workflow 标记）
            </label>
            <textarea
              id="collab-objective"
              className="au-textarea"
              rows={3}
              aria-label="协同需求原文"
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
            />
          </div>

          <div className="au-card" data-testid="collab-model-choice">
            <div className="au-card-title">Executor 模型档位 {evaluating && <Loader2 size={12} className="au-spin" />}</div>
            <div className="au-chips">
              {(
                [
                  ["auto", "自动（按难度）"],
                  ["deep", "高级 / 复杂（Kimi）"],
                  ["fast", "基础 / 快速（DeepSeek）"],
                ] as const
              ).map(([k, label]) => (
                <button key={k} type="button" className="au-chip" aria-pressed={tierChoice === k} onClick={() => setTierChoice(k)}>
                  {label}
                </button>
              ))}
            </div>
            <div className="au-muted">
              预估难度 {difficulty ?? "—"}/5{modelReason ? ` · ${modelReason}` : ""}
            </div>
          </div>

          <div className="au-card" data-testid="collab-budget-fields">
            <div className="au-card-title">自动执行（预算不限，自动一直做，不需要点「继续」）</div>
            <div className="au-set-row">
              <span className="au-set-name">最多自动修复轮次（默认 10，可自动修到 Review 通过）</span>
              <div className="au-chips">
                {["5", "10", "20", "50"].map((n) => (
                  <button key={n} type="button" className="au-chip" aria-pressed={maxFixRounds === n} onClick={() => setMaxFixRounds(n)}>
                    {n}
                  </button>
                ))}
              </div>
            </div>
            <div className="au-meta-row">
              <label className="au-muted">
                子任务上限
                <input className="au-input au-input-sm" aria-label="子任务数量上限" value={maxSubtasks} onChange={(e) => setMaxSubtasks(e.target.value)} />
              </label>
              <label className="au-muted">
                时间（分钟）
                <input
                  className="au-input au-input-sm"
                  aria-label="协同时间预算分钟"
                  value={maxDurationMinutes}
                  onChange={(e) => setMaxDurationMinutes(e.target.value)}
                />
              </label>
              <label className="au-muted">
                总 Token 上限
                <input
                  className="au-input au-input-sm"
                  aria-label="协同总 token 预算"
                  value={maxTotalTokens}
                  onChange={(e) => setMaxTotalTokens(e.target.value)}
                />
              </label>
              <label className="au-muted">
                估算成本上限 $
                <input
                  className="au-input au-input-sm"
                  aria-label="协同估算成本上限"
                  value={maxCostUsd}
                  onChange={(e) => setMaxCostUsd(e.target.value)}
                />
              </label>
            </div>
            <div className="au-muted">已按你的拍板取消 Token / 成本 / 时间预算暂停：下方旧额度输入仅作记录不再触发暂停；仅超时自动重试与「需本人确认」例外会停下，且例外会主动推送提醒你。</div>
          </div>

          <div className="au-card">
            <div className="au-card-title">权限与执行选项</div>
            <div className="au-chips">
              {[
                ["full_access", "完全授权（无需确认、删文件入废纸篓）"],
                ["auto_edit", "自动编辑（命令需审批）"],
              ].map(([val, label]) => (
                <button key={val} type="button" className="au-chip" aria-pressed={permissionMode === val} onClick={() => setPermissionMode(val)}>
                  {label}
                </button>
              ))}
            </div>

            <div className="au-set-row">
              <div className="au-set-info">
                <span className="au-set-name">
                  <GitBranch size={12} /> 并行 worktree 子任务（仅难度 5 可开）
                </span>
                <span className="au-set-desc">
                  开启后 Planner 拆出的 ≤4 个独立子任务各自在 worktree 真实任务执行，完成后统一 Reviewer；绝不自动 merge（合并由你在任务页确认）
                </span>
              </div>
              <button
                type="button"
                role="switch"
                aria-label="并行 worktree 子任务"
                aria-checked={parallelWorkers && (difficulty ?? 0) >= 5}
                aria-disabled={(difficulty ?? 0) < 5}
                className="au-switch"
                data-checked={parallelWorkers && (difficulty ?? 0) >= 5 ? "true" : "false"}
                onClick={() => {
                  if ((difficulty ?? 0) < 5) return;
                  setParallelWorkers((v) => !v);
                }}
              />
            </div>
            {(difficulty ?? 0) < 5 && <div className="au-muted">当前预估难度 {(difficulty ?? 0) < 5 ? difficulty ?? "待评估" : difficulty}/5，低于 5，并行 worktree 保持关闭。</div>}

            <label className="au-muted">
              <input type="checkbox" checked={allowVerify} onChange={(e) => setAllowVerify(e.target.checked)} /> 允许 Reviewer
              运行下方验证命令（直接 exec 不经 shell，60s 超时，工作目录在项目/worktree 内）
            </label>
            {allowVerify && (
              <input
                className="au-input"
                aria-label="Reviewer 验证命令"
                placeholder="例如：pnpm test 或 cargo test --lib"
                value={verifyCommand}
                onChange={(e) => setVerifyCommand(e.target.value)}
              />
            )}
          </div>

          <div className="au-footer-end">
            <button type="button" className="au-btn au-btn-ghost" onClick={onClose}>
              取消
            </button>
            <button
              type="button"
              className="au-btn au-btn-primary"
              disabled={!prompt.trim() || !projectId}
              data-testid="collab-confirm-start"
              onClick={submit}
            >
              确认预算并启动协同
            </button>
          </div>

          {runs.length > 0 && (
            <details className="au-details">
              <summary>进行中 / 历史协同记录（{runs.length}）</summary>
              <div className="au-details-body" data-testid="collab-history-list">
                {runs.slice(0, 8).map((r) => (
                  <div key={r.runId} className="au-list-row">
                    <div className="au-row-main">
                      <div className="au-row-title">{r.objective.slice(0, 40)}</div>
                      <div className="au-row-sub">{collabStageLabel(r)}</div>
                    </div>
                    <button
                      type="button"
                      className="au-btn"
                      onClick={() => {
                        onShowRun(r.runId);
                        onClose();
                      }}
                    >
                      查看
                    </button>
                  </div>
                ))}
              </div>
            </details>
          )}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
