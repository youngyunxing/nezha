import type { Terminal } from "@xterm/xterm";
import { invoke } from "@tauri-apps/api/core";
import { APP_SETTINGS_CHANGED_EVENT } from "./app-settings/types";

/** Threshold below which we use the fast synchronous path. */
const FAST_PATH_MAX_LINES = 200;
const FAST_PATH_MAX_BYTES = 128 * 1024; // 128 KB

/** How many lines to process per chunk before yielding. */
const LINES_PER_CHUNK = 128;

type SelectionPosition = [column: number, row: number];

interface XtermSelectionService {
  selectionStart?: SelectionPosition | null;
  selectionEnd?: SelectionPosition | null;
}

type TerminalWithSelectionService = Terminal & {
  _core?: {
    _selectionService?: XtermSelectionService;
  };
};

function getSelectionService(terminal: Terminal): XtermSelectionService | undefined {
  return (terminal as TerminalWithSelectionService)._core?._selectionService;
}

/** Yield to the main thread so rendering / PTY writes can proceed. */
function yieldToMain(): Promise<void> {
  return new Promise((resolve) => {
    if (typeof requestAnimationFrame === "function") {
      requestAnimationFrame(() => resolve());
    } else {
      setTimeout(resolve, 0);
    }
  });
}

/**
 * Read the selected text from the xterm buffer line-by-line in async chunks.
 * This avoids the single long-task that `terminal.getSelection()` produces
 * when thousands of lines are selected.
 */
async function readSelectionChunked(terminal: Terminal): Promise<string> {
  const sel = getSelectionService(terminal);
  if (!sel) {
    // Fallback: internal API unavailable
    return terminal.getSelection();
  }

  const selectionStart = sel.selectionStart;
  const selectionEnd = sel.selectionEnd;
  if (!selectionStart || !selectionEnd) {
    return terminal.getSelection();
  }

  // Normalise: ensure start is before end
  let startRow = selectionStart[1];
  let startCol = selectionStart[0];
  let endRow = selectionEnd[1];
  let endCol = selectionEnd[0];

  if (startRow > endRow || (startRow === endRow && startCol > endCol)) {
    [startRow, endRow] = [endRow, startRow];
    [startCol, endCol] = [endCol, startCol];
  }

  const buffer = terminal.buffer.active;
  const chunks: string[] = [];
  let linesInChunk = 0;

  for (let y = startRow; y <= endRow; y++) {
    const line = buffer.getLine(y);
    if (!line) continue;

    const isSingleLine = startRow === endRow;
    const isFirstLine = y === startRow;
    const isLastLine = y === endRow;

    let trimStart = 0;
    let trimEnd = terminal.cols;

    if (isSingleLine) {
      trimStart = startCol;
      trimEnd = endCol;
    } else if (isFirstLine) {
      trimStart = startCol;
    } else if (isLastLine) {
      trimEnd = endCol;
    }

    const text = line.translateToString(!isLastLine || isSingleLine, trimStart, trimEnd);
    chunks.push(text);

    // Add newline between lines, but not after wrapped lines or the last line
    if (!isLastLine && !line.isWrapped) {
      // The next line being wrapped means it's a continuation — don't add \n
      const nextLine = buffer.getLine(y + 1);
      if (!nextLine || !nextLine.isWrapped) {
        chunks.push("\n");
      }
    }

    linesInChunk++;
    if (linesInChunk >= LINES_PER_CHUNK) {
      linesInChunk = 0;
      await yieldToMain();
    }
  }

  return chunks.join("");
}

/**
 * Smart copy: fast path for small selections, chunked async path for large ones.
 * Returns true if the copy was handled, false if the caller should fall through
 * to default behaviour (e.g. Ctrl-C sending SIGINT when nothing is selected).
 */
export async function smartCopy(terminal: Terminal): Promise<boolean> {
  if (!terminal.hasSelection()) return false;

  const sel = getSelectionService(terminal);
  let lineCount = 0;
  if (sel?.selectionStart && sel?.selectionEnd) {
    lineCount = Math.abs(sel.selectionEnd[1] - sel.selectionStart[1]) + 1;
  }

  let text: string;

  if (lineCount <= FAST_PATH_MAX_LINES) {
    // Fast path: synchronous — small enough to not matter
    text = terminal.getSelection();
    if (text.length > FAST_PATH_MAX_BYTES) {
      // Oops, still large (very wide lines). Fall through to chunked.
      text = await readSelectionChunked(terminal);
    }
  } else {
    // Chunked path: yield between batches of lines
    text = await readSelectionChunked(terminal);
  }

  if (!text) return false;

  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // Fallback for older WebView or permission denial
    const prevFocus = document.activeElement;
    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.style.position = "fixed";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.select();
    document.execCommand("copy");
    document.body.removeChild(textarea);
    // textarea.select() 抢走了焦点，归还给原持有者（终端 textarea 或别处输入框）。
    if (prevFocus instanceof HTMLElement && prevFocus.isConnected) {
      prevFocus.focus({ preventScroll: true });
    }
  }

  return true;
}

// --- copy-on-select 应用级开关：懒启动的模块级单例,跟随设置弹窗的 CHANGED 事件刷新。
// 默认开启；加载失败也保留开启，因为用户明确希望“选中即复制”。
let copyOnSelectEnabled = true;
let copyOnSelectWatcherStarted = false;

function refreshCopyOnSelectSetting() {
  // 兼容非 Tauri 环境/测试 mock 返回 undefined 或非 Promise：统一包成 Promise 避免裸调 .then 抛未捕获异常
  Promise.resolve(invoke<{ terminal_copy_on_select?: unknown } | undefined>("load_app_settings"))
    .then((settings) => {
      copyOnSelectEnabled = !settings || settings.terminal_copy_on_select !== false;
    })
    .catch(() => {
      copyOnSelectEnabled = true;
    });
}

function ensureCopyOnSelectWatcher() {
  if (copyOnSelectWatcherStarted) return;
  copyOnSelectWatcherStarted = true;
  refreshCopyOnSelectSetting();
  window.addEventListener(APP_SETTINGS_CHANGED_EVENT, refreshCopyOnSelectSetting);
}

/** 当前「选中即复制」开关是否开启（终端与所有非终端会话文本共用同一个设置与实时广播）。 */
export function isCopyOnSelectEnabled(): boolean {
  ensureCopyOnSelectWatcher();
  return copyOnSelectEnabled;
}

export interface SelectionCopyController {
  /** Selection coordinates changed (drag or keyboard). */
  selectionChanged: () => void;
  pointerDown: () => void;
  pointerUp: () => void;
  cancel: () => void;
}

/**
 * Debounced copy-on-select state machine.
 *
 * Selection changes fire continuously while dragging, so copying immediately
 * would hammer the clipboard. Wait for a quiet period instead; while the mouse
 * is still down, do nothing until pointerup. The key is cheap (selection
 * coordinates), never the full selected text — large selections must still go
 * through smartCopy's chunked reader.
 */
export function createSelectionCopyController(options: {
  delayMs: number;
  isEnabled: () => boolean;
  getSelectionKey: () => string;
  copy: () => Promise<boolean>;
}): SelectionCopyController {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let pointerActive = false;
  let lastCopiedKey = "";
  let copyInProgress = false;
  let copyAgain = false;

  const clearTimer = () => {
    if (timer === null) return;
    clearTimeout(timer);
    timer = null;
  };

  const schedule = () => {
    clearTimer();
    if (!options.isEnabled()) {
      lastCopiedKey = "";
      return;
    }
    const key = options.getSelectionKey();
    if (!key) {
      lastCopiedKey = "";
      return;
    }
    if (key === lastCopiedKey) return;

    timer = setTimeout(() => {
      timer = null;
      if (!options.isEnabled()) return;
      const currentKey = options.getSelectionKey();
      if (!currentKey || currentKey === lastCopiedKey) return;
      if (copyInProgress) {
        copyAgain = true;
        return;
      }

      copyInProgress = true;
      Promise.resolve()
        .then(() => options.copy())
        .then((copied) => {
          if (copied) lastCopiedKey = currentKey;
        })
        .catch(() => {})
        .finally(() => {
          copyInProgress = false;
          if (copyAgain) {
            copyAgain = false;
            schedule();
          }
        });
    }, options.delayMs);
  };

  return {
    selectionChanged: () => {
      // Dragging: wait for pointerup so intermediate selections never reach
      // the clipboard.
      if (pointerActive) {
        clearTimer();
        return;
      }
      schedule();
    },
    pointerDown: () => {
      pointerActive = true;
      clearTimer();
    },
    pointerUp: () => {
      if (!pointerActive) return;
      pointerActive = false;
      schedule();
    },
    cancel: () => {
      pointerActive = false;
      copyAgain = false;
      clearTimer();
    },
  };
}

/**
 * 框选 / 键盘选区停顿后自动复制（copy-on-select）。
 *
 * 绝不能每次 onSelectionChange 都直接 getSelection()：拖选过程中事件连续触发，
 * 大选区会反复产生长任务。这里只读取轻量的选区坐标做去重，停顿后交给 smartCopy。
 */
export function attachCopyOnSelect(terminal: Terminal, container: HTMLElement): () => void {
  ensureCopyOnSelectWatcher();

  const controller = createSelectionCopyController({
    delayMs: 220,
    isEnabled: () => copyOnSelectEnabled,
    getSelectionKey: () => {
      if (!terminal.hasSelection()) return "";
      const sel = getSelectionService(terminal);
      if (!sel?.selectionStart || !sel?.selectionEnd) return "selection";
      const { selectionStart: start, selectionEnd: end } = sel;
      return `${start[0]},${start[1]}:${end[0]},${end[1]}`;
    },
    copy: () => smartCopy(terminal),
  });

  const handlePointerDown = (e: PointerEvent) => {
    if (e.button === 0) controller.pointerDown();
  };
  const handlePointerUp = (e: PointerEvent) => {
    if (e.button === 0) controller.pointerUp();
  };

  const selectionDisposable = terminal.onSelectionChange(() => {
    controller.selectionChanged();
  });

  container.addEventListener("pointerdown", handlePointerDown);
  document.addEventListener("pointerup", handlePointerUp);
  document.addEventListener("pointercancel", controller.cancel);

  return () => {
    controller.cancel();
    selectionDisposable.dispose();
    container.removeEventListener("pointerdown", handlePointerDown);
    document.removeEventListener("pointerup", handlePointerUp);
    document.removeEventListener("pointercancel", controller.cancel);
  };
}

export interface TerminalKeyOptions {
  /** Whether a key event matches the configured "insert newline" combo. */
  matchesNewline?: (e: KeyboardEvent) => boolean;
  /** Called (instead of the default submit) when that combo is pressed. */
  onNewline?: () => void;
}

/**
 * Attach the smart copy handler to a terminal instance. Optionally also
 * intercepts the configured "insert newline" combo. xterm allows a single
 * custom key event handler, so both behaviours share this one.
 * Returns a dispose function.
 */
export function attachSmartCopy(
  terminal: Terminal,
  keyOptions?: TerminalKeyOptions,
): () => void {
  let copyInProgress = false;

  const handleCustomKeyEvent = (e: KeyboardEvent) => {
    // Insert-newline shortcut (e.g. Shift/Alt + Enter): emit our own sequence
    // instead of letting xterm send a bare CR, which the agent treats as submit.
    if (
      e.type === "keydown" &&
      keyOptions?.onNewline &&
      keyOptions.matchesNewline?.(e)
    ) {
      e.preventDefault();
      keyOptions.onNewline();
      return false;
    }

    // 非 macOS WebView 下 Ctrl+V 不会触发 xterm textarea 的 paste 事件，
    // 需要手动读剪贴板并通过 term.paste() 注入。本项目只跑 macOS，此分支不会命中，
    // 保留是为了 `pnpm dev` 用非 WebKit 浏览器调试 UI 时的行为一致。
    if (
      e.type === "keydown" &&
      e.ctrlKey &&
      !e.shiftKey &&
      !e.altKey &&
      !e.metaKey &&
      (e.key === "v" || e.key === "V")
    ) {
      e.preventDefault();
      navigator.clipboard
        .readText()
        .then((text) => {
          if (text) terminal.paste(text);
        })
        .catch(() => {});
      return false;
    }

    const isCopy =
      (e.metaKey || e.ctrlKey) && e.key === "c" && e.type === "keydown";

    if (!isCopy) return true; // Let xterm handle other keys
    if (!terminal.hasSelection()) return true; // No selection → send SIGINT as normal

    if (copyInProgress) {
      e.preventDefault();
      return false;
    }

    // Prevent default and handle copy ourselves
    e.preventDefault();
    copyInProgress = true;

    smartCopy(terminal).finally(() => {
      copyInProgress = false;
    });

    return false; // Don't let xterm process this key
  };

  terminal.attachCustomKeyEventHandler(handleCustomKeyEvent);

  return () => {
    terminal.attachCustomKeyEventHandler(() => true);
  };
}
