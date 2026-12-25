import { describe, expect, test, vi } from "vitest";
import type { ModelPolicy, Project, RouteDecision, Task } from "../types";
import { DRAIN_LATCH_TIMEOUT_MS, PASTE_END, PASTE_START, QUEUE_MAX_AGE_MS } from "../utils/dispatchExec";
import { DispatchExecutor, type DispatchCreateTaskInput, type DispatcherDeps, type ViewSnapshot } from "../utils/dispatchExecutor";

const flushMicrotasks = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

async function settle() {
  for (let i = 0; i < 6; i++) await Promise.resolve();
  await flushMicrotasks();
}

class ManualClock {
  t = 1_000_000;
  private timers: Array<{ id: number; at: number; fn: () => void; done: boolean }> = [];
  private nextId = 1;

  now = () => this.t;
  sleep = (ms: number) =>
    new Promise<void>((resolve) => {
      this.timers.push({ id: this.nextId++, at: this.t + ms, fn: resolve, done: false });
    });
  schedule = (fn: () => void, ms: number) => {
    const id = this.nextId++;
    this.timers.push({ id, at: this.t + ms, fn, done: false });
    return id;
  };
  cancelScheduled = (id: unknown) => {
    const item = this.timers.find((x) => x.id === id);
    if (item) item.done = true;
  };
  async advance(ms: number) {
    // 先让微任务与已排队的 promise 链推进，确保 sleep/schedule 定时器已注册后再算窗口终点。
    await settle();
    const target = this.t + ms;
    for (let guard = 0; guard < 2000; guard++) {
      const due = this.timers.filter((x) => !x.done && x.at <= target).sort((a, b) => a.at - b.at)[0];
      if (!due) break;
      due.done = true;
      this.t = due.at;
      due.fn();
      await settle();
    }
    this.t = target;
    await settle();
  }
}

const PROJECTS: Project[] = [
  { id: "p1", name: "Nezha", path: "/tmp/p1", lastOpenedAt: 1 },
  { id: "p2", name: "量化", path: "/tmp/p2", lastOpenedAt: 2 },
];

const POLICY: ModelPolicy = {
  tiers: { fast: "ds-fast", standard: "ds-fast", deep: "kimi-deep" },
  roles: {},
  thresholds: { fastUpToDifficulty: 3, deepAtDifficulty: 4 },
  reviewCrossModel: true,
  maxDelegationDepth: 1,
  maxSubtasks: 4,
};

function makeTask(id: string, overrides: Partial<Task> = {}): Task {
  return {
    id,
    projectId: "p1",
    name: `会话-${id}`,
    prompt: `原始需求 ${id}`,
    agent: "claude",
    permissionMode: "full_access",
    status: "idle",
    createdAt: 1,
    claudeSessionId: `sid-${id}`,
    ...overrides,
  };
}

function makeDecision(overrides: Partial<RouteDecision> = {}): RouteDecision {
  return {
    requestId: "req-1",
    action: "continue_active",
    taskId: "t1",
    projectId: "p1",
    confidence: 0.95,
    reason: "相关会话",
    candidates: [],
    autoExecute: true,
    cleanPrompt: "干净的新需求",
    ...overrides,
  };
}

function setup(initialTasks: Task[], decideImpl: (n: number) => RouteDecision | Promise<RouteDecision>, opts: { autoJump?: boolean } = {}) {
  const state = {
    tasks: initialTasks.map((t) => ({ ...t })),
    autoJump: opts.autoJump ?? true,
    userEpoch: 0,
    windowVisible: true,
    view: {
      projectId: "p1",
      selectedTaskId: initialTasks[0]?.id ?? null,
      isNewTask: false,
      localSession: null,
    } as ViewSnapshot,
  };
  const sentInputs: Array<{ taskId: string; data: string }> = [];
  const records: Array<Record<string, unknown>> = [];
  const feedbacks: Array<{ requestId: string; correction: string }> = [];
  const resumeCalls: Array<{ id: string; initialPrompt: string; modelId?: string }> = [];
  const createCalls: DispatchCreateTaskInput[] = [];
  const forkCalls: Array<{ id: string; name: string }> = [];
  const resumeResult = { ok: true };
  const sendBehavior: { onFirstInput?: () => void } = {};
  const clock = new ManualClock();
  let decideCount = 0;

  const deps: DispatcherDeps = {
    getTasks: () => state.tasks,
    getProjects: () => PROJECTS,
    getModelPolicy: () => POLICY,
    isAutoJumpEnabled: () => state.autoJump,
    getUserNavEpoch: () => state.userEpoch,
    isWindowVisible: () => state.windowVisible,
    getCurrentView: () => ({ ...state.view }),
    navigateToTask: vi.fn((projectId: string, taskId: string) => {
      state.view = { projectId, selectedTaskId: taskId, isNewTask: false, localSession: null };
    }),
    restoreView: vi.fn((snap: ViewSnapshot) => {
      state.view = { ...snap };
    }),
    markTaskRead: vi.fn(),
    sendInput: vi.fn(async (taskId: string, data: string) => {
      sentInputs.push({ taskId, data });
      if (sentInputs.length === 1 && sendBehavior.onFirstInput) sendBehavior.onFirstInput();
      return true;
    }),
    resumeWithPrompt: vi.fn(async (task: Task, initialPrompt: string, modelId?: string) => {
      resumeCalls.push({ id: task.id, initialPrompt, modelId });
      if (resumeResult.ok) state.tasks = state.tasks.map((t) => (t.id === task.id ? { ...t, status: "running" } : t));
      return resumeResult.ok;
    }),
    createTask: vi.fn(async (input: DispatchCreateTaskInput) => {
      createCalls.push(input);
      const id = `created-${createCalls.length}`;
      state.tasks = [makeTask(id, { projectId: input.projectId, prompt: input.prompt, status: "pending" }), ...state.tasks];
      state.view = { projectId: input.projectId, selectedTaskId: id, isNewTask: false, localSession: null };
      return id;
    }),
    forkTask: vi.fn(async (id: string, name: string) => {
      forkCalls.push({ id, name });
      const fid = `fork-${forkCalls.length}`;
      state.tasks = [makeTask(fid, { name, status: "pending" }), ...state.tasks];
      return fid;
    }),
    decide: vi.fn(async () => {
      decideCount += 1;
      return decideImpl(decideCount);
    }),
    recordExecution: vi.fn(async (input) => {
      records.push(input as unknown as Record<string, unknown>);
      return { ok: true };
    }),
    sendFeedback: vi.fn(async (requestId: string, correction: string) => {
      feedbacks.push({ requestId, correction });
    }),
    notify: vi.fn(),
  };

  const executor = new DispatchExecutor(deps, clock);
  return { executor, state, clock, deps, sentInputs, records, feedbacks, resumeCalls, createCalls, forkCalls, resumeResult, sendBehavior };
}

function setStatus(s: ReturnType<typeof setup>["state"], id: string, status: Task["status"], processAlive?: boolean) {
  s.tasks = s.tasks.map((t) => (t.id === id ? { ...t, status, ...(processAlive !== undefined ? { processAlive } : {}) } : t));
}

describe("DispatchExecutor", () => {
  test("1. idle continue sends cleanPrompt via bracketed paste + delayed CR and auto-jumps with undo banner", async () => {
    const s = setup([makeTask("t1")], () => makeDecision({ cleanPrompt: "补一下单测" }));
    const p = s.executor.submitPrompt("/fast 原始输入补一下单测");
    await settle();
    expect(s.sentInputs).toEqual([{ taskId: "t1", data: `${PASTE_START}补一下单测${PASTE_END}` }]);
    await s.clock.advance(200);
    await p;
    expect(s.sentInputs[1]).toEqual({ taskId: "t1", data: "\r" });
    expect(s.records).toHaveLength(1);
    expect(s.records[0]).toMatchObject({ result: "sent", action: "continue_active", targetTaskId: "t1", navigated: true });
    expect(s.deps.navigateToTask).toHaveBeenCalledWith("p1", "t1");
    expect(s.executor.getSnapshot().banner?.kind).toBe("jumped");
  });

  test("2. awaiting_review marks task read on send", async () => {
    const s = setup([makeTask("t1", { status: "awaiting_review" })], () => makeDecision());
    const p = s.executor.submitPrompt("继续");
    await s.clock.advance(250);
    await p;
    expect(s.deps.markTaskRead).toHaveBeenCalledWith("t1");
  });

  test("3. CAS race between paste and Enter: if status turns input_required in 200ms, never sends Enter", async () => {
    const s = setup([makeTask("t1")], () => makeDecision());
    s.sendBehavior.onFirstInput = () => setStatus(s.state, "t1", "input_required");
    const p = s.executor.submitPrompt("继续");
    await s.clock.advance(250);
    await p;
    expect(s.sentInputs.some((x) => x.data === "\r")).toBe(false);
    expect(s.records[0]).toMatchObject({ result: "blocked_input_required" });
    expect(s.executor.getSnapshot().phase).toBe("confirm");
    expect(s.deps.navigateToTask).not.toHaveBeenCalled();
  });

  test("4. input_required target never writes PTY and reports blocked_input_required", async () => {
    const s = setup([makeTask("t1", { status: "input_required" })], () => makeDecision());
    await s.executor.submitPrompt("继续");
    await settle();
    expect(s.sentInputs).toHaveLength(0);
    expect(s.records[0]).toMatchObject({ result: "blocked_input_required" });
    expect(s.executor.getSnapshot().decision?.blockReason).toBe("target_input_required");
  });

  test("5. interrupted with processAlive=true never spawns resume nor writes PTY (need_reconnect)", async () => {
    const s = setup([makeTask("t1", { status: "interrupted", processAlive: true })], () =>
      makeDecision({ action: "resume_inactive" }),
    );
    await s.executor.submitPrompt("继续");
    await settle();
    expect(s.resumeCalls).toHaveLength(0);
    expect(s.sentInputs).toHaveLength(0);
    expect(s.records[0]).toMatchObject({ result: "need_reconnect" });
    expect(s.executor.getSnapshot().decision?.blockReason).toBe("process_alive");
  });

  test("6. FIFO queue: running queues, input_required pauses, idle drains once and latch holds until busy then awaiting_review drains next", async () => {
    const s = setup(
      [makeTask("t1", { status: "running" })],
      (n) => makeDecision({ requestId: `req-q${n}`, cleanPrompt: `第${n}条需求` }),
    );
    await s.executor.submitPrompt("第1条");
    await s.executor.submitPrompt("第2条");
    expect(s.executor.getSnapshot().queue).toHaveLength(2);
    const qRecs = s.records.filter((r) => r.result === "queued");
    expect(qRecs).toHaveLength(2);
    expect(qRecs[0]).toMatchObject({ result: "queued", queuePosition: 1 });
    expect(qRecs[1]).toMatchObject({ result: "queued", queuePosition: 2 });

    // input_required 绝不排空
    setStatus(s.state, "t1", "input_required");
    s.executor.onTasksChanged(s.state.tasks);
    await settle();
    expect(s.sentInputs).toHaveLength(0);
    expect(s.executor.getSnapshot().queue).toHaveLength(2);
    expect(s.executor.getSnapshot().queueNote).toContain("权限");

    // 进入 idle → 排空第 1 条，latch 防止状态还没翻 running 就连发第 2 条
    setStatus(s.state, "t1", "idle");
    s.executor.onTasksChanged(s.state.tasks);
    await s.clock.advance(250);
    expect(s.sentInputs.map((x) => x.data)).toEqual([`${PASTE_START}第1条需求${PASTE_END}`, "\r"]);
    expect(s.executor.getSnapshot().queue).toHaveLength(1);

    // 仍在 idle 时重复 onTasksChanged 不会重发第 2 条（latch）
    s.executor.onTasksChanged(s.state.tasks);
    await s.clock.advance(200);
    expect(s.sentInputs).toHaveLength(2);

    // 观察到 running 释放 latch，然后本轮结束进入 awaiting_review（A2 也可排空）→ 排空第 2 条
    setStatus(s.state, "t1", "running");
    s.executor.onTasksChanged(s.state.tasks);
    setStatus(s.state, "t1", "awaiting_review");
    s.executor.onTasksChanged(s.state.tasks);
    await s.clock.advance(250);
    expect(s.sentInputs.map((x) => x.data)).toEqual([
      `${PASTE_START}第1条需求${PASTE_END}`,
      "\r",
      `${PASTE_START}第2条需求${PASTE_END}`,
      "\r",
    ]);
    expect(s.executor.getSnapshot().queue).toHaveLength(0);
    // 排队排空绝不自动跳屏
    expect(s.deps.navigateToTask).not.toHaveBeenCalled();
  });

  test("7. cancelQueued removes only the selected pending item and never sends it", async () => {
    const s = setup([makeTask("t1", { status: "running" })], (n) => makeDecision({ requestId: `rc${n}`, cleanPrompt: `item-${n}` }));
    await s.executor.submitPrompt("一");
    await s.executor.submitPrompt("二");
    const q = s.executor.getSnapshot().queue;
    expect(q).toHaveLength(2);
    s.executor.cancelQueued(q[0].id);
    expect(s.executor.getSnapshot().queue).toHaveLength(1);
    expect(s.executor.getSnapshot().queue[0].prompt).toBe("item-2");

    setStatus(s.state, "t1", "idle");
    s.executor.onTasksChanged(s.state.tasks);
    await s.clock.advance(300);
    expect(s.sentInputs.map((x) => x.data)).toEqual([`${PASTE_START}item-2${PASTE_END}`, "\r"]);
  });

  test("8. concurrent confirmActions to same task never interleave paste and CR bytes", async () => {
    const s = setup([makeTask("t1")], () =>
      makeDecision({ autoExecute: false, action: "clarify", taskId: undefined, candidates: [{ taskId: "t1", projectId: "p1", score: 1 }] }),
    );
    await s.executor.submitPrompt("原始需求");
    await settle();
    expect(s.executor.getSnapshot().phase).toBe("confirm");
    const c1 = s.executor.confirmAction({ mode: "target", targetTaskId: "t1", candidate: { taskId: "t1", projectId: "p1", score: 1 } });
    const c2 = s.executor.confirmAction({ mode: "target", targetTaskId: "t1", candidate: { taskId: "t1", projectId: "p1", score: 1 } });
    await s.clock.advance(600);
    await Promise.all([c1, c2]);
    expect(s.sentInputs.map((x) => x.data)).toEqual([
      `${PASTE_START}干净的新需求${PASTE_END}`,
      "\r",
      `${PASTE_START}干净的新需求${PASTE_END}`,
      "\r",
    ]);
  });

  test("9. resume_inactive on inactive task passes initialPrompt and resolved tier model", async () => {
    const s = setup([makeTask("t1", { status: "done" })], () =>
      makeDecision({ action: "resume_inactive", modelTier: "deep", cleanPrompt: "接着改样式" }),
    );
    await s.executor.submitPrompt("继续");
    await settle();
    expect(s.resumeCalls).toEqual([{ id: "t1", initialPrompt: "接着改样式", modelId: "kimi-deep" }]);
    expect(s.sentInputs).toHaveLength(0);
    expect(s.records[0]).toMatchObject({ result: "resumed_with_prompt", action: "resume_inactive" });
    expect(s.deps.navigateToTask).toHaveBeenCalledWith("p1", "t1");
  });

  test("10. CAS: resume_inactive on already-idle-alive task falls back to PTY paste instead of double spawn", async () => {
    const s = setup([makeTask("t1", { status: "idle", processAlive: true })], () =>
      makeDecision({ action: "resume_inactive", cleanPrompt: "别重复拉起" }),
    );
    const p = s.executor.submitPrompt("继续");
    await s.clock.advance(250);
    await p;
    expect(s.resumeCalls).toHaveLength(0);
    expect(s.sentInputs[0].data).toBe(`${PASTE_START}别重复拉起${PASTE_END}`);
  });

  test("11. resume failure records failed and never jumps", async () => {
    const s = setup([makeTask("t1", { status: "failed" })], () => makeDecision({ action: "resume_inactive" }));
    s.resumeResult.ok = false;
    await s.executor.submitPrompt("继续");
    await settle();
    expect(s.records[0]).toMatchObject({ result: "failed" });
    expect(s.deps.navigateToTask).not.toHaveBeenCalled();
    expect(s.executor.getSnapshot().phase).toBe("error");
  });

  test("12. create_new uses cleanPrompt & taskName, writes once, and user_navigated prevents focus steal", async () => {
    const s = setup([], (n) => makeDecision({ requestId: `r-new-${n}`, action: "create_new", taskId: undefined, projectId: "p2", taskName: "股息脚本", cleanPrompt: "写股息脚本", autoExecute: true }));
    // 让 decide 延迟，期间用户手动切走
    let resolveD!: (d: RouteDecision) => void;
    (s.deps.decide as ReturnType<typeof vi.fn>).mockImplementationOnce(() => new Promise<RouteDecision>((r) => (resolveD = r)));
    const p = s.executor.submitPrompt("/new 去量化写股息脚本");
    await settle();
    s.state.userEpoch += 1; // 用户手动切项目/任务
    resolveD(makeDecision({ action: "create_new", taskId: undefined, projectId: "p2", taskName: "股息脚本", cleanPrompt: "写股息脚本", modelId: "kimi-deep", modelTier: "deep" }));
    await p;
    await settle();

    expect(s.createCalls).toHaveLength(1);
    expect(s.createCalls[0]).toMatchObject({ projectId: "p2", prompt: "写股息脚本", name: "股息脚本", modelId: "kimi-deep", modelTier: "deep" });
    // handleSubmitTask 模拟里切到了新项目，被 restoreView 恢复回用户手动视图
    expect(s.deps.restoreView).toHaveBeenCalled();
    expect(s.deps.navigateToTask).not.toHaveBeenCalled();
    expect(s.records.filter((r) => r.result === "created")).toHaveLength(1);
    expect(s.records[0]).toMatchObject({ result: "created", navigated: false, blockedReason: "user_navigated" });
    expect(s.executor.getSnapshot().banner?.kind).toBe("goTo");
  });

  test("13. dispatcher_auto_jump=false and window hidden block auto jump with proper reasons", async () => {
    const s1 = setup([makeTask("t1")], () => makeDecision(), { autoJump: false });
    const p1 = s1.executor.submitPrompt("继续");
    await s1.clock.advance(250);
    await p1;
    expect(s1.records[0]).toMatchObject({ navigated: false, blockedReason: "auto_jump_disabled" });

    const s2 = setup([makeTask("t1")], () => makeDecision());
    s2.state.windowVisible = false;
    const p2 = s2.executor.submitPrompt("继续");
    await s2.clock.advance(250);
    await p2;
    expect(s2.records[0]).toMatchObject({ navigated: false, blockedReason: "window_hidden" });
  });

  test("14. revert_jump restores previous view, sends feedback and clears banner", async () => {
    const prevView: ViewSnapshot = { projectId: "p1", selectedTaskId: "t1", isNewTask: false, localSession: null };
    const s = setup([makeTask("t1"), makeTask("t2", { name: "目标2" })], () => makeDecision({ taskId: "t2" }));
    expect(s.executor.getSnapshot()).toBeDefined();
    s.state.view = prevView;
    const p = s.executor.submitPrompt("转到t2");
    await s.clock.advance(250);
    await p;
    expect(s.state.view.selectedTaskId).toBe("t2");
    expect(s.executor.getSnapshot().banner?.kind).toBe("jumped");

    await s.executor.sendFeedback("revert_jump");
    expect(s.state.view).toEqual(prevView);
    expect(s.feedbacks).toEqual([{ requestId: "req-1", correction: "revert_jump" }]);
    expect(s.executor.getSnapshot().banner).toBeNull();

    // 5s 后自动消失验证：再制造一次跳转，推进 5.1s 后 banner 消失
    const p2 = s.executor.submitPrompt("再转一次");
    await s.clock.advance(250);
    await p2;
    expect(s.executor.getSnapshot().banner).not.toBeNull();
    await s.clock.advance(5100);
    expect(s.executor.getSnapshot().banner).toBeNull();
  });

  test("15. clarify / autoExecute=false never sends or jumps; candidate confirm works; feedback reassign/edit_prompt marks correction", async () => {
    const s = setup([makeTask("t1")], () =>
      makeDecision({
        action: "clarify",
        autoExecute: false,
        blockReason: "low_confidence",
        taskId: undefined,
        candidates: [{ taskId: "t1", projectId: "p1", score: 10, reason: "候选1" }],
      }),
    );
    await s.executor.submitPrompt("帮我弄一下那个");
    await settle();
    expect(s.executor.getSnapshot().phase).toBe("confirm");
    expect(s.sentInputs).toHaveLength(0);
    expect(s.deps.navigateToTask).not.toHaveBeenCalled();

    const cp = s.executor.confirmAction({ mode: "target", targetTaskId: "t1" });
    await s.clock.advance(250);
    await cp;
    expect(s.sentInputs).toHaveLength(2);

    await s.executor.sendFeedback("edit_prompt");
    expect(s.feedbacks).toEqual([{ requestId: "req-1", correction: "edit_prompt" }]);
    expect(s.executor.getSnapshot().phase).toBe("idle");
  });

  test("16. queue expiry and dead target cancel queued items safely with failure record", async () => {
    const s = setup([makeTask("t1", { status: "running" })], () => makeDecision());
    await s.executor.submitPrompt("需求1");
    await s.clock.advance(QUEUE_MAX_AGE_MS + 1000);
    s.executor.onTasksChanged(s.state.tasks);
    expect(s.executor.getSnapshot().queue).toHaveLength(0);
    expect(s.records.some((r) => r.result === "failed")).toBe(true);

    // 目标直接失败终结
    const s2 = setup([makeTask("t1", { status: "running" })], () => makeDecision());
    await s2.executor.submitPrompt("需求1");
    setStatus(s2.state, "t1", "failed");
    s2.executor.onTasksChanged(s2.state.tasks);
    expect(s2.executor.getSnapshot().queue).toHaveLength(0);
  });

  test("17. latch timeout releases if task never enters running (avoids permanent stall)", async () => {
    const s = setup([makeTask("t1", { status: "running" })], (n) => makeDecision({ requestId: `rq${n}`, cleanPrompt: `msg-${n}` }));
    await s.executor.submitPrompt("a");
    await s.executor.submitPrompt("b");
    setStatus(s.state, "t1", "idle");
    s.executor.onTasksChanged(s.state.tasks);
    await s.clock.advance(250);
    expect(s.sentInputs.length).toBe(2);
    // 若一直没观察到 running（例如没触发 hook），超时 DRAIN_LATCH_TIMEOUT_MS 后仍会自动排下一条
    await s.clock.advance(DRAIN_LATCH_TIMEOUT_MS + 300);
    expect(s.sentInputs.length).toBe(4);
    expect(s.executor.getSnapshot().queue).toHaveLength(0);
  });

  test("18. create_new without valid project fails closed to project_unresolved and never creates", async () => {
    const s = setup([], () => makeDecision({ action: "create_new", projectId: "unknown-p", taskId: undefined }));
    await s.executor.submitPrompt("建个东西");
    await settle();
    expect(s.createCalls).toHaveLength(0);
    expect(s.executor.getSnapshot().decision?.blockReason).toBe("project_unresolved");
  });
});

describe("idle auto-sleep queue resume", () => {
  test("queued items targeting a task that auto-exited to done are NOT dropped; resume sends first then FIFO drains rest", async () => {
    const s = setup([makeTask("t1", { status: "running" })], (n) => makeDecision({ requestId: `rq-q${n}`, cleanPrompt: `排队事情${n}` }));
    await s.executor.submitPrompt("第一件事");
    await s.executor.submitPrompt("第二件事");
    expect(s.executor.getSnapshot().queue).toHaveLength(2);

    // 模拟第 1 件未开始时任务被空闲休眠停掉（done + 保留 claudeSessionId）：队列不能直接丢掉
    setStatus(s.state, "t1", "done");
    s.executor.onTasksChanged(s.state.tasks);
    await settle();

    expect(s.executor.getSnapshot().queue).toHaveLength(1);
    expect(s.sentInputs).toHaveLength(0);
    expect(s.resumeCalls).toHaveLength(1);
    expect(s.resumeCalls[0]).toMatchObject({ id: "t1", initialPrompt: "排队事情1" });

    // resume 后任务进入 running（释放 latch），随后回到 idle 时自动排空第 2 件事
    s.executor.onTasksChanged(s.state.tasks);
    setStatus(s.state, "t1", "idle");
    s.executor.onTasksChanged(s.state.tasks);
    await s.clock.advance(200);
    await settle();

    expect(s.executor.getSnapshot().queue).toHaveLength(0);
    expect(s.sentInputs.map((x) => x.data)).toEqual([`${PASTE_START}排队事情2${PASTE_END}`, "\r"]);
  });
});
