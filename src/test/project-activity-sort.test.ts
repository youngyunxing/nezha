import { describe, expect, it } from "vitest";
import {
  activeProjectActivity,
  activeProjectOrder,
  hasNewProjectActivity,
  moveActiveProjectsToTop,
} from "../components/project-rail/activity";
import type { Project, Task, TaskStatus } from "../types";

function project(id: string): Project {
  return { id, name: id, path: `/${id}`, lastOpenedAt: 0 };
}

function task(
  id: string,
  projectId: string,
  status: TaskStatus,
  updatedAt: number,
  deleted = false,
): Task {
  return {
    id,
    projectId,
    prompt: id,
    agent: "claude",
    permissionMode: "full_access",
    status,
    createdAt: updatedAt,
    updatedAt,
    deleted,
  };
}

const ids = (projects: Project[]) => projects.map((p) => p.id);

describe("活跃项目上浮", () => {
  it("活跃项目搬到最前面，多个活跃项目按最近活跃时间倒序", () => {
    const projects = [project("p1"), project("p2"), project("p3"), project("p4")];
    const tasks = [
      task("t1", "p2", "running", 1000),
      task("t2", "p3", "idle", 3000),
      task("t3", "p2", "awaiting_review", 2000),
    ];
    expect(ids(moveActiveProjectsToTop(projects, tasks))).toEqual(["p3", "p2", "p1", "p4"]);
    // 纯函数：不改入参
    expect(ids(projects)).toEqual(["p1", "p2", "p3", "p4"]);
  });

  it("非活跃项目保持当前相对顺序，已结束和已删除任务不上浮", () => {
    const projects = [project("p3"), project("p1"), project("p2")];
    const tasks = [
      task("t1", "p1", "done", 5000),
      task("t2", "p2", "running", 6000, true),
      task("t3", "p3", "cancelled", 7000),
    ];
    expect(ids(moveActiveProjectsToTop(projects, tasks))).toEqual(["p3", "p1", "p2"]);
  });

  it("等待输入和待查看也算活跃，中断和结束态不算", () => {
    const projects = [project("done"), project("waiting"), project("interrupted")];
    const tasks = [
      task("t1", "done", "failed", 3000),
      task("t2", "waiting", "input_required", 1000),
      task("t3", "interrupted", "interrupted", 2000),
    ];
    expect(ids(moveActiveProjectsToTop(projects, tasks))).toEqual([
      "waiting",
      "done",
      "interrupted",
    ]);
  });

  it("顺序已经对时返回原数组（调用方据此跳过写盘）", () => {
    const projects = [project("p1"), project("p2")];
    const tasks = [task("t1", "p1", "running", 2000), task("t2", "p2", "running", 1000)];
    expect(moveActiveProjectsToTop(projects, tasks)).toBe(projects);
  });

  it("拖出来的顺序不会被同一次活跃状态推翻", () => {
    // 用户把非活跃的 p1 拖到活跃的 p2 上面：活跃集合没变 → 签名不变 → 不再重排
    const dragged = [project("p1"), project("p2")];
    const tasks = [task("t1", "p2", "running", 2000)];
    expect(activeProjectOrder(dragged, tasks)).toEqual(["p2"]);
    expect(ids(moveActiveProjectsToTop(dragged, tasks))).toEqual(["p2", "p1"]);
    // 说明「重排只应在签名变化时发生」，展示层不能再无条件排序
    expect(ids(dragged)).toEqual(["p1", "p2"]);
  });

  it("活跃次序变化时签名跟着变（这是唯一触发重排的依据）", () => {
    const projects = [project("p1"), project("p2")];
    const before = activeProjectOrder(projects, [task("t1", "p1", "running", 1000)]);
    const after = activeProjectOrder(projects, [
      task("t1", "p1", "running", 1000),
      task("t2", "p2", "running", 2000),
    ]);
    expect(before.join(",")).not.toEqual(after.join(","));
    expect(after).toEqual(["p2", "p1"]);
  });

  it("已排在最前的活跃项目反复刷新 updatedAt 不改次序（避免运行中反复写盘）", () => {
    const projects = [project("p1"), project("p2")];
    const first = activeProjectOrder(projects, [
      task("t1", "p1", "running", 2000),
      task("t2", "p2", "running", 1000),
    ]);
    const later = activeProjectOrder(projects, [
      task("t1", "p1", "running", 9000),
      task("t2", "p2", "running", 1000),
    ]);
    expect(first).toEqual(["p1", "p2"]);
    expect(later).toEqual(first);
  });

  it("另一个项目变得更近活跃时次序跟着换（这才是该重排的时刻）", () => {
    const projects = [project("p1"), project("p2")];
    const before = activeProjectOrder(projects, [
      task("t1", "p1", "running", 2000),
      task("t2", "p2", "running", 1000),
    ]);
    const after = activeProjectOrder(projects, [
      task("t1", "p1", "running", 2000),
      task("t2", "p2", "awaiting_review", 3000),
    ]);
    expect(before).toEqual(["p1", "p2"]);
    expect(after).toEqual(["p2", "p1"]);
  });

  it("最活跃项目再次活动时，即使 id 次序不变也算新活动", () => {
    const projects = [project("p2"), project("p1")]; // 用户刚把 p2 拖到前面
    const beforeTasks = [
      task("t1", "p1", "running", 2000),
      task("t2", "p2", "running", 1000),
    ];
    const before = activeProjectActivity(projects, beforeTasks);
    const previous = new Map(before);
    expect(activeProjectOrder(projects, beforeTasks)).toEqual(["p1", "p2"]);

    const afterTasks = [
      task("t1", "p1", "awaiting_review", 3000),
      task("t2", "p2", "running", 1000),
    ];
    const after = activeProjectActivity(projects, afterTasks);
    expect(after.map(([id]) => id)).toEqual(before.map(([id]) => id));
    expect(hasNewProjectActivity(previous, after)).toBe(true);
    expect(ids(moveActiveProjectsToTop(projects, afterTasks))).toEqual(["p1", "p2"]);
  });

  it("活跃任务结束或删除不算新活动，较旧项目不会趁机反超", () => {
    const projects = [project("p1"), project("p2")];
    const before = activeProjectActivity(projects, [
      task("t1", "p1", "running", 3000),
      task("t2", "p2", "running", 2000),
    ]);
    const previous = new Map(before);

    const afterFinish = activeProjectActivity(projects, [
      task("t1", "p1", "done", 4000),
      task("t2", "p2", "running", 2000),
    ]);
    expect(hasNewProjectActivity(previous, afterFinish)).toBe(false);
    expect(ids(projects)).toEqual(["p1", "p2"]);

    const afterDelete = activeProjectActivity(projects, [
      task("t1", "p1", "running", 3000, true),
      task("t2", "p2", "running", 2000),
    ]);
    expect(hasNewProjectActivity(previous, afterDelete)).toBe(false);
  });

  it("同项目最新活跃任务结束后，活跃时间回落也不触发重排", () => {
    const projects = [project("p1"), project("p2")];
    const before = activeProjectActivity(projects, [
      task("t1", "p1", "running", 3000),
      task("t1-old", "p1", "idle", 1000),
      task("t2", "p2", "running", 2000),
    ]);
    const after = activeProjectActivity(projects, [
      task("t1", "p1", "done", 4000),
      task("t1-old", "p1", "idle", 1000),
      task("t2", "p2", "running", 2000),
    ]);
    expect(after).toEqual([["p2", 2000], ["p1", 1000]]);
    expect(hasNewProjectActivity(new Map(before), after)).toBe(false);
  });

  it("仅项目数组被手动拖动、活动时间没变时不重新上浮", () => {
    const tasks = [task("t1", "p1", "running", 2000)];
    const before = activeProjectActivity([project("p1"), project("p2")], tasks);
    const after = activeProjectActivity([project("p2"), project("p1")], tasks);
    expect(hasNewProjectActivity(new Map(before), after)).toBe(false);
  });
});
