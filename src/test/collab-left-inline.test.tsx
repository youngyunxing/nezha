import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useRef, useState } from "react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { CollabRunRecord, Project, Task } from "../types";
import { I18nProvider } from "../i18n";
import { useDispatcher } from "../hooks/useDispatcher";
import { parseUnifiedCollabExplicitPrefix, pickCollabTargetForExplicitSteer } from "../utils/collabLogic";
import { TaskList } from "../components/task-panel/TaskList";
import { CollabStatusBanner } from "../components/collab/CollabStatusBanner";
import { UnifiedSessionPanel } from "../components/unified/UnifiedSessionPanel";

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

describe("协同卡片移到左侧会话列表：左侧展开总入口指挥、就地回复就地显示", () => {
  test("内嵌卡片只挂在被展开的协同主项下方，紧凑模式只保留一套对话输入框，回复发回该 run 总控", () => {
    const onSteer = vi.fn(async () => ({ ok: true, replyText: "好" }));
    const onOpenCollabHub = vi.fn();
    const rightOpenSpy = vi.fn();
    window.addEventListener("nezha:open-unified-session", rightOpenSpy);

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
          expandedCollabHubRunId="run_a"
          onOpenCollabHub={onOpenCollabHub}
          renderCollabHubCard={(r) => (
            <CollabStatusBanner
              run={r}
              visible
              compact
              tasks={[mkTask("w1"), mkTask("w2")]}
              onClose={vi.fn()}
              onJumpTask={vi.fn()}
              onCancel={vi.fn()}
              onResume={vi.fn()}
              onFinishNow={vi.fn()}
              onSteer={onSteer}
            />
          )}
        />
      </I18nProvider>,
    );

    try {
      const wrapA = screen.getByTestId("collab-hub-card-run_a");
      expect(wrapA).toBeTruthy();
      expect(screen.queryByTestId("collab-hub-card-run_b")).toBeNull();
      expect(screen.getByTestId("collab-hub-row-run_a").getAttribute("aria-expanded")).toBe("true");
      expect(screen.getByTestId("collab-hub-row-run_a").getAttribute("data-active")).toBe("true");
      expect(screen.getByTestId("collab-hub-row-run_b").getAttribute("aria-expanded")).toBe("false");

      // 紧凑卡只保留状态/子 Agent 芯片/对话流/一套输入框，不显示冗长 token 预算行与第二个追加框
      const banner = wrapA.querySelector('[data-testid="collab-status-banner"]')!;
      expect(banner.getAttribute("data-compact")).toBe("true");
      expect(screen.queryByTestId("collab-budget-line")).toBeNull();
      expect(screen.queryByTestId("collab-followup-input")).toBeNull();
      expect(wrapA.querySelectorAll("textarea").length).toBe(1);
      expect(screen.getByTestId("collab-steer-thread").textContent).toContain("已优先安排图文子 Agent");

      // 在左侧卡片输入并发送：只调该 run 的 onSteer，不派发任何打开右侧聊天框的事件
      const input = screen.getByTestId("collab-steer-input") as HTMLTextAreaElement;
      fireEvent.change(input, { target: { value: "图文先发小红书" } });
      fireEvent.keyDown(input, { key: "Enter" });
      return waitFor(() => expect(onSteer).toHaveBeenCalledWith("run_a", "图文先发小红书")).then(() => {
        expect(rightOpenSpy).not.toHaveBeenCalled();
        // 点另一条协同主项回调 onOpenCollabHub（App 据此切换左侧展开哪张卡）
        fireEvent.click(screen.getByTestId("collab-hub-row-run_b"));
        expect(onOpenCollabHub).toHaveBeenCalledWith("run_b");
      });
    } finally {
      window.removeEventListener("nezha:open-unified-session", rightOpenSpy);
    }
  });

  test("左侧内嵌手风琴交互：点主项展开并聚焦输入，再点收起；切到另一条主项自动切换内嵌卡", () => {
    function AccordionHarness() {
      const [expanded, setExpanded] = useState<string | null>("run_a");
      const [nonce, setNonce] = useState(0);
      return (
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
            expandedCollabHubRunId={expanded}
            onOpenCollabHub={(rid) => {
              setExpanded((cur) => (cur === rid ? null : rid));
              if (expanded !== rid) setNonce((n) => n + 1);
            }}
            renderCollabHubCard={(r) => (
              <CollabStatusBanner
                run={r}
                visible
                compact
                tasks={[mkTask("w1"), mkTask("w2")]}
                onClose={() => setExpanded(null)}
                onJumpTask={vi.fn()}
                onCancel={vi.fn()}
                onResume={vi.fn()}
                onFinishNow={vi.fn()}
                onSteer={vi.fn(async () => ({ ok: true }))}
                focusNonce={nonce}
              />
            )}
          />
        </I18nProvider>
      );
    }
    render(<AccordionHarness />);
    expect(screen.getByTestId("collab-hub-card-run_a")).toBeTruthy();
    // 初始默认展开的卡片不强行抢全局焦点（focusNonce=0 只展示卡片，不抢终端焦点）
    expect(document.activeElement).not.toBe(screen.getByTestId("collab-steer-input"));

    // 点另一条主项 run_b → run_a 收起、run_b 内嵌卡出现且聚焦其输入框
    fireEvent.click(screen.getByTestId("collab-hub-row-run_b"));
    expect(screen.queryByTestId("collab-hub-card-run_a")).toBeNull();
    expect(screen.getByTestId("collab-hub-card-run_b")).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByTestId("collab-steer-input"));

    // 再点同一条主项 run_b → 收起
    fireEvent.click(screen.getByTestId("collab-hub-row-run_b"));
    expect(screen.queryByTestId("collab-hub-card-run_b")).toBeNull();
  });

  test("右侧显式协同前缀解析不抢桌面 /collab 新建协同指令；显式目标优先取当前展开的协同", () => {
    expect(parseUnifiedCollabExplicitPrefix("给协同说 先别做视频")).toBe("先别做视频");
    expect(parseUnifiedCollabExplicitPrefix("给总控：把图文先发了")).toBe("把图文先发了");
    expect(parseUnifiedCollabExplicitPrefix("/collab 重构登录模块")).toBeNull();
    expect(parseUnifiedCollabExplicitPrefix("帮我写个排序")).toBeNull();
    expect(parseUnifiedCollabExplicitPrefix("给协同项目加一个导出按钮")).toBeNull();
    // run_b 是 done，run_a 是 executing：不显式指定时默认优先活跃 run_a；当前展开 run_b 时优先 run_b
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
    // 右侧没有额外渲染协同卡片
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
