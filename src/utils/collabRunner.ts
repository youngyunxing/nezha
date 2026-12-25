import type { SessionUsage, Task, CollabPlan, CollabReview, CollabRunRecord, Project } from "../types";
import { taskSessionPath } from "../types";
import {
  buildExecutorPrompt,
  buildFixPrompt,
  buildReviewerInvokeInput,
  buildUserFollowUpPrompt,
  buildWorkerPrompt,
  checkBudgetWindowJs,
  computeEffectivePassJs,
  decideAfterReview,
  evaluateExecutorTurn,
  extendLimitsForResumeJs,
  formatLiveTurnStatusNote,
  isCollabActiveStage,
  isProgressChanged,
  makeInitialRunRecord,
  recoverInterruptedRun,
  resolveParallelAllowedJs,
  resolveResumeStage,
  sanitizeRunLimitsJs,
  STALL_NO_PROGRESS_MS,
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
  saveRun(run: CollabRunRecord): Promise<void>;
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

  /** 页面启动加载历史：进行中的自动编排转暂停待确认，绝不自动重新拉 PTY。 */
  hydrate(records: CollabRunRecord[]): CollabRunRecord[] {
    const now = this.clock.now();
    const recovered = records.map((r) => recoverInterruptedRun(r, now));
    const merged = [...recovered];
    this.emit(merged);
    recovered.forEach((r, i) => {
      if (r !== records[i]) this.schedulePersist(r);
    });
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

  resumeRun(runId: string, opts?: { skipPlanner?: boolean }): boolean {
    const cur = this.getRun(runId);
    if (!cur) return false;
    if (cur.stage !== "paused_budget" && cur.stage !== "failed" && cur.stage !== "done") return false;

    const now = this.clock.now();
    const ctrl = Symbol(`${runId}-resume`);
    this.ctrlMap.set(runId, ctrl);

    let limits = cur.limits;
    if (checkBudgetWindowJs(limits, cur.budgetWindowStartedAt || cur.startedAt, now, cur.usedTotalTokens)) {
      limits = extendLimitsForResumeJs(limits);
    }

    let nextStage = resolveResumeStage(cur);
    if (opts?.skipPlanner && !cur.plan) nextStage = "executing";

    // 若从 executing 断点恢复且执行器任务已存在，保留原 executorStartedAt 让已完成的任务 4s 内快速判完；
    // 若是跳过 Planner 新开执行或 fixing 重新下发，由对应步骤重设 executorStartedAt。
    this.patch(
      runId,
      null,
      (r) => ({
        ...r,
        limits,
        stage: nextStage,
        budgetWindowStartedAt: limits === cur.limits ? r.budgetWindowStartedAt || r.startedAt : now,
        budgetPauseReason: null,
        pausedFromStage: null,
        error: null,
        statusNote: opts?.skipPlanner ? "跳过 Planner，直接进入 Executor 执行" : `从「${cur.pausedFromStage ?? cur.stage}」断点恢复`,
        stageStartedAt:
          nextStage === "executing" && cur.pausedFromStage === "executing" && cur.executorTaskId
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
      return { ok: false, error: "协同正在自动推进中；如需手动接管对话，请先点「保留现场结束编排」。" };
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
    const limits = checkBudgetWindowJs(cur.limits, cur.budgetWindowStartedAt || cur.startedAt, now, cur.usedTotalTokens)
      ? extendLimitsForResumeJs(cur.limits)
      : cur.limits;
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

  private pauseRun(runId: string, ctrl: symbol, fromStage: string, reason: string) {
    const updated = this.patch(runId, ctrl, (cur) => ({
      ...cur,
      stage: "paused_budget",
      pausedFromStage: fromStage,
      budgetPauseReason: reason,
      statusNote: reason,
    }));
    if (updated) this.ctrlMap.delete(runId);
  }

  private failRun(runId: string, ctrl: symbol, reason: string) {
    const updated = this.patch(runId, ctrl, (cur) => ({
      ...cur,
      stage: "failed",
      error: reason,
      statusNote: reason,
      budgetPauseReason: null,
    }));
    if (updated) this.ctrlMap.delete(runId);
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

    // 阶段切换点的预算护栏（时间/token/估算成本）
    if (isCollabActiveStage(run.stage)) {
      const budgetReason = checkBudgetWindowJs(
        run.limits,
        run.budgetWindowStartedAt || run.startedAt,
        this.clock.now(),
        run.usedTotalTokens,
      );
      if (budgetReason) {
        this.pauseRun(runId, ctrl, run.stage, budgetReason);
        return;
      }
    }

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
          plan = await this.io.runPlanner({
            runId,
            objective: run.objective,
            projectRoot: project.path,
            maxSubtasks: run.limits.maxSubtasks,
          });
        } catch (e) {
          this.pauseRun(runId, ctrl, "planning", `Planner 调用失败/超时：${errText(e)}（可点「继续」重试，或「跳过 Planner 直接执行」）`);
          return;
        }
        if (!this.isCurrent(runId, ctrl)) return;
        this.patch(runId, ctrl, (cur) => ({
          ...cur,
          plan,
          stage: "executing",
          stageStartedAt: this.clock.now(),
          executorStartedAt: this.clock.now(),
          statusNote: "Planner 计划已生成，进入 Executor 执行",
        }));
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
        const outcome = await this.waitForTasksTurn(runId, ctrl, targetIds, fresh.executorStartedAt || fresh.stageStartedAt);
        if (outcome.kind === "stale") return;
        if (outcome.kind === "failed") {
          this.failRun(runId, ctrl, outcome.reason);
          return;
        }
        if (outcome.kind === "budget") {
          this.pauseRun(runId, ctrl, "executing", outcome.reason);
          return;
        }
        if (outcome.kind === "stalled") {
          this.pauseRun(runId, ctrl, "executing", outcome.reason);
          return;
        }

        // 3. 完成后切到审查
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
        this.patch(runId, ctrl, (cur) => ({ ...cur, statusNote: "正在向 Executor 会话下发 Reviewer 修复意见…" }));
        const ok = await this.callbacks.resumeTaskWithPrompt(task, buildFixPrompt(run.objective, lastReview));
        if (!this.isCurrent(runId, ctrl)) return;
        if (!ok) {
          this.pauseRun(runId, ctrl, "fixing", "恢复 Executor 修复轮未成功（窗口可能后台隐藏或终端未就绪），请打开窗口后点「继续」重试");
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
        this.patch(runId, ctrl, (cur) => ({
          ...cur,
          statusNote: `Reviewer 正在独立审查（第 ${cur.reviews.length + 1} 次审查，只看 diff 与客观测试证据）…`,
        }));

        const inputPayload = buildReviewerInvokeInput(run, project, primaryTask, workerTasks);
        let review: CollabReview;
        try {
          review = await this.io.runReviewer({
            runId,
            executorModelId: run.modelId ?? null,
            input: inputPayload,
          });
        } catch (e) {
          this.pauseRun(runId, ctrl, "reviewing", `Reviewer 调用失败/超时：${errText(e)}（绝不自动放行；点「继续」重试审查或「保留现场并结束」）`);
          return;
        }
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
        // 注意 decideAfterReview 的 note 用未追加前的轮次数还是追加后：统一在 patch 里按新数组长度重写 note
        if (decision.stage === "done") {
          this.patch(runId, ctrl, (cur) => ({
            ...withReview(cur),
            stage: "done",
            stageStartedAt: this.clock.now(),
            statusNote:
              normalized.effectivePass
                ? `Reviewer 审查通过${normalized.crossModelApplied === true ? "（交叉模型独立审查）" : normalized.crossModelApplied === false ? "（Reviewer 与 Executor 同模型，已注明）" : ""}（第 ${cur.reviews.length + 1} 次审查）`
                : `已达最大修复轮次（${cur.limits.maxFixRounds} 轮），Reviewer 仍有 ${normalized.findings.length} 条建议未闭环，请审阅 findings`,
          }));
          this.ctrlMap.delete(runId);
          this.triggerAutoMerge(runId);
          return;
        }

        // 进入修复前先查预算：耗尽则暂停在 fixing 前，不扣减修复次数、不下发 prompt
        const afterBudgetRun = this.getRun(runId);
        const budgetReason = checkBudgetWindowJs(
          afterBudgetRun?.limits ?? run.limits,
          afterBudgetRun?.budgetWindowStartedAt ?? run.budgetWindowStartedAt,
          this.clock.now(),
          afterBudgetRun?.usedTotalTokens ?? run.usedTotalTokens,
        );
        if (budgetReason) {
          this.patch(runId, ctrl, (cur) => withReview(cur));
          this.pauseRun(runId, ctrl, "fixing", budgetReason);
          return;
        }

        this.patch(runId, ctrl, (cur) => ({
          ...withReview(cur),
          stage: "fixing",
          stageStartedAt: this.clock.now(),
          statusNote: decision.note,
        }));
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
    | { kind: "budget"; reason: string }
    | { kind: "stalled"; reason: string }
    | { kind: "stale" }
  > {
    const evalStates = new Map<string, TurnEvalState>();
    for (const id of taskIds) evalStates.set(id, { sawRunning: false, nonRunningSinceMs: null });

    let tick = 0;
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
        const cur = this.getRun(runId);
        if (!cur) return { kind: "stale" };
        const budgetReason = checkBudgetWindowJs(cur.limits, cur.budgetWindowStartedAt || startedAt, now, liveTokens);
        if (budgetReason) return { kind: "budget", reason: budgetReason };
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

      // 防卡死看门狗：只按「实质零变化时长」暂停保护，绝不按总时长暂停；暂停不杀进程
      if (now - lastProgressAt >= STALL_NO_PROGRESS_MS) {
        const mins = Math.round(STALL_NO_PROGRESS_MS / 60_000);
        return {
          kind: "stalled",
          reason: `连续 ${mins} 分钟未检测到新文件落盘、token 增长或状态变化（非时间限制，执行器进程仍在运行）。若只是超长思考可点「继续协同」继续观察；想插话可直接用下方追加要求或去窗口接管。`,
        };
      }

      let allFinished = true;
      for (const id of taskIds) {
        const task = allTasks.find((t) => t.id === id);
        const prev = evalStates.get(id) ?? { sawRunning: false, nonRunningSinceMs: null };
        const next = evaluateExecutorTurn(task?.status, prev, startedAt, now);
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
