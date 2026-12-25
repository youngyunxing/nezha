import { cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { useRef, useState } from "react";
import type { Project, RouteDecision, Task } from "../types";
import { PASTE_START } from "../utils/dispatchExec";
import { DispatchExecutor, type DispatcherDeps, type ViewSnapshot } from "../utils/dispatchExecutor";
import { useDispatcher } from "../hooks/useDispatcher";

const { invokeMock, listenMock, capturedListeners } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
  capturedListeners: new Map<string, (ev: { payload: unknown }) => void>(),
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: listenMock }));

const flushMicrotasks = () => new Promise<void>((resolve) => setTimeout(resolve, 0));
async function settle() {
  for (let i = 0; i < 6; i++) await Promise.resolve();
  await flushMicrotasks();
}

class ManualClock {
  t = 1_000_000;
  private timers: Array<{ id: number; at: number; fn: () => void; done: boolean }> = [];
  private nextId = 1;
  now = () => this.t;
  sleep = (ms: number) =>
    new Promise<void>((resolve) => {
      this.timers.push({ id: this.nextId++, at: this.t + ms, fn: resolve, done: false });
    });
  schedule = (fn: () => void, ms: number) => {
    const id = this.nextId++;
    this.timers.push({ id, at: this.t + ms, fn, done: false });
    return id;
  };
  cancelScheduled = (id: unknown) => {
    const item = this.timers.find((x) => x.id === id);
    if (item) item.done = true;
  };
  async advance(ms: number) {
    await settle();
    const target = this.t + ms;
    for (let guard = 0; guard < 2000; guard++) {
      const due = this.timers.filter((x) => !x.done && x.at <= target).sort((a, b) => a.at - b.at)[0];
      if (!due) break;
      due.done = true;
      this.t = due.at;
      due.fn();
      await settle();
    }
    this.t = target;
    await settle();
  }
}

const PROJECTS: Project[] = [{ id: "p1", name: "Nezha", path: "/tmp/p1", lastOpenedAt: 1 }];

function makeTask(id: string, status: Task["status"] = "idle"): Task {
  return {
    id,
    projectId: "p1",
    name: `会话-${id}`,
    prompt: "p",
    agent: "claude",
    permissionMode: "full_access",
    status,
    createdAt: 1,
    claudeSessionId: `sid-${id}`,
  };
}

function makeDecision(overrides: Partial<RouteDecision> = {}): RouteDecision {
  return {
    requestId: "req_fs_1",
    action: "continue_active",
    taskId: "t1",
    projectId: "p1",
    confidence: 0.95,
    reason: "飞书路由",
    candidates: [],
    autoExecute: true,
    cleanPrompt: "[from: ou_abc]\n请修复登录",
    ...overrides,
  };
}

describe("DispatchExecutor 非桌面通道守卫（飞书执行不抢桌面）", () => {
  test("executePrecomputedDecision 不二次路由、不跳屏、不 restoreView、不清未读、不弹桌面通知与 banner", async () => {
    const clock = new ManualClock();
    const tasks = [makeTask("t1", "awaiting_review")];
    const decide = vi.fn();
    const navigateToTask = vi.fn();
    const restoreView = vi.fn();
    const markTaskRead = vi.fn();
    const notify = vi.fn();
    const sent: string[] = [];
    const records: Array<Record<string, unknown>> = [];

    const deps: DispatcherDeps = {
      getTasks: () => tasks,
      getProjects: () => PROJECTS,
      getModelPolicy: () => null,
      isAutoJumpEnabled: () => true, // 即使桌面开启自动跳转，飞书通道也绝不跳
      getUserNavEpoch: () => 0,
      isWindowVisible: () => true,
      getCurrentView: () => ({ projectId: "p1", selectedTaskId: "other", isNewTask: false, localSession: null }),
      navigateToTask,
      restoreView,
      markTaskRead,
      sendInput: (_id, data) => {
        sent.push(data);
        return Promise.resolve(true);
      },
      resumeWithPrompt: vi.fn(async () => true),
      createTask: vi.fn(async () => "new_1"),
      forkTask: vi.fn(async () => "fork_1"),
      decide,
      recordExecution: (input) => {
        records.push(input as unknown as Record<string, unknown>);
        return Promise.resolve();
      },
      sendFeedback: vi.fn(async () => {}),
      notify,
    };
    const ex = new DispatchExecutor(deps, { now: clock.now, sleep: clock.sleep, schedule: clock.schedule, cancelScheduled: clock.cancelScheduled });

    const p = ex.executePrecomputedDecision(makeDecision(), "", "feishu");
    await clock.advance(300);
    await p;
    await settle();

    expect(decide).not.toHaveBeenCalled();
    expect(navigateToTask).not.toHaveBeenCalled();
    expect(restoreView).not.toHaveBeenCalled();
    expect(markTaskRead).not.toHaveBeenCalled(); // awaiting_review 远程写入也不清未读
    expect(notify).not.toHaveBeenCalled();
    expect(ex.getSnapshot().banner).toBeNull();
    expect(ex.getSnapshot().phase).toBe("idle"); // 不翻桌面总台弹窗状态
    expect(sent[0]).toContain(PASTE_START);
    expect(sent[0]).toContain("请修复登录");
    expect(sent[sent.length - 1]).toBe("\r");
    expect(records.length).toBe(1);
    expect(records[0].result).toBe("sent");
    expect(records[0].navigated).toBe(false);
  });

  test("飞书排队项稍后队列排空时仍不清未读、不弹桌面 toast", async () => {
    const clock = new ManualClock();
    let tasks = [makeTask("t1", "running")];
    const markTaskRead = vi.fn();
    const notify = vi.fn();
    const sent: string[] = [];
    const records: Array<{ result: string }> = [];

    const deps: DispatcherDeps = {
      getTasks: () => tasks,
      getProjects: () => PROJECTS,
      getModelPolicy: () => null,
      isAutoJumpEnabled: () => true,
      getUserNavEpoch: () => 0,
      isWindowVisible: () => true,
      getCurrentView: () => ({ projectId: "p1", selectedTaskId: "t1", isNewTask: false, localSession: null }),
      navigateToTask: vi.fn(),
      restoreView: vi.fn(),
      markTaskRead,
      sendInput: (_id, data) => {
        sent.push(data);
        return Promise.resolve(true);
      },
      resumeWithPrompt: vi.fn(async () => true),
      createTask: vi.fn(async () => "n"),
      forkTask: vi.fn(async () => "f"),
      decide: vi.fn(),
      recordExecution: (input) => {
        records.push(input as unknown as { result: string });
        return Promise.resolve();
      },
      sendFeedback: vi.fn(async () => {}),
      notify,
    };
    const ex = new DispatchExecutor(deps, { now: clock.now, sleep: clock.sleep, schedule: clock.schedule, cancelScheduled: clock.cancelScheduled });
    await ex.executePrecomputedDecision(makeDecision(), "", "feishu");
    expect(ex.getSnapshot().queue).toHaveLength(1);
    expect(records[0].result).toBe("queued");

    // 会话结束一轮进入 awaiting_review（桌面用户未读尚未看）→ 队列排空
    tasks = [makeTask("t1", "awaiting_review")];
    ex.onTasksChanged(tasks);
    await clock.advance(1000);
    await settle();

    expect(sent.some((s) => s.includes("请修复登录"))).toBe(true);
    expect(markTaskRead).not.toHaveBeenCalled();
    expect(notify).not.toHaveBeenCalled();
    expect(records.some((r) => r.result === "sent")).toBe(true);
  });
});

describe("useDispatcher 飞书事件桥（dispatcher:execute → 单例 executor → 回报 feishu_report_execution）", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    listenMock.mockReset();
    capturedListeners.clear();
    listenMock.mockImplementation(async (eventName: string, cb: (ev: { payload: unknown }) => void) => {
      capturedListeners.set(eventName, cb);
      return () => {
        capturedListeners.delete(eventName);
      };
    });
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "load_app_settings") return { dispatcher_auto_jump: true };
      if (cmd === "dispatcher_recent") return [];
      if (cmd === "models_get_state") return { policy: null };
      if (cmd === "send_input") return undefined;
      if (cmd === "dispatcher_record_execution") return { ok: true };
      if (cmd === "feishu_report_execution") return true;
      return null;
    });
  });

  afterEach(() => cleanup());

  function HookProbe({ tasks, onNavigate, onRestore }: { tasks: Task[]; onNavigate: (projectId: string, taskId: string) => void; onRestore: (snap: ViewSnapshot) => void }) {
    const userNavEpochRef = useRef(0);
    const [view] = useState<ViewSnapshot>({ projectId: "p1", selectedTaskId: "t1", isNewTask: false, localSession: null });
    const d = useDispatcher({
      tasks,
      projects: PROJECTS,
      activeProjectId: "p1",
      userNavEpochRef,
      getCurrentView: () => view,
      navigateToTask: onNavigate,
      restoreView: onRestore,
      markTaskRead: () => {},
      resumeWithPrompt: vi.fn(async () => true),
      createTask: vi.fn(async () => "created_1"),
      forkTask: vi.fn(async () => "fork_1"),
      notify: () => {},
    });
    return (
      <div data-testid="hook-state" data-open={d.open ? "1" : "0"} data-phase={d.snapshot.phase}>
        {d.open ? "open" : "closed"}
      </div>
    );
  }

  test("收到 dispatcher:execute 后用预决策直接 send_input 写入会话（不调 dispatcher_decide）并回报飞书", async () => {
    const onNavigate = vi.fn();
    const onRestore = vi.fn();
    const tasks = [makeTask("t1", "idle")];
    const { getByTestId } = render(<HookProbe tasks={tasks} onNavigate={onNavigate} onRestore={onRestore} />);

    await waitFor(() => expect(capturedListeners.has("dispatcher:execute")).toBe(true));
    const cb = capturedListeners.get("dispatcher:execute")!;
    const d = makeDecision({ requestId: "req_feishu_e2e" });
    cb({ payload: { deliveryId: "dlv_1", requestId: d.requestId, decision: d, originChannel: "feishu" } });

    await waitFor(
      () => {
        const reportCalls = invokeMock.mock.calls.filter(([cmd]) => cmd === "feishu_report_execution");
        expect(reportCalls.length).toBeGreaterThanOrEqual(1);
      },
      { timeout: 4000 },
    );

    const cmds = invokeMock.mock.calls.map(([c]) => c);
    expect(cmds).not.toContain("dispatcher_decide");
    expect(onNavigate).not.toHaveBeenCalled();
    expect(onRestore).not.toHaveBeenCalled();
    expect(getByTestId("hook-state").getAttribute("data-open")).toBe("0");
    expect(getByTestId("hook-state").getAttribute("data-phase")).toBe("idle");

    const pasteCall = invokeMock.mock.calls.find(([cmd, args]) => cmd === "send_input" && String((args as { data: string }).data).includes("请修复登录"));
    expect(pasteCall).toBeTruthy();

    const report = invokeMock.mock.calls.find(([cmd]) => cmd === "feishu_report_execution")![1] as { input: { requestId: string; result: string; navigated?: boolean } };
    expect(report.input.requestId).toBe("req_feishu_e2e");
    expect(report.input.result).toBe("sent");
    expect(report.input.navigated).toBe(false);
  });

  test("目标 input_required 时不粘贴、不代按回车，回执 blocked_input_required", async () => {
    const onNavigate = vi.fn();
    const onRestore = vi.fn();
    const tasks = [makeTask("t1", "input_required")];
    render(<HookProbe tasks={tasks} onNavigate={onNavigate} onRestore={onRestore} />);
    await waitFor(() => expect(capturedListeners.has("dispatcher:execute")).toBe(true));
    const cb = capturedListeners.get("dispatcher:execute")!;

    cb({
      payload: {
        deliveryId: "dlv_2",
        requestId: "req_fs_block",
        decision: makeDecision({ requestId: "req_fs_block" }),
        originChannel: "feishu",
      },
    });

    await waitFor(
      () => {
        const report = invokeMock.mock.calls.find(([cmd]) => cmd === "feishu_report_execution");
        expect(report).toBeTruthy();
      },
      { timeout: 3000 },
    );
    const sendCalls = invokeMock.mock.calls.filter(([cmd]) => cmd === "send_input");
    expect(sendCalls.length).toBe(0);
    const report = invokeMock.mock.calls.find(([cmd]) => cmd === "feishu_report_execution")![1] as { input: { result: string } };
    expect(report.input.result).toBe("blocked_input_required");
  });
});
