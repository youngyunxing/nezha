import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  ModelPolicy,
  ModelsState,
  Project,
  RecentDispatch,
  RouteDecision,
  Task,
} from "../types";
import { isDispatcherToggleShortcut } from "../shortcuts";
import {
  DispatchExecutor,
  type DispatchCreateTaskInput,
  type DispatchSnapshot,
  type DispatcherDeps,
  type ViewSnapshot,
} from "../utils/dispatchExecutor";

export interface UseDispatcherArgs {
  tasks: Task[];
  projects: Project[];
  activeProjectId: string | null;
  userNavEpochRef: { current: number };
  getCurrentView: () => ViewSnapshot;
  navigateToTask: (projectId: string, taskId: string) => void;
  restoreView: (snap: ViewSnapshot) => void;
  markTaskRead: (taskId: string) => void;
  resumeWithPrompt: (task: Task, initialPrompt: string, modelId?: string, allowHiddenWindow?: boolean) => Promise<boolean>;
  createTask: (input: DispatchCreateTaskInput) => Promise<string | null>;
  forkTask: (sourceTaskId: string, name: string) => Promise<string | null>;
  notify: (message: string, tone: "success" | "warning" | "error" | "info") => void;
}

export interface UseDispatcherResult {
  open: boolean;
  setOpen: React.Dispatch<React.SetStateAction<boolean>>;
  draft: string;
  setDraft: React.Dispatch<React.SetStateAction<string>>;
  snapshot: DispatchSnapshot;
  recent: RecentDispatch[];
  recentLoading: boolean;
  autoJump: boolean;
  toggleAutoJump: (next: boolean) => Promise<void>;
  submit: (text?: string) => Promise<void>;
  confirm: (opts: Parameters<DispatchExecutor["confirmAction"]>[0]) => Promise<void>;
  feedback: (correction: Parameters<DispatchExecutor["sendFeedback"]>[0]) => Promise<void>;
  cancelQueued: (id: string) => void;
  dismissConfirm: () => void;
  executeRemoteDecision: (decision: RouteDecision, prompt: string) => Promise<void>;
  clearBanner: () => void;
  jumpToTaskOnly: (projectId: string, taskId: string) => void;
}

export function useDispatcher(args: UseDispatcherArgs): UseDispatcherResult {
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState("");
  const [recent, setRecent] = useState<RecentDispatch[]>([]);
  const [recentLoading, setRecentLoading] = useState(false);
  const [autoJump, setAutoJump] = useState(true);

  const argsRef = useRef(args);
  argsRef.current = args;
  const autoJumpRef = useRef(true);
  autoJumpRef.current = autoJump;
  const policyRef = useRef<ModelPolicy | null>(null);

  const deps = useMemo<DispatcherDeps>(
    () => ({
      getTasks: () => argsRef.current.tasks,
      getProjects: () => argsRef.current.projects,
      getModelPolicy: () => policyRef.current,
      isAutoJumpEnabled: () => autoJumpRef.current,
      getUserNavEpoch: () => argsRef.current.userNavEpochRef.current,
      isWindowVisible: () => (typeof document === "undefined" ? true : document.visibilityState !== "hidden"),
      getCurrentView: () => argsRef.current.getCurrentView(),
      navigateToTask: (projectId, taskId) => argsRef.current.navigateToTask(projectId, taskId),
      restoreView: (snap) => argsRef.current.restoreView(snap),
      markTaskRead: (taskId) => argsRef.current.markTaskRead(taskId),
      sendInput: (taskId, data) =>
        invoke("send_input", { taskId, data })
          .then(() => true)
          .catch(() => false),
      resumeWithPrompt: (task, initialPrompt, modelId, channel) =>
        argsRef.current.resumeWithPrompt(task, initialPrompt, modelId, channel === "feishu"),
      createTask: (input) => argsRef.current.createTask(input),
      forkTask: (sourceTaskId, name) => argsRef.current.forkTask(sourceTaskId, name),
      decide: (request) => invoke("dispatcher_decide", { request }),
      recordExecution: (input) =>
        invoke("dispatcher_record_execution", { input }).then(() => {
          // 旁路上报给飞书适配器：后端只处理在飞书 pending 表内的 requestId，桌面请求立即忽略返回
          if (input.requestId) {
            void invoke("feishu_report_execution", { input }).catch(() => {});
          }
        }),
      sendFeedback: (requestId, correction) =>
        invoke("dispatcher_feedback", { requestId, correction }),
      notify: (message, tone) => argsRef.current.notify(message, tone),
    }),
    [],
  );

  const executor = useMemo(() => new DispatchExecutor(deps), [deps]);
  const snapshot = useSyncExternalStore(executor.subscribe, executor.getSnapshot);

  // Step 14：外部飞书入口下发已决策好的 RouteDecision → 由**同一个** DispatchExecutor 单例执行（不重复路由、不跳屏、不开桌面弹窗）
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    try {
      const p = listen<{ decision?: RouteDecision; originChannel?: string }>("dispatcher:execute", (ev) => {
        if (disposed) return;
        const d = ev.payload?.decision;
        if (d && d.requestId) {
          void executor.executePrecomputedDecision(d, d.cleanPrompt ?? "", "feishu");
        }
      });
      void Promise.resolve(p)
        .then((fn) => {
          if (disposed) fn();
          else unlisten = fn;
        })
        .catch(() => {
          /* 非 Tauri / 测试环境无事件桥时忽略 */
        });
    } catch {
      /* 测试环境未 mock listen 时忽略 */
    }
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [executor]);

  const refreshSettings = useCallback(async () => {
    try {
      const s = await invoke<{ dispatcher_auto_jump?: boolean }>("load_app_settings");
      if (typeof s?.dispatcher_auto_jump === "boolean") {
        setAutoJump(s.dispatcher_auto_jump);
        autoJumpRef.current = s.dispatcher_auto_jump;
      }
    } catch {
      /* 默认开启 */
    }
    try {
      const m = await invoke<ModelsState>("models_get_state");
      policyRef.current = m?.policy ?? null;
    } catch {
      policyRef.current = null;
    }
  }, []);

  const refreshRecent = useCallback(async () => {
    setRecentLoading(true);
    try {
      const list = await invoke<RecentDispatch[]>("dispatcher_recent");
      setRecent(Array.isArray(list) ? list : []);
    } catch {
      /* 最近记录只是便捷快照，失败不打扰 */
    } finally {
      setRecentLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshSettings();
    void refreshRecent();
    window.addEventListener("nezha:app-settings-changed", refreshSettings);
    return () => {
      window.removeEventListener("nezha:app-settings-changed", refreshSettings);
    };
  }, [refreshSettings, refreshRecent]);

  useEffect(() => {
    return () => executor.dispose();
  }, [executor]);

  // 队列排空由任务状态事件驱动（tasks 引用随 task-status 更新而变化）。
  useEffect(() => {
    executor.onTasksChanged(args.tasks);
  }, [args.tasks, executor]);

  // 每次执行计数变化后刷新最近派发列表（节流合并到最新值）。
  useEffect(() => {
    if (snapshot.executionCount > 0) void refreshRecent();
  }, [snapshot.executionCount, refreshRecent]);

  useEffect(() => {
    if (open) void refreshRecent();
  }, [open, refreshRecent]);

  // 全局 ⌘K：window capture 阶段监听，优先于 xterm 内部按键处理。
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!isDispatcherToggleShortcut(e)) return;
      e.preventDefault();
      e.stopPropagation();
      setOpen((prev) => !prev);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  const toggleAutoJump = useCallback(async (next: boolean) => {
    setAutoJump(next);
    autoJumpRef.current = next;
    try {
      await invoke("save_autonomy_settings", { patch: { dispatcherAutoJump: next } });
      window.dispatchEvent(new CustomEvent("nezha:app-settings-changed"));
    } catch (err) {
      setAutoJump(!next);
      autoJumpRef.current = !next;
      argsRef.current.notify(`保存自动跳转开关失败：${String(err)}`, "error");
    }
  }, []);

  const submit = useCallback(
    async (text?: string) => {
      const content = (text ?? draft).trim();
      if (!content || executor.getSnapshot().phase === "routing") return;
      const hint = argsRef.current.activeProjectId;
      setDraft("");
      await executor.submitPrompt(content, hint, "desktop");
      const after = executor.getSnapshot();
      if (after.phase === "error") {
        setDraft((prev) => (prev ? prev : content));
      }
    },
    [draft, executor],
  );

  const confirm = useCallback(
    async (opts: Parameters<DispatchExecutor["confirmAction"]>[0]) => {
      await executor.confirmAction(opts);
    },
    [executor],
  );

  const feedback = useCallback(
    async (correction: Parameters<DispatchExecutor["sendFeedback"]>[0]) => {
      if (correction === "edit_prompt" || correction === "reassign") {
        setDraft(executor.getSnapshot().lastSubmittedPrompt);
      }
      await executor.sendFeedback(correction);
    },
    [executor],
  );

  const cancelQueued = useCallback(
    (id: string) => {
      executor.cancelQueued(id);
    },
    [executor],
  );

  const dismissConfirm = useCallback(() => executor.dismissConfirm(), [executor]);
  const clearBanner = useCallback(() => executor.clearBanner(), [executor]);

  const jumpToTaskOnly = useCallback(
    (projectId: string, taskId: string) => {
      executor.jumpToTaskOnly(projectId, taskId);
      setOpen(false);
    },
    [executor],
  );

  return {
    open,
    setOpen,
    draft,
    setDraft,
    snapshot,
    recent,
    recentLoading,
    autoJump,
    toggleAutoJump,
    submit,
    confirm,
    feedback,
    cancelQueued,
    dismissConfirm,
    async executeRemoteDecision(decision, prompt) {
      await executor.executePrecomputedDecision(decision, prompt, "feishu");
    },
    clearBanner,
    jumpToTaskOnly,
  };
}
