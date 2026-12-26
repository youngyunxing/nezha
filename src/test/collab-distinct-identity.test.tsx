import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { CollabRunRecord, Project, Task, UnifiedSessionRecord } from "../types";
import { I18nProvider } from "../i18n";
import { useDispatcher } from "../hooks/useDispatcher";
import { collabShortTitle, matchCollabRunForUnifiedRecord } from "../utils/collabLogic";
import { UnifiedSessionPanel, type UnifiedSessionOpenTarget } from "../components/unified/UnifiedSessionPanel";
import { TaskList } from "../components/task-panel/TaskList";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

// 取自用户磁盘上真实两条协同记录（startedAt 与 record.createdAt 仅差 11ms / 12ms）
const VIDEO_OBJECTIVE =
  "我有个需求，就是我有个小市值策略在QMT运行 我想每天把收益情况截图做成视频 并对当天情况做个介绍 每天发视频和图文，平台首选小红书 微信 B站 小红书 图文 微信公众号图文 B站视频 先做小红书吧";
const ML_OBJECTIVE =
  "之前应该是做了机器学习，做了两个模型，而且还在巨量发了两篇文章。 你看一下这两个模型能否部署到线上，每天更新，以及持仓情况、收益情况等等。";

function mkRun(overrides: Partial<CollabRunRecord>): CollabRunRecord {
  return {
    runId: "run_x",
    projectId: "1790662975367",
    objective: "o",
    originalPrompt: "o",
    difficulty: 4,
    stage: "done",
    statusNote: "",
    limits: { maxSubtasks: 4, maxFixRounds: 10, maxDurationMinutes: 0, maxTotalTokens: 1_000_000, maxEstimatedCostUsd: 50 },
    parallelWorkers: true,
    verifyCommand: null,
    allowVerify: false,
    permissionMode: "full_access",
    modelId: null,
    plan: null,
    executorTaskId: "t1",
    workerTaskIds: ["t1", "t2", "t3"],
    fixRoundsCompleted: 0,
    reviews: [],
    startedAt: 1000,
    updatedAt: 1000,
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

const videoRun = mkRun({
  runId: "run_6b0c37f438nvfg",
  objective: VIDEO_OBJECTIVE,
  originalPrompt: VIDEO_OBJECTIVE,
  stage: "done",
  statusNote: "用户选择保留现场并结束编排；已有改动均保留",
  startedAt: 1798208081116,
  updatedAt: 1798208900000,
  executorTaskId: "1798208659832",
  workerTaskIds: ["1798208659832", "1798208661509", "1798208664101"],
});

const mlRun = mkRun({
  runId: "run_de3b80220ef0rm",
  objective: ML_OBJECTIVE,
  originalPrompt: ML_OBJECTIVE,
  stage: "executing",
  statusNote: "执行中（总时长不限）",
  startedAt: 1798214386594,
  updatedAt: 1798250000000,
  executorTaskId: "1798214497358",
  workerTaskIds: ["1798214497358", "1798214498654", "1798214499819"],
});

const videoRec: UnifiedSessionRecord = {
  id: "us_a26cdfe6cddb",
  requestId: "32c6e58f-b882-403c-bfbf-76982583e5ba",
  projectId: "1790662975367",
  taskTitle: "多模型协同",
  userText: VIDEO_OBJECTIVE,
  replyText: "已自动进入多模型协同（Planner → Executor → 交叉 Reviewer），进度见底部协同进度卡；点此条可打开目标项目。",
  status: "collab",
  source: "unified",
  createdAt: 1798208081127,
  updatedAt: 1798208081127,
  finishedAt: 1798208081127,
};

const mlRec: UnifiedSessionRecord = {
  id: "us_08ba4fc88306",
  requestId: "cb0c9dd4-022b-4472-9d1c-b99611ba1c76",
  projectId: "1790662975367",
  taskTitle: "多模型协同",
  userText: ML_OBJECTIVE,
  replyText: "已自动进入多模型协同（Planner → Executor → 交叉 Reviewer），进度见底部协同进度卡；点此条可打开目标项目。",
  status: "collab",
  source: "unified",
  createdAt: 1798214386606,
  updatedAt: 1798214386606,
  finishedAt: 1798214386606,
};

function mkMemberTasks(): Task[] {
  const names: Record<string, string> = {
    "1798208659832": "QMT 数据拉取与交互式桌面截图采集",
    "1798208661509": "图文卡片渲染、文案生成与配音视频合成",
    "1798208664101": "小红书图文网页发布适配器与登录态自测",
    "1798214497358": "实现两个模型的日频推理适配器与一致性校验",
    "1798214498654": "实现双模型独立模拟持仓与收益账本引擎",
    "1798214499819": "实现信号状态页的双模型持仓与收益视图",
  };
  return Object.entries(names).map(([id, name]) => ({
    id,
    projectId: "1790662975367",
    name,
    prompt: name,
    agent: "claude",
    permissionMode: "full_access",
    status: "done",
    createdAt: 1000,
    updatedAt: 1000,
  }));
}

const PROJECTS: Project[] = [{ id: "1790662975367", name: "JQuanStrategy", path: "/tmp/js", lastOpenedAt: 1 }];

function UsHarness({ onOpenTarget, collabRuns }: { onOpenTarget: (t: UnifiedSessionOpenTarget) => void; collabRuns: CollabRunRecord[] }) {
  const tasks = mkMemberTasks();
  const userNavEpochRef = useRef(0);
  const dispatcher = useDispatcher({
    tasks,
    projects: PROJECTS,
    activeProjectId: "1790662975367",
    userNavEpochRef,
    getCurrentView: () => ({ projectId: "1790662975367", selectedTaskId: null, isNewTask: false, localSession: null }),
    navigateToTask: () => {},
    restoreView: () => {},
    markTaskRead: () => {},
    resumeWithPrompt: vi.fn(async () => true),
    createTask: vi.fn(async () => null),
    forkTask: vi.fn(async () => null),
    notify: () => {},
  });
  return (
    <I18nProvider>
      <UnifiedSessionPanel
        dispatcher={dispatcher}
        tasks={tasks}
        projects={PROJECTS}
        onOpenTarget={onOpenTarget}
        collabRuns={collabRuns}
      />
    </I18nProvider>
  );
}

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "unified_session_list_records") return [mlRec, videoRec];
    if (cmd === "load_app_settings") return { dispatcher_auto_jump: false, send_shortcut: "mod_enter" };
    if (cmd === "models_get_state") return { policy: { tiers: { fast: "ds", standard: "ds", deep: "kimi" } } };
    return [];
  });
});

afterEach(() => cleanup());

describe("两个不同协同需求绝不被看成同一个「机器学习」", () => {
  test("短标题剥掉口语前缀后能一眼区分两条真实需求", () => {
    expect(collabShortTitle(VIDEO_OBJECTIVE, 18)).toBe("小市值策略在QMT运行");
    expect(collabShortTitle(ML_OBJECTIVE, 18)).toBe("机器学习");
    expect(collabShortTitle("", 18)).toBe("协同任务");
  });

  test("历史 auto_collab 记录（无 taskId/无 runId、标题全是「多模型协同」）按同项目时间精确绑回各自 run", () => {
    const boundVideo = matchCollabRunForUnifiedRecord(videoRec, [mlRun, videoRun]);
    const boundMl = matchCollabRunForUnifiedRecord(mlRec, [mlRun, videoRun]);
    expect(boundVideo?.runId).toBe("run_6b0c37f438nvfg");
    expect(boundMl?.runId).toBe("run_de3b80220ef0rm");
    expect(matchCollabRunForUnifiedRecord({ ...videoRec, createdAt: 1_800_000_000_000 }, [mlRun, videoRun])).toBeNull();
    expect(matchCollabRunForUnifiedRecord({ ...videoRec, status: "completed" }, [mlRun, videoRun])).toBeNull();
    // 显式 collabRunId 优先级最高
    expect(matchCollabRunForUnifiedRecord({ ...videoRec, collabRunId: mlRun.runId }, [mlRun, videoRun])?.runId).toBe(mlRun.runId);
  });

  test("左侧列表两条协同主项短标题不同且无单独分组行，点主项只展开对应子卡片", () => {
    render(
      <I18nProvider>
        <TaskList
          tasks={mkMemberTasks()}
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
          collabRuns={[mlRun, videoRun]}
          onOpenCollabHub={vi.fn()}
        />
      </I18nProvider>,
    );
    expect(screen.getByTestId("collab-hub-row-run_6b0c37f438nvfg").textContent).toContain("小市值策略在QMT运行");
    expect(screen.getByTestId("collab-hub-row-run_de3b80220ef0rm").textContent).toContain("机器学习");
    // 不再有单独的「组」行：默认子卡片全收拢；点哪条主项只展开哪条的子卡片
    expect(screen.queryByTestId("collab-group-toggle-run_6b0c37f438nvfg")).toBeNull();
    expect(screen.queryByTestId("collab-group-toggle-run_de3b80220ef0rm")).toBeNull();
    expect(screen.queryByText("QMT 数据拉取与交互式桌面截图采集")).toBeNull();
    expect(screen.queryByText("实现两个模型的日频推理适配器与一致性校验")).toBeNull();

    fireEvent.click(screen.getByTestId("collab-hub-row-run_6b0c37f438nvfg"));
    expect(screen.getByText("QMT 数据拉取与交互式桌面截图采集")).toBeTruthy();
    expect(screen.queryByText("实现两个模型的日频推理适配器与一致性校验")).toBeNull();
  });

  test("统一会话「会话记录」里两条旧「多模型协同」卡显示各自短标题与实时阶段，点击分别带回各自的 collabRunId", async () => {
    const onOpenTarget = vi.fn();
    render(<UsHarness onOpenTarget={onOpenTarget} collabRuns={[mlRun, videoRun]} />);

    const card1Key = "us-card-r-us_a26cdfe6cddb";
    const card2Key = "us-card-r-us_08ba4fc88306";
    await waitFor(() => expect(screen.getByTestId(card1Key)).toBeTruthy());

    const card1 = screen.getByTestId(card1Key);
    const card2 = screen.getByTestId(card2Key);
    expect(card1.textContent).toContain("小市值策略在QMT运行");
    expect(card1.textContent).toContain("协同已完成");
    expect(card1.textContent).toContain("这次协同当前状态：协同已完成");
    expect(card1.textContent).not.toContain("已自动进入多模型协同（Planner");
    expect(card1.textContent).not.toContain("· 多模型协同");

    expect(card2.textContent).toContain("机器学习");
    expect(card2.textContent).toContain("并行 Worker 执行中");
    expect(card2.textContent).toContain("这次协同当前状态：并行 Worker 执行中");
    expect(card2.textContent).not.toContain("· 多模型协同");

    fireEvent.click(card1);
    expect(onOpenTarget).toHaveBeenLastCalledWith(
      expect.objectContaining({ collabRunId: "run_6b0c37f438nvfg", projectId: "1790662975367" }),
    );
    fireEvent.click(card2);
    expect(onOpenTarget).toHaveBeenLastCalledWith(
      expect.objectContaining({ collabRunId: "run_de3b80220ef0rm", projectId: "1790662975367" }),
    );
  });
});
