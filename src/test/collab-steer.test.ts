import { describe, expect, test, vi } from "vitest";
import type { CollabPlan, CollabReview, CollabRunRecord, Project, Task } from "../types";
import { buildSteerPromptForWorker, sanitizeSteerActionsJs } from "../utils/collabLogic";
import { CollabRunner, type CollabRunnerCallbacks, type CollabRunnerClock, type CollabRunnerIO } from "../utils/collabRunner";

function makePlan(): CollabPlan {
  return {
    goal: "做小红书收益内容",
    acceptanceCriteria: ["内容准确", "排版美观"],
    steps: [{ title: "采集并生成", detail: "并行", filesHint: "" }],
    suggestedSubtasks: [
      { title: "QMT 截图采集", prompt: "采集截图", filesHint: "" },
      { title: "图文渲染卡片", prompt: "做图文卡片", filesHint: "" },
      { title: "网页发布适配", prompt: "对接发布", filesHint: "" },
    ],
    risks: [],
  };
}

function mkReview(): CollabReview {
  return {
    verdict: "pass",
    effectivePass: true,
    summary: "符合验收",
    findings: [],
    checkedCriteria: [],
    round: 1,
    durationMs: 50,
  };
}

async function waitUntil(cond: () => boolean, timeoutMs = 1500): Promise<void> {
  const start = Date.now();
  while (!cond()) {
    if (Date.now() - start > timeoutMs) throw new Error("waitUntil timeout");
    await new Promise((r) => setTimeout(r, 5));
  }
}

interface SteerHarnessOpts {
  decide?: (args: { instruction: string; allowedTaskIds: string[] }) => Promise<{
    replyToUser: string;
    actions: Array<{ targetTaskId: string; instruction: string; urgency: string }>;
  }>;
}

function makeSteerHarness(opts?: SteerHarnessOpts) {
  let nowMs = 1_800_000;
  const tasks: Task[] = [];
  const sentPrompts: Array<{ taskId: string; prompt: string }> = [];
  const interruptedIds: string[] = [];
  const events: string[] = [];

  const clock: CollabRunnerClock = {
    now: () => nowMs,
    sleep: async (ms) => {
      nowMs += ms;
      await new Promise((r) => setTimeout(r, 0));
    },
  };

  let seq = 0;
  const io: CollabRunnerIO = {
    runPlanner: vi.fn(async () => makePlan()),
    runReviewer: vi.fn(async () => {
      events.push("review");
      return mkReview();
    }),
    getSessionUsage: vi.fn(async () => ({ totalTokens: 1000, contextTokens: 100, durationSecs: 1 })),
    steerDecide: opts?.decide ? vi.fn(async (a) => opts.decide!({ instruction: a.instruction, allowedTaskIds: a.allowedTaskIds })) : undefined,
    saveRun: vi.fn(async () => {}),
  };

  const callbacks: CollabRunnerCallbacks = {
    getTasks: () => tasks,
    getProjects: () => [{ id: "p1", name: "JQuan", path: "/tmp/jq", lastOpenedAt: 1 } as Project],
    submitNewTask: vi.fn(async (input) => {
      seq += 1;
      const id = `w_${seq}`;
      tasks.push({
        id,
        projectId: input.projectId,
        name: input.name ?? `子任务${seq}`,
        prompt: input.prompt,
        agent: "claude",
        permissionMode: "full_access",
        status: "running",
        createdAt: nowMs,
        updatedAt: nowMs,
        collabRunId: input.collabRunId,
        collabRole: input.collabRole,
        worktreePath: `/tmp/wt-${id}`,
      } as Task);
      return id;
    }),
    sendFollowUpToExecutor: vi.fn(async (task, prompt) => {
      events.push(`send:${task.id}`);
      sentPrompts.push({ taskId: task.id, prompt });
      task.status = "running";
      return true;
    }),
    interruptTask: vi.fn(async (task) => {
      interruptedIds.push(task.id);
      events.push(`interrupt:${task.id}`);
      task.status = "awaiting_review";
    }),
    resumeTaskWithPrompt: vi.fn(async (task, prompt) => {
      sentPrompts.push({ taskId: task.id, prompt });
      task.status = "running";
      return true;
    }),
    getLatestReplyExcerpt: vi.fn(async (task) => `${task.name}最近回复摘要`),
    cancelTask: vi.fn(async (task) => {
      task.status = "cancelled";
    }),
  };

  const runner = new CollabRunner(io, callbacks, clock);
  const runId = runner.startRun({
    projectId: "p1",
    objective: "做小红书收益视频和图文",
    originalPrompt: "做小红书收益视频和图文",
    difficulty: 4,
    limits: { parallelWorkers: true },
    parallelWorkers: true,
    allowVerify: false,
    permissionMode: "full_access",
  });
  void runId;
  const id = runner.getSnapshot()[0].runId;
  return { runner, id, tasks, sentPrompts, interruptedIds, events };
}

describe("协同总入口：对总控说话调整子 Agent", () => {
  test("纯函数：sanitizeSteerActionsJs 白名单过滤、all 展开、同目标合并取 now，prompt 包装带隔离约束", () => {
    const out = sanitizeSteerActionsJs(
      [
        { targetTaskId: "bad", instruction: "幻觉", urgency: "now" },
        { targetTaskId: "t1", instruction: "改 A", urgency: "checkpoint" },
        { targetTaskId: "t1", instruction: "改 B", urgency: "now" },
        { targetTaskId: "all", instruction: "跑测试", urgency: "checkpoint" },
      ],
      ["t1", "t2"],
    );
    expect(out.map((a) => a.targetTaskId)).toEqual(["t1", "t2"]);
    expect(out[0].urgency).toBe("now");
    expect(out[0].instruction).toContain("改 A");
    expect(out[0].instruction).toContain("改 B");
    expect(out[0].instruction).toContain("跑测试");
    expect(out[1].urgency).toBe("checkpoint");
    const p = buildSteerPromptForWorker("目标X", "只做图文");
    expect(p).toContain("只做图文");
    expect(p).toContain("目标X");
    expect(p).toContain("不要执行 git commit");
  });

  test("并行多 Worker 活跃推进中：温和 checkpoint 不立即打断，各目标当前轮停下后分别下发，全做完才进 Review", async () => {
    const h = makeSteerHarness({
      decide: async () => ({
        replyToUser: "安排：图文继续打磨，发布先收尾待命。",
        actions: [
          { targetTaskId: "w_2", instruction: "优先打磨图文卡片排版", urgency: "checkpoint" },
          { targetTaskId: "w_3", instruction: "完成最小收尾后停下待命，不再推进发布", urgency: "checkpoint" },
          { targetTaskId: "ghost_task", instruction: "幻觉目标不应收到", urgency: "now" },
        ],
      }),
    });
    await waitUntil(() => h.tasks.length === 3 && h.runner.getRun(h.id)?.stage === "executing");
    const [t1, t2, t3] = h.tasks; // t1=QMT截图, t2=图文, t3=发布

    const res = await h.runner.steerFromUser(h.id, "发布那块先停停，图文再打磨好看点");
    expect(res.ok).toBe(true);
    expect(res.replyText).toContain("等待当前轮结束后自动下发");
    // 三个目标还在 running，温和纠偏绝不立即写入
    expect(h.sentPrompts.length).toBe(0);
    expect(h.interruptedIds.length).toBe(0);
    expect(h.runner.getRun(h.id)?.pendingSteers?.length).toBe(2);

    // 只有图文 t2 当前轮停下 → 只给 t2 下发，t3 仍不下发、也不进 Review
    t2.status = "awaiting_review";
    await waitUntil(() => h.sentPrompts.some((p) => p.taskId === t2.id));
    expect(h.sentPrompts.some((p) => p.taskId === t3.id)).toBe(false);
    expect(h.runner.getRun(h.id)?.stage).toBe("executing");
    expect(h.events).not.toContain("review");

    // t3 也停下 → 给 t3 下发；发布任务再跑完 → 所有轮结束后才进入 Reviewer
    t3.status = "idle";
    await waitUntil(() => h.sentPrompts.some((p) => p.taskId === t3.id));
    expect(h.sentPrompts.find((p) => p.taskId === t2.id)?.prompt).toContain("优先打磨图文卡片排版");
    expect(h.sentPrompts.find((p) => p.taskId === t3.id)?.prompt).toContain("停下待命");
    expect(h.sentPrompts.every((p) => p.taskId !== "ghost_task")).toBe(true);
    expect(h.runner.getRun(h.id)?.pendingSteers?.length).toBe(0);

    // 所有任务完成本轮 → 现在才允许 Review
    for (const t of h.tasks) t.status = "awaiting_review";
    await waitUntil(() => h.events.includes("review"));
    const firstSendIdx = h.events.findIndex((e) => e.startsWith("send:"));
    const reviewIdx = h.events.indexOf("review");
    expect(firstSendIdx).toBeGreaterThanOrEqual(0);
    expect(reviewIdx).toBeGreaterThan(firstSendIdx);
    const run = h.runner.getRun(h.id)!;
    expect((run.steerEpoch ?? 0)).toBeGreaterThan(0);
    expect(run.steerMessages?.[0]).toMatchObject({ role: "user" });
    expect(run.steerMessages?.some((m) => m.role === "hub" && m.text.includes("等待当前轮结束后自动下发"))).toBe(true);
    expect(run.steerMessages?.some((m) => m.role === "hub" && m.text.includes("自动下发调整指令给"))).toBe(true);
    // 无关的 t1 从未收到过干预指令
    expect(h.sentPrompts.some((p) => p.taskId === t1.id)).toBe(false);
    await h.runner.cancelRun(h.id);
  });

  test("急话 urgency=now：只对目标子 Agent 发 ESC 打断再下发，不碰无关 Worker", async () => {
    const h = makeSteerHarness({
      decide: async () => ({
        replyToUser: "已让图文马上改方向。",
        actions: [{ targetTaskId: "w_2", instruction: "立即停下当前配色，改用白底卡片", urgency: "now" }],
      }),
    });
    await waitUntil(() => h.tasks.length === 3 && h.runner.getRun(h.id)?.stage === "executing");

    const res = await h.runner.steerFromUser(h.id, "图文那个立刻停下改白底");
    expect(res.ok).toBe(true);
    expect(h.interruptedIds).toEqual(["w_2"]);
    expect(h.sentPrompts.map((p) => p.taskId)).toEqual(["w_2"]);
    expect(h.sentPrompts[0].prompt).toContain("改用白底卡片");
    expect(res.replyText).toContain("已下发");
    expect(h.runner.getRun(h.id)?.pendingSteers?.length).toBe(0);
    await h.runner.cancelRun(h.id);
  });

  test("input_required 权限弹窗保护：不 ESC 也不写指令，留队列待处理完后自动补发", async () => {
    const h = makeSteerHarness({
      decide: async () => ({
        replyToUser: "会调整发布任务。",
        actions: [{ targetTaskId: "w_3", instruction: "先把 README 写好", urgency: "now" }],
      }),
    });
    await waitUntil(() => h.tasks.length === 3 && h.runner.getRun(h.id)?.stage === "executing");
    const t3 = h.tasks[2];
    t3.status = "input_required";

    const res = await h.runner.steerFromUser(h.id, "发布那个马上先写 README");
    expect(res.ok).toBe(true);
    expect(res.replyText).toContain("待权限/提问处理后再下发");
    expect(h.interruptedIds.length).toBe(0);
    expect(h.sentPrompts.length).toBe(0);
    expect(h.runner.getRun(h.id)?.pendingSteers?.length).toBe(1);

    // 用户在窗口处理完权限菜单后 → 自动补发出去
    t3.status = "awaiting_review";
    await waitUntil(() => h.sentPrompts.some((p) => p.taskId === "w_3"), 2500);
    expect(h.runner.getRun(h.id)?.pendingSteers?.length).toBe(0);
    await h.runner.cancelRun(h.id);
  });

  test("纯进度问答：actions 为空时不写任何子 Agent、不重启执行轮，直接回执答复", async () => {
    const h = makeSteerHarness({
      decide: async () => ({
        replyToUser: "QMT 截图还在跑，图文和发布正在并行推进中。",
        actions: [],
      }),
    });
    await waitUntil(() => h.tasks.length === 3 && h.runner.getRun(h.id)?.stage === "executing");
    const res = await h.runner.steerFromUser(h.id, "现在进度怎么样了？");
    expect(res.ok).toBe(true);
    expect(res.replyText).toContain("QMT 截图还在跑");
    expect(h.sentPrompts.length).toBe(0);
    expect(h.interruptedIds.length).toBe(0);
    expect(h.runner.getRun(h.id)?.pendingSteers?.length ?? 0).toBe(0);
    expect(h.runner.getRun(h.id)?.steerMessages?.slice(-2).map((m) => m.role)).toEqual(["user", "hub"]);
    await h.runner.cancelRun(h.id);
  });

  test("总控裁决模型异常时不盲目给任何子 Agent 写指令，如实报错并记入对话流", async () => {
    const h = makeSteerHarness({
      decide: async () => {
        throw new Error("planner timeout");
      },
    });
    await waitUntil(() => h.tasks.length === 3 && h.runner.getRun(h.id)?.stage === "executing");
    const res = await h.runner.steerFromUser(h.id, "全部推倒重来");
    expect(res.ok).toBe(false);
    expect(res.error).toContain("没有给任何子 Agent 写入指令");
    expect(h.sentPrompts.length).toBe(0);
    expect(h.runner.getRun(h.id)?.steerMessages?.slice(-1)[0].role).toBe("hub");
    await h.runner.cancelRun(h.id);
  });

  test("尚未启动子 Agent 时说话：补充要求并入 objective 并触发 Planner 按新目标重规划", async () => {
    const runPlanner = vi.fn(async (_o: string) => ({ ...makePlan(), goal: "重规划目标" }));
    const h = makeSteerHarness();
    void runPlanner;
    // 用空 workerTaskIds 构造一个暂停态 run 注入 hydrate
    const idleRun = {
      ...({
        runId: "run_pre",
        projectId: "p1",
        objective: "原始目标",
        originalPrompt: "原始目标",
        stage: "paused_budget",
        statusNote: "暂停",
        limits: { maxSubtasks: 4, maxFixRounds: 1, maxDurationMinutes: 0, maxTotalTokens: 100000, maxEstimatedCostUsd: 5 },
        parallelWorkers: true,
        verifyCommand: null,
        allowVerify: false,
        permissionMode: "full_access",
        modelId: null,
        plan: null,
        executorTaskId: null,
        workerTaskIds: [],
        fixRoundsCompleted: 0,
        reviews: [],
        startedAt: 1,
        updatedAt: 1,
        stageStartedAt: 1,
        executorStartedAt: 1,
        budgetWindowStartedAt: 1,
        usedTotalTokens: 0,
      } as unknown as CollabRunRecord),
    };
    // 用新的 runner 实例方便断言 runPlanner 入参
    const runPlanSpy = vi.fn(async () => ({ ...makePlan(), goal: "含补充的新方案" }));
    const r2 = new CollabRunner(
      { ...({
        runPlanner: runPlanSpy,
        runReviewer: vi.fn(async () => mkReview()),
        getSessionUsage: vi.fn(async () => ({ totalTokens: 0, contextTokens: 0, durationSecs: 1 })),
        saveRun: vi.fn(async () => {}),
      } as unknown as CollabRunnerIO), ...{} } as CollabRunnerIO,
      {
        ...({
          getTasks: () => [],
          getProjects: () => [{ id: "p1", name: "P", path: "/tmp/p" } as Project],
          submitNewTask: vi.fn(async () => null),
          resumeTaskWithPrompt: vi.fn(async () => false),
          cancelTask: vi.fn(async () => {}),
        } as CollabRunnerCallbacks),
      },
    );
    void h;
    r2.hydrate([idleRun]);
    const res = await r2.steerFromUser("run_pre", "只做图文，不做视频");
    expect(res.ok).toBe(true);
    await waitUntil(() => runPlanSpy.mock.calls.length >= 1);
    expect(r2.getRun("run_pre")?.objective).toContain("只做图文，不做视频");
    expect(r2.getRun("run_pre")?.steerMessages?.some((m) => m.role === "hub" && m.text.includes("Planner"))).toBe(true);
    await r2.cancelRun("run_pre");
  });
});
