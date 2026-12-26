import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { Project, Task, UnifiedSessionRecord } from "../types";
import { DispatchExecutor, type DispatcherDeps } from "../utils/dispatchExecutor";
import { useDispatcher } from "../hooks/useDispatcher";
import { UnifiedSessionPanel } from "../components/unified/UnifiedSessionPanel";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

function mkTask(id: string, status: Task["status"] = "idle", extra: Partial<Task> = {}): Task {
  return {
    id,
    projectId: "p1",
    name: `任务${id}`,
    prompt: `任务${id}`,
    agent: "claude",
    permissionMode: "full_access",
    status,
    processAlive: true,
    createdAt: 1000,
    updatedAt: 1000,
    claudeSessionId: `sid-${id}`,
    ...extra,
  };
}

function mkExecDeps(initialTasks: Task[]) {
  const tasks = [...initialTasks];
  const events: Array<Record<string, unknown>> = [];
  const sentInputs: Array<{ taskId: string; data: string }> = [];
  const deps: DispatcherDeps = {
    getTasks: () => tasks,
    getProjects: () => [{ id: "p1", name: "P1", path: "/tmp/p1", lastOpenedAt: 1 }],
    getModelPolicy: () => null,
    isAutoJumpEnabled: () => true,
    getUserNavEpoch: () => 0,
    isWindowVisible: () => true,
    getCurrentView: () => ({ projectId: "p1", selectedTaskId: null, isNewTask: false, localSession: null }),
    navigateToTask: vi.fn(),
    restoreView: vi.fn(),
    markTaskRead: () => {},
    sendInput: vi.fn(async (taskId: string, data: string) => {
      sentInputs.push({ taskId, data });
      return true;
    }),
    resumeWithPrompt: vi.fn(async (t: Task) => {
      t.status = "running";
      return true;
    }),
    createTask: vi.fn(async () => "new_t"),
    forkTask: vi.fn(async () => null),
    decide: vi.fn(),
    recordExecution: vi.fn(async () => {}),
    sendFeedback: vi.fn(async () => {}),
    notify: vi.fn(),
    onDispatchActivity: (ev) => {
      events.push(ev as unknown as Record<string, unknown>);
    },
  };
  return { deps, tasks, events, sentInputs };
}

afterEach(() => cleanup());

describe("DispatchExecutor.followUpOnTask：定向追问原会话、连续追问排队、绝不重猜路由或跳屏", () => {
  test("空闲活会话直接粘贴发送，不调用 decide/createTask，不 navigateToTask，记录带 replyToRecordId", async () => {
    const h = mkExecDeps([mkTask("t-a", "idle")]);
    const ex = new DispatchExecutor(h.deps);

    const res = await ex.followUpOnTask("t-a", "阈值改成 5% 试试", { replyToRecordId: "us_parent_1" });
    expect(res.ok).toBe(true);
    expect(h.deps.decide).not.toHaveBeenCalled();
    expect(h.deps.createTask).not.toHaveBeenCalled();
    expect(h.deps.navigateToTask).not.toHaveBeenCalled();
    expect(h.deps.notify).not.toHaveBeenCalled();
    expect(h.sentInputs.length).toBeGreaterThanOrEqual(2);
    expect(h.sentInputs[0].taskId).toBe("t-a");
    expect(h.sentInputs[0].data).toContain("阈值改成 5% 试试");
    expect(h.sentInputs.some((x) => x.data === "\r")).toBe(true);

    const queuedEv = h.events.find((e) => e.kind === "queued");
    const delivEv = h.events.find((e) => e.kind === "delivered");
    expect(queuedEv?.replyToRecordId).toBe("us_parent_1");
    expect(delivEv?.replyToRecordId).toBe("us_parent_1");
    expect(queuedEv?.requestId).toBe(delivEv?.requestId);
  });

  test("会话正在 running 时连发两条追问：全部进同一 taskId 的 FIFO 队列按顺序排队，绝不新建任务", async () => {
    const h = mkExecDeps([mkTask("t-a", "running")]);
    const ex = new DispatchExecutor(h.deps);

    const r1 = await ex.followUpOnTask("t-a", "第一问", { replyToRecordId: "us_p1" });
    const r2 = await ex.followUpOnTask("t-a", "第二问", { replyToRecordId: "us_p2" });
    expect(r1.ok && r2.ok).toBe(true);

    const q = ex.getSnapshot().queue;
    expect(q.length).toBe(2);
    expect(q[0].prompt).toBe("第一问");
    expect(q[1].prompt).toBe("第二问");
    expect(q[0].taskId).toBe("t-a");
    expect(q[1].taskId).toBe("t-a");
    expect(q[0].requestId).not.toBe(q[1].requestId);
    // 预写的 queued 活动记录各自带不同的 replyToRecordId（按 requestId 唯一核对，后端也按 requestId 幂等去重）
    const qEvents = h.events.filter((e) => e.kind === "queued" && (e.requestId as string)?.startsWith("fu_"));
    const ridToReplyTo = new Map(qEvents.map((e) => [e.requestId as string, e.replyToRecordId]));
    expect(ridToReplyTo.get(q[0].requestId)).toBe("us_p1");
    expect(ridToReplyTo.get(q[1].requestId)).toBe("us_p2");
    expect(h.deps.createTask).not.toHaveBeenCalled();
    ex.dispose();
  });

  test("目标正在 input_required 权限菜单：直接拒绝且不写任何按键到 PTY", async () => {
    const h = mkExecDeps([mkTask("t-a", "input_required")]);
    const ex = new DispatchExecutor(h.deps);
    const res = await ex.followUpOnTask("t-a", "别乱按", { replyToRecordId: "us_p1" });
    expect(res.ok).toBe(false);
    expect(res.recorded).toBe(false);
    expect(res.error).toContain("权限");
    expect(h.sentInputs.length).toBe(0);
  });

  test("唤醒失败竞态：预写卡用 close_reply_record 关闭并写明原因，绝不永远转圈", async () => {
    const h = mkExecDeps([mkTask("t-a", "done", { processAlive: false })]);
    (h.deps.resumeWithPrompt as ReturnType<typeof vi.fn>).mockResolvedValue(false);
    const ex = new DispatchExecutor(h.deps);
    const res = await ex.followUpOnTask("t-a", "继续往下做", { replyToRecordId: "us_p1" });
    expect(res.ok).toBe(false);
    expect(res.recorded).toBe(true);
    const closeEv = h.events.find((e) => e.kind === "close_reply_record");
    expect(closeEv).toBeTruthy();
    expect(String(closeEv?.replyText)).toContain("唤醒");
  });
});

function mkRecord(overrides: Partial<UnifiedSessionRecord>): UnifiedSessionRecord {
  return {
    id: "us_r1",
    requestId: "req_1",
    taskId: "t1",
    projectId: "p1",
    taskTitle: "期权辅助面板",
    userText: "期权一级超跌会通知飞书吗",
    replyText: "不会，目前只用于页面展示。",
    status: "completed",
    source: "unified",
    createdAt: 1000,
    updatedAt: 2000,
    finishedAt: 2000,
    ...overrides,
  };
}

describe("右侧统一会话「回复继续处理」交互：绑定连续追问 + 退出恢复智能路由", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "unified_session_list_records") {
        return [
          mkRecord({ id: "us_r1", taskId: "t1", taskTitle: "期权辅助面板", userText: "期权一级超跌会通知飞书吗" }),
          mkRecord({ id: "us_c1", taskId: undefined, collabRunId: "run_video_1", taskTitle: "协同：小市值策略在QMT运行", status: "collab", userText: "QMT 收益截图做视频" }),
        ];
      }
      if (cmd === "load_app_settings") return { dispatcher_auto_jump: false, send_shortcut: "mod_enter" };
      if (cmd === "models_get_state") return { policy: { tiers: { fast: "ds", standard: "ds", deep: "kimi" } } };
      if (cmd === "dispatcher_decide") {
        return {
          requestId: "req-normal-99",
          action: "create_new",
          taskId: null,
          projectId: "p1",
          confidence: 0.95,
          reason: "新需求",
          candidates: [],
          autoExecute: true,
          cleanPrompt: "新话题",
        };
      }
      return null;
    });
  });

  function PanelHarness({ onCollabSteerToRun }: { onCollabSteerToRun?: (runId: string, text: string, opts?: { replyToRecordId?: string }) => Promise<{ ok: boolean; error?: string }> }) {
    const tasks = [mkTask("t1", "idle"), mkTask("t2", "idle", { name: "另一个任务" })];
    const projects: Project[] = [{ id: "p1", name: "P1", path: "/tmp/p1", lastOpenedAt: 1 }];
    const userNavEpochRef = useRef(0);
    const dispatcher = useDispatcher({
      tasks,
      projects,
      activeProjectId: "p1",
      userNavEpochRef,
      getCurrentView: () => ({ projectId: "p1", selectedTaskId: null, isNewTask: false, localSession: null }),
      navigateToTask: () => {},
      restoreView: () => {},
      markTaskRead: () => {},
      resumeWithPrompt: vi.fn(async () => true),
      createTask: vi.fn(async () => "t_new"),
      forkTask: vi.fn(async () => null),
      notify: () => {},
    });
    return (
      <UnifiedSessionPanel
        dispatcher={dispatcher}
        tasks={tasks}
        projects={projects}
        onOpenTarget={vi.fn()}
        onCollabSteerToRun={onCollabSteerToRun}
      />
    );
  }

  test("点「回复继续处理」后连续追问 2 次都定向发给原 taskId，时间线不跳路由；点 × 退出后恢复普通派发", async () => {
    render(<PanelHarness />);
    const btn = await screen.findByTestId("us-reply-btn-r-us_r1");
    fireEvent.click(btn);

    const bar = screen.getByTestId("us-reply-target-bar");
    expect(bar.textContent).toContain("回复继续处理");
    expect(bar.textContent).toContain("期权一级超跌会通知飞书吗");
    expect(document.activeElement).toBe(screen.getByLabelText("统一会话需求输入"));

    const ta = screen.getByLabelText("统一会话需求输入") as HTMLTextAreaElement;
    fireEvent.change(ta, { target: { value: "那二级超跌呢？" } });
    fireEvent.keyDown(ta, { key: "Enter" });

    // 第一次发送后仍保持回复绑定，连续发第二句不退出
    await waitFor(() =>
      expect(invokeMock.mock.calls.some(([c, a]) => c === "send_input" && JSON.stringify(a).includes("二级超跌"))).toBe(true),
    );
    expect(screen.getByTestId("us-reply-target-bar")).toBeTruthy();
    expect(ta.value).toBe("");

    fireEvent.change(ta, { target: { value: "阈值按 3% 算" } });
    fireEvent.keyDown(ta, { key: "Enter" });
    await waitFor(() =>
      expect(invokeMock.mock.calls.some(([c, a]) => c === "send_input" && JSON.stringify(a).includes("阈值按 3% 算"))).toBe(true),
    );

    // 两次定向追问都没有调用 dispatcher_decide 路由，且 unified_session_record_activity 带了 replyToRecordId=us_r1
    expect(invokeMock.mock.calls.some(([c]) => c === "dispatcher_decide")).toBe(false);
    const actCalls = invokeMock.mock.calls.filter(([c, a]) => c === "unified_session_record_activity" && (a as { activity?: { replyToRecordId?: string } }).activity?.replyToRecordId === "us_r1");
    expect(actCalls.length).toBeGreaterThanOrEqual(2);

    // 点 × 退出回复模式：引用条消失，后续消息恢复普通智能路由
    fireEvent.click(screen.getByTestId("us-cancel-reply-target"));
    expect(screen.queryByTestId("us-reply-target-bar")).toBeNull();
    fireEvent.change(ta, { target: { value: "新话题：帮我写个脚本" } });
    fireEvent.keyDown(ta, { key: "Enter" });
    await waitFor(() => expect(invokeMock.mock.calls.some(([c]) => c === "dispatcher_decide")).toBe(true));
  });

  test("协同记录卡也有「回复继续处理」：锁定后追问直接转给该协同 runId 并把回复写回右侧时间线", async () => {
    const onCollabSteerToRun = vi.fn(async (_r: string, _t: string, _o?: { replyToRecordId?: string }) => ({ ok: true }));
    render(<PanelHarness onCollabSteerToRun={onCollabSteerToRun} />);
    fireEvent.click(await screen.findByTestId("us-reply-btn-r-us_c1"));

    expect(screen.getByTestId("us-reply-target-bar").textContent).toContain("回复协同总控");
    const ta = screen.getByLabelText("统一会话需求输入") as HTMLTextAreaElement;
    fireEvent.change(ta, { target: { value: "先别发视频了" } });
    fireEvent.keyDown(ta, { key: "Enter" });

    await waitFor(() => expect(onCollabSteerToRun).toHaveBeenCalledWith("run_video_1", "先别发视频了", { replyToRecordId: "us_c1" }));
    expect(invokeMock.mock.calls.some(([c]) => c === "dispatcher_decide")).toBe(false);
  });
});
