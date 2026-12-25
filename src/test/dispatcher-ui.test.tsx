import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { useRef, useState } from "react";
import type { Project, RouteDecision, Task } from "../types";
import { I18nProvider } from "../i18n";
import { useDispatcher } from "../hooks/useDispatcher";
import type { ViewSnapshot } from "../utils/dispatchExecutor";
import { DispatcherDialog } from "../components/dispatcher/DispatcherDialog";
import { DispatcherBanner } from "../components/dispatcher/DispatcherBanner";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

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

const invokeState = {
  decideResult: makeDecision(),
  autoJump: true,
};

function Harness({ tasks }: { tasks: Task[] }) {
  const [view, setView] = useState<ViewSnapshot>({
    projectId: "p1",
    selectedTaskId: "t0",
    isNewTask: false,
    localSession: null,
  });
  const userNavEpochRef = useRef(0);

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
      <input data-testid="fake-terminal-input" readOnly value="" onChange={() => {}} />
      <div data-testid="current-view">{view.selectedTaskId ?? "none"}</div>
      <button type="button" data-testid="open-dp" onClick={() => dispatcher.setOpen(true)}>
        打开总台
      </button>
      <DispatcherDialog dispatcher={dispatcher} tasks={tasks} projects={PROJECTS} />
      <DispatcherBanner
        banner={dispatcher.snapshot.banner}
        onRevert={() => void dispatcher.feedback("revert_jump")}
        onGoTo={(pid, tid) => {
          dispatcher.clearBanner();
          dispatcher.jumpToTaskOnly(pid, tid);
        }}
        onClose={dispatcher.clearBanner}
      />
    </I18nProvider>
  );
}

beforeEach(() => {
  invokeState.decideResult = makeDecision();
  invokeState.autoJump = true;
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case "load_app_settings":
        return { dispatcher_auto_jump: invokeState.autoJump, send_shortcut: "mod_enter" };
      case "models_get_state":
        return { policy: { tiers: { fast: "ds", standard: "ds", deep: "kimi" } } };
      case "dispatcher_recent":
        return [];
      case "dispatcher_decide":
        return { ...invokeState.decideResult, requestId: `req-${Math.random().toString(36).slice(2, 8)}` };
      case "send_input":
        return null;
      case "dispatcher_record_execution":
        return { ok: true };
      case "dispatcher_feedback":
        return null;
      case "save_autonomy_settings":
        invokeState.autoJump = Boolean((args?.patch as { dispatcherAutoJump?: boolean })?.dispatcherAutoJump);
        return { dispatcher_auto_jump: invokeState.autoJump };
      default:
        return null;
    }
  });
});

afterEach(() => {
  cleanup();
});

describe("Dispatcher UI + useDispatcher", () => {
  test("① ⌘K capture shortcut toggles dialog, ignores Ctrl+K / Cmd+Shift+K, draft survives close and reopen", async () => {
    render(<Harness tasks={[makeTask("t0"), makeTask("t1")]} />);
    expect(screen.queryByRole("dialog")).toBeNull();

    fireEvent.keyDown(window, { key: "k", metaKey: true, ctrlKey: true });
    fireEvent.keyDown(window, { key: "k", metaKey: true, shiftKey: true });
    expect(screen.queryByRole("dialog")).toBeNull();

    fireEvent.keyDown(window, { key: "k", metaKey: true });
    expect(await screen.findByRole("dialog")).toBeTruthy();

    const ta = screen.getByLabelText("统一入口需求输入") as HTMLTextAreaElement;
    fireEvent.change(ta, { target: { value: "写到一半的草稿内容" } });
    fireEvent.click(screen.getByLabelText("关闭统一入口"));
    expect(screen.queryByRole("dialog")).toBeNull();

    // 再按大写 K 的 ⌘K 重新打开
    fireEvent.keyDown(window, { key: "K", metaKey: true });
    expect(await screen.findByRole("dialog")).toBeTruthy();
    expect((screen.getByLabelText("统一入口需求输入") as HTMLTextAreaElement).value).toBe("写到一半的草稿内容");
  });

  test("② auto jump sends cleanPrompt via send_input, closes dialog, and 返回 restores view + sends revert_jump feedback", async () => {
    render(<Harness tasks={[makeTask("t0"), makeTask("t1")]} />);
    fireEvent.keyDown(window, { key: "k", metaKey: true });
    const ta = await screen.findByLabelText("统一入口需求输入");
    fireEvent.change(ta, { target: { value: "/fast 帮我补个测试" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));

    await waitFor(() => expect(screen.getByTestId("current-view").textContent).toBe("t1"), { timeout: 2500 });
    // send_input 两次：paste 干净文本 + 延时后回车（不携带 /fast）
    const sendCalls = invokeMock.mock.calls.filter(([cmd]) => cmd === "send_input");
    expect(sendCalls[0][1]).toEqual({ taskId: "t1", data: "\x1b[200~干净的需求\x1b[201~" });
    expect(sendCalls[1][1]).toEqual({ taskId: "t1", data: "\r" });

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull(), { timeout: 1500 });
    const banner = screen.getByTestId("dispatcher-banner");
    expect(banner.getAttribute("data-kind")).toBe("jumped");

    fireEvent.click(within(banner).getByText("返回"));
    await waitFor(() => expect(screen.getByTestId("current-view").textContent).toBe("t0"));
    expect(screen.queryByTestId("dispatcher-banner")).toBeNull();
    const fb = invokeMock.mock.calls.find(([cmd]) => cmd === "dispatcher_feedback");
    expect(fb?.[1]).toMatchObject({ correction: "revert_jump" });
  });

  test("③ low confidence clarify stays in dialog without sending; 不是这个 marks reassign and restores input draft", async () => {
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
    fireEvent.keyDown(window, { key: "k", metaKey: true });
    const ta = await screen.findByLabelText("统一入口需求输入");
    fireEvent.change(ta, { target: { value: "帮我弄一下那个" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));

    await screen.findByTestId("dispatcher-confirm-panel");
    expect(invokeMock.mock.calls.filter(([c]) => c === "send_input")).toHaveLength(0);
    expect(screen.getByTestId("current-view").textContent).toBe("t0");
    expect(screen.queryByRole("dialog")).not.toBeNull();

    fireEvent.click(screen.getByText("不是这个"));
    await waitFor(() => {
      expect(screen.queryByTestId("dispatcher-confirm-panel")).toBeNull();
    });
    expect((screen.getByLabelText("统一入口需求输入") as HTMLTextAreaElement).value).toBe("帮我弄一下那个");
    const fb = invokeMock.mock.calls.find(([cmd]) => cmd === "dispatcher_feedback");
    expect(fb?.[1]).toMatchObject({ correction: "reassign" });
  });

  test("④ running target queues message with position and supports cancel", async () => {
    invokeState.decideResult = makeDecision({ cleanPrompt: "排队第一条" });
    render(<Harness tasks={[makeTask("t0"), makeTask("t1", "running")]} />);
    fireEvent.click(screen.getByTestId("open-dp"));
    const ta = await screen.findByLabelText("统一入口需求输入");
    fireEvent.change(ta, { target: { value: "排队第一条" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));

    const list = await screen.findByTestId("dispatcher-queue-list");
    await waitFor(() => expect(list.textContent).toContain("第 1 位"));
    expect(invokeMock.mock.calls.filter(([c]) => c === "send_input")).toHaveLength(0);
    fireEvent.click(within(list).getByRole("button", { name: "取消排队" }));
    await waitFor(() => expect(screen.queryByTestId("dispatcher-queue-list")).toBeNull());
  });

  test("⑤ 自动跳转 switch persists via save_autonomy_settings and updates aria-checked", async () => {
    render(<Harness tasks={[makeTask("t1")]} />);
    fireEvent.click(screen.getByTestId("open-dp"));
    const sw = await screen.findByRole("switch", { name: "自动跳转" });
    await waitFor(() => expect(sw.getAttribute("aria-checked")).toBe("true"));
    fireEvent.click(sw);
    await waitFor(() => expect(sw.getAttribute("aria-checked")).toBe("false"));
    expect(invokeMock.mock.calls.find(([c]) => c === "save_autonomy_settings")?.[1]).toEqual({
      patch: { dispatcherAutoJump: false },
    });
  });

  test("⑥ input_required decision never writes PTY; candidate 只跳转去处理权限 only navigates", async () => {
    invokeState.decideResult = makeDecision({
      autoExecute: false,
      action: "continue_active",
      taskId: "t-in",
      blockReason: "target_input_required",
      candidates: [{ taskId: "t-in", projectId: "p1", score: 9, reason: "权限阻塞" }],
    });
    render(<Harness tasks={[makeTask("t0"), makeTask("t-in", "input_required")]} />);
    fireEvent.click(screen.getByTestId("open-dp"));
    const ta = await screen.findByLabelText("统一入口需求输入");
    fireEvent.change(ta, { target: { value: "帮我回它" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));

    await screen.findByTestId("dispatcher-confirm-panel");
    expect(screen.queryByText("确认转入")).toBeNull();
    fireEvent.click(screen.getByText("只跳转去处理权限"));
    await waitFor(() => expect(screen.getByTestId("current-view").textContent).toBe("t-in"));
    expect(invokeMock.mock.calls.filter(([c]) => c === "send_input")).toHaveLength(0);
  });
});
