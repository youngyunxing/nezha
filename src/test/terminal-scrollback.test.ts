import { describe, expect, it } from "vitest";
import {
  AGENT_TERMINAL_SCROLLBACK_FLOOR,
  DEFAULT_TERMINAL_SCROLLBACK,
  TERMINAL_SCROLLBACK_MAX,
  effectiveTerminalScrollback,
} from "../types";

describe("effectiveTerminalScrollback", () => {
  it("agent 任务有下限：用户的 1000 行装不下长会话", () => {
    expect(effectiveTerminalScrollback("claude", DEFAULT_TERMINAL_SCROLLBACK)).toBe(
      AGENT_TERMINAL_SCROLLBACK_FLOOR,
    );
    expect(effectiveTerminalScrollback("claude", 500)).toBe(AGENT_TERMINAL_SCROLLBACK_FLOOR);
    // 用户设置的上限（5000）也不该把 agent 终端的下限压下来
    expect(effectiveTerminalScrollback("claude", TERMINAL_SCROLLBACK_MAX)).toBe(
      AGENT_TERMINAL_SCROLLBACK_FLOOR,
    );
  });

  it("用户调得比下限还大就听用户的", () => {
    expect(effectiveTerminalScrollback("claude", 50_000)).toBe(50_000);
  });

  it("纯终端任务照旧听用户的 —— 长驻 shell 的回滚大没有收益", () => {
    expect(effectiveTerminalScrollback("shell", DEFAULT_TERMINAL_SCROLLBACK)).toBe(
      DEFAULT_TERMINAL_SCROLLBACK,
    );
    expect(effectiveTerminalScrollback("shell", 500)).toBe(500);
  });
});
