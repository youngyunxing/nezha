import { describe, expect, it } from "vitest";
import { shouldReplayTaskScreen } from "../hooks/useTerminalManager";

describe("终端屏幕回放", () => {
  it("agent 即使尚未进入 running 且没有缓冲，也不叠加旧屏幕", () => {
    expect(
      shouldReplayTaskScreen({ projectId: "p1", live: false, kind: "agent" }, false),
    ).toBe(false);
  });

  it("纯 shell 只在进程结束且没有实时缓冲时回放", () => {
    expect(
      shouldReplayTaskScreen({ projectId: "p1", live: false, kind: "shell" }, false),
    ).toBe(true);
    expect(
      shouldReplayTaskScreen({ projectId: "p1", live: true, kind: "shell" }, false),
    ).toBe(false);
    expect(
      shouldReplayTaskScreen({ projectId: "p1", live: false, kind: "shell" }, true),
    ).toBe(false);
  });
});
