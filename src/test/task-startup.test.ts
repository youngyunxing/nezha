import { describe, expect, it } from "vitest";
import type { Project, Task } from "../types";
import {
  normalizeInterruptedTasksOnStartup,
  prioritizeStartupAutoResumeTasks,
  runWithConcurrency,
  selectStartupAutoResumeTasks,
  preserveActiveTasksOnStartup,
  selectStartupActiveRestoreTasks,
} from "../taskStartup";

/**
 * 只钉「归一化」本身。
 *
 * ⚠️ 这里**故意没有**「谁该被自动续跑」的测试：2026-10-13 曾经加过一版筛选
 * （只自动恢复归一化前在 pending/running 的），被用户否了 —— 「中断待恢复就自动恢复，
 * 这是之前说过的逻辑」。所以启动时的自动续跑是无条件的（只要 interrupted 且有会话），
 * 别再往 taskStartup 里加"谁算在干活"的判据。
 */
function task(id: string, over: Partial<Task> = {}): Task {
  return {
    id,
    projectId: "p1",
    name: `任务 ${id}`,
    prompt: "做点事",
    agent: "claude",
    permissionMode: "full_access",
    status: "running",
    createdAt: 1,
    ...over,
  };
}

describe("启动对账：进程已不在的活跃任务落成「待恢复」", () => {
  it("活跃状态一律落 interrupted（进程没了 → 点恢复）", () => {
    const { tasks, changedProjectIds } = normalizeInterruptedTasksOnStartup(
      [task("a", { status: "idle" }), task("b", { status: "awaiting_review" })],
      new Set(),
    );
    expect(tasks.map((t) => t.status)).toEqual(["interrupted", "interrupted"]);
    expect(tasks[0].processAlive).toBe(false);
    expect(changedProjectIds.has("p1")).toBe(true);
  });

  it("归一化不改 updatedAt，保住中断前的相对先后", () => {
    const { tasks } = normalizeInterruptedTasksOnStartup(
      [
        task("older", { status: "running", updatedAt: 100 }),
        task("newer", { status: "running", updatedAt: 200 }),
      ],
      new Set(),
    );
    expect(tasks.map((t) => t.updatedAt)).toEqual([100, 200]);
  });

  it("进程还在的落 interrupted + processAlive（点重连，不抢着重开一个）", () => {
    const { tasks } = normalizeInterruptedTasksOnStartup(
      [task("a", { status: "running" })],
      new Set(["a"]),
    );
    expect(tasks[0].status).toBe("interrupted");
    expect(tasks[0].processAlive).toBe(true);
  });

  it("早就搁着的「待恢复」原样不动（同一个对象引用，列表不会白刷）", () => {
    const parked = task("a", { status: "interrupted", processAlive: false });
    const { tasks } = normalizeInterruptedTasksOnStartup([parked], new Set());
    expect(tasks[0]).toBe(parked);
  });

  it("已完成 / 已取消的不碰", () => {
    const done = task("d", { status: "done" });
    const cancelled = task("c", { status: "cancelled" });
    const { tasks } = normalizeInterruptedTasksOnStartup([done, cancelled], new Set());
    expect(tasks[0]).toBe(done);
    expect(tasks[1]).toBe(cancelled);
  });
});

describe("启动自动续跑：软删除的任务绝不复活", () => {
  const project: Project = { id: "p1", name: "项目", path: "/tmp/p1", lastOpenedAt: 1 };

  it("已删除的任务即使还是 interrupted 也不续 —— 它不在列表里，跑起来就是看不见的后台 agent", () => {
    const deleted = task("gone", {
      status: "interrupted",
      deleted: true,
      claudeSessionId: "s1",
      claudeSessionPath: "/tmp/s1.jsonl",
    });
    const picked = selectStartupAutoResumeTasks([deleted], [project], new Set());
    expect(picked).toEqual([]);
  });

  it("已删除的纯终端任务也不续（这条以前会每次启动都开一个 shell）", () => {
    const deletedShell = task("gone-shell", {
      status: "interrupted",
      deleted: true,
      agent: "shell",
    });
    expect(selectStartupAutoResumeTasks([deletedShell], [project], new Set())).toEqual([]);
  });

  it("没删的待恢复任务照旧一律续跑（既定设计，别加「谁在干活」的筛选）", () => {
    const claude = task("a", {
      status: "interrupted",
      claudeSessionId: "s1",
      claudeSessionPath: "/tmp/s1.jsonl",
    });
    const shell = task("b", { status: "interrupted", agent: "shell" });
    const picked = selectStartupAutoResumeTasks([claude, shell], [project], new Set());
    expect(picked.map((item) => item.task.id)).toEqual(["a", "b"]);
    expect(picked.map((item) => item.sessionId)).toEqual(["s1", null]);
  });

  it("有活子进程的交给「重连」；缺会话路径的跳过；项目没了的跳过", () => {
    const live = task("live", {
      status: "interrupted",
      claudeSessionId: "s1",
      claudeSessionPath: "/tmp/s1.jsonl",
    });
    const noPath = task("no-path", { status: "interrupted", claudeSessionId: "s2" });
    const orphan = task("orphan", {
      status: "interrupted",
      projectId: "p-missing",
      claudeSessionId: "s3",
      claudeSessionPath: "/tmp/s3.jsonl",
    });
    const picked = selectStartupAutoResumeTasks(
      [live, noPath, orphan],
      [project],
      new Set(["live"]),
    );
    expect(picked).toEqual([]);
  });
});

describe("启动恢复顺序", () => {
  it("当前选中的会话最先，其次当前项目，其他任务保持原顺序", () => {
    const project: Project = { id: "p1", name: "项目", path: "/tmp/p1", lastOpenedAt: 1 };
    const otherProject: Project = { id: "p2", name: "另一个", path: "/tmp/p2", lastOpenedAt: 2 };
    const candidates = [
      { task: task("a"), project, sessionId: "a" },
      { task: task("b"), project, sessionId: "b" },
      { task: task("c", { projectId: "p2" }), project: otherProject, sessionId: "c" },
    ];

    const prioritized = prioritizeStartupAutoResumeTasks(candidates, "b", "p2");
    expect(prioritized.map((item) => item.task.id)).toEqual(["b", "c", "a"]);
    expect(candidates.map((item) => item.task.id)).toEqual(["a", "b", "c"]);
  });
});

describe("启动恢复并发", () => {
  it("全部任务都会执行，同时恢复数不超过上限", async () => {
    let active = 0;
    let maxActive = 0;
    const completed: number[] = [];

    await runWithConcurrency([1, 2, 3, 4, 5], 2, async (item) => {
      active += 1;
      maxActive = Math.max(maxActive, active);
      await new Promise((resolve) => setTimeout(resolve, 5));
      active -= 1;
      completed.push(item);
    });

    expect(maxActive).toBe(2);
    expect(completed.sort((a, b) => a - b)).toEqual([1, 2, 3, 4, 5]);
  });
});

describe("重启不改变会话状态（2026-12-25 新规）", () => {
  it("preserveActiveTasksOnStartup 不把 idle/running/awaiting_review 改写成 interrupted", () => {
    const list = [
      task("a", { status: "idle", updatedAt: 100 }),
      task("b", { status: "running", updatedAt: 200 }),
      task("c", { status: "awaiting_review", updatedAt: 300 }),
      task("d", { status: "done", updatedAt: 400 }),
    ];
    const { tasks } = preserveActiveTasksOnStartup(list, new Set());
    expect(tasks.map((t) => t.status)).toEqual(["idle", "running", "awaiting_review", "done"]);
    expect(tasks.map((t) => t.updatedAt)).toEqual([100, 200, 300, 400]);
  });

  it("selectStartupActiveRestoreTasks 恢复活跃状态到原状态、跳过非活跃与有活子进程、running 带续跑提示", () => {
    const proj = { id: "p1", name: "P", path: "/tmp/p", lastOpenedAt: 1 };
    const list = [
      task("idle-1", { projectId: "p1", status: "idle" }),
      task("rev-1", { projectId: "p1", status: "awaiting_review" }),
      task("run-1", { projectId: "p1", status: "running" }),
      task("ir-1", { projectId: "p1", status: "input_required" }),
      task("done-1", { projectId: "p1", status: "done" }),
      task("fail-1", { projectId: "p1", status: "failed" }),
      task("live-1", { projectId: "p1", status: "idle" }),
    ].map((t) => ({ ...t, claudeSessionId: `sid-${t.id}`, claudeSessionPath: `/tmp/${t.id}.jsonl` }));

    const items = selectStartupActiveRestoreTasks(list, [proj], new Set(["live-1"]));
    const ids = items.map((i) => i.task.id);
    expect(ids).toEqual(["idle-1", "rev-1", "run-1", "ir-1"]);
    expect(items.find((i) => i.task.id === "idle-1")?.targetStatus).toBe("idle");
    expect(items.find((i) => i.task.id === "idle-1")?.continuePrompt).toBeNull();
    expect(items.find((i) => i.task.id === "rev-1")?.targetStatus).toBe("awaiting_review");
    expect(items.find((i) => i.task.id === "rev-1")?.continuePrompt).toBeNull();
    expect(items.find((i) => i.task.id === "run-1")?.targetStatus).toBe("running");
    expect(items.find((i) => i.task.id === "run-1")?.continuePrompt).toBeTruthy();
    expect(items.find((i) => i.task.id === "ir-1")?.targetStatus).toBe("idle");
  });
});
