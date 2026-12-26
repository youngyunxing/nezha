import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from "react";
import { ChevronDown, ExternalLink, Loader2, PauseCircle, Send, X } from "lucide-react";
import type { CollabRunRecord, Task } from "../../types";
import {
  collabShortTitle,
  isBudgetPauseReason,
  isCollabActiveStage,
  isQuestionWaitPauseReason,
  collabStageLabel,
} from "../../utils/collabLogic";
import { useAutoCopyOnSelect } from "../../hooks/useAutoCopyOnSelect";
import { CollabMarkdown } from "./CollabMarkdown";

/** 气泡右上角小时间（HH:MM），输入固定时间戳输出确定，不依赖系统当前时间。 */
function formatClockHm(ts: number): string {
  if (!ts) return "";
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return "";
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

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
  onSubmitFollowUp,
  onSteer,
  onPauseForUser,
  runOptions,
  onSelectRun,
  focusNonce = 0,
  compact = false,
  sessionView = false,
}: {
  run: CollabRunRecord | null;
  visible: boolean;
  tasks: Task[];
  onClose: () => void;
  onJumpTask: (projectId: string, taskId: string) => void;
  onCancel: (runId: string) => void;
  onResume: (runId: string, opts?: { skipPlanner?: boolean }) => void;
  onFinishNow: (runId: string) => void;
  onSubmitFollowUp?: (runId: string, instruction: string) => Promise<{ ok: boolean; error?: string }>;
  onSteer?: (runId: string, instruction: string) => Promise<{ ok: boolean; error?: string; replyText?: string }>;
  onPauseForUser?: (runId: string) => void;
  /** 同项目可切换的协同列表（>1 条时卡片顶部显示切换下拉） */
  runOptions?: CollabRunRecord[];
  onSelectRun?: (runId: string) => void;
  /** 每次显式点选左侧协同主项递增，驱动切到目标 run 渲染完成后再聚焦其输入框 */
  focusNonce?: number;
  /** 左侧会话列表内嵌紧凑模式：去掉冗长说明与折叠详情，固定高度内对话流弹性滚动、输入框固定底部 */
  compact?: boolean;
  /** 主区域「会话」视图全尺寸模式：铺满会话区，对话流弹性滚动、底部固定输入框，展示与交互都在会话窗口里 */
  sessionView?: boolean;
}) {
  const autoCopyRef = useAutoCopyOnSelect<HTMLDivElement>(visible && Boolean(run));
  const [showPlan, setShowPlan] = useState(false);
  const [showReview, setShowReview] = useState(false);
  const [showManualControls, setShowManualControls] = useState(false);
  const [followupDraft, setFollowupDraft] = useState("");
  const [followupBusy, setFollowupBusy] = useState(false);
  const [followupError, setFollowupError] = useState<string | null>(null);
  const steerInputRef = useRef<HTMLTextAreaElement>(null);
  const steerThreadRef = useRef<HTMLDivElement>(null);
  const runIdKey = run?.runId ?? null;
  const steerMsgCount = run?.steerMessages?.length ?? 0;

  const focusSteerInputNow = useCallback(() => {
    const el = steerInputRef.current;
    if (!el) return;
    el.focus({ preventScroll: true });
    el.scrollIntoView?.({ block: "nearest" });
  }, []);

  useEffect(() => {
    if (!onSteer) return;
    const handler = (e: Event) => {
      const detail = (e as CustomEvent<{ runId?: string }>).detail;
      if (!detail?.runId || detail.runId === runIdKey) focusSteerInputNow();
    };
    window.addEventListener("nezha:focus-collab-hub", handler);
    return () => window.removeEventListener("nezha:focus-collab-hub", handler);
  }, [onSteer, runIdKey, focusSteerInputNow]);

  // 显式点选协同主项 / 下拉切换后，等新 runIdKey 的输入框挂载提交完成再聚焦并滚入可视区（杜绝旧闭包 runId 不匹配丢事件）
  useEffect(() => {
    if (!onSteer || focusNonce <= 0) return;
    focusSteerInputNow();
  }, [focusNonce, runIdKey, onSteer, focusSteerInputNow]);

  // 会话滚动钉底：只有用户本身在底部附近时才自动跟随新汇报滚到底；往上翻历史时不强拽
  const stickToBottomRef = useRef(true);
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const scrollThreadToBottomNow = useCallback(() => {
    const el = steerThreadRef.current;
    if (el) el.scrollTop = el.scrollHeight;
    stickToBottomRef.current = true;
    setShowJumpBottom(false);
  }, []);

  useEffect(() => {
    stickToBottomRef.current = true;
    setShowJumpBottom(false);
  }, [runIdKey]);

  useEffect(() => {
    const el = steerThreadRef.current;
    if (!el) return;
    if (stickToBottomRef.current) {
      el.scrollTop = el.scrollHeight;
      setShowJumpBottom(false);
    } else {
      setShowJumpBottom(true);
    }
  }, [steerMsgCount, runIdKey, followupBusy]);

  useEffect(() => {
    setFollowupDraft("");
    setFollowupBusy(false);
    setFollowupError(null);
    setShowManualControls(false);
  }, [runIdKey]);

  if (!visible || !run) return null;

  const active = isCollabActiveStage(run.stage);
  const paused = run.stage === "paused_budget";
  const failed = run.stage === "failed";
  const budgetPaused = paused && isBudgetPauseReason(run.budgetPauseReason);
  const manualPaused = paused && (run.budgetPauseReason ?? "").includes("用户手动暂停");
  const nonBudgetPaused = paused && !budgetPaused && !manualPaused;
  const lastReview = run.reviews[run.reviews.length - 1] ?? null;

  const linkedIds: string[] = [];
  for (const id of [run.executorTaskId, ...run.workerTaskIds]) {
    if (id && !linkedIds.includes(id)) linkedIds.push(id);
  }
  const linkedTasks = linkedIds.map((id) => tasks.find((t) => t.id === id)).filter((t): t is Task => Boolean(t));

  const canSkipPlanner = paused && run.pausedFromStage === "planning" && !run.plan;
  const needsHumanConfirm = (run.budgetPauseReason ?? "").startsWith("需要确认");
  const questionWaitPaused = paused && isQuestionWaitPauseReason(run.budgetPauseReason);
  // 预算已不限：除「答完提问即自动继续」的暂停外，所有已暂停/失败状态都提供可用恢复按钮
  const showResumeBtn = (paused || failed) && !questionWaitPaused;
  const resumeLabel = manualPaused
    ? "继续协同"
    : needsHumanConfirm
      ? "确认后继续尝试"
      : failed
        ? "立即恢复"
        : "立即继续";

  // 非自动推进阶段 + 有单一 Executor 目标 + 传入了追加回调 → 显示「追加要求」交互框
  const hasSingleExecutorTarget = Boolean(run.executorTaskId) || (!run.executorTaskId && run.workerTaskIds.length === 1);
  const canShowFollowup = !active && hasSingleExecutorTarget && !(run.parallelWorkers && run.workerTaskIds.length > 1);
  const showParallelFollowupHint =
    !active && run.parallelWorkers && run.workerTaskIds.length > 1 && Boolean(onSubmitFollowUp);

  const sendFollowup = async () => {
    const text = followupDraft.trim();
    if (!text || followupBusy || !onSubmitFollowUp) return;
    setFollowupBusy(true);
    setFollowupError(null);
    // 发送即清空输入框（不阻塞在总控/模型回复上）；失败且用户未输入新内容时再退回草稿
    setFollowupDraft("");
    try {
      const res = await onSubmitFollowUp(run.runId, text);
      if (!res.ok) {
        setFollowupDraft((prev) => (prev.trim() ? prev : text));
        setFollowupError(res.error ?? "发送失败，请稍后再试");
      }
    } catch (e) {
      setFollowupDraft((prev) => (prev.trim() ? prev : text));
      setFollowupError(e instanceof Error ? e.message : String(e));
    } finally {
      setFollowupBusy(false);
    }
  };

  const sendSteer = async () => {
    const text = followupDraft.trim();
    if (!text || followupBusy || !onSteer) return;
    setFollowupBusy(true);
    setFollowupError(null);
    // 发送瞬间立即清空输入框：总控裁决/下发在后台跑（你的话即时进入对话流与「总控分析中」气泡），失败再退回草稿
    setFollowupDraft("");
    try {
      const res = await onSteer(run.runId, text);
      if (!res.ok) {
        setFollowupDraft((prev) => (prev.trim() ? prev : text));
        setFollowupError(res.error ?? "发送失败，请稍后再试");
      }
    } catch (err) {
      setFollowupDraft((prev) => (prev.trim() ? prev : text));
      setFollowupError(err instanceof Error ? err.message : String(err));
    } finally {
      setFollowupBusy(false);
    }
  };

  const onFollowupKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    // Enter 直接发送，Shift+Enter 换行；中文输入法组合态与长按 repeat 绝不发送
    if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing || e.keyCode === 229 || e.repeat) return;
    e.preventDefault();
    void (onSteer ? sendSteer() : sendFollowup());
  };

  // ── 主区域「会话」专属精致会话视图（独立于普通内嵌卡片渲染，不显示下拉/手动三按钮/冗长折叠块） ──
  if (sessionView) {
    const messages = run.steerMessages ?? [];
    const statusText = run.error
      ? `错误：${run.error}`
      : run.budgetPauseReason
        ? run.budgetPauseReason
        : run.statusNote;
    const statusTone = run.error
      ? "danger"
      : needsHumanConfirm || questionWaitPaused
        ? "warn"
        : active
          ? "accent"
          : "neutral";
    const hasThread = messages.length > 0 || followupBusy;

    const handleThreadScroll = () => {
      const el = steerThreadRef.current;
      if (!el) return;
      const distanceToBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
      const nearBottom = distanceToBottom < 56;
      stickToBottomRef.current = nearBottom;
      if (nearBottom && showJumpBottom) setShowJumpBottom(false);
    };

    const handleJumpHeading = (headingId: string) => {
      const root = steerThreadRef.current;
      if (!root) return;
      const target = Array.from(root.querySelectorAll("h1,h2,h3,h4,h5,h6")).find(
        (h) => h.id === headingId || (h.textContent ?? "").trim() === headingId.trim(),
      );
      target?.scrollIntoView({ block: "start", behavior: "smooth" });
    };

    return (
      <div
        ref={autoCopyRef}
        className="cl-banner cl-banner-hub cl-banner-session cl-session-root"
        data-testid="collab-status-banner"
        data-stage={run.stage}
        data-compact="false"
        data-session-view="true"
      >
        <div className="cl-session-header">
          <div className="cl-session-topbar">
            <div className="cl-session-title-group">
              <span className="cl-hub-tag cl-session-brand-tag">协同总入口</span>
              <span className="cl-session-title" title={run.objective}>
                {collabShortTitle(run.objective, 32)}
              </span>
              <span
                className="au-pill cl-session-stage-pill"
                data-tone={run.stage === "done" ? "ok" : run.stage === "failed" ? "danger" : active || paused ? "accent" : "warn"}
              >
                {active ? <Loader2 size={11} className="au-spin" /> : paused ? <PauseCircle size={11} /> : null}
                {collabStageLabel(run)}
              </span>
              {(nonBudgetPaused || manualPaused) && (
                <span className="au-pill cl-session-pause-tag" data-tone="warn" data-testid="collab-non-budget-tag">
                  {manualPaused ? "手动暂停接管" : "非预算暂停"}
                </span>
              )}
            </div>
            <button
              type="button"
              className="au-icon-btn cl-session-close-btn"
              aria-label="收起协同卡片（不取消任务）"
              title="返回普通会话（协同在后台继续跑）"
              onClick={onClose}
            >
              <X size={15} />
            </button>
          </div>

          {run.objective.trim() && (
            <div className="cl-session-objective" title={run.objective}>
              {run.objective}
            </div>
          )}

          <div className="cl-session-statusline" data-tone={statusTone} title={statusText} data-testid="collab-status-note">
            <span className="cl-status-dot" />
            <span className="cl-status-text">{statusText}</span>
          </div>

          {linkedTasks.length > 0 && (
            <div className="cl-session-workers" data-testid="collab-linked-tasks">
              {linkedTasks.map((t, idx) => {
                const roleTag = run.parallelWorkers
                  ? t.id === run.executorTaskId
                    ? "主"
                    : `#${idx}`
                  : "执行";
                const nameText = (t.name || t.prompt).slice(0, 12);
                return (
                  <button
                    key={t.id}
                    type="button"
                    className="cl-worker-chip"
                    data-status={t.status}
                    data-testid="collab-worker-chip"
                    title={`${run.parallelWorkers && t.id !== run.executorTaskId ? "并行子任务" : "执行器"}「${t.name || t.prompt}」\n当前状态：${STATUS_ZH[t.status] ?? t.status}\n点击打开它的实时会话查看细节`}
                    onClick={() => onJumpTask(run.projectId, t.id)}
                  >
                    <span className="cl-worker-dot" data-status={t.status} />
                    <span className="cl-worker-role">{roleTag}</span>
                    <span className="cl-worker-name">{nameText}</span>
                    <span className="cl-worker-state">{STATUS_ZH[t.status] ?? t.status}</span>
                    <ExternalLink size={11} className="cl-worker-go" />
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {questionWaitPaused && (
          <div className="cl-session-alert" data-tone="warn" data-testid="collab-question-wait-hint" role="status">
            <strong>需要你拍板一下：</strong>
            点上方带「待输入」的子 Agent 去回答它的提问，你答完后会自动接着跑（不用点继续）。
          </div>
        )}

        {(showResumeBtn || canSkipPlanner) && (
          <div className="cl-session-actions" data-testid="collab-banner-actions">
            {showResumeBtn && (
              <button
                type="button"
                className="au-btn au-btn-primary"
                onClick={() => onResume(run.runId)}
                data-testid="collab-resume-btn"
              >
                {resumeLabel}
              </button>
            )}
            {canSkipPlanner && (
              <button type="button" className="au-btn" onClick={() => onResume(run.runId, { skipPlanner: true })}>
                跳过 Planner 直接执行
              </button>
            )}
          </div>
        )}

        <div className="cl-session-body">
          {hasThread && (
            <div
              className="cl-steer-thread cl-session-thread"
              ref={steerThreadRef}
              data-testid="collab-steer-thread"
              onScroll={handleThreadScroll}
            >
              <div className="cl-session-thread-inner">
                {messages.slice(-60).map((m) => (
                  <div
                    key={m.id}
                    className="cl-steer-msg cl-session-msg"
                    data-role={m.role}
                    data-tone={m.role === "hub" && m.text.startsWith("🔔") ? "attention" : undefined}
                    data-testid={`collab-steer-msg-${m.role}`}
                  >
                    <div className="cl-steer-role cl-session-msg-role">
                      <span>{m.role === "user" ? "你" : "协同总控"}</span>
                      {m.createdAt ? <span className="cl-msg-time">{formatClockHm(m.createdAt)}</span> : null}
                    </div>
                    {m.role === "hub" ? (
                      <div className="cl-steer-text cl-md">
                        <CollabMarkdown text={m.text} onJumpHeading={handleJumpHeading} />
                      </div>
                    ) : (
                      <div className="cl-steer-text cl-user-plain">{m.text}</div>
                    )}
                  </div>
                ))}
                {followupBusy && (
                  <div className="cl-steer-msg cl-session-msg" data-role="hub" data-testid="collab-steer-thinking">
                    <div className="cl-steer-role cl-session-msg-role">协同总控</div>
                    <div className="cl-thinking-inner">
                      <span className="cl-typing-dots" aria-hidden="true">
                        <span />
                        <span />
                        <span />
                      </span>
                      <span className="cl-steer-text cl-thinking-text">总控正在理解并安排子 Agent…</span>
                    </div>
                  </div>
                )}
              </div>
            </div>
          )}
          {showJumpBottom && hasThread && (
            <button
              type="button"
              className="cl-jump-bottom-btn"
              data-testid="collab-jump-bottom-btn"
              onClick={scrollThreadToBottomNow}
            >
              <ChevronDown size={13} />
              回到底部
            </button>
          )}
        </div>

        {run.stage !== "cancelled" && (
          <div className="cl-steer-box cl-session-composer" data-testid="collab-steer-box">
            <div className="cl-composer-card">
              <textarea
                ref={steerInputRef}
                className="cl-composer-input"
                rows={2}
                placeholder="对协同总入口说…"
                value={followupDraft}
                onChange={(e) => setFollowupDraft(e.target.value)}
                onKeyDown={onFollowupKeyDown}
                data-testid="collab-steer-input"
              />
              <div className="cl-composer-foot">
                <span className="cl-composer-hint">
                  {followupBusy
                    ? "总控思考中（可先写下一句） · Enter 发送 · Shift+Enter 换行"
                    : "Enter 发送 · Shift+Enter 换行"}
                </span>
                <button
                  type="button"
                  className="cl-composer-send-btn"
                  onClick={() => void sendSteer()}
                  disabled={followupBusy || !followupDraft.trim()}
                  data-testid="collab-steer-send"
                >
                  <Send size={13} />
                  {followupBusy ? "分析中…" : "发送"}
                </button>
              </div>
            </div>
            {followupError && (
              <div className="cl-composer-error" role="alert" data-testid="collab-steer-error">
                {followupError}
              </div>
            )}
          </div>
        )}
      </div>
    );
  }

  return (
    <div
      ref={autoCopyRef}
      className={`${onSteer ? "cl-banner cl-banner-hub" : "cl-banner"}${compact ? " cl-banner-compact" : ""}${sessionView ? " cl-banner-session" : ""}`}
      data-testid="collab-status-banner"
      data-stage={run.stage}
      data-compact={compact ? "true" : "false"}
      data-session-view={sessionView ? "true" : "false"}
    >
      <div className="cl-banner-head">
        <div className="cl-banner-title">
          {!compact && <span className="cl-hub-tag">协同总入口</span>}
          <span className="au-pill" data-tone={run.stage === "done" ? "ok" : run.stage === "failed" ? "danger" : active || paused ? "accent" : "warn"}>
            {active ? <Loader2 size={11} className="au-spin" /> : paused ? <PauseCircle size={11} /> : null}
            {collabStageLabel(run)}
          </span>
          {!compact && (nonBudgetPaused || manualPaused) && (
            <span className="au-pill cl-tag-gap" data-tone="warn" data-testid="collab-non-budget-tag">
              {manualPaused ? "手动暂停接管" : "非预算暂停"}
            </span>
          )}
        </div>
        <button type="button" className="au-icon-btn" aria-label="收起协同卡片（不取消任务）" onClick={onClose}>
          <X size={13} />
        </button>
      </div>

      {!compact && !sessionView && runOptions && runOptions.length > 1 && onSelectRun && (
        <div className="cl-run-switcher-row">
          <span className="au-muted cl-hint">切换协同：</span>
          <select
            className="cl-run-switcher"
            aria-label="切换协同总入口"
            data-testid="collab-run-switcher"
            value={run.runId}
            onChange={(e) => {
              if (e.target.value && e.target.value !== run.runId) onSelectRun(e.target.value);
            }}
          >
            {runOptions.map((opt) => (
              <option key={opt.runId} value={opt.runId}>
                {collabShortTitle(opt.objective, 20)}（{collabStageLabel(opt)}）
              </option>
            ))}
          </select>
        </div>
      )}
      {!compact && (
        <div className="cl-banner-objective" title={run.objective}>
          {run.objective.slice(0, 72)}
        </div>
      )}
      <div
        className={compact ? "au-muted cl-note-compact" : "au-muted"}
        data-testid="collab-status-note"
        title={run.error ? `错误：${run.error}` : run.budgetPauseReason ? run.budgetPauseReason : run.statusNote}
      >
        {run.error ? `错误：${run.error}` : run.budgetPauseReason ? run.budgetPauseReason : run.statusNote}
      </div>

      {!compact && !sessionView && (
      <div className="au-muted" data-testid="collab-budget-line">
        已用 token {run.usedTotalTokens.toLocaleString()}（预算不限 · 自动持续执行）· 已自动迭代修复 {run.fixRoundsCompleted} 轮（验收通过前不停止）· 15 分钟无进展先自动轻推
        {manualPaused ? "（你已手动暂停编排，进程未终止）" : needsHumanConfirm ? "（需要你确认，已推送提醒）" : ""}
      </div>
      )}

      {linkedTasks.length > 0 && (
        <>
          <div className="cl-task-group" data-testid="collab-linked-tasks">
            {linkedTasks.map((t, idx) => (
              <button
                key={t.id}
                type="button"
                className="au-chip"
                title={`打开任务会话查看实时输出：${t.name || t.prompt.slice(0, 40)}`}
                onClick={() => onJumpTask(run.projectId, t.id)}
              >
                {compact
                  ? `${(t.name || t.prompt).slice(0, 6)}（${STATUS_ZH[t.status] ?? t.status}）`
                  : `${run.parallelWorkers && t.id !== run.executorTaskId ? `子任务 ${idx}` : run.parallelWorkers ? "主执行器" : "执行器"}：${t.name || t.prompt.slice(0, 10)}（${STATUS_ZH[t.status] ?? t.status}）`}
                <ExternalLink size={10} />
              </button>
            ))}
          </div>
          {!compact && !sessionView && (
            <div className="au-muted cl-hint">
              {onSteer
                ? "平时不用你盯着也不用点按钮：想改方向直接在下面跟协同总入口说（运行中也能说）；只有卡住需要你拍板时才会主动通知你。点上方芯片可看子 Agent 终端。"
                : "点任务芯片打开对应 Claude 终端看实时输出；确需手动结束或取消时可展开下方「手动接管」。"}
            </div>
          )}
        </>
      )}
      {!compact && !sessionView && run.parallelWorkers && linkedTasks.length > 0 && (
        <div className="au-muted">并行 worktree 跑完会自动原子合入主工作区（不 commit）；只有你说「提交」才会 git commit。</div>
      )}

      {!compact && !sessionView && run.plan && (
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

      {!compact && !sessionView && lastReview && (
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

      {questionWaitPaused && (
        <div className="cl-question-wait-box" data-testid="collab-question-wait-hint" role="status">
          {compact ? (
            <span>点上方「待输入」芯片去答提问，答完自动继续。</span>
          ) : (
            <>
              <strong>需要你拍板一下（只需回答提问，不用点继续）：</strong>
              点上方带「待输入」的子 Agent 芯片去回答它的提问；你答完后我会自动接着跑。
            </>
          )}
        </div>
      )}

      {(showResumeBtn || canSkipPlanner) && (
        <div className="au-chips" data-testid="collab-banner-actions">
          {showResumeBtn && (
            <button type="button" className="au-btn au-btn-primary" onClick={() => onResume(run.runId)} data-testid="collab-resume-btn">
              {resumeLabel}
            </button>
          )}
          {canSkipPlanner && (
            <button type="button" className="au-btn" onClick={() => onResume(run.runId, { skipPlanner: true })}>
              跳过 Planner 直接执行
            </button>
          )}
        </div>
      )}

      {(active || paused) && !sessionView && (
        <div className="cl-manual-row">
          <button
            type="button"
            className="cl-manual-toggle-btn"
            data-testid="collab-manual-toggle"
            aria-expanded={showManualControls}
            onClick={() => setShowManualControls((v) => !v)}
          >
            {compact ? (showManualControls ? "收起接管 ▾" : "手动接管 ▸") : showManualControls ? "收起手动接管 ▾" : "手动接管选项（一般不用点）▸"}
          </button>
        </div>
      )}
      {showManualControls && !sessionView && (active || paused || failed) && (
        <div className="au-chips cl-manual-controls" data-testid="collab-manual-controls">
          {active && onPauseForUser && (
            <button type="button" className="au-btn" onClick={() => onPauseForUser(run.runId)} data-testid="collab-pause-user-btn">
              暂停编排接管
            </button>
          )}
          {onFinishNow && (
            <button type="button" className="au-btn" onClick={() => onFinishNow(run.runId)}>
              保留现场结束编排
            </button>
          )}
          <button type="button" className="au-btn au-btn-ghost" onClick={() => onCancel(run.runId)}>
            取消协同
          </button>
        </div>
      )}

      {!compact && !sessionView && canShowFollowup && onSubmitFollowUp && (
        <div className="cl-followup-box" data-testid="collab-followup-box">
          <textarea
            className="cl-followup-input"
            rows={2}
            placeholder={
              run.stage === "done"
                ? "这一轮做完了，还想让它调整什么？直接写在这里（Enter 发送）…"
                : "补充想法或修改意见，发给执行器继续跑（Enter 发送）…"
            }
            value={followupDraft}
            onChange={(e) => setFollowupDraft(e.target.value)}
            onKeyDown={onFollowupKeyDown}
            disabled={followupBusy}
            data-testid="collab-followup-input"
          />
          <div className="cl-followup-foot">
            <span className="au-muted cl-hint">保留原会话上下文，完成后照常走独立审查</span>
            <button
              type="button"
              className="au-btn au-btn-primary"
              onClick={() => void sendFollowup()}
              disabled={followupBusy || !followupDraft.trim()}
              data-testid="collab-followup-send"
            >
              <Send size={11} /> {followupBusy ? "发送中…" : "发给执行器继续"}
            </button>
          </div>
          {followupError && (
            <div className="cl-followup-error" role="alert" data-testid="collab-followup-error">
              {followupError}
            </div>
          )}
        </div>
      )}
      {!compact && showParallelFollowupHint && !onSteer && (
        <div className="au-muted cl-hint">并行多子任务：点上方某个子任务芯片进其终端窗口直接补充要求，避免一条指令同时改多个 worktree。</div>
      )}

      {onSteer && (
        <>
          {(sessionView || compact ? (run.steerMessages ?? []).length > 0 || followupBusy : true) && (
          <div className="cl-steer-thread" ref={steerThreadRef} data-testid="collab-steer-thread">
            {(run.steerMessages ?? []).length === 0 ? (
              !sessionView && !compact ? (
                <div className="au-muted cl-steer-empty" data-testid="collab-steer-empty">
                  直接对总入口说，比如「先做图文，发布那块先停停」或「进度怎么样了」——总控会听懂并去调整对应子 Agent，改完照常审查。
                </div>
              ) : null
            ) : (
              (run.steerMessages ?? []).slice(-60).map((m) => (
                <div
                  key={m.id}
                  className="cl-steer-msg"
                  data-role={m.role}
                  data-tone={m.role === "hub" && m.text.startsWith("🔔") ? "attention" : undefined}
                  data-testid={`collab-steer-msg-${m.role}`}
                >
                  <div className="cl-steer-role">{m.role === "user" ? "你" : "协同总控"}</div>
                  <div className="cl-steer-text">{m.text}</div>
                </div>
              ))
            )}
            {followupBusy && (
              <div className="cl-steer-msg" data-role="hub" data-testid="collab-steer-thinking">
                <div className="cl-steer-role">协同总控</div>
                <div className="cl-steer-text">总控正在理解并安排子 Agent…</div>
              </div>
            )}
          </div>
          )}
          {run.stage !== "cancelled" && (
            <div className="cl-steer-box">
              <div className="cl-followup-box" data-testid="collab-steer-box">
                <textarea
                  ref={steerInputRef}
                  className="cl-followup-input"
                  rows={2}
                  placeholder={
                    sessionView
                      ? "对协同总入口说…"
                      : active
                        ? "对协同总入口说：调整哪个子 Agent、改什么方向…（Enter 发送，运行中也可随时说）"
                        : "对协同总入口说：下一步怎么调整、接着做什么…（Enter 发送）"
                  }
                  value={followupDraft}
                  onChange={(e) => setFollowupDraft(e.target.value)}
                  onKeyDown={onFollowupKeyDown}
                  disabled={followupBusy}
                  data-testid="collab-steer-input"
                />
                <div className="cl-followup-foot">
                  <span className="au-muted cl-hint">
                    {sessionView || compact ? "Enter 发送 · Shift+Enter 换行" : "总控翻译成各子任务指令并安全下发，完成后照常交叉审查"}
                  </span>
                  <button
                    type="button"
                    className="au-btn au-btn-primary"
                    onClick={() => void sendSteer()}
                    disabled={followupBusy || !followupDraft.trim()}
                    data-testid="collab-steer-send"
                  >
                    <Send size={11} />
                    {sessionView || compact ? (followupBusy ? "分析中…" : "发送") : followupBusy ? "总控分析中…" : "发给协同总控"}
                  </button>
                </div>
                {followupError && (
                  <div className="cl-followup-error" role="alert" data-testid="collab-steer-error">
                    {followupError}
                  </div>
                )}
              </div>
            </div>
          )}
        </>
      )}
    </div>
  );
}
