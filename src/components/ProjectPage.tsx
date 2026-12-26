import { lazy, Suspense, useMemo, useState, useCallback, useEffect, useRef, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AutonomyPanel } from "./autonomy/AutonomyPanel";
import { UnifiedSessionPanel, type UnifiedSessionOpenTarget } from "./unified/UnifiedSessionPanel";
import type {
  Project,
  ProjectAvatarStyle,
  Task,
  AgentType,
  PermissionMode,
  ThemeVariant,
  TerminalFontSize,
  TerminalScrollback,
  TaskDisplayWindow,
  FontFamily,
  LocalClaudeSession,
} from "../types";
import { taskSessionPath } from "../types";
import { collabShortTitle } from "../utils/collabLogic";
import type { AttentionSeenMap } from "../attentionSeen";
import type { TaskPreset } from "../taskPresets";
import type { QuickInput as QuickInputItem } from "../quickInputs";
import type { HandoffOptions } from "./running-view/FlowHandoff";
import type { ProjectRenameResult } from "../projectName";
import { TaskPanel } from "./TaskPanel";
import type { useDispatcher } from "../hooks/useDispatcher";
import { NewTaskDialog } from "./new-task/NewTaskDialog";
import { RunningView } from "./RunningView";
import { FileExplorer } from "./FileExplorer";
import { GitChanges } from "./GitChanges";
import { BranchBar } from "./task-panel/BranchBar";
import { RepoSelector } from "./task-panel/RepoSelector";
import { GitHistory } from "./GitHistory";
import { GitDiffViewer } from "./GitDiffViewer";
import { MainTabBar } from "./main-tabs/MainTabBar";
import {
  fileTabKey,
  localSessionTabColorKey,
  taskTabColorKey,
  SESSION_RECORD_TAB_KEY,
  type MainTabKey,
} from "../mainTabs";
import { TaskContextMenu } from "./task-panel/TaskContextMenu";
import { ProjectDrawer } from "./ProjectDrawer";
import { RightToolbar } from "./RightToolbar";
import { ErrorBoundary } from "./ErrorBoundary";
import { useProjectPanels } from "../hooks/useProjectPanels";
import { claimedClaudeSessionIds } from "../taskDeletion";
import { resolveProjectGitContext, useGitRoots } from "../hooks/useGitRoots";
import { isMarkdownFile } from "../utils";
import { useI18n } from "../i18n";
import s from "../styles";

const FileViewer = lazy(() =>
  import("./FileViewer").then((module) => ({ default: module.FileViewer })),
);
const LocalSessionView = lazy(() =>
  import("./LocalSessionView").then((module) => ({ default: module.LocalSessionView })),
);

export function ProjectPage({
  project,
  visible = true,
  allProjects = [],
  tasks,
  getTaskRestoreState,
  taskRunCounts,
  selectedTaskId,
  isNewTask,
  localSession,
  onSelectLocalSession,
  onResumeLocalSession,
  onSelectTask,
  onDeleteTask,
  onRestoreTask,
  onToggleTaskStar,
  onRenameTask,
  onReorderTasks,
  onSubmitTask,
  onResumeTask,
  onForkTask,
  onMergeWorktree,
  onDiscardWorktree,
  onReconnectTask,
  onMarkTaskRead,
  attentionSeen,
  presets,
  onRunPreset,
  onHandoffTask,
  onRestartTask,
  quickInputs,
  quickAutoEnter,
  onQuickAutoEnterChange,
  onSaveQuickInput,
  onDeleteQuickInput,
  onAddPreset,
  onEditPresets,
  onInput,
  onResize,
  onRegisterTerminal,
  onTerminalReady,
  onSnapshot,
  onSwitchProject,
  onCommitProjectOrder,
  onOpen,
  onUpdateProjectAvatar,
  onDeleteProject,
  onRenameProject,
  themeVariant,
  onToggleTheme,
  terminalFontSize,
  onTerminalFontSizeChange,
  taskDisplayWindow,
  onTaskDisplayWindowChange,
  attentionBadge,
  onAttentionBadgeChange,
  terminalScrollback,
  onTerminalScrollbackChange,
  uiFontFamily,
  onUiFontFamilyChange,
  monoFontFamily,
  onMonoFontFamilyChange,
  dispatcher,
  onOpenUnifiedRecord,
  onUserNavigate,
  collabRuns,
  onOpenCollabHub,
  collabSessionRunId = null,
  renderCollabSessionMain,
  onCollabSteerSubmit,
  onCollabSteerToRun,
}: {
  project: Project;
  visible?: boolean;
  allProjects?: Project[];
  tasks: Task[];
  getTaskRestoreState: (taskId: string) => { initialData?: string; initialSnapshot?: string };
  taskRunCounts: Record<string, number>;
  selectedTaskId: string | null;
  isNewTask: boolean;
  /** 正在查看的本地 Claude Code 会话（非 Nezha 任务）。 */
  localSession: LocalClaudeSession | null;
  onSelectLocalSession: (session: LocalClaudeSession) => void;
  onResumeLocalSession: (session: LocalClaudeSession) => void;
  onSelectTask: (id: string) => void;
  onDeleteTask: (id: string) => void;
  onRestoreTask: (id: string) => void;
  onToggleTaskStar: (id: string) => void;
  onRenameTask: (id: string, name: string) => void;
  /** 任务列表拖动排序：按显示顺序回传一组任务 id */
  onReorderTasks: (orderedIds: string[]) => void;
  onSubmitTask: (t: {
    prompt: string;
    agent: AgentType;
    permissionMode: PermissionMode;
    images: string[];
    texts: string[];
    launchMode: "local" | "worktree";
    baseBranch: string;
    /** 任务关联的 git 根（worktree 创建于此） */
    repoPath: string;
    /** 显式任务名（新建任务弹窗给的名字）；缺省时按提示词推断。 */
    name?: string;
    /** 纯终端任务要执行的命令（快捷按钮带来）；留空 = 交互式终端 */
    command?: string;
    /** 基础模型 id（不含 [1m]），仅 Claude 任务生效 */
    modelId?: string;
    modelTier?: "fast" | "standard" | "deep";
  }) => void;
  onResumeTask: (id: string) => void;
  onForkTask: (id: string, name: string) => void;
  onMergeWorktree: (id: string) => Promise<void>;
  onDiscardWorktree: (id: string) => Promise<void>;
  onReconnectTask: (id: string) => void;
  /** 任务正显示在前台时把它从「有新回复」落回「空闲待命」 */
  onMarkTaskRead: (id: string) => void;
  attentionSeen: AttentionSeenMap;
  /** 快捷创建按钮 */
  presets: TaskPreset[];
  onRunPreset: (preset: TaskPreset, repoPath: string) => void;
  /** 把当前会话流转到新的 Claude Code 会话（会话右下角）*/
  onHandoffTask: (taskId: string, options: HandoffOptions) => Promise<boolean>;
  /** 没有会话可续时重新开一个 */
  onRestartTask: (taskId: string) => void;
  /** 快捷输入（会话右下角） */
  quickInputs: QuickInputItem[];
  quickAutoEnter: boolean;
  onQuickAutoEnterChange: (value: boolean) => void;
  onSaveQuickInput: (item: QuickInputItem) => void;
  onDeleteQuickInput: (id: string) => void;
  onAddPreset: () => void;
  onEditPresets: (presetId?: string) => void;
  onInput: (taskId: string, data: string) => void;
  onResize: (taskId: string, cols: number, rows: number, source?: string) => void;
  onRegisterTerminal: (
    taskId: string,
    writeFn: ((data: string, callback?: () => void) => void) | null,
  ) => number;
  onTerminalReady: (taskId: string, generation: number) => void;
  onSnapshot: (taskId: string, snapshot: string) => void;
  onSwitchProject: (project: Project) => void;
  onCommitProjectOrder: (draggedId: string, beforeId: string | null, visibleIds: string[]) => void;
  onOpen: () => void;
  onUpdateProjectAvatar: (projectId: string, avatar: ProjectAvatarStyle | undefined) => void;
  onDeleteProject: (projectId: string) => void;
  onRenameProject: (projectId: string, name: string) => Promise<ProjectRenameResult>;
  themeVariant: ThemeVariant;
  onToggleTheme: () => void;
  terminalFontSize: TerminalFontSize;
  onTerminalFontSizeChange: (size: TerminalFontSize) => void;
  taskDisplayWindow: TaskDisplayWindow;
  onTaskDisplayWindowChange: (window: TaskDisplayWindow) => void;
  attentionBadge: boolean;
  onAttentionBadgeChange: (enabled: boolean) => void;
  terminalScrollback: TerminalScrollback;
  onTerminalScrollbackChange: (value: TerminalScrollback) => void;
  uiFontFamily: FontFamily;
  onUiFontFamilyChange: (family: FontFamily) => void;
  monoFontFamily: FontFamily;
  onMonoFontFamilyChange: (family: FontFamily) => void;
  dispatcher?: ReturnType<typeof useDispatcher>;
  onOpenUnifiedRecord?: (target: UnifiedSessionOpenTarget) => void;
  onUserNavigate?: () => void;
  collabRuns?: import("../types").CollabRunRecord[];
  onOpenCollabHub?: (runId: string) => void;
  /** 在主区域「会话」标签展示总入口会话的协同 runId（null 展示普通任务会话） */
  collabSessionRunId?: string | null;
  renderCollabSessionMain?: (run: import("../types").CollabRunRecord) => ReactNode;
  /** 右侧统一输入框发送前尝试分拣到协同总控；返回 true 表示已接管（右侧时间线直接展示问答），false 走普通统一派发 */
  onCollabSteerSubmit?: (text: string) => Promise<boolean>;
  /** 右侧时间线卡片「回复继续处理」锁定协同后：直接对指定协同 runId 追问并把回复写回右侧时间线 */
  onCollabSteerToRun?: (runId: string, text: string, opts?: { replyToRecordId?: string }) => Promise<{ ok: boolean; error?: string }>;
}) {
  // 会话标签的配色键：按任务 / 本地会话记（见 mainTabs.ts）
  const sessionColorKey = selectedTaskId
    ? taskTabColorKey(selectedTaskId)
    : localSession
      ? localSessionTabColorKey(localSession.sessionId)
      : null;

  const {
    rightPanel,
    openFiles,
    activeFilePath,
    openDiff,
    mainView,
    showingFile,
    previewModes,
    rightPanelWidth,
    setOpenDiff,
    handleTogglePanel,
    openPanel,
    handleFileSelect,
    handleFileTabSelect,
    handleFileTabClose,
    handleCloseOtherFileTabs,
    handleCloseTabsToRight,
    handleCloseTabsToLeft,
    handleCloseAllFileTabs,
    handleDiffFileSelect,
    handleCommitSelect,
    handleCommitFileClick,
    showSessionView,
    togglePreviewMode,
    tabColors,
    setTabColor,
    handleRightResizeStart,
    showingRecord,
    recordOpen,
    openRecord,
    closeRecord,
  } = useProjectPanels({ sessionColorKey });

  const [mountedTaskIds, setMountedTaskIds] = useState<Set<string>>(() => new Set());

  // 协同总入口会话：在主区域「会话」标签里展示与交互（点左侧协同主项进入；点普通任务/本地会话或卡片右上角 × 切回）
  const activeCollabSessionRun =
    collabSessionRunId && !localSession && !isNewTask
      ? (collabRuns ?? []).find((r) => r.runId === collabSessionRunId && r.projectId === project.id && r.stage !== "cancelled") ?? null
      : null;
  const activeCollabSessionRunKey = activeCollabSessionRun?.runId ?? null;
  const showingCollabSession = Boolean(activeCollabSessionRun && mainView === "session" && !openDiff && !showingFile);
  useEffect(() => {
    if (activeCollabSessionRunKey) showSessionView();
  }, [activeCollabSessionRunKey, showSessionView]);
  // 改名中的任务（列表行里就地出输入框）与「会话标签上右键」的菜单坐标
  const [renamingTaskId, setRenamingTaskId] = useState<string | null>(null);
  const [sessionTabMenu, setSessionTabMenu] = useState<{ x: number; y: number } | null>(null);

  const projectTasks = useMemo(
    () => tasks.filter((t) => t.projectId === project.id),
    [tasks, project.id],
  );
  const selectedTask = projectTasks.find((t) => t.id === selectedTaskId) ?? null;

  // 「文件」面板自动定位上下文：对齐当前正在看的会话（协同总入口对齐执行器/Worker 任务，
  // 本地会话对齐本地 Claude 记录，其余对齐选中任务）。依赖全部用原始字符串保证对象引用稳定。
  const locateTargetTask = useMemo(() => {
    if (localSession || isNewTask) return null;
    if (activeCollabSessionRun) {
      return (
        projectTasks.find((t) => t.id === activeCollabSessionRun.executorTaskId) ??
        projectTasks.find((t) => activeCollabSessionRun.workerTaskIds.includes(t.id)) ??
        null
      );
    }
    return selectedTask;
  }, [localSession, isNewTask, activeCollabSessionRun, projectTasks, selectedTask]);
  const locateTaskId = localSession
    ? localSession.sessionId
    : (locateTargetTask?.id ?? (activeCollabSessionRun ? `collab:${activeCollabSessionRun.runId}` : ""));
  const locateSessionPath = localSession
    ? localSession.sessionPath
    : (locateTargetTask ? (taskSessionPath(locateTargetTask) ?? null) : null);
  const locateWorkDir =
    locateTargetTask?.worktreePath && !locateTargetTask.worktreeDiscarded
      ? locateTargetTask.worktreePath
      : project.path;
  const sessionLocateContext = useMemo(
    () =>
      locateTaskId
        ? { taskId: locateTaskId, sessionPath: locateSessionPath, workDir: locateWorkDir }
        : null,
    [locateTaskId, locateSessionPath, locateWorkDir],
  );

  // 本机 Claude Code 直接在该目录产生的会话。已被 Nezha 接管的（任务里带 session id）
  // 排除掉，同一条会话不会既当任务又当本地记录出现两次 —— **删掉的任务也算接管**
  // （claimedClaudeSessionIds 不过滤 deleted）：它有「历史」组那个家，那儿显示的是任务名；
  // 本地会话组只留「真没人认领」的（见 taskDeletion.ts）。
  const [localSessions, setLocalSessions] = useState<LocalClaudeSession[]>([]);
  const knownClaudeSessionIds = useMemo(
    () => claimedClaudeSessionIds(projectTasks).join(","),
    [projectTasks],
  );
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    invoke<LocalClaudeSession[]>("list_local_claude_sessions", {
      projectPath: project.path,
      excludeSessionIds: knownClaudeSessionIds ? knownClaudeSessionIds.split(",") : [],
    })
      .then((sessions) => {
        if (!cancelled) setLocalSessions(sessions);
      })
      .catch(() => {
        if (!cancelled) setLocalSessions([]);
      });
    return () => {
      cancelled = true;
    };
  }, [visible, project.path, knownClaudeSessionIds]);

  // 工作区项目可能包含多个 sub-repo，selectedRoot.path 为当前活动的 git 根（缺省回落 project.path）。
  const {
    roots: gitRoots,
    selectedRoot,
    setSelectedRoot,
  } = useGitRoots(project.id, project.path, visible);
  const subRepoPath = selectedRoot?.path ?? project.path;

  // Worktree 任务固定归属于创建它的 git 根。选中这类任务时，仓库选择器、BranchBar
  // 和 Git 面板必须保持同一上下文，不能让全局 sub-repo 选择把界面拆成两个仓库。
  const {
    displayedRepoPath,
    commandRepoPath: gitContextPath,
    selectionLocked: repoSelectionLocked,
  } = resolveProjectGitContext(project.path, subRepoPath, selectedTask);

  const previousGitContextRef = useRef(gitContextPath);
  useEffect(() => {
    if (previousGitContextRef.current === gitContextPath) return;
    previousGitContextRef.current = gitContextPath;
    // diff 的 path/hash 都属于旧仓库；切换上下文后继续复用会展示另一个仓库的内容。
    setOpenDiff(null);
  }, [gitContextPath, setOpenDiff]);

  // 只挂载当前选中的任务的 xterm 实例，其他任务通过 snapshot 序列化后卸载。
  // 这样同时只有 1 个 WebGL context 存活，避免长时间运行后 GPU 内存累积。
  useEffect(() => {
    if (selectedTaskId && !isNewTask) {
      setMountedTaskIds((prev) => {
        if (prev.size === 1 && prev.has(selectedTaskId)) return prev;
        return new Set([selectedTaskId]);
      });
    }
  }, [selectedTaskId, isNewTask]);

  // diff viewer 打开/关闭时自动联动任务面板的折叠态，但只在 "无 diff → 有 diff" 或
  // 切任务只是切回会话标签：文件标签留着，随时能切回去看（原来会把它们全清掉）。
  const handleSelectTask = useCallback(
    (id: string) => {
      showSessionView();
      onUserNavigate?.();
      onSelectTask(id);
    },
    [onSelectTask, onUserNavigate, showSessionView],
  );

  // Dispatcher 自动跳转（或总台「前往」）时切回会话主舞台，不留在打开的文件 / diff 标签上。
  useEffect(() => {
    const handler = (e: Event) => {
      const detail = (e as CustomEvent<{ projectId?: string }>).detail;
      if (detail?.projectId === project.id) showSessionView();
    };
    window.addEventListener("nezha:navigate-to-task", handler);
    return () => window.removeEventListener("nezha:navigate-to-task", handler);
  }, [project.id, showSessionView]);

  // ⌘K / 外部请求打开右侧「统一会话」面板（仅当前可见项目响应）
  useEffect(() => {
    const onOpenUnified = () => {
      if (visible) openPanel("unified");
    };
    window.addEventListener("nezha:open-unified-session", onOpenUnified);
    return () => window.removeEventListener("nezha:open-unified-session", onOpenUnified);
  }, [openPanel, visible]);

  // 「新建任务」不再切走视图，而是弹窗——原来切到新建任务页会把当前会话顶掉。
  const [showNewTaskDialog, setShowNewTaskDialog] = useState(false);

  const handleNewTask = useCallback(() => {
    onUserNavigate?.();
    showSessionView();
    setShowNewTaskDialog(true);
  }, [onUserNavigate, showSessionView]);

  const currentTaskCreatedAt = selectedTask?.createdAt ?? null;

  const { t } = useI18n();
  // 会话标签的标题：本地会话 / 当前任务 / 新建任务时占位。都没有就不显示会话标签。
  const sessionTabLabel = localSession
    ? t("mainTabs.localSession")
    : activeCollabSessionRun
      ? `协同：${collabShortTitle(activeCollabSessionRun.objective, 16)}`
      : selectedTask
        ? (selectedTask.name ?? selectedTask.prompt)
        : isNewTask
          ? t("task.newTask")
          : null;
  const activeFileTab = openFiles.find((tab) => tab.path === activeFilePath) ?? null;
  // 记录标签读的是当前选中任务的会话文件。**没有会话的任务不该有这个标签** ——
  // 否则切到这种任务时，终端被 showingRecord 藏起来、记录又渲染不出来，主区域就白了。
  const recordSessionPath = selectedTask ? taskSessionPath(selectedTask) : undefined;
  const recordTabOpen = !activeCollabSessionRun && recordOpen && Boolean(recordSessionPath);
  const showingRecordTab = !activeCollabSessionRun && showingRecord && Boolean(recordSessionPath);
  // 会话是一号标签，文件挨着它往后排，diff 作为覆盖层占最后一个标签。
  const mainTabKey: MainTabKey | null = openDiff
    ? "diff"
    : showingFile && activeFilePath
      ? fileTabKey(activeFilePath)
      : showingRecordTab
        ? SESSION_RECORD_TAB_KEY
        : "session";
  const diffTabLabel = openDiff
    ? openDiff.kind === "commit"
      ? openDiff.message
      : openDiff.label
    : null;

  return (
    <div style={visible ? s.projectBodyVisible : s.projectBodyHidden}>
      <ProjectDrawer
        projects={allProjects}
        allTasks={tasks}
        attentionSeen={attentionSeen}
        activeProjectId={project.id}
        onSwitch={onSwitchProject}
        onCommitProjectOrder={onCommitProjectOrder}
        onOpen={onOpen}
        onUpdateProjectAvatar={onUpdateProjectAvatar}
        onDelete={onDeleteProject}
        onRenameProject={onRenameProject}
        themeVariant={themeVariant}
        onToggleTheme={onToggleTheme}
        terminalFontSize={terminalFontSize}
        onTerminalFontSizeChange={onTerminalFontSizeChange}
        taskDisplayWindow={taskDisplayWindow}
        onTaskDisplayWindowChange={onTaskDisplayWindowChange}
        attentionBadge={attentionBadge}
        onAttentionBadgeChange={onAttentionBadgeChange}
        terminalScrollback={terminalScrollback}
        onTerminalScrollbackChange={onTerminalScrollbackChange}
        uiFontFamily={uiFontFamily}
        onUiFontFamilyChange={onUiFontFamilyChange}
        monoFontFamily={monoFontFamily}
        onMonoFontFamilyChange={onMonoFontFamilyChange}
      />
      <TaskPanel
        project={project}
        tasks={projectTasks}
        selectedId={selectedTaskId}
        isNewTask={isNewTask}
        localSessions={localSessions}
        selectedLocalSessionId={localSession?.sessionId ?? null}
        onSelectLocalSession={onSelectLocalSession}
        onResumeLocalSession={onResumeLocalSession}
        onNewTask={handleNewTask}
        presets={presets}
        onRunPreset={(preset) => onRunPreset(preset, subRepoPath)}
        onAddPreset={onAddPreset}
        onEditPresets={onEditPresets}
        onSelectTask={handleSelectTask}
        onDeleteTask={onDeleteTask}
        onRestoreTask={onRestoreTask}
        onResumeTask={onResumeTask}
        onToggleTaskStar={onToggleTaskStar}
        onRenameTask={onRenameTask}
        onReorderTasks={onReorderTasks}
        renamingTaskId={renamingTaskId}
        onRenamingTaskIdChange={setRenamingTaskId}
        taskDisplayWindow={taskDisplayWindow}
        onTaskDisplayWindowChange={onTaskDisplayWindowChange}
        collabRuns={collabRuns}
        onOpenCollabHub={onOpenCollabHub}
        activeCollabSessionRunId={showingCollabSession ? activeCollabSessionRunKey : null}
      />
      <div style={s.mainContent}>
        {(sessionTabLabel !== null || openFiles.length > 0 || openDiff) && (
          <MainTabBar
            sessionLabel={sessionTabLabel}
            files={openFiles}
            activeKey={mainTabKey}
            onSelectSession={showSessionView}
            onSelectFile={handleFileTabSelect}
            onCloseFile={handleFileTabClose}
            onCloseOtherFiles={handleCloseOtherFileTabs}
            onCloseFilesToRight={handleCloseTabsToRight}
            onCloseFilesToLeft={handleCloseTabsToLeft}
            onCloseAllFiles={handleCloseAllFileTabs}
            diffLabel={diffTabLabel}
            onCloseDiff={() => setOpenDiff(null)}
            markdown={
              showingFile && activeFileTab && isMarkdownFile(activeFileTab.name)
                ? {
                    previewOn: previewModes[activeFileTab.path] ?? true,
                    onToggle: () => togglePreviewMode(activeFileTab.path),
                  }
                : null
            }
            recordOpen={recordTabOpen}
            onSelectRecord={openRecord}
            onCloseRecord={closeRecord}
            colors={tabColors}
            sessionColorKey={activeCollabSessionRun ? null : sessionColorKey}
            onPickColor={setTabColor}
            onSessionContextMenu={
              !activeCollabSessionRun && selectedTask
                ? (event) => {
                    // 标签上右键 = 对这条任务右键：同样的重命名 / 收藏 / 删除
                    event.preventDefault();
                    setSessionTabMenu({ x: event.clientX, y: event.clientY });
                  }
                : undefined
            }
          />
        )}
        <div style={s.projectMainStage}>
          {/* Foreground: file viewer, diff, or new-task composer */}
          <ErrorBoundary
            label="主内容区"
            fallback={(error, reset) => (
              <div style={s.errorBoundaryWrap}>
                <div style={s.errorBoundaryIcon}>⚠</div>
                <div style={s.errorBoundaryTitle}>内容区渲染出错</div>
                <div style={s.errorBoundaryMessage}>{error.message || "未知错误"}</div>
                <div style={s.errorBoundaryActions}>
                  <button onClick={reset} style={s.errorBoundaryBtn}>
                    重试
                  </button>
                  <button
                    onClick={() => {
                      showSessionView();
                      reset();
                    }}
                    style={s.errorBoundaryBtn}
                  >
                    返回任务视图
                  </button>
                </div>
              </div>
            )}
          >
            <Suspense fallback={null}>
              {openDiff ? (
                openDiff.kind === "file" ? (
                  <GitDiffViewer
                    projectRoot={project.path}
                    repoPath={gitContextPath}
                    mode="file"
                    filePath={openDiff.filePath}
                    staged={openDiff.staged}
                    title={openDiff.label}
                    onClose={() => setOpenDiff(null)}
                  />
                ) : openDiff.kind === "commit-file" ? (
                  <GitDiffViewer
                    projectRoot={project.path}
                    repoPath={gitContextPath}
                    mode="commit-file"
                    commitHash={openDiff.hash}
                    filePath={openDiff.filePath}
                    title={openDiff.label}
                    onClose={() => setOpenDiff(null)}
                  />
                ) : (
                  <GitDiffViewer
                    projectRoot={project.path}
                    repoPath={gitContextPath}
                    mode="commit"
                    commitHash={openDiff.hash}
                    title={openDiff.message}
                    onClose={() => setOpenDiff(null)}
                  />
                )
              ) : showingFile ? (
                <FileViewer
                  tabs={openFiles}
                  activeFilePath={activeFilePath}
                  projectPath={project.path}
                  themeVariant={themeVariant}
                  previewModes={previewModes}
                />
              ) : localSession ? (
                <LocalSessionView
                  session={localSession}
                  themeVariant={themeVariant}
                  onResume={() => onResumeLocalSession(localSession)}
                  active={visible}
                />
              ) : showingCollabSession && activeCollabSessionRun ? (
                <div className="collab-session-stage" data-testid="collab-session-main-stage">
                  {renderCollabSessionMain?.(activeCollabSessionRun)}
                </div>
              ) : null}
            </Suspense>
          </ErrorBoundary>

          {/* Background terminals */}
          {projectTasks
            .filter((t) => mountedTaskIds.has(t.id))
            .map((task) => {
              // 记录标签下**不藏** RunningView：记录视图现在是它自己渲染的（这样才有
              // 右下角那一排按钮），藏了就没东西显示了。
              const isVisible =
                !showingFile &&
                !openDiff &&
                !isNewTask &&
                !localSession &&
                !showingCollabSession &&
                !!selectedTask &&
                task.id === selectedTaskId;
              return (
                <RunningView
                  key={task.id}
                  task={task}
                  projectPath={project.path}
                  runCount={taskRunCounts[task.id] ?? 0}
                  visible={visible && isVisible}
                  projectActive={visible}
                  onResume={() => onResumeTask(task.id)}
                  onFork={(name) => onForkTask(task.id, name)}
                  onMergeWorktree={() => onMergeWorktree(task.id)}
                  onDiscardWorktree={() => onDiscardWorktree(task.id)}
                  onReconnect={() => onReconnectTask(task.id)}
                  onMarkRead={() => onMarkTaskRead(task.id)}
                  onHandoff={(options) => onHandoffTask(task.id, options)}
                  onRestart={() => onRestartTask(task.id)}
                  quickInputs={quickInputs}
                  quickAutoEnter={quickAutoEnter}
                  onQuickAutoEnterChange={onQuickAutoEnterChange}
                  onSaveQuickInput={onSaveQuickInput}
                  onDeleteQuickInput={onDeleteQuickInput}
                  onInput={(data) => onInput(task.id, data)}
                  onResize={(cols, rows, source) => onResize(task.id, cols, rows, source)}
                  onRegisterTerminal={(fn) => onRegisterTerminal(task.id, fn)}
                  onTerminalReady={(generation) => onTerminalReady(task.id, generation)}
                  onOpenRecord={openRecord}
                  showRecord={task.id === selectedTaskId && showingRecordTab}
                  onSnapshot={(snapshot) => onSnapshot(task.id, snapshot)}
                  getRestoreState={() => getTaskRestoreState(task.id)}
                  themeVariant={themeVariant}
                  terminalFontSize={terminalFontSize}
                  terminalScrollback={terminalScrollback}
                  monoFontFamily={monoFontFamily}
                />
              );
            })}
        </div>
      </div>

      {rightPanel && (
        <div style={s.rightPanelWrap}>
          <div onMouseDown={handleRightResizeStart} style={s.rightPanelResizeHandle} />
          {rightPanel === "files" && (
            <ErrorBoundary label="文件浏览器">
              <FileExplorer
                projectPath={project.path}
                projectName={project.name}
                onFileSelect={handleFileSelect}
                active={visible}
                width={rightPanelWidth}
                sessionContext={sessionLocateContext}
              />
            </ErrorBoundary>
          )}
          {rightPanel === "git-changes" && (
            <ErrorBoundary label="Git 变更">
              <GitChanges
                projectRoot={project.path}
                repoPath={gitContextPath}
                currentTaskCreatedAt={currentTaskCreatedAt}
                onFileSelect={handleDiffFileSelect}
                width={rightPanelWidth}
                topControls={
                  <>
                    {gitRoots.length > 1 && (
                      <RepoSelector
                        roots={gitRoots}
                        selectedPath={displayedRepoPath}
                        onSelect={setSelectedRoot}
                        disabled={repoSelectionLocked}
                      />
                    )}
                    <BranchBar
                      projectRoot={project.path}
                      repoPath={gitContextPath}
                      active={visible}
                    />
                  </>
                }
              />
            </ErrorBoundary>
          )}
          {rightPanel === "autonomy" && (
            <ErrorBoundary label="自主与记忆">
              <AutonomyPanel
                projectId={project.id}
                selectedTaskId={selectedTaskId}
                width={rightPanelWidth}
                onJumpToTask={(id) => handleSelectTask(id)}
              />
            </ErrorBoundary>
          )}
          {rightPanel === "unified" && dispatcher && (
            <div className="us-panel-slot" style={{ width: rightPanelWidth }}>
              <ErrorBoundary label="统一会话">
                <UnifiedSessionPanel
                  dispatcher={dispatcher}
                  tasks={tasks}
                  projects={allProjects.length > 0 ? allProjects : [project]}
                  onOpenTarget={(t) => onOpenUnifiedRecord?.(t)}
                  onClosePanel={() => handleTogglePanel("unified")}
                  active={visible}
                  collabRuns={collabRuns}
                  onCollabSteerSubmit={onCollabSteerSubmit}
                  onCollabSteerToRun={onCollabSteerToRun}
                />
              </ErrorBoundary>
            </div>
          )}
          {rightPanel === "git-history" && (
            <ErrorBoundary label="Git 历史">
              <GitHistory
                projectRoot={project.path}
                repoPath={gitContextPath}
                onCommitSelect={handleCommitSelect}
                onFileClick={handleCommitFileClick}
                width={rightPanelWidth}
              />
            </ErrorBoundary>
          )}
        </div>
      )}

      {showNewTaskDialog && (
        <NewTaskDialog
          projectPath={project.path}
          repoPath={subRepoPath}
          onCancel={() => setShowNewTaskDialog(false)}
          onCreate={(input) => {
            setShowNewTaskDialog(false);
            onSubmitTask({
              ...input,
              prompt: "",
              permissionMode: "full_access",
              images: [],
              texts: [],
              repoPath: subRepoPath,
            });
          }}
        />
      )}

      {sessionTabMenu && selectedTask && (
        <TaskContextMenu
          ctxMenu={{ ...sessionTabMenu, task: selectedTask }}
          onClose={() => setSessionTabMenu(null)}
          onRename={() => {
            setRenamingTaskId(selectedTask.id);
            setSessionTabMenu(null);
          }}
          onToggleStar={() => {
            onToggleTaskStar(selectedTask.id);
            setSessionTabMenu(null);
          }}
          onDelete={() => {
            onDeleteTask(selectedTask.id);
            setSessionTabMenu(null);
          }}
          onResume={() => {
            onResumeTask(selectedTask.id);
            setSessionTabMenu(null);
          }}
          colorPicker={
            sessionColorKey
              ? {
                  current: tabColors[sessionColorKey] ?? null,
                  onPick: (color) => setTabColor(sessionColorKey, color),
                }
              : undefined
          }
        />
      )}

      <RightToolbar activePanel={rightPanel} onToggle={handleTogglePanel} />
    </div>
  );
}
