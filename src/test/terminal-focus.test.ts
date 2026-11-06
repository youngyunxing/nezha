import { beforeEach, describe, expect, it, vi } from "vitest";
import { focusTerminalFromPointer } from "../components/terminalFocus";

const mocks = vi.hoisted(() => ({
  windowFocus: vi.fn(),
  webviewFocus: vi.fn(),
}));

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ setFocus: mocks.windowFocus }),
}));

vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ setFocus: mocks.webviewFocus }),
}));

describe("终端点击聚焦", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.windowFocus.mockResolvedValue(undefined);
    mocks.webviewFocus.mockResolvedValue(undefined);
  });

  it("先激活原生窗口和 WebView，再重建终端输入焦点", async () => {
    const calls: string[] = [];
    mocks.windowFocus.mockImplementation(async () => {
      calls.push("window");
    });
    mocks.webviewFocus.mockImplementation(async () => {
      calls.push("webview");
    });
    const term = {
      textarea: { blur: vi.fn(() => calls.push("blur")) },
      focus: vi.fn(() => calls.push("terminal")),
    };

    await focusTerminalFromPointer(term);

    expect(calls).toEqual(["window", "webview", "blur", "terminal"]);
  });

  it("原生窗口激活失败时不继续调用后续聚焦", async () => {
    const error = new Error("unavailable");
    mocks.windowFocus.mockRejectedValue(error);
    const term = { focus: vi.fn(), textarea: null };

    await expect(focusTerminalFromPointer(term)).rejects.toBe(error);
    expect(mocks.webviewFocus).not.toHaveBeenCalled();
    expect(term.focus).not.toHaveBeenCalled();
  });
});
