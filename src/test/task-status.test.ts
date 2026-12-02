import { describe, expect, it } from "vitest";
import type { Task } from "../types";
import { applyTaskStatusChange, nextTaskUpdatedAt } from "../taskStatus";
import { sortTasks } from "../components/task-panel/taskSort";

function task(over: Partial<Task> = {}): Task {
  return {
    id: "t1",
    projectId: "p1",
    prompt: "做事",
    agent: "claude",
    permissionMode: "full_access",
    status: "running",
    createdAt: 1,
    updatedAt: 100,
    ...over,
  };
}

describe("任务状态变更与活跃时间", () => {
  it("普通状态变化算一次新活动", () => {
    const updated = applyTaskStatusChange(task(), "idle", { now: 5000 });
    expect(updated.updatedAt).toBe(5000);
    expect(updated.status).toBe("idle");
  });

  it("启动自动恢复期间只改状态，保留原有活跃时间", () => {
    const original = task({ status: "pending", updatedAt: 100 });
    const updated = applyTaskStatusChange(original, "idle", {
      now: 5000,
      preserveActivityTime: true,
    });
    expect(updated.status).toBe("idle");
    expect(updated.updatedAt).toBe(100);
    expect(nextTaskUpdatedAt(original, 5000, true)).toBe(100);
  });

  it("没有实际状态变化时返回原对象，不触发写盘", () => {
    const original = task({ status: "idle", attentionRequestedAt: undefined });
    expect(applyTaskStatusChange(original, "idle", { now: 5000 })).toBe(original);
  });

  it("等你 / 待确认记录注意力时间，其他状态清掉", () => {
    const waiting = applyTaskStatusChange(task(), "input_required", {
      now: 5000,
      attentionRequestedAt: 4000,
    });
    expect(waiting.attentionRequestedAt).toBe(4000);
    const idle = applyTaskStatusChange(waiting, "idle", { now: 6000 });
    expect(idle.attentionRequestedAt).toBeUndefined();
  });

  it("失败状态附带原因", () => {
    const failed = applyTaskStatusChange(task(), "failed", {
      now: 5000,
      failureReason: "CLI 没起来",
    });
    expect(failed.failureReason).toBe("CLI 没起来");
  });

  it("串行恢复一批任务后，列表顺序仍与恢复前一致", () => {
    let restored = [
      task({ id: "first", status: "interrupted", updatedAt: 300 }),
      task({ id: "second", status: "interrupted", updatedAt: 200 }),
      task({ id: "third", status: "interrupted", updatedAt: 100 }),
    ];

    // 后端按 first → second → third 顺序拉起，每次都会发 pending/idle。
    restored = restored.map((item, index) =>
      applyTaskStatusChange(item, "idle", {
        now: 10_000 + index * 1000,
        preserveActivityTime: true,
      }),
    );

    expect(sortTasks(restored).map((item) => item.id)).toEqual([
      "first",
      "second",
      "third",
    ]);
  });
});
