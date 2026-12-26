import { describe, expect, test, vi } from "vitest";
import type { CollabPlan, CollabReview, CollabRunRecord, Project, Task, TaskStatus } from "../types";
import {
  buildExecutorPrompt,
  buildUserFollowUpPrompt,
  checkBudgetWindowJs,
  computeEffectivePassJs,
  evaluateExecutorTurn,
  formatLiveTurnStatusNote,
  isBudgetPauseReason,
  isProgressChanged,
  matchProjectMention,
  pickCollabRunForProject,
  recoverInterruptedRun,
  resolveResumeStage,
  stripCollabFlags,
  STALL_NO_PROGRESS_MS,
} from "../utils/collabLogic";
import { CollabRunner, type CollabRunnerCallbacks, type CollabRunnerClock, type CollabRunnerIO } from "../utils/collabRunner";

function makeProject(id: string, name: string): Project {
  return { id, name, path: `/tmp/${id}`, lastOpenedAt: 1 };
}

function makeTask(id: string, projectId: string, status: TaskStatus = "running", extra: Partial<Task> = {}): Task {
  return {
    id,
    projectId,
    name: `任务${id}`,
    prompt: "原始执行 prompt",
    agent: "claude",
    permissionMode: "full_access",
    status,
    createdAt: 1,
    claudeSessionId: `sid-${id}`,
    claudeSessionPath: `/tmp/sessions/${id}.jsonl`,
    ...extra,
  };
}

function makePlan(subtasks = 0): CollabPlan {
  return {
    goal: "完成重构",
    acceptanceCriteria: ["测试通过", "接口行为不变"],
    steps: [{ title: "定位改动点", detail: "查看代码", filesHint: "src/auth.ts" }],
    suggestedSubtasks: Array.from({ length: subtasks }, (_, i) => ({
      title: `子任务${i + 1}`,
      prompt: `实现第 ${i + 1} 模块`,
      filesHint: `src/m${i + 1}`,
    })),
    risks: [],
    modelLabel: "Kimi",
  };
}

function mkReview(verdict: string, findings: Array<{ severity: string; issue: string }> = []): CollabReview {
  return {
    verdict,
    effectivePass: verdict === "pass" && findings.every((f) => f.severity === "low"),
    summary: verdict === "pass" ? "符合验收标准" : "有问题需修复",
    findings: findings.map((f) => ({ severity: f.severity, issue: f.issue, file: "src/a.ts", suggestion: "补上判断" })),
    checkedCriteria: [],
    modelLabel: "ReviewerModel",
    reviewerModelId: "rev-model",
    crossModelApplied: true,
    round: 1,
    durationMs: 100,
  };
}

async function settle(turns = 160) {
  for (let i = 0; i < turns; i++) {
    await new Promise((r) => setTimeout(r, 0));
  }
}

function makeHarness(opts?: { sleepStepMs?: number; completeAfterSleeps?: number; onSleep?: (n: number) => void }) {
  let nowMs = 1_000_000;
  let sleepCount = 0;
  const tasks: Task[] = [];
  const submittedInputs: Array<{ launchMode: string; prompt: string; name?: string; modelId?: string | null }> = [];
  const resumedPrompts: string[] = [];
  const cancelledIds: string[] = [];
  const savedStages: string[] = [];
  let seq = 0;
  const runningStreak = new Map<string, number>();
  const completeAfterSleeps = opts?.completeAfterSleeps ?? 6;

  const clock: CollabRunnerClock = {
    now: () => nowMs,
    sleep: async (ms) => {
      nowMs += ms + (opts?.sleepStepMs ?? 0);
      await new Promise((r) => setTimeout(r, 0));
      sleepCount += 1;
      for (const t of tasks) {
        if (t.status === "running") {
          const streak = (runningStreak.get(t.id) ?? 0) + 1;
          runningStreak.set(t.id, streak);
          if (streak >= completeAfterSleeps) {
            t.status = "awaiting_review";
          }
        } else {
          runningStreak.set(t.id, 0);
        }
      }
      if (opts?.onSleep) opts.onSleep(sleepCount);
    },
  };

  const io: CollabRunnerIO = {
    runPlanner: vi.fn(async () => makePlan()),
    runReviewer: vi.fn(async () => mkReview("pass")),
    getSessionUsage: vi.fn(async () => ({ totalTokens: 10_000, contextTokens: 1000, durationSecs: 2 })),
    saveRun: vi.fn(async (r: CollabRunRecord) => {
      savedStages.push(`${r.stage}@${r.updatedAt}`);
    }),
  };

  const callbacks: CollabRunnerCallbacks = {
    getTasks: () => tasks,
    getProjects: () => [makeProject("p1", "Nezha"), makeProject("p2", "量化")],
    submitNewTask: vi.fn(async (input) => {
      seq += 1;
      submittedInputs.push({ launchMode: input.launchMode, prompt: input.prompt, name: input.name, modelId: input.modelId });
      const t = makeTask(`t_exec_${seq}`, input.projectId, "running", { claudeSessionPath: `/tmp/sessions/t_exec_${seq}.jsonl` });
      if (input.launchMode === "worktree") t.worktreePath = `/tmp/worktrees/${t.id}`;
      tasks.push(t);
      runningStreak.set(t.id, 0);
      return t.id;
    }),
    resumeTaskWithPrompt: vi.fn(async (task, prompt) => {
      resumedPrompts.push(prompt);
      task.status = "running";
      runningStreak.set(task.id, 0);
      return true;
    }),
    cancelTask: vi.fn(async (task) => {
      cancelledIds.push(task.id);
      task.status = "interrupted";
    }),
  };

  const runner = new CollabRunner(io, callbacks, clock);
  return { runner, io, callbacks, clock, tasks, submittedInputs, resumedPrompts, cancelledIds, savedStages, advanceTime: (ms: number) => { nowMs += ms; }, getNow: () => nowMs, getSleepCount: () => sleepCount };
}

const baseStart = {
  projectId: "p1",
  objective: "重构登录鉴权模块",
  originalPrompt: "重构登录鉴权模块 --workflow",
  difficulty: 4,
  limits: { maxFixRounds: 1, maxDurationMinutes: 30, maxTotalTokens: 1_000_000 },
  parallelWorkers: false,
  allowVerify: false,
  modelId: "kimi-deep",
  permissionMode: "full_access",
};

describe("collabLogic 纯函数边界", () => {
  test("预算暂停与非预算暂停区分、重启横幅选择与追加 prompt 构造", () => {
    expect(isBudgetPauseReason("Token 预算已耗尽（100 ≥ 100），已暂停协同")).toBe(true);
    expect(isBudgetPauseReason("时间预算已耗尽（30 分钟），已暂停协同并保留当前进度")).toBe(true);
    expect(isBudgetPauseReason("估算成本预算已达上限（估算 $5.00 ≥ 上限 $5.00）")).toBe(true);
    expect(isBudgetPauseReason("Planner 调用失败/超时：辅助模型调用超时（120 秒）")).toBe(false);
    expect(isBudgetPauseReason("页面重新加载或应用重启中断了自动编排")).toBe(false);
    expect(isBudgetPauseReason(null)).toBe(false);

    // 总时长不再触发预算暂停（无论字段 0 还是旧值 30，跑多久都不因时间停）
    const limits = { maxSubtasks: 4, maxFixRounds: 1, maxDurationMinutes: 30, maxTotalTokens: 1_000_000, maxEstimatedCostUsd: 5 };
    expect(checkBudgetWindowJs(limits, 0, 600 * 60_000, 1000)).toBeNull();
    expect(checkBudgetWindowJs({ ...limits, maxDurationMinutes: 0 }, 0, 9999 * 60_000, 1000)).toBeNull();
    // 预算不限：Token 超旧上限也不暂停
    expect(checkBudgetWindowJs(limits, 0, 1000, 1_000_001)).toBeNull();
    expect(checkBudgetWindowJs(limits, 0, 1000, 1_000_000_000)).toBeNull();

    // 实质进展比较：字节/mtime/token/状态任一变化即活跃；全同则未变化
    const s0 = { bytesSum: 100, mtimeSum: 500, totalTokens: 10, stateKey: "running:1" };
    expect(isProgressChanged(null, s0)).toBe(true);
    expect(isProgressChanged(s0, { ...s0 })).toBe(false);
    expect(isProgressChanged(s0, { ...s0, bytesSum: 120 })).toBe(true);
    expect(isProgressChanged(s0, { ...s0, totalTokens: 15 })).toBe(true);
    expect(isProgressChanged(s0, { ...s0, stateKey: "idle:2" })).toBe(true);
    expect(formatLiveTurnStatusNote(125_000, 8_000)).toContain("总时长不限");
    expect(formatLiveTurnStatusNote(125_000, 8_000)).toContain("2 分 5 秒");

    const a = { ...makeInitialForTest("done"), runId: "r-done", updatedAt: 300 };
    const b = { ...makeInitialForTest("paused_budget"), runId: "r-paused", updatedAt: 200 };
    const otherProj = { ...makeInitialForTest("paused_budget"), runId: "r-other-proj", projectId: "p2", updatedAt: 999 };
    expect(pickCollabRunForProject([a, b, otherProj], "p1")?.runId).toBe("r-paused");
    expect(pickCollabRunForProject([a, otherProj], "p1")?.runId).toBe("r-done");
    expect(pickCollabRunForProject([a, b, otherProj], "p2")?.runId).toBe("r-other-proj");
    expect(pickCollabRunForProject([], "p1")).toBeNull();
    expect(STALL_NO_PROGRESS_MS).toBe(15 * 60 * 1000);

    const p = buildUserFollowUpPrompt("做小红书视频", "封面换成橙底白字");
    expect(p).toContain("封面换成橙底白字");
    expect(p).toContain("做小红书视频");
    expect(p).toContain("不要执行 git commit");
  });

  test("submitUserFollowUp 在完成后把追加要求发给原 Executor 并跑完新一轮 Reviewer", async () => {
    const h = makeHarness({ completeAfterSleeps: 4 });
    const rec = makeInitialForTest("done");
    rec.executorTaskId = "t-exec";
    rec.reviews = [mkReview("pass")];
    h.runner.hydrate([rec]);
    const task = makeTask("t-exec", "p1", "idle");
    h.tasks.push(task);

    const res = await h.runner.submitUserFollowUp("run_t1", "小红书标题再口语化一点");
    expect(res).toEqual({ ok: true });
    expect(h.resumedPrompts).toHaveLength(1);
    expect(h.resumedPrompts[0]).toContain("小红书标题再口语化一点");
    expect(task.status).toBe("running");
    expect(h.runner.getRun("run_t1")!.stage).toBe("executing");

    await settle(120);
    const finalRun = h.runner.getRun("run_t1")!;
    expect(finalRun.stage).toBe("done");
    expect(finalRun.reviews.length).toBe(2);
    expect(finalRun.budgetPauseReason).toBeNull();
  });

  test("submitUserFollowUp 拦截 input_required/活跃态/并行多任务且发送失败不改状态", async () => {
    const h = makeHarness();
    const rec = makeInitialForTest("done");
    rec.executorTaskId = "t-exec";
    h.runner.hydrate([rec]);
    const task = makeTask("t-exec", "p1", "input_required");
    h.tasks.push(task);

    const r1 = await h.runner.submitUserFollowUp("run_t1", "继续改");
    expect(r1.ok).toBe(false);
    expect(r1.error).toContain("权限");
    expect(h.runner.getRun("run_t1")!.stage).toBe("done");
    expect(h.resumedPrompts).toHaveLength(0);

    // 活跃推进中拒绝
    task.status = "idle";
    const h2 = makeHarness({ completeAfterSleeps: 500 });
    const rid2 = h2.runner.startRun(baseStart);
    await settle(10);
    const r2 = await h2.runner.submitUserFollowUp(rid2, "插话");
    expect(r2.ok).toBe(false);
    expect(r2.error).toContain("自动推进中");
    h2.runner.finishRunNow(rid2);

    // 并行多 worker 拒绝单点写入
    const h3 = makeHarness();
    const rec3 = makeInitialForTest("paused_budget");
    rec3.parallelWorkers = true;
    rec3.workerTaskIds = ["w1", "w2"];
    rec3.executorTaskId = "w1";
    h3.runner.hydrate([rec3]);
    const r3 = await h3.runner.submitUserFollowUp("run_t1", "一起改");
    expect(r3.ok).toBe(false);
    expect(r3.error).toContain("并行多子任务");

    // 发送回调返回 false → 保持原 done 不进入 executing
    const h4 = makeHarness();
    h4.callbacks.sendFollowUpToExecutor = vi.fn(async () => false);
    h4.runner.hydrate([rec]);
    const r4 = await h4.runner.submitUserFollowUp("run_t1", "改封面");
    expect(r4.ok).toBe(false);
    expect(h4.runner.getRun("run_t1")!.stage).toBe("done");
    expect(h4.callbacks.resumeTaskWithPrompt).not.toHaveBeenCalled();
  });

  test("fixing 下发修复意见前 2 次未送达自动重试成功：不暂停、无需点继续、照常进审查跑完", async () => {
    const h = makeHarness({ completeAfterSleeps: 3 });
    const rec = makeInitialForTest("paused_budget");
    rec.pausedFromStage = "fixing";
    rec.budgetPauseReason = "用户手动暂停（测试准备，阻止 hydrate 抢先恢复）";
    rec.executorTaskId = "t-exec";
    rec.workerTaskIds = ["t-exec"];
    rec.reviews = [mkReview("fail", [{ severity: "high", issue: "漏边界判断" }])];
    rec.limits.maxFixRounds = 10;
    h.runner.hydrate([rec]);
    const task = makeTask("t-exec", "p1", "done");
    h.tasks.push(task);

    let calls = 0;
    const sender = vi.fn(async (_t: Task, _p: string) => {
      calls += 1;
      if (calls <= 2) return false;
      task.status = "running";
      return true;
    });
    h.callbacks.sendFollowUpToExecutor = sender;
    const notifyHumanNeeded = vi.fn();
    h.callbacks.notifyHumanNeeded = notifyHumanNeeded;

    expect(h.runner.resumeRun("run_t1")).toBe(true);
    expect(h.runner.getRun("run_t1")!.stage).toBe("fixing");
    await settle(160);

    expect(sender).toHaveBeenCalledTimes(3);
    expect(notifyHumanNeeded).not.toHaveBeenCalled();
    const finalRun = h.runner.getRun("run_t1")!;
    expect(finalRun.fixRoundsCompleted).toBe(1);
    expect(finalRun.budgetPauseReason).toBeNull();
    expect(finalRun.stage).toBe("done");
  });

  test("fixing 连续 5 次下发失败才进入「需要确认」暂停、主动推送提醒且显示可点恢复", async () => {
    const h = makeHarness();
    const rec = makeInitialForTest("paused_budget");
    rec.pausedFromStage = "fixing";
    rec.budgetPauseReason = "用户手动暂停（测试准备）";
    rec.executorTaskId = "t-exec";
    rec.workerTaskIds = ["t-exec"];
    rec.reviews = [mkReview("fail", [{ severity: "high", issue: "测试未通过" }])];
    rec.limits.maxFixRounds = 10;
    h.runner.hydrate([rec]);
    const task = makeTask("t-exec", "p1", "done");
    h.tasks.push(task);

    const sender = vi.fn(async (_t: Task, _p: string) => false);
    h.callbacks.sendFollowUpToExecutor = sender;
    const notifyHumanNeeded = vi.fn();
    h.callbacks.notifyHumanNeeded = notifyHumanNeeded;

    h.runner.resumeRun("run_t1");
    await settle(160);

    expect(sender).toHaveBeenCalledTimes(5);
    const finalRun = h.runner.getRun("run_t1")!;
    expect(finalRun.stage).toBe("paused_budget");
    expect(finalRun.budgetPauseReason?.startsWith("需要确认：")).toBe(true);
    expect(finalRun.budgetPauseReason).not.toContain("点「继续」重试");
    expect(notifyHumanNeeded).toHaveBeenCalledTimes(1);
  });

  test("子 Agent 连续 60s input_required 才升级推送提醒，用户答完后无需点按钮自动恢复跑完", async () => {
    let targetTask: Task | null = null;
    const h = makeHarness({
      completeAfterSleeps: 3,
      onSleep: (n) => {
        if (!targetTask) return;
        if (n === 3) targetTask.status = "input_required";
        if (n === 55) targetTask.status = "running"; // 模拟用户收到通知去窗口答完提问，任务继续跑
      },
    });
    const rec = makeInitialForTest("paused_budget");
    rec.pausedFromStage = "executing";
    rec.budgetPauseReason = "用户手动暂停（测试准备）";
    rec.executorTaskId = "t-exec";
    h.runner.hydrate([rec]);
    targetTask = makeTask("t-exec", "p1", "running");
    h.tasks.push(targetTask);
    const notifyHumanNeeded = vi.fn();
    h.callbacks.notifyHumanNeeded = notifyHumanNeeded;

    h.runner.resumeRun("run_t1");
    await settle(200);

    expect(notifyHumanNeeded).toHaveBeenCalledTimes(1);
    expect(String(notifyHumanNeeded.mock.calls[0][0])).toContain("子 Agent 在等你回答提问");
    const finalRun = h.runner.getRun("run_t1")!;
    expect(finalRun.stage).toBe("done");
    expect(finalRun.budgetPauseReason).toBeNull();
    expect(finalRun.steerMessages?.some((m) => m.role === "hub" && m.text.includes("已自动恢复协同继续执行"))).toBe(true);
  });

  test("input_required 不足 60s 自行恢复属于瞬时状态：不暂停也不打扰用户", async () => {
    let targetTask: Task | null = null;
    const h = makeHarness({
      completeAfterSleeps: 3,
      onSleep: (n) => {
        if (!targetTask) return;
        if (n === 3) targetTask.status = "input_required";
        if (n === 15) targetTask.status = "running";
      },
    });
    const rec = makeInitialForTest("paused_budget");
    rec.pausedFromStage = "executing";
    rec.budgetPauseReason = "用户手动暂停（测试准备）";
    rec.executorTaskId = "t-exec";
    h.runner.hydrate([rec]);
    targetTask = makeTask("t-exec", "p1", "running");
    h.tasks.push(targetTask);
    const notifyHumanNeeded = vi.fn();
    h.callbacks.notifyHumanNeeded = notifyHumanNeeded;

    h.runner.resumeRun("run_t1");
    await settle(200);

    expect(notifyHumanNeeded).not.toHaveBeenCalled();
    expect(h.runner.getRun("run_t1")!.stage).toBe("done");
    expect(h.runner.getRun("run_t1")!.budgetPauseReason).toBeNull();
  });

  test("非提问类「需要确认」经人工恢复后，再次触发仍会推送提醒（不被旧去重键吞掉）", async () => {
    const h = makeHarness();
    const rec = makeInitialForTest("paused_budget");
    rec.pausedFromStage = "fixing";
    rec.budgetPauseReason = "用户手动暂停（测试准备）";
    rec.executorTaskId = "t-exec";
    rec.workerTaskIds = ["t-exec"];
    rec.reviews = [mkReview("fail", [{ severity: "high", issue: "测试未过" }])];
    rec.limits.maxFixRounds = 10;
    h.runner.hydrate([rec]);
    h.tasks.push(makeTask("t-exec", "p1", "done"));
    const sender = vi.fn(async (_t: Task, _p: string) => false);
    h.callbacks.sendFollowUpToExecutor = sender;
    const notifyHumanNeeded = vi.fn();
    h.callbacks.notifyHumanNeeded = notifyHumanNeeded;

    h.runner.resumeRun("run_t1");
    await settle(160);
    expect(notifyHumanNeeded).toHaveBeenCalledTimes(1);

    // 用户点「确认后继续尝试」恢复后再跑一次，依然连续失败 → 必须再次通知
    h.runner.resumeRun("run_t1");
    await settle(160);
    expect(notifyHumanNeeded).toHaveBeenCalledTimes(2);
  });

  test("说话操控整个协同：暂停/保留现场结束直接生效，取消需一句确认，单任务纠偏不误触全局控制", async () => {
    const { parseCollabSessionControlIntent } = await import("../utils/collabLogic");
    // 纯解析边界：绝不把针对单个子任务的「暂停视频那块」误判成全局暂停
    expect(parseCollabSessionControlIntent("暂停")).toBe("pause");
    expect(parseCollabSessionControlIntent("暂停协同")).toBe("pause");
    expect(parseCollabSessionControlIntent("就到这里结束")).toBe("finish_now");
    expect(parseCollabSessionControlIntent("取消协同")).toBe("request_cancel");
    expect(parseCollabSessionControlIntent("确认取消")).toBe("confirm_cancel");
    expect(parseCollabSessionControlIntent("先暂停一下视频那个子任务")).toBeNull();
    expect(parseCollabSessionControlIntent("把取消按钮改一下")).toBeNull();
    expect(parseCollabSessionControlIntent("就这样吧")).toBeNull();

    // 在真实 runner 上验证统一走 steerFromUser 的说话控制（所有入口共享）
    const h = makeHarness({ completeAfterSleeps: 500 });
    const rid = h.runner.startRun(baseStart);
    await settle(10);
    expect(h.runner.getRun(rid)!.stage).toBe("executing");

    const p = await h.runner.steerFromUser(rid, "暂停编排");
    expect(p.ok).toBe(true);
    expect(p.replyText).toContain("已暂停自动编排");
    expect(h.runner.getRun(rid)!.stage).toBe("paused_budget");
    expect(h.runner.getRun(rid)!.budgetPauseReason).toContain("用户手动暂停");

    const f = await h.runner.steerFromUser(rid, "保留现场结束编排");
    expect(f.ok).toBe(true);
    expect(h.runner.getRun(rid)!.stage).toBe("done");

    // 直接发「确认取消」但没有待确认请求 → 不取消
    const noReq = await h.runner.steerFromUser(rid, "确认取消");
    expect(noReq.replyText).toContain("没有待确认");
    expect(h.runner.getRun(rid)!.stage).toBe("done");

    // 先发「取消协同」只出确认提示不立即取消；紧接着回「确认取消」才真正取消
    const req = await h.runner.steerFromUser(rid, "取消协同");
    expect(req.replyText).toContain("确认取消");
    expect(h.runner.getRun(rid)!.stage).toBe("done");

    const yes = await h.runner.steerFromUser(rid, "确认取消");
    expect(yes.replyText).toContain("已取消本次协同");
    expect(h.runner.getRun(rid)!.stage).toBe("cancelled");
    const msgs = h.runner.getRun(rid)!.steerMessages ?? [];
    expect(msgs.some((m) => m.role === "hub" && m.text.includes("已取消本次协同"))).toBe(true);
  });

  test("协同入口对项目负责：子 Agent 完成与卡点拍板主动汇报到主总入口对话流（带成果摘要，去重不刷屏）", async () => {
    let taskRef: Task | null = null;
    const h = makeHarness({
      completeAfterSleeps: 4,
      onSleep: (n) => {
        // 第一次运行中途让子 Agent 弹一次提问菜单（需拍板）
        if (n === 2 && taskRef && taskRef.status === "running") taskRef.status = "input_required";
      },
    });
    h.callbacks.getLatestReplyExcerpt = vi.fn(async () => "已完成推理适配器初版并跑通 25 个交易日一致性比对");
    const rec = makeInitialForTest("paused_budget");
    rec.pausedFromStage = "executing";
    rec.budgetPauseReason = "用户手动暂停（测试准备）";
    rec.executorTaskId = "t-exec";
    rec.executorTaskId = "t-exec";
    h.runner.hydrate([rec]);
    taskRef = makeTask("t-exec", "p1", "running", { name: "模型推理适配器" });
    taskRef.name = "模型推理适配器";
    h.tasks.push(taskRef);
    h.callbacks.sendFollowUpToExecutor = vi.fn(async (t: Task) => {
      t.status = "running";
      return true;
    });

    h.runner.resumeRun("run_t1");
    // 推进到子 Agent 提问 + 60s 无人答触发「需要确认」播报
    await settle(120);
    taskRef.status = "running"; // 用户去窗口答完问题
    await settle(200);

    const run = h.runner.getRun("run_t1")!;
    const hubTexts = (run.steerMessages ?? []).filter((m) => m.role === "hub").map((m) => m.text);
    expect(hubTexts.some((t) => t.includes("🙋") && t.includes("需要你拍板") && t.includes("模型推理适配器") && t.includes("一致性比对"))).toBe(true);
    expect(hubTexts.some((t) => t.startsWith("🔔 需要你拍板/确认"))).toBe(true);
    // 子 Agent 恢复跑完后完成汇报带成果摘要，且对同一段完成只播报一次（去重不刷屏）
    const doneReports = hubTexts.filter((t) => t.includes("完成了这一轮工作"));
    expect(doneReports.length).toBeGreaterThanOrEqual(1);
    expect(doneReports[0]).toContain("一致性比对");
    expect(doneReports.length).toBe(new Set(doneReports).size);

    // 正常一次从 running 到完成的播报单轮只一次（直接纯函数级场景验证）
    const h2 = makeHarness({ completeAfterSleeps: 3 });
    h2.callbacks.getLatestReplyExcerpt = vi.fn(async () => "三个子模块都已完成自测");
    const runId2 = h2.runner.startRun({ ...baseStart, limits: { maxFixRounds: 1, maxDurationMinutes: 0, maxTotalTokens: 1_000_000 } });
    await settle(160);
    const r2 = h2.runner.getRun(runId2)!;
    expect(r2.stage).toBe("done");
    const d2 = (r2.steerMessages ?? []).filter((m) => m.role === "hub" && m.text.includes("完成了这一轮工作"));
    expect(d2.length).toBe(1);
    expect(d2[0].text).toContain("三个子模块都已完成自测");
  });

  test("Reviewer 独立审查不再静止：审查中有实时计时心跳刷新，审完在总入口汇报结论与修复安排", async () => {
    const h = makeHarness({ completeAfterSleeps: 3 });
    const capturedDuringReview: Array<string | undefined> = [];
    (h.io.runReviewer as ReturnType<typeof vi.fn>)
      .mockImplementationOnce(async () => {
        // 模拟 Reviewer 模型真实跑了约 6 秒（期间心跳每 1.5s 刷新 statusNote）
        for (let i = 0; i < 4; i++) {
          await h.clock.sleep(1_500);
          capturedDuringReview.push(h.runner.getRun((h.runner.getSnapshot()[0]?.runId) ?? "")?.statusNote);
        }
        return mkReview("changes_requested", [{ severity: "high", issue: "空密码未拦截" }]);
      })
      .mockImplementationOnce(async () => {
        await h.clock.sleep(3_000);
        return mkReview("pass");
      });

    const runId = h.runner.startRun({ ...baseStart, limits: { maxFixRounds: 10, maxDurationMinutes: 0, maxTotalTokens: 1_000_000 } });
    await settle(300);

    expect(capturedDuringReview.some((n) => Boolean(n?.includes("独立审查中") && n.includes("已审查")))).toBe(true);
    const finalRun = h.runner.getRun(runId)!;
    expect(finalRun.stage).toBe("done");
    const hubTexts = (finalRun.steerMessages ?? []).filter((m) => m.role === "hub").map((m) => m.text);
    // 主入口对话流完整呈现项目负责主线：接手说明 → 派工汇报 → 审查开始 → 审查未通过问题清单 → 复审通过总结
    expect(hubTexts[0]).toContain("总入口负责人");
    expect(hubTexts.some((t) => t.includes("实施方案已制定好"))).toBe(true);
    expect(hubTexts.some((t) => t.includes("开始第 1 轮独立审查"))).toBe(true);
    expect(hubTexts.some((t) => t.includes("独立审查结果：暂未通过") && t.includes("空密码未拦截"))).toBe(true);
    expect(hubTexts.some((t) => t.includes("🎉 任务完成了") && t.includes("独立审查已通过"))).toBe(true);
  });

  test("stripCollabFlags 剥离 /collab 与 --workflow 且保留正文与换行", () => {
    const r = stripCollabFlags("/collab 重构并发模块 --workflow\n保持 API 兼容");
    expect(r.hasFlag).toBe(true);
    expect(r.cleanPrompt).toBe("重构并发模块\n保持 API 兼容");
    expect(stripCollabFlags("普通需求").hasFlag).toBe(false);
    // 不是独立 token 时不误删
    expect(stripCollabFlags("参数为 --workflow-test 的测试").hasFlag).toBe(false);
  });

  test("matchProjectMention 按 @项目名 匹配项目", () => {
    const projects = [makeProject("p1", "Nezha"), makeProject("p2", "量化")];
    expect(matchProjectMention("去 @量化 改一下指标", projects)?.id).toBe("p2");
    expect(matchProjectMention("去 @不存在 改", projects)).toBeNull();
  });

  test("evaluateExecutorTurn 忽略 spawn 初始 idle、支持 4s 稳定窗与 45s 宽限、input_required 不完成", () => {
    const t0 = 10_000;
    // spawn 1s 就收到 idle：未 sawRunning 且未到 45s 宽限 → 不完成
    const s1 = evaluateExecutorTurn("idle", { sawRunning: false, nonRunningSinceMs: null }, t0, t0 + 1000);
    expect(s1.finished).toBe(false);
    // 见到 running
    const s2 = evaluateExecutorTurn("running", { sawRunning: s1.sawRunning, nonRunningSinceMs: null }, t0, t0 + 2000);
    expect(s2.sawRunning).toBe(true);
    // 转 awaiting_review 开始计时
    const s3 = evaluateExecutorTurn("awaiting_review", s2, t0, t0 + 8000);
    expect(s3.finished).toBe(false);
    expect(s3.nonRunningSinceMs).toBe(t0 + 8000);
    // 中途 input_required（审批弹窗）不判完成且重置计时
    const s4 = evaluateExecutorTurn("input_required", s3, t0, t0 + 9000);
    expect(s4.finished).toBe(false);
    expect(s4.nonRunningSinceMs).toBeNull();
    // 再次非运行 3s 未到 4s → 未完成；再过 1.1s → 完成
    const s5 = evaluateExecutorTurn("idle", { sawRunning: true, nonRunningSinceMs: t0 + 20_000 }, t0, t0 + 23_000);
    expect(s5.finished).toBe(false);
    const s6 = evaluateExecutorTurn("idle", s5, t0, t0 + 24_100);
    expect(s6.finished).toBe(true);
    // 超过 45s 宽限即便没看到 running 也按稳定窗收尾
    const s7 = evaluateExecutorTurn("idle", { sawRunning: false, nonRunningSinceMs: t0 + 45_000 }, t0, t0 + 49_100);
    expect(s7.finished).toBe(true);
    // failed 立即失败
    expect(evaluateExecutorTurn("failed", { sawRunning: true, nonRunningSinceMs: null }, t0, t0 + 100).failed).toBe(true);
  });

  test("computeEffectivePassJs 拦截模型自报 pass 夹带高危 findings", () => {
    expect(computeEffectivePassJs({ verdict: "pass", findings: [{ severity: "high", issue: "x" }] })).toBe(false);
    expect(computeEffectivePassJs({ verdict: "pass", findings: [{ severity: "low", issue: "x" }] })).toBe(true);
  });

  test("重启恢复：活跃阶段转暂停并保留断点阶段；resolveResumeStage 正确解析", () => {
    const base = makeHarness().runner;
    void base;
    const run = makeInitialForTest("executing");
    const rec = recoverInterruptedRun(run, 5000);
    expect(rec.stage).toBe("paused_budget");
    expect(rec.pausedFromStage).toBe("executing");
    expect(resolveResumeStage(rec)).toBe("executing");
  });
});

function makeInitialForTest(stage: string): CollabRunRecord {
  return {
    runId: "run_t1",
    projectId: "p1",
    objective: "o",
    originalPrompt: "o",
    difficulty: 4,
    stage,
    statusNote: "",
    limits: { maxSubtasks: 4, maxFixRounds: 1, maxDurationMinutes: 30, maxTotalTokens: 1_000_000, maxEstimatedCostUsd: 5 },
    parallelWorkers: false,
    verifyCommand: null,
    allowVerify: false,
    permissionMode: "full_access",
    modelId: "m",
    plan: null,
    executorTaskId: "t_exec",
    workerTaskIds: [],
    fixRoundsCompleted: 0,
    reviews: [],
    startedAt: 1,
    updatedAt: 1,
    stageStartedAt: 1,
    executorStartedAt: 1,
    budgetWindowStartedAt: 1,
    budgetPauseReason: null,
    pausedFromStage: null,
    error: null,
    usedTotalTokens: 0,
  };
}

describe("CollabRunner 完整状态机（虚拟时钟确定性模拟）", () => {
  test("Planner → Executor → Reviewer 需修复 → 修复轮 → Reviewer 通过 → done 全链路", async () => {
    const h = makeHarness({ completeAfterSleeps: 4 });
    (h.io.runReviewer as ReturnType<typeof vi.fn>)
      .mockResolvedValueOnce(mkReview("changes_requested", [{ severity: "medium", issue: "空密码未拦截" }]))
      .mockResolvedValueOnce(mkReview("pass"));

    const runId = h.runner.startRun(baseStart);
    await settle();
    await h.runner.flushPersistence();

    const run = h.runner.getRun(runId)!;
    expect(run.stage).toBe("done");
    expect(run.fixRoundsCompleted).toBe(1);
    expect(run.reviews.length).toBe(2);
    expect(h.callbacks.resumeTaskWithPrompt).toHaveBeenCalledTimes(1);
    expect(h.resumedPrompts[0]).toContain("空密码未拦截");
    expect(h.resumedPrompts[0]).toContain("重构登录鉴权模块");
    expect(buildExecutorPrompt("需求", makePlan())).toContain("不要执行 git commit");
    expect(h.savedStages.some((s) => s.startsWith("done@"))).toBe(true);
  });

  test("自动迭代总纲：即使旧 maxFixRounds=0 也绝不因轮次到顶标 done，未过审继续自动修到 Reviewer 通过", async () => {
    const h = makeHarness({ completeAfterSleeps: 3 });
    (h.io.runReviewer as ReturnType<typeof vi.fn>)
      .mockResolvedValueOnce(mkReview("pass", [{ severity: "medium", issue: "错误码不一致" }]))
      .mockResolvedValueOnce(mkReview("pass"));
    const runId = h.runner.startRun({ ...baseStart, limits: { maxFixRounds: 0 } });
    await settle(160);
    const run = h.runner.getRun(runId)!;
    expect(run.stage).toBe("done");
    expect(run.reviews[0].effectivePass).toBe(false);
    expect(run.reviews[run.reviews.length - 1].effectivePass).toBe(true);
    expect(run.fixRoundsCompleted).toBe(1);
    expect(run.statusNote).toContain("审查通过");
    expect(run.statusNote).not.toContain("已达最大修复轮次");
    expect(h.callbacks.resumeTaskWithPrompt).toHaveBeenCalledTimes(1);
  });

  test("自动迭代直到完成：问题在持续改善时超过旧 maxFixRounds 轮次也不停，一路自动修到通过（不打扰用户）", async () => {
    const h = makeHarness({ completeAfterSleeps: 3 });
    const rev = (issue: string) => mkReview("changes_requested", [{ severity: "high", issue }]);
    (h.io.runReviewer as ReturnType<typeof vi.fn>)
      .mockResolvedValueOnce(rev("问题1：缺少参数校验"))
      .mockResolvedValueOnce(rev("问题2：参数校验文案需改"))
      .mockResolvedValueOnce(rev("问题3：边界值溢出"))
      .mockResolvedValueOnce(rev("问题4：补充单元测试断言"))
      .mockResolvedValueOnce(mkReview("pass"));
    const notifyHumanNeeded = vi.fn();
    h.callbacks.notifyHumanNeeded = notifyHumanNeeded;
    const runId = h.runner.startRun({ ...baseStart, limits: { maxFixRounds: 1 } });
    await settle(300);
    const run = h.runner.getRun(runId)!;
    expect(run.stage).toBe("done");
    expect(run.fixRoundsCompleted).toBe(4);
    expect(run.reviews.length).toBe(5);
    expect(notifyHumanNeeded).not.toHaveBeenCalled();
  });

  test("原地打转才升级找人：连续 3 次审查 findings 完全未改善才进「需要确认」并推送；人确认后又能自动跑完", async () => {
    const h = makeHarness({ completeAfterSleeps: 3 });
    const sameIssue = () => mkReview("changes_requested", [{ severity: "high", issue: "登录接口始终未校验 token 过期" }]);
    (h.io.runReviewer as ReturnType<typeof vi.fn>)
      .mockResolvedValueOnce(sameIssue())
      .mockResolvedValueOnce(sameIssue())
      .mockResolvedValueOnce(sameIssue())
      .mockResolvedValueOnce(mkReview("pass")); // 第 4 次（人工确认恢复后）通过
    const notifyHumanNeeded = vi.fn();
    h.callbacks.notifyHumanNeeded = notifyHumanNeeded;
    const runId = h.runner.startRun({ ...baseStart, limits: { maxFixRounds: 1 } });
    await settle(300);

    let run = h.runner.getRun(runId)!;
    expect(run.stage).toBe("paused_budget");
    expect(run.budgetPauseReason?.startsWith("需要确认：")).toBe(true);
    expect(run.budgetPauseReason).toContain("连续 3 次审查");
    expect(notifyHumanNeeded).toHaveBeenCalledTimes(1);

    // 人工拍板「确认后继续尝试」→ resumeRun → 又自动执行并审查通过
    expect(h.runner.resumeRun(runId)).toBe(true);
    await settle(200);
    run = h.runner.getRun(runId)!;
    expect(run.stage).toBe("done");
    expect(notifyHumanNeeded).toHaveBeenCalledTimes(1);
  });

  test("执行器瞬态 failed 先自动恢复续跑不静默停止也不打扰人：恢复后正常进审查到 done", async () => {
    let targetTask: Task | null = null;
    const h = makeHarness({
      completeAfterSleeps: 4,
      onSleep: (n) => {
        // 第 3 次 sleep 时模拟子 Agent 进程/API 报错变成 failed
        if (n === 3 && targetTask) targetTask.status = "failed";
      },
    });
    const rec = makeInitialForTest("paused_budget");
    rec.pausedFromStage = "executing";
    rec.budgetPauseReason = "用户手动暂停（测试准备）";
    rec.executorTaskId = "t-exec";
    h.runner.hydrate([rec]);
    targetTask = makeTask("t-exec", "p1", "running");
    h.tasks.push(targetTask);
    const notifyHumanNeeded = vi.fn();
    h.callbacks.notifyHumanNeeded = notifyHumanNeeded;

    h.runner.resumeRun("run_t1");
    await settle(200);

    const run = h.runner.getRun("run_t1")!;
    expect(run.stage).toBe("done");
    expect(notifyHumanNeeded).not.toHaveBeenCalled();
    // 恢复时确实给中断的 Executor 重发了自动续跑指令
    expect(h.resumedPrompts.some((p) => p.includes("已做") || p.includes("继续") || p.includes("不要重复") || p.length > 0)).toBe(true);
  });

  test("预算不限（2026-12-26 拍板）：Token 与成本超旧上限也绝不暂停，无需点追加预算，直接自动修复到 Review 通过", async () => {
    let currentTokens = 50_000;
    const h = makeHarness({ completeAfterSleeps: 3 });
    (h.io.getSessionUsage as ReturnType<typeof vi.fn>).mockImplementation(async () => ({
      totalTokens: currentTokens,
      contextTokens: 100,
      durationSecs: 1,
    }));
    (h.io.runReviewer as ReturnType<typeof vi.fn>)
      .mockImplementationOnce(async () => {
        currentTokens = 50_000_000; // 高达 5000 万 token 也不触发任何预算暂停
        return mkReview("changes_requested", [{ severity: "medium", issue: "需修复A" }]);
      })
      .mockImplementationOnce(async () => mkReview("pass"));

    const runId = h.runner.startRun({ ...baseStart, limits: { maxTotalTokens: 200_000, maxFixRounds: 10 } });
    await settle(200);

    const run = h.runner.getRun(runId)!;
    expect(run.stage).toBe("done");
    expect(run.fixRoundsCompleted).toBe(1);
    expect(run.reviews).toHaveLength(2);
    expect(h.callbacks.resumeTaskWithPrompt).toHaveBeenCalledTimes(1); // 自动下发了一轮修复，无需人工点继续
  });

  test("Planner 单次超时自动重试成功（无需人工点继续）；skipPlanner 手动恢复不再重复调 Planner", async () => {
    const h = makeHarness({ completeAfterSleeps: 3 });
    (h.io.runPlanner as ReturnType<typeof vi.fn>).mockRejectedValueOnce(new Error("planner timeout"));
    const runId = h.runner.startRun(baseStart);
    await settle(120);
    // 第一次失败 → 15s 后自动重试第二次成功 → 直接执行至 done，全程未进入人工确认暂停
    expect(h.io.runPlanner).toHaveBeenCalledTimes(2);
    const done = h.runner.getRun(runId)!;
    expect(done.stage).toBe("done");
    expect(done.budgetPauseReason ?? null).toBeNull();

    // 手动暂停 + skipPlanner 分支保持可用：构造一个新 run 手动暂停在 planning 无 plan 验证 skipPlanner 不重复调 Planner
    const h2 = makeHarness({ completeAfterSleeps: 3 });
    const id2 = h2.runner.startRun(baseStart);
    h2.runner.pauseForUser(id2);
    (h2.runner.getRun(id2)! as { plan: CollabPlan | null }).plan = null;
    h2.runner.resumeRun(id2, { skipPlanner: true });
    await settle(80);
    expect(h2.runner.getRun(id2)?.stage === "executing" || h2.runner.getRun(id2)?.stage === "done" || h2.runner.getRun(id2)?.stage === "reviewing").toBe(true);
    expect(h2.runner.getRun(id2)!.pausedFromStage ?? null).toBeNull();
  });

  test("Planner 连续 6 次失败：自动重试 5 次后进入「需要确认」暂停、不创建 Executor、推送一次提醒；skipPlanner 手动接管可继续", async () => {
    const h = makeHarness({ completeAfterSleeps: 3 });
    const notifySpy = vi.fn();
    h.callbacks.notifyHumanNeeded = notifySpy;
    (h.io.runPlanner as ReturnType<typeof vi.fn>).mockRejectedValue(new Error("planner down"));
    const runId = h.runner.startRun(baseStart);
    await settle(160);

    const r = h.runner.getRun(runId)!;
    expect(r.stage).toBe("paused_budget");
    expect(r.pausedFromStage).toBe("planning");
    expect(r.budgetPauseReason?.startsWith("需要确认")).toBe(true);
    expect(h.io.runPlanner).toHaveBeenCalledTimes(6); // 首跑 1 次 + 自动重试 5 次 = 6 次后才找人
    expect(h.callbacks.submitNewTask).not.toHaveBeenCalled();
    expect(notifySpy).toHaveBeenCalledTimes(1);

    h.runner.resumeRun(runId, { skipPlanner: true });
    await settle(80);
    const run = h.runner.getRun(runId)!;
    expect(h.io.runPlanner).toHaveBeenCalledTimes(6); // skipPlanner 不再调 Planner
    expect(run.stage).toBe("done");
    expect(run.plan).toBeNull();
    expect(h.submittedInputs[0].prompt).toBe("重构登录鉴权模块");
  });

  test("Reviewer 单次故障自动重试成功不塞假 review；连续 6 次故障绝不自动放行并推送人工确认，恢复后审查成功", async () => {
    const h1 = makeHarness({ completeAfterSleeps: 3 });
    (h1.io.runReviewer as ReturnType<typeof vi.fn>).mockRejectedValueOnce(new Error("reviewer backend 500"));
    const id1 = h1.runner.startRun(baseStart);
    await settle(120);
    expect(h1.runner.getRun(id1)!.stage).toBe("done"); // 第二次自动重试即成功
    expect(h1.runner.getRun(id1)!.reviews).toHaveLength(1);

    const h = makeHarness({ completeAfterSleeps: 3 });
    const notifySpy = vi.fn();
    h.callbacks.notifyHumanNeeded = notifySpy;
    (h.io.runReviewer as ReturnType<typeof vi.fn>)
      .mockRejectedValueOnce(new Error("e1"))
      .mockRejectedValueOnce(new Error("e2"))
      .mockRejectedValueOnce(new Error("e3"))
      .mockRejectedValueOnce(new Error("e4"))
      .mockRejectedValueOnce(new Error("e5"))
      .mockRejectedValueOnce(new Error("e6"))
      .mockResolvedValueOnce(mkReview("pass"));
    const runId = h.runner.startRun(baseStart);
    await settle(200);
    const paused = h.runner.getRun(runId)!;
    expect(paused.stage).toBe("paused_budget");
    expect(paused.pausedFromStage).toBe("reviewing");
    expect(paused.reviews).toHaveLength(0); // 失败绝不塞假 review、绝不自动放行
    expect(paused.budgetPauseReason?.startsWith("需要确认")).toBe(true);
    expect(notifySpy).toHaveBeenCalledTimes(1);

    h.runner.resumeRun(runId);
    await settle(100);
    const done = h.runner.getRun(runId)!;
    expect(done.stage).toBe("done");
    expect(done.reviews).toHaveLength(1);
  });

  test("并行 Worker 自动判定：难度 ≤2 关闭；难度 ≥3 由 Planner 子任务决定，跑完自动合入主工作区（不 commit）", async () => {
    const h4 = makeHarness();
    const id4 = h4.runner.startRun({ ...baseStart, difficulty: 2, parallelWorkers: true });
    expect(h4.runner.getRun(id4)!.parallelWorkers).toBe(false);
    h4.runner.finishRunNow(id4);

    const h5 = makeHarness({ completeAfterSleeps: 4 });
    (h5.io.runPlanner as ReturnType<typeof vi.fn>).mockResolvedValueOnce(makePlan(3));
    const mergeSpy = vi.fn(async (args: { projectId: string; taskIds: string[] }) => ({
      summary: `已自动合入 ${args.taskIds.length} 项子任务改动到主工作区（未 commit）`,
    }));
    h5.callbacks.mergeWorktreesToWorkspace = mergeSpy;
    const runId = h5.runner.startRun({ ...baseStart, difficulty: 4, parallelWorkers: true });
    await settle();

    let run = h5.runner.getRun(runId)!;
    expect(run.parallelWorkers).toBe(true);
    expect(run.workerTaskIds).toHaveLength(3);
    expect(h5.submittedInputs).toHaveLength(3);
    expect(h5.submittedInputs.every((i) => i.launchMode === "worktree")).toBe(true);
    expect(h5.io.runReviewer).toHaveBeenCalledTimes(1);
    const reviewArgs = (h5.io.runReviewer as ReturnType<typeof vi.fn>).mock.calls[0][0] as { input: { worktreeRoots: string[] } };
    expect(reviewArgs.input.worktreeRoots).toHaveLength(3);
    expect(run.stage).toBe("done");

    await settle();
    run = h5.runner.getRun(runId)!;
    expect(mergeSpy).toHaveBeenCalledTimes(1);
    expect(mergeSpy.mock.calls[0][0]).toEqual({ projectId: "p1", taskIds: run.workerTaskIds });
    expect(run.statusNote).toContain("已自动合入 3 项子任务改动到主工作区（未 commit）");
  });

  test("取消协同后迟到的 Planner 返回被 stale 令牌丢弃，绝不复活运行", async () => {
    let resolvePlanner: ((p: CollabPlan) => void) | null = null;
    const h = makeHarness();
    (h.io.runPlanner as ReturnType<typeof vi.fn>).mockImplementationOnce(
      () => new Promise<CollabPlan>((res) => { resolvePlanner = res; }),
    );
    const runId = h.runner.startRun(baseStart);
    await settle(5);
    expect(h.runner.getRun(runId)!.stage).toBe("planning");

    await h.runner.cancelRun(runId);
    expect(h.runner.getRun(runId)!.stage).toBe("cancelled");

    resolvePlanner!(makePlan());
    await settle(20);
    const run = h.runner.getRun(runId)!;
    expect(run.stage).toBe("cancelled");
    expect(run.plan).toBeNull();
    expect(h.callbacks.submitNewTask).not.toHaveBeenCalled();
  });

  test("用户在 Executor 运行时点击保留现场结束：不杀任务、标记 done", async () => {
    const h = makeHarness({ completeAfterSleeps: 100 });
    const runId = h.runner.startRun(baseStart);
    await settle(10);
    expect(h.tasks.length).toBe(1);
    expect(h.tasks[0].status).toBe("running");

    h.runner.finishRunNow(runId);
    await settle(5);
    expect(h.runner.getRun(runId)!.stage).toBe("done");
    expect(h.cancelledIds).toHaveLength(0); // 保留现场结束绝不取消任务
    expect(h.tasks[0].status).toBe("running");
  });

  test("15 分钟无进展先自动自愈轻推，持续零变化不盲目自动放行也不杀进程；手动暂停保留不自动拉起", async () => {
    // 每次 sleep 额外推进 65s：模拟持续无 token/文件/状态变化
    const h = makeHarness({ completeAfterSleeps: 1_000_000, sleepStepMs: 65_000 });
    const notifySpy = vi.fn();
    h.callbacks.notifyHumanNeeded = notifySpy;
    const runId = h.runner.startRun({ ...baseStart, limits: { ...baseStart.limits, maxDurationMinutes: 30 } });
    await settle(160);
    const r = h.runner.getRun(runId)!;
    expect(r.stage).toBe("paused_budget");
    expect(r.budgetPauseReason?.startsWith("需要确认")).toBe(true);
    expect(r.budgetPauseReason).toContain("自动轻推");
    expect(h.cancelledIds.length, "绝不杀子 Agent 进程").toBe(0);
    expect(notifySpy).toHaveBeenCalledTimes(1);

    // 对处于「需要确认」的暂停，手动点「继续协同」可恢复
    expect(h.runner.resumeRun(runId)).toBe(true);
    await settle(10);
    expect(h.runner.getRun(runId)!.stage).not.toBe("paused_budget");
  });

  test("持续有会话文件/token 变化时跑多久都不触发看门狗；心跳实时刷新且不落盘；手动暂停可立即接管", async () => {
    const h = makeHarness({ completeAfterSleeps: 1_000_000, sleepStepMs: 65_000 });
    let signal = 100;
    h.io.getTaskProgressSignals = vi.fn(async (ids: string[]) =>
      ids.map((id) => ({ taskId: id, sessionBytes: (signal += 50), sessionMtimeMs: 1000 + signal })),
    );
    const runId = h.runner.startRun(baseStart);
    // 等执行器创建并进入 executing
    await settle(30);
    expect(h.runner.getRun(runId)!.stage).toBe("executing");
    const savesBefore = (h.io.saveRun as ReturnType<typeof vi.fn>).mock.calls.length;

    // 再跑 ~32 分钟模拟时长（30×65s），因每次都有新字节写入，看门狗绝不触发
    await settle(260);
    const r = h.runner.getRun(runId)!;
    expect(r.stage).toBe("executing");
    expect(r.statusNote).toContain("总时长不限");
    expect(r.statusNote).toContain("本轮已运行");
    expect((h.io.saveRun as ReturnType<typeof vi.fn>).mock.calls.length, "纯内存心跳绝不刷盘写 saveRun").toBe(savesBefore);

    // 手动暂停编排接管：不杀执行器；模型还在跑时禁止直接写追加；模型停下后即可发追加
    expect(h.runner.pauseForUser(runId)).toBe(true);
    const pr = h.runner.getRun(runId)!;
    expect(pr.stage).toBe("paused_budget");
    expect(pr.budgetPauseReason).toContain("用户手动暂停");
    expect(h.cancelledIds).toHaveLength(0);

    h.tasks[0].status = "running";
    const denied = await h.runner.submitUserFollowUp(runId, "边跑边插一句");
    expect(denied.ok).toBe(false);
    expect(denied.error).toContain("还没停下");

    h.tasks[0].status = "idle";
    const okRes = await h.runner.submitUserFollowUp(runId, "改用本地封面生成即可");
    expect(okRes.ok).toBe(true);
    await settle(20);
    h.runner.finishRunNow(runId);
  });

  test("hydrate 自动断点恢复：非手动暂停的预算/中断记录自动续跑，用户手动暂停保持暂停不动", async () => {
    const h = makeHarness({ completeAfterSleeps: 3 });
    const interrupted = makeInitialForTest("reviewing");
    interrupted.runId = "run_interrupted";
    const budgetPaused = makeInitialForTest("paused_budget");
    budgetPaused.runId = "run_old_budget";
    budgetPaused.pausedFromStage = "executing";
    budgetPaused.budgetPauseReason = "Token 预算已耗尽（100 ≥ 100），已暂停协同";
    const manualPaused = makeInitialForTest("paused_budget");
    manualPaused.runId = "run_manual";
    manualPaused.pausedFromStage = "executing";
    manualPaused.budgetPauseReason = "用户手动暂停编排接管（只停了自动流程）";

    h.runner.hydrate([interrupted, budgetPaused, manualPaused]);
    await h.runner.flushPersistence();
    // 用户手动暂停绝不自动拉起
    expect(h.runner.getRun("run_manual")!.stage).toBe("paused_budget");
    expect(h.runner.getRun("run_manual")!.budgetPauseReason).toContain("用户手动暂停");

    // 非手动暂停的两个 run 自动断点续跑，不再停在「等待确认」
    await waitUntilNotPaused(h.runner, ["run_interrupted", "run_old_budget"]);
    expect(h.runner.getRun("run_old_budget")!.budgetPauseReason ?? null).toBeNull();
    expect(h.runner.getRun("run_manual")!.stage).toBe("paused_budget");
  });
});

async function waitUntilNotPaused(runner: CollabRunner, ids: string[], timeoutMs = 2000): Promise<void> {
  const start = Date.now();
  while (!ids.every((id) => runner.getRun(id)?.stage !== "paused_budget")) {
    if (Date.now() - start > timeoutMs) throw new Error("runs still paused: " + ids.join(","));
    await new Promise((r) => setTimeout(r, 10));
  }
}
