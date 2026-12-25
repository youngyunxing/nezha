import { useState } from "react";
import { ExternalLink, Loader2, PauseCircle, X } from "lucide-react";
import type { CollabRunRecord, Task } from "../../types";
import { isCollabActiveStage, collabStageLabel } from "../../utils/collabLogic";

const STATUS_ZH: Record<string, string> = {
  running: "运行中",
  pending: "启动中",
  idle: "空闲",
  awaiting_review: "待查看",
  input_required: "待输入",
  done: "已完成",
  failed: "失败",
  interrupted: "中断",
};

export function CollabStatusBanner({
  run,
  visible,
  tasks,
  onClose,
  onJumpTask,
  onCancel,
  onResume,
  onFinishNow,
}: {
  run: CollabRunRecord | null;
  visible: boolean;
  tasks: Task[];
  onClose: () => void;
  onJumpTask: (projectId: string, taskId: string) => void;
  onCancel: (runId: string) => void;
  onResume: (runId: string, opts?: { skipPlanner?: boolean }) => void;
  onFinishNow: (runId: string) => void;
}) {
  const [showPlan, setShowPlan] = useState(false);
  const [showReview, setShowReview] = useState(true);

  if (!visible || !run) return null;

  const active = isCollabActiveStage(run.stage);
  const paused = run.stage === "paused_budget";
  const failed = run.stage === "failed";
  const lastReview = run.reviews[run.reviews.length - 1] ?? null;

  const linkedIds: string[] = [];
  for (const id of [run.executorTaskId, ...run.workerTaskIds]) {
    if (id && !linkedIds.includes(id)) linkedIds.push(id);
  }
  const linkedTasks = linkedIds.map((id) => tasks.find((t) => t.id === id)).filter((t): t is Task => Boolean(t));

  const canSkipPlanner = paused && run.pausedFromStage === "planning" && !run.plan;
  const resumeLabel = paused && (run.budgetPauseReason?.includes("预算") || run.budgetPauseReason?.includes("Token"))
    ? "追加预算并继续"
    : failed
      ? "尝试从断点继续"
      : "继续协同";

  return (
    <div className="cl-banner" data-testid="collab-status-banner" data-stage={run.stage}>
      <div className="cl-banner-head">
        <div className="cl-banner-title">
          <span className="au-pill" data-tone={run.stage === "done" ? "ok" : run.stage === "failed" ? "danger" : active || paused ? "accent" : "warn"}>
            {active ? <Loader2 size={11} className="au-spin" /> : paused ? <PauseCircle size={11} /> : null}
            {collabStageLabel(run)}
          </span>
        </div>
        <button type="button" className="au-icon-btn" aria-label="收起协同卡片（不取消任务）" onClick={onClose}>
          <X size={13} />
        </button>
      </div>

      <div className="cl-banner-objective" title={run.objective}>
        {run.objective.slice(0, 72)}
      </div>
      <div className="au-muted" data-testid="collab-status-note">
        {run.error ? `错误：${run.error}` : run.budgetPauseReason ? run.budgetPauseReason : run.statusNote}
      </div>

      <div className="au-muted">
        预算：token {run.usedTotalTokens.toLocaleString()} / {run.limits.maxTotalTokens.toLocaleString()} · 最多修复 {run.limits.maxFixRounds} 轮（已修{" "}
        {run.fixRoundsCompleted}）· 限时 {run.limits.maxDurationMinutes} 分钟
      </div>

      {linkedTasks.length > 0 && (
        <div className="cl-task-group" data-testid="collab-linked-tasks">
          {linkedTasks.map((t, idx) => (
            <button
              key={t.id}
              type="button"
              className="au-chip"
              title={`打开任务会话：${t.prompt.slice(0, 80)}`}
              onClick={() => onJumpTask(run.projectId, t.id)}
            >
              {run.parallelWorkers ? `子任务 ${idx + 1}` : run.fixRoundsCompleted > 0 && t.id === run.executorTaskId ? "执行器" : "执行器"}
              ：{t.name || t.prompt.slice(0, 10)}（{STATUS_ZH[t.status] ?? t.status}）
              <ExternalLink size={10} />
            </button>
          ))}
        </div>
      )}
      {run.parallelWorkers && linkedTasks.length > 0 && (
        <div className="au-muted">各 worktree 分支已就绪，检查 diff 与审查报告后请到对应任务页手动合并（不会自动 merge）。</div>
      )}

      {run.plan && (
        <div className="au-details">
          <button type="button" className="au-btn au-btn-ghost" onClick={() => setShowPlan((v) => !v)}>
            {showPlan ? "收起" : "展开"} Planner 计划（{run.plan.steps.length} 步）
          </button>
          {showPlan && (
            <div className="au-details-body" data-testid="collab-plan-detail">
              <div className="au-muted">目标：{run.plan.goal}</div>
              {run.plan.steps.map((s, i) => (
                <div key={`${i}-${s.title}`} className="au-muted">
                  {i + 1}. {s.title}
                  {s.filesHint ? `（${s.filesHint}）` : ""}
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {lastReview && (
        <div className="au-details">
          <button type="button" className="au-btn au-btn-ghost" onClick={() => setShowReview((v) => !v)}>
            {showReview ? "收起" : "展开"} 最近审查：{lastReview.effectivePass ? "通过" : "需修改"}（{lastReview.findings.length} 条）
          </button>
          {showReview && (
            <div className="au-details-body" data-testid="collab-review-detail">
              <div className="au-muted">
                {lastReview.modelLabel ? `模型 ${lastReview.modelLabel}` : "Reviewer"}
                {lastReview.crossModelApplied === false
                  ? " · 注意：与 Executor 同模型（模型池无其他可用模型）"
                  : lastReview.crossModelApplied === true
                    ? " · 交叉模型"
                    : ""}
              </div>
              {lastReview.summary && <div className="au-muted">{lastReview.summary}</div>}
              {lastReview.findings.slice(0, 6).map((f, i) => (
                <div key={`${i}-${f.issue.slice(0, 10)}`} className="au-card">
                  <span className="au-pill" data-tone={f.severity === "high" ? "danger" : f.severity === "medium" ? "warn" : "accent"}>
                    {f.severity}
                  </span>{" "}
                  {f.file ? `${f.file}：` : ""}
                  {f.issue}
                </div>
              ))}
              {lastReview.verifyOutput && (
                <details className="au-details">
                  <summary>验证命令输出</summary>
                  <pre className="au-pre">{lastReview.verifyOutput.slice(0, 4000)}</pre>
                </details>
              )}
            </div>
          )}
        </div>
      )}

      <div className="au-chips" data-testid="collab-banner-actions">
        {paused && (
          <button type="button" className="au-btn au-btn-primary" onClick={() => onResume(run.runId)}>
            {resumeLabel}
          </button>
        )}
        {failed && (
          <button type="button" className="au-btn au-btn-primary" onClick={() => onResume(run.runId)}>
            {resumeLabel}
          </button>
        )}
        {canSkipPlanner && (
          <button type="button" className="au-btn" onClick={() => onResume(run.runId, { skipPlanner: true })}>
            跳过 Planner 直接执行
          </button>
        )}
        {(paused || active) && (
          <button type="button" className="au-btn" onClick={() => onFinishNow(run.runId)}>
            保留现场结束编排
          </button>
        )}
        {(paused || active) && (
          <button type="button" className="au-btn au-btn-ghost" onClick={() => onCancel(run.runId)}>
            取消协同
          </button>
        )}
      </div>
    </div>
  );
}
