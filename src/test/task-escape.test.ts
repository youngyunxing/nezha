import { describe, expect, it } from "vitest";
import { shouldFinishTaskOnEscape } from "../taskEscape";

describe("Esc 中断生成", () => {
  it("正在处理时收到单独 Esc，结束本轮并等待查看", () => {
    expect(shouldFinishTaskOnEscape("\x1b", "running", "claude")).toBe(true);
  });

  it("非 running 状态不改变任务状态", () => {
    for (const status of ["idle", "input_required", "awaiting_review", "done"] as const) {
      expect(shouldFinishTaskOnEscape("\x1b", status, "claude")).toBe(false);
    }
  });

  it("纯终端里的 Esc 不算中断（vim / less / TUI 菜单天天按）", () => {
    expect(shouldFinishTaskOnEscape("\x1b", "running", "shell")).toBe(false);
  });

  it("方向键或包含 Esc 的粘贴内容不触发", () => {
    expect(shouldFinishTaskOnEscape("\x1b[A", "running", "claude")).toBe(false);
    expect(shouldFinishTaskOnEscape("before\x1bafter", "running", "claude")).toBe(false);
  });
});
