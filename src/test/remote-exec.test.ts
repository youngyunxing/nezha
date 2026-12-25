import { describe, expect, test, vi } from "vitest";
import type { RouteDecision, Task } from "../types";
import { DispatchExecutor, type DispatcherDeps, type RemoteExecContext } from "../utils/dispatchExecutor";

function task(id: string, status: Task["status"]): Task {
  return { id, projectId: "p1", name: `任务${id}`, prompt: id, agent: "claude", permissionMode: "full_access", status, createdAt: 1, claudeSessionId: `sid-${id}` };
}

function makeDeps(tasks: Task[], action = "continue_active"): { deps: DispatcherDeps; remoteReports: Array<Record<string, unknown>>; sentInputs: string[] } {
  const remoteReports: Array<Record<string, unknown>> = [];
  const sentInputs: string[] = [];
  const deps: DispatcherDeps = {
    getTasks: () => tasks,
    getProjects: () => [{ id: "p1", name: "Nezha", path: "/tmp/p1", lastOpenedAt: 1 }],
    getModelPolicy: () => null,
    isAutoJumpEnabled: () => true,
    getUserNavEpoch: () => 0,
    isWindowVisible: () => true,
    getCurrentView: () => ({ projectId: "p1", selectedTaskId: "t0", isNewTask: false, localSession: null }),
    navigateToTask: vi.fn(),
    restoreView: () => {},
    markTaskRead: vi.fn(),
    sendInput: vi.fn(async (_id: string, data: string) => {
      sentInputs.push(data);
      return true;
    }),
    resumeWithPrompt: vi.fn(async () => true),
    createTask: vi.fn(async () => "new-1"),
    forkTask: vi.fn(async () => "fork-1"),
    decide: vi.fn(async () => ({} as RouteDecision)),
    recordExecution: vi.fn(async () => ({})),
    sendFeedback: vi.fn(async () => ({})),
    notify: vi.fn(),
    reportRemoteResult: (r) => { remoteReports.push(r as unknown as Record<string, unknown>); },
  };
  void action;
  return { deps, remoteReports, sentInputs };
}

function decisionFor(action: RouteDecision["action"], taskId?: string): RouteDecision {
  return {
    requestId: "req-remote-1",
    action,
    taskId,
    projectId: "p1",
    confidence: 0.95,
    reason: "test",
    candidates: [],
    autoExecute: true,
    cleanPrompt: "远程发来的需求",
  };
}

const remote: RemoteExecContext = { channel: "wechat", chatKey: "wx_user_1", userText: "远程发来的需求", requestId: "req-remote-1" };

describe("远程统一入口经 DispatchExecutor 执行（不跳桌面屏、结果回报 remote_hub）", () => {
  test("活跃会话直接发送：回报 status=sent，绝不调用 navigateToTask 跳桌面屏", async () => {
    const { deps, remoteReports } = makeDeps([task("t1", "idle")]);
    const ex = new DispatchExecutor(deps, { sleep: async () => {}, schedule: () => 1, cancelScheduled: () => {} });
    await ex.executeRemotePrecomputedDecision(decisionFor("continue_active", "t1"), "远程发来的需求", remote);
    expect(remoteReports).toHaveLength(1);
    expect(remoteReports[0]).toMatchObject({ channel: "wechat", chatKey: "wx_user_1", status: "sent", targetTaskId: "t1" });
    expect(deps.navigateToTask).not.toHaveBeenCalled();
    expect(ex.getSnapshot().banner).toBeNull();
  });

  test("目标 running 时进入队列：回报 status=queued 带位置且不弹桌面 banner", async () => {
    const { deps, remoteReports } = makeDeps([task("t1", "running")]);
    const ex = new DispatchExecutor(deps);
    await ex.executeRemotePrecomputedDecision(decisionFor("continue_active", "t1"), "远程发来的需求", remote);
    expect(remoteReports).toHaveLength(1);
    expect(remoteReports[0]).toMatchObject({ status: "queued", targetTaskId: "t1", queuePosition: 1 });
    expect(ex.getSnapshot().queue).toHaveLength(1);
    expect(ex.getSnapshot().banner).toBeNull();
    expect(deps.navigateToTask).not.toHaveBeenCalled();
  });

  test("目标 input_required 时绝不写 PTY，回报 kind=input_required 供纯文字审批", async () => {
    const { deps, remoteReports, sentInputs } = makeDeps([task("t1", "input_required")]);
    const ex = new DispatchExecutor(deps);
    await ex.executeRemotePrecomputedDecision(decisionFor("continue_active", "t1"), "远程发来的需求", remote);
    expect(sentInputs).toHaveLength(0);
    expect(remoteReports).toHaveLength(1);
    expect(remoteReports[0]).toMatchObject({ status: "immediate", kind: "input_required", targetTaskId: "t1" });
  });

  test("新建会话成功后回报新 taskId 供跟踪回复", async () => {
    const { deps, remoteReports } = makeDeps([task("t1", "idle")]);
    const ex = new DispatchExecutor(deps, { sleep: async () => {}, schedule: () => 1, cancelScheduled: () => {} });
    await ex.executeRemotePrecomputedDecision(decisionFor("create_new"), "远程发来的需求", remote);
    expect(remoteReports).toHaveLength(1);
    expect(remoteReports[0]).toMatchObject({ status: "sent", targetTaskId: "new-1", projectId: "p1" });
    expect(deps.navigateToTask).not.toHaveBeenCalled();
  });

  test("排队项只在真正排空写入 PTY 后才回报 sent（带原 remote 上下文），入队阶段只报 queued", async () => {
    const tasks = [task("t1", "running")];
    const { deps, remoteReports, sentInputs } = makeDeps(tasks);
    const ex = new DispatchExecutor(deps, { sleep: async () => {}, schedule: () => 1, cancelScheduled: () => {} });
    await ex.executeRemotePrecomputedDecision(decisionFor("continue_active", "t1"), "远程发来的需求", remote);
    expect(remoteReports).toHaveLength(1);
    expect(remoteReports[0]).toMatchObject({ status: "queued" });
    expect(sentInputs).toHaveLength(0);

    // 前一轮回复结束进入 idle → 触发排空
    tasks[0] = task("t1", "idle");
    ex.onTasksChanged(tasks);
    await vi.waitFor(() => {
      expect(remoteReports).toHaveLength(2);
    });
    expect(remoteReports[1]).toMatchObject({ status: "sent", targetTaskId: "t1", channel: "wechat", chatKey: "wx_user_1" });
    expect(sentInputs.join("")).toContain("远程发来的需求");
    expect(ex.getSnapshot().queue).toHaveLength(0);
  });

  test("排队目标会话失败/取消：移除队列并即时回报 kind=cancelled 给原远程聊天", async () => {
    const tasks = [task("t1", "running")];
    const { deps, remoteReports } = makeDeps(tasks);
    const ex = new DispatchExecutor(deps);
    await ex.executeRemotePrecomputedDecision(decisionFor("continue_active", "t1"), "远程发来的需求", remote);
    tasks[0] = task("t1", "failed");
    ex.onTasksChanged(tasks);
    expect(remoteReports).toHaveLength(2);
    expect(remoteReports[1]).toMatchObject({ status: "immediate", kind: "cancelled", targetTaskId: "t1", chatKey: "wx_user_1" });
    expect(ex.getSnapshot().queue).toHaveLength(0);
  });

  test("分叉失败与目标项目缺失均即时回报 immediate 失败原因，不静默吞消息", async () => {
    const { deps, remoteReports } = makeDeps([task("t1", "idle")]);
    (deps.forkTask as ReturnType<typeof vi.fn>).mockResolvedValue(null);
    const ex = new DispatchExecutor(deps, { sleep: async () => {}, schedule: () => 1, cancelScheduled: () => {} });
    await ex.executeRemotePrecomputedDecision(decisionFor("fork", "t1"), "远程发来的需求", remote);
    expect(remoteReports).toHaveLength(1);
    expect(remoteReports[0]).toMatchObject({ status: "immediate", kind: "failed", targetTaskId: "t1" });

    const dNoPid = { ...decisionFor("create_new"), projectId: undefined };
    await ex.executeRemotePrecomputedDecision(dNoPid, "远程发来的需求", { ...remote, requestId: "req-remote-2" });
    expect(remoteReports).toHaveLength(2);
    expect(remoteReports[1]).toMatchObject({ status: "immediate", kind: "project_unresolved" });
  });
});
