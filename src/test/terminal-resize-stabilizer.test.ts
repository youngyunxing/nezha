import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FitAddon } from "@xterm/addon-fit";
import type { Terminal } from "@xterm/xterm";
import {
  createFitStabilizer,
  proposeSafeFit,
  safeFit,
  type FitSize,
} from "../components/terminalShared";

/** 用一个可变的"当前尺寸"模拟容器：measure 每次返回它，测试里改它来制造抖动。 */
function harness(initial: FitSize | null, confirmMs = 120) {
  let size: FitSize | null = initial;
  const applied: FitSize[] = [];
  const stabilizer = createFitStabilizer({
    confirmMs,
    measure: () => size,
    apply: (next) => applied.push(next),
  });
  return {
    stabilizer,
    applied,
    setSize: (next: FitSize | null) => {
      size = next;
    },
  };
}

describe("终端尺寸抖动闸门", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("尺寸稳定时确认一次就发出去", () => {
    const h = harness({ cols: 156, rows: 60 });
    h.stabilizer.request();
    vi.advanceTimersByTime(120);
    expect(h.applied).toEqual([{ cols: 156, rows: 60 }]);
  });

  it("抖动（量完立刻弹回）不发给 PTY —— 这就是回滚区重复的根因", () => {
    const h = harness({ cols: 151, rows: 60 });
    h.stabilizer.request();
    // 60ms 后布局弹回：这是实测的 156→151→156 瞬态
    vi.advanceTimersByTime(60);
    h.setSize({ cols: 156, rows: 60 });
    vi.advanceTimersByTime(60);
    expect(h.applied).toEqual([]);
  });

  it("真实拖动窗口：连续 request 只保留最后一次，停下来才发", () => {
    const h = harness({ cols: 140, rows: 60 });
    h.stabilizer.request();
    vi.advanceTimersByTime(20);
    h.setSize({ cols: 150, rows: 60 });
    h.stabilizer.request();
    vi.advanceTimersByTime(20);
    h.setSize({ cols: 160, rows: 60 });
    h.stabilizer.request();
    vi.advanceTimersByTime(119);
    expect(h.applied).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(h.applied).toEqual([{ cols: 160, rows: 60 }]);
  });

  it("容器量不出尺寸（隐藏 / 0 宽）时什么也不发", () => {
    const h = harness(null);
    h.stabilizer.request();
    vi.advanceTimersByTime(500);
    expect(h.applied).toEqual([]);
  });

  it("持续 600ms 的布局抖动也不应用中间宽度（1 秒确认窗口）", () => {
    const h = harness({ cols: 151, rows: 60 }, 1000);
    h.stabilizer.request();
    vi.advanceTimersByTime(600);
    h.setSize({ cols: 156, rows: 60 });
    h.stabilizer.request();
    vi.advanceTimersByTime(999);
    expect(h.applied).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(h.applied).toEqual([{ cols: 156, rows: 60 }]);
  });

  it("确认前只测量，不 fit 网格；确认后才应用一次", () => {
    const term = {
      cols: 151,
      rows: 60,
      buffer: { active: { viewportY: 0, baseY: 0, type: "normal" } },
      scrollToBottom: vi.fn(),
    } as unknown as Terminal;
    const fit = vi.fn(() => {
      Object.assign(term, { cols: 156, rows: 60 });
    });
    const fitAddon = {
      proposeDimensions: () => ({ cols: 156, rows: 60 }),
      fit,
    } as unknown as FitAddon;
    const container = {
      getBoundingClientRect: () => ({ width: 1200, height: 800 }),
    } as unknown as HTMLElement;
    const applied: FitSize[] = [];
    const stabilizer = createFitStabilizer({
      confirmMs: 120,
      measure: () => proposeSafeFit(fitAddon, container),
      apply: (size) => {
        const actual = safeFit(fitAddon, term, container);
        if (actual) applied.push(actual);
        else applied.push(size);
      },
    });

    stabilizer.request();
    expect(fit).not.toHaveBeenCalled();
    expect(term.cols).toBe(151);
    vi.advanceTimersByTime(120);
    expect(fit).toHaveBeenCalledTimes(1);
    expect(applied).toEqual([{ cols: 156, rows: 60 }]);
  });

  it("隐藏容器（display:none 后台项目）不产生可应用尺寸", () => {
    const fitAddon = {
      proposeDimensions: vi.fn(() => ({ cols: 156, rows: 60 })),
    } as unknown as FitAddon;
    const container = {
      getBoundingClientRect: () => ({ width: 0, height: 0 }),
    } as unknown as HTMLElement;

    expect(proposeSafeFit(fitAddon, container)).toBeNull();
    expect(fitAddon.proposeDimensions).not.toHaveBeenCalled();
  });

  it("cancel 之后待确认的尺寸不会再发（卸载后不该 invoke resize_pty）", () => {
    const h = harness({ cols: 156, rows: 60 });
    h.stabilizer.request();
    h.stabilizer.cancel();
    vi.advanceTimersByTime(500);
    expect(h.applied).toEqual([]);
  });

  it("抖动被丢掉后，真实尺寸变化仍能在下一次 request 发出去", () => {
    const h = harness({ cols: 151, rows: 60 });
    h.stabilizer.request();
    vi.advanceTimersByTime(60);
    h.setSize({ cols: 156, rows: 60 });
    vi.advanceTimersByTime(60);
    expect(h.applied).toEqual([]);

    // 用户真的把窗口拖宽了
    h.setSize({ cols: 170, rows: 60 });
    h.stabilizer.request();
    vi.advanceTimersByTime(120);
    expect(h.applied).toEqual([{ cols: 170, rows: 60 }]);
  });
});
