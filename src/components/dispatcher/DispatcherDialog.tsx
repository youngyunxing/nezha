import { useEffect, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { invoke } from "@tauri-apps/api/core";
import { AlertCircle, CheckCircle2, Clock, Loader2, Send, Sparkles, X } from "lucide-react";
import type { Project, RecentDispatch, Task } from "../../types";
import { DEFAULT_SEND_SHORTCUT, normalizeSendShortcut, shouldSubmitPromptKey, type SendShortcut } from "../../shortcuts";
import type { useDispatcher } from "../../hooks/useDispatcher";
import { actionLabelZh, describeRecentStatus } from "../../utils/dispatchExec";
import { DispatcherCandidates } from "./DispatcherCandidates";
import { stripCollabFlags } from "../../utils/collabLogic";

type DispatcherApi = ReturnType<typeof useDispatcher>;

function formatRelativeTime(ts: number): string {
  const diff = Math.max(0, Date.now() - ts);
  if (diff < 60_000) return "刚刚";
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`;
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`;
  return `${Math.floor(diff / 86_400_000)} 天前`;
}

function RecentRows({ items, onJumpTask }: { items: RecentDispatch[]; onJumpTask: (pid: string, tid: string) => void }) {
  if (items.length === 0) {
    return <div className="dp-subtitle">还没有派发记录。说一句需求试试，支持 /new、@项目名、#会话词、/fast、/deep。</div>;
  }
  return (
    <div className="dp-section">
      <div className="dp-section-head">
        <span>最近派发</span>
        <span>{items.length} 条</span>
      </div>
      {items.slice(0, 6).map((r) => {
        const st = describeRecentStatus(r.status);
        return (
          <div key={r.requestId} className="dp-recent-row">
            <div className="dp-row-main">
              <div className="dp-row-title">{r.promptExcerpt || "（空摘要）"}</div>
              <div className="dp-row-sub">
                {actionLabelZh(r.action)} · {formatRelativeTime(r.ts)}
                {r.reason ? ` · ${r.reason}` : ""}
              </div>
            </div>
            <span className="dp-pill" data-tone={st.tone === "fail" ? "danger" : st.tone}>
              {st.label}
            </span>
            {r.targetTaskId && r.targetProjectId && (
              <button
                type="button"
                className="dp-ghost-btn"
                onClick={() => onJumpTask(r.targetProjectId!, r.targetTaskId!)}
              >
                查看
              </button>
            )}
          </div>
        );
      })}
    </div>
  );
}

export function DispatcherDialog({
  dispatcher,
  tasks,
  projects,
  onOpenCollab,
}: {
  dispatcher: DispatcherApi;
  tasks: Task[];
  projects: Project[];
  /** Step 13：传入时显示「多模型协同」入口并拦截 /collab、--workflow 打开预算确认卡 */
  onOpenCollab?: (draftPrompt: string) => void;
}) {
  const {
    open,
    setOpen,
    draft,
    setDraft,
    snapshot,
    recent,
    autoJump,
    toggleAutoJump,
    submit,
    confirm,
    feedback,
    cancelQueued,
    jumpToTaskOnly,
  } = dispatcher;
  const [sendShortcut, setSendShortcut] = useState<SendShortcut>(DEFAULT_SEND_SHORTCUT);

  useEffect(() => {
    let mounted = true;
    invoke<{ send_shortcut?: unknown }>("load_app_settings")
      .then((s) => {
        if (mounted && s) setSendShortcut(normalizeSendShortcut(s.send_shortcut));
      })
      .catch(() => {});
    return () => {
      mounted = false;
    };
  }, []);

  // 自动跳成功：收起总台弹窗，把主舞台和 5 秒「返回」条留给用户。
  useEffect(() => {
    if (snapshot.banner?.kind === "jumped" && open) {
      setOpen(false);
    }
  }, [snapshot.banner, open, setOpen]);

  const busy = snapshot.phase === "routing" || snapshot.phase === "executing";
  const showConfirmPanel = snapshot.phase === "confirm";

  const sendLabel = sendShortcut === "enter" ? "Enter 发送" : "⌘Enter 发送";

  const handleSend = () => {
    if (onOpenCollab && stripCollabFlags(draft).hasFlag) {
      onOpenCollab(draft);
      return;
    }
    void submit();
  };

  return (
    <Dialog.Root open={open} onOpenChange={setOpen}>
      <Dialog.Portal>
        <Dialog.Overlay className="dp-overlay" />
        <Dialog.Content className="dp-content" aria-describedby={undefined}>
          <div className="dp-header">
            <div className="dp-header-left">
              <div className="dp-title-row">
                <span className="dp-title-icon">
                  <Sparkles size={16} />
                </span>
                <Dialog.Title asChild>
                  <span>统一入口</span>
                </Dialog.Title>
              </div>
              <Dialog.Description asChild>
                <span className="dp-subtitle">
                  所有需求在这里说，自动转给对应会话；没有合适的就唤醒旧会话或新建
                </span>
              </Dialog.Description>
            </div>
            <div className="dp-header-right">
              <label className="dp-switch-label">
                <span>自动跳转</span>
                <button
                  type="button"
                  role="switch"
                  aria-checked={autoJump}
                  aria-label="自动跳转"
                  className="dp-switch"
                  data-checked={autoJump ? "true" : "false"}
                  onClick={() => void toggleAutoJump(!autoJump)}
                />
              </label>
              <button
                type="button"
                className="dp-icon-btn"
                aria-label="关闭统一入口"
                onClick={() => setOpen(false)}
              >
                <X size={16} />
              </button>
            </div>
          </div>

          <div className="dp-body">
            <div className="dp-input-wrap">
              <textarea
                className="dp-textarea"
                aria-label="统一入口需求输入"
                placeholder={"直接说你要做什么……\n小技巧：/new 强制新建 · @项目名 指定项目 · #关键词 指定会话 · /fast 用快速模型 · /deep 用高级模型"}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing) return;
                  if (shouldSubmitPromptKey(e, sendShortcut)) {
                    e.preventDefault();
                    handleSend();
                  }
                }}
                disabled={snapshot.phase === "routing"}
              />
              <div className="dp-input-footer">
                <div className="dp-token-hints">
                  {["/new", "@项目", "#会话", "/fast", "/deep", "--workflow"].map((tok) => (
                    <span key={tok} className="dp-token-chip">
                      {tok}
                    </span>
                  ))}
                  {onOpenCollab && (
                    <button
                      type="button"
                      className="dp-token-chip dp-collab-chip"
                      data-testid="open-collab-chip"
                      onClick={() => onOpenCollab(draft)}
                    >
                      多模型协同
                    </button>
                  )}
                </div>
                <div className="dp-send-group">
                  <span>{sendLabel}</span>
                  <button
                    type="button"
                    className="dp-primary-btn"
                    disabled={!draft.trim() || snapshot.phase === "routing"}
                    onClick={handleSend}
                  >
                    {snapshot.phase === "routing" ? (
                      <Loader2 size={13} className="dp-spin" />
                    ) : (
                      <Send size={13} />
                    )}
                    {snapshot.phase === "routing" ? "判断中…" : "发送"}
                  </button>
                </div>
              </div>
            </div>

            {snapshot.phase === "routing" && (
              <div className="dp-status-card" data-tone="info" data-testid="dispatcher-routing-indicator">
                <Loader2 size={15} className="dp-spin dp-status-icon" />
                <span>正在匹配相关会话（活跃 → 休眠 → 新建），请稍候…</span>
              </div>
            )}

            {(snapshot.phase === "error" || snapshot.lastMessage) &&
              snapshot.phase !== "confirm" &&
              !showConfirmPanel && (
                <div
                  className="dp-status-card"
                  data-tone={snapshot.lastTone === "info" ? "success" : snapshot.lastTone}
                  data-testid="dispatcher-last-message"
                >
                  {snapshot.lastTone === "error" ? (
                    <AlertCircle size={15} className="dp-status-icon" />
                  ) : (
                    <CheckCircle2 size={15} className="dp-status-icon" />
                  )}
                  <span>{snapshot.lastMessage}</span>
                </div>
              )}

            {showConfirmPanel && (
              <DispatcherCandidates
                decision={snapshot.decision}
                lastMessage={snapshot.phase === "confirm" ? snapshot.lastMessage : ""}
                lastTone={snapshot.lastTone}
                tasks={tasks}
                projects={projects}
                busy={busy}
                onConfirm={(opts) => void confirm(opts)}
                onJumpOnly={jumpToTaskOnly}
                onFeedback={(c) => void feedback(c)}
              />
            )}

            {snapshot.queue.length > 0 && (
              <div className="dp-section" data-testid="dispatcher-queue-list">
                <div className="dp-section-head">
                  <span>排队中的需求（会话空闲后按顺序自动发送）</span>
                  <span>{snapshot.queue.length} 条</span>
                </div>
                {snapshot.queueNote && (
                  <div className="dp-status-card" data-tone="warning">
                    <Clock size={14} className="dp-status-icon" />
                    <span>{snapshot.queueNote}</span>
                  </div>
                )}
                {snapshot.queue.map((q, idx) => {
                  const t = tasks.find((x) => x.id === q.taskId);
                  return (
                    <div key={q.id} className="dp-queue-row">
                      <span className="dp-pill" data-tone="warn">
                        第 {idx + 1} 位
                      </span>
                      <div className="dp-row-main">
                        <div className="dp-row-title">{q.prompt}</div>
                        <div className="dp-row-sub">
                          {q.label}
                          {t?.status === "input_required" ? " · 目标待确认权限，暂停发送" : ""}
                        </div>
                      </div>
                      <button
                        type="button"
                        className="dp-ghost-btn"
                        aria-label="取消排队"
                        onClick={() => cancelQueued(q.id)}
                      >
                        取消
                      </button>
                    </div>
                  );
                })}
              </div>
            )}

            {!showConfirmPanel && (
              <RecentRows
                items={recent}
                onJumpTask={(pid, tid) => {
                  setOpen(false);
                  jumpToTaskOnly(pid, tid);
                }}
              />
            )}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
