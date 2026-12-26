import {
  createSelectionCopyController,
  isCopyOnSelectEnabled,
} from "../components/terminalCopyHelper";
import { selectionIntersectsElement } from "./selectionCopy";

/** 这些区域里的选中不自动复制（输入草稿防误覆盖剪贴板、终端有自己的 xterm 选区复制、富文本编辑控件同理）。 */
const EXCLUDED_SELECTOR =
  "input, textarea, select, button, .xterm, [contenteditable='true'], [contenteditable=''], [contenteditable='plaintext-only']";

function nodeIsInExcludedControl(node: Node | null, container: HTMLElement): boolean {
  if (!node) return false;
  const el = node instanceof Element ? node : node.parentElement;
  if (!el || !container.contains(el)) return false;
  return el.closest(EXCLUDED_SELECTOR) !== null;
}

/** 读取当前窗口选区：仅当非空、非纯空白、在指定容器内且不在输入框/终端时返回有效文本与去重 key。 */
export function readAutoCopySelection(container: HTMLElement | null): { text: string; key: string } {
  if (!container || typeof window === "undefined" || typeof window.getSelection !== "function") {
    return { text: "", key: "" };
  }
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed || sel.rangeCount === 0) return { text: "", key: "" };
  const text = sel.toString();
  if (!text || !text.trim()) return { text: "", key: "" };
  if (!selectionIntersectsElement(container)) return { text: "", key: "" };
  if (nodeIsInExcludedControl(sel.anchorNode, container) || nodeIsInExcludedControl(sel.focusNode, container)) {
    return { text: "", key: "" };
  }
  // key 同时包含起止节点锚点，避免「同字数同首尾不同中间」或换行位置不同的选区误判为同一选区
  const key =
    text.length <= 2048
      ? text
      : `${text.length}:${text.slice(0, 512)}:${text.slice(-512)}`;
  return { text, key };
}

/** 写剪贴板：优先 navigator.clipboard，失败回退隐藏 textarea + execCommand 并归还原焦点。返回是否成功。 */
export async function writeClipboardPreservingFocus(text: string): Promise<boolean> {
  if (!text) return false;
  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // 回退 execCommand
    }
  }
  const prevFocus = document.activeElement;
  const textarea = document.createElement("textarea");
  textarea.value = text;
  textarea.setAttribute("readonly", "");
  textarea.style.position = "fixed";
  textarea.style.top = "0";
  textarea.style.left = "0";
  textarea.style.width = "1px";
  textarea.style.height = "1px";
  textarea.style.opacity = "0";
  document.body.appendChild(textarea);
  textarea.focus();
  textarea.select();
  try {
    return Boolean(document.execCommand("copy"));
  } catch {
    return false;
  } finally {
    document.body.removeChild(textarea);
    if (prevFocus instanceof HTMLElement && prevFocus.isConnected) {
      prevFocus.focus({ preventScroll: true });
    }
  }
}

/**
 * 给会话文本容器接上「选中即复制」（DOM 文本通用版，与终端共用设置开关）：
 * - 左键拖选过程中绝不写剪贴板，松开鼠标停顿约 180ms 才写一次（拖出容器松开也能触发）；
 * - 双击选词、Shift+方向键键盘选中停顿后同样自动复制；
 * - 选区被清空/收起、或切到容器外，立即作废待写计时器，绝不写入过期选区；
 * - 输入框、textarea、contenteditable、xterm 终端内选区一律不接管；
 * - 复制不调用 removeAllRanges()，选区高亮保留给用户继续看/继续拖。
 */
export function attachDomCopyOnSelect(
  container: HTMLElement,
  options?: {
    delayMs?: number;
    isEnabled?: () => boolean;
    copyText?: (text: string) => Promise<boolean>;
  },
): () => void {
  const delayMs = options?.delayMs ?? 180;
  const isEnabled = options?.isEnabled ?? (() => isCopyOnSelectEnabled());
  const copyText = options?.copyText ?? writeClipboardPreservingFocus;

  const controller = createSelectionCopyController({
    delayMs,
    isEnabled,
    getSelectionKey: () => readAutoCopySelection(container).key,
    copy: async () => {
      // 真正执行复制前再读一次最新选区：等待期间选区若已变化/收起，绝不写旧文本
      const snap = readAutoCopySelection(container);
      if (!snap.text) return false;
      return copyText(snap.text);
    },
  });

  const onSelectionChange = () => {
    controller.selectionChanged();
  };
  const onPointerDown = (e: PointerEvent) => {
    const targetEl = e.target instanceof Element ? e.target : null;
    // 点在按钮/链接/输入框上时取消自动复制跟踪：防止刚选的文字或按钮文字反过来覆盖手动按钮复制的结果
    // 注意只匹配真实 button/a 标签：会话卡片常带 role="button"（如 UnifiedSessionPanel 的 .us-card），绝不能把整个卡片排除掉
    if (targetEl?.closest("button, a, input, textarea, select")) {
      controller.cancel();
      return;
    }
    if (e.button === 0) controller.pointerDown();
  };
  const onPointerUp = (e: PointerEvent) => {
    if (e.button === 0) controller.pointerUp();
  };
  const onCancel = () => controller.cancel();

  document.addEventListener("selectionchange", onSelectionChange);
  container.addEventListener("pointerdown", onPointerDown);
  document.addEventListener("pointerup", onPointerUp);
  document.addEventListener("pointercancel", onCancel);
  document.addEventListener("contextmenu", onCancel);
  window.addEventListener("blur", onCancel);

  return () => {
    controller.cancel();
    document.removeEventListener("selectionchange", onSelectionChange);
    container.removeEventListener("pointerdown", onPointerDown);
    document.removeEventListener("pointerup", onPointerUp);
    document.removeEventListener("pointercancel", onCancel);
    document.removeEventListener("contextmenu", onCancel);
    window.removeEventListener("blur", onCancel);
  };
}
