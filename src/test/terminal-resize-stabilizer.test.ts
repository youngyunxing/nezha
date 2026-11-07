import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createFitStabilizer, type FitSize } from "../components/terminalShared";

/** 用一个可变的"当前尺寸"模拟容器：measure 每次返回它，测试里改它来制造抖动。 */
function harness(initial: FitSize | null) {
  let size: FitSize | null = initial;
  const applied: FitSize[] = [];
  const stabilizer = createFitStabilizer({
    confirmMs: 120,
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
