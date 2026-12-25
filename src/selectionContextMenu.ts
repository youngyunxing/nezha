import { writeClipboardText } from "./components/file-explorer/clipboard";
import { getActiveSelectedText, isEditableOrTerminalTarget } from "./utils/selectionCopy";

export interface SelectionContextMenuOptions {
  doc?: Document;
  writeText?: (text: string) => Promise<void>;
}

/**
 * 接管全局右键与选区 ⌘C：
 * - 默认仍 preventDefault 屏蔽 WebKit 原生右键菜单（避免 AutoFill / Services / 终端隐藏 textarea 的 Paste 混杂）；
 * - 终端或输入控件（input/textarea/contenteditable/.xterm）内：不弹自定义菜单，也不接管 ⌘C（保持原有编辑/终端复制行为）；
 * - 非输入/非终端区域存在非空文本选区时：右键弹干净的「复制所选文本」菜单，且全局 ⌘C/Ctrl+C 直接复制选区。
 */
export function installSelectionContextMenu(options: SelectionContextMenuOptions = {}): () => void {
  const doc = options.doc ?? document;
  const win = doc.defaultView ?? window;
  const writeText = options.writeText ?? writeClipboardText;

  let menuEl: HTMLDivElement | null = null;
  let toastEl: HTMLDivElement | null = null;
  let toastTimer: ReturnType<typeof setTimeout> | null = null;

  const closeMenu = () => {
    if (menuEl) {
      menuEl.remove();
      menuEl = null;
    }
  };

  const removeToast = () => {
    if (toastTimer) {
      clearTimeout(toastTimer);
      toastTimer = null;
    }
    if (toastEl) {
      toastEl.remove();
      toastEl = null;
    }
  };

  const showToast = (msg: string) => {
    removeToast();
    toastEl = doc.createElement("div");
    toastEl.className = "sel-ctx-toast";
    toastEl.setAttribute("role", "status");
    toastEl.setAttribute("data-testid", "selection-ctx-toast");
    toastEl.textContent = msg;
    doc.body.appendChild(toastEl);
    toastTimer = setTimeout(removeToast, 1400);
  };

  const doCopy = async (text: string, withToast: boolean) => {
    try {
      await writeText(text);
      if (withToast) showToast(`已复制所选文字（${text.trim().length} 字）`);
    } catch {
      if (withToast) showToast("复制失败，请按 ⌘C 重试");
    }
  };

  const onContextMenu = (e: MouseEvent) => {
    closeMenu();
    // 一律拦截原生菜单；非输入场景有选区时改弹自定义「复制」菜单
    e.preventDefault();
    if (isEditableOrTerminalTarget(e.target)) return;

    const text = getActiveSelectedText();
    if (!text.trim()) return;

    const snapshot = text; // 打开即快照，双保险防后续焦点/选区变化
    menuEl = doc.createElement("div");
    menuEl.className = "sel-ctx-menu";
    menuEl.setAttribute("role", "menu");
    menuEl.setAttribute("data-testid", "selection-ctx-menu");

    const btn = doc.createElement("button");
    btn.type = "button";
    btn.className = "sel-ctx-menu-item";
    btn.setAttribute("role", "menuitem");
    btn.setAttribute("data-testid", "selection-ctx-copy-btn");

    const labelSpan = doc.createElement("span");
    labelSpan.textContent = "复制所选文本";
    const kbdSpan = doc.createElement("span");
    kbdSpan.className = "sel-ctx-kbd";
    kbdSpan.textContent = "⌘C";
    btn.appendChild(labelSpan);
    btn.appendChild(kbdSpan);

    // 点按钮时阻止默认 mousedown，避免选区塌陷（复制快照本身也不依赖选区存活）
    btn.addEventListener("mousedown", (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
    });
    btn.addEventListener("click", (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      closeMenu();
      void doCopy(snapshot, true);
    });

    menuEl.appendChild(btn);
    doc.body.appendChild(menuEl);

    // 位置限制在可视区内，避免贴屏幕右/下边缘溢出
    const maxLeft = Math.max(4, win.innerWidth - 200);
    const maxTop = Math.max(4, win.innerHeight - 64);
    menuEl.style.left = `${Math.max(4, Math.min(e.clientX, maxLeft))}px`;
    menuEl.style.top = `${Math.max(4, Math.min(e.clientY, maxTop))}px`;
  };

  const onDocMouseDown = (e: MouseEvent) => {
    if (!menuEl) return;
    if (e.target instanceof Node && menuEl.contains(e.target)) return;
    closeMenu();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Escape" && menuEl) {
      e.preventDefault();
      closeMenu();
      return;
    }
    // 非输入区 ⌘C / Ctrl+C 兜底：WKWebView 无原生 Edit 菜单时也能可靠复制选区
    if (!(e.metaKey || e.ctrlKey) || e.shiftKey || e.altKey || e.key.toLowerCase() !== "c") return;
    if (isEditableOrTerminalTarget(e.target)) return;
    const text = getActiveSelectedText();
    if (!text.trim()) return;
    e.preventDefault();
    void doCopy(text, false);
  };

  const onScroll = () => {
    if (menuEl) closeMenu();
  };

  doc.addEventListener("contextmenu", onContextMenu, true);
  doc.addEventListener("mousedown", onDocMouseDown, true);
  doc.addEventListener("keydown", onKeyDown, true);
  doc.addEventListener("scroll", onScroll, true);
  win.addEventListener("blur", closeMenu);

  return () => {
    doc.removeEventListener("contextmenu", onContextMenu, true);
    doc.removeEventListener("mousedown", onDocMouseDown, true);
    doc.removeEventListener("keydown", onKeyDown, true);
    doc.removeEventListener("scroll", onScroll, true);
    win.removeEventListener("blur", closeMenu);
    closeMenu();
    removeToast();
  };
}
