import type {
  DispatchRequest,
  LocalClaudeSession,
  ModelPolicy,
  ModelTier,
  Project,
  RecordExecutionInput,
  RouteCandidate,
  RouteDecision,
  Task,
} from "../types";
import {
  buildBracketedPaste,
  classifyTargetForContinue,
  describeBlockReason,
  DRAIN_LATCH_TIMEOUT_MS,
  evaluateAutoJump,
  isValidModelTier,
  PASTE_ENTER_DELAY_MS,
  QUEUE_MAX_AGE_MS,
  resolveModelIdForDispatch,
} from "./dispatchExec";
import { decideWorkflowMode, hasExplicitModelCommand, parseModelIntent } from "./nlIntent";
import { collabShortTitle } from "./collabLogic";

export interface ViewSnapshot {
  projectId: string | null;
  selectedTaskId: string | null;
  isNewTask: boolean;
  localSession: LocalClaudeSession | null;
}

export interface DispatchCreateTaskInput {
  projectId: string;
  prompt: string;
  name?: string;
  modelId?: string;
  modelTier?: ModelTier;
}

export interface QueuedDispatchItem {
  id: string;
  requestId: string;
  prompt: string;
  taskId: string;
  projectId: string;
  queuedAt: number;
  label: string;
  /** 派发来源通道（默认 desktop；feishu 排队排空也不清未读/不弹桌面提示） */
  channel?: string;
  /** 远程来源上下文：排队项直到真正下发到 PTY / resume 成功时才用其回报 status=sent 登记期望回复 */
  remote?: RemoteExecContext;
}

export type DispatcherBanner =
  | { kind: "jumped"; requestId: string; projectId: string; taskId: string; title: string; prevView: ViewSnapshot }
  | { kind: "goTo"; requestId: string; projectId: string; taskId: string; title: string; note?: string };

export interface DispatchSnapshot {
  phase: "idle" | "routing" | "confirm" | "executing" | "done" | "error";
  decision: RouteDecision | null;
  lastSubmittedPrompt: string;
  lastMessage: string;
  lastTone: "info" | "success" | "warning" | "error";
  queue: QueuedDispatchItem[];
  queueNote: string | null;
  banner: DispatcherBanner | null;
  executionCount: number;
}

export interface DispatchTiming {
  now: () => number;
  sleep: (ms: number) => Promise<void>;
  schedule: (fn: () => void, ms: number) => unknown;
  cancelScheduled: (id: unknown) => void;
}


export interface RemoteExecContext {
  channel: string;
  chatKey: string;
  userText: string;
  requestId: string;
}

export interface RemoteExecReport {
  channel: string;
  chatKey: string;
  userText: string;
  status: "sent" | "queued" | "immediate";
  targetTaskId?: string;
  projectId?: string;
  queuePosition?: number;
  kind?: string;
  message?: string;
}

type RouteCtx = {
  startEpoch: number;
  prevView: ViewSnapshot;
  userConfirmed: boolean;
  channel: string;
  remote?: RemoteExecContext;
  /** 静默定向续聊（统一会话记录「回复继续处理」）：不跳屏、不弹跳转浮条/确认卡、不弹 toast，结果写回时间线记录 */
  quiet?: boolean;
  /** 每次调用独立的错误输出容器（避免并发追问共享状态互相覆盖） */
  errorOut?: { error?: string };
};

export interface DispatcherDeps {
  getTasks: () => Task[];
  getProjects: () => Project[];
  getModelPolicy: () => ModelPolicy | null;
  isAutoJumpEnabled: () => boolean;
  getUserNavEpoch: () => number;
  isWindowVisible: () => boolean;
  getCurrentView: () => ViewSnapshot;
  navigateToTask: (projectId: string, taskId: string) => void;
  restoreView: (snap: ViewSnapshot) => void;
  markTaskRead: (taskId: string) => void;
  sendInput: (taskId: string, data: string) => Promise<boolean>;
  resumeWithPrompt: (task: Task, initialPrompt: string, modelId?: string, channel?: string) => Promise<boolean>;
  createTask: (input: DispatchCreateTaskInput) => Promise<string | null>;
  forkTask: (sourceTaskId: string, name: string) => Promise<string | null> | string | null;
  decide: (req: DispatchRequest) => Promise<RouteDecision>;
  recordExecution: (input: RecordExecutionInput) => Promise<unknown>;
  sendFeedback: (requestId: string, correction: string) => Promise<unknown>;
  notify: (message: string, tone: "success" | "warning" | "error" | "info") => void;
  /** 默认开启的自动多模型协同入口：返回 true 表示已由协同接管该需求，不再走单会话派发 */
  autoCollab?: (args: { decision: RouteDecision; prompt: string; modelId?: string }) => Promise<boolean>;
  /** 远程统一入口（微信/飞书）执行结果回报（由后端 remote_hub 回执与跟踪回复） */
  reportRemoteResult?: (report: RemoteExecReport) => void;
  /** 统一会话记录活动（排队 / 已发送 / 等待回复 / 自动协同），旁路写后端持久化时间线 */
  onDispatchActivity?: (ev: {
    kind: "queued" | "delivered" | "waiting_reply" | "auto_collab" | "close_reply_record";
    requestId: string;
    prompt: string;
    taskId?: string;
    projectId?: string;
    taskLabel?: string;
    replyText?: string | null;
    replyToRecordId?: string;
  }) => void;
}

const DEFAULT_TIMING: DispatchTiming = {
  now: () => Date.now(),
  sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  schedule: (fn, ms) => setTimeout(fn, ms),
  cancelScheduled: (id) => clearTimeout(id as ReturnType<typeof setTimeout>),
};

function uid(): string {
  const c = globalThis.crypto as Crypto | undefined;
  return c?.randomUUID ? c.randomUUID() : `dp-${Math.random().toString(36).slice(2)}-${Date.now()}`;
}

export class DispatchExecutor {
  private deps: DispatcherDeps;
  private timing: DispatchTiming;
  private snap: DispatchSnapshot = {
    phase: "idle",
    decision: null,
    lastSubmittedPrompt: "",
    lastMessage: "",
    lastTone: "info",
    queue: [],
    queueNote: null,
    banner: null,
    executionCount: 0,
  };
  private listeners = new Set<() => void>();
  private submitSeq = 0;
  private itemSeq = 0;
  /** requestId → 用户点击「回复继续处理」时被回复的那张时间线记录 id（供卡片展示「↩ 回复：…」引用脉络） */
  private replyToByRequestId = new Map<string, string>();
  private taskChains = new Map<string, Promise<unknown>>();
  private draining = new Set<string>();
  private latches = new Map<string, number>();
  private latchTimers = new Map<string, unknown>();
  private bannerTimer: unknown = null;
  private disposed = false;

  constructor(deps: DispatcherDeps, timing: Partial<DispatchTiming> = {}) {
    this.deps = deps;
    this.timing = { ...DEFAULT_TIMING, ...timing };
  }

  subscribe = (fn: () => void): (() => void) => {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  };

  getSnapshot = (): DispatchSnapshot => this.snap;

  dispose() {
    this.disposed = true;
    this.listeners.clear();
    if (this.bannerTimer !== null) this.timing.cancelScheduled(this.bannerTimer);
    for (const id of this.latchTimers.values()) this.timing.cancelScheduled(id);
    this.latchTimers.clear();
  }

  private patch(partial: Partial<DispatchSnapshot>) {
    if (this.disposed) return;
    this.snap = { ...this.snap, ...partial };
    for (const fn of this.listeners) fn();
  }

  clearBanner() {
    if (this.bannerTimer !== null) this.timing.cancelScheduled(this.bannerTimer);
    this.bannerTimer = null;
    if (this.snap.banner) this.patch({ banner: null });
  }

  private showBanner(banner: DispatcherBanner, ttlMs = 5000) {
    if (this.bannerTimer !== null) this.timing.cancelScheduled(this.bannerTimer);
    this.patch({ banner });
    this.bannerTimer = this.timing.schedule(() => {
      this.bannerTimer = null;
      if (this.snap.banner === banner) this.patch({ banner: null });
    }, ttlMs);
  }

  dismissConfirm() {
    this.patch({ phase: "idle", decision: null });
  }

  private async safeRecord(input: RecordExecutionInput) {
    try {
      await this.deps.recordExecution(input);
    } catch {
      /* telemetry 写失败绝不影响任务执行 */
    }
    this.patch({ executionCount: this.snap.executionCount + 1 });
  }

  private taskLabel(taskId: string): string {
    const t = this.deps.getTasks().find((x) => x.id === taskId);
    if (!t) return "目标会话";
    const p = this.deps.getProjects().find((x) => x.id === t.projectId);
    return `${p ? `${p.name} · ` : ""}${t.name || t.prompt.slice(0, 24) || "未命名会话"}`;
  }

  private runOnTaskChain<T>(taskId: string, fn: () => Promise<T>): Promise<T> {
    const prev = this.taskChains.get(taskId) ?? Promise.resolve();
    const next = prev.then(fn, fn);
    this.taskChains.set(
      taskId,
      next.then(() => undefined, () => undefined),
    );
    return next;
  }

  async submitPrompt(rawPrompt: string, projectIdHint?: string | null, channel = "desktop"): Promise<void> {
    const prompt = rawPrompt.trim();
    if (!prompt) {
      this.patch({ phase: "confirm", decision: null, lastSubmittedPrompt: "", lastMessage: "请先输入你的需求", lastTone: "warning" });
      return;
    }
    if (this.snap.phase === "routing") return;
    const seq = ++this.submitSeq;
    const requestId = uid();
    const startEpoch = this.deps.getUserNavEpoch();
    const prevView = this.deps.getCurrentView();
    this.patch({ phase: "routing", decision: null, lastSubmittedPrompt: rawPrompt, lastMessage: "", lastTone: "info" });
    try {
      const d = await this.deps.decide({ requestId, prompt, projectIdHint: projectIdHint ?? undefined });
      if (seq !== this.submitSeq || this.disposed) return;
      if (!d.autoExecute) {
        this.patch({ phase: "confirm", decision: d });
        return;
      }
      this.patch({ phase: "executing", decision: d });
      await this.runRoute(d, prompt, { startEpoch, prevView, userConfirmed: false, channel });
    } catch (err) {
      if (seq !== this.submitSeq || this.disposed) return;
      this.patch({ phase: "error", lastMessage: err instanceof Error ? err.message : String(err), lastTone: "error" });
    }
  }

  /**
   * 外部通道（如飞书）执行后端已决策并经确认/高置信放行的 `RouteDecision`：
   * 不重复调 `decide`（避免二次 LLM 路由），直接进入同一实例的 `runRoute`（共享任务串行链/FIFO/状态门）。
   */
  /** 微信/飞书远程统一入口预决策执行：走同一 runRoute，不跳屏不改桌面状态，并把下发结果回报给 remote_hub */
  async executeRemotePrecomputedDecision(d: RouteDecision, rawPrompt: string, remote: RemoteExecContext): Promise<void> {
    if (this.disposed || !d?.requestId || !remote) return;
    const clean = (d.cleanPrompt ?? "").trim() || rawPrompt.trim();
    if (!clean) {
      this.reportRemote(remote, { status: "immediate", kind: "failed", message: "需求文本为空，请补充具体内容再发。" });
      return;
    }
    try {
      await this.runRoute(d, rawPrompt || clean, {
        startEpoch: this.deps.getUserNavEpoch(),
        prevView: this.deps.getCurrentView(),
        userConfirmed: true,
        channel: remote.channel === "wechat" ? "wechat" : "feishu",
        remote,
      });
    } catch (err) {
      this.reportRemote(remote, {
        status: "immediate",
        kind: "failed",
        message: `远程需求下发异常：${err instanceof Error ? err.message : String(err)}`.slice(0, 200),
      });
    }
  }

  async executePrecomputedDecision(d: RouteDecision, rawPrompt: string, channel = "feishu"): Promise<void> {
    if (this.disposed || !d?.requestId) return;
    const clean = (d.cleanPrompt ?? "").trim() || rawPrompt.trim();
    if (!clean) {
      await this.safeRecord({ requestId: d.requestId, action: d.action, result: "failed", targetTaskId: d.taskId ?? undefined, targetProjectId: d.projectId ?? undefined, error: "空需求文本" });
      return;
    }
    await this.runRoute(d, rawPrompt || clean, {
      startEpoch: this.deps.getUserNavEpoch(),
      prevView: this.deps.getCurrentView(),
      userConfirmed: true,
      channel,
    });
  }

  /**
   * 统一会话「回复继续处理」：用户锁定某条任务记录连续追问时定向发给该 taskId（绝不重新猜路由、不新建任务、不弹路由确认）。
   * 复用按 taskId 串行链 + 活 PTY 粘贴 / 忙碌 FIFO 排队 / 休眠 resume 唤醒 + unified-session 记录活动（Stop 后自动回填回复）；
   * quiet 模式不跳屏、不打断右侧输入框连续打字。
   */
  async followUpOnTask(
    taskId: string,
    prompt: string,
    opts?: { replyToRecordId?: string },
  ): Promise<{ ok: boolean; error?: string; recorded?: boolean }> {
    const clean = prompt.trim();
    if (!clean || !taskId) return { ok: false, recorded: false, error: "追问内容为空。" };
    const task = this.deps.getTasks().find((t) => t.id === taskId && !t.deleted);
    if (!task) return { ok: false, recorded: false, error: "该记录对应的会话已删除或不存在，无法直接追问。" };

    const kind = classifyTargetForContinue(task);
    if (kind === "input_required" || kind === "need_reconnect" || kind === "unavailable") {
      const reason =
        kind === "input_required"
          ? "未发送：该会话正在等你确认权限或回答提问，请先点这条卡片去处理完再发追问。"
          : kind === "need_reconnect"
            ? "未发送：该会话终端断开但进程仍在运行，请先在桌面「重连」后再发。"
            : "未发送：该会话当前状态已失效，无法接收输入。";
      return { ok: false, recorded: false, error: reason };
    }

    this.itemSeq += 1;
    const requestId = `fu_${this.timing.now().toString(36)}_${this.itemSeq.toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
    if (opts?.replyToRecordId) {
      this.replyToByRequestId.set(requestId, opts.replyToRecordId);
      if (this.replyToByRequestId.size > 300) {
        const oldest = this.replyToByRequestId.keys().next().value;
        if (oldest) this.replyToByRequestId.delete(oldest);
      }
    }

    // 预写记录（立即在右侧时间线显示追问卡片）：之后 queued/delivered/waiting_reply 按同一 requestId 原地流转
    this.emitActivity({
      kind: "queued",
      requestId,
      prompt: clean,
      taskId: task.id,
      projectId: task.projectId,
      taskLabel: task.name || this.taskLabel(task.id),
      replyToRecordId: opts?.replyToRecordId,
    });

    const d: RouteDecision = {
      requestId,
      action: kind === "resume" ? "resume_inactive" : "continue_active",
      taskId: task.id,
      projectId: task.projectId,
      confidence: 1,
      reason: "用户在统一会话点击「回复继续处理」定向追问",
      candidates: [],
      autoExecute: true,
      cleanPrompt: clean,
    };
    const errorOut: { error?: string } = {};
    const ctx: RouteCtx = {
      startEpoch: this.deps.getUserNavEpoch(),
      prevView: this.deps.getCurrentView(),
      userConfirmed: true,
      channel: "desktop",
      quiet: true,
      errorOut,
    };
    await this.runOnTaskChain(task.id, () => this.execTarget(task.id, d, clean, ctx, undefined));
    if (errorOut.error) {
      this.emitActivity({
        kind: "close_reply_record",
        requestId,
        prompt: clean,
        taskId: task.id,
        projectId: task.projectId,
        taskLabel: task.name || this.taskLabel(task.id),
        replyText: errorOut.error,
      });
      return { ok: false, error: errorOut.error, recorded: true };
    }
    return { ok: true, recorded: true };
  }

  async confirmAction(opts: {
    mode: "target" | "new" | "fork";
    targetTaskId?: string;
    targetProjectId?: string;
    candidate?: RouteCandidate;
  }): Promise<void> {
    const base = this.snap.decision;
    if (!base) return;
    let d: RouteDecision;
    if (opts.mode === "new") {
      d = { ...base, action: "create_new", taskId: undefined, projectId: opts.targetProjectId ?? base.projectId, autoExecute: true };
    } else if (opts.mode === "fork") {
      d = { ...base, action: "fork", taskId: opts.targetTaskId ?? base.taskId, projectId: opts.targetProjectId ?? base.projectId, autoExecute: true };
    } else {
      const tid = opts.targetTaskId ?? opts.candidate?.taskId ?? base.taskId;
      const t = this.deps.getTasks().find((x) => x.id === tid);
      const kind = classifyTargetForContinue(t);
      const action = kind === "resume" ? "resume_inactive" : "continue_active";
      d = { ...base, action, taskId: tid, projectId: t?.projectId ?? opts.candidate?.projectId ?? base.projectId, autoExecute: true };
    }
    const ctx = {
      startEpoch: this.deps.getUserNavEpoch(),
      prevView: this.deps.getCurrentView(),
      userConfirmed: true,
      channel: "desktop",
    };
    this.patch({ phase: "executing", decision: d });
    await this.runRoute(d, this.snap.lastSubmittedPrompt, ctx);
  }

  jumpToTaskOnly(projectId: string, taskId: string) {
    this.deps.navigateToTask(projectId, taskId);
  }

  async sendFeedback(correction: "reassign" | "new_session" | "edit_prompt" | "revert_jump"): Promise<void> {
    const banner = this.snap.banner;
    const reqId = this.snap.decision?.requestId ?? banner?.requestId ?? null;
    if (correction === "revert_jump" && banner && banner.kind === "jumped") {
      this.deps.restoreView(banner.prevView);
      this.clearBanner();
    }
    if (reqId) {
      try {
        await this.deps.sendFeedback(reqId, correction);
      } catch {
        /* ignore */
      }
    }
    if (correction !== "revert_jump") {
      this.patch({ phase: "idle", decision: null });
    }
  }

  cancelQueued(itemId: string) {
    const next = this.snap.queue.filter((q) => q.id !== itemId);
    if (next.length !== this.snap.queue.length) {
      for (const item of this.snap.queue) {
        if (item.id === itemId) {
          this.reportRemote(item.remote, { status: "immediate", kind: "cancelled", targetTaskId: item.taskId, projectId: item.projectId, message: `排队消息「${item.prompt.slice(0, 24)}」已被取消，未发送。` });
        }
      }
      this.patch({ queue: next });
    }
  }

  private reportRemote(remote: RemoteExecContext | undefined, partial: Omit<RemoteExecReport, "channel" | "chatKey" | "userText">) {
    if (!remote) return;
    try {
      this.deps.reportRemoteResult?.({
        channel: remote.channel,
        chatKey: remote.chatKey,
        userText: remote.userText,
        ...partial,
      });
    } catch {
      // 远程回报失败不影响任务执行本身
    }
  }

  private emitActivity(ev: Parameters<NonNullable<DispatcherDeps["onDispatchActivity"]>>[0]) {
    try {
      const extraRid = ev.requestId ? this.replyToByRequestId.get(ev.requestId) : undefined;
      this.deps.onDispatchActivity?.(extraRid && !ev.replyToRecordId ? { ...ev, replyToRecordId: extraRid } : ev);
    } catch {
      // 统一会话记录是旁路记录，失败绝不影响派发执行
    }
  }

  private patchChannel(ctx: { channel: string; quiet?: boolean }, value: Partial<DispatchSnapshot>) {
    if (ctx.channel !== "desktop") return;
    if (ctx.quiet && (value.phase === "confirm" || value.phase === "done")) return;
    this.patch(value);
  }

  private notifyChannel(ctx: { channel: string; quiet?: boolean }, message: string, tone: "success" | "warning" | "error" | "info") {
    if (ctx.channel === "desktop" && !ctx.quiet) this.deps.notify(message, tone);
  }

  private async runRoute(
    d: RouteDecision,
    rawPrompt: string,
    ctx: RouteCtx,
  ): Promise<void> {
    const clean = (d.cleanPrompt ?? "").trim() || rawPrompt.trim();
    if (!clean) {
      this.reportRemote(ctx.remote, { status: "immediate", kind: "failed", message: "请输入具体的需求内容（不能只写指令前缀）。" });
      this.patchChannel(ctx, { phase: "confirm", lastMessage: "请输入具体的需求内容（不能只写指令前缀）。", lastTone: "warning" });
      return;
    }
    // 自然语言模型指定优先（无需命令）：解析「用 Kimi / DeepSeek / 高级 / 快速模型」等大白话
    const policy = this.deps.getModelPolicy();
    const nlModel = parseModelIntent(rawPrompt, policy);
    const modelIdOverride =
      nlModel.modelId ?? (nlModel.tier ? resolveModelIdForDispatch({ modelTier: nlModel.tier }, policy) : undefined);

    // 多模型协同默认开启：自然语言指定模型/直接改优先走单执行；明确要求协同或复杂新建需求自动进协同（预算内免确认）
    if (this.deps.autoCollab) {
      const wf = decideWorkflowMode({
        text: rawPrompt,
        difficulty: d.difficulty,
        risk: d.risk,
        action: d.action,
        hasCommandModel: hasExplicitModelCommand(rawPrompt),
        policy,
      });
      if (wf.mode === "collab" && (!ctx.userConfirmed || wf.forcedByUser)) {
        const collabPid = d.projectId && this.deps.getProjects().some((p) => p.id === d.projectId) ? d.projectId : null;
        if (collabPid) {
          const accepted = await this.deps
            .autoCollab({
              decision: { ...d, projectId: collabPid },
              prompt: clean,
              modelId: modelIdOverride,
            })
            .then(Boolean, () => false);
          if (accepted) {
            this.reportRemote(ctx.remote, { status: "immediate", kind: "collab", message: "已自动进入多模型协同（Planner → 执行 → 交叉 Reviewer），结果与进度可在右侧统一会话记录和底部协同卡查看。" });
            this.emitActivity({
              kind: "auto_collab",
              requestId: d.requestId,
              prompt: clean,
              projectId: collabPid,
              taskLabel: `协同：${collabShortTitle(clean, 16)}`,
            });
            this.patchChannel(ctx, {
              phase: "idle",
              decision: null,
              lastMessage: "已自动进入多模型协同（Planner 规划中，预算内自动执行与交叉审查，完成后自动合入主工作区）",
              lastTone: "info",
            });
            this.notifyChannel(ctx, "已自动进入多模型协同（预算内自动跑，不弹确认框）", "info");
            return;
          }
        }
      }
    }

    if (d.action === "create_new") {
      await this.execCreateNew(d, clean, ctx, modelIdOverride);
      return;
    }
    if (d.action === "fork") {
      await this.execFork(d, clean, ctx);
      return;
    }
    const tid = d.taskId;
    if (!tid) {
      this.reportRemote(ctx.remote, { status: "immediate", kind: "failed", message: "未能确定要交给哪条会话，请在消息里带上项目名或会话关键词后重发，或发「/new 需求」新建会话。" });
      this.patchChannel(ctx, { phase: "confirm", decision: { ...d, action: "clarify", autoExecute: false, blockReason: "target_missing" } });
      return;
    }
    await this.runOnTaskChain(tid, () => this.execTarget(tid, d, clean, ctx, modelIdOverride));
  }

  private async execCreateNew(
    d: RouteDecision,
    clean: string,
    ctx: RouteCtx,
    modelIdOverride?: string,
  ) {
    const startedAt = this.timing.now();
    const pid = d.projectId && this.deps.getProjects().some((p) => p.id === d.projectId) ? d.projectId : null;
    if (!pid) {
      this.reportRemote(ctx.remote, { status: "immediate", kind: "project_unresolved", message: "还没确定放到哪个项目执行，请在消息里带上项目名（例如「项目名 + 需求」）后重发。" });
      this.patchChannel(ctx, { phase: "confirm", decision: { ...d, action: "clarify", autoExecute: false, blockReason: "project_unresolved" } });
      return;
    }
    const modelId = modelIdOverride ?? resolveModelIdForDispatch(d, this.deps.getModelPolicy());
    let newTaskId: string | null = null;
    let errorMsg: string | undefined;
    try {
      newTaskId = await this.deps.createTask({
        projectId: pid,
        prompt: clean,
        name: d.taskName,
        modelId,
        modelTier: modelIdOverride ? undefined : isValidModelTier(d.modelTier) ? d.modelTier : undefined,
      });
    } catch (err) {
      errorMsg = String(err).slice(0, 200);
    }
    if (!newTaskId) {
      this.reportRemote(ctx.remote, { status: "immediate", kind: "failed", projectId: pid, message: "新建会话失败：目标目录可能还没通过 Claude Code 信任确认，请先在桌面打开该项目确认信任后重发。" });
      await this.safeRecord({ requestId: d.requestId, action: "create_new", result: "failed", targetProjectId: pid, durationMs: this.timing.now() - startedAt, error: errorMsg ?? "创建任务失败" });
      this.patchChannel(ctx, { phase: "error", lastMessage: "新建会话失败，请检查项目目录或权限设置。", lastTone: "error" });
      this.notifyChannel(ctx, "新建会话失败，请检查项目目录或权限设置。", "error");
      return;
    }
    this.reportRemote(ctx.remote, { status: "sent", targetTaskId: newTaskId, projectId: pid, message: "已新建会话并开始处理" });
    this.emitActivity({ kind: "waiting_reply", requestId: d.requestId, prompt: clean, taskId: newTaskId, projectId: pid, taskLabel: d.taskName || (this.taskLabel(newTaskId) !== "目标会话" ? this.taskLabel(newTaskId) : undefined) });
    this.afterSuccess({ requestId: d.requestId, action: "create_new", result: "created", durationMs: this.timing.now() - startedAt, projectId: pid, taskId: newTaskId, ctx });
  }

  private async execFork(
    d: RouteDecision,
    clean: string,
    ctx: RouteCtx,
  ) {
    const tid = d.taskId;
    if (!tid || !this.deps.getTasks().some((t) => t.id === tid && !t.deleted)) {
      this.reportRemote(ctx.remote, { status: "immediate", kind: "failed", message: "目标会话不存在，无法分叉，请换一条会话或直接说需求新建。" });
      this.patchChannel(ctx, { phase: "confirm", decision: { ...d, action: "clarify", autoExecute: false, blockReason: "target_missing" } });
      return;
    }
    const name = d.taskName || `${clean.slice(0, 24)}（分叉）`;
    let forkedId: string | null;
    try {
      forkedId = await this.deps.forkTask(tid, name);
    } catch (err) {
      this.reportRemote(ctx.remote, { status: "immediate", kind: "failed", targetTaskId: tid, message: `分叉会话异常：${String(err)}`.slice(0, 180) });
      this.patchChannel(ctx, { phase: "error", lastMessage: String(err), lastTone: "error" });
      return;
    }
    if (!forkedId) {
      this.reportRemote(ctx.remote, { status: "immediate", kind: "failed", targetTaskId: tid, message: "分叉会话失败（worktree 或无会话 id 的任务不支持直接分叉），可直接重发需求走普通会话。" });
      this.patchChannel(ctx, { phase: "error", lastMessage: "分叉会话失败（worktree 或无会话 id 的任务不支持直接分叉）。", lastTone: "error" });
      return;
    }
    this.afterSuccess({ requestId: d.requestId, action: "fork", result: "created", projectId: d.projectId ?? "", taskId: forkedId, ctx });
    if (clean) {
      const pid = d.projectId ?? this.deps.getProjects()[0]?.id ?? "";
      const pos = this.enqueueItem({ requestId: d.requestId, prompt: clean, taskId: forkedId, projectId: pid, channel: ctx.channel, remote: ctx.remote });
      this.reportRemote(ctx.remote, { status: "queued", targetTaskId: forkedId, projectId: pid, queuePosition: pos, message: "已分叉新会话并排队等待就绪" });
      this.notifyChannel(ctx, "已分叉新会话，需求将在会话就绪后自动发送。", "info");
    }
  }

  private async execTarget(
    tid: string,
    d: RouteDecision,
    clean: string,
    ctx: RouteCtx,
    modelIdOverride?: string,
  ): Promise<void> {
    const startedAt = this.timing.now();
    const fresh = this.deps.getTasks().find((t) => t.id === tid);
    const kind = classifyTargetForContinue(fresh);

    // 用户显式指定模型时，不在运行中 PTY 硬切模型（也不往 input_required 会话强贴）：改用指定模型新建任务执行
    if (modelIdOverride && kind !== "resume" && kind !== "unavailable") {
      await this.execCreateNew({ ...d, action: "create_new", taskId: undefined }, clean, ctx, modelIdOverride);
      return;
    }

    if (kind === "resume") {
      if (!fresh) return;
      const modelId = modelIdOverride ?? resolveModelIdForDispatch(d, this.deps.getModelPolicy());
      let ok: boolean;
      try {
        ok = await this.deps.resumeWithPrompt(fresh, clean, modelId, ctx.channel);
      } catch {
        ok = false;
      }
      if (!ok) {
        if (ctx.errorOut) ctx.errorOut.error = "未发送：唤醒该会话失败（窗口隐藏或终端未就绪），请打开该会话后重发。";
        this.reportRemote(ctx.remote, { status: "immediate", kind: "failed", targetTaskId: tid, projectId: fresh.projectId, message: "唤醒旧会话失败，请在桌面打开该会话手动点「恢复」后重试。" });
        await this.safeRecord({ requestId: d.requestId, action: "resume_inactive", result: "failed", targetTaskId: tid, targetProjectId: fresh.projectId, durationMs: this.timing.now() - startedAt, error: "恢复会话失败" });
        this.patchChannel(ctx, { phase: "error", lastMessage: "唤醒会话失败，请打开该会话后手动点「恢复」。", lastTone: "error" });
        this.notifyChannel(ctx, "唤醒会话失败，请手动恢复重试。", "error");
        return;
      }
      this.reportRemote(ctx.remote, { status: "sent", targetTaskId: tid, projectId: fresh.projectId, message: "已唤醒会话并开始处理" });
      this.emitActivity({ kind: "waiting_reply", requestId: d.requestId, prompt: clean, taskId: tid, projectId: fresh.projectId, taskLabel: fresh.name || this.taskLabel(tid) });
      this.afterSuccess({ requestId: d.requestId, action: "resume_inactive", result: "resumed_with_prompt", durationMs: this.timing.now() - startedAt, projectId: fresh.projectId, taskId: tid, ctx });
      return;
    }

    if (kind === "send") {
      const r = await this.deliverPasteNow(fresh!, clean, ctx.channel);
      if (r.result !== "sent") {
        if (ctx.errorOut) ctx.errorOut.error = "未发送：写入前该会话弹出权限/提问菜单，为避免误选未写入终端，请处理后再发。";
        this.reportRemote(ctx.remote, { status: "immediate", kind: "input_required", targetTaskId: tid, projectId: fresh!.projectId, message: `目标会话「${this.taskLabel(tid)}」正在等待权限确认或回答，为避免误选菜单本条暂未写入。` });
        await this.safeRecord({ requestId: d.requestId, action: "continue_active", result: r.result, targetTaskId: tid, targetProjectId: fresh!.projectId, durationMs: this.timing.now() - startedAt });
        this.patchChannel(ctx, {
          phase: "confirm",
          decision: { ...d, action: "continue_active", taskId: tid, autoExecute: false, blockReason: "target_input_required" },
          lastMessage: describeBlockReason("target_input_required"),
          lastTone: "warning",
        });
        this.notifyChannel(ctx, "目标会话正在等待权限确认，未自动提交。", "warning");
        return;
      }
      this.reportRemote(ctx.remote, { status: "sent", targetTaskId: tid, projectId: fresh!.projectId, message: "已发送到会话" });
      this.emitActivity({ kind: "delivered", requestId: d.requestId, prompt: clean, taskId: tid, projectId: fresh!.projectId, taskLabel: fresh!.name || this.taskLabel(tid) });
      this.afterSuccess({ requestId: d.requestId, action: "continue_active", result: "sent", durationMs: this.timing.now() - startedAt, projectId: fresh!.projectId, taskId: tid, ctx });
      return;
    }

    if (kind === "queue") {
      const pos = this.enqueueItem({ requestId: d.requestId, prompt: clean, taskId: tid, projectId: fresh!.projectId, channel: ctx.channel, remote: ctx.remote });
      await this.safeRecord({ requestId: d.requestId, action: "continue_active", result: "queued", targetTaskId: tid, targetProjectId: fresh!.projectId, queuePosition: pos, durationMs: this.timing.now() - startedAt });
      const title = this.taskLabel(tid);
      this.patchChannel(ctx, { phase: "done", lastMessage: `已加入排队（第 ${pos} 位），目标会话空闲后自动发送。`, lastTone: "info" });
      if (ctx.channel === "desktop") {
        this.showBanner({ kind: "goTo", requestId: d.requestId, projectId: fresh!.projectId, taskId: tid, title, note: `已排队（第 ${pos} 位）` }, 8000);
      }
      this.reportRemote(ctx.remote, { status: "queued", targetTaskId: tid, projectId: fresh!.projectId, queuePosition: pos, message: "已加入排队" });
      this.notifyChannel(ctx, `已加入排队（第 ${pos} 位），会话空闲后自动发送。`, "info");
      return;
    }

    if (kind === "input_required" || kind === "need_reconnect") {
      if (ctx.errorOut) {
        ctx.errorOut.error =
          kind === "input_required"
            ? "未发送：目标会话正在等你确认权限或回答问题，处理后再发即可。"
            : "未发送：目标会话终端断开但进程仍在运行，请先重连后再发。";
      }
      this.reportRemote(ctx.remote, {
        status: "immediate",
        kind: kind === "input_required" ? "input_required" : "need_reconnect",
        targetTaskId: tid,
        projectId: fresh?.projectId,
        message: kind === "input_required"
          ? `目标会话「${this.taskLabel(tid)}」正在等你确认权限或回答问题，未自动写入。`
          : `目标会话「${this.taskLabel(tid)}」终端断开但进程仍在运行，请先在桌面重连后再发。`,
      });
      const result = kind === "input_required" ? "blocked_input_required" : "need_reconnect";
      const block = kind === "input_required" ? "target_input_required" : "process_alive";
      await this.safeRecord({ requestId: d.requestId, action: "continue_active", result, targetTaskId: tid, targetProjectId: fresh?.projectId });
      this.patchChannel(ctx, {
        phase: "confirm",
        decision: { ...d, action: "continue_active", taskId: tid, autoExecute: false, blockReason: block },
        lastMessage: describeBlockReason(block),
        lastTone: "warning",
      });
      this.notifyChannel(ctx, describeBlockReason(block), "warning");
      return;
    }

    if (ctx.errorOut) ctx.errorOut.error = "未发送：目标会话不存在或已取消。";
    this.reportRemote(ctx.remote, { status: "immediate", kind: "failed", targetTaskId: tid, message: "目标会话不存在或已取消，未能发送，请换会话或重发需求。" });
    await this.safeRecord({ requestId: d.requestId, action: "continue_active", result: "failed", targetTaskId: tid, error: "目标会话不存在或已取消" });
    this.patchChannel(ctx, { phase: "confirm", decision: { ...d, action: "clarify", autoExecute: false, blockReason: "target_missing" }, lastMessage: "目标会话不存在或已取消。", lastTone: "warning" });
  }

  private async deliverPasteNow(task: Task, clean: string, channel = "desktop"): Promise<{ result: "sent" | "blocked_input_required" }> {
    const okPaste = await this.deps.sendInput(task.id, buildBracketedPaste(clean));
    if (!okPaste) return { result: "blocked_input_required" };
    await this.timing.sleep(PASTE_ENTER_DELAY_MS);
    const nowTask = this.deps.getTasks().find((t) => t.id === task.id);
    if (!nowTask || nowTask.status === "input_required") {
      // 粘贴与回车之间目标弹出权限确认：绝不代按回车！
      return { result: "blocked_input_required" };
    }
    await this.deps.sendInput(task.id, "\r");
    if (channel === "desktop" && task.status === "awaiting_review") this.deps.markTaskRead(task.id);
    return { result: "sent" };
  }

  private afterSuccess(opts: {
    requestId: string;
    action: RouteDecision["action"];
    result: string;
    durationMs?: number;
    projectId: string;
    taskId: string;
    ctx: RouteCtx;
  }) {
    const { ctx, projectId, taskId } = opts;
    const gate = ctx.quiet
      ? { jump: false, blockedReason: undefined }
      : ctx.userConfirmed
      ? { jump: ctx.channel === "desktop", blockedReason: ctx.channel === "desktop" ? undefined : "auto_jump_disabled" as const }
      : evaluateAutoJump({
          enabled: this.deps.isAutoJumpEnabled(),
          startUserEpoch: ctx.startEpoch,
          currentUserEpoch: this.deps.getUserNavEpoch(),
          windowVisible: this.deps.isWindowVisible(),
          channel: ctx.channel,
        });
    void this.safeRecord({
      requestId: opts.requestId,
      action: opts.action,
      result: opts.result,
      targetTaskId: taskId,
      targetProjectId: projectId,
      durationMs: opts.durationMs,
      navigated: gate.jump,
      ...(gate.jump || ctx.quiet ? {} : { blockedReason: gate.blockedReason ?? "auto_jump_disabled" }),
    });
    if (ctx.quiet) {
      if (ctx.channel === "desktop") {
        this.patch({ phase: "idle", decision: null, lastMessage: `已交给「${this.taskLabel(taskId)}」继续处理`, lastTone: "info" });
      }
      return;
    }
    if (ctx.channel !== "desktop") {
      // 非桌面通道（如飞书）：不跳屏、不 restoreView、不弹 goTo banner、不改桌面弹窗状态
      return;
    }
    const title = this.taskLabel(taskId);
    if (gate.jump) {
      this.deps.navigateToTask(projectId, taskId);
      this.patchChannel(ctx, { phase: "done", lastMessage: `已跳转到「${title}」` });
      this.showBanner({ kind: "jumped", requestId: opts.requestId, projectId, taskId, title, prevView: ctx.prevView });
    } else {
      this.deps.restoreView(ctx.prevView);
      this.patchChannel(ctx, { phase: "done", lastMessage: `已派发到「${title}」（未自动跳转，点下方「前往」查看）` });
      this.showBanner({ kind: "goTo", requestId: opts.requestId, projectId, taskId, title }, 8000);
    }
  }

  private enqueueItem(input: { requestId: string; prompt: string; taskId: string; projectId: string; channel?: string; remote?: RemoteExecContext }): number {
    this.itemSeq += 1;
    const item: QueuedDispatchItem = {
      id: `q-${this.timing.now()}-${this.itemSeq}`,
      requestId: input.requestId,
      prompt: input.prompt,
      taskId: input.taskId,
      projectId: input.projectId,
      queuedAt: this.timing.now(),
      label: this.taskLabel(input.taskId),
      channel: input.channel ?? "desktop",
      ...(input.remote ? { remote: input.remote } : {}),
    };
    this.patch({ queue: [...this.snap.queue, item] });
    this.emitActivity({ kind: "queued", requestId: input.requestId, prompt: input.prompt, taskId: input.taskId, projectId: input.projectId, taskLabel: item.label });
    return this.snap.queue.filter((q) => q.taskId === input.taskId).length;
  }

  onTasksChanged(tasks: Task[]) {
    if (this.disposed) return;
    const now = this.timing.now();
    const expired = new Set(this.snap.queue.filter((q) => now - q.queuedAt > QUEUE_MAX_AGE_MS).map((q) => q.id));
    const deadTaskIds = new Set<string>();
    for (const item of this.snap.queue) {
      if (expired.has(item.id)) continue;
      const t = tasks.find((x) => x.id === item.taskId);
      const canWakeDone = Boolean(t && t.status === "done" && (t.claudeSessionId || t.claudeSessionPath));
      if (!t || t.deleted || t.status === "cancelled" || t.status === "failed" || (t.status === "done" && !canWakeDone) || (t.status === "interrupted" && !t.processAlive)) {
        deadTaskIds.add(item.taskId);
      }
    }
    if (expired.size || deadTaskIds.size) {
      const removed = this.snap.queue.filter((q) => expired.has(q.id) || deadTaskIds.has(q.taskId));
      for (const item of removed) {
        void this.safeRecord({ requestId: item.requestId, action: "continue_active", result: "failed", targetTaskId: item.taskId, targetProjectId: item.projectId, error: expired.has(item.id) ? "排队超时未执行" : "排队目标会话已结束或退出" });
        this.reportRemote(item.remote, {
          status: "immediate",
          kind: "cancelled",
          targetTaskId: item.taskId,
          projectId: item.projectId,
          message: expired.has(item.id) ? `排队等待超时，发给「${item.label}」的这条消息未能自动发送，请重发一次。` : `目标会话「${item.label}」已结束或取消，这条排队消息未发送。`,
        });
      }
      this.patch({ queue: this.snap.queue.filter((q) => !expired.has(q.id) && !deadTaskIds.has(q.taskId)), queueNote: "部分排队消息因目标会话结束或超时已取消。" });
      if (removed.some((q) => (q.channel ?? "desktop") === "desktop")) {
        this.deps.notify("部分排队消息因目标会话结束或超时未能发送。", "warning");
      }
    }

    const taskIds = [...new Set(this.snap.queue.map((q) => q.taskId))];
    for (const tid of taskIds) {
      const t = tasks.find((x) => x.id === tid);
      if (!t) continue;
      if (t.status === "input_required") {
        if (this.snap.queueNote !== "目标会话正在等待权限/提问确认，排队已暂停，处理后会继续。") {
          this.patch({ queueNote: "目标会话正在等待权限/提问确认，排队已暂停，处理后会继续。" });
        }
        continue;
      }
      if (t.status === "interrupted" && t.processAlive) continue;
      const latchAt = this.latches.get(tid);
      if (latchAt !== undefined) {
        const sawBusy = t.status === "running" || t.status === "pending";
        if (sawBusy || now - latchAt > DRAIN_LATCH_TIMEOUT_MS) {
          this.releaseLatch(tid);
        } else {
          continue;
        }
      }
      if (this.draining.has(tid)) continue;
      // 空闲自动休眠导致进程已正常退出（done 且有 session id）：队列项不丢，自动 resume 唤醒续发队首消息
      if (t.status === "done" && (t.claudeSessionId || t.claudeSessionPath)) {
        this.startResumeDrainOne(tid);
        continue;
      }
      if (t.status !== "idle" && t.status !== "awaiting_review") continue;
      this.startDrainOne(tid);
    }
    if (taskIds.length === 0 && this.snap.queueNote && this.snap.queue.length === 0) {
      this.patch({ queueNote: null });
    }
  }

  private releaseLatch(tid: string) {
    this.latches.delete(tid);
    const timer = this.latchTimers.get(tid);
    if (timer !== undefined) {
      this.timing.cancelScheduled(timer);
      this.latchTimers.delete(tid);
    }
  }

  private startResumeDrainOne(tid: string) {
    this.draining.add(tid);
    void (async () => {
      try {
        await this.runOnTaskChain(tid, async () => {
          const current = this.deps.getTasks().find((t) => t.id === tid);
          if (!current || current.status !== "done") return;
          const item = this.snap.queue.find((q) => q.taskId === tid);
          if (!item) return;
          this.patch({ queue: this.snap.queue.filter((q) => q.id !== item.id) });
          const startedAt = this.timing.now();
          const ok = await this.deps.resumeWithPrompt(current, item.prompt, undefined, item.channel ?? "desktop").then(Boolean, () => false);
          if (ok) this.emitActivity({ kind: "waiting_reply", requestId: item.requestId, prompt: item.prompt, taskId: tid, projectId: item.projectId, taskLabel: item.label });
          if (ok) {
            this.reportRemote(item.remote, { status: "sent", targetTaskId: tid, projectId: item.projectId, message: "已唤醒休眠会话并继续处理" });
          } else {
            this.reportRemote(item.remote, { status: "immediate", kind: "failed", targetTaskId: tid, projectId: item.projectId, message: `唤醒休眠会话「${item.label}」失败，这条排队消息未能发送，请在桌面点「恢复」或稍后重发。` });
          }
          this.latches.set(tid, this.timing.now());
          const timer = this.timing.schedule(() => {
            this.latchTimers.delete(tid);
            this.latches.delete(tid);
            this.onTasksChanged(this.deps.getTasks());
          }, DRAIN_LATCH_TIMEOUT_MS);
          this.latchTimers.set(tid, timer);
          await this.safeRecord({
            requestId: item.requestId,
            action: "resume_inactive",
            result: ok ? "resumed_with_prompt" : "failed",
            targetTaskId: tid,
            targetProjectId: item.projectId,
            durationMs: this.timing.now() - startedAt,
          });
          if ((item.channel ?? "desktop") === "desktop") {
            this.deps.notify(
              ok ? `会话已自动休眠退出，已唤醒并继续处理排队消息：「${item.label}」` : `唤醒休眠会话失败，一条排队消息未发送`,
              ok ? "success" : "warning",
            );
          }
        });
      } finally {
        this.draining.delete(tid);
      }
    })();
  }

  private startDrainOne(tid: string) {
    this.draining.add(tid);
    void (async () => {
      try {
        await this.runOnTaskChain(tid, async () => {
          const current = this.deps.getTasks().find((t) => t.id === tid);
          if (!current || classifyTargetForContinue(current) !== "send") return;
          const item = this.snap.queue.find((q) => q.taskId === tid);
          if (!item) return;
          this.patch({ queue: this.snap.queue.filter((q) => q.id !== item.id) });
          const startedAt = this.timing.now();
          const r = await this.deliverPasteNow(current, item.prompt, item.channel ?? "desktop");
          this.emitActivity({ kind: "delivered", requestId: item.requestId, prompt: item.prompt, taskId: tid, projectId: item.projectId, taskLabel: item.label });
          if (r.result === "sent") {
            this.reportRemote(item.remote, { status: "sent", targetTaskId: tid, projectId: item.projectId, message: "排队消息已发送到会话" });
          } else {
            this.reportRemote(item.remote, { status: "immediate", kind: "input_required", targetTaskId: tid, projectId: item.projectId, message: `排队消息排空时「${item.label}」弹出了权限/提问确认，本条未写入；请先回复「允许」或「拒绝」处理权限后重发。` });
          }
          this.latches.set(tid, this.timing.now());
          const timer = this.timing.schedule(() => {
            this.latchTimers.delete(tid);
            this.latches.delete(tid);
            this.onTasksChanged(this.deps.getTasks());
          }, DRAIN_LATCH_TIMEOUT_MS);
          this.latchTimers.set(tid, timer);
          await this.safeRecord({ requestId: item.requestId, action: "continue_active", result: r.result, targetTaskId: tid, targetProjectId: item.projectId, durationMs: this.timing.now() - startedAt });
          // 排队排空不自动跳屏（避免几分钟后用户看别的东西时被拽走），只温和提示。
          if ((item.channel ?? "desktop") === "desktop") this.deps.notify(`排队消息已发送到「${item.label}」`, r.result === "sent" ? "success" : "warning");
        });
      } finally {
        this.draining.delete(tid);
      }
    })();
  }
}
