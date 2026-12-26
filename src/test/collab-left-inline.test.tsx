import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useRef, useState } from "react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { CollabRunRecord, Project, Task } from "../types";
import { I18nProvider } from "../i18n";
import { useDispatcher } from "../hooks/useDispatcher";
import { parseUnifiedCollabExplicitPrefix, pickCollabTargetForExplicitSteer } from "../utils/collabLogic";
import { TaskList } from "../components/task-panel/TaskList";
import { CollabStatusBanner } from "../components/collab/CollabStatusBanner";
import { UnifiedSessionPanel } from "../components/unified/UnifiedSessionPanel";
import projectPageRaw from "../components/ProjectPage.tsx?raw";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

function mkRun(overrides: Partial<CollabRunRecord>): CollabRunRecord {
  return {
    runId: "run_1",
    projectId: "p1",
    objective: "小红书视频协同",
    originalPrompt: "小红书视频协同",
    difficulty: 4,
    stage: "executing",
    statusNote: "并行执行中",
    limits: { maxSubtasks: 4, maxFixRounds: 10, maxDurationMinutes: 0, maxTotalTokens: 1_000_000, maxEstimatedCostUsd: 50 },
    parallelWorkers: false,
    verifyCommand: null,
    allowVerify: false,
    permissionMode: "full_access",
    modelId: null,
    plan: null,
    executorTaskId: "w1",
    workerTaskIds: ["w1"],
    fixRoundsCompleted: 0,
    reviews: [],
    startedAt: 1000,
    updatedAt: 2000,
    stageStartedAt: 1000,
    executorStartedAt: 1000,
    budgetWindowStartedAt: 1000,
    budgetPauseReason: null,
    pausedFromStage: null,
    error: null,
    usedTotalTokens: 0,
    steerMessages: [
      { id: "m1", role: "user", text: "先做图文", createdAt: 100 },
      { id: "m2", role: "hub", text: "收到，已优先安排图文子 Agent。", createdAt: 200 },
    ],
    ...overrides,
  };
}

function mkTask(id: string): Task {
  return {
    id,
    projectId: "p1",
    name: `子任务${id}`,
    prompt: `子任务${id}`,
    agent: "claude",
    permissionMode: "full_access",
    status: "running",
    createdAt: 1000,
    updatedAt: 1000,
  };
}

const runA = mkRun({ runId: "run_a", objective: "小红书图文视频协同", executorTaskId: "w1", workerTaskIds: ["w1"] });
const runB = mkRun({
  runId: "run_b",
  objective: "机器学习模型部署协同",
  stage: "done",
  executorTaskId: "w2",
  workerTaskIds: ["w2"],
  updatedAt: 1500,
});

afterEach(() => cleanup());

describe("协同入口在主区域「会话」里展示与交互，左侧列表保持干净收纳", () => {
  test("左侧 TaskList 只保留协同主项（无分组行/无内嵌卡），子卡片默认收拢、点主项展开；当前会话协同高亮", () => {
    const onOpenCollabHub = vi.fn();
    render(
      <I18nProvider>
        <TaskList
          tasks={[mkTask("w1"), mkTask("w2")]}
          taskDisplayWindow="all"
          query=""
          selectedId={null}
          isNewTask={false}
          localSessions={[]}
          selectedLocalSessionId={null}
          onSelectLocalSession={vi.fn()}
          onResumeLocalSession={vi.fn()}
          onSelectTask={vi.fn()}
          onDeleteTask={vi.fn()}
          onRestoreTask={vi.fn()}
          onResumeTask={vi.fn()}
          onToggleTaskStar={vi.fn()}
          onRenameTask={vi.fn()}
          onReorderTasks={vi.fn()}
          renamingTaskId={null}
          onRenamingTaskIdChange={vi.fn()}
          onTaskDisplayWindowChange={vi.fn()}
          collabRuns={[runA, runB]}
          activeCollabSessionRunId="run_a"
          onOpenCollabHub={onOpenCollabHub}
        />
      </I18nProvider>,
    );

    expect(screen.queryByTestId("collab-status-banner")).toBeNull();
    expect(screen.getByTestId("collab-hub-row-run_a").getAttribute("data-active")).toBe("true");
    expect(screen.getByTestId("collab-hub-row-run_a").textContent).toContain("子卡片已收拢，点此展开");
    expect(screen.getByTestId("collab-hub-row-run_b").getAttribute("data-active")).toBe("false");
    expect(screen.getByTestId("collab-hub-row-run_b").textContent).toContain("子卡片已收拢，点此展开");
    // 不再单独生成「组」行，子卡片默认收拢；点协同主项展开子卡片
    expect(screen.queryByTestId("collab-group-toggle-run_a")).toBeNull();
    expect(screen.getByTestId("collab-hub-row-run_a").getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("子任务w1")).toBeNull();
    fireEvent.click(screen.getByTestId("collab-hub-row-run_a"));
    expect(screen.getByTestId("collab-hub-row-run_a").getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("子任务w1")).toBeTruthy();

    fireEvent.click(screen.getByTestId("collab-hub-row-run_b"));
    expect(onOpenCollabHub).toHaveBeenCalledWith("run_b");
  });

  test("协同主项切换规则：切到非当前协同默认展开子卡片；重复点同一当前协同才折叠/展开翻转", () => {
    function Harness() {
      const [activeId, setActiveId] = useState<string | null>(null);
      return (
        <TaskList
          tasks={[mkTask("w1"), mkTask("w2")]}
          taskDisplayWindow="all"
          query=""
          selectedId={null}
          isNewTask={false}
          localSessions={[]}
          selectedLocalSessionId={null}
          onSelectLocalSession={vi.fn()}
          onResumeLocalSession={vi.fn()}
          onSelectTask={vi.fn()}
          onDeleteTask={vi.fn()}
          onRestoreTask={vi.fn()}
          onResumeTask={vi.fn()}
          onToggleTaskStar={vi.fn()}
          onRenameTask={vi.fn()}
          onReorderTasks={vi.fn()}
          renamingTaskId={null}
          onRenamingTaskIdChange={vi.fn()}
          onTaskDisplayWindowChange={vi.fn()}
          collabRuns={[runA, runB]}
          activeCollabSessionRunId={activeId}
          onOpenCollabHub={(id) => setActiveId(id)}
        />
      );
    }
    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    );
    const btnA = () => screen.getByTestId("collab-hub-row-run_a");
    const btnB = () => screen.getByTestId("collab-hub-row-run_b");

    // 初始无协同激活，A 默认收拢；点 A（当前不是 A）→ 展开 A 子卡片并把主区切到 A
    expect(btnA().getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(btnA());
    expect(btnA().getAttribute("aria-expanded")).toBe("true");
    expect(btnA().getAttribute("data-active")).toBe("true");
    expect(screen.getByText("子任务w1")).toBeTruthy();

    // 再点同一个当前 A → 收拢；再点一次 → 展开（同项翻转）
    fireEvent.click(btnA());
    expect(btnA().getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("子任务w1")).toBeNull();
    fireEvent.click(btnA());
    expect(btnA().getAttribute("aria-expanded")).toBe("true");

    // 从 A 切到 B（当前不是 B）→ B 默认展开子卡片并激活 B
    fireEvent.click(btnB());
    expect(btnB().getAttribute("aria-expanded")).toBe("true");
    expect(btnB().getAttribute("data-active")).toBe("true");
    expect(screen.getByText("子任务w2")).toBeTruthy();

    // A 原本已是展开状态，切回 A（当前不是 A）→ 不能翻转成收拢，必须保持展开
    fireEvent.click(btnA());
    expect(btnA().getAttribute("aria-expanded")).toBe("true");
    expect(btnA().getAttribute("data-active")).toBe("true");
    expect(screen.getByText("子任务w1")).toBeTruthy();

    // 再次点同一个当前 A → 收拢 A（此时 B 仍处于展开态）
    fireEvent.click(btnA());
    expect(btnA().getAttribute("aria-expanded")).toBe("false");

    // 从 A 切到已展开的 B（当前不是 B）→ B 仍保持展开不翻转成收拢
    fireEvent.click(btnB());
    expect(btnB().getAttribute("aria-expanded")).toBe("true");
    expect(btnB().getAttribute("data-active")).toBe("true");
  });

  test("sessionView 全尺寸协同会话卡：一套输入框、对话就地展示与回复、不含冗长折叠详情", async () => {
    const onSteer = vi.fn(async () => ({ ok: true }));
    const onOpenTargetSpy = vi.fn();
    window.addEventListener("nezha:open-unified-session", onOpenTargetSpy);
    try {
      render(
        <CollabStatusBanner
          run={runA}
          visible
          sessionView
          tasks={[mkTask("w1")]}
          onClose={vi.fn()}
          onJumpTask={vi.fn()}
          onCancel={vi.fn()}
          onResume={vi.fn()}
          onFinishNow={vi.fn()}
          onSteer={onSteer}
          focusNonce={1}
        />,
      );
      const banner = screen.getByTestId("collab-status-banner");
      expect(banner.getAttribute("data-session-view")).toBe("true");
      expect(banner.textContent).toContain("协同总入口");
      expect(screen.getByTestId("collab-steer-thread").textContent).toContain("已优先安排图文子 Agent");
      expect(screen.queryByTestId("collab-budget-line")).toBeNull();
      expect(screen.queryByTestId("collab-followup-input")).toBeNull();
      // 会话视图不显示「切换协同」下拉与「手动接管」三按钮入口
      expect(screen.queryByTestId("collab-run-switcher")).toBeNull();
      expect(screen.queryByTestId("collab-manual-toggle")).toBeNull();
      expect(screen.queryByRole("button", { name: "保留现场结束编排" })).toBeNull();
      const inputEl = screen.getByTestId("collab-steer-input") as HTMLTextAreaElement;
      expect(inputEl.placeholder).toBe("对协同总入口说…");
      expect(document.querySelectorAll('[data-testid="collab-steer-input"]').length).toBe(1);
      // 点击协同主项打开会话视图后聚焦会话输入框
      expect(document.activeElement).toBe(inputEl);

      const input = screen.getByTestId("collab-steer-input") as HTMLTextAreaElement;
      fireEvent.change(input, { target: { value: "图文先打磨封面" } });
      fireEvent.keyDown(input, { key: "Enter" });
      await waitFor(() => expect(onSteer).toHaveBeenCalledWith("run_a", "图文先打磨封面"));
      expect(onOpenTargetSpy).not.toHaveBeenCalled();

      // ProjectPage 源码契约：主区域「会话」tab 下渲染协同会话 stage，并隐藏底层 RunningView
      expect(projectPageRaw).toContain('data-testid="collab-session-main-stage"');
      expect(projectPageRaw).toContain("renderCollabSessionMain");
      expect(projectPageRaw).toContain("!showingCollabSession");
      expect(projectPageRaw).toContain("协同：${collabShortTitle");
    } finally {
      window.removeEventListener("nezha:open-unified-session", onOpenTargetSpy);
    }
  });

  test("sessionView 无历史对话时不渲染多余的大空框和「先做图文」教学占位，只留简洁输入框", () => {
    const emptyRun = mkRun({ runId: "run_empty", stage: "done", statusNote: "已完成", steerMessages: [] });
    render(
      <CollabStatusBanner
        run={emptyRun}
        visible
        sessionView
        tasks={[]}
        onClose={vi.fn()}
        onJumpTask={vi.fn()}
        onCancel={vi.fn()}
        onResume={vi.fn()}
        onFinishNow={vi.fn()}
        onSteer={vi.fn(async () => ({ ok: true }))}
      />,
    );
    expect(screen.queryByTestId("collab-steer-thread")).toBeNull();
    expect(screen.queryByTestId("collab-steer-empty")).toBeNull();
    expect((screen.getByTestId("collab-steer-input") as HTMLTextAreaElement).placeholder).toBe("对协同总入口说…");
  });

  test("主协同总入口会话里「需要你拍板」消息以醒目气泡高亮呈现", () => {
    const r = mkRun({
      runId: "run_att",
      stage: "paused_budget",
      steerMessages: [
        { id: "h1", role: "hub", text: "✅ 子 Agent「A」完成了这一轮工作", createdAt: 1 },
        { id: "h2", role: "hub", text: "🔔 需要你拍板/确认：子 Agent 在等你回答提问", createdAt: 2 },
      ],
    });
    render(
      <CollabStatusBanner
        run={r}
        visible
        sessionView
        tasks={[]}
        onClose={vi.fn()}
        onJumpTask={vi.fn()}
        onCancel={vi.fn()}
        onResume={vi.fn()}
        onFinishNow={vi.fn()}
        onSteer={vi.fn(async () => ({ ok: true }))}
      />,
    );
    const hubs = screen.getAllByTestId("collab-steer-msg-hub");
    expect(hubs.length).toBe(2);
    expect(hubs[0].getAttribute("data-tone")).toBeNull();
    expect(hubs[1].getAttribute("data-tone")).toBe("attention");
  });

  test("协同总入口发送瞬间立即清空输入框（不等慢总控模型返回），且不清掉用户随后输入的新草稿", async () => {
    let resolveSlow: ((v: { ok: boolean }) => void) | null = null;
    const onSteer = vi.fn(
      () =>
        new Promise<{ ok: boolean }>((resolve) => {
          resolveSlow = resolve;
        }),
    );
    render(
      <CollabStatusBanner
        run={runA}
        visible
        sessionView
        tasks={[mkTask("w1")]}
        onClose={vi.fn()}
        onJumpTask={vi.fn()}
        onCancel={vi.fn()}
        onResume={vi.fn()}
        onFinishNow={vi.fn()}
        onSteer={onSteer}
      />,
    );
    const input = screen.getByTestId("collab-steer-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "封面改成白底" } });
    fireEvent.keyDown(input, { key: "Enter" });

    // 此刻 onSteer 的 Promise 仍 pending（总控还没裁决完），输入框必须已经立即清空
    expect(onSteer).toHaveBeenCalledWith("run_a", "封面改成白底");
    expect(input.value).toBe("");

    // 用户在等待总控时又打了下一句 → 旧请求成功后不得清掉新输入的草稿
    fireEvent.change(input, { target: { value: "顺便问下进度" } });
    await act(async () => {
      resolveSlow?.({ ok: true });
      await Promise.resolve();
    });
    expect(input.value).toBe("顺便问下进度");
  });

  test("协同总入口发送失败（ok=false）时退回原草稿并显示错误；有更新草稿时不覆盖", async () => {
    let call = 0;
    const onSteer = vi.fn(async () => {
      call += 1;
      await new Promise((r) => setTimeout(r, 5));
      return call === 1 ? { ok: false, error: "总控模型超时" } : { ok: false, error: "网络失败" };
    });
    render(
      <CollabStatusBanner
        run={runA}
        visible
        sessionView
        tasks={[mkTask("w1")]}
        onClose={vi.fn()}
        onJumpTask={vi.fn()}
        onCancel={vi.fn()}
        onResume={vi.fn()}
        onFinishNow={vi.fn()}
        onSteer={onSteer}
      />,
    );
    const input = screen.getByTestId("collab-steer-input") as HTMLTextAreaElement;

    // 第一次失败且用户没打新字 → 草稿退回 + 错误提示
    fireEvent.change(input, { target: { value: "帮我重发这条" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(input.value).toBe("");
    await waitFor(() => expect(input.value).toBe("帮我重发这条"));
    expect(screen.getByTestId("collab-steer-error").textContent).toContain("总控模型超时");

    // 第二次发送后用户在等待期间输入了新内容 → 失败提示照出但不覆盖用户新输入
    fireEvent.change(input, { target: { value: "第二次发送" } });
    fireEvent.keyDown(input, { key: "Enter" });
    fireEvent.change(input, { target: { value: "新草稿保护" } });
    await waitFor(() => expect(screen.getByTestId("collab-steer-error").textContent).toContain("网络失败"));
    expect(input.value).toBe("新草稿保护");
  });

  test("右侧显式协同前缀解析不抢桌面 /collab 新建协同指令；显式目标优先取当前打开的协同会话", () => {
    expect(parseUnifiedCollabExplicitPrefix("给协同说 先别做视频")).toBe("先别做视频");
    expect(parseUnifiedCollabExplicitPrefix("给总控：把图文先发了")).toBe("把图文先发了");
    expect(parseUnifiedCollabExplicitPrefix("/collab 重构登录模块")).toBeNull();
    expect(parseUnifiedCollabExplicitPrefix("帮我写个排序")).toBeNull();
    expect(parseUnifiedCollabExplicitPrefix("给协同项目加一个导出按钮")).toBeNull();
    const pool = [runB, runA];
    expect(pickCollabTargetForExplicitSteer(pool, null)?.runId).toBe("run_a");
    expect(pickCollabTargetForExplicitSteer(pool, "run_b")?.runId).toBe("run_b");
  });
});

describe("右侧统一输入框：问到协同内容转给协同总控，普通新需求继续走统一派发", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "unified_session_list_records") return [];
      if (cmd === "load_app_settings") return { dispatcher_auto_jump: false, send_shortcut: "mod_enter" };
      if (cmd === "models_get_state") return { policy: { tiers: { fast: "ds", standard: "ds", deep: "kimi" } } };
      if (cmd === "dispatcher_decide") {
        return {
          requestId: "req-normal-1",
          action: "create_new",
          taskId: null,
          projectId: "p1",
          confidence: 0.95,
          reason: "新需求",
          candidates: [],
          autoExecute: true,
          cleanPrompt: "新需求",
        };
      }
      return [];
    });
  });

  function RightInputHarness({ onSteer }: { onSteer: (text: string) => Promise<boolean> }) {
    const projects: Project[] = [{ id: "p1", name: "P1", path: "/tmp/p1", lastOpenedAt: 1 }];
    const tasks: Task[] = [];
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
      createTask: vi.fn(async () => "t-new"),
      forkTask: vi.fn(async () => null),
      notify: () => {},
    });
    return (
      <UnifiedSessionPanel
        dispatcher={dispatcher}
        tasks={tasks}
        projects={projects}
        onOpenTarget={vi.fn()}
        onCollabSteerSubmit={onSteer}
      />
    );
  }

  test("onCollabSteerSubmit 返回 true：内容转给协同并清空草稿，不调用 dispatcher_decide", async () => {
    const onSteer = vi.fn(async (_t: string) => true);
    render(<RightInputHarness onSteer={onSteer} />);
    const ta = screen.getByLabelText("统一会话需求输入") as HTMLTextAreaElement;
    fireEvent.change(ta, { target: { value: "小红书协同现在进度怎样" } });
    fireEvent.keyDown(ta, { key: "Enter" });

    await waitFor(() => expect(onSteer).toHaveBeenCalledWith("小红书协同现在进度怎样"));
    await waitFor(() => expect(ta.value).toBe(""));
    expect(invokeMock.mock.calls.some(([c]) => c === "dispatcher_decide")).toBe(false);
    expect(screen.queryByTestId("collab-status-banner")).toBeNull();
  });

  test("onCollabSteerSubmit 返回 false：照常走原统一会话派发（新建/续聊/新协同）", async () => {
    const onSteer = vi.fn(async (_t: string) => false);
    render(<RightInputHarness onSteer={onSteer} />);
    const ta = screen.getByLabelText("统一会话需求输入") as HTMLTextAreaElement;
    fireEvent.change(ta, { target: { value: "帮我写一个新的 QMT 导出脚本" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));

    await waitFor(() => expect(onSteer).toHaveBeenCalledTimes(1));
    await waitFor(() =>
      expect(invokeMock.mock.calls.some(([c]) => c === "dispatcher_decide")).toBe(true),
    );
  });
});
