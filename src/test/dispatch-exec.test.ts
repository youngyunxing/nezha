import { describe, expect, test } from "vitest";
import {
  buildBracketedPaste,
  classifyTargetForContinue,
  describeBlockReason,
  describeRecentStatus,
  evaluateAutoJump,
  PASTE_END,
  PASTE_START,
  resolveModelIdForDispatch,
} from "../utils/dispatchExec";
import type { ModelPolicy, Task } from "../types";
import { isDispatcherToggleShortcut } from "../shortcuts";

describe("dispatchExec pure helpers", () => {
  test("bracketed paste wraps clean text and neutralizes ESC/NUL breakout and CRLF", () => {
    const out = buildBracketedPaste("  第一行\r\n第二行\x1b[201~\x1b[2J\r第三行\u0000[1m  ");
    expect(out.startsWith(PASTE_START)).toBe(true);
    expect(out.endsWith(PASTE_END)).toBe(true);
    const inner = out.slice(PASTE_START.length, out.length - PASTE_END.length);
    expect(inner).not.toContain("\x1b");
    expect(inner).not.toContain("\u0000");
    expect(inner).not.toContain("\r");
    expect(inner).toBe("第一行\n第二行[201~[2J\n第三行[1m");
    // 内部不能再出现一个完整的开始粘贴序列（内嵌 ESC 已被剥掉，绝不会逃出粘贴模式）
    expect(out.split(PASTE_START).length - 1).toBe(1);
  });

  test("classifyTargetForContinue covers full status and processAlive matrix", () => {
    const mk = (status: string, processAlive?: boolean, deleted?: boolean): Task => ({
      id: "t",
      projectId: "p",
      prompt: "",
      agent: "claude",
      permissionMode: "full_access",
      status: status as Task["status"],
      createdAt: 1,
      processAlive,
      deleted,
    });
    expect(classifyTargetForContinue(mk("idle"))).toBe("send");
    expect(classifyTargetForContinue(mk("awaiting_review"))).toBe("send");
    expect(classifyTargetForContinue(mk("running"))).toBe("queue");
    expect(classifyTargetForContinue(mk("pending"))).toBe("queue");
    expect(classifyTargetForContinue(mk("input_required"))).toBe("input_required");
    expect(classifyTargetForContinue(mk("interrupted", true))).toBe("need_reconnect");
    expect(classifyTargetForContinue(mk("interrupted", false))).toBe("resume");
    expect(classifyTargetForContinue(mk("done"))).toBe("resume");
    expect(classifyTargetForContinue(mk("failed"))).toBe("resume");
    expect(classifyTargetForContinue(mk("cancelled"))).toBe("unavailable");
    expect(classifyTargetForContinue(mk("idle", undefined, true))).toBe("unavailable");
    expect(classifyTargetForContinue(undefined)).toBe("unavailable");
  });

  test("resolveModelIdForDispatch prioritizes modelId then tier policy", () => {
    const policy = {
      tiers: { fast: "deepseek-fast", standard: "deepseek-fast", deep: "kimi-deep" },
    } as ModelPolicy;
    expect(resolveModelIdForDispatch({ modelId: "explicit-id", modelTier: "deep" }, policy)).toBe("explicit-id");
    expect(resolveModelIdForDispatch({ modelTier: "deep" }, policy)).toBe("kimi-deep");
    expect(resolveModelIdForDispatch({ modelTier: "fast" }, policy)).toBe("deepseek-fast");
    expect(resolveModelIdForDispatch({ modelTier: "standard" }, { ...policy, tiers: { fast: "f", standard: "", deep: "d" } })).toBe("f");
    expect(resolveModelIdForDispatch({}, policy)).toBeUndefined();
    expect(resolveModelIdForDispatch({ modelTier: "deep" }, null)).toBeUndefined();
  });

  test("evaluateAutoJump respects channel, switch, user epoch and visibility", () => {
    const base = { enabled: true, startUserEpoch: 3, currentUserEpoch: 3, windowVisible: true };
    expect(evaluateAutoJump(base)).toEqual({ jump: true });
    expect(evaluateAutoJump({ ...base, channel: "feishu" })).toEqual({ jump: false, blockedReason: "auto_jump_disabled" });
    expect(evaluateAutoJump({ ...base, enabled: false })).toEqual({ jump: false, blockedReason: "auto_jump_disabled" });
    expect(evaluateAutoJump({ ...base, currentUserEpoch: 4 })).toEqual({ jump: false, blockedReason: "user_navigated" });
    expect(evaluateAutoJump({ ...base, windowVisible: false })).toEqual({ jump: false, blockedReason: "window_hidden" });
  });

  test("block reason and recent status descriptions are localized and non-empty", () => {
    for (const code of ["target_input_required", "untrusted_dir", "low_confidence", "target_missing", "process_alive", "project_unresolved", "fork_confirm", "router_error"]) {
      expect(describeBlockReason(code).length).toBeGreaterThan(5);
    }
    expect(describeRecentStatus("executed_ok")).toEqual({ label: "已送达", tone: "ok" });
    expect(describeRecentStatus("queued").label).toBe("排队中");
    expect(describeRecentStatus("rejected").tone).toBe("muted");
    expect(describeRecentStatus("decided", false)).toEqual({ label: "待确认", tone: "warn" });
    expect(describeRecentStatus("decided")).toEqual({ label: "已决策", tone: "muted" });
    expect(describeRecentStatus("superseded")).toEqual({ label: "已被新消息取代", tone: "muted" });
    expect(describeRecentStatus("expired")).toEqual({ label: "已过期未执行", tone: "muted" });
    expect(describeBlockReason("casual_greeting")).toContain("直接说要做什么");
  });

  test("isDispatcherToggleShortcut only matches plain Cmd+K case-insensitively", () => {
    expect(isDispatcherToggleShortcut({ key: "k", metaKey: true, ctrlKey: false, shiftKey: false })).toBe(true);
    expect(isDispatcherToggleShortcut({ key: "K", metaKey: true, ctrlKey: false, shiftKey: false })).toBe(true);
    expect(isDispatcherToggleShortcut({ key: "k", metaKey: true, ctrlKey: true, shiftKey: false })).toBe(false);
    expect(isDispatcherToggleShortcut({ key: "k", metaKey: true, ctrlKey: false, shiftKey: true })).toBe(false);
    expect(isDispatcherToggleShortcut({ key: "k", metaKey: false, ctrlKey: true, shiftKey: false })).toBe(false);
    expect(isDispatcherToggleShortcut({ key: "w", metaKey: true, ctrlKey: false, shiftKey: false })).toBe(false);
  });
});

describe("idle auto-sleep resume mapping", () => {
  test("idle/awaiting_review with processAlive=false routes to resume instead of writing dead PTY", () => {
    expect(classifyTargetForContinue({ status: "idle", processAlive: false })).toBe("resume");
    expect(classifyTargetForContinue({ status: "awaiting_review", processAlive: false })).toBe("resume");
    expect(classifyTargetForContinue({ status: "idle", processAlive: true })).toBe("send");
    expect(classifyTargetForContinue({ status: "idle", processAlive: undefined })).toBe("send");
    expect(classifyTargetForContinue({ status: "done", processAlive: undefined })).toBe("resume");
  });
});
