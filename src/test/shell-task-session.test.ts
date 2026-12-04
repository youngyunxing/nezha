import { describe, expect, test } from "vitest";
import { taskSessionId, taskSessionPath } from "../types";
import type { Task } from "../types";

const base = {
  id: "1",
  projectId: "p",
  prompt: "",
  permissionMode: "full_access" as const,
  status: "idle" as const,
  createdAt: 1,
};

const shell = (extra: Partial<Task>): Task => ({ ...base, agent: "shell", ...extra }) as Task;

describe("纯终端任务的会话字段（里面手敲的 claude 也读它）", () => {
  test("读 claude 的会话字段；没有则为空", () => {
    expect(taskSessionPath(shell({ claudeSessionPath: "/a.jsonl" }))).toBe("/a.jsonl");
    expect(taskSessionId(shell({ claudeSessionId: "session_a" }))).toBe("session_a");
    expect(taskSessionPath(shell({}))).toBeUndefined();
    expect(taskSessionId(shell({}))).toBeUndefined();
  });

  test("非终端任务同样读 claude 字段", () => {
    expect(
      taskSessionPath({ ...base, agent: "claude", claudeSessionPath: "/a.jsonl" } as Task),
    ).toBe("/a.jsonl");
  });
});
