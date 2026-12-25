import { describe, expect, test } from "vitest";
import type { CollabRunRecord, Task } from "../types";
import { migrateCollabTaskOwnership } from "../utils/collabLogic";

function task(id: string, extra: Partial<Task> = {}): Task {
  return {
    id,
    projectId: "p1",
    name: id,
    prompt: id,
    agent: "claude",
    permissionMode: "full_access",
    status: "done",
    createdAt: 1,
    ...extra,
  };
}

function run(id: string, stage: string, exec: string | null, workers: string[], parallel = true): CollabRunRecord {
  return {
    runId: id,
    projectId: "p1",
    objective: "目标",
    originalPrompt: "目标",
    stage,
    statusNote: "",
    limits: { maxSubtasks: 4, maxFixRounds: 10, maxDurationMinutes: 0, maxTotalTokens: 1, maxEstimatedCostUsd: 1 },
    parallelWorkers: parallel,
    allowVerify: false,
    permissionMode: "full_access",
    executorTaskId: exec,
    workerTaskIds: workers,
    fixRoundsCompleted: 0,
    reviews: [],
    startedAt: 1,
    updatedAt: 1,
    stageStartedAt: 1,
    executorStartedAt: 1,
    budgetWindowStartedAt: 1,
    usedTotalTokens: 0,
  };
}

describe("已有协同会话迁移（补齐 collabRunId/collabRole）", () => {
  test("按 run 权威清单补齐成员归属并标角色，软删除与普通任务不动；重复执行幂等", () => {
    const tasks = [
      task("normal1"),
      task("w1"), // 并行主执行器（同时在 workerTaskIds 第一个）
      task("w2"), // 并行子 Agent
      task("e1"), // 单执行器
      task("w3", { deleted: true }), // 软删除不碰
      task("orphanW", { prompt: "你是并行 Worker 之一…" }), // 不在任何 run 里的孤儿不乱编归属
    ];
    const runs = [
      run("runA", "done", "w1", ["w1", "w2"], true),
      run("runB", "executing", "e1", [], false),
      run("runC", "cancelled", null, ["w3"], true),
    ];

    const first = migrateCollabTaskOwnership(tasks, runs);
    expect(first.changedIds).toEqual(["w1", "w2", "e1"]);
    const byId = new Map(first.nextTasks.map((t) => [t.id, t]));
    expect(byId.get("w1")).toMatchObject({ collabRunId: "runA", collabRole: "executor" });
    expect(byId.get("w2")).toMatchObject({ collabRunId: "runA", collabRole: "worker" });
    expect(byId.get("e1")).toMatchObject({ collabRunId: "runB", collabRole: "executor" });
    expect(byId.get("normal1")?.collabRunId).toBeUndefined();
    expect(byId.get("w3")?.collabRunId).toBeUndefined();
    expect(byId.get("orphanW")?.collabRunId).toBeUndefined();

    // 第二次运行：无变更且元素引用完全一致（不会反复触发写盘）
    const second = migrateCollabTaskOwnership(first.nextTasks, runs);
    expect(second.changedIds).toEqual([]);
    for (let i = 0; i < first.nextTasks.length; i++) {
      expect(second.nextTasks[i]).toBe(first.nextTasks[i]);
    }
  });
});
