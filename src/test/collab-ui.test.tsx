import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { Project, Task } from "../types";
import { CollabConfirmDialog } from "../components/collab/CollabConfirmDialog";
import { CollabStatusBanner } from "../components/collab/CollabStatusBanner";
import { DispatcherDialog } from "../components/dispatcher/DispatcherDialog";
import type { useDispatcher } from "../hooks/useDispatcher";
import type { CollabRunRecord } from "../types";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

const projects: Project[] = [
  { id: "p1", name: "Nezha", path: "/tmp/nezha", lastOpenedAt: 1 },
  { id: "p2", name: "量化", path: "/tmp/quant", lastOpenedAt: 2 },
];

function makeRun(overrides: Partial<CollabRunRecord> = {}): CollabRunRecord {
  return {
    runId: "run_ui_1",
    projectId: "p1",
    objective: "重构并发与迁移逻辑",
    originalPrompt: "重构并发与迁移逻辑 --workflow",
    difficulty: 4,
    stage: "executing",
    statusNote: "Executor 执行中",
    limits: { maxSubtasks: 4, maxFixRounds: 1, maxDurationMinutes: 30, maxTotalTokens: 1_000_000, maxEstimatedCostUsd: 5 },
    parallelWorkers: false,
    verifyCommand: null,
    allowVerify: false,
    permissionMode: "full_access",
    modelId: "kimi-deep",
    plan: {
      goal: "重构完成",
      acceptanceCriteria: ["测试通过"],
      steps: [{ title: "拆分模块", detail: "", filesHint: "src/" }],
      suggestedSubtasks: [],
      risks: [],
    },
    executorTaskId: "t_exec",
    workerTaskIds: [],
    fixRoundsCompleted: 0,
    reviews: [],
    startedAt: 1,
    updatedAt: 2,
    stageStartedAt: 1,
    executorStartedAt: 1,
    budgetWindowStartedAt: 1,
    budgetPauseReason: null,
    pausedFromStage: null,
    error: null,
    usedTotalTokens: 50_000,
    ...overrides,
  };
}

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "load_app_settings") return { send_shortcut: "enter" };
    if (cmd === "collab_get_config") {
      return {
        maxSubtasks: 4,
        maxDepth: 1,
        defaultMaxFixRounds: 1,
        defaultMaxDurationMinutes: 30,
        defaultMaxTotalTokens: 1_500_000,
        defaultMaxEstimatedCostUsd: 5,
      };
    }
    if (cmd === "models_evaluate_difficulty") {
      const d = (args as { difficulty: number | null }).difficulty;
      const difficulty = d ?? 5;
      return {
        difficulty,
        tier: difficulty >= 4 ? "deep" : "fast",
        modelId: difficulty >= 4 ? "kimi-k3" : "deepseek-flash",
        reason: difficulty >= 4 ? "复杂度高走高级" : "简单任务走快速",
      };
    }
    return null;
  });
});

afterEach(() => cleanup());

describe("CollabConfirmDialog 预算确认卡", () => {
  test("剥离控制标记、按 @项目名 预选中项目、提交生成正确 StartConfig", async () => {
    const onStart = vi.fn();
    const onClose = vi.fn();
    render(
      <CollabConfirmDialog
        open
        prefillPrompt="/collab @量化 批量迁移数据库 --workflow"
        activeProjectId="p1"
        projects={projects}
        runs={[]}
        onClose={onClose}
        onStart={onStart}
        onShowRun={() => {}}
      />,
    );
    const ta = screen.getByLabelText("协同需求原文") as HTMLTextAreaElement;
    expect(ta.value).toBe("@量化 批量迁移数据库");

    await waitFor(() => {
      const active = screen.getByRole("button", { name: "量化" });
      expect(active.getAttribute("aria-pressed")).toBe("true");
    });
    // 等模型评估完成（默认难度 5 → modelId kimi-k3）
    await waitFor(() => {
      expect(screen.getByTestId("collab-model-choice").textContent).toContain("预估难度 5/5");
    });
    // 难度 5 可开启并行 worktree 开关
    const parSwitch = screen.getByRole("switch", { name: "并行 worktree 子任务" });
    fireEvent.click(parSwitch);
    expect(parSwitch.getAttribute("aria-checked")).toBe("true");

    fireEvent.click(screen.getByTestId("collab-confirm-start"));
    expect(onStart).toHaveBeenCalledTimes(1);
    const cfg = onStart.mock.calls[0][0] as {
      projectId: string;
      objective: string;
      parallelWorkers: boolean;
      modelId: string | null;
    };
    expect(cfg.projectId).toBe("p2");
    expect(cfg.objective).toBe("@量化 批量迁移数据库");
    expect(cfg.objective).not.toContain("--workflow");
    expect(cfg.modelId).toBe("kimi-k3");
    expect(cfg.parallelWorkers).toBe(true);
  });

  test("历史协同记录可点击查看进度并关闭弹窗", async () => {
    const onShow = vi.fn();
    const onClose = vi.fn();
    render(
      <CollabConfirmDialog
        open
        prefillPrompt="测试"
        activeProjectId="p1"
        projects={projects}
        runs={[makeRun()]}
        onClose={onClose}
        onStart={() => {}}
        onShowRun={onShow}
      />,
    );
    fireEvent.click(screen.getByText(/进行中 \/ 历史协同记录/));
    const list = await screen.findByTestId("collab-history-list");
    fireEvent.click(within(list).getByRole("button", { name: "查看" }));
    expect(onShow).toHaveBeenCalledWith("run_ui_1");
    expect(onClose).toHaveBeenCalled();
  });
});

describe("CollabStatusBanner 协同状态卡", () => {
  const task: Task = {
    id: "t_exec",
    projectId: "p1",
    name: "重构鉴权",
    prompt: "p",
    agent: "claude",
    permissionMode: "full_access",
    status: "running",
    createdAt: 1,
  };

  test("展示关联任务跳转、Reviewer findings、同模型提示与暂停操作", () => {
    const onJump = vi.fn();
    const onResume = vi.fn();
    const run = makeRun({
      stage: "paused_budget",
      pausedFromStage: "planning",
      plan: null,
      budgetPauseReason: "Token 预算已耗尽，已暂停协同",
      reviews: [
        {
          verdict: "pass",
          effectivePass: false,
          summary: "有遗留",
          findings: [{ severity: "high", issue: "并发竞态未加锁", file: "src/lock.rs" }],
          checkedCriteria: [],
          modelLabel: "Rev",
          crossModelApplied: false,
          round: 1,
          durationMs: 100,
        },
      ],
    });

    render(
      <CollabStatusBanner
        run={run}
        visible
        tasks={[task]}
        onClose={() => {}}
        onJumpTask={onJump}
        onCancel={() => {}}
        onResume={onResume}
        onFinishNow={() => {}}
      />,
    );
    const linked = screen.getByTestId("collab-linked-tasks");
    fireEvent.click(within(linked).getByRole("button"));
    expect(onJump).toHaveBeenCalledWith("p1", "t_exec");

    expect(screen.queryByTestId("collab-review-detail")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /展开 最近审查/ }));
    expect(screen.getByTestId("collab-review-detail").textContent).toContain("并发竞态未加锁");
    expect(screen.getByTestId("collab-review-detail").textContent).toContain("与 Executor 同模型");

    // 预算已不限：自动预算暂停不再显示「追加预算并继续」按钮，不强迫用户点击
    expect(screen.queryByRole("button", { name: "追加预算并继续" })).toBeNull();
    expect(screen.getByTestId("collab-budget-line").textContent).toContain("预算不限");

    fireEvent.click(screen.getByRole("button", { name: "跳过 Planner 直接执行" }));
    expect(onResume).toHaveBeenCalledWith("run_ui_1", { skipPlanner: true });
  });

  test("非预算暂停（Planner 超时）标明非预算并给出重试 Planner 与跳过按钮", () => {
    const onResume = vi.fn();
    const run = makeRun({
      stage: "paused_budget",
      pausedFromStage: "planning",
      plan: null,
      budgetPauseReason: "Planner 调用失败/超时：辅助模型调用超时（120 秒）",
    });
    render(
      <CollabStatusBanner
        run={run}
        visible
        tasks={[task]}
        onClose={() => {}}
        onJumpTask={() => {}}
        onCancel={() => {}}
        onResume={onResume}
        onFinishNow={() => {}}
      />,
    );
    // Planner 超时改由后台自动重试：非手动暂停不再显示「重试 Planner」按钮，预算行明确预算不限
    expect(screen.getByTestId("collab-non-budget-tag").textContent).toContain("非预算暂停");
    expect(screen.getByTestId("collab-budget-line").textContent).toContain("预算不限");
    expect(screen.queryByRole("button", { name: "重试 Planner 规划" })).toBeNull();
    expect(screen.getByRole("button", { name: "跳过 Planner 直接执行" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "跳过 Planner 直接执行" }));
    expect(onResume).toHaveBeenCalledWith("run_ui_1", { skipPlanner: true });
  });

  test("完成后展示追加要求输入框：IME 组合态 Enter 不发，正常 Enter 调用回调并处理结果", async () => {
    const onSubmitFollowUp = vi.fn(async (_id: string, _text: string) => ({ ok: true }));
    const run = makeRun({ stage: "done" });
    const idleTask: Task = { ...task, status: "idle" };
    render(
      <CollabStatusBanner
        run={run}
        visible
        tasks={[idleTask]}
        onClose={() => {}}
        onJumpTask={() => {}}
        onCancel={() => {}}
        onResume={() => {}}
        onFinishNow={() => {}}
        onSubmitFollowUp={onSubmitFollowUp}
      />,
    );
    const input = screen.getByTestId("collab-followup-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "把视频做成 30 秒口播版" } });
    fireEvent.keyDown(input, { key: "Enter", keyCode: 229, isComposing: true });
    expect(onSubmitFollowUp).not.toHaveBeenCalled();

    fireEvent.keyDown(input, { key: "Enter", shiftKey: true });
    expect(onSubmitFollowUp).not.toHaveBeenCalled();

    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(onSubmitFollowUp).toHaveBeenCalledTimes(1));
    expect(onSubmitFollowUp).toHaveBeenCalledWith("run_ui_1", "把视频做成 30 秒口播版");
    await waitFor(() => expect(input.value).toBe(""));
  });

  test("追加要求返回失败时在卡片内展示错误原因", async () => {
    const onSubmitFollowUp = vi.fn(async () => ({ ok: false, error: "执行器正在弹权限菜单" }));
    render(
      <CollabStatusBanner
        run={makeRun({ stage: "paused_budget" })}
        visible
        tasks={[task]}
        onClose={() => {}}
        onJumpTask={() => {}}
        onCancel={() => {}}
        onResume={() => {}}
        onFinishNow={() => {}}
        onSubmitFollowUp={onSubmitFollowUp}
      />,
    );
    fireEvent.change(screen.getByTestId("collab-followup-input"), { target: { value: "继续" } });
    fireEvent.click(screen.getByTestId("collab-followup-send"));
    await waitFor(() => expect(screen.getByTestId("collab-followup-error").textContent).toContain("执行器正在弹权限菜单"));
  });

  test("active 阶段默认收起「手动接管」三按钮（防打扰），展开后可用；手动暂停标签区分", () => {
    const onPause = vi.fn();
    const { rerender } = render(
      <CollabStatusBanner
        run={makeRun({ stage: "executing", reviews: [] })}
        visible
        tasks={[task]}
        onClose={() => {}}
        onJumpTask={() => {}}
        onCancel={() => {}}
        onResume={() => {}}
        onFinishNow={() => {}}
        onPauseForUser={onPause}
      />,
    );
    // 默认智能自治：平时不展示暂停接管/结束/取消，避免用户以为需要参与
    expect(screen.queryByTestId("collab-pause-user-btn")).toBeNull();
    expect(screen.queryByRole("button", { name: "保留现场结束编排" })).toBeNull();
    expect(screen.queryByRole("button", { name: "取消协同" })).toBeNull();
    fireEvent.click(screen.getByTestId("collab-manual-toggle"));
    fireEvent.click(screen.getByTestId("collab-pause-user-btn"));
    expect(onPause).toHaveBeenCalledWith("run_ui_1");

    rerender(
      <CollabStatusBanner
        run={makeRun({ stage: "paused_budget", pausedFromStage: "executing", budgetPauseReason: "用户手动暂停编排接管（只停了自动流程）" })}
        visible
        tasks={[task]}
        onClose={() => {}}
        onJumpTask={() => {}}
        onCancel={() => {}}
        onResume={() => {}}
        onFinishNow={() => {}}
        onPauseForUser={onPause}
      />,
    );
    expect(screen.getByTestId("collab-non-budget-tag").textContent).toContain("手动暂停接管");
    expect(screen.getByTestId("collab-budget-line").textContent).toContain("手动暂停编排");
    expect(screen.getByTestId("collab-budget-line").textContent).toContain("未终止");
  });

  test("内嵌卡片默认折叠 Reviewer 详情且不含 position:fixed 浮层行为", () => {
    render(
      <CollabStatusBanner
        run={makeRun({
          stage: "done",
          reviews: [{ verdict: "pass", effectivePass: true, summary: "ok", findings: [], checkedCriteria: [], modelLabel: "R", crossModelApplied: true, round: 1, durationMs: 10 }],
        })}
        visible
        tasks={[{ ...task, status: "idle" }]}
        onClose={() => {}}
        onJumpTask={() => {}}
        onCancel={() => {}}
        onResume={() => {}}
        onFinishNow={() => {}}
      />,
    );
    expect(screen.queryByTestId("collab-review-detail")).toBeNull();
  });

  test("active 阶段展开手动接管后取消按钮调用 onCancel，收起按钮调用 onClose 不取消", () => {
    const onCancel = vi.fn();
    const onClose = vi.fn();
    render(
      <CollabStatusBanner
        run={makeRun({ stage: "executing" })}
        visible
        tasks={[task]}
        onClose={onClose}
        onJumpTask={() => {}}
        onCancel={onCancel}
        onResume={() => {}}
        onFinishNow={() => {}}
      />,
    );
    fireEvent.click(screen.getByTestId("collab-manual-toggle"));
    fireEvent.click(screen.getByRole("button", { name: "取消协同" }));
    expect(onCancel).toHaveBeenCalledWith("run_ui_1");
    fireEvent.click(screen.getByRole("button", { name: "收起协同卡片（不取消任务）" }));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onCancel).toHaveBeenCalledTimes(1);
  });
});

describe("DispatcherDialog 协同入口与 --workflow 拦截", () => {
  function fakeDispatcher(draft: string, submitSpy: ReturnType<typeof vi.fn>): ReturnType<typeof useDispatcher> {
    return {
      open: true,
      setOpen: vi.fn(),
      draft,
      setDraft: vi.fn(),
      autoJump: true,
      toggleAutoJump: vi.fn(),
      recent: [],
      submit: submitSpy,
      confirm: vi.fn(),
      feedback: vi.fn(),
      cancelQueued: vi.fn(),
      jumpToTaskOnly: vi.fn(),
      clearBanner: vi.fn(),
      snapshot: {
        phase: "idle",
        decision: null,
        banner: null,
        lastMessage: "",
        lastTone: "info",
        queue: [],
        queueNote: "",
      },
    } as unknown as ReturnType<typeof useDispatcher>;
  }

  test("点击「多模型协同」chip 或输入 --workflow 发送时改走 onOpenCollab 而不走普通 submit", () => {
    const submitSpy = vi.fn();
    const onOpenCollab = vi.fn();
    const { rerender } = render(
      <DispatcherDialog
        dispatcher={fakeDispatcher("普通需求", submitSpy)}
        tasks={[]}
        projects={projects}
        onOpenCollab={onOpenCollab}
      />,
    );
    fireEvent.click(screen.getByTestId("open-collab-chip"));
    expect(onOpenCollab).toHaveBeenCalledWith("普通需求");
    expect(submitSpy).not.toHaveBeenCalled();

    rerender(
      <DispatcherDialog
        dispatcher={fakeDispatcher("复杂迁移 --workflow", submitSpy)}
        tasks={[]}
        projects={projects}
        onOpenCollab={onOpenCollab}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "发送" }));
    expect(onOpenCollab).toHaveBeenLastCalledWith("复杂迁移 --workflow");
    expect(submitSpy).not.toHaveBeenCalled();
  });

  test("未传 onOpenCollab 时普通发送仍走原 submit（向后兼容）", () => {
    const submitSpy = vi.fn();
    render(<DispatcherDialog dispatcher={fakeDispatcher("普通需求", submitSpy)} tasks={[]} projects={projects} />);
    expect(screen.queryByTestId("open-collab-chip")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "发送" }));
    expect(submitSpy).toHaveBeenCalledTimes(1);
  });
});
