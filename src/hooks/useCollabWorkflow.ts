import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { CollabPlan, CollabReview, CollabRunRecord, Project, SessionUsage, Task } from "../types";
import { CollabRunner, type CollabStartConfig } from "../utils/collabRunner";
import { buildBracketedPaste, PASTE_ENTER_DELAY_MS } from "../utils/dispatchExec";
import { pickInitialCollabBannerRunId, pickLatestCollabRun } from "../utils/collabLogic";

export interface UseCollabWorkflowArgs {
  tasks: Task[];
  projects: Project[];
  submitNewTask: (input: {
    projectId: string;
    prompt: string;
    name?: string;
    modelId?: string | null;
    launchMode: "local" | "worktree";
    permissionMode: string;
  }) => Promise<string | null>;
  resumeTaskWithPrompt: (task: Task, prompt: string) => Promise<boolean>;
  jumpToTask: (projectId: string, taskId: string) => void;
  /** 协同结束自动把工作区改动合入主项目工作区（不 commit） */
  mergeWorktreesToWorkspace?: (args: { projectId: string; taskIds: string[] }) => Promise<{ summary: string }>;
}

export function useCollabWorkflow(args: UseCollabWorkflowArgs) {
  const argsRef = useRef(args);
  argsRef.current = args;

  const runner = useMemo(
    () =>
      new CollabRunner(
        {
          runPlanner: (a) =>
            invoke<CollabPlan>("collab_run_planner", {
              runId: a.runId,
              objective: a.objective,
              projectRoot: a.projectRoot,
              maxSubtasks: a.maxSubtasks,
            }),
          runReviewer: (a) =>
            invoke<CollabReview>("collab_run_reviewer", {
              runId: a.runId,
              executorModelId: a.executorModelId,
              input: a.input,
            }),
          getSessionUsage: (sessionPath, projectPath) =>
            invoke<SessionUsage>("collab_get_session_usage", { sessionPath, projectPath }),
          saveRun: async (run) => {
            await invoke("collab_save_run", { run });
          },
        },
        {
          getTasks: () => argsRef.current.tasks,
          getProjects: () => argsRef.current.projects,
          submitNewTask: (input) => argsRef.current.submitNewTask(input),
          resumeTaskWithPrompt: (task, prompt) => argsRef.current.resumeTaskWithPrompt(task, prompt),
          sendFollowUpToExecutor: async (task, prompt) => {
            const latest = argsRef.current.tasks.find((t) => t.id === task.id) ?? task;
            if (latest.status === "input_required") return false;
            // 活着且空闲/待查看的原 PTY：直接 bracketed paste 进原进程（保留上下文与终端缓冲，不重启会话）
            if (latest.status === "idle" || latest.status === "awaiting_review") {
              const activeIds = await invoke<string[]>("get_active_task_ids").then((v) => v, () => [] as string[]);
              if (activeIds.includes(task.id)) {
                const okPaste = await invoke("send_input", { taskId: task.id, data: buildBracketedPaste(prompt) }).then(
                  () => true,
                  () => false,
                );
                if (!okPaste) return false;
                await new Promise<void>((resolve) => setTimeout(resolve, PASTE_ENTER_DELAY_MS));
                const nowT = argsRef.current.tasks.find((t) => t.id === task.id);
                if (nowT?.status === "input_required") return false; // 粘贴与回车之间弹出权限：绝不代按回车
                await invoke("send_input", { taskId: task.id, data: "\r" });
                return true;
              }
            }
            // 进程已退出/休眠（done/interrupted 等）：走 --resume + initialPrompt 唤醒续聊
            return argsRef.current.resumeTaskWithPrompt(task, prompt);
          },
          mergeWorktreesToWorkspace: (a) =>
            argsRef.current.mergeWorktreesToWorkspace
              ? argsRef.current.mergeWorktreesToWorkspace(a)
              : Promise.resolve({ summary: "" }),
          cancelTask: async (task) => {
            const project = argsRef.current.projects.find((p) => p.id === task.projectId);
            await invoke("cancel_task", {
              taskId: task.id,
              projectPath: task.worktreePath ?? project?.path ?? "",
            });
          },
        },
      ),
    [],
  );

  const runs = useSyncExternalStore(runner.subscribe, runner.getSnapshot);

  const [confirmOpen, setConfirmOpen] = useState(false);
  const [confirmPrefill, setConfirmPrefill] = useState<{ prompt: string; projectIdHint?: string | null }>({
    prompt: "",
  });
  const [bannerRunId, setBannerRunId] = useState<string | null>(null);
  const [dismissedRunId, setDismissedRunId] = useState<string | null>(null);

  // 首次挂载加载落盘历史（活跃编排中断的会被标为暂停待确认，绝不自动重拉 PTY）
  useEffect(() => {
    let alive = true;
    invoke<CollabRunRecord[]>("collab_list_runs", { limit: 30 })
      .then((list) => {
        if (!alive) return;
        runner.hydrate(Array.isArray(list) ? list : []);
        // 重启/刷新后自动把最近一条活跃/暂停/失败的协同重新挂到进度卡上（修复旧版 bannerRunId 永远为 null 不显示的问题）
        const initialId = pickInitialCollabBannerRunId(runner.getSnapshot());
        if (initialId) {
          setBannerRunId((cur) => cur ?? initialId);
        }
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [runner]);

  const openConfirm = (prompt = "", projectIdHint?: string | null) => {
    setConfirmPrefill({ prompt, projectIdHint: projectIdHint ?? null });
    setConfirmOpen(true);
  };

  const startFromConfirm = (cfg: CollabStartConfig): string => {
    const id = runner.startRun(cfg);
    setBannerRunId(id);
    setDismissedRunId(null);
    setConfirmOpen(false);
    return id;
  };

  const showRunInBanner = (runId: string) => {
    setBannerRunId(runId);
    setDismissedRunId(null);
  };

  const dismissBanner = () => {
    if (bannerRunId) setDismissedRunId(bannerRunId);
  };

  const activeBannerRun = bannerRunId ? runs.find((r) => r.runId === bannerRunId) ?? null : null;

  return {
    runs,
    confirmOpen,
    setConfirmOpen,
    confirmPrefill,
    openConfirm,
    closeConfirm: () => setConfirmOpen(false),
    startFromConfirm,
    bannerRun: activeBannerRun,
    bannerVisible: Boolean(activeBannerRun && dismissedRunId !== activeBannerRun.runId),
    // 横幅收起时给出最近一条协同作为右下角重开胶囊的数据源
    pillRun: activeBannerRun && dismissedRunId !== activeBannerRun.runId ? null : pickLatestCollabRun(runs),
    showRunInBanner,
    dismissBanner,
    resumeRun: (runId: string, opts?: { skipPlanner?: boolean }) => runner.resumeRun(runId, opts),
    submitFollowUp: (runId: string, instruction: string) => runner.submitUserFollowUp(runId, instruction),
    cancelRun: (runId: string) => void runner.cancelRun(runId),
    finishRunNow: (runId: string) => runner.finishRunNow(runId),
    jumpToTask: (projectId: string, taskId: string) => argsRef.current.jumpToTask(projectId, taskId),
  };
}
