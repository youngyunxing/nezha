import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { CollabPlan, CollabReview, CollabRunRecord, Project, SessionUsage, Task } from "../types";
import { CollabRunner, dispatchRemoteCollabSteer, type CollabStartConfig } from "../utils/collabRunner";
import { buildBracketedPaste, PASTE_ENTER_DELAY_MS } from "../utils/dispatchExec";
import { taskSessionPath } from "../types";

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
    collabRunId?: string;
    collabRole?: "executor" | "worker";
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
          steerDecide: (a) =>
            invoke("collab_steer_decide", {
              runId: a.runId,
              input: {
                objective: a.objective,
                instruction: a.instruction,
                planSummary: a.planSummary,
                projectRoot: a.projectRoot,
                workers: a.workers,
                allowedTaskIds: a.allowedTaskIds,
              },
            }),
          getSessionUsage: (sessionPath, projectPath) =>
            invoke<SessionUsage>("collab_get_session_usage", { sessionPath, projectPath }),
          getTaskProgressSignals: (taskIds) =>
            invoke<Array<{ taskId: string; sessionBytes: number; sessionMtimeMs: number }>>("collab_task_progress_signals", {
              taskIds,
            }),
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
            if (latest.status === "input_required" || latest.status === "running" || latest.status === "pending") return false;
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
                if (nowT?.status === "input_required" || nowT?.status === "running") return false; // 粘贴与回车之间状态变化：绝不代按回车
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
          interruptTask: async (task) => {
            await invoke("send_input", { taskId: task.id, data: "\x1b" });
          },
          getLatestReplyExcerpt: async (task) => {
            const sp = taskSessionPath(task);
            if (!sp) return "";
            try {
              const msgs = await invoke<Array<{ role: string; content: Array<{ type: string; text?: string }> }>>(
                "read_session_messages",
                { sessionPath: sp },
              );
              for (let i = msgs.length - 1; i >= 0; i--) {
                if (msgs[i].role !== "assistant") continue;
                const text = msgs[i].content
                  .filter((c) => c.type === "text" && c.text)
                  .map((c) => c.text)
                  .join(" ")
                  .trim();
                if (text) return text.slice(0, 450);
              }
            } catch {
              /* 摘要读取失败不阻断总控裁决 */
            }
            return "";
          },
          notifyHumanNeeded: (reason, objective) => {
            void invoke("remote_hub_notify_peers", {
              text: `【协同需要你确认】\n目标：${objective.slice(0, 80)}\n原因：${reason}\n请在飞流桌面查看处理（或在协同卡直接对总入口说下一步指示）。`,
            }).catch(() => {});
          },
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

  // 远程（微信/飞书）「给协同说…」指令：交给同一个 runner 总入口，处理完把回执发回原聊天
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    try {
      const p = listen<{ instruction?: string; channel?: string; chatKey?: string }>("remote-hub:collab-steer", (ev) => {
        void dispatchRemoteCollabSteer(runner, ev.payload ?? {}, async (ch, ck, text, opts) => {
          await invoke("remote_hub_collab_steer_reply", {
            channel: ch,
            chatKey: ck,
            text,
            runId: opts?.runId ?? null,
            instruction: opts?.instruction ?? null,
          });
        }).catch(() => {});
      });
      void Promise.resolve(p)
        .then((fn) => {
          if (disposed) fn();
          else unlisten = fn;
        })
        .catch(() => {});
    } catch {
      // 测试环境无事件桥时静默跳过
    }
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [runner]);

  const runs = useSyncExternalStore(runner.subscribe, runner.getSnapshot);

  const [confirmOpen, setConfirmOpen] = useState(false);
  const [confirmPrefill, setConfirmPrefill] = useState<{ prompt: string; projectIdHint?: string | null }>({
    prompt: "",
  });
  // 内嵌模式：默认全部展开（重启后自动显示进行中/暂停协同），仅记录用户手动按 X 收起的 runId；收起后在原位缩成一行内嵌小条，绝不悬浮遮挡输入框
  const [collapsedIds, setCollapsedIds] = useState<string[]>([]);

  // 首次挂载加载落盘历史（活跃编排中断的会被标为暂停待确认，绝不自动重拉 PTY）
  const [hydrated, setHydrated] = useState(false);
  useEffect(() => {
    let alive = true;
    invoke<CollabRunRecord[]>("collab_list_runs", { limit: 30 })
      .then((list) => {
        if (!alive) return;
        runner.hydrate(Array.isArray(list) ? list : []);
      })
      .catch(() => {})
      .finally(() => {
        if (alive) setHydrated(true);
      });
    return () => {
      alive = false;
    };
  }, [runner]);

  const openConfirm = (prompt = "", projectIdHint?: string | null) => {
    setConfirmPrefill({ prompt, projectIdHint: projectIdHint ?? null });
    setConfirmOpen(true);
  };

  const expandRun = (runId: string) => {
    setCollapsedIds((prev) => prev.filter((id) => id !== runId));
  };
  const collapseRun = (runId: string) => {
    setCollapsedIds((prev) => (prev.includes(runId) ? prev : [...prev, runId]));
  };

  const startFromConfirm = (cfg: CollabStartConfig): string => {
    const id = runner.startRun(cfg);
    expandRun(id);
    setConfirmOpen(false);
    return id;
  };

  return {
    runs,
    hydrated,
    collapsedIds,
    expandRun,
    collapseRun,
    confirmOpen,
    setConfirmOpen,
    confirmPrefill,
    openConfirm,
    closeConfirm: () => setConfirmOpen(false),
    startFromConfirm,
    resumeRun: (runId: string, opts?: { skipPlanner?: boolean }) => {
      expandRun(runId);
      return runner.resumeRun(runId, opts);
    },
    pauseForUser: (runId: string) => runner.pauseForUser(runId),
    submitFollowUp: (runId: string, instruction: string) => runner.submitUserFollowUp(runId, instruction),
    steerFromUser: (runId: string, instruction: string) => runner.steerFromUser(runId, instruction),
    cancelRun: (runId: string) => void runner.cancelRun(runId),
    finishRunNow: (runId: string) => runner.finishRunNow(runId),
    jumpToTask: (projectId: string, taskId: string) => argsRef.current.jumpToTask(projectId, taskId),
  };
}
