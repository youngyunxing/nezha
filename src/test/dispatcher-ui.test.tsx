import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { useEffect, useRef, useState } from "react";
import type { Project, RouteDecision, Task, UnifiedSessionRecord } from "../types";
import { I18nProvider } from "../i18n";
import { useDispatcher } from "../hooks/useDispatcher";
import type { ViewSnapshot } from "../utils/dispatchExecutor";
import { UnifiedSessionPanel, type UnifiedSessionOpenTarget } from "../components/unified/UnifiedSessionPanel";
import appTsxRaw from "../../src/App.tsx?raw";
import { DispatcherBanner } from "../components/dispatcher/DispatcherBanner";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

const PROJECTS: Project[] = [
  { id: "p1", name: "Nezha", path: "/tmp/p1", lastOpenedAt: 1 },
  { id: "p2", name: "量化", path: "/tmp/p2", lastOpenedAt: 2 },
];

function makeTask(id: string, status: Task["status"] = "idle", name = `任务${id}`): Task {
  return {
    id,
    projectId: "p1",
    name,
    prompt: name,
    agent: "claude",
    permissionMode: "full_access",
    status,
    createdAt: 1,
    claudeSessionId: `sid-${id}`,
  };
}

function makeDecision(overrides: Partial<RouteDecision> = {}): RouteDecision {
  return {
    requestId: "req-ui-1",
    action: "continue_active",
    taskId: "t1",
    projectId: "p1",
    confidence: 0.93,
    reason: "就是刚才那个会话",
    candidates: [],
    autoExecute: true,
    cleanPrompt: "干净的需求",
    ...overrides,
  };
}

function mkRecord(overrides: Partial<UnifiedSessionRecord> = {}): UnifiedSessionRecord {
  return {
    id: "us_r1",
    requestId: null,
    taskId: "t1",
    projectId: "p1",
    taskTitle: "任务t1",
    userText: "帮我修复登录样式",
    replyText: "登录按钮颜色已改好并通过了测试。",
    status: "completed",
    source: "unified",
    createdAt: 1000,
    updatedAt: 2000,
    finishedAt: 2000,
    ...overrides,
  };
}

const invokeState = {
  decideResult: makeDecision(),
  echoCleanPrompt: false,
  records: [] as UnifiedSessionRecord[],
};

function Harness({
  tasks,
  onOpenTarget,
  collabDock,
}: {
  tasks: Task[];
  onOpenTarget?: (t: UnifiedSessionOpenTarget) => void;
  collabDock?: React.ReactNode;
}) {
  const [view, setView] = useState<ViewSnapshot>({
    projectId: "p1",
    selectedTaskId: "t0",
    isNewTask: false,
    localSession: null,
  });
  const [openEventCount, setOpenEventCount] = useState(0);
  const userNavEpochRef = useRef(0);

  useEffect(() => {
    const h = () => setOpenEventCount((n) => n + 1);
    window.addEventListener("nezha:open-unified-session", h);
    return () => window.removeEventListener("nezha:open-unified-session", h);
  }, []);

  const dispatcher = useDispatcher({
    tasks,
    projects: PROJECTS,
    activeProjectId: "p1",
    userNavEpochRef,
    getCurrentView: () => view,
    navigateToTask: (pid, tid) => setView({ projectId: pid, selectedTaskId: tid, isNewTask: false, localSession: null }),
    restoreView: (snap) => setView({ ...snap }),
    markTaskRead: () => {},
    resumeWithPrompt: vi.fn(async () => true),
    createTask: vi.fn(async () => "new-task-1"),
    forkTask: vi.fn(async () => "fork-1"),
    notify: () => {},
  });

  return (
    <I18nProvider>
      <div data-testid="open-event-count">{openEventCount}</div>
      <div data-testid="current-view">{view.selectedTaskId ?? "none"}</div>
      <UnifiedSessionPanel
        dispatcher={dispatcher}
        tasks={tasks}
        projects={PROJECTS}
        onOpenTarget={onOpenTarget ?? (() => {})}
        collabDock={collabDock}
      />
      <DispatcherBanner
        banner={dispatcher.snapshot.banner}
        onRevert={() => void dispatcher.feedback("revert_jump")}
        onGoTo={(pid, tid) => {
          dispatcher.clearBanner();
          dispatcher.jumpToTaskOnly(pid, tid);
        }}
        onClose={dispatcher.clearBanner}
      />
      <span data-testid="auto-jump-value">{String(dispatcher.autoJump)}</span>
    </I18nProvider>
  );
}

beforeEach(() => {
  invokeState.decideResult = makeDecision();
  invokeState.echoCleanPrompt = false;
  invokeState.records = [];
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case "load_app_settings":
        return { dispatcher_auto_jump: false, send_shortcut: "mod_enter" };
      case "models_get_state":
        return { policy: { tiers: { fast: "ds", standard: "ds", deep: "kimi" } } };
      case "unified_session_list_records":
        return invokeState.records;
      case "unified_session_record_activity":
        return null;
      case "dispatcher_recent":
        return [];
      case "dispatcher_decide": {
        const req = (args?.request ?? {}) as { prompt?: string };
        const raw = String(req.prompt ?? "需求");
        const clean = invokeState.echoCleanPrompt ? raw : invokeState.decideResult.cleanPrompt ?? raw;
        return { ...invokeState.decideResult, cleanPrompt: clean, requestId: `req-${Math.random().toString(36).slice(2, 8)}` };
      }
      case "send_input":
        return null;
      case "dispatcher_record_execution":
        return { ok: true };
      case "dispatcher_feedback":
        return null;
      default:
        return null;
    }
  });
});

afterEach(() => {
  cleanup();
});

describe("右侧统一会话面板 UnifiedSessionPanel", () => {
  test("① 进入默认就是输入框并自动聚焦（无开关、无弹窗），⌘K 派发打开面板事件并聚焦、草稿保留", async () => {
    render(<Harness tasks={[makeTask("t0"), makeTask("t1")]} />);
    const ta = screen.getByLabelText("统一会话需求输入") as HTMLTextAreaElement;
    expect(ta.tagName).toBe("TEXTAREA");
    expect(document.activeElement).toBe(ta);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByRole("switch")).toBeNull();
    expect(screen.queryByRole("switch", { name: "自动跳转" })).toBeNull();

    expect(screen.getByTestId("open-event-count").textContent).toBe("0");
    fireEvent.keyDown(window, { key: "k", metaKey: true, ctrlKey: true });
    fireEvent.keyDown(window, { key: "k", metaKey: true, shiftKey: true });
    expect(screen.getByTestId("open-event-count").textContent).toBe("0");

    fireEvent.change(ta, { target: { value: "写到一半的草稿" } });
    fireEvent.keyDown(window, { key: "k", metaKey: true });
    expect(screen.getByTestId("open-event-count").textContent).toBe("1");
    expect(document.activeElement).toBe(ta);
    expect(ta.value).toBe("写到一半的草稿");
  });

  test("② 自动跳转恒开：磁盘 false 也忽略，发送干净文本跳屏并支持返回恢复", async () => {
    render(<Harness tasks={[makeTask("t0"), makeTask("t1")]} />);
    await waitFor(() => expect(screen.getByTestId("auto-jump-value").textContent).toBe("true"));
    const ta = screen.getByLabelText("统一会话需求输入");
    fireEvent.change(ta, { target: { value: "/fast 帮我补个测试" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));

    await waitFor(() => expect(screen.getByTestId("current-view").textContent).toBe("t1"), { timeout: 2500 });
    const sendCalls = invokeMock.mock.calls.filter(([cmd]) => cmd === "send_input");
    expect(sendCalls[0][1]).toEqual({ taskId: "t1", data: "\x1b[200~干净的需求\x1b[201~" });
    expect(screen.queryByRole("dialog")).toBeNull();

    const banner = await screen.findByTestId("dispatcher-banner");
    expect(banner.getAttribute("data-kind")).toBe("jumped");
    fireEvent.click(within(banner).getByText("返回"));
    await waitFor(() => expect(screen.getByTestId("current-view").textContent).toBe("t0"));
  });

  test("③ low confidence clarify 在面板内展示候选不弹模态窗；不是这个恢复原草稿", async () => {
    invokeState.decideResult = makeDecision({
      autoExecute: false,
      action: "clarify",
      blockReason: "low_confidence",
      taskId: undefined,
      confidence: 0.62,
      candidates: [{ taskId: "t1", projectId: "p1", score: 8, reason: "像这条" }],
      cleanPrompt: "帮我弄一下那个",
    });
    render(<Harness tasks={[makeTask("t0"), makeTask("t1")]} />);
    const ta = screen.getByLabelText("统一会话需求输入");
    fireEvent.change(ta, { target: { value: "帮我弄一下那个" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));

    await screen.findByTestId("dispatcher-confirm-panel");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(invokeMock.mock.calls.filter(([c]) => c === "send_input")).toHaveLength(0);

    fireEvent.click(screen.getByText("不是这个"));
    await waitFor(() => expect(screen.queryByTestId("dispatcher-confirm-panel")).toBeNull());
    expect((screen.getByLabelText("统一会话需求输入") as HTMLTextAreaElement).value).toBe("帮我弄一下那个");
  });

  test("④ 同一目标会话正在处理时连说 3 件事：FIFO 排队位置在时间线可见、可单独取消且不误触跳转", async () => {
    invokeState.echoCleanPrompt = true;
    const onOpen = vi.fn();
    render(<Harness tasks={[makeTask("t0"), makeTask("t1", "running")]} onOpenTarget={onOpen} />);
    const ta = screen.getByLabelText("统一会话需求输入");
    for (const text of ["第一件事", "第二件事", "第三件事"]) {
      fireEvent.change(ta, { target: { value: text } });
      fireEvent.click(screen.getByRole("button", { name: "发送" }));
      await waitFor(() => expect(invokeMock.mock.calls.filter(([c]) => c === "dispatcher_decide")).toHaveLength(text === "第一件事" ? 1 : text === "第二件事" ? 2 : 3));
    }

    const timeline = await screen.findByTestId("us-timeline");
    await waitFor(() => expect(timeline.querySelectorAll('[data-status="queued"]').length).toBe(3));
    expect(invokeMock.mock.calls.filter(([c]) => c === "send_input")).toHaveLength(0);

    // 显示 FIFO 排队位置文案与对应引用原话
    expect(within(timeline).getByText("排队第 1 位")).toBeTruthy();
    expect(within(timeline).getByText("排队第 2 位")).toBeTruthy();
    expect(within(timeline).getByText("排队第 3 位")).toBeTruthy();
    expect(timeline.textContent).toContain("第一件事");
    expect(timeline.textContent).toContain("第三件事");

    // 活动已写入后端统一会话记录
    const activityCalls = invokeMock.mock.calls.filter(([c]) => c === "unified_session_record_activity");
    expect(activityCalls.length).toBe(3);

    // 取消第 1 位排队卡片上的按钮：只取消该条，且不触发卡片跳转
    const cancelButtons = within(timeline).getAllByRole("button", { name: "取消这条排队" });
    fireEvent.click(cancelButtons[cancelButtons.length - 1]);
    await waitFor(() => expect(timeline.querySelectorAll('[data-status="queued"]').length).toBe(2));
    expect(onOpen).not.toHaveBeenCalled();
  });

  test("⑤ 历史记录显示「引用原话 + 回复」与展开全文，点击卡片跳转对应会话（展开按钮不触发跳转）", async () => {
    const longReply = "详细说明段落。".repeat(70);
    invokeState.records = [
      mkRecord({ id: "us_r1", userText: "帮我修复登录样式", replyText: "登录按钮颜色已改好并通过了测试。", createdAt: 1000 }),
      mkRecord({ id: "us_r2", userText: "再解释一下原理", replyText: longReply, createdAt: 2000, taskId: "t2" }),
    ];
    const onOpen = vi.fn();
    render(<Harness tasks={[makeTask("t0"), makeTask("t1"), makeTask("t2")]} onOpenTarget={onOpen} />);

    await screen.findByText("登录按钮颜色已改好并通过了测试。");
    expect(screen.getAllByText("引用你的原话").length).toBe(2);
    expect(screen.getByText("帮我修复登录样式")).toBeTruthy();

    // 聊天式布局：时间线在输入框上方；记录正序（新的在最下面靠近输入框）
    const tl = screen.getByTestId("us-timeline");
    const composerInput = screen.getByLabelText("统一会话需求输入");
    expect(tl.compareDocumentPosition(composerInput) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const cardOld = screen.getByTestId("us-card-r-us_r1");
    const cardNew = screen.getByTestId("us-card-r-us_r2");
    expect(cardOld.compareDocumentPosition(cardNew) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // 展开按钮点击不冒泡触发卡片跳转
    fireEvent.click(screen.getByRole("button", { name: "展开全文" }));
    expect(onOpen).not.toHaveBeenCalled();
    expect(screen.getByText(longReply)).toBeTruthy();

    // 点击卡片跳转到对应 taskId
    fireEvent.click(screen.getByTestId("us-card-r-us_r1"));
    expect(onOpen).toHaveBeenCalledTimes(1);
    expect(onOpen.mock.calls[0][0]).toMatchObject({ taskId: "t1", projectId: "p1", userText: "帮我修复登录样式" });
  });

  test("⑥ input_required 目标绝不写 PTY，排队挂起说明可显示", async () => {
    invokeState.decideResult = makeDecision({
      autoExecute: false,
      action: "continue_active",
      taskId: "t-in",
      blockReason: "target_input_required",
      candidates: [{ taskId: "t-in", projectId: "p1", score: 9, reason: "权限阻塞" }],
    });
    render(<Harness tasks={[makeTask("t0"), makeTask("t-in", "input_required")]} />);
    const ta = screen.getByLabelText("统一会话需求输入");
    fireEvent.change(ta, { target: { value: "帮我回它" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));

    await screen.findByTestId("dispatcher-confirm-panel");
    expect(invokeMock.mock.calls.filter(([c]) => c === "send_input")).toHaveLength(0);
    fireEvent.click(screen.getByText("只跳转去处理权限"));
    await waitFor(() => expect(screen.getByTestId("current-view").textContent).toBe("t-in"));
  });

  test("⑦ 统一会话固定 Enter 直接发送（即使全局设为 ⌘Enter），Shift+Enter 与输入法组合态回车不发送", async () => {
    render(<Harness tasks={[makeTask("t0"), makeTask("t1")]} />);
    const ta = screen.getByLabelText("统一会话需求输入");
    expect(screen.getByText(/Enter 发送 · Shift\+Enter 换行/)).toBeTruthy();

    fireEvent.change(ta, { target: { value: "Enter 直接发这条" } });

    // Shift+Enter 原生换行（不 preventDefault、不触发路由）
    const shiftPrevented = !fireEvent.keyDown(ta, { key: "Enter", shiftKey: true });
    expect(shiftPrevented).toBe(false);

    // 中文输入法组合态（isComposing / keyCode 229）回车是上屏候选，绝不发送
    fireEvent.keyDown(ta, { key: "Enter", isComposing: true });
    fireEvent.keyDown(ta, { key: "Enter", keyCode: 229 });
    expect(invokeMock.mock.calls.filter(([c]) => c === "dispatcher_decide")).toHaveLength(0);

    // 全局 send_shortcut 在 mock 里就是 mod_enter，但统一会话裸 Enter 仍直接发送且阻止插入换行
    const barePrevented = !fireEvent.keyDown(ta, { key: "Enter" });
    expect(barePrevented).toBe(true);
    await waitFor(() => expect(invokeMock.mock.calls.filter(([c]) => c === "dispatcher_decide")).toHaveLength(1));
    await waitFor(() => expect(screen.getByTestId("current-view").textContent).toBe("t1"), { timeout: 2500 });
  });

  test("⑧ 统一会话只展示通过统一会话产生的记录，自己在左侧终端聊产生的 terminal 记录不重复显示", async () => {
    invokeState.records = [
      mkRecord({ id: "us_u1", userText: "这是统一会话里发的需求", replyText: "统一会话的回复内容", source: "unified", createdAt: 1000 }),
      mkRecord({ id: "us_t1", userText: "我自己在左侧终端敲的话", replyText: "终端里的回复内容", source: "terminal", createdAt: 2000 }),
    ];
    render(<Harness tasks={[makeTask("t0"), makeTask("t1")]} />);

    await screen.findByText("这是统一会话里发的需求");
    expect(screen.getByText("统一会话的回复内容")).toBeTruthy();
    expect(screen.queryByText("我自己在左侧终端敲的话")).toBeNull();
    expect(screen.queryByText("终端里的回复内容")).toBeNull();
  });
});

describe("协同进度区内嵌布局（绝不覆盖统一会话输入框）", () => {
  test("collabDock 与输入框在同一 us-bottom-dock 流式容器内且排在输入框之前，App 无全局悬浮卡片", () => {
    render(
      <Harness
        tasks={[makeTask("t0")]}
        collabDock={<div data-testid="test-collab-dock">协同进度卡</div>}
      />,
    );
    const dock = screen.getByTestId("test-collab-dock");
    const composer = document.querySelector(".us-composer")!;
    expect(composer).toBeTruthy();
    // 同一底部流式 dock 容器内（输入框的兄弟节点且排在其上方），不是浮在页面上的独立 fixed 层
    expect(dock.parentElement?.classList.contains("us-bottom-dock")).toBe(true);
    expect(composer.parentElement).toBe(dock.parentElement);
    expect(Boolean(dock.compareDocumentPosition(composer) & Node.DOCUMENT_POSITION_FOLLOWING)).toBe(true);

    // 样式红线断言：.cl-banner 规则块禁止出现 position: fixed（防未来改回悬浮遮挡输入框）
    // 样式红线断言：App 根层不再直接渲染全局悬浮 CollabStatusBanner，只在 renderCollabDockForProject 内渲染
    const idxFn = appTsxRaw.indexOf("function renderCollabDockForProject");
    expect(idxFn).toBeGreaterThan(0);
    const headBefore = appTsxRaw.slice(0, idxFn);
    const tailAfterFn = appTsxRaw.slice(idxFn + "function renderCollabDockForProject".length);
    // App 中只允许存在 renderCollabDockForProject 里的这一处 <CollabStatusBanner
    expect(headBefore).not.toContain("<CollabStatusBanner");
    expect(tailAfterFn.split("<CollabStatusBanner").length - 1).toBe(1);
  });
});
