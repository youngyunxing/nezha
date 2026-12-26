import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { CollabRunRecord, Task } from "../types";
import { TaskList } from "../components/task-panel/TaskList";
import { CollabStatusBanner } from "../components/collab/CollabStatusBanner";
import { I18nProvider } from "../i18n";

function mkTask(id: string, name: string, status: Task["status"] = "running", collabRunId?: string): Task {
  return {
    id,
    projectId: "p1",
    name,
    prompt: name,
    agent: "claude",
    permissionMode: "full_access",
    status,
    createdAt: 1000,
    updatedAt: 2000,
    ...(collabRunId ? { collabRunId, collabRole: "worker" as const } : {}),
  };
}

function mkRun(overrides: Partial<CollabRunRecord> = {}): CollabRunRecord {
  return {
    runId: "run_1",
    projectId: "p1",
    objective: "小红书收益视频与图文自动化",
    originalPrompt: "小红书收益视频与图文自动化",
    difficulty: 4,
    stage: "executing",
    statusNote: "并行执行中",
    limits: { maxSubtasks: 4, maxFixRounds: 1, maxDurationMinutes: 0, maxTotalTokens: 100000, maxEstimatedCostUsd: 5 },
    parallelWorkers: true,
    verifyCommand: null,
    allowVerify: false,
    permissionMode: "full_access",
    modelId: null,
    plan: null,
    executorTaskId: "w1",
    workerTaskIds: ["w1", "w2", "w3"],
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
    ...overrides,
  };
}

afterEach(() => cleanup());

describe("左侧列表：协同主项即手风琴开关（无单独分组行，子卡片默认收拢）", () => {
  test("子卡片默认收拢且无额外分组行；点协同主项一次展开并回调总入口、再点一次收拢；搜索仍可穿透", () => {
    const tasks = [
      mkTask("normal1", "日常策略讨论", "idle"),
      mkTask("w1", "QMT截图采集", "running", "run_1"),
      mkTask("w2", "图文卡片渲染", "running"),
      mkTask("w3", "网页发布适配", "running"),
    ];
    const onOpenCollabHub = vi.fn();
    const onSelectTask = vi.fn();

    const view = (query: string, activeRunId: string | null = null) => (
      <I18nProvider>
        <TaskList
          tasks={tasks}
          taskDisplayWindow="all"
          query={query}
          activeCollabSessionRunId={activeRunId}
          selectedId={null}
          isNewTask={false}
          localSessions={[]}
          selectedLocalSessionId={null}
          onSelectLocalSession={vi.fn()}
          onResumeLocalSession={vi.fn()}
          onSelectTask={onSelectTask}
          onDeleteTask={vi.fn()}
          onRestoreTask={vi.fn()}
          onResumeTask={vi.fn()}
          onToggleTaskStar={vi.fn()}
          onRenameTask={vi.fn()}
          onReorderTasks={vi.fn()}
          renamingTaskId={null}
          onRenamingTaskIdChange={vi.fn()}
          onTaskDisplayWindowChange={vi.fn()}
          collabRuns={[mkRun()]}
          onOpenCollabHub={onOpenCollabHub}
        />
      </I18nProvider>
    );
    const { container, rerender } = render(view(""));
    const text = () => container.textContent ?? "";

    // 协同主项存在，但没有单独的「子任务分组行」；子卡片默认收拢不显示，普通会话照常显示
    const hubBtn = () => screen.getByTestId("collab-hub-row-run_1");
    expect(hubBtn().getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("collab-group-toggle-run_1")).toBeNull();
    expect(text()).not.toContain("QMT截图采集");
    expect(text()).not.toContain("图文卡片渲染");
    expect(text()).not.toContain("网页发布适配");
    expect(text()).toContain("日常策略讨论");

    // 点协同主项一次（原本不是当前协同）→ 子卡片展开 + 主区切到该协同会话（activeCollabSessionRunId 随之变为 run_1）
    fireEvent.click(hubBtn());
    rerender(view("", "run_1"));
    expect(hubBtn().getAttribute("aria-expanded")).toBe("true");
    expect(onOpenCollabHub).toHaveBeenCalledWith("run_1");
    expect(onSelectTask).not.toHaveBeenCalled();
    expect(text()).toContain("QMT截图采集");
    expect(text()).toContain("图文卡片渲染");
    expect(text()).toContain("网页发布适配");

    // 再点同一个当前协同主项 → 按现有逻辑收拢折叠
    fireEvent.click(hubBtn());
    expect(hubBtn().getAttribute("aria-expanded")).toBe("false");
    expect(text()).not.toContain("QMT截图采集");
    expect(text()).not.toContain("网页发布适配");

    // 搜索时即使子卡片收拢也能搜到协同子任务
    rerender(view("发布适配", "run_1"));
    expect(text()).toContain("网页发布适配");
  });
});

describe("协同总入口对话卡（onSteer）", () => {
  test("并行多 Worker 且正在自动推进时也显示总入口输入框，支持 IME 保护与对话流展示", async () => {
    const onSteer = vi.fn(async () => ({ ok: true, replyText: "收到" }));
    const run = mkRun({
      steerMessages: [
        { id: "m1", role: "user", text: "发布那块先停停", createdAt: 100 },
        { id: "m2", role: "hub", text: "✅ 已下发：发布适配（完成最小收尾后停下待命）", createdAt: 200 },
      ],
    });
    render(
      <CollabStatusBanner
        run={run}
        visible
        tasks={[mkTask("w1", "截图", "running"), mkTask("w2", "发布", "running")]}
        onClose={() => {}}
        onJumpTask={() => {}}
        onCancel={() => {}}
        onResume={() => {}}
        onFinishNow={() => {}}
        onSteer={onSteer}
      />,
    );

    // 对话流展示历史消息
    const thread = screen.getByTestId("collab-steer-thread");
    expect(thread.textContent).toContain("发布那块先停停");
    expect(thread.textContent).toContain("协同总控");
    expect(thread.textContent).toContain("已下发");

    const input = screen.getByTestId("collab-steer-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "让图文先打磨封面" } });

    // 中文输入法组合态 Enter 与 Shift+Enter 均不发送
    fireEvent.keyDown(input, { key: "Enter", keyCode: 229, isComposing: true });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: true });
    expect(onSteer).not.toHaveBeenCalled();

    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(onSteer).toHaveBeenCalledTimes(1));
    expect(onSteer).toHaveBeenCalledWith("run_1", "让图文先打磨封面");
    await waitFor(() => expect(input.value).toBe(""));

    // 聚焦事件让左侧「协同主项」点击后聚焦到总入口输入框
    act(() => {
      window.dispatchEvent(new CustomEvent("nezha:focus-collab-hub", { detail: { runId: "run_1" } }));
    });
    expect(document.activeElement).toBe(input);
  });

  test("onSteer 返回失败时保留草稿并显示错误原因", async () => {
    const onSteer = vi.fn(async () => ({ ok: false, error: "总控分析超时" }));
    render(
      <CollabStatusBanner
        run={mkRun({ stage: "done", workerTaskIds: [], executorTaskId: null })}
        visible
        tasks={[]}
        onClose={() => {}}
        onJumpTask={() => {}}
        onCancel={() => {}}
        onResume={() => {}}
        onFinishNow={() => {}}
        onSteer={onSteer}
      />,
    );
    expect(screen.getByTestId("collab-steer-empty")).toBeTruthy();
    fireEvent.change(screen.getByTestId("collab-steer-input"), { target: { value: "接着做第二步" } });
    fireEvent.click(screen.getByTestId("collab-steer-send"));
    await waitFor(() => expect(screen.getByTestId("collab-steer-error").textContent).toContain("总控分析超时"));
    expect((screen.getByTestId("collab-steer-input") as HTMLTextAreaElement).value).toBe("接着做第二步");
  });
});
