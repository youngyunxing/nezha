import {
  useState,
  useEffect,
  useCallback,
  useMemo,
  useRef,
  type PointerEvent as ReactPointerEvent,
} from "react";
import { useCancellableInvoke } from "../hooks/useCancellableInvoke";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { confirm } from "@tauri-apps/plugin-dialog";
import { Folder, RotateCcw } from "lucide-react";
import s from "../styles";
import { useToast } from "./Toast";
import { useI18n } from "../i18n";
import { writeClipboardText } from "./file-explorer/clipboard";
import { FileExplorerContextMenu } from "./file-explorer/ContextMenu";
import { CreateInputRow } from "./file-explorer/CreateInputRow";
import { FileIcon } from "./FileIcon";
import { TreeItem } from "./file-explorer/TreeItem";
import { FileSearchBar, FileSearchResults, useFileSearch } from "./file-explorer/FileSearch";
import { dispatchFileTreePointerDrag } from "./pathDrop";
import {
  FALLBACK_REFRESH_MS,
  FS_CHANGED_EVENT,
  ROW_HEIGHT,
  type ContextMenuState,
  type CreateKind,
  type FsEntry,
  type TreeNode,
} from "./file-explorer/types";
import {
  applyExpandedDirs,
  buildDirNodesFromEntries,
  collectWatchTargets,
  findNode,
  flattenVisible,
  joinPath,
  loadTreeNodes,
  mergeDirLevel,
  parentPathOf,
  pathSeparator,
  updateNode,
} from "./file-explorer/treeUtils";
import {
  baseNameOf,
  chooseBrowseRootAfterFiles,
  computeLocatePlan,
  dirChainUnderRoot,
  initialBrowseRootForTask,
  isAbsoluteFsPath,
  isPathWithinRoot,
  normalizeFsPath,
  relativePathWithin,
  type SessionFileLocateContext,
  type SessionLocatePlan,
} from "./file-explorer/locateUtils";

function setIconButtonHoverStyle(element: HTMLElement, hovering: boolean) {
  element.style.color = hovering ? "var(--text-primary)" : "var(--text-hint)";
  element.style.background = hovering ? "var(--bg-hover)" : "none";
}

export function FileExplorer({
  projectPath,
  projectName,
  onFileSelect,
  active = true,
  width = 240,
  sessionContext = null,
}: {
  projectPath: string;
  projectName: string;
  onFileSelect: (path: string, name: string) => void;
  active?: boolean;
  width?: number;
  sessionContext?: SessionFileLocateContext | null;
}) {
  const [browseRoot, setBrowseRoot] = useState<string>(() => initialBrowseRootForTask(sessionContext, projectPath));
  const [locateFiles, setLocateFiles] = useState<string[]>([]);
  const [relatedDirs, setRelatedDirs] = useState<string[]>([]);
  const [relatedDirCounts, setRelatedDirCounts] = useState<Record<string, number>>({});
  const [primaryDir, setPrimaryDir] = useState<string | null>(null);
  const [locateNote, setLocateNote] = useState<string | null>(null);
  const [pendingScrollPath, setPendingScrollPath] = useState<string | null>(null);
  const locateSeqRef = useRef(0);
  const { t } = useI18n();
  const [nodes, setNodes] = useState<TreeNode[]>([]);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportHeight, setViewportHeight] = useState(500);
  const scrollRef = useRef<HTMLDivElement>(null);
  const { showToast } = useToast();
  const [ctxMenu, setCtxMenu] = useState<ContextMenuState | null>(null);
  const [creating, setCreating] = useState<{
    parentPath: string;
    kind: CreateKind;
  } | null>(null);
  const [dragPreview, setDragPreview] = useState<{
    x: number;
    y: number;
    name: string;
    path: string;
    isDir: boolean;
    extension?: string;
    isGitignored?: boolean;
  } | null>(null);
  const [creatingValue, setCreatingValue] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);
  const commitInFlightRef = useRef(false);
  const deleteInFlightRef = useRef(false);
  const dragPreviewFrameRef = useRef<number | null>(null);
  const pendingDragPreviewPointRef = useRef<{ x: number; y: number } | null>(null);
  const pointerDragRef = useRef<{
    pointerId: number;
    startX: number;
    startY: number;
    paths: string[];
    dragging: boolean;
  } | null>(null);
  const suppressClickPathRef = useRef<string | null>(null);
  const dragEndRef = useRef<(() => void) | null>(null);

  const handleContextMenu = useCallback((e: React.MouseEvent, node: TreeNode) => {
    e.preventDefault();
    e.stopPropagation();
    setCtxMenu({
      x: e.clientX,
      y: e.clientY,
      path: node.path,
      isDir: node.is_dir,
      isRoot: false,
    });
  }, []);

  const handleEmptyContextMenu = useCallback(
    (e: React.MouseEvent) => {
      if (e.target !== e.currentTarget) return;
      e.preventDefault();
      e.stopPropagation();
      setCtxMenu({
        x: e.clientX,
        y: e.clientY,
        path: browseRoot,
        isDir: true,
        isRoot: true,
      });
    },
    [browseRoot],
  );

  const closeCtxMenu = useCallback(() => setCtxMenu(null), []);

  const openInSystemFolder = useCallback(
    async (event: React.MouseEvent, path: string) => {
      event.preventDefault();
      event.stopPropagation();
      setCtxMenu(null);

      try {
        await invoke("open_in_system_file_manager", { path, projectPath: browseRoot });
      } catch (error) {
        console.error("Failed to open file in system folder", error);
        showToast(t("file.failedOpenSystemFolder", { error: String(error) }));
      }
    },
    [browseRoot, showToast, t],
  );

  const copyPath = useCallback(async (event: React.MouseEvent, path: string, withAt: boolean) => {
    event.preventDefault();
    event.stopPropagation();

    try {
      await writeClipboardText(withAt ? `@${path}` : path);
    } catch (error) {
      console.error("Failed to copy file path", error);
    } finally {
      setCtxMenu(null);
    }
  }, []);

  const { safeInvoke, isCancelled } = useCancellableInvoke();
  const nodesRef = useRef<TreeNode[]>([]);
  const refreshIdRef = useRef(0);
  // 已注册到后端 fs_watcher 的目录集合(项目根 + 可见的已展开目录)。
  const watchedRef = useRef<Set<string>>(new Set());
  // 各目录在途的 watch_dir 调用。unwatch 必须排在它之后发出,保证后端引用计数
  // 严格按「先 +1 后 -1」配对——否则 watch 未落地时 unwatch 先到会空扣,
  // 随后落地的 watch 变成泄漏,或反过来把其他实例的计数打到 0。
  const pendingWatchRef = useRef<Map<string, Promise<unknown>>>(new Map());
  // 后端 watcher 不可用(平台不支持等)时置 true,回退到固定间隔轮询。
  const [watcherFailed, setWatcherFailed] = useState(false);

  useEffect(() => {
    nodesRef.current = nodes;
  }, [nodes]);

  // 文件名 + 类型两个条件都空时不算搜索，面板照常显示文件树。
  const search = useFileSearch(browseRoot, (result) => onFileSelect(result.path, result.name));
  const clearSearchRef = useRef(search.clear);
  clearSearchRef.current = search.clear;

  const readEntries = useCallback(
    (path: string) =>
      safeInvoke<FsEntry[]>("read_dir_entries", { path, projectPath: browseRoot }),
    [browseRoot, safeInvoke],
  );

  const refresh = useCallback(
    async (showLoading = false) => {
      const refreshId = refreshIdRef.current + 1;
      refreshIdRef.current = refreshId;
      if (showLoading) setLoading(true);

      try {
        const nextNodes = await loadTreeNodes(browseRoot, nodesRef.current, readEntries);
        if (nextNodes === null || refreshId !== refreshIdRef.current) return;
        if (nextNodes !== nodesRef.current) {
          setNodes(nextNodes);
        }
        setLoading(false);
      } catch {
        if (!isCancelled() && refreshId === refreshIdRef.current) {
          setLoading(false);
        }
      }
    },
    [isCancelled, browseRoot, readEntries],
  );

  /**
   * 定点刷新单个目录(fs-changed 事件驱动)。fetch 在外、合并放进 setNodes 的
   * 函数式更新里,保证合并基于最新 state,不会覆盖 await 期间的展开/折叠操作。
   */
  const refreshDir = useCallback(
    async (dirPath: string) => {
      // 事件目录可能已经不在树里(刚被删除,或该层从未加载过):向上回退到最近的
      // 已存在层级整层重拉,而不是空跑一次读目录。
      let target = dirPath;
      while (target !== browseRoot && !findNode(nodesRef.current, target)) {
        const parent = parentPathOf(target);
        if (parent === target) return;
        target = parent;
      }
      try {
        const entries = await readEntries(target);
        if (entries === null || isCancelled()) return;
        if (target === browseRoot) {
          setNodes((prev) => mergeDirLevel(entries, prev));
          return;
        }
        setNodes((prev) =>
          updateNode(prev, target, (node) => {
            if (!node.children) return node;
            const merged = mergeDirLevel(entries, node.children);
            return merged === node.children ? node : { ...node, children: merged };
          }),
        );
      } catch {
        // 目录可能刚被删除;父目录的 fs-changed 会把它从树里移除。
      }
    },
    [isCancelled, browseRoot, readEntries],
  );

  useEffect(() => {
    if (!active) return;
    void refresh(true);
  }, [active, browseRoot, refresh]);

  // 切到「文件」面板（本组件重新 mount）或切换当前会话时：自动定位到该会话的工作目录与修改文件所在目录。
  // 只在本 effect 触发时定位一次；同一会话内用户手动在树里浏览/折叠不会被打断，也绝不自动打开文件顶掉会话。
  useEffect(() => {
    if (!active) return;
    if (!sessionContext) {
      setBrowseRoot(normalizeFsPath(projectPath));
      setLocateFiles([]);
      setRelatedDirs([]);
      setRelatedDirCounts({});
      setPrimaryDir(null);
      setLocateNote(null);
      setSelectedPath(null);
      return;
    }

    const seq = ++locateSeqRef.current;
    const isStale = () => seq !== locateSeqRef.current;
    const projectRootNorm = normalizeFsPath(projectPath);
    setLocateFiles([]);
    setRelatedDirs([]);
    setRelatedDirCounts({});
    setPrimaryDir(null);
    setSelectedPath(null);
    setLocateNote("正在定位当前会话目录…");
    setPendingScrollPath(null);
    clearSearchRef.current();

    const readDirForRoot = async (dir: string, root: string): Promise<FsEntry[] | null> => {
      try {
        return await invoke<FsEntry[]>("read_dir_entries", { path: dir, projectPath: root });
      } catch {
        return null;
      }
    };

    const fetchSessionFiles = async (): Promise<string[]> => {
      if (!sessionContext.sessionPath) return [];
      try {
        const res = await invoke<string[]>("session_modified_files", {
          sessionPath: sessionContext.sessionPath,
          sessionCwd: sessionContext.workDir || null,
          projectPath,
        });
        return Array.isArray(res) ? res : [];
      } catch {
        return [];
      }
    };

    const buildPlanForRoot = async (root: string, sessionFiles: string[]): Promise<SessionLocatePlan> => {
      let plan = computeLocatePlan(root, sessionFiles);
      if (plan.modifiedFiles.length === 0) {
        // 会话 JSONL 未找到写文件记录（例如纯终端会话或用 bash 写文件）时，兜底读该目录的 git 未提交改动
        try {
          const gs = await invoke<Array<{ path: string }>>("git_status", { projectPath: root });
          const abs = (gs ?? []).map((c) =>
            isAbsoluteFsPath(c.path) ? c.path : joinPath(root, c.path),
          );
          plan = computeLocatePlan(root, abs);
        } catch {
          // 非 git 目录或无改动就定位到会话工作目录本身
        }
      }
      return plan;
    };

    const loadRootTree = async (root: string, plan: SessionLocatePlan) => {
      const entriesByDir = new Map<string, FsEntry[]>();
      const rootEntries = await readDirForRoot(root, root);
      if (rootEntries !== null) entriesByDir.set(root, rootEntries);
      await Promise.all(
        plan.expandDirs.map(async (dir) => {
          const entries = await readDirForRoot(dir, root);
          if (entries !== null) entriesByDir.set(dir, entries);
        }),
      );
      return { rootEntries, entriesByDir };
    };

    void (async () => {
      const sessionFiles = await fetchSessionFiles();
      if (isStale()) return;
      let root = chooseBrowseRootAfterFiles(sessionContext, projectRootNorm, sessionFiles);
      let plan = await buildPlanForRoot(root, sessionFiles);
      if (isStale()) return;
      let tree = await loadRootTree(root, plan);

      // worktree 目录已被清理/合并删除导致读不到根目录时，回退项目根目录再定位一次
      if (tree.rootEntries === null && root !== projectRootNorm) {
        root = projectRootNorm;
        plan = await buildPlanForRoot(root, sessionFiles);
        if (isStale()) return;
        tree = await loadRootTree(root, plan);
      }
      if (isStale()) return;

      setBrowseRoot(root);
      if (tree.rootEntries !== null) {
        refreshIdRef.current += 1; // 让常规 refresh 的过期响应作废，不覆盖刚展开的自动定位结构
        const entriesByDir = tree.entriesByDir;
        const rootEntries = tree.rootEntries;
        setNodes((prev) =>
          applyExpandedDirs(buildDirNodesFromEntries(rootEntries, prev), entriesByDir),
        );
      }
      setLoading(false);
      const selectedDir = plan.primaryDir && plan.primaryDir !== root ? plan.primaryDir : null;
      setSelectedPath(selectedDir);
      setLocateFiles(plan.modifiedFiles);
      setRelatedDirs(plan.relatedDirs);
      setRelatedDirCounts(plan.relatedDirCounts);
      setPrimaryDir(plan.primaryDir);
      setLocateNote(
        plan.primaryDir
          ? `已定位最相关目录 · 共 ${plan.relatedDirs.length} 个关联目录、${plan.modifiedFiles.length} 个文件（带色标为关联目录）`
          : "已定位到会话工作目录（暂未检测到已修改文件）",
      );
      if (selectedDir) {
        setPendingScrollPath(selectedDir);
      } else {
        if (scrollRef.current) scrollRef.current.scrollTop = 0;
        setScrollTop(0);
      }
    })();

    return () => {
      locateSeqRef.current += 1;
    };
  }, [sessionContext, projectPath, active]);

  // 把 watch 集合同步为「项目根 + 可见的已展开目录」:展开即挂 watch,折叠/
  // 删除/面板隐藏即摘除。后端按引用计数容忍多实例重复注册。
  useEffect(() => {
    const targets = active ? collectWatchTargets(nodes, browseRoot) : new Set<string>();
    const watched = watchedRef.current;
    const pending = pendingWatchRef.current;
    for (const dir of targets) {
      if (watched.has(dir)) continue;
      watched.add(dir);
      const request = invoke<boolean>("watch_dir", { path: dir, projectPath: browseRoot })
        .then((ok) => {
          if (!ok && watchedRef.current.has(dir)) setWatcherFailed(true);
        })
        .catch(() => {
          // invoke 本身失败(路径校验等):摘除后待下一次树更新重试。
          watchedRef.current.delete(dir);
        })
        .finally(() => {
          if (pending.get(dir) === request) pending.delete(dir);
        });
      pending.set(dir, request);
    }
    for (const dir of [...watched]) {
      if (targets.has(dir)) continue;
      watched.delete(dir);
      const inflight = pending.get(dir) ?? Promise.resolve();
      void inflight.then(() => invoke("unwatch_dir", { path: dir })).catch(() => {});
    }
  }, [active, nodes, browseRoot]);

  // 卸载时摘除全部 watch,避免后端残留引用计数。
  useEffect(() => {
    const watched = watchedRef.current;
    const pending = pendingWatchRef.current;
    return () => {
      for (const dir of watched) {
        const inflight = pending.get(dir) ?? Promise.resolve();
        void inflight.then(() => invoke("unwatch_dir", { path: dir })).catch(() => {});
      }
      watched.clear();
    };
  }, []);

  useEffect(() => {
    if (!active) return;
    const unlistenPromise = listen<{ dir: string }>(FS_CHANGED_EVENT, (event) => {
      // 事件是全局广播;只处理本实例 watch 的目录(其他项目的实例各自过滤)。
      if (!watchedRef.current.has(event.payload.dir)) return;
      void refreshDir(event.payload.dir);
    });
    return () => {
      void unlistenPromise.then((unlisten) => unlisten());
    };
  }, [active, refreshDir]);

  useEffect(() => {
    if (!active) return;

    const handleVisibilityRefresh = () => {
      if (document.visibilityState !== "visible") return;
      void refresh();
    };

    // 事件驱动为主;固定间隔轮询仅在后端 watcher 不可用时兜底。
    const timer = watcherFailed
      ? window.setInterval(() => {
          if (document.visibilityState !== "visible") return;
          void refresh();
        }, FALLBACK_REFRESH_MS)
      : null;

    window.addEventListener("focus", handleVisibilityRefresh);
    document.addEventListener("visibilitychange", handleVisibilityRefresh);

    return () => {
      if (timer !== null) window.clearInterval(timer);
      window.removeEventListener("focus", handleVisibilityRefresh);
      document.removeEventListener("visibilitychange", handleVisibilityRefresh);
    };
  }, [active, refresh, watcherFailed]);

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    setViewportHeight(el.clientHeight);
    const ro = new ResizeObserver(() => setViewportHeight(el.clientHeight));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const flat = useMemo(
    () => flattenVisible(nodes, browseRoot, creating),
    [nodes, browseRoot, creating],
  );

  // 定位目标渲染进 flat 列表后滚动到可视区域（只滚树，不打开文件、不打断主区会话）
  useEffect(() => {
    if (!pendingScrollPath) return;
    const idx = flat.findIndex((r) => r.kind === "node" && r.node.path === pendingScrollPath);
    const el = scrollRef.current;
    if (el && idx >= 0) {
      const nextTop = Math.max(0, idx * ROW_HEIGHT - Math.max(32, el.clientHeight / 3));
      el.scrollTop = nextTop;
      setScrollTop(nextTop);
    }
    setPendingScrollPath(null);
  }, [pendingScrollPath, flat]);

  // 树内补展开指定目录链并滚动到目标（只操作目录树，不影响主区视图）
  const expandAndScrollInTree = useCallback(
    async (targetPath: string, dirsToExpand: string[]) => {
      if (targetPath === browseRoot) {
        if (scrollRef.current) scrollRef.current.scrollTop = 0;
        setScrollTop(0);
        return;
      }
      const missingDirs = dirsToExpand.filter(
        (d) => !findNode(nodesRef.current, d)?.expanded,
      );
      const entriesByDir = new Map<string, FsEntry[]>();
      await Promise.all(
        missingDirs.map(async (dir) => {
          try {
            const entries = await invoke<FsEntry[]>("read_dir_entries", {
              path: dir,
              projectPath: browseRoot,
            });
            entriesByDir.set(dir, entries);
          } catch {
            // 目录可能刚被删；忽略该层即可
          }
        }),
      );
      if (entriesByDir.size > 0) {
        setNodes((prev) => applyExpandedDirs(prev, entriesByDir));
      }
      setPendingScrollPath(targetPath);
    },
    [browseRoot],
  );

  // 点顶部改动文件芯片：展开它的祖先目录、在树里滚动到它，并在主区打开该文件（用户主动点击文件）
  const handleLocateChipClick = useCallback(
    (filePath: string) => {
      setSelectedPath(filePath);
      onFileSelect(filePath, baseNameOf(filePath));
      void expandAndScrollInTree(filePath, dirChainUnderRoot(browseRoot, filePath, false));
    },
    [browseRoot, expandAndScrollInTree, onFileSelect],
  );

  // 点顶部关联文件夹芯片：只展开并定位该文件夹（连它的内容一起展开），绝不调 onFileSelect 顶掉主区会话
  const handleRelatedDirChipClick = useCallback(
    (dirPath: string) => {
      setSelectedPath(dirPath);
      void expandAndScrollInTree(dirPath, dirChainUnderRoot(browseRoot, dirPath, true));
    },
    [browseRoot, expandAndScrollInTree],
  );

  // The create-input row is rendered outside the virtualized slice (see render block) so its
  // DOM node remains mounted even when scrolled out of view — otherwise the input ref would
  // race with focus/scroll on long trees. We still need its index from `flat` to position it.
  const creatingPlacement = useMemo(() => {
    if (!creating) return null;
    const idx = flat.findIndex((r) => r.kind === "input");
    if (idx < 0) return null;
    const row = flat[idx];
    if (row.kind !== "input") return null;
    return { index: idx, depth: row.depth, kind: row.createKind };
  }, [flat, creating]);

  const OVERSCAN = 5;
  const startIdx = Math.max(0, Math.floor(scrollTop / ROW_HEIGHT) - OVERSCAN);
  const endIdx = Math.min(
    flat.length - 1,
    Math.ceil((scrollTop + viewportHeight) / ROW_HEIGHT) + OVERSCAN,
  );

  const handleToggle = useCallback(
    (dirPath: string) => {
      if (suppressClickPathRef.current === dirPath) return;

      // Invalidate any in-flight auto-refresh: it captured a snapshot before this
      // toggle and would otherwise apply that stale tree, collapsing the folder the
      // user just expanded (issue #194).
      refreshIdRef.current += 1;

      const current = findNode(nodesRef.current, dirPath);
      const shouldExpand = !current?.expanded;

      setNodes((prev) =>
        updateNode(prev, dirPath, (node) => {
          const nextChildren = shouldExpand ? (node.children ?? []) : node.children;
          if (node.expanded === shouldExpand && node.children === nextChildren) {
            return node;
          }
          return { ...node, expanded: shouldExpand, children: nextChildren };
        }),
      );

      if (!shouldExpand) return;

      void (async () => {
        const currentChildren = findNode(nodesRef.current, dirPath)?.children ?? [];
        const nextChildren = await loadTreeNodes(dirPath, currentChildren, readEntries);
        if (nextChildren === null) return;
        setNodes((prev) =>
          updateNode(prev, dirPath, (node) =>
            node.children === nextChildren ? node : { ...node, children: nextChildren },
          ),
        );
      })();
    },
    [readEntries],
  );

  const handleSelect = useCallback(
    (node: TreeNode) => {
      if (suppressClickPathRef.current === node.path) return;
      setSelectedPath(node.path);
      onFileSelect(node.path, node.name);
    },
    [onFileSelect],
  );

  const handlePointerDown = useCallback((event: ReactPointerEvent, node: TreeNode) => {
    if (event.button !== 0) return;

    // 极端情况下上一次会话未正常收尾(组件再次 mount 等),先兜底结束
    dragEndRef.current?.();

    pointerDragRef.current = {
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      paths: [node.path],
      dragging: false,
    };

    const endSession = () => {
      window.removeEventListener("pointermove", handlePointerMove, true);
      window.removeEventListener("pointerup", handlePointerUp, true);
      window.removeEventListener("pointercancel", handlePointerCancel, true);
      if (dragPreviewFrameRef.current !== null) {
        window.cancelAnimationFrame(dragPreviewFrameRef.current);
        dragPreviewFrameRef.current = null;
      }
      pendingDragPreviewPointRef.current = null;
      pointerDragRef.current = null;
      setDragPreview(null);
      dragEndRef.current = null;
    };
    dragEndRef.current = endSession;

    const schedulePreviewMove = (x: number, y: number) => {
      pendingDragPreviewPointRef.current = { x, y };
      if (dragPreviewFrameRef.current !== null) return;
      dragPreviewFrameRef.current = window.requestAnimationFrame(() => {
        dragPreviewFrameRef.current = null;
        const point = pendingDragPreviewPointRef.current;
        pendingDragPreviewPointRef.current = null;
        if (!point) return;
        setDragPreview((prev) =>
          prev
            ? {
                ...prev,
                x: point.x,
                y: point.y,
              }
            : prev,
        );
      });
    };

    const finishDrag = (type: "drop" | "cancel", x: number, y: number) => {
      const drag = pointerDragRef.current;
      const wasDragging = !!drag?.dragging;
      const dragPaths = drag?.paths ?? [node.path];
      endSession();
      if (!wasDragging) return;
      if (type === "drop") {
        dispatchFileTreePointerDrag({ type, paths: dragPaths, x, y });
      }
      suppressClickPathRef.current = node.path;
      window.setTimeout(() => {
        if (suppressClickPathRef.current === node.path) {
          suppressClickPathRef.current = null;
        }
      }, 100);
    };

    function handlePointerMove(moveEvent: PointerEvent) {
      const drag = pointerDragRef.current;
      if (!drag || drag.pointerId !== moveEvent.pointerId) return;
      const dx = moveEvent.clientX - drag.startX;
      const dy = moveEvent.clientY - drag.startY;
      if (!drag.dragging && Math.hypot(dx, dy) < 5) return;
      if (!drag.dragging) {
        drag.dragging = true;
        setDragPreview({
          x: moveEvent.clientX,
          y: moveEvent.clientY,
          name: node.name,
          path: node.path,
          isDir: node.is_dir,
          extension: node.extension,
          isGitignored: node.is_gitignored,
        });
      }
      moveEvent.preventDefault();
      schedulePreviewMove(moveEvent.clientX, moveEvent.clientY);
    }

    function handlePointerUp(upEvent: PointerEvent) {
      const drag = pointerDragRef.current;
      if (!drag || drag.pointerId !== upEvent.pointerId) return;
      if (drag.dragging) {
        upEvent.preventDefault();
      }
      finishDrag("drop", upEvent.clientX, upEvent.clientY);
    }

    function handlePointerCancel(cancelEvent: PointerEvent) {
      const drag = pointerDragRef.current;
      if (!drag || drag.pointerId !== cancelEvent.pointerId) return;
      finishDrag("cancel", cancelEvent.clientX, cancelEvent.clientY);
    }

    window.addEventListener("pointermove", handlePointerMove, true);
    window.addEventListener("pointerup", handlePointerUp, true);
    window.addEventListener("pointercancel", handlePointerCancel, true);
  }, []);

  useEffect(() => {
    return () => {
      dragEndRef.current?.();
    };
  }, []);

  const ensureExpanded = useCallback(
    (dirPath: string) => {
      if (dirPath === browseRoot) return;
      const current = findNode(nodesRef.current, dirPath);
      if (!current?.expanded) {
        handleToggle(dirPath);
      }
    },
    [handleToggle, browseRoot],
  );

  const startCreate = useCallback(
    (kind: CreateKind) => {
      if (!ctxMenu) return;
      let parentPath: string;
      if (ctxMenu.isRoot) {
        parentPath = browseRoot;
      } else if (ctxMenu.isDir) {
        parentPath = ctxMenu.path;
        ensureExpanded(parentPath);
      } else {
        parentPath = parentPathOf(ctxMenu.path);
      }
      setCtxMenu(null);
      setCreatingValue("");
      setCreating({ parentPath, kind });
    },
    [ctxMenu, ensureExpanded, browseRoot],
  );

  const cancelCreate = useCallback(() => {
    setCreating(null);
    setCreatingValue("");
  }, []);

  const commitCreate = useCallback(async () => {
    if (!creating) return;
    if (commitInFlightRef.current) return;
    const name = creatingValue.trim();
    if (!name) {
      cancelCreate();
      return;
    }
    if (name.includes("/") || name.includes("\\")) {
      showToast(t("file.createFailed", { error: "Invalid file name" }));
      return;
    }
    commitInFlightRef.current = true;
    const fullPath = joinPath(creating.parentPath, name);
    const kind = creating.kind;
    const parentPath = creating.parentPath;
    try {
      if (kind === "file") {
        await safeInvoke("create_file", { path: fullPath, projectPath: browseRoot });
      } else {
        await safeInvoke("create_directory", { path: fullPath, projectPath: browseRoot });
      }
      if (isCancelled()) return;
      setCreating(null);
      setCreatingValue("");
      if (parentPath !== browseRoot) {
        ensureExpanded(parentPath);
      }
      await refresh();
      if (isCancelled()) return;
      setSelectedPath(fullPath);
      if (kind === "file") {
        onFileSelect(fullPath, name);
      }
    } catch (error) {
      if (!isCancelled()) {
        showToast(t("file.createFailed", { error: String(error) }));
      }
    } finally {
      commitInFlightRef.current = false;
    }
  }, [
    cancelCreate,
    creating,
    creatingValue,
    ensureExpanded,
    isCancelled,
    onFileSelect,
    browseRoot,
    refresh,
    safeInvoke,
    showToast,
    t,
  ]);

  useEffect(() => {
    if (!creating || !creatingPlacement) return;
    const el = scrollRef.current;
    if (!el) return;
    const rowTop = creatingPlacement.index * ROW_HEIGHT;
    const rowBottom = rowTop + ROW_HEIGHT;
    if (rowTop < el.scrollTop || rowBottom > el.scrollTop + el.clientHeight) {
      const targetTop = Math.max(0, rowTop - el.clientHeight / 2 + ROW_HEIGHT);
      el.scrollTo({ top: targetTop, behavior: "auto" });
    }
  }, [creating, creatingPlacement]);

  useEffect(() => {
    if (creating && inputRef.current) {
      inputRef.current.focus();
      inputRef.current.select();
    }
  }, [creating]);

  const handleDelete = useCallback(async () => {
    if (!ctxMenu || ctxMenu.isRoot) return;
    if (deleteInFlightRef.current) return;
    const targetPath = ctxMenu.path;
    const isDir = ctxMenu.isDir;
    const idx = Math.max(targetPath.lastIndexOf("/"), targetPath.lastIndexOf("\\"));
    const name = idx >= 0 ? targetPath.slice(idx + 1) : targetPath;
    setCtxMenu(null);

    const ok = await confirm(
      t(isDir ? "file.confirmDeleteFolder" : "file.confirmDeleteFile", { name }),
      {
        title: t("file.confirmDeleteTitle", { name }),
        kind: "warning",
        okLabel: t("file.delete"),
      },
    );
    if (!ok) return;

    deleteInFlightRef.current = true;
    try {
      await safeInvoke("delete_path", { path: targetPath, projectPath: browseRoot });
      if (isCancelled()) return;
      const sep = pathSeparator(targetPath);
      const descendantPrefix = targetPath + sep;
      setSelectedPath((prev) => {
        if (!prev) return prev;
        if (prev === targetPath) return null;
        if (prev.startsWith(descendantPrefix)) return null;
        return prev;
      });
      await refresh();
    } catch (error) {
      if (!isCancelled()) {
        showToast(t("file.deleteFailed", { error: String(error) }));
      }
    } finally {
      deleteInFlightRef.current = false;
    }
  }, [ctxMenu, isCancelled, browseRoot, refresh, safeInvoke, showToast, t]);

  return (
    <div style={{ ...s.fileExplorerRoot, width }}>
      {dragPreview && (
        <div
          style={{
            ...s.fileTreeDragPreview,
            left: dragPreview.x,
            top: dragPreview.y,
          }}
        >
          <FileIcon
            name={dragPreview.name}
            ext={dragPreview.extension}
            isDir={dragPreview.isDir}
            expanded={dragPreview.isDir}
            isGitignored={dragPreview.isGitignored}
          />
          <span style={s.fileTreeDragPreviewLabel}>{dragPreview.name}</span>
        </div>
      )}
      {ctxMenu && (
        <FileExplorerContextMenu
          ctxMenu={ctxMenu}
          onClose={closeCtxMenu}
          onNewFile={() => startCreate("file")}
          onNewFolder={() => startCreate("folder")}
          onDelete={() => void handleDelete()}
          onOpenInSystem={(event, path) => void openInSystemFolder(event, path)}
          onCopyPath={(event, path, withAt) => void copyPath(event, path, withAt)}
        />
      )}
      {/* Header + search */}
      <div style={s.fileExplorerTopBar}>
        <div style={s.fileExplorerHeader}>
          <span style={s.fileExplorerHeaderTitle}>{t("file.files")}</span>
          <button
            style={s.fileExplorerIconButton}
            onClick={() => void refresh()}
            title={t("common.refresh")}
            aria-label={t("common.refresh")}
            onMouseEnter={(e) => setIconButtonHoverStyle(e.currentTarget, true)}
            onMouseLeave={(e) => setIconButtonHoverStyle(e.currentTarget, false)}
          >
            <RotateCcw size={13} />
          </button>
        </div>
        <FileSearchBar search={search} />
      </div>
      {search.searchActive ? (
        <div style={s.fileSearchResults}>
          <FileSearchResults
            search={search}
            onOpen={(result) => onFileSelect(result.path, result.name)}
          />
        </div>
      ) : (
        <>
        {/* Project root label */}
        <div style={s.fileExplorerRootLabel}>
          <span style={s.fileExplorerRootIcon} />
          {browseRoot !== normalizeFsPath(projectPath) ? `${projectName} · ${baseNameOf(browseRoot)}` : projectName}
        </div>
        {sessionContext && (locateNote || browseRoot !== normalizeFsPath(projectPath) || locateFiles.length > 0 || relatedDirs.length > 0) && (
          <div className="file-session-locate-box" data-testid="file-session-locate-box">
            <div className="file-session-locate-row">
              <span
                className="file-session-locate-note"
                title={primaryDir ? `主定位目录：${primaryDir}\n浏览根：${browseRoot}${locateNote ? `\n${locateNote}` : ""}` : `${browseRoot}${locateNote ? ` · ${locateNote}` : ""}`}
              >
                {locateNote ?? "当前会话目录"}
              </span>
              {browseRoot !== normalizeFsPath(projectPath) && (
                <button
                  type="button"
                  className="file-session-locate-root-btn"
                  data-testid="file-locate-project-root-btn"
                  onClick={() => {
                    refreshIdRef.current += 1;
                    const nextRoot = normalizeFsPath(projectPath);
                    setBrowseRoot(nextRoot);
                    setSelectedPath(primaryDir && primaryDir !== nextRoot && isPathWithinRoot(nextRoot, primaryDir) ? primaryDir : null);
                    setPendingScrollPath(null);
                    setLocateNote("已切回项目根目录（彩色角标仍为本会话关联目录）");
                    setScrollTop(0);
                    if (scrollRef.current) scrollRef.current.scrollTop = 0;
                  }}
                >
                  项目根目录
                </button>
              )}
            </div>
            {relatedDirs.filter((d) => isPathWithinRoot(browseRoot, d)).length > 0 && (
              <div className="file-session-chip-row" data-testid="session-related-dir-chip-row">
                {relatedDirs
                  .filter((d) => isPathWithinRoot(browseRoot, d))
                  .slice(0, 5)
                  .map((d) => (
                    <button
                      key={d}
                      type="button"
                      className="file-session-chip file-session-dir-chip"
                      data-primary={d === primaryDir ? "true" : "false"}
                      data-testid="session-related-dir-chip"
                      data-path={d}
                      data-count={relatedDirCounts[d] ?? 0}
                      title={`在树里展开并定位关联文件夹（本会话改 ${relatedDirCounts[d] ?? 0} 个文件，不会切换主区会话）：${d}`}
                      onClick={() => handleRelatedDirChipClick(d)}
                    >
                      <Folder size={10} aria-hidden className="file-session-chip-more" />
                      <span>{d === browseRoot ? "根目录" : relativePathWithin(browseRoot, d)}</span>
                      <span className="file-session-dir-chip-count">{relatedDirCounts[d] ?? 0}</span>
                    </button>
                  ))}
                {relatedDirs.filter((d) => isPathWithinRoot(browseRoot, d)).length > 5 && (
                  <span className="file-session-chip-more">
                    +{relatedDirs.filter((d) => isPathWithinRoot(browseRoot, d)).length - 5}
                  </span>
                )}
              </div>
            )}
            {locateFiles.filter((fp) => isPathWithinRoot(browseRoot, fp)).length > 0 && (
              <div className="file-session-chip-row">
                {locateFiles
                  .filter((fp) => isPathWithinRoot(browseRoot, fp))
                  .slice(0, 5)
                  .map((fp) => (
                    <button
                      key={fp}
                      type="button"
                      className="file-session-chip"
                      data-testid="session-changed-file-chip"
                      data-path={fp}
                      title={`定位并查看该会话修改的文件：${fp}`}
                      onClick={() => handleLocateChipClick(fp)}
                    >
                      {relativePathWithin(browseRoot, fp)}
                    </button>
                  ))}
                {locateFiles.filter((fp) => isPathWithinRoot(browseRoot, fp)).length > 5 && (
                  <span className="file-session-chip-more" data-testid="session-changed-file-more">
                    +{locateFiles.filter((fp) => isPathWithinRoot(browseRoot, fp)).length - 5}
                  </span>
                )}
              </div>
            )}
          </div>
        )}
        {/* Tree */}
        <div
          ref={scrollRef}
          onScroll={(e) => setScrollTop(e.currentTarget.scrollTop)}
          onContextMenu={handleEmptyContextMenu}
          style={s.fileExplorerTreeScroll}
        >
          {loading ? (
            <div onContextMenu={handleEmptyContextMenu} style={s.fileExplorerEmpty}>
              {t("common.loading")}
            </div>
          ) : flat.length === 0 ? (
            <div onContextMenu={handleEmptyContextMenu} style={s.fileExplorerEmpty}>
              {t("file.emptyDirectory")}
            </div>
          ) : (
            <div
              style={{ position: "relative", height: flat.length * ROW_HEIGHT + 12 }}
              onContextMenu={handleEmptyContextMenu}
            >
              {flat.slice(startIdx, endIdx + 1).map((row, i) => {
                if (row.kind === "input") return null;
                const top = (startIdx + i) * ROW_HEIGHT + 2;
                return (
                  <div key={row.node.path} style={{ ...s.fileExplorerVirtualRow, top }}>
                    <TreeItem
                      node={row.node}
                      depth={row.depth}
                      selectedPath={selectedPath}
                      contextPath={ctxMenu?.path ?? null}
                      draggingPath={dragPreview?.path ?? null}
                      relatedDirCounts={relatedDirCounts}
                      primaryDirPath={primaryDir}
                      onSelect={handleSelect}
                      onToggle={handleToggle}
                      onContextMenu={handleContextMenu}
                      onPointerDown={handlePointerDown}
                    />
                  </div>
                );
              })}
              {creating && creatingPlacement && (
                <div
                  key="__create_row__"
                  style={{
                    ...s.fileExplorerVirtualRow,
                    top: creatingPlacement.index * ROW_HEIGHT + 2,
                  }}
                >
                  <CreateInputRow
                    depth={creatingPlacement.depth}
                    kind={creatingPlacement.kind}
                    value={creatingValue}
                    onChange={setCreatingValue}
                    onCommit={() => {
                      void commitCreate();
                    }}
                    onCancel={cancelCreate}
                    inputRef={inputRef}
                  />
                </div>
              )}
            </div>
          )}
        </div>
        </>
      )}
    </div>
  );
}
