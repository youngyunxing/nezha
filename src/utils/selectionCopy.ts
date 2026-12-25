/** 文本选中与复制的纯辅助函数（DOM 选区判断集中在此，便于 jsdom 单测）。 */

const NON_TEXT_COPY_SELECTOR =
  ".xterm, input, textarea, select, [contenteditable='true'], [contenteditable=''], [contenteditable='plaintext-only']";

/** 判断事件目标是否位于终端或输入控件内：这些地方右键/⌘C 走原有编辑或终端逻辑，绝不接管。 */
export function isEditableOrTerminalTarget(target: EventTarget | null): boolean {
  if (!target || typeof (target as Element).closest !== "function") return false;
  return (target as Element).closest(NON_TEXT_COPY_SELECTOR) !== null;
}

/** 当前窗口选区文本（无选区或异常返回 ""）。 */
export function getActiveSelectedText(): string {
  if (typeof window === "undefined" || typeof window.getSelection !== "function") return "";
  const sel = window.getSelection();
  return sel ? sel.toString() : "";
}

/** 是否存在非空文本选区（用于点击卡片时防误跳转）。 */
export function hasNonEmptySelection(): boolean {
  return getActiveSelectedText().trim().length > 0;
}

/** 当前选区是否落在指定容器内（检查 commonAncestorContainer 与 anchorNode，兼容跨节点拖选）。 */
export function selectionIntersectsElement(container: HTMLElement | null): boolean {
  if (!container || typeof window === "undefined" || typeof window.getSelection !== "function") return false;
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || !sel.toString().trim()) return false;
  for (let i = 0; i < sel.rangeCount; i++) {
    const range = sel.getRangeAt(i);
    if (container.contains(range.commonAncestorContainer)) return true;
  }
  return Boolean(sel.anchorNode && container.contains(sel.anchorNode));
}

/**
 * 复制内容选择：若当前在指定容器内选中了文字，优先只复制选中的那一段（保留原文换行与空格）；
 * 否则返回整条消息的完整兜底文本。
 */
export function pickCopyTextForContainer(
  container: HTMLElement | null,
  fallbackText: string,
): { text: string; isPartial: boolean } {
  const selText = getActiveSelectedText();
  if (selText.trim() && selectionIntersectsElement(container)) {
    return { text: selText, isPartial: true };
  }
  return { text: fallbackText, isPartial: false };
}
