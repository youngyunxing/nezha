import type { SessionUsage, Task, CollabPlan, CollabReview, CollabRunRecord, CollabPendingSteer, Project } from "../types";
import { taskSessionPath } from "../types";
import {
  buildExecutorPrompt,
  buildFixPrompt,
  buildReviewerInvokeInput,
  buildUserFollowUpPrompt,
  buildSteerPromptForWorker,
  sanitizeSteerActionsJs,
  buildWorkerPrompt,
  buildAutoContinuePrompt,
  computeEffectivePassJs,
  decideAfterReview,
  evaluateExecutorTurn,
  isUserManualPause,
  formatLiveTurnStatusNote,
  isCollabActiveStage,
  pickCollabRunForRemoteSteer,
  isProgressChanged,
  makeInitialRunRecord,
  recoverInterruptedRun,
  resolveParallelAllowedJs,
  resolveResumeStage,
  sanitizeRunLimitsJs,
  STALL_NO_PROGRESS_MS,
  INPUT_REQUIRED_GRACE_MS,
  buildQuestionWaitReason,
  isQuestionWaitPauseReason,
  parseCollabSessionControlIntent,
  reviewFindingsFingerprint,
  type ProgressSnapshot,
  type TurnEvalState,
} from "./collabLogic";
import type { CollabRunLimits } from "../types";

export interface CollabStartConfig {
  projectId: string;
  objective: string;
  originalPrompt: string;
  difficulty?: number | null;
  limits: Partial<CollabRunLimits>;
  parallelWorkers: boolean;
  verifyCommand?: string | null;
  allowVerify: boolean;
  modelId?: string | null;
  permissionMode: string;
}

export interface CollabRunnerIO {
  runPlanner(args: { runId: string; objective: string; projectRoot: string; maxSubtasks: number }): Promise<CollabPlan>;
  runReviewer(args: {
    runId: string;
    executorModelId: string | null;
    input: Record<string, unknown>;
  }): Promise<CollabReview>;
  getSessionUsage(sessionPath: string, projectPath: string): Promise<SessionUsage>;
  /** 可选：采样各执行器会话 JSONL 字节/mtime（实质进展看门狗信号；测试可不注入） */
  getTaskProgressSignals?(taskIds: string[]): Promise<Array<{ taskId: string; sessionBytes: number; sessionMtimeMs: number }>>;
  steerDecide?(args: {
    runId: string;
    objective: string;
    instruction: string;
    planSummary: string;
    projectRoot: string;
    workers: Array<{ taskId: string; name: string; status: string; latestReplyExcerpt: string }>;
    allowedTaskIds: string[];
  }): Promise<{ replyToUser: string; actions: Array<{ targetTaskId: string; instruction: string; urgency: string }> }>;
  saveRun(run: CollabRunRecord): Promise<void>;
}

export interface SteerPumpSummary {
  delivered: string[];
  waiting: string[];
  blocked: string[];
  failed: string[];
}

export interface CollabRunnerCallbacks {
  getTasks(): Task[];
  getProjects(): Project[];
  submitNewTask(input: {
    projectId: string;
    prompt: string;
    name?: string;
    modelId?: string | null;
    launchMode: "local" | "worktree";
    permissionMode: string;
    collabRunId?: string;
    collabRole?: "executor" | "worker";
  }): Promise<string | null>;
  resumeTaskWithPrompt(task: Task, prompt: string): Promise<boolean>;
  /** 可选：给用户追加要求用——活 PTY 安全粘贴、死进程 resume；未注入时回落 resumeTaskWithPrompt。 */
  sendFollowUpToExecutor?(task: Task, prompt: string): Promise<boolean>;
  interruptTask?(task: Task): Promise<void>;
  getLatestReplyExcerpt?(task: Task): Promise<string>;
  /** 可选：真正需要本人确认/处理的例外（连续重试失败、自愈无效、等权限确认）主动通知（推送微信/飞书） */
  notifyHumanNeeded?(reason: string, objective: string): void;
  cancelTask(task: Task): Promise<void>;
  /** 协同结束时把并行 worktree 改动自动原子合入主工作区（不 commit、不动 HEAD） */
  mergeWorktreesToWorkspace?: (args: { projectId: string; taskIds: string[] }) => Promise<{ summary: string }>;
}

export interface CollabRunnerClock {
  now(): number;
  sleep(ms: number): Promise<void>;
}

export function defaultCollabClock(): CollabRunnerClock {
  return {
    now: () => Date.now(),
    sleep: (ms) => new Promise<void>((resolve) => setTimeout(resolve, ms)),
  };
}

function errText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function isActiveStatus(status: string): boolean {
  return status === "pending" || status === "running" || status === "idle" || status === "input_required" || status === "awaiting_review";
}

/**
 * 有界协同状态机（纯 TS，不依赖 React 生命周期；通过注入 clock/IO 可在 Vitest 中确定性地模拟完整流程）。
 * 并发护栏：
 * - 每个活跃循环持有唯一 `ctrl` Symbol，每次 await 之后先校验 `ctrlMap.get(runId) === ctrl` 才写状态，旧循环绝不污染新循环；
 * - 落盘写按 runId 串行成 Promise 链，旧快照绝不会覆盖新快照；
 * - 只在用户显式「取消协同」时调 `cancelTask`，预算暂停与「按当前进度结束」绝不杀任务现场。
 */
export class CollabRunner {
  private runs: CollabRunRecord[] = [];
  private listeners = new Set<() => void>();
  private ctrlMap = new Map<string, symbol>();
  private tokensByTask = new Map<string, Map<string, number>>();
  private persistChains = new Map<string, Promise<void>>();
  private mergeTriggeredRuns = new Set<string>();
  private steerChains = new Map<string, Promise<unknown>>();
  private steerPumpChains = new Map<string, Promise<SteerPumpSummary>>();
  private steerSweepActive = new Set<string>();
  private steerDeliveryRetries = new Map<string, number>();
  private autoFailCounts = new Map<string, number>();
  private stallNudgeCounts = new Map<string, number>();
  private humanNotifiedKeys = new Set<string>();
  private humanWatchActive = new Set<string>();
  /** 说话取消协同的内存二级确认（runId → 过期时间戳 ms，1 分钟内有效；发其他话或暂停/结束会自动作废） */
  private pendingCancelConfirm = new Map<string, number>();

  constructor(
    private io: CollabRunnerIO,
    private callbacks: CollabRunnerCallbacks,
    private clock: CollabRunnerClock = defaultCollabClock(),
  ) {}

  readonly subscribe = (fn: () => void): (() => void) => {
    this.listeners.add(fn);
    return () => {
      this.listeners.delete(fn);
    };
  };

  readonly getSnapshot = (): CollabRunRecord[] => this.runs;

  getRun(runId: string): CollabRunRecord | undefined {
    return this.runs.find((r) => r.runId === runId);
  }

  private emit(next: CollabRunRecord[]) {
    this.runs = next;
    for (const fn of this.listeners) fn();
  }

  private schedulePersist(run: CollabRunRecord) {
    const prev = this.persistChains.get(run.runId) ?? Promise.resolve();
    const next = prev
      .catch(() => {})
      .then(() => this.io.saveRun(run))
      .then(() => undefined)
      .catch(() => {});
    this.persistChains.set(run.runId, next);
  }

  async flushPersistence(): Promise<void> {
    await Promise.all(Array.from(this.persistChains.values()));
  }

  private isCurrent(runId: string, ctrl: symbol): boolean {
    return this.ctrlMap.get(runId) === ctrl;
  }

  private patch(runId: string, ctrl: symbol | null, updater: (r: CollabRunRecord) => CollabRunRecord): CollabRunRecord | null {
    if (ctrl !== null && !this.isCurrent(runId, ctrl)) return null;
    const idx = this.runs.findIndex((r) => r.runId === runId);
    if (idx < 0) return null;
    const updated: CollabRunRecord = { ...updater(this.runs[idx]), updatedAt: this.clock.now() };
    const next = this.runs.slice();
    next[idx] = updated;
    this.emit(next);
    this.schedulePersist(updated);
    return updated;
  }

  /** 仅内存实时刷新（如 1.5s 心跳文案）：触发 UI 刷新但不改 updatedAt 排序、不写盘，避免每秒刷磁盘。 */
  private patchLive(runId: string, ctrl: symbol | null, updater: (r: CollabRunRecord) => CollabRunRecord): void {
    if (ctrl !== null && !this.isCurrent(runId, ctrl)) return;
    const idx = this.runs.findIndex((r) => r.runId === runId);
    if (idx < 0) return;
    const next = this.runs.slice();
    next[idx] = updater(this.runs[idx]);
    this.emit(next);
  }

  /** 页面启动加载历史：原进行中或旧非手动暂停（预算/超时/看门狗）自动断点恢复（2026-12-26 拍板无需点「继续」）；仅用户手动暂停保持暂停。 */
  hydrate(records: CollabRunRecord[]): CollabRunRecord[] {
    const now = this.clock.now();
    const recovered = records.map((r) => recoverInterruptedRun(r, now));
    this.emit([...recovered]);
    recovered.forEach((r, i) => {
      if (r !== records[i]) this.schedulePersist(r);
    });

    const autoIds: string[] = [];
    for (const r of records) {
      if (r.stage === "cancelled" || r.stage === "done") continue;
      if (r.stage === "paused_budget" && isUserManualPause(r.budgetPauseReason)) continue;
      const wasActive = isCollabActiveStage(r.stage);
      const wasAutoPaused = r.stage === "paused_budget";
      if (wasActive || wasAutoPaused) autoIds.push(r.runId);
    }
    if (autoIds.length > 0) {
      void (async () => {
        await this.clock.sleep(300);
        for (const id of autoIds) {
          this.resumeRun(id, { auto: true });
        }
      })();
    }
    return recovered;
  }

  startRun(config: CollabStartConfig): string {
    const runId = `run_${Math.random().toString(16).slice(2, 12)}${Date.now().toString(36).slice(-4)}`;
    const limits = sanitizeRunLimitsJs(config.limits);
    const run = makeInitialRunRecord(
      {
        runId,
        projectId: config.projectId,
        objective: config.objective.trim(),
        originalPrompt: config.originalPrompt,
        difficulty: config.difficulty ?? null,
        limits,
        parallelWorkers: config.parallelWorkers,
        verifyCommand: config.verifyCommand ?? null,
        allowVerify: config.allowVerify,
        modelId: config.modelId ?? null,
        permissionMode: config.permissionMode,
      },
      this.clock.now(),
    );
    const ctrl = Symbol(runId);
    this.ctrlMap.set(runId, ctrl);
    this.tokensByTask.set(runId, new Map());
    this.emit([run, ...this.runs.filter((r) => r.runId !== runId)]);
    this.schedulePersist(run);
    this.appendSteerMessage(
      runId,
      "hub",
      `我是这条协同的总入口负责人，已接手你的需求：「${run.objective.slice(0, 80)}${run.objective.length > 80 ? "…" : ""}」。\n接下来我会自动完成规划、派活、执行、独立审查、修复迭代到合并收尾；子 Agent 谁做完了、交付了什么、谁卡住了需要你拍板，我都会在这里向你汇报，平时你不用盯着。`,
    );
    void this.stepRun(runId, ctrl).catch((e) => {
      this.failRun(runId, ctrl, `协同编排异常：${errText(e)}`);
    });
    return runId;
  }

  async cancelRun(runId: string): Promise<void> {
    this.ctrlMap.delete(runId);
    const run = this.getRun(runId);
    if (!run) return;
    const ids = new Set<string>([...run.workerTaskIds, ...(run.executorTaskId ? [run.executorTaskId] : [])]);
    const tasks = this.callbacks.getTasks().filter((t) => ids.has(t.id) && isActiveStatus(t.status));
    for (const t of tasks) {
      try {
        await this.callbacks.cancelTask(t);
      } catch {
        /* 单个取消失败不阻塞标记取消 */
      }
    }
    this.patch(runId, null, (cur) => ({
      ...cur,
      stage: "cancelled",
      statusNote: "用户已取消协同（已请求终止仍在运行的协同任务）",
      budgetPauseReason: null,
    }));
  }

  /** 保留现场结束编排（不杀 Executor/Worker 任务）；并行 worktree 改动照常自动合入主工作区（不 commit）。 */
  finishRunNow(runId: string): void {
    this.ctrlMap.delete(runId);
    this.patch(runId, null, (cur) => ({
      ...cur,
      stage: "done",
      statusNote: "用户选择保留现场并结束编排；已有改动、计划与审查结果均保留",
      budgetPauseReason: null,
    }));
    this.triggerAutoMerge(runId);
  }

  private triggerAutoMerge(runId: string): void {
    if (this.mergeTriggeredRuns.has(runId)) return;
    const cb = this.callbacks.mergeWorktreesToWorkspace;
    if (!cb) return;
    const run = this.getRun(runId);
    if (!run || !run.parallelWorkers || run.workerTaskIds.length === 0) return;
    this.mergeTriggeredRuns.add(runId);
    void (async () => {
      try {
        const res = await cb({ projectId: run.projectId, taskIds: run.workerTaskIds });
        if (!res.summary) return;
        if (this.getRun(runId)?.stage !== "done") return;
        this.patch(runId, null, (cur) =>
          cur.stage === "done" ? { ...cur, statusNote: `${cur.statusNote}。${res.summary}` } : cur,
        );
        this.appendSteerMessage(runId, "hub", `📦 代码合并结果汇报：${res.summary}`);
      } catch (e) {
        if (this.getRun(runId)?.stage !== "done") return;
        const err = errText(e).slice(0, 120);
        this.patch(runId, null, (cur) =>
          cur.stage === "done"
            ? { ...cur, statusNote: `${cur.statusNote}。自动合入主工作区未完成：${err}（原 worktree 已保留，可稍后说「提交」重试）` }
            : cur,
        );
      }
    })();
  }

  resumeRun(runId: string, opts?: { skipPlanner?: boolean; auto?: boolean }): boolean {
    const cur = this.getRun(runId);
    if (!cur) return false;
    if (opts?.auto && cur.stage === "paused_budget" && isUserManualPause(cur.budgetPauseReason)) return false;
    // 已有活跃执行循环则不重复起第二个循环（防双循环竞态）
    if (isCollabActiveStage(cur.stage) && this.ctrlMap.has(runId)) return true;
    if (cur.stage !== "paused_budget" && cur.stage !== "failed" && cur.stage !== "done") return false;

    // 每次从暂停/失败恢复都重置该 run 的「需人工确认已推送」去重键与自愈计数：本次人工处理完再出新问题时仍能再次收到微信/飞书提醒，并重新获得完整自动恢复预算
    for (const k of Array.from(this.humanNotifiedKeys)) {
      if (k.startsWith(`${runId}:`)) this.humanNotifiedKeys.delete(k);
    }
    for (const k of Array.from(this.autoFailCounts.keys())) {
      if (k.startsWith(`${runId}:`)) this.autoFailCounts.delete(k);
    }

    const now = this.clock.now();
    const ctrl = Symbol(`${runId}-resume`);
    this.ctrlMap.set(runId, ctrl);

    // 预算不限：不再因预算调 limits；仅把旧记录过小的 maxFixRounds（1/2）抬到至少 10 支持自动持续修复
    const limits = sanitizeRunLimitsJs({ ...cur.limits, maxFixRounds: Math.max(cur.limits.maxFixRounds, 10) });
    let nextStage = resolveResumeStage(cur);
    if (opts?.skipPlanner && !cur.plan) nextStage = "executing";

    this.patch(
      runId,
      null,
      (r) => ({
        ...r,
        limits,
        stage: nextStage,
        budgetWindowStartedAt: r.budgetWindowStartedAt || r.startedAt,
        budgetPauseReason: null,
        pausedFromStage: null,
        error: null,
        statusNote: opts?.skipPlanner
          ? "跳过 Planner，直接进入 Executor 执行"
          : opts?.auto
            ? "已自动从断点恢复（无需确认），持续执行中…"
            : `从「${cur.pausedFromStage ?? cur.stage}」恢复执行`,
        stageStartedAt:
          opts?.auto
            ? now
            : nextStage === "executing" && cur.pausedFromStage === "executing" && cur.executorTaskId
              ? r.stageStartedAt
              : now,
      }),
    );
    void this.stepRun(runId, ctrl).catch((e) => this.failRun(runId, ctrl, `恢复编排异常：${errText(e)}`));
    return true;
  }

  /**
   * 用户在非自动推进阶段（暂停/失败/完成/取消）追加一句话要求，发给 Executor 继续新一轮并照常走 Reviewer。
   * 保护：活跃推进中拒绝；input_required 权限菜单绝不写 PTY；并行多 worker 不做单点写入（让用户进对应窗口续聊）。
   */
  async submitUserFollowUp(runId: string, instruction: string): Promise<{ ok: boolean; error?: string }> {
    const cleanIns = instruction.trim();
    if (!cleanIns) return { ok: false, error: "请先填写要补充的要求。" };
    const cur = this.getRun(runId);
    if (!cur) return { ok: false, error: "找不到这条协同记录。" };
    if (isCollabActiveStage(cur.stage)) {
      return { ok: false, error: "协同正在自动推进中；想调整方向请直接用「对协同总入口说」，总控会自动把指令下发给对应子 Agent。" };
    }
    if (cur.parallelWorkers && cur.workerTaskIds.length > 1) {
      return { ok: false, error: "并行多子任务请点上方对应子任务芯片进入各自会话窗口补充要求，避免一条指令同时改多个 worktree。" };
    }
    const targetId = cur.executorTaskId ?? cur.workerTaskIds[0] ?? null;
    const task = targetId ? this.callbacks.getTasks().find((t) => t.id === targetId) : undefined;
    if (!targetId || !task) {
      return { ok: false, error: "执行器会话尚未创建（可点上方继续/重试规划，或点「跳过 Planner 直接执行」先跑起来）。" };
    }
    if (task.status === "input_required") {
      return { ok: false, error: "执行器正在弹权限/提问菜单，请先点上方执行器卡片去窗口处理后再发追加要求。" };
    }
    if (task.status === "running" || task.status === "pending") {
      return { ok: false, error: "执行器当前这一轮模型输出还没停下（暂停只停了自动编排器）。请等本轮回答停下后再发追加，或到终端按 ESC 打断后再发。" };
    }

    const prompt = buildUserFollowUpPrompt(cur.objective, cleanIns);
    const sender = this.callbacks.sendFollowUpToExecutor
      ? this.callbacks.sendFollowUpToExecutor(task, prompt)
      : this.callbacks.resumeTaskWithPrompt(task, prompt);
    let ok: boolean;
    try {
      ok = await sender;
    } catch {
      ok = false;
    }
    if (!ok) {
      return { ok: false, error: "追加要求未能送达执行器（终端可能未就绪或刚弹出权限确认），请点上方执行器卡片到窗口确认后重试。" };
    }

    // 下发成功后才改状态与切新循环（下发失败保持原暂停/完成状态，绝不假跑）
    const now = this.clock.now();
    const ctrl = Symbol(`${runId}-user-followup`);
    this.ctrlMap.set(runId, ctrl);
    this.mergeTriggeredRuns.delete(runId); // 新一轮可能产生新改动；后端按 sha256 幂等跳过已合 patch
    const limits = sanitizeRunLimitsJs({ ...cur.limits, maxFixRounds: Math.max(cur.limits.maxFixRounds, 10) });
    this.patch(
      runId,
      null,
      (r) => ({
        ...r,
        limits,
        stage: "executing",
        stageStartedAt: now,
        executorStartedAt: now,
        budgetWindowStartedAt: now,
        budgetPauseReason: null,
        pausedFromStage: null,
        error: null,
        statusNote: "已收到你的追加要求并交给执行器，正在执行新一轮…",
      }),
    );
    void this.stepRun(runId, ctrl).catch((e) => this.failRun(runId, ctrl, `追加要求编排异常：${errText(e)}`));
    return { ok: true };
  }

  /** 手动暂停自动编排接管（active 阶段可用）：只停编排循环，绝不终止执行器进程或当前模型输出。 */
  pauseForUser(runId: string): boolean {
    const cur = this.getRun(runId);
    if (!cur || !isCollabActiveStage(cur.stage)) return false;
    const fromStage = cur.stage;
    this.ctrlMap.delete(runId); // 让正在 waitForTasksTurn 的旧 ctrl 下一轮判 stale 退出
    this.patch(runId, null, (r) => ({
      ...r,
      stage: "paused_budget",
      pausedFromStage: fromStage,
      budgetPauseReason: "用户手动暂停编排接管（只停了自动流程，模型/终端进程未终止；等当前输出停下后可在下方追加要求，或到窗口直接对话）",
      statusNote: "已暂停自动编排，等待你的下一步指示",
    }));
    return true;
  }

  // ── 协同总入口「对总控说话 → 总控调整子 Agent」 ──

  /** 用户向协同总入口说话：非取消阶段（含活跃推进、并行多 Worker）随时可发；同 run 串行解析。 */
  steerFromUser(runId: string, instruction: string): Promise<{ ok: boolean; error?: string; replyText?: string }> {
    const prev = (this.steerChains.get(runId) as Promise<unknown> | undefined) ?? Promise.resolve();
    const next = prev
      .catch(() => undefined)
      .then(() => this.doSteerFromUser(runId, instruction));
    this.steerChains.set(runId, next.catch(() => undefined));
    return next;
  }

  private async tryHandleSessionControlIntent(
    runId: string,
    instruction: string,
    cur: CollabRunRecord,
  ): Promise<{ ok: boolean; replyText?: string } | null> {
    const intent = parseCollabSessionControlIntent(instruction);
    if (!intent) {
      // 用户没确认取消而是继续发别的内容：自动作废待确认的取消，绝不留下隐患
      this.pendingCancelConfirm.delete(runId);
      return null;
    }

    const replyAndReturn = (replyText: string): { ok: true; replyText: string } => {
      this.appendSteerMessage(runId, "hub", replyText);
      return { ok: true, replyText };
    };

    if (intent === "request_cancel") {
      this.pendingCancelConfirm.set(runId, this.clock.now() + 60_000);
      return replyAndReturn(
        "⚠️ 取消会请求停止所有仍在运行的子 Agent 并终止本次协同（已写出的代码和文件改动不会删除）。\n确认取消请回复「确认取消」（1 分钟内有效）；想继续调整方向，直接说新要求即可。",
      );
    }

    if (intent === "confirm_cancel") {
      const exp = this.pendingCancelConfirm.get(runId);
      this.pendingCancelConfirm.delete(runId);
      if (exp === undefined || this.clock.now() > exp) {
        return replyAndReturn("当前没有待确认的取消操作，本次未执行取消。");
      }
      await this.cancelRun(runId);
      return replyAndReturn("已取消本次协同并请求停止仍在运行的子 Agent（文件与代码改动均保留未删）。");
    }

    this.pendingCancelConfirm.delete(runId);
    if (intent === "pause") {
      if (!isCollabActiveStage(cur.stage)) {
        return replyAndReturn("当前协同不在自动推进中（已暂停或已结束），无需再暂停；想继续调整直接发要求即可。");
      }
      this.pauseForUser(runId);
      return replyAndReturn("已暂停自动编排（子 Agent 进程与正在输出的内容未终止）。想继续时说「继续」或点下方「继续协同」即可。");
    }

    // finish_now：保留现场结束编排并照常触发 worktree 合入主工作区（不 commit）
    this.finishRunNow(runId);
    return replyAndReturn("已保留现场并结束自动编排，已有计划、审查记录与代码改动都保留。想继续调整随时直接跟我说。");
  }

  /** 带实时内存心跳（patchLive 只刷界面不落盘、不改 updatedAt）运行长 headless 调用，杜绝「独立审查中几分钟看着没变化」。 */
  private async runWithLiveHeartbeat<T>(
    runId: string,
    ctrl: symbol,
    expectedStage: CollabRunRecord["stage"],
    runFn: () => Promise<T>,
    makeNote: (elapsedMs: number) => string,
  ): Promise<T> {
    const startMs = this.clock.now();
    let stopped = false;
    void (async () => {
      while (!stopped && this.isCurrent(runId, ctrl)) {
        const elapsed = this.clock.now() - startMs;
        this.patchLive(runId, ctrl, (cur) => (cur.stage === expectedStage ? { ...cur, statusNote: makeNote(elapsed) } : cur));
        if (stopped) break;
        await this.clock.sleep(1_500);
      }
    })();
    try {
      return await runFn();
    } finally {
      stopped = true;
    }
  }

  private formatSecCn(ms: number): string {
    const s = Math.max(0, Math.floor(ms / 1000));
    const m = Math.floor(s / 60);
    return m > 0 ? `${m} 分 ${s % 60} 秒` : `${s} 秒`;
  }

  /**
   * 子 Agent 动态反馈进主总入口对话流（挂在 executing 现有 1.5s 轮询上，不新增 sleep 不改变时钟时序）：
   * 子 Agent 完成本轮（附成果摘要）/ 进入 input_required 需拍板 / 异常中断 三类事件按状态迁移去重播报，首轮只建基线不刷屏。
   */
  private async reportSubagentTransitions(
    runId: string,
    taskIds: readonly string[],
    allTasks: readonly Task[],
    seen: Map<string, string>,
  ): Promise<void> {
    const r0 = this.getRun(runId);
    if (!r0 || r0.stage === "cancelled") return;
    for (const id of taskIds) {
      const t = allTasks.find((x) => x.id === id);
      if (!t) continue;
      const prev = seen.get(id);
      seen.set(id, t.status);
      if (prev === undefined || prev === t.status) continue;
      const label = (t.name || t.prompt.slice(0, 12)).slice(0, 20);
      const cur = this.getRun(runId);
      if (!cur || cur.stage === "cancelled") return;

      if (t.status === "input_required") {
        let excerpt = "";
        if (this.callbacks.getLatestReplyExcerpt) {
          try {
            excerpt = (await this.callbacks.getLatestReplyExcerpt(t)).trim().slice(0, 280);
          } catch {
            excerpt = "";
          }
        }
        this.appendSteerMessage(
          runId,
          "hub",
          `🙋 子 Agent「${label}」遇到卡点需要你拍板/回答提问：${excerpt ? `\n${excerpt}` : "（点上方它的芯片可直达窗口看具体问题）"}\n我会尊重弹窗不乱按按键；你去窗口答完后我会自动接着推进（不用点继续按钮）。`,
        );
      } else if ((prev === "running" || prev === "pending") && (t.status === "awaiting_review" || t.status === "done" || t.status === "idle")) {
        let excerpt = "";
        if (this.callbacks.getLatestReplyExcerpt) {
          try {
            excerpt = (await this.callbacks.getLatestReplyExcerpt(t)).trim().slice(0, 300);
          } catch {
            excerpt = "";
          }
        }
        this.appendSteerMessage(
          runId,
          "hub",
          `✅ 子 Agent「${label}」完成了这一轮工作${excerpt ? `，它的汇报摘要：\n${excerpt}` : "（已完成本轮输出，接下来我会安排独立审查）"}`,
        );
      } else if (t.status === "failed") {
        this.appendSteerMessage(runId, "hub", `⚠️ 子 Agent「${label}」这轮执行异常中断，我正在自动恢复让它继续干（无需你操作，恢复结果会在这里反馈）。`);
      }
    }
  }

  private appendSteerMessage(runId: string, role: "user" | "hub", text: string) {
    this.patch(runId, null, (r) => ({
      ...r,
      steerMessages: [...(r.steerMessages ?? []), { id: `sm_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`, role, text, createdAt: this.clock.now() }].slice(-100),
    }));
  }

  private async doSteerFromUser(runId: string, rawInstruction: string): Promise<{ ok: boolean; error?: string; replyText?: string }> {
    const instruction = rawInstruction.trim();
    if (!instruction) return { ok: false, error: "请先输入要发给协同总入口的话。" };
    const cur = this.getRun(runId);
    if (!cur) return { ok: false, error: "找不到这条协同记录。" };
    if (cur.stage === "cancelled") {
      return { ok: false, error: "这条协同已取消，不能再下发总控指令；可在原会话窗口继续或新建协同。" };
    }
    this.appendSteerMessage(runId, "user", instruction);

    // 直接用自然语言操控整个协同（暂停编排 / 保留现场结束 / 取消协同带一句确认）：所有入口（会话视图、右侧回复、远程给协同说）统一生效
    const controlRes = await this.tryHandleSessionControlIntent(runId, instruction, cur);
    if (controlRes) return controlRes;

    const targetIds: string[] = [];
    for (const id of [cur.executorTaskId, ...cur.workerTaskIds]) {
      if (id && !targetIds.includes(id)) targetIds.push(id);
    }

    // 子 Agent 尚未启动：把补充要求并入协同目标重新规划
    if (targetIds.length === 0 || (cur.stage === "planning" && !cur.plan)) {
      const nextObjective = `${cur.objective}\n用户补充调整：${instruction}`;
      const ctrl = Symbol(`${runId}-steer-plan`);
      this.ctrlMap.set(runId, ctrl);
      this.patch(runId, ctrl, (r) => ({
        ...r,
        objective: nextObjective,
        stage: "planning",
        plan: null,
        stageStartedAt: this.clock.now(),
        error: null,
        budgetPauseReason: null,
        pausedFromStage: null,
        statusNote: "已收到你的补充要求，Planner 正在按新要求调整计划…",
      }));
      const reply = "收到，已把你的补充要求并入协同目标，正在让 Planner 按新要求调整方案。";
      this.appendSteerMessage(runId, "hub", reply);
      void this.stepRun(runId, ctrl).catch((e) => this.failRun(runId, ctrl, `按总控要求重规划异常：${errText(e)}`));
      return { ok: true, replyText: reply };
    }

    const projects = this.callbacks.getProjects();
    const projectRoot = projects.find((p) => p.id === cur.projectId)?.path ?? "";
    const planSummary = cur.plan
      ? `目标：${cur.plan.goal}\n验收标准：${cur.plan.acceptanceCriteria.slice(0, 10).join("；")}\n子任务规划：${cur.plan.suggestedSubtasks.map((s) => s.title).join("、")}`
      : "";
    const allTasks = this.callbacks.getTasks();
    const workers = await Promise.all(
      targetIds.map(async (taskId) => {
        const t = allTasks.find((x) => x.id === taskId);
        let excerpt = "";
        if (t && this.callbacks.getLatestReplyExcerpt) {
          try {
            excerpt = (await this.callbacks.getLatestReplyExcerpt(t)).slice(0, 450);
          } catch {
            excerpt = "";
          }
        }
        return { taskId, name: t?.name || (t ? t.prompt.slice(0, 24) : "子任务"), status: t?.status ?? "unknown", latestReplyExcerpt: excerpt };
      }),
    );

    let rawDecision: { replyToUser: string; actions: Array<{ targetTaskId: string; instruction: string; urgency: string }> };
    if (this.io.steerDecide) {
      try {
        rawDecision = await this.io.steerDecide({
          runId,
          objective: cur.objective,
          instruction,
          planSummary,
          projectRoot,
          workers,
          allowedTaskIds: targetIds,
        });
      } catch (e) {
        const msg = `总控意图分析暂时超时或失败（${errText(e).slice(0, 120)}），本次没有给任何子 Agent 写入指令，请稍后重发这句话。`;
        this.appendSteerMessage(runId, "hub", msg);
        return { ok: false, error: msg, replyText: msg };
      }
    } else {
      rawDecision = {
        replyToUser: "已把你的要求分派给相关子 Agent。",
        actions: targetIds.map((id) => ({ targetTaskId: id, instruction, urgency: "checkpoint" })),
      };
    }

    const latestRun = this.getRun(runId);
    const latestAllowed = latestRun
      ? Array.from(new Set([latestRun.executorTaskId, ...latestRun.workerTaskIds].filter((x): x is string => Boolean(x))))
      : targetIds;
    const actions = sanitizeSteerActionsJs(rawDecision.actions, latestAllowed);

    if (actions.length === 0) {
      const reply = rawDecision.replyToUser?.trim() || "这是咨询类问题，未给子 Agent 下发新指令。";
      this.appendSteerMessage(runId, "hub", reply);
      return { ok: true, replyText: reply };
    }

    const now = this.clock.now();
    const items: CollabPendingSteer[] = actions.map((a, idx) => ({
      taskId: a.targetTaskId,
      instruction: a.instruction,
      urgency: a.urgency,
      createdAt: now + idx,
    }));
    this.patch(runId, null, (r) => ({
      ...r,
      steerEpoch: (r.steerEpoch ?? 0) + 1,
      pendingSteers: [...(r.pendingSteers ?? []), ...items].slice(-32),
    }));

    const pump = await this.pumpPendingSteers(runId);
    const fmtList = (arr: string[]) => arr.join("；");
    const lines: string[] = [];
    const head = (rawDecision.replyToUser ?? "").trim();
    if (head && head !== "我已收到你的要求。") lines.push(head);
    if (pump.delivered.length > 0) lines.push(`✅ 已下发：${fmtList(pump.delivered)}`);
    if (pump.waiting.length > 0) lines.push(`⏳ 等待当前轮结束后自动下发（温和纠偏不打断手活）：${fmtList(pump.waiting)}`);
    if (pump.blocked.length > 0) lines.push(`⚠️ 待权限/提问处理后再下发（绝不误按菜单）：${fmtList(pump.blocked)}`);
    if (pump.failed.length > 0) lines.push(`❌ 暂未送达（队列按重试规则处理）：${fmtList(pump.failed)}`);
    const replyText = lines.length > 0 ? lines.join("\n") : rawDecision.replyToUser;
    this.appendSteerMessage(runId, "hub", replyText);

    this.ensureExecutingLoopForSteer(runId);
    this.scheduleSteerSweep(runId);

    return { ok: true, replyText };
  }

  private ensureExecutingLoopForSteer(runId: string) {
    const cur = this.getRun(runId);
    if (!cur || cur.stage === "cancelled") return;
    if (cur.stage === "executing" && this.ctrlMap.has(runId)) return;
    const now = this.clock.now();
    const ctrl = Symbol(`${runId}-steer-exec`);
    this.ctrlMap.set(runId, ctrl);
    this.mergeTriggeredRuns.delete(runId);
    this.patch(runId, ctrl, (r) => ({
      ...r,
      stage: "executing",
      stageStartedAt: now,
      executorStartedAt: now,
      budgetPauseReason: null,
      pausedFromStage: null,
      error: null,
      statusNote: "正在按你的总入口指令驱动子 Agent 执行调整，完成后照常进入审查…",
    }));
    void this.stepRun(runId, ctrl).catch((e) => this.failRun(runId, ctrl, `总控干预编排异常：${errText(e)}`));
  }

  private pumpPendingSteers(runId: string, emitHubReceipt = false): Promise<SteerPumpSummary> {
    const prev = this.steerPumpChains.get(runId) ?? Promise.resolve({ delivered: [], waiting: [], blocked: [], failed: [] } as SteerPumpSummary);
    const next = prev
      .catch(() => ({ delivered: [], waiting: [], blocked: [], failed: [] } as SteerPumpSummary))
      .then(async () => {
        const s = await this.doPumpPendingSteers(runId);
        if (emitHubReceipt && s.delivered.length > 0) {
          this.appendSteerMessage(runId, "hub", `✅ 已在目标子 Agent 当前轮结束后自动下发调整指令给：${s.delivered.join("、")}。`);
        }
        return s;
      });
    this.steerPumpChains.set(runId, next.catch(() => ({ delivered: [], waiting: [], blocked: [], failed: [] } as SteerPumpSummary)));
    return next;
  }

  /** 单趟扫描队列：能安全送达的立即送达并出队，忙碌的留在队列由轮询/补扫泵继续跟进；严格不碰 input_required。 */
  private async doPumpPendingSteers(runId: string): Promise<SteerPumpSummary> {
    const summary: SteerPumpSummary = { delivered: [], waiting: [], blocked: [], failed: [] };
    const cur0 = this.getRun(runId);
    const snapshot = [...(cur0?.pendingSteers ?? [])];
    for (const item of snapshot) {
      const cur = this.getRun(runId);
      if (!cur || cur.stage === "cancelled") return summary;
      const stillQueued = (cur.pendingSteers ?? []).some((x) => x.taskId === item.taskId && x.createdAt === item.createdAt);
      if (!stillQueued) continue;
      const task = this.callbacks.getTasks().find((t) => t.id === item.taskId);
      if (!task) {
        this.removePendingSteer(runId, item);
        summary.failed.push(`${item.taskId}（任务记录不存在）`);
        continue;
      }
      const label = `${task.name || task.prompt.slice(0, 12)}`;
      if (task.status === "input_required") {
        summary.blocked.push(label);
        continue;
      }

      if (item.urgency === "now" && (task.status === "running" || task.status === "pending")) {
        if (this.callbacks.interruptTask) {
          try {
            await this.callbacks.interruptTask(task);
          } catch {
            /* 打断失败继续按状态判断 */
          }
          await this.clock.sleep(600);
          if (task.status === "running" || task.status === "pending") {
            summary.waiting.push(`${label}（已发 ESC 打断，待终端确认停下后写入）`);
            continue;
          }
        } else {
          summary.waiting.push(`${label}（当前执行中，待停下后写入）`);
          continue;
        }
      }

      if (task.status === "running" || task.status === "pending") {
        summary.waiting.push(label);
        continue;
      }

      const prompt = buildSteerPromptForWorker(cur.objective, item.instruction);
      const sender = this.callbacks.sendFollowUpToExecutor
        ? this.callbacks.sendFollowUpToExecutor(task, prompt)
        : this.callbacks.resumeTaskWithPrompt(task, prompt);
      let ok: boolean;
      try {
        ok = await sender;
      } catch {
        ok = false;
      }
      const rkey = `${item.taskId}:${item.createdAt}`;
      if (ok) {
        this.steerDeliveryRetries.delete(rkey);
        this.removePendingSteer(runId, item);
        summary.delivered.push(label);
        this.patch(runId, null, (r) => ({ ...r, steerEpoch: (r.steerEpoch ?? 0) + 1 }));
      } else {
        const attempts = (this.steerDeliveryRetries.get(rkey) ?? 0) + 1;
        this.steerDeliveryRetries.set(rkey, attempts);
        if (attempts >= 5) {
          this.steerDeliveryRetries.delete(rkey);
          this.removePendingSteer(runId, item);
          summary.failed.push(`${label}（连续 ${attempts} 次未送达，已放弃自动重试）`);
        } else {
          summary.waiting.push(`${label}（第 ${attempts} 次下发未就绪，稍后重试）`);
        }
      }
    }
    return summary;
  }

  private removePendingSteer(runId: string, item: CollabPendingSteer) {
    this.patch(runId, null, (r) => ({
      ...r,
      pendingSteers: (r.pendingSteers ?? []).filter((x) => !(x.taskId === item.taskId && x.createdAt === item.createdAt)),
    }));
  }

  private scheduleSteerSweep(runId: string) {
    if (this.steerSweepActive.has(runId)) return;
    this.steerSweepActive.add(runId);
    void (async () => {
      try {
        for (let i = 0; i < 90; i++) {
          const cur = this.getRun(runId);
          if (!cur || cur.stage === "cancelled" || (cur.pendingSteers ?? []).length === 0) return;
          await this.clock.sleep(2000);
          await this.pumpPendingSteers(runId, true);
        }
      } finally {
        this.steerSweepActive.delete(runId);
      }
    })();
  }

  /** 真正需要本人确认的例外：落暂停状态（不自动重试）并主动推送通知到微信/飞书提醒用户（同一阶段只通知一次）。 */
  private pauseForHumanConfirm(runId: string, ctrl: symbol, fromStage: string, reason: string) {
    const cur = this.getRun(runId);
    const fullReason = `需要确认：${reason}`;
    const updated = this.patch(runId, ctrl, (r) => ({
      ...r,
      stage: "paused_budget",
      pausedFromStage: fromStage,
      budgetPauseReason: fullReason,
      statusNote: `需要你确认：${reason}`,
      error: null,
    }));
    this.ctrlMap.delete(runId);
    const nkey = `${runId}:${fromStage}`;
    if (updated && !this.humanNotifiedKeys.has(nkey)) {
      this.humanNotifiedKeys.add(nkey);
      // 同步反馈到主协同总入口对话流：用户打开总入口能直接看到需要拍板的具体事项，而不只是顶部一行状态字
      this.appendSteerMessage(runId, "hub", `🔔 需要你拍板/确认：\n${reason}`);
      try {
        this.callbacks.notifyHumanNeeded?.(reason, cur?.objective ?? "");
      } catch {
        /* 推送失败不影响状态落盘 */
      }
    }
    // 「等子 Agent 提问」型暂停：只要用户去窗口/远程把提问答完（不再 input_required），无需点任何按钮自动恢复继续跑
    if (updated && isQuestionWaitPauseReason(fullReason)) {
      this.watchQuestionWaitResolve(runId);
    }
  }

  /** 有界监听「提问型」暂停：子 Agent 全部脱离 input_required 后自动 resumeRun（最多守 20 分钟自动退出，绝不挂死后台）。 */
  private watchQuestionWaitResolve(runId: string) {
    if (this.humanWatchActive.has(runId)) return;
    this.humanWatchActive.add(runId);
    void (async () => {
      try {
        for (let i = 0; i < 600; i++) {
          await this.clock.sleep(2_000);
          const r = this.getRun(runId);
          if (!r || r.stage !== "paused_budget" || !isQuestionWaitPauseReason(r.budgetPauseReason)) return;
          const ids = Array.from(new Set([r.executorTaskId, ...r.workerTaskIds].filter((x): x is string => Boolean(x))));
          if (ids.length === 0) return;
          const stillWaiting = this.callbacks.getTasks().some((t) => ids.includes(t.id) && t.status === "input_required");
          if (!stillWaiting) {
            this.appendSteerMessage(runId, "hub", "✅ 子 Agent 的提问已处理完，已自动恢复协同继续执行（无需你点任何按钮）。");
            this.resumeRun(runId, { auto: true });
            return;
          }
        }
      } finally {
        this.humanWatchActive.delete(runId);
      }
    })();
  }

  private failRun(runId: string, ctrl: symbol, reason: string) {
    // 全自动总纲红线：任何编排异常停机都绝不「静默标 failed 等人偶然发现」——统一转「需要确认」暂停并主动推送微信/飞书，error 详情同时保留
    const curBefore = this.getRun(runId);
    if (!curBefore) return;
    const fromStage = curBefore.stage === "failed" || curBefore.stage === "paused_budget" ? "executing" : curBefore.stage;
    this.pauseForHumanConfirm(runId, ctrl, fromStage, `自动流程遇到异常已停下：${reason.slice(0, 160)}（可在下方直接给指示，或点「确认后继续尝试」从断点恢复）`);
    this.patch(runId, ctrl, (cur) => ({ ...cur, error: reason }));
  }

  private async refreshTokens(runId: string, ctrl: symbol): Promise<number> {
    const run = this.getRun(runId);
    if (!run || !this.isCurrent(runId, ctrl)) return run?.usedTotalTokens ?? 0;
    const ids = new Set<string>([...run.workerTaskIds, ...(run.executorTaskId ? [run.executorTaskId] : [])]);
    const tasks = this.callbacks.getTasks().filter((t) => ids.has(t.id));
    const projects = this.callbacks.getProjects();
    const perTask = this.tokensByTask.get(runId) ?? new Map<string, number>();
    this.tokensByTask.set(runId, perTask);

    for (const t of tasks) {
      const sp = taskSessionPath(t);
      if (!sp) continue;
      try {
        const usage: SessionUsage = await this.io.getSessionUsage(sp, t.worktreePath ?? projectPathOf(t, projects));
        if (!this.isCurrent(runId, ctrl)) return 0;
        perTask.set(t.id, Math.max(perTask.get(t.id) ?? 0, usage.totalTokens || 0));
      } catch {
        // 会话文件尚未生成时忽略本次采样
      }
    }
    let sum = 0;
    for (const v of perTask.values()) sum += v;
    // 仅在 token 真有增长时写盘更新；数值不变时零写入（配合实时心跳避免周期性磁盘抖动）
    if (sum > run.usedTotalTokens) {
      this.patch(runId, ctrl, (cur) => ({ ...cur, usedTotalTokens: Math.max(cur.usedTotalTokens, sum) }));
    }
    return sum;
  }

  private async stepRun(runId: string, ctrl: symbol): Promise<void> {
    if (!this.isCurrent(runId, ctrl)) return;
    const run = this.getRun(runId);
    if (!run) return;
    const projects = this.callbacks.getProjects();
    const project = projects.find((p) => p.id === run.projectId);
    if (!project) {
      this.failRun(runId, ctrl, "找不到协同所属项目");
      return;
    }

    // 预算不限（2026-12-26 用户拍板）：不设 Token/成本/时间预算暂停，自动持续执行

    switch (run.stage) {
      case "planning": {
        if (run.plan) {
          this.patch(runId, ctrl, (cur) => ({
            ...cur,
            stage: "executing",
            stageStartedAt: this.clock.now(),
            executorStartedAt: cur.executorStartedAt || this.clock.now(),
            statusNote: "Planner 计划已就绪，进入 Executor 执行",
          }));
          return this.stepRun(runId, ctrl);
        }
        this.patch(runId, ctrl, (cur) => ({ ...cur, statusNote: "Planner 正在只读制定实现计划…" }));
        let plan: CollabPlan;
        try {
          plan = await this.runWithLiveHeartbeat(
            runId,
            ctrl,
            "planning",
            () =>
              this.io.runPlanner({
                runId,
                objective: run.objective,
                projectRoot: project.path,
                maxSubtasks: run.limits.maxSubtasks,
              }),
            (ms) => `Planner 正在分析项目与代码制定方案 · 已等待 ${this.formatSecCn(ms)}（只读规划，完成后自动派工并在这里汇报）`,
          );
        } catch (e) {
          const key = `${runId}:planning`;
          const attempts = (this.autoFailCounts.get(key) ?? 0) + 1;
          this.autoFailCounts.set(key, attempts);
          if (attempts <= 5) {
            this.patch(runId, ctrl, (r) => ({ ...r, statusNote: `Planner 调用超时/失败，15 秒后自动重试（第 ${attempts}/5 次，无需你操作）…` }));
            await this.clock.sleep(15_000);
            if (!this.isCurrent(runId, ctrl)) return;
            return this.stepRun(runId, ctrl);
          }
          this.autoFailCounts.delete(key);
          this.pauseForHumanConfirm(runId, ctrl, "planning", `Planner 连续 5 次调用失败/超时：${errText(e).slice(0, 120)}（请检查模型源或配置）`);
          return;
        }
        if (!this.isCurrent(runId, ctrl)) return;
        this.autoFailCounts.delete(`${runId}:planning`);
        this.patch(runId, ctrl, (cur) => ({
          ...cur,
          plan,
          stage: "executing",
          stageStartedAt: this.clock.now(),
          executorStartedAt: this.clock.now(),
          statusNote: "Planner 计划已生成，进入 Executor 执行",
        }));
        const subList = plan.suggestedSubtasks.slice(0, 6).map((s, i) => `${i + 1}. ${s.title}`).join("\n");
        this.appendSteerMessage(
          runId,
          "hub",
          `📋 实施方案已制定好（${plan.steps.length} 个实施步骤），我会拆成 ${plan.suggestedSubtasks.length || 1} 个执行子任务派给子 Agent 开工${subList ? `：\n${subList}${plan.suggestedSubtasks.length > 6 ? "\n…" : ""}` : "（单执行器负责全部实施）"}。做完我会安排独立 Reviewer 交叉审查，有意见自动修到过。`,
        );
        return this.stepRun(runId, ctrl);
      }

      case "executing": {
        // 1. 确保 Executor 或并行 Worker 已启动
        const launched = await this.ensureExecutorsLaunched(runId, ctrl, project);
        if (!launched) return; // 内部已 failRun / pauseRun 或已切换 stage

        // 2. 等待本轮全部执行器完成
        const fresh = this.getRun(runId);
        if (!fresh) return;
        const targetIds = fresh.workerTaskIds.length > 0 && fresh.parallelWorkers
          ? fresh.workerTaskIds
          : fresh.executorTaskId
            ? [fresh.executorTaskId]
            : [];
        if (targetIds.length === 0) {
          this.failRun(runId, ctrl, "没有可观察的执行任务");
          return;
        }
        // 自动唤醒进程已中断（interrupted）的执行子任务（如重启被杀）：发幂等续跑指令，做完汇报、未完接着做，绝不重复拉活进程
        const interruptedTasks = this.callbacks
          .getTasks()
          .filter((t) => targetIds.includes(t.id) && t.status === "interrupted");
        if (interruptedTasks.length > 0) {
          this.patch(runId, ctrl, (r) => ({ ...r, statusNote: `正在自动唤醒 ${interruptedTasks.length} 个已中断的子 Agent 继续执行（无需确认）…` }));
          let resumedAny = false;
          for (const t of interruptedTasks) {
            if (!this.isCurrent(runId, ctrl)) return;
            if (t.status !== "interrupted") continue;
            const ok = await this.callbacks.resumeTaskWithPrompt(t, buildAutoContinuePrompt(fresh.objective));
            resumedAny = resumedAny || ok;
          }
          if (resumedAny) {
            const nowR = this.clock.now();
            this.patch(runId, ctrl, (r) => ({ ...r, executorStartedAt: nowR, stageStartedAt: nowR }));
            await this.clock.sleep(1_500);
            if (!this.isCurrent(runId, ctrl)) return;
          }
        }

        const outcome = await this.waitForTasksTurn(runId, ctrl, targetIds, fresh.executorStartedAt || fresh.stageStartedAt);
        if (outcome.kind === "stale") return;
        if (outcome.kind === "needs_input") {
          this.pauseForHumanConfirm(runId, ctrl, "executing", outcome.reason);
          return;
        }
        if (outcome.kind === "failed") {
          // 先检查是否有子 Agent 在等权限/提问（真正需人审批）；有 interrupted 则下一轮唤醒；普通 failed（API 报错/异常退出）先自动恢复最多 5 次，绝不静默 failRun
          const tFailed = this.callbacks.getTasks().filter((t) => targetIds.includes(t.id));
          const waitingInputNow = tFailed.filter((t) => t.status === "input_required");
          if (waitingInputNow.length > 0) {
            this.pauseForHumanConfirm(
              runId,
              ctrl,
              "executing",
              buildQuestionWaitReason(waitingInputNow.map((t) => t.name || t.prompt.slice(0, 12))),
            );
            return;
          }
          const stillInterrupted = tFailed.some((t) => t.status === "interrupted");
          if (stillInterrupted) {
            await this.clock.sleep(5_000);
            if (!this.isCurrent(runId, ctrl)) return;
            return this.stepRun(runId, ctrl);
          }
          const fkey = `${runId}:executing-failed`;
          const attempts = (this.autoFailCounts.get(fkey) ?? 0) + 1;
          this.autoFailCounts.set(fkey, attempts);
          if (attempts <= 5) {
            this.patch(runId, ctrl, (r) => ({
              ...r,
              statusNote: `执行器异常中断（${outcome.reason.slice(0, 60)}），15 秒后自动恢复续跑（第 ${attempts}/5 次自愈，无需你操作）…`,
            }));
            await this.clock.sleep(15_000);
            if (!this.isCurrent(runId, ctrl)) return;
            const sender = this.callbacks.sendFollowUpToExecutor ?? this.callbacks.resumeTaskWithPrompt;
            for (const t of this.callbacks.getTasks()) {
              if (!this.isCurrent(runId, ctrl)) return;
              if (!targetIds.includes(t.id)) continue;
              if (t.status === "running" || t.status === "pending" || t.status === "input_required") continue;
              try {
                await sender(t, buildAutoContinuePrompt(fresh.objective));
              } catch {
                // 单次唤醒异常不抛出中断自愈，下一轮 stepRun 继续观察/重试
              }
            }
            if (!this.isCurrent(runId, ctrl)) return;
            const nowR = this.clock.now();
            this.patch(runId, ctrl, (r) => ({ ...r, executorStartedAt: nowR, stageStartedAt: nowR, error: null }));
            return this.stepRun(runId, ctrl);
          }
          this.autoFailCounts.delete(fkey);
          this.pauseForHumanConfirm(
            runId,
            ctrl,
            "executing",
            `执行器连续 5 次异常中断自动恢复后仍失败（最近原因：${outcome.reason.slice(0, 120)}），请查看子 Agent 终端或模型源后点「确认后继续尝试」`,
          );
          return;
        }
        if (outcome.kind === "stalled") {
          // 看门狗自愈（2026-12-26 拍板自动一直做）：先看有没有子 Agent 在等权限/提问（真正需人确认）；
          // 否则自动轻推未在跑的任务续跑（最多 2 次），仍 45 分钟零变化才停下来通知用户确认
          const tnow = this.callbacks.getTasks();
          const waitingNow = tnow.filter((t) => targetIds.includes(t.id) && t.status === "input_required");
          if (waitingNow.length > 0) {
            this.pauseForHumanConfirm(
              runId,
              ctrl,
              "executing",
              buildQuestionWaitReason(waitingNow.map((t) => t.name || t.prompt.slice(0, 12))),
            );
            return;
          }
          const nudges = this.stallNudgeCounts.get(runId) ?? 0;
          if (nudges >= 2) {
            this.stallNudgeCounts.delete(runId);
            this.pauseForHumanConfirm(runId, ctrl, "executing", "自动轻推 2 次后仍持续无实质进展（累计约 45 分钟），可能模型卡死，请查看子 Agent 终端");
            return;
          }
          this.stallNudgeCounts.set(runId, nudges + 1);
          this.patch(runId, ctrl, (r) => ({
            ...r,
            statusNote: `15 分钟无实质进展，已自动轻推续跑（第 ${nudges + 1}/2 次自愈，无需点继续）…`,
          }));
          for (const t of tnow) {
            if (!targetIds.includes(t.id)) continue;
            if (t.status === "input_required" || t.status === "running" || t.status === "pending") continue;
            await this.callbacks.resumeTaskWithPrompt(t, buildAutoContinuePrompt(fresh.objective));
          }
          await this.clock.sleep(10_000);
          if (!this.isCurrent(runId, ctrl)) return;
          const nowN = this.clock.now();
          this.patch(runId, ctrl, (r) => ({ ...r, executorStartedAt: nowN, stageStartedAt: nowN }));
          return this.stepRun(runId, ctrl);
        }

        // 3. 本轮正常完成切到审查（本轮跑稳了：清零执行器异常恢复计数，下次再出问题重新给满 5 次自愈机会）
        this.stallNudgeCounts.delete(runId);
        this.autoFailCounts.delete(`${runId}:executing-failed`);
        this.patch(runId, ctrl, (cur) => ({
          ...cur,
          stage: "reviewing",
          stageStartedAt: this.clock.now(),
          statusNote: "Executor 本轮结束，进入 Reviewer 独立审查",
        }));
        return this.stepRun(runId, ctrl);
      }

      case "fixing": {
        const lastReview = run.reviews[run.reviews.length - 1];
        if (!lastReview) {
          this.patch(runId, ctrl, (cur) => ({ ...cur, stage: "reviewing" }));
          return this.stepRun(runId, ctrl);
        }
        const task = run.executorTaskId ? this.callbacks.getTasks().find((t) => t.id === run.executorTaskId) : undefined;
        if (!task) {
          this.failRun(runId, ctrl, "找不到 Executor 任务记录，无法下发修复");
          return;
        }
        const fixPrompt = buildFixPrompt(run.objective, lastReview);
        let delivered = false;
        for (let attempt = 1; attempt <= 5; attempt++) {
          if (!this.isCurrent(runId, ctrl)) return;
          this.patch(runId, ctrl, (cur) => ({
            ...cur,
            statusNote:
              attempt === 1
                ? "正在向 Executor 会话下发 Reviewer 修复意见…"
                : `修复意见第 ${attempt}/5 次自动下发中（无需点继续）…`,
          }));
          const sender = this.callbacks.sendFollowUpToExecutor
            ? this.callbacks.sendFollowUpToExecutor(task, fixPrompt)
            : this.callbacks.resumeTaskWithPrompt(task, fixPrompt);
          let ok: boolean;
          try {
            ok = await sender;
          } catch {
            ok = false;
          }
          if (!this.isCurrent(runId, ctrl)) return;
          if (ok) {
            delivered = true;
            break;
          }
          if (attempt < 5) {
            this.patch(runId, ctrl, (cur) => ({
              ...cur,
              statusNote: `Executor 修复意见暂未送达，10 秒后自动重试（第 ${attempt}/5 次未成功，无需你点继续）…`,
            }));
            await this.clock.sleep(10_000);
          }
        }
        if (!this.isCurrent(runId, ctrl)) return;
        if (!delivered) {
          this.pauseForHumanConfirm(
            runId,
            ctrl,
            "fixing",
            "Executor 修复意见连续 5 次自动下发失败（已自动重试仍不通），请查看 Executor 终端状态后点「确认后继续尝试」",
          );
          return;
        }
        const now = this.clock.now();
        this.patch(runId, ctrl, (cur) => ({
          ...cur,
          fixRoundsCompleted: cur.fixRoundsCompleted + 1,
          stage: "executing",
          stageStartedAt: now,
          executorStartedAt: now,
          statusNote: `Reviewer 修复意见已下发，Executor 第 ${cur.fixRoundsCompleted + 1} 轮修复执行中`,
        }));
        return this.stepRun(runId, ctrl);
      }

      case "reviewing": {
        const freshTasks = this.callbacks.getTasks();
        const primaryId = run.executorTaskId ?? run.workerTaskIds[0] ?? null;
        const primaryTask = primaryId ? freshTasks.find((t) => t.id === primaryId) : undefined;
        const workerTasks = run.workerTaskIds
          .map((id) => freshTasks.find((t) => t.id === id))
          .filter((t): t is Task => Boolean(t));
        const reviewRound = run.reviews.length + 1;
        this.patch(runId, ctrl, (cur) => ({
          ...cur,
          statusNote: `Reviewer 正在独立审查（第 ${reviewRound} 次审查，只看 diff 与客观测试证据）…`,
        }));
        this.appendSteerMessage(
          runId,
          "hub",
          `🔍 开始第 ${reviewRound} 轮独立审查：Reviewer（独立新上下文，交叉模型）正在对照验收标准逐条核对代码 diff 与测试证据，不看执行者自我总结，审完我直接把结论汇报给你。`,
        );

        const inputPayload = buildReviewerInvokeInput(run, project, primaryTask, workerTasks);
        let review: CollabReview;
        try {
          review = await this.runWithLiveHeartbeat(
            runId,
            ctrl,
            "reviewing",
            () =>
              this.io.runReviewer({
                runId,
                executorModelId: run.modelId ?? null,
                input: inputPayload,
              }),
            (ms) => `Reviewer 独立审查中（第 ${reviewRound} 轮）· 已审查 ${this.formatSecCn(ms)} · 正在核对代码 diff 与验收标准，审完自动汇报（超时自动重试）`,
          );
        } catch (e) {
          const key = `${runId}:reviewing`;
          const attempts = (this.autoFailCounts.get(key) ?? 0) + 1;
          this.autoFailCounts.set(key, attempts);
          if (attempts <= 5) {
            this.patch(runId, ctrl, (r) => ({ ...r, statusNote: `Reviewer 调用超时/失败，15 秒后自动重试（第 ${attempts}/5 次，不跳过质量审查）…` }));
            await this.clock.sleep(15_000);
            if (!this.isCurrent(runId, ctrl)) return;
            return this.stepRun(runId, ctrl);
          }
          this.autoFailCounts.delete(key);
          this.pauseForHumanConfirm(runId, ctrl, "reviewing", `Reviewer 连续 5 次调用失败/超时：${errText(e).slice(0, 120)}（未自动放行，请确认模型源）`);
          return;
        }
        this.autoFailCounts.delete(`${runId}:reviewing`);
        if (!this.isCurrent(runId, ctrl)) return;

        const normalized: CollabReview = { ...review, effectivePass: computeEffectivePassJs(review) };
        await this.refreshTokens(runId, ctrl);
        if (!this.isCurrent(runId, ctrl)) return;

        const withReview = (cur: CollabRunRecord) => ({ ...cur, reviews: [...cur.reviews, normalized] });
        const curSnapshot = this.getRun(runId) ?? run;
        const decision = decideAfterReview(
          { reviews: curSnapshot.reviews, fixRoundsCompleted: curSnapshot.fixRoundsCompleted, limits: curSnapshot.limits },
          normalized,
        );
        if (decision.stage === "done") {
          this.patch(runId, ctrl, (cur) => ({
            ...withReview(cur),
            stage: "done",
            stageStartedAt: this.clock.now(),
            statusNote: `Reviewer 审查通过${normalized.crossModelApplied === true ? "（交叉模型独立审查）" : normalized.crossModelApplied === false ? "（Reviewer 与 Executor 同模型，已注明）" : ""}（第 ${cur.reviews.length + 1} 次审查，累计自动修复 ${cur.fixRoundsCompleted} 轮）`,
          }));
          this.ctrlMap.delete(runId);
          this.appendSteerMessage(
            runId,
            "hub",
            `🎉 任务完成了！第 ${curSnapshot.reviews.length + 1} 轮独立审查已通过${normalized.crossModelApplied === true ? "（交叉模型独立审查）" : ""}（累计自动修复 ${curSnapshot.fixRoundsCompleted} 轮），所有验收标准已核对通过。\n${normalized.summary ? `Reviewer 总结：${normalized.summary}\n` : ""}${curSnapshot.parallelWorkers ? "代码成果正在自动合入主工作区（不自动 git commit），合入结果我随后汇报给你。" : "代码改动已保留在工作区（不自动 git commit），你可以直接验收；想继续调整随时在下面跟我说。"}`,
          );
          this.triggerAutoMerge(runId);
          return;
        }

        // 自动迭代自动完成：未通过审查绝不因轮次到顶而标 done！
        // 但防「原地打转死循环」：若连续 3 次审查 findings 指纹完全相同（说明已连修 2 轮问题纹丝未变、模型卡住），
        // 这属于需要人给新思路的决策点 → 停下并主动推送微信/飞书（用户给句新思路或点按钮即可继续自动迭代）。
        const fp = reviewFindingsFingerprint(normalized);
        const lastTwo = curSnapshot.reviews.slice(-2);
        const spinningSameFindings =
          !normalized.effectivePass && lastTwo.length === 2 && lastTwo.every((prev) => !prev.effectivePass && reviewFindingsFingerprint(prev) === fp);
        if (spinningSameFindings) {
          this.patch(runId, ctrl, (cur) => ({ ...withReview(cur) }));
          this.pauseForHumanConfirm(
            runId,
            ctrl,
            "reviewing",
            `已自动迭代修复 ${curSnapshot.fixRoundsCompleted} 轮，但 Reviewer 指出的 ${normalized.findings.length} 条问题连续 3 次审查完全未改善（疑似原地打转）。需要你看一眼 findings 或给一句新方向（直接在下方说思路即可自动接着跑，或点「确认后继续尝试」）`,
          );
          return;
        }

        this.patch(runId, ctrl, (cur) => ({
          ...withReview(cur),
          stage: "fixing",
          stageStartedAt: this.clock.now(),
          statusNote: decision.note,
        }));
        const highMedCount = normalized.findings.filter((f) => f.severity === "high" || f.severity === "medium").length;
        const topIssues = normalized.findings
          .slice(0, 3)
          .map((f) => `• ${f.issue.slice(0, 90)}${f.file ? `（${f.file}）` : ""}`)
          .join("\n");
        this.appendSteerMessage(
          runId,
          "hub",
          `🔍 第 ${curSnapshot.reviews.length} 轮独立审查结果：暂未通过（${highMedCount} 条高/中优先级问题，共 ${normalized.findings.length} 条 findings）。${topIssues ? `\n主要问题：\n${topIssues}${normalized.findings.length > 3 ? "\n• …（其余问题详情在下方审查记录中）" : ""}` : ""}\n我已自动整理修复意见下发给执行子 Agent 继续下一轮修复，修完再审，无需你操作。`,
        );
        return this.stepRun(runId, ctrl);
      }

      default:
        return;
    }
  }

  private async ensureExecutorsLaunched(runId: string, ctrl: symbol, project: Project): Promise<boolean> {
    const run = this.getRun(runId);
    if (!run || !this.isCurrent(runId, ctrl)) return false;

    const canParallel = resolveParallelAllowedJs(run.difficulty, run.parallelWorkers);
    const hasAnyLaunched = Boolean(run.executorTaskId) || run.workerTaskIds.length > 0;
    if (hasAnyLaunched) return true;

    if (canParallel) {
      const subs = (run.plan?.suggestedSubtasks ?? []).slice(0, run.limits.maxSubtasks);
      if (subs.length < 2) {
        this.patch(runId, ctrl, (cur) => ({
          ...cur,
          parallelWorkers: false,
          statusNote: "Planner 给出的可独立并行子任务不足 2 个，自动退回单 Executor 串行执行",
        }));
        return this.ensureExecutorsLaunched(runId, ctrl, project);
      }
      // 串行逐个创建 worktree 任务：避免同毫秒 Date.now() taskId 碰撞与 git worktree 锁竞争
      const createdIds: string[] = [];
      for (const sub of subs) {
        if (!this.isCurrent(runId, ctrl)) break;
        const id = await this.callbacks.submitNewTask({
          projectId: project.id,
          prompt: buildWorkerPrompt(sub, run.objective),
          name: sub.title.slice(0, 28),
          modelId: run.modelId,
          launchMode: "worktree",
          permissionMode: run.permissionMode,
          collabRunId: runId,
          collabRole: "worker",
        });
        if (id) createdIds.push(id);
      }
      if (!this.isCurrent(runId, ctrl)) {
        // 用户在创建途中取消：清理刚创建出来的任务，不留孤儿后台 agent
        await this.cancelCreatedTasks(createdIds);
        return false;
      }
      if (createdIds.length === 0) {
        this.failRun(runId, ctrl, "所有并行 Worker 任务创建失败（检查目录 git 状态后重试）");
        return false;
      }
      if (createdIds.length === 1) {
        this.patch(runId, ctrl, (cur) => ({
          ...cur,
          parallelWorkers: false,
          executorTaskId: createdIds[0],
          workerTaskIds: [],
          stageStartedAt: this.clock.now(),
          executorStartedAt: this.clock.now(),
          statusNote: "仅 1 个并行子任务创建成功，已转为单任务执行",
        }));
        return true;
      }
      this.patch(runId, ctrl, (cur) => ({
        ...cur,
        workerTaskIds: createdIds,
        executorTaskId: createdIds[0],
        stageStartedAt: this.clock.now(),
        executorStartedAt: this.clock.now(),
        statusNote: `已自动创建 ${createdIds.length} 个并行 worktree 子任务，执行完成后交叉审查并自动合入主工作区（不自动 commit）`,
      }));
      return true;
    }

    const taskId = await this.callbacks.submitNewTask({
      projectId: project.id,
      prompt: run.plan ? buildExecutorPrompt(run.objective, run.plan) : run.objective,
      name: run.objective.slice(0, 24),
      modelId: run.modelId,
      launchMode: "local",
      permissionMode: run.permissionMode,
      collabRunId: runId,
      collabRole: "executor",
    });
    if (!this.isCurrent(runId, ctrl)) {
      if (taskId) await this.cancelCreatedTasks([taskId]);
      return false;
    }
    if (!taskId) {
      this.failRun(runId, ctrl, "Executor 任务创建失败（请查看主界面提示）");
      return false;
    }
    this.patch(runId, ctrl, (cur) => ({
      ...cur,
      executorTaskId: taskId,
      workerTaskIds: [],
      stageStartedAt: this.clock.now(),
      executorStartedAt: this.clock.now(),
      statusNote: "Executor 已启动，正在按方案执行…",
    }));
    return true;
  }

  private async cancelCreatedTasks(ids: string[]) {
    const tasks = this.callbacks.getTasks().filter((t) => ids.includes(t.id));
    for (const t of tasks) {
      try {
        await this.callbacks.cancelTask(t);
      } catch {
        /* ignore */
      }
    }
  }

  private async waitForTasksTurn(
    runId: string,
    ctrl: symbol,
    taskIds: string[],
    startedAt: number,
  ): Promise<
    | { kind: "finished" }
    | { kind: "failed"; reason: string }
    | { kind: "stalled"; reason: string }
    | { kind: "needs_input"; reason: string }
    | { kind: "stale" }
  > {
    const evalStates = new Map<string, TurnEvalState>();
    for (const id of taskIds) evalStates.set(id, { sawRunning: false, nonRunningSinceMs: null });
    const seenFeedStatus = new Map<string, string>();
    let turnStartedAt = startedAt;
    let lastSteerEpoch = this.getRun(runId)?.steerEpoch ?? 0;
    let lastSteerPumpTick = -10;

    let tick = 0;
    let firstInputRequiredAt: number | null = null;
    let lastProgressAt = this.clock.now();
    let lastSnap: ProgressSnapshot | null = null;
    let liveTokens = 0;
    let fileBytesSum = 0;
    let fileMtimeSum = 0;

    for (;;) {
      if (!this.isCurrent(runId, ctrl)) return { kind: "stale" };
      tick += 1;
      const now = this.clock.now();

      // 每 4 次轮询（约 6s）采样一次真实会话 token 消耗
      if (tick === 1 || tick % 4 === 0) {
        liveTokens = await this.refreshTokens(runId, ctrl);
        if (!this.isCurrent(runId, ctrl)) return { kind: "stale" };
        if (!this.getRun(runId)) return { kind: "stale" };
      }

      // 每 2 次轮询（约 3s）采样一次会话 JSONL 文件字节/mtime（实质落盘进展，不受 spinner 假活跃干扰）
      if ((tick === 1 || tick % 2 === 0) && this.io.getTaskProgressSignals) {
        try {
          const sigs = await this.io.getTaskProgressSignals(taskIds);
          if (!this.isCurrent(runId, ctrl)) return { kind: "stale" };
          fileBytesSum = sigs.reduce((acc, s) => acc + (s.sessionBytes || 0), 0);
          fileMtimeSum = sigs.reduce((acc, s) => acc + (s.sessionMtimeMs || 0), 0);
        } catch {
          // 信号采样失败不阻断本轮，按既有 token/状态信号继续判断
        }
      }

      const allTasks = this.callbacks.getTasks();
      // 子 Agent 完成/需拍板/异常中断动态同步反馈到主协同总入口对话流（只读状态 + 异步摘要，不额外 sleep 不干扰时钟）
      await this.reportSubagentTransitions(runId, taskIds, allTasks, seenFeedStatus);
      if (!this.isCurrent(runId, ctrl)) return { kind: "stale" };
      const stateKey = taskIds
        .map((id) => {
          const t = allTasks.find((x) => x.id === id);
          return `${t?.status ?? "?"}:${t?.updatedAt ?? 0}`;
        })
        .join("|");
      const snap: ProgressSnapshot = { bytesSum: fileBytesSum, mtimeSum: fileMtimeSum, totalTokens: liveTokens, stateKey };
      if (isProgressChanged(lastSnap, snap)) {
        lastProgressAt = now;
        lastSnap = snap;
      }

      // 智能找人：任一目标子 Agent 连续 60s 处于 input_required（权限/提问菜单）才升级提醒；
      // 用户答完后由 watchQuestionWaitResolve 自动恢复，不用人点继续
      const waitingInputTasks = taskIds
        .map((id) => allTasks.find((t) => t.id === id))
        .filter((t): t is Task => Boolean(t && t.status === "input_required"));
      if (waitingInputTasks.length === 0) {
        firstInputRequiredAt = null;
      } else if (firstInputRequiredAt === null) {
        firstInputRequiredAt = now;
      }
      if (firstInputRequiredAt !== null && now - firstInputRequiredAt >= INPUT_REQUIRED_GRACE_MS) {
        return {
          kind: "needs_input",
          reason: buildQuestionWaitReason(waitingInputTasks.map((t) => t.name || t.prompt.slice(0, 12))),
        };
      }

      // 防卡死看门狗：只按「实质零变化时长」暂停保护，绝不按总时长暂停；暂停不杀进程
      if (now - lastProgressAt >= STALL_NO_PROGRESS_MS) {
        const mins = Math.round(STALL_NO_PROGRESS_MS / 60_000);
        return {
          kind: "stalled",
          reason: `连续 ${mins} 分钟未检测到新文件落盘、token 增长或状态变化（非时间限制，执行器进程仍在运行）。将先自动轻推续跑，无需你点击继续。`,
        };
      }

      // 协同总入口干预协调：steerEpoch 变化时重置轮次基线；只要还有待下发的干预指令就绝不提前收进 Review
      const curRunForSteer = this.getRun(runId);
      const curSteerEpoch = curRunForSteer?.steerEpoch ?? 0;
      if (curSteerEpoch !== lastSteerEpoch) {
        lastSteerEpoch = curSteerEpoch;
        turnStartedAt = now;
        lastProgressAt = now;
        firstInputRequiredAt = null;
        for (const id of taskIds) evalStates.set(id, { sawRunning: false, nonRunningSinceMs: null });
      }
      const hasPendingSteers = (curRunForSteer?.pendingSteers ?? []).some((p) => taskIds.includes(p.taskId));
      if (hasPendingSteers && tick - lastSteerPumpTick >= 2) {
        lastSteerPumpTick = tick;
        await this.pumpPendingSteers(runId, true);
        if (!this.isCurrent(runId, ctrl)) return { kind: "stale" };
      }

      let allFinished = !hasPendingSteers;
      for (const id of taskIds) {
        const task = this.callbacks.getTasks().find((t) => t.id === id);
        const prev = evalStates.get(id) ?? { sawRunning: false, nonRunningSinceMs: null };
        const next = evaluateExecutorTurn(task?.status, prev, turnStartedAt, now);
        evalStates.set(id, { sawRunning: next.sawRunning, nonRunningSinceMs: next.nonRunningSinceMs });
        if (next.failed) {
          return { kind: "failed", reason: `任务 ${id}：${next.reason ?? "执行失败"}` };
        }
        if (!next.finished) allFinished = false;
      }
      if (allFinished) return { kind: "finished" };

      // 仅内存刷新实时可见心跳（不改 updatedAt、不落盘），界面每 1.5s 有可见变化
      this.patchLive(runId, ctrl, (cur) =>
        cur.stage === "executing" ? { ...cur, statusNote: formatLiveTurnStatusNote(now - startedAt, now - lastProgressAt) } : cur,
      );
      await this.clock.sleep(1500);
    }
  }
}

function projectPathOf(task: Task, projects: Project[]): string {
  return projects.find((p) => p.id === task.projectId)?.path ?? "";
}

/** 纯 TS 远程协同总入口消息处理：挑目标协同 run → 走 steerFromUser → 把回执发回原聊天（channel/chatKey 原样带回）。 */
export async function dispatchRemoteCollabSteer(
  runner: CollabRunner,
  payload: { instruction?: string; channel?: string; chatKey?: string; targetRunId?: string },
  sendReply: (
    channel: string,
    chatKey: string,
    text: string,
    opts?: { runId?: string; instruction?: string },
  ) => Promise<void>,
): Promise<void> {
  const channel = String(payload.channel ?? "").trim();
  const chatKey = String(payload.chatKey ?? "").trim();
  if (!channel || !chatKey) return;
  const instruction = String(payload.instruction ?? "").trim();
  if (!instruction) {
    await sendReply(channel, chatKey, "请带上要对协同总入口说的话，例如：「给协同说 先别做视频，只做图文」。");
    return;
  }
  const runs = runner.getSnapshot();
  // 后端分拣/上下文已明确指定 targetRunId 时优先用它（如「小红书那个」追到视频协同而非默认活跃的另一条）；失效再回退最近活跃 run
  const wantedId = String(payload.targetRunId ?? "").trim();
  const run = (wantedId ? runs.find((r) => r.runId === wantedId && r.stage !== "cancelled") : undefined) ?? pickCollabRunForRemoteSteer(runs);
  if (!run) {
    await sendReply(
      channel,
      chatKey,
      "当前没有可对话的协同任务（没有进行中或未取消的协同记录）。可以先在飞流桌面发起一次协同，之后就能在这里对我说「给协同说 …」随时调整它。",
    );
    return;
  }
  const res = await runner.steerFromUser(run.runId, instruction);
  const shortObj = run.objective.trim().slice(0, 18);
  const body = res.ok ? (res.replyText ?? "已处理。") : (res.error ?? "处理失败，请稍后再试。");
  await sendReply(channel, chatKey, `协同「${shortObj}」总控回复：\n${body}`, { runId: run.runId, instruction });
}
