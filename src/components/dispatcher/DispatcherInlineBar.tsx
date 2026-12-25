import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AlertCircle, CheckCircle2, Clock, Loader2, Send, Sparkles, X } from "lucide-react";
import type { Project, Task } from "../../types";
import { DEFAULT_SEND_SHORTCUT, normalizeSendShortcut, shouldSubmitPromptKey, type SendShortcut } from "../../shortcuts";
import type { useDispatcher } from "../../hooks/useDispatcher";
import { DispatcherCandidates } from "./DispatcherCandidates";

type DispatcherApi = ReturnType<typeof useDispatcher>;

/**
 * 会话列表底部的常驻统一入口：直接就是输入框（不弹模态窗），自动跳转恒开（无开关）。
 * 仅在需要确认候选 / 排队 / 路由中 / 错误提示时，在输入框上方弹出轻量浮卡。
 */
export function DispatcherInlineBar({
  dispatcher,
  projectId,
  active,
  tasks,
  projects,
}: {
  dispatcher: DispatcherApi;
  projectId: string;
  active: boolean;
  tasks: Task[];
  projects: Project[];
}) {
  const {
    draft,
    setDraft,
    snapshot,
    submit,
    confirm,
    feedback,
    cancelQueued,
    dismissConfirm,
    jumpToTaskOnly,
  } = dispatcher;
  const taRef = useRef<HTMLTextAreaElement | null>(null);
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

  useEffect(() => {
    const onFocusRequest = () => {
      if (!active) return;
      const el = taRef.current;
      if (el) {
        el.focus();
        const len = el.value.length;
        el.setSelectionRange(len, len);
      }
    };
    window.addEventListener("nezha:focus-dispatch-input", onFocusRequest);
    return () => window.removeEventListener("nezha:focus-dispatch-input", onFocusRequest);
  }, [active]);

  const busy = snapshot.phase === "routing" || snapshot.phase === "executing";
  const routing = snapshot.phase === "routing";
  const showConfirmPanel = snapshot.phase === "confirm";
  const showErrorCard = snapshot.phase === "error" && Boolean(snapshot.lastMessage);
  const showPopover =
    showConfirmPanel || snapshot.queue.length > 0 || routing || showErrorCard;

  const handleSend = () => {
    if (!draft.trim() || routing) return;
    void submit();
  };

  return (
    <div
      className="dp-inline-dock"
      data-testid="dispatcher-inline-dock"
      data-project-id={projectId}
      data-active={active ? "true" : "false"}
    >
      {showPopover && (
        <div className="dp-inline-popover" role="region" aria-label="统一入口派发状态">
          <div className="dp-inline-popover-head">
            <span className="dp-inline-popover-title">
              {showConfirmPanel ? "确认派往哪个会话" : routing ? "正在分流需求" : "排队与状态"}
            </span>
            {showConfirmPanel && (
              <button type="button" className="dp-icon-btn" aria-label="收起确认卡片" onClick={dismissConfirm}>
                <X size={13} />
              </button>
            )}
          </div>

          {routing && (
            <div className="dp-status-card" data-tone="info" data-testid="dispatcher-routing-indicator">
              <Loader2 size={14} className="dp-spin dp-status-icon" />
              <span>正在匹配相关会话…</span>
            </div>
          )}

          {showErrorCard && (
            <div className="dp-status-card" data-tone="error" data-testid="dispatcher-last-message">
              <AlertCircle size={14} className="dp-status-icon" />
              <span>{snapshot.lastMessage}</span>
            </div>
          )}

          {showConfirmPanel && (
            <DispatcherCandidates
              decision={snapshot.decision}
              lastMessage={snapshot.lastMessage}
              lastTone={snapshot.lastTone}
              tasks={tasks}
              projects={projects}
              busy={busy}
              onConfirm={(opts) => void confirm(opts)}
              onJumpOnly={(pid, tid) => {
                jumpToTaskOnly(pid, tid);
                dismissConfirm();
              }}
              onFeedback={(c) => void feedback(c)}
            />
          )}

          {snapshot.queue.length > 0 && (
            <div className="dp-section" data-testid="dispatcher-queue-list">
              <div className="dp-section-head">
                <span>排队中（会话空闲自动发）</span>
                <span>{snapshot.queue.length} 条</span>
              </div>
              {snapshot.queueNote && (
                <div className="dp-status-card" data-tone="warning">
                  <Clock size={13} className="dp-status-icon" />
                  <span>{snapshot.queueNote}</span>
                </div>
              )}
              {snapshot.queue.map((q, idx) => (
                <div key={q.id} className="dp-queue-row">
                  <span className="dp-pill" data-tone="warn">
                    {idx + 1}
                  </span>
                  <div className="dp-row-main">
                    <div className="dp-row-title">{q.prompt}</div>
                    <div className="dp-row-sub">{q.label}</div>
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
              ))}
            </div>
          )}
        </div>
      )}

      <div className="dp-inline-card">
        <div className="dp-inline-topline">
          <span className="dp-inline-title">
            <Sparkles size={12} />
            统一入口
          </span>
          <span className="dp-kbd">⌘K</span>
        </div>
        <textarea
          ref={taRef}
          className="dp-inline-textarea"
          aria-label="统一入口需求输入"
          rows={2}
          placeholder="直接说需求，自动转给会话或新建…"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return;
            if (shouldSubmitPromptKey(e, sendShortcut)) {
              e.preventDefault();
              handleSend();
            }
          }}
        />
        <div className="dp-inline-footer">
          <span className="dp-inline-send-hint">
            {sendShortcut === "enter" ? "Enter 发送" : "⌘Enter 发送"}
          </span>
          <button
            type="button"
            className="dp-primary-btn dp-inline-send-btn"
            disabled={!draft.trim() || routing}
            onClick={handleSend}
          >
            {routing ? <Loader2 size={12} className="dp-spin" /> : <Send size={12} />}
            {routing ? "判断中…" : "发送"}
          </button>
        </div>
      </div>
      {!showPopover && snapshot.lastMessage && snapshot.lastTone !== "error" && (
        <div className="dp-inline-toast-line" data-testid="dispatcher-inline-note">
          <CheckCircle2 size={11} />
          <span>{snapshot.lastMessage}</span>
        </div>
      )}
    </div>
  );
}
