import { ArrowRight, ExternalLink, GitFork, Pencil, Plus, XCircle } from "lucide-react";
import type { Project, RouteDecision, Task } from "../../types";
import { actionLabelZh, describeBlockReason } from "../../utils/dispatchExec";
import { modelShortLabel } from "../../utils/modelSelection";

function statusLabelZh(status: string): string {
  switch (status) {
    case "idle": return "空闲待命";
    case "running": return "运行中";
    case "pending": return "启动中";
    case "awaiting_review": return "有新回复";
    case "input_required": return "等你确认";
    case "interrupted": return "已中断";
    case "done": return "已完成";
    case "failed": return "失败";
    default: return status || "未知";
  }
}

function statusTone(status: string): string {
  if (status === "input_required") return "warn";
  if (status === "done" || status === "failed") return "muted";
  return "accent";
}

export interface ConfirmActionInput {
  mode: "target" | "new" | "fork";
  targetTaskId?: string;
  targetProjectId?: string;
}

export function DispatcherCandidates({
  decision,
  lastMessage,
  lastTone,
  tasks,
  projects,
  busy,
  onConfirm,
  onJumpOnly,
  onFeedback,
}: {
  decision: RouteDecision | null;
  lastMessage: string;
  lastTone: "info" | "success" | "warning" | "error";
  tasks: Task[];
  projects: Project[];
  busy: boolean;
  onConfirm: (opts: ConfirmActionInput) => void;
  onJumpOnly: (projectId: string, taskId: string) => void;
  onFeedback: (correction: "reassign" | "new_session" | "edit_prompt" | "revert_jump") => void;
}) {
  const projectName = (pid?: string | null) =>
    projects.find((p) => p.id === pid)?.name ?? "未指定项目";

  const sessionCandidates = (decision?.candidates ?? []).filter((c) => Boolean(c.taskId));
  const projectCandidates = (decision?.candidates ?? []).filter((c) => !c.taskId && Boolean(c.projectId));

  const directTask = decision?.taskId ? tasks.find((t) => t.id === decision.taskId) : undefined;
  const showDirectPrimary =
    Boolean(decision) &&
    decision?.action !== "clarify" &&
    decision?.blockReason !== "target_input_required" &&
    decision?.blockReason !== "process_alive" &&
    decision?.blockReason !== "untrusted_dir" &&
    (decision?.action === "create_new" ? Boolean(decision?.projectId) : Boolean(decision?.taskId));

  const targetDisplayTitle = (taskId?: string | null, fallback?: string) => {
    const t = taskId ? tasks.find((x) => x.id === taskId) : undefined;
    if (!t) return fallback || "未知会话";
    return t.name || t.prompt.slice(0, 36) || "未命名会话";
  };

  return (
    <div className="dp-section" data-testid="dispatcher-confirm-panel">
      {(decision || lastMessage) && (
        <div className="dp-status-card" data-tone={lastTone === "info" ? "warning" : lastTone}>
          <div>
            {lastMessage ||
              describeBlockReason(
                decision?.blockReason ?? (decision?.action === "clarify" ? "low_confidence" : undefined),
              )}
            {decision && (
              <div className="dp-cand-meta" data-testid="dispatcher-decision-meta">
                <span className="dp-pill">{actionLabelZh(decision.action)}</span>
                <span>把握 {Math.round(decision.confidence * 100)}%</span>
                {decision.modelTier && (
                  <span className="dp-pill">
                    {decision.modelTier === "deep" ? "高级 / 复杂档" : "基础 / 快速档"}
                  </span>
                )}
                {decision.modelId && (
                  <span className="dp-pill accent" data-tone="accent">
                    {modelShortLabel(decision.modelId)}
                  </span>
                )}
                {decision.reason && <span>· {decision.reason}</span>}
              </div>
            )}
          </div>
        </div>
      )}

      {decision && showDirectPrimary && (
        <div className="dp-cand-card">
          <div className="dp-cand-top">
            <div className="dp-cand-title">
              {decision.action === "create_new"
                ? `在「${projectName(decision.projectId)}」新建会话`
                : `确认交给「${targetDisplayTitle(decision.taskId)}」`}
            </div>
            {decision.action !== "create_new" && directTask && (
              <span className="dp-pill" data-tone={statusTone(directTask.status)}>
                {statusLabelZh(directTask.status)}
              </span>
            )}
          </div>
          <div className="dp-cand-actions">
            <button
              type="button"
              className="dp-primary-btn"
              disabled={busy}
              onClick={() =>
                decision.action === "create_new"
                  ? onConfirm({ mode: "new", targetProjectId: decision.projectId })
                  : onConfirm({ mode: "target", targetTaskId: decision.taskId })
              }
            >
              {decision.action === "create_new" ? <Plus size={13} /> : <ArrowRight size={13} />}
              {decision.action === "create_new" ? "确认新建" : "确认转入"}
            </button>
            {decision.taskId && decision.projectId && (
              <button
                type="button"
                className="dp-ghost-btn"
                onClick={() => onJumpOnly(decision.projectId!, decision.taskId!)}
              >
                <ExternalLink size={12} />
                只打开看看
              </button>
            )}
          </div>
        </div>
      )}

      {sessionCandidates.length > 0 && (
        <>
          <div className="dp-section-head">
            <span>其他候选会话</span>
            <span>{sessionCandidates.length} 个</span>
          </div>
          <div className="dp-cand-list">
            {sessionCandidates.map((c) => {
              const tid = c.taskId!;
              const t = tasks.find((x) => x.id === tid);
              const status = t?.status ?? "unknown";
              return (
                <div key={tid} className="dp-cand-card" data-testid={`dispatcher-candidate-${tid}`}>
                  <div className="dp-cand-top">
                    <div className="dp-cand-title">{targetDisplayTitle(tid, c.reason)}</div>
                    <span className="dp-pill" data-tone={statusTone(status)}>
                      {t ? statusLabelZh(status) : "状态未知"}
                    </span>
                  </div>
                  <div className="dp-cand-meta">
                    <span>{projectName(t?.projectId ?? c.projectId)}</span>
                    {c.reason && <span>· {c.reason}</span>}
                  </div>
                  <div className="dp-cand-actions">
                    <button
                      type="button"
                      className="dp-secondary-btn"
                      disabled={busy}
                      onClick={() => onConfirm({ mode: "target", targetTaskId: tid })}
                    >
                      <ArrowRight size={12} />
                      转入此会话
                    </button>
                    {status === "input_required" && (t?.projectId || c.projectId) && (
                      <button
                        type="button"
                        className="dp-ghost-btn"
                        onClick={() => onJumpOnly(t?.projectId ?? c.projectId!, tid)}
                      >
                        <ExternalLink size={12} />
                        只跳转去处理权限
                      </button>
                    )}
                    {t?.claudeSessionId && (
                      <button
                        type="button"
                        className="dp-ghost-btn"
                        disabled={busy}
                        title="基于此会话分叉一个新分支会话"
                        onClick={() => onConfirm({ mode: "fork", targetTaskId: tid })}
                      >
                        <GitFork size={12} />
                        分叉
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        </>
      )}

      {(projectCandidates.length > 0 || decision?.blockReason === "project_unresolved") && (
        <div className="dp-section">
          <div className="dp-section-head">选择新建所在的项目</div>
          <div className="dp-cand-list">
            {(projectCandidates.length > 0
              ? projectCandidates.map((c) => c.projectId!)
              : projects.map((p) => p.id)
            ).map((pid) => (
              <div key={pid} className="dp-queue-row">
                <div className="dp-row-main">
                  <div className="dp-row-title">{projectName(pid)}</div>
                </div>
                <button
                  type="button"
                  className="dp-secondary-btn"
                  disabled={busy}
                  onClick={() => onConfirm({ mode: "new", targetProjectId: pid })}
                >
                  <Plus size={12} />
                  在此新建
                </button>
              </div>
            ))}
          </div>
        </div>
      )}

      <div className="dp-footer-bar">
        <div className="dp-footer-group">
          {decision?.projectId && decision.action !== "create_new" && (
            <button
              type="button"
              className="dp-ghost-btn"
              disabled={busy}
              onClick={() => onConfirm({ mode: "new", targetProjectId: decision.projectId })}
            >
              <Plus size={12} />
              改为新建会话
            </button>
          )}
          {decision && !decision.projectId && decision.action !== "create_new" && projects.length > 0 && (
            <button
              type="button"
              className="dp-ghost-btn"
              disabled={busy}
              onClick={() => onConfirm({ mode: "new", targetProjectId: projects[0].id })}
            >
              <Plus size={12} />
              在「{projects[0].name}」新建
            </button>
          )}
        </div>
        <div className="dp-footer-group">
          <button
            type="button"
            className="dp-ghost-btn"
            onClick={() => onFeedback("edit_prompt")}
          >
            <Pencil size={12} />
            修改输入
          </button>
          {decision && (
            <button
              type="button"
              className="dp-ghost-btn"
              onClick={() => onFeedback("reassign")}
            >
              <XCircle size={12} />
              不是这个
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
