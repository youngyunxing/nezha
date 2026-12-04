import { describe, expect, it } from "vitest";
import { agentLabel, canForkAgent } from "../types";

describe("agentLabel", () => {
  it("每个 agent 都有名字", () => {
    expect(agentLabel("claude")).toBe("Claude Code");
    expect(agentLabel("shell")).toBe("终端");
  });
});

describe("canForkAgent", () => {
  it("只有 claude 能分叉", () => {
    expect(canForkAgent("claude")).toBe(true);
    expect(canForkAgent("shell")).toBe(false);
  });
});
