import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import { ChevronDown, ChevronUp } from "lucide-react";
import { invoke } from "@tauri-apps/api/core";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { SerializeAddon } from "@xterm/addon-serialize";
import { attachCopyOnSelect, attachSmartCopy } from "./terminalCopyHelper";

/** 终端宿主：铺满父容器，滚动交给 xterm 自己管。 */
const terminalHostStyle: CSSProperties = {
  width: "100%",
  height: "100%",
  overflow: "hidden",
  cursor: "text",
};

/** 外层：给右上角那对跳转按钮当定位锚点。 */
const scrollShellStyle: CSSProperties = { position: "relative", width: "100%", height: "100%" };

/** 跳到顶 / 到底：笔记本没有 Home/End，快捷键记不住时就点这个。 */
const scrollJumpStyle: CSSProperties = {
  position: "absolute",
  top: 6,
  right: 14,
  display: "flex",
  flexDirection: "row",
  alignItems: "center",
  gap: 6,
  zIndex: 6,
};

/** 尺寸抖动闸门统一等 1 秒：宁可让真实缩放稍晚生效，也尽量不把布局中间态
 *  发给 PTY。挂载与首次字体就绪仍是启动尺寸，不走这段延迟。 */
const RESIZE_CONFIRM_MS = 1000;

const scrollJumpBtnStyle: CSSProperties = {
  width: 22,
  height: 20,
  display: "flex",
  alignItems: "center",
  justifyContent: "center",
  padding: 0,
  border: "1px solid var(--border-dim)",
  borderRadius: 5,
  background: "var(--bg-card)",
  color: "var(--text-hint)",
  opacity: 0.5,
  cursor: "pointer",
};
import { useTerminalPathDrop } from "./useTerminalPathDrop";
import {
  DEFAULT_SHIFT_ENTER_NEWLINE,
  matchesTerminalNewline,
  normalizeShiftEnterNewline,
  TERMINAL_NEWLINE_SEQUENCE,
} from "../shortcuts";
import type {
  AgentType,
  TerminalFontSize,
  TerminalScrollback,
  FontFamily,
  ThemeVariant,
} from "../types";
import { effectiveTerminalScrollback } from "../types";
import { slashCommandsFor } from "../slashCommands";
import { detectSlashHint, hintBottomOffset, slashHintKey, type SlashHintMatch } from "../slashHint";
import { SlashHintBar } from "./terminal-slash/SlashHintBar";
import {
  applyTerminalThemeOnPanel,
  initTerminal,
  loadWebglAddon,
  safeFit,
  proposeSafeFit,
  createFitStabilizer,
  createSmartWriter,
  attachMacWebKitTerminalGuard,
  attachTerminalScrollbarAutoHide,
  applyTerminalFontSize,
  applyTerminalFontFamily,
  applyDomCharSizeOverride,
  refreshTerminalDisplay,
  unregisterActiveTerminal,
  attachTerminalScrollShortcuts,
  TERMINAL_INPUT_MODE_RESET,
  shouldDropShellMouseInput,
} from "./terminalShared";
import { attachMacWebKitShiftInputFix } from "./terminalInputFix";
import { focusTerminalFromPointer } from "./terminalFocus";
import "@xterm/xterm/css/xterm.css";

interface TerminalViewProps {
  onInput: (data: string) => void;
  onResize: (cols: number, rows: number, source?: string) => void;
  onRegisterTerminal: (writeFn: ((data: string, callback?: () => void) => void) | null) => number;
  onReady?: (generation: number) => void;
  themeVariant: ThemeVariant;
  terminalFontSize: TerminalFontSize;
  terminalScrollback: TerminalScrollback;
  monoFontFamily: FontFamily;
  isActive?: boolean;
  /** 这个终端跑的是哪个 agent —— 决定斜杠命令提示查哪张表（没表的 agent 不显示） */
  agent?: AgentType;
  /** 这个终端是 shell 拥有的（纯终端任务）—— 鼠标上报复位只对它做 */
  shellOwned?: boolean;
  initialData?: string;
  initialSnapshot?: string;
  onSnapshot?: (snapshot: string) => void;
  /** 右上角那一排里、跳转按钮右边的插槽（RunningView 用来放「会话管理」） */
  topRightSlot?: ReactNode;
}

export function TerminalView({
  onInput,
  onResize,
  onRegisterTerminal,
  onReady,
  themeVariant,
  terminalFontSize,
  terminalScrollback,
  monoFontFamily,
  isActive = true,
  agent = "shell",
  shellOwned = false,
  initialData,
  initialSnapshot,
  onSnapshot,
  topRightSlot,
}: TerminalViewProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  /** 铺满终端容器的那层壳：提示条以它为定位锚点 */
  const shellRef = useRef<HTMLDivElement>(null);
  const terminalRef = useRef<Terminal | null>(null);
  const [slashHint, setSlashHint] = useState<{
    match: SlashHintMatch;
    /** 贴着光标那一行的上边缘；undefined = 没量出来，用 CSS 里的兜底值 */
    bottom?: number;
  } | null>(null);
  /** 上一次 setState 的提示内容；一样就不再 setState */
  const slashHintKeyRef = useRef("");
  const agentRef = useRef(agent);
  agentRef.current = agent;
  const fitAddonRef = useRef<FitAddon | null>(null);
  const onInputRef = useRef(onInput);
  const onResizeRef = useRef(onResize);
  const onRegisterRef = useRef(onRegisterTerminal);
  const isActiveRef = useRef(isActive);
  isActiveRef.current = isActive;
  const onReadyRef = useRef(onReady);
  const onSnapshotRef = useRef(onSnapshot);
  const fitStabilizerRef = useRef<{ request: () => void; cancel: () => void } | null>(null);
  const shiftEnterNewlineRef = useRef<boolean>(DEFAULT_SHIFT_ENTER_NEWLINE);
  onReadyRef.current = onReady;
  onSnapshotRef.current = onSnapshot;

  // Keep refs current on every render
  onInputRef.current = onInput;
  onResizeRef.current = onResize;
  onRegisterRef.current = onRegisterTerminal;

  // 相同尺寸也交给后端：它只会去重真正写 PTY 的操作，并会取消此前排队的旧尺寸。
  // 前端若自行去重，一旦 PTY 被旧请求改错，后续同尺寸纠正就永远发不出去。
  const notifyResize = useCallback((cols: number, rows: number, source: string) => {
    onResizeRef.current(cols, rows, source);
  }, []);

  const insertDroppedPathText = useCallback((text: string) => {
    onInputRef.current(text);
    terminalRef.current?.focus();
  }, []);

  useTerminalPathDrop({
    containerRef,
    isActive,
    onInsertText: insertDroppedPathText,
    externalDrops: true,
  });

  useEffect(() => {
    if (!containerRef.current) return;
    const container = containerRef.current;

    // agent 任务用带下限的回滚（见 types.ts 的说明）—— 用户的 1000 行装不下长会话，
    // 往上滚只剩最后一截。纯终端任务照旧听用户的。
    const { term, fitAddon, whenFontsReady } = initTerminal(
      themeVariant,
      effectiveTerminalScrollback(agentRef.current, terminalScrollback),
      terminalFontSize,
      monoFontFamily,
    );
    applyTerminalThemeOnPanel(term, themeVariant, container);
    terminalRef.current = term;
    fitAddonRef.current = fitAddon;
    let disposed = false;

    const serializeAddon = new SerializeAddon();
    term.loadAddon(serializeAddon);
    term.open(container);
    // 必须在 term.open() 之后挂：_charSizeService 在 open 时才实例化。
    const disposeCharSizeOverride = applyDomCharSizeOverride(term);
    const disposeScrollbarAutoHide = attachTerminalScrollbarAutoHide(term, container);
    const disposeScrollShortcuts = attachTerminalScrollShortcuts(term);
    const disposeInputFix = attachMacWebKitShiftInputFix(term);
    const webglHandle = loadWebglAddon(term);

    // 兜底复位鼠标上报模式：上一个占用这块终端的 TUI 可能没关掉就退出了
    // 只对「shell 拥有」的终端复位鼠标上报：模式是某个 TUI 开的、它没了以后没人消费上报，
    // 鼠标一动就被 shell 的行编辑器画成 `35;42;13M` 之类垃圾（Orca: 02272febf1）。
    // 活着的 agent（claude）自己要用鼠标，不能动它的模式。
    if (shellOwned) {
      term.write(TERMINAL_INPUT_MODE_RESET);
    }

    // 只有前台终端可以占用 PTY 尺寸。后台 RunningView 是 visibility:hidden，
    // getBoundingClientRect() 仍有宽高，不能只靠 rect 判断；否则挂载后台任务就会
    // 把当前面板尺寸写给它的 PTY，切任务时又改回去，制造成对 SIGWINCH。
    if (isActiveRef.current) {
      const size = safeFit(fitAddon, term, container);
      if (size) notifyResize(size.cols, size.rows, "mount");
    }

    // 尺寸抖动闸门：布局会在一两帧内闪出一个窄宽度再弹回（实测 156→151→156，间隔
    // 44~86ms），每抖一次就是一次 SIGWINCH，下游 TUI 收到就整屏重画，旧帧留在回滚区
    // → 同一段回复显示两三遍。确认前只 propose，不 fit；fit 本身会改 xterm 网格并
    // 再触发 ResizeObserver，旧实现等于在防抖之前已经把瞬态尺寸应用出去了。
    // 注意：挂载/字体/首帧的直发只是为了让首屏尽快就位，真正写 PTY 前所有路径还要
    // 统一经过后端 resize_pty 的 300ms 合并闸门，直发路径同样会被合并、去重。
    const fitStabilizer = createFitStabilizer({
      confirmMs: RESIZE_CONFIRM_MS,
      measure: () => (isActiveRef.current ? proposeSafeFit(fitAddon, container) : null),
      apply: () => {
        if (!isActiveRef.current) return;
        const applied = safeFit(fitAddon, term, container);
        if (applied) notifyResize(applied.cols, applied.rows, "observer");
      },
    });
    fitStabilizerRef.current = fitStabilizer;

    // 字体 ready 后真实 cell 宽度可能变化，再 fit 一次让 cols/rows 跟上。
    whenFontsReady.then(() => {
      if (disposed || !isActiveRef.current) return;
      const s = safeFit(fitAddon, term, container);
      if (s) notifyResize(s.cols, s.rows, "font");
    });

    const focusTerminal = () => {
      window.requestAnimationFrame(() => {
        term.focus();
      });
    };

    const writer = createSmartWriter(term);
    const disposeMacWebKitGuard = attachMacWebKitTerminalGuard({ term, container, writer });

    const terminalGeneration = onRegisterRef.current(writer.write);

    const completeRestore = () => {
      if (disposed) return;
      onReadyRef.current?.(terminalGeneration);
      focusTerminal();
    };

    let mountPassDone = false;
    let mountFallbackTimer: number | null = null;
    const runMountPass = () => {
      if (mountPassDone || disposed) return;
      mountPassDone = true;
      if (mountFallbackTimer !== null) {
        window.clearTimeout(mountFallbackTimer);
        mountFallbackTimer = null;
      }
      if (isActiveRef.current) {
        const s = safeFit(fitAddon, term, container);
        if (s) notifyResize(s.cols, s.rows, "mount-raf");
      }
      if (initialSnapshot) {
        term.write(initialSnapshot, () => {
          if (disposed) return;
          if (initialData) {
            term.write(initialData, completeRestore);
            return;
          }
          completeRestore();
        });
        return;
      }
      if (initialData) {
        term.write(initialData, completeRestore);
        return;
      }
      completeRestore();
    };
    const mountRafId = window.requestAnimationFrame(runMountPass);
    // rAF 在窗口隐藏到 Dock / 被遮挡时不触发（同 useTerminalManager.waitForMeasuredSize 的已知约束）：
    // 只靠 rAF 会让后台协同唤醒 resumeDispatchTask 卡满 15s 超时并误报「终端未就绪」暂停，故加 setTimeout 兜底。
    mountFallbackTimer = window.setTimeout(runMountPass, 50);

    // 斜杠命令提示：CLI 把输入框画在屏幕上、光标就在输入行里，所以每次「有东西写进
    // buffer」后读一次光标所在行（读到光标为止）就能认出在敲什么命令。读盘限到每帧一次，
    // 而且只有提示内容真的变了才 setState —— 这条路径跟着 PTY 输出跑，不能每条输出都重渲染。
    let hintFrame: number | null = null;
    // 光标那一行在屏幕上多高：量的是 .xterm-screen 的格子高（它精确等于
    // rows × cellHeight），光标行是视口相对的，乘一下就是像素位置。
    const hintBottomNow = (): number | undefined => {
      const shell = shellRef.current;
      const screenEl = term.element?.querySelector<HTMLElement>(".xterm-screen");
      if (!shell || !screenEl) return undefined;
      const shellRect = shell.getBoundingClientRect();
      const screenRect = screenEl.getBoundingClientRect();
      return hintBottomOffset({
        containerHeight: shellRect.height,
        screenTop: screenRect.top - shellRect.top,
        screenHeight: screenRect.height,
        rows: term.rows,
        cursorRow: term.buffer.active.cursorY,
      });
    };
    const readSlashHint = () => {
      hintFrame = null;
      const match = detectSlashHint(term, slashCommandsFor(agentRef.current));
      const bottom = match ? hintBottomNow() : undefined;
      const key = match ? `${slashHintKey(match)}|${Math.round(bottom ?? -1)}` : "";
      if (key === slashHintKeyRef.current) return;
      slashHintKeyRef.current = key;
      setSlashHint(match ? { match, bottom } : null);
    };
    const scheduleHintRead = () => {
      if (hintFrame !== null) return;
      hintFrame = window.requestAnimationFrame(readSlashHint);
    };
    const disposeHintOnWrite = term.onWriteParsed(scheduleHintRead);
    // 光标自己动（方向键、Tab 补全）也会改变「光标前那行」，但可能没有新输出
    const disposeHintOnCursor = term.onCursorMove(scheduleHintRead);

    const disposeSmartCopy = attachSmartCopy(term, {
      matchesNewline: (e) => matchesTerminalNewline(e, shiftEnterNewlineRef.current),
      onNewline: () => onInputRef.current(TERMINAL_NEWLINE_SEQUENCE),
    });
    // 必须挂在 attachMacWebKitTerminalGuard 之后:guard 的 pointerup(恢复
    // textarea + refocus)先按注册顺序执行,复制动作发生在防线状态复原之后。
    const disposeCopyOnSelect = attachCopyOnSelect(term, container);
    const linuxIME = term.onData((data) => {
      // shell 拥有的终端里，鼠标上报只会被 shell 的行编辑器画成 `35;42;13M` 那样的垃圾
      // （探针实测：这些序列全在 IN 侧）。xterm 还在发是因为鼠标模式被某个 TUI 开过没关。
      // 判据见 shouldDropShellMouseInput：备用缓冲区里的全屏程序（vim / htop / tmux）
      // 自己要用鼠标，那里不能丢。
      if (
        shouldDropShellMouseInput(data, {
          shellOwned,
          alternateBuffer: term.buffer.active.type === "alternate",
        })
      ) {
        return;
      }
      onInputRef.current(data);
    });
    const disposeOnData = { dispose: () => linuxIME.dispose() };

    const handlePointerDown = (e: PointerEvent) => {
      if (e.button === 0) {
        focusTerminal();
      }
    };
    const handleClick = (e: MouseEvent) => {
      if (e.button === 0) {
        void focusTerminalFromPointer(term).catch(console.error);
      }
    };
    const handleVisibilityChange = () => {
      if (document.visibilityState !== "visible" || !isActiveRef.current) return;
      window.requestAnimationFrame(() => {
        if (!isActiveRef.current) return;
        fitStabilizer.request();
        refreshTerminalDisplay(term);
        term.focus();
      });
    };

    container.addEventListener("pointerdown", handlePointerDown as EventListener);
    container.addEventListener("click", handleClick);
    document.addEventListener("visibilitychange", handleVisibilityChange);

    const scheduleFit = () => {
      scheduleHintRead();
      if (!isActiveRef.current) return;
      // 连续触发的 fit 由闸门自己去重：每次 request 都会重排确认定时器，
      // 等布局停下来、连量两次一致，才把尺寸发出去。
      fitStabilizer.request();
    };
    const resizeObserver = new ResizeObserver(scheduleFit);
    resizeObserver.observe(container);

    return () => {
      disposed = true;
      window.cancelAnimationFrame(mountRafId);
      if (mountFallbackTimer !== null) window.clearTimeout(mountFallbackTimer);
      // 未触发的 fit/缩容定时器要清掉：否则卸载后还会 invoke resize_pty，
      // 给已经换过面板的任务发一个过期尺寸
      fitStabilizer.cancel();
      fitStabilizerRef.current = null;
      // 必须最先 unregister:后续任一 dispose 调用抛错会中断 cleanup,
      // 让 term 永久滞留 activeTerminals,下次 sibling 广播命中 zombie。
      unregisterActiveTerminal(term);
      try {
        const snapshot = serializeAddon.serialize();
        if (snapshot) onSnapshotRef.current?.(snapshot);
      } catch {
        /* ignore */
      }
      onRegisterRef.current(null);
      fitAddonRef.current = null;
      disposeCharSizeOverride();
      webglHandle.dispose();
      disposeScrollbarAutoHide();
      disposeScrollShortcuts();
      disposeMacWebKitGuard();
      disposeInputFix();
      disposeSmartCopy();
      disposeCopyOnSelect();
      disposeOnData.dispose();
      if (hintFrame !== null) cancelAnimationFrame(hintFrame);
      disposeHintOnWrite.dispose();
      disposeHintOnCursor.dispose();
      resizeObserver.disconnect();
      container.removeEventListener("pointerdown", handlePointerDown as EventListener);
      container.removeEventListener("click", handleClick);
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      terminalRef.current = null;
      term.dispose();
    };
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  // Keep the configured "insert newline" combo in sync with app settings.
  // Mirrors NewTaskView: load once, then react to the global settings event.
  useEffect(() => {
    function loadNewlineShortcut() {
      invoke<{ terminal_shift_enter_newline?: unknown }>("load_app_settings")
        .then((settings) => {
          shiftEnterNewlineRef.current = normalizeShiftEnterNewline(
            settings.terminal_shift_enter_newline,
          );
        })
        .catch(() => {
          shiftEnterNewlineRef.current = DEFAULT_SHIFT_ENTER_NEWLINE;
        });
    }
    loadNewlineShortcut();
    window.addEventListener("nezha:app-settings-changed", loadNewlineShortcut);
    return () => window.removeEventListener("nezha:app-settings-changed", loadNewlineShortcut);
  }, []);

  useEffect(() => {
    const stabilizer = fitStabilizerRef.current;
    if (!isActive) {
      // 切走时尚未确认的尺寸作废；不能等定时器到期后把旧面板尺寸发给 PTY。
      stabilizer?.cancel();
      return;
    }
    window.requestAnimationFrame(() => {
      if (!isActiveRef.current || !terminalRef.current) return;
      // 切任务同样可能遇到 156→151→156 的布局瞬态，不能绕过闸门直接 fit。
      stabilizer?.request();
      refreshTerminalDisplay(terminalRef.current);
      terminalRef.current.focus();
    });
  }, [isActive]);

  useEffect(() => {
    if (terminalRef.current) {
      terminalRef.current.options.cursorBlink = isActive;
    }
  }, [isActive]);

  useEffect(() => {
    if (!terminalRef.current || !containerRef.current) return;
    // 后台 task 的 RunningView 容器是 visibility:hidden,此时设置
    // term.options.theme 虽同步生效,但 xterm WebGL renderer 不会把新主题色
    // 提交到不可见的 canvas;等用户切回该 task 时这个 effect 不会再跑,看到的
    // 还是旧主题色。守在 isActive,切回前台 (isActive false→true) 时补 apply 一次。
    if (!isActive) return;
    applyTerminalThemeOnPanel(terminalRef.current, themeVariant, containerRef.current);
    // 主题/对比度变化后 xterm 算出的最终前景色变了，但 WebGL atlas 仍缓存
    // 旧色的 glyph 纹理，不刷新会看到颜色和字形错位。
    refreshTerminalDisplay(terminalRef.current);
  }, [themeVariant, isActive]);

  useEffect(() => {
    if (!terminalRef.current) return;
    applyTerminalFontSize(terminalRef.current, terminalFontSize);
    fitStabilizerRef.current?.request();
  }, [terminalFontSize]);

  useEffect(() => {
    if (!terminalRef.current) return;
    const result = applyTerminalFontFamily(terminalRef.current, monoFontFamily);
    if (!result) return;
    fitStabilizerRef.current?.request();
    let cancelled = false;
    result.whenSettled.then(() => {
      if (cancelled || !isActiveRef.current) return;
      fitStabilizerRef.current?.request();
    });
    return () => {
      cancelled = true;
    };
  }, [monoFontFamily]);

  return (
    <div ref={shellRef} style={scrollShellStyle}>
      <div ref={containerRef} className="nezha-xterm-host" style={terminalHostStyle} />
      {/* 右上角一对跳转按钮：笔记本没有 Home/End，快捷键记不住也能滚 */}
      <div style={scrollJumpStyle}>
        <button
          type="button"
          style={scrollJumpBtnStyle}
          title="跳到顶部"
          aria-label="跳到顶部"
          onClick={() => terminalRef.current?.scrollToTop()}
        >
          <ChevronUp size={13} strokeWidth={2.2} />
        </button>
        <button
          type="button"
          style={scrollJumpBtnStyle}
          title="跳到底部"
          aria-label="跳到底部"
          onClick={() => terminalRef.current?.scrollToBottom()}
        >
          <ChevronDown size={13} strokeWidth={2.2} />
        </button>
        {topRightSlot}
      </div>
      {/* 斜杠命令提示：只在正在敲命令时出现，其余时候完全不存在 */}
      {isActive && slashHint && <SlashHintBar hint={slashHint.match} bottom={slashHint.bottom} />}
    </div>
  );
}
