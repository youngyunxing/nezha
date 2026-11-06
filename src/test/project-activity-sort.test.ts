import { describe, expect, it } from "vitest";
import { sortProjectsByActivity } from "../components/project-rail/activity";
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

describe("项目活跃排序", () => {
  it("活跃项目置顶，多个活跃项目按最近活跃时间倒序", () => {
    const projects = [project("p1"), project("p2"), project("p3"), project("p4")];
    const tasks = [
      task("t1", "p2", "running", 1000),
      task("t2", "p3", "idle", 3000),
      task("t3", "p2", "awaiting_review", 2000),
    ];
    expect(ids(sortProjectsByActivity(projects, tasks))).toEqual(["p3", "p2", "p1", "p4"]);
    expect(ids(projects)).toEqual(["p1", "p2", "p3", "p4"]);
  });

  it("非活跃项目保持手动顺序，已结束和已删除任务不参与上浮", () => {
    const projects = [project("p3"), project("p1"), project("p2")];
    const tasks = [
      task("t1", "p1", "done", 5000),
      task("t2", "p2", "running", 6000, true),
      task("t3", "p3", "cancelled", 7000),
    ];
    expect(ids(sortProjectsByActivity(projects, tasks))).toEqual(["p3", "p1", "p2"]);
  });

  it("等待输入和待查看也算活跃，中断和结束态不算", () => {
    const projects = [project("done"), project("waiting"), project("interrupted")];
    const tasks = [
      task("t1", "done", "failed", 3000),
      task("t2", "waiting", "input_required", 1000),
      task("t3", "interrupted", "interrupted", 2000),
    ];
    expect(ids(sortProjectsByActivity(projects, tasks))).toEqual([
      "waiting",
      "done",
      "interrupted",
    ]);
  });
});
