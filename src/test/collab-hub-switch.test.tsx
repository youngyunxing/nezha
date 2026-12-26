import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { CollabRunRecord, Task } from "../types";
import {
  listCollabRunsForProject,
  pickCollabRunForProject,
  resolveCollabRunForProject,
} from "../utils/collabLogic";
import { CollabStatusBanner } from "../components/collab/CollabStatusBanner";
import { I18nProvider } from "../i18n";

function mkRun(overrides: Partial<CollabRunRecord>): CollabRunRecord {
  return {
    runId: "run_default",
    projectId: "p1",
    objective: "默认协同目标",
    originalPrompt: "默认协同目标",
    difficulty: 4,
    stage: "executing",
    statusNote: "",
    limits: { maxSubtasks: 4, maxFixRounds: 10, maxDurationMinutes: 0, maxTotalTokens: 1_000_000, maxEstimatedCostUsd: 50 },
    parallelWorkers: false,
    verifyCommand: null,
    allowVerify: false,
    permissionMode: "full_access",
    modelId: null,
    plan: null,
    executorTaskId: "t1",
    workerTaskIds: ["t1"],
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

function mkTask(id: string): Task {
  return {
    id,
    projectId: "p1",
    name: `任务${id}`,
    prompt: `任务${id}`,
    agent: "claude",
    permissionMode: "full_access",
    status: "done",
    createdAt: 1000,
    updatedAt: 1000,
  };
}

const mlRun = mkRun({
  runId: "run_ml",
  stage: "paused_budget",
  objective: "机器学习双模型部署到线上",
  updatedAt: 2_000,
  pausedFromStage: "fixing",
  executorTaskId: "t_ml",
  workerTaskIds: ["t_ml"],
  budgetPauseReason: "恢复 Executor 修复轮未成功（窗口可能后台隐藏或终端未就绪），请打开窗口后点「继续」重试",
});

const videoRun = mkRun({
  runId: "run_video",
  stage: "done",
  objective: "小市值策略 QMT 收益截图做成视频并介绍",
  updatedAt: 1_000,
  executorTaskId: "t_video",
  workerTaskIds: ["t_video"],
});

afterEach(() => cleanup());

describe("协同总入口切换解析（真实双 run 场景）", () => {
  test("未显式选择时默认挑活跃/暂停的 run；显式点 done 协同后优先返回该 done run", () => {
    const runs = [videoRun, mlRun];
    // 旧行为根因：pickCollabRunForProject 永远优先返回 paused_budget 的 run_ml
    expect(pickCollabRunForProject(runs, "p1")?.runId).toBe("run_ml");
    // 修复后：点 run_video 主项，展示的就是 run_video
    expect(resolveCollabRunForProject(runs, "p1", "run_video")?.runId).toBe("run_video");
    expect(resolveCollabRunForProject(runs, "p1", "run_ml")?.runId).toBe("run_ml");
    // 未选择 / 选择不存在 / 选择已取消时安全回退默认
    expect(resolveCollabRunForProject(runs, "p1", undefined)?.runId).toBe("run_ml");
    expect(resolveCollabRunForProject(runs, "p1", "missing")?.runId).toBe("run_ml");
    const cancelled = mkRun({ runId: "run_c", stage: "cancelled", updatedAt: 9_999 });
    expect(resolveCollabRunForProject([...runs, cancelled], "p1", "run_c")?.runId).toBe("run_ml");
    expect(listCollabRunsForProject([...runs, cancelled], "p1").map((r) => r.runId)).toEqual(["run_ml", "run_video"]);
    expect(pickCollabRunForProject([cancelled], "p1")).toBeNull();
  });

  test("完整交互：点左侧 done 协同主项切换右侧卡片并聚焦输入框，高亮跟随切换，下拉可切回，收起右栏高亮消失", () => {
    const onResume = vi.fn();
    function Harness() {
      const [preferredRunId, setPreferredRunId] = useState<string | null>(null);
      const [focusNonce, setFocusNonce] = useState(0);
      const [panel, setPanel] = useState<"unified" | "files">("unified");
      const resolved = resolveCollabRunForProject([mlRun, videoRun], "p1", preferredRunId);
      const options = listCollabRunsForProject([mlRun, videoRun], "p1");
      const activeForLeft = panel === "unified" ? resolved?.runId ?? null : null;
      const openHub = (runId: string) => {
        setPreferredRunId(runId);
        setFocusNonce((n) => n + 1);
        setPanel("unified");
      };
      return (
        <div>
          <button type="button" data-testid={`left-row-run_ml`} data-active={activeForLeft === "run_ml" ? "true" : "false"} onClick={() => openHub("run_ml")}>
            ML 协同主项
          </button>
          <button
            type="button"
            data-testid="left-row-run_video"
            data-active={activeForLeft === "run_video" ? "true" : "false"}
            onClick={() => openHub("run_video")}
          >
            视频协同主项
          </button>
          <button type="button" data-testid="panel-toggle-files" onClick={() => setPanel("files")}>
            切到文件面板
          </button>
          <button type="button" data-testid="panel-open-unified" onClick={() => setPanel("unified")}>
            打开统一会话面板
          </button>
          {panel === "unified" && resolved && (
            <CollabStatusBanner
              run={resolved}
              visible
              tasks={[mkTask("t_ml"), mkTask("t_video")]}
              onClose={() => {}}
              onJumpTask={() => {}}
              onCancel={() => {}}
              onResume={onResume}
              onFinishNow={() => {}}
              onSteer={vi.fn(async () => ({ ok: true }))}
              runOptions={options}
              onSelectRun={openHub}
              focusNonce={focusNonce}
            />
          )}
        </div>
      );
    }

    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    );

    // 初始默认显示 ML（paused_budget），虽然提示文字叫点继续，现在一定有可用的「立即继续」按钮
    expect(screen.getByTestId("collab-status-banner").getAttribute("data-stage")).toBe("paused_budget");
    expect(screen.getByTestId("left-row-run_ml").getAttribute("data-active")).toBe("true");
    expect(screen.getByTestId("left-row-run_video").getAttribute("data-active")).toBe("false");
    const legacyResumeBtn = screen.getByTestId("collab-resume-btn");
    expect(legacyResumeBtn.textContent).toContain("立即继续");
    fireEvent.click(legacyResumeBtn);
    expect(onResume).toHaveBeenCalledWith("run_ml");

    // 点击左侧「视频协同（done）」主项：右侧立刻切到 run_video 且输入框聚焦，左侧高亮移动
    fireEvent.click(screen.getByTestId("left-row-run_video"));
    const banner = screen.getByTestId("collab-status-banner");
    expect(banner.getAttribute("data-stage")).toBe("done");
    expect(banner.textContent).toContain("小市值策略 QMT 收益截图做成视频并介绍");
    expect(screen.getByTestId("left-row-run_video").getAttribute("data-active")).toBe("true");
    expect(screen.getByTestId("left-row-run_ml").getAttribute("data-active")).toBe("false");
    expect(document.activeElement).toBe(screen.getByTestId("collab-steer-input"));

    // 切走右栏（例如点「文件」图标）：左侧协同行不再假装高亮
    fireEvent.click(screen.getByTestId("panel-toggle-files"));
    expect(screen.getByTestId("left-row-run_video").getAttribute("data-active")).toBe("false");
    fireEvent.click(screen.getByTestId("panel-open-unified"));
    expect(screen.getByTestId("left-row-run_video").getAttribute("data-active")).toBe("true");

    // 卡片顶部「切换协同」下拉切回 ML 协同
    fireEvent.change(screen.getByTestId("collab-run-switcher"), { target: { value: "run_ml" } });
    expect(screen.getByTestId("collab-status-banner").textContent).toContain("机器学习双模型部署到线上");
    expect(screen.getByTestId("left-row-run_ml").getAttribute("data-active")).toBe("true");
    expect(document.activeElement).toBe(screen.getByTestId("collab-steer-input"));
  });

  test("卡片头部明确标注「协同总入口」；单 run 不显示切换下拉；各种暂停/失败恢复按钮文案正确", () => {
    const onResume = vi.fn();
    const baseProps = {
      visible: true,
      tasks: [],
      onClose: () => {},
      onJumpTask: () => {},
      onCancel: () => {},
      onResume,
      onFinishNow: () => {},
    };
    const { rerender } = render(<CollabStatusBanner {...baseProps} run={mlRun} runOptions={[mlRun]} />);
    expect(screen.getByText("协同总入口")).toBeTruthy();
    expect(screen.queryByTestId("collab-run-switcher")).toBeNull();

    const cases: Array<[Partial<CollabRunRecord>, string]> = [
      [{ stage: "paused_budget", budgetPauseReason: "用户手动暂停编排" }, "继续协同"],
      [{ stage: "paused_budget", budgetPauseReason: "需要确认：模型源连续超时" }, "确认后继续尝试"],
      [{ stage: "failed", budgetPauseReason: null, error: "失败" }, "立即恢复"],
      [{ stage: "paused_budget", budgetPauseReason: "Token 预算已耗尽（旧记录）" }, "立即继续"],
    ];
    for (const [patch, label] of cases) {
      const r = mkRun({ runId: "rx", ...patch });
      rerender(<CollabStatusBanner {...baseProps} run={r} />);
      const btn = screen.getByTestId("collab-resume-btn");
      expect(btn.textContent).toContain(label);
      fireEvent.click(btn);
      expect(onResume).toHaveBeenLastCalledWith("rx");
    }

    // 「子 Agent 等提问」暂停：不弹继续按钮，显示答完自动继续提示，绝不引导用户点按钮
    const qRun = mkRun({
      runId: "rq",
      stage: "paused_budget",
      budgetPauseReason: "需要确认：子 Agent 在等你回答提问（任务A）：点上方芯片去回答，答完自动继续。",
    });
    rerender(<CollabStatusBanner {...baseProps} run={qRun} onSteer={vi.fn()} />);
    expect(screen.getByTestId("collab-question-wait-hint").textContent).toContain("答完");
    expect(screen.getByTestId("collab-question-wait-hint").textContent).toContain("自动接着跑");
    expect(screen.queryByTestId("collab-resume-btn")).toBeNull();
  });
});
