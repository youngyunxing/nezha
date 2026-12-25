import { afterEach, describe, expect, it, vi } from "vitest";
import {
  getActiveSelectedText,
  hasNonEmptySelection,
  isEditableOrTerminalTarget,
  pickCopyTextForContainer,
  selectionIntersectsElement,
} from "../utils/selectionCopy";
import { installSelectionContextMenu } from "../selectionContextMenu";
import {
  formatTurnPairText,
  precedingUserText,
  sessionMessagesToText,
  type CopyableMessage,
} from "../sessionText";

function selectNode(el: Node) {
  const range = document.createRange();
  range.selectNodeContents(el);
  const sel = window.getSelection()!;
  sel.removeAllRanges();
  sel.addRange(range);
}

afterEach(() => {
  window.getSelection()?.removeAllRanges();
  document.body.innerHTML = "";
});

describe("selectionCopy 选区纯函数", () => {
  it("识别终端与输入控件，绝不接管它们的右键和快捷键", () => {
    const div = document.createElement("div");
    const input = document.createElement("input");
    const ta = document.createElement("textarea");
    const xterm = document.createElement("div");
    xterm.className = "xterm";
    const xtermChild = document.createElement("span");
    xterm.appendChild(xtermChild);
    const ce = document.createElement("div");
    ce.setAttribute("contenteditable", "true");
    document.body.append(div, input, ta, xterm, ce);

    expect(isEditableOrTerminalTarget(div)).toBe(false);
    expect(isEditableOrTerminalTarget(input)).toBe(true);
    expect(isEditableOrTerminalTarget(ta)).toBe(true);
    expect(isEditableOrTerminalTarget(xtermChild)).toBe(true);
    expect(isEditableOrTerminalTarget(ce)).toBe(true);
  });

  it("容器内选中时只取选中片段，容器外选区或无选区时回退完整文本", () => {
    const box = document.createElement("div");
    box.textContent = "前半段保留，后半段不要";
    const outside = document.createElement("div");
    outside.textContent = "别的区域文字";
    document.body.append(box, outside);

    expect(hasNonEmptySelection()).toBe(false);
    expect(pickCopyTextForContainer(box, "完整文本")).toEqual({ text: "完整文本", isPartial: false });

    // 选中 box 里的子区间
    const textNode = box.firstChild as Text;
    const range = document.createRange();
    range.setStart(textNode, 0);
    range.setEnd(textNode, 3);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    expect(getActiveSelectedText()).toBe("前半段");
    expect(selectionIntersectsElement(box)).toBe(true);
    expect(selectionIntersectsElement(outside)).toBe(false);
    expect(pickCopyTextForContainer(box, "完整文本")).toEqual({ text: "前半段", isPartial: true });

    // 选区在 box 外时不应该错误地把别人的选区当成本卡片选区
    selectNode(outside);
    expect(pickCopyTextForContainer(box, "完整文本")).toEqual({ text: "完整文本", isPartial: false });
  });
});

describe("selectionContextMenu 全局右键与 ⌘C 接管", () => {
  it("非输入区有选区时右键弹「复制所选文本」菜单并复制快照；输入框与终端不弹", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    const dispose = installSelectionContextMenu({ doc: document, writeText });
    const p = document.createElement("p");
    p.textContent = "这是一段要复制的局部文字";
    const input = document.createElement("input");
    input.value = "input text";
    document.body.append(p, input);

    selectNode(p);
    const ev = new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 20, clientY: 20 });
    p.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(true);
    const menu = document.querySelector('[data-testid="selection-ctx-menu"]');
    expect(menu).toBeTruthy();

    const btn = document.querySelector('[data-testid="selection-ctx-copy-btn"]') as HTMLButtonElement;
    btn.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true }));
    btn.click();
    await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith("这是一段要复制的局部文字"));
    expect(document.querySelector('[data-testid="selection-ctx-menu"]')).toBeNull();

    input.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    expect(document.querySelector('[data-testid="selection-ctx-menu"]')).toBeNull();
    dispose();
  });

  it("非输入区 ⌘C 直接复制选区，输入框内 ⌘C 不拦截", () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    const dispose = installSelectionContextMenu({ doc: document, writeText });
    const p = document.createElement("p");
    p.textContent = "快捷键复制内容";
    const input = document.createElement("input");
    document.body.append(p, input);

    selectNode(p);
    const okEv = new KeyboardEvent("keydown", { key: "c", metaKey: true, bubbles: true, cancelable: true });
    p.dispatchEvent(okEv);
    expect(okEv.defaultPrevented).toBe(true);
    expect(writeText).toHaveBeenCalledWith("快捷键复制内容");

    writeText.mockClear();
    const inputEv = new KeyboardEvent("keydown", { key: "c", metaKey: true, bubbles: true, cancelable: true });
    input.dispatchEvent(inputEv);
    expect(inputEv.defaultPrevented).toBe(false);
    expect(writeText).not.toHaveBeenCalled();
    dispose();
  });
});

describe("sessionText 选区复制配套纯函数", () => {
  const msgs: CopyableMessage[] = [
    { role: "user", content: [{ type: "text", text: "第一问" }] },
    { role: "assistant", content: [{ type: "text", text: "第一答" }] },
    { role: "assistant", content: [{ type: "tool_use" }] },
    { role: "user", content: [{ type: "text", text: "第二问" }] },
    { role: "assistant", content: [{ type: "text", text: "第二答" }] },
  ];
  const labels = { assistantLabel: "Claude", youLabel: "你" };

  it("roleFilter 只输出指定一方", () => {
    const onlyAi = sessionMessagesToText(msgs, { ...labels, roleFilter: "assistant" });
    expect(onlyAi).toContain("第一答");
    expect(onlyAi).toContain("第二答");
    expect(onlyAi).not.toContain("第一问");
    expect(onlyAi.split("\n\n---\n\n")).toHaveLength(2);

    const onlyMe = sessionMessagesToText(msgs, { ...labels, roleFilter: "user" });
    expect(onlyMe).not.toContain("第一答");
    expect(onlyMe).toContain("第一问");
  });

  it("formatTurnPairText 与 precedingUserText 跳过纯工具块正确配对", () => {
    expect(formatTurnPairText("问", "答", labels)).toBe("**你**\n\n问\n\n---\n\n**Claude**\n\n答");
    expect(formatTurnPairText("", "答")).toBe("**Claude**\n\n答");
    expect(formatTurnPairText("问", null)).toBe("**你**\n\n问");
    expect(precedingUserText(msgs, 4)).toBe("第二问");
    expect(precedingUserText(msgs, 0)).toBe("");
  });
});
