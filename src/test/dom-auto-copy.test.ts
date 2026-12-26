import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { attachDomCopyOnSelect, readAutoCopySelection } from "../utils/autoCopySelection";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string) =>
    cmd === "load_app_settings" ? { terminal_copy_on_select: true } : null,
  ),
}));

function selectTextNode(node: Node, start: number, end: number) {
  const range = document.createRange();
  range.setStart(node, start);
  range.setEnd(node, end);
  const sel = window.getSelection()!;
  sel.removeAllRanges();
  sel.addRange(range);
  document.dispatchEvent(new Event("selectionchange"));
}

describe("attachDomCopyOnSelect 非终端会话文本选中自动复制", () => {
  let writeTextMock: ReturnType<typeof vi.fn>;
  let container: HTMLDivElement;

  beforeEach(() => {
    vi.useFakeTimers();
    writeTextMock = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: writeTextMock },
      configurable: true,
    });
    document.body.innerHTML = `
      <div id="box">
        <div id="msg">你好世界，这是一段会话回复内容</div>
        <button id="btn" type="button">复制按钮文字</button>
        <div id="ce" contenteditable="true">富文本可编辑内容</div>
        <textarea id="ta">输入框草稿内容</textarea>
      </div>
      <div id="outside">容器外的其它文字</div>
    `;
    container = document.getElementById("box") as HTMLDivElement;
  });

  afterEach(() => {
    window.getSelection()?.removeAllRanges();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("鼠标左键按下选中、松开鼠标停顿后才复制一次（精确复制选中片段，拖选过程不写）", async () => {
    const cleanup = attachDomCopyOnSelect(container, { delayMs: 180, isEnabled: () => true });
    const textNode = document.getElementById("msg")!.firstChild!;

    container.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 }));
    selectTextNode(textNode, 5, 9); // 「一段会话」
    await vi.advanceTimersByTimeAsync(500);
    expect(writeTextMock).not.toHaveBeenCalled(); // 按住鼠标拖选期间绝不写

    selectTextNode(textNode, 7, 13); // 扩选为「一段会话回复」
    await vi.advanceTimersByTimeAsync(500);
    expect(writeTextMock).not.toHaveBeenCalled();

    document.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, button: 0 }));
    await vi.advanceTimersByTimeAsync(170);
    expect(writeTextMock).not.toHaveBeenCalled(); // 未过防抖窗口
    await vi.advanceTimersByTimeAsync(30);
    expect(writeTextMock).toHaveBeenCalledTimes(1);
    expect(writeTextMock).toHaveBeenCalledWith("一段会话回复");

    // 同一选区后续 selectionchange 不会反复覆盖剪贴板
    document.dispatchEvent(new Event("selectionchange"));
    await vi.advanceTimersByTimeAsync(1000);
    expect(writeTextMock).toHaveBeenCalledTimes(1);

    cleanup();
  });

  it("键盘 Shift 选择（无 pointerdown）停顿后自动复制；选区提前收起则作废不写", async () => {
    const cleanup = attachDomCopyOnSelect(container, { delayMs: 180, isEnabled: () => true });
    const textNode = document.getElementById("msg")!.firstChild!;

    selectTextNode(textNode, 0, 4);
    await vi.advanceTimersByTimeAsync(200);
    expect(writeTextMock).toHaveBeenCalledWith("你好世界");

    // 新的选择先收起 → 必须取消待发复制，绝不写进过期选区
    selectTextNode(textNode, 4, 8);
    await vi.advanceTimersByTimeAsync(100);
    window.getSelection()!.removeAllRanges();
    document.dispatchEvent(new Event("selectionchange"));
    await vi.advanceTimersByTimeAsync(500);
    expect(writeTextMock).toHaveBeenCalledTimes(1);

    cleanup();
  });

  it("排除按钮文字、富文本可编辑区、容器外选区、纯空白选区与手动右键取消", async () => {
    const cleanup = attachDomCopyOnSelect(container, { delayMs: 100, isEnabled: () => true });

    selectTextNode(document.getElementById("btn")!.firstChild!, 0, 4);
    expect(readAutoCopySelection(container).key).toBe("");
    await vi.advanceTimersByTimeAsync(300);

    selectTextNode(document.getElementById("ce")!.firstChild!, 0, 4);
    expect(readAutoCopySelection(container).key).toBe("");
    await vi.advanceTimersByTimeAsync(300);

    selectTextNode(document.getElementById("outside")!.firstChild!, 0, 4);
    expect(readAutoCopySelection(container).key).toBe("");
    await vi.advanceTimersByTimeAsync(300);

    // 纯空白选区不覆盖剪贴板
    const spaceContainer = document.createElement("div");
    spaceContainer.textContent = "   ";
    document.body.appendChild(spaceContainer);
    cleanup();
    const c2 = attachDomCopyOnSelect(spaceContainer, { delayMs: 80, isEnabled: () => true });
    selectTextNode(spaceContainer.firstChild!, 0, 3);
    await vi.advanceTimersByTimeAsync(300);
    expect(writeTextMock).not.toHaveBeenCalled();

    // 有效选区后触发右键 contextmenu → 取消待发复制（右键菜单自己走「复制选中」）
    document.body.appendChild(container);
    selectTextNode(document.getElementById("msg")!.firstChild!, 0, 4);
    document.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }));
    await vi.advanceTimersByTimeAsync(300);
    expect(writeTextMock).not.toHaveBeenCalled();

    c2();
  });

  it("开关关闭时不复制；cleanup 后监听器全部摘除；clipboard API 失败走 execCommand 回退", async () => {
    const offCleanup = attachDomCopyOnSelect(container, { delayMs: 50, isEnabled: () => false });
    selectTextNode(document.getElementById("msg")!.firstChild!, 0, 4);
    await vi.advanceTimersByTimeAsync(200);
    expect(writeTextMock).not.toHaveBeenCalled();
    offCleanup();

    writeTextMock.mockRejectedValueOnce(new Error("denied"));
    const execSpy = vi.fn(() => true);
    Object.defineProperty(document, "execCommand", { value: execSpy, configurable: true });
    const onCleanup = attachDomCopyOnSelect(container, { delayMs: 50, isEnabled: () => true });
    selectTextNode(document.getElementById("msg")!.firstChild!, 0, 2);
    await vi.advanceTimersByTimeAsync(200);
    expect(writeTextMock).toHaveBeenCalledWith("你好");
    expect(execSpy).toHaveBeenCalledWith("copy");

    onCleanup();
    writeTextMock.mockClear();
    selectTextNode(document.getElementById("msg")!.firstChild!, 0, 4);
    await vi.advanceTimersByTimeAsync(300);
    expect(writeTextMock).not.toHaveBeenCalled();
  });
});
