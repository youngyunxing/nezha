import { describe, expect, it } from "vitest";
import { agentLabel, canForkAgent } from "../types";

describe("agentLabel", () => {
  it("每个 agent 都有名字，流转提示词里不能把 Codex 写成 Claude Code", () => {
    expect(agentLabel("claude")).toBe("Claude Code");
    expect(agentLabel("codex")).toBe("Codex");
    expect(agentLabel("shell")).toBe("终端");
  });
});

describe("canForkAgent", () => {
  it("只有 claude / codex 能分叉", () => {
    expect(canForkAgent("claude")).toBe(true);
    expect(canForkAgent("codex")).toBe(true);
    expect(canForkAgent("shell")).toBe(false);
  });
});
