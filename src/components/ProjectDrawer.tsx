import { useCallback, useState, useEffect, useMemo, useRef } from "react";
import type React from "react";
import type { Project, ProjectAvatarStyle, Task } from "../types";
import type { AttentionSeenMap } from "../attentionSeen";
import { ProjectAvatar } from "./ProjectAvatar";
import { useI18n } from "../i18n";
import { Moon, PanelLeftClose, PanelLeftOpen, Settings, Sun } from "lucide-react";
import { load, save } from "../utils";
import { AppSettingsDialog } from "./AppSettingsDialog";
import type {
  FontFamily,
  TaskDisplayWindow,
  TerminalFontSize,
  TerminalScrollback,
  ThemeVariant,
} from "../types";
import type { ProjectRenameResult } from "../projectName";
import { DRAWER_ROW_PADDING_TOP, DRAWER_ROW_STRIDE } from "../styles/rail-drag";
import { Search, Plus } from "lucide-react";
import fenliuLogoUrl from "../assets/fenliu-logo.svg";
import { APP_BRAND_EN, APP_BRAND_NAME, APP_BRAND_ZH } from "../constants/brand";
import { projectMatchesRailSearch } from "./project-rail/search";
import {
  EMPTY_PROJECT_ACTIVITY,
  buildProjectActivityMap,
  getProjectActivity,
} from "./project-rail/activity";
import { AttentionIndicator, RailItem, type RailItemPanel } from "./project-rail/RailItem";
import {
  RAIL_DRAG_THRESHOLD_PX,
  RAIL_SUPPRESS_CLICK_MS,
  type DragOrigin,
  type DragViz,
  computeRailDropIndex,
  getRailItemTranslateY,
} from "./project-rail/drag";

export { projectMatchesRailSearch } from "./project-rail/search";

/** 项目栏（最左那条项目列表）的收起状态。 */
const RAIL_COLLAPSED_KEY = "nezha:rail-collapsed";

export function ProjectDrawer({
  projects,
  allTasks,
  attentionSeen,
  activeProjectId,
  attentionBadge = true,
  onSwitch,
  onCommitProjectOrder,
  onOpen,
  onUpdateProjectAvatar,
  onDelete,
  onRenameProject,
  themeVariant,
  onToggleTheme,
  terminalFontSize,
  onTerminalFontSizeChange,
  taskDisplayWindow,
  onTaskDisplayWindowChange,
  onAttentionBadgeChange,
  terminalScrollback,
  onTerminalScrollbackChange,
  uiFontFamily,
  onUiFontFamilyChange,
  monoFontFamily,
  onMonoFontFamilyChange,
}: {
  projects: Project[];
  allTasks: Task[];
  /** 项目小标的已读时间戳：晚于它的等待事件才亮标（见 attentionSeen.ts） */
  attentionSeen: AttentionSeenMap;
  activeProjectId: string;
  attentionBadge?: boolean;
  onSwitch: (project: Project) => void;
  onCommitProjectOrder: (draggedId: string, beforeId: string | null, visibleIds: string[]) => void;
  onOpen: () => void;
  onUpdateProjectAvatar: (projectId: string, avatar: ProjectAvatarStyle | undefined) => void;
  onDelete: (projectId: string) => void;
  onRenameProject: (projectId: string, name: string) => Promise<ProjectRenameResult>;
  themeVariant: ThemeVariant;
  onToggleTheme: () => void;
  terminalFontSize: TerminalFontSize;
  onTerminalFontSizeChange: (size: TerminalFontSize) => void;
  taskDisplayWindow: TaskDisplayWindow;
  onTaskDisplayWindowChange: (window: TaskDisplayWindow) => void;
  onAttentionBadgeChange: (enabled: boolean) => void;
  terminalScrollback: TerminalScrollback;
  onTerminalScrollbackChange: (value: TerminalScrollback) => void;
  uiFontFamily: FontFamily;
  onUiFontFamilyChange: (family: FontFamily) => void;
  monoFontFamily: FontFamily;
  onMonoFontFamilyChange: (family: FontFamily) => void;
}) {
  const [query, setQuery] = useState("");
  const [showAppSettings, setShowAppSettings] = useState(false);
  // 右键菜单 / 外观编辑器:同一时刻只允许一个 rail 项打开,由这里统一持有。
  // 项目栏收起/展开：收起后只留一列头像（宽度让给终端），状态自己记在 localStorage。
  const [collapsed, setCollapsed] = useState(() => load(RAIL_COLLAPSED_KEY, false));
  const toggleCollapsed = useCallback(() => {
    setCollapsed((prev) => {
      save(RAIL_COLLAPSED_KEY, !prev);
      return !prev;
    });
  }, []);

  const [openPanel, setOpenPanel] = useState<{ projectId: string; panel: RailItemPanel } | null>(
    null,
  );
  const handlePanelChange = useCallback((projectId: string, panel: RailItemPanel | null) => {
    setOpenPanel((prev) => {
      if (panel) return { projectId, panel };
      return prev?.projectId === projectId ? null : prev;
    });
  }, []);
  // 抽屉列出全部项目（含被设为非常驻的，用图钉标记区分），再按搜索词过滤。
  const railProjects = useMemo(
    () => projects.filter((p) => projectMatchesRailSearch(p, query)),
    [projects, query],
  );
  const projectActivityById = useMemo(
    () => buildProjectActivityMap(allTasks, attentionSeen),
    [allTasks, attentionSeen],
  );

  // 拖拽相关:dragOrigin 一旦设置就开始监听 document 事件;dragViz 高频更新 dropIndex / preview
  // 位置驱动让位动画与浮层。pointerup 时只 commit 一次,projects state 不在拖动过程中变化。
  const railContainerRef = useRef<HTMLDivElement>(null);
  const [dragOrigin, setDragOrigin] = useState<DragOrigin | null>(null);
  const [dragViz, setDragViz] = useState<DragViz | null>(null);
  const dragVizRef = useRef<DragViz | null>(null);
  const pendingDragVizRef = useRef<DragViz | null>(null);
  const dragVizRafRef = useRef<number | null>(null);
  const dragMovedRef = useRef(false);
  const suppressClickUntilRef = useRef(0);
  const suppressClickProjectIdRef = useRef<string | null>(null);
  const suppressClickResetTimerRef = useRef<number | null>(null);
  const pointerStartRef = useRef<{ x: number; y: number } | null>(null);
  const activePointerIdRef = useRef<number | null>(null);
  const activePointerNodeRef = useRef<HTMLButtonElement | null>(null);

  const railProjectsRef = useRef(railProjects);
  useEffect(() => {
    railProjectsRef.current = railProjects;
  }, [railProjects]);

  useEffect(() => {
    return () => {
      if (suppressClickResetTimerRef.current !== null) {
        window.clearTimeout(suppressClickResetTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (!dragOrigin) return;

    function flushDragViz() {
      dragVizRafRef.current = null;
      const nextViz = pendingDragVizRef.current;
      pendingDragVizRef.current = null;
      if (nextViz) setDragViz(nextViz);
    }

    function scheduleDragViz(nextViz: DragViz) {
      dragVizRef.current = nextViz;
      pendingDragVizRef.current = nextViz;
      if (dragVizRafRef.current !== null) return;
      dragVizRafRef.current = requestAnimationFrame(flushDragViz);
    }

    function handleMove(event: PointerEvent) {
      const start = pointerStartRef.current;
      if (!start) return;

      if (!dragMovedRef.current) {
        const distance = Math.hypot(event.clientX - start.x, event.clientY - start.y);
        if (distance < RAIL_DRAG_THRESHOLD_PX) return;
        dragMovedRef.current = true;
      }

      const container = railContainerRef.current;
      if (!container || !dragOrigin) return;
      const rect = container.getBoundingClientRect();
      const visible = railProjectsRef.current;
      const draggedVisibleIdx = visible.findIndex((p) => p.id === dragOrigin.draggedId);
      const dropIndex = computeRailDropIndex(
        event.clientX,
        event.clientY,
        rect,
        visible.length,
        draggedVisibleIdx,
        DRAWER_ROW_STRIDE,
        DRAWER_ROW_PADDING_TOP,
      );

      const nextViz: DragViz = {
        dropIndex,
        previewX: event.clientX - dragOrigin.offsetX,
        previewY: event.clientY - dragOrigin.offsetY,
      };
      scheduleDragViz(nextViz);
    }

    // isAbort = pointercancel / blur:手势被外界打断(OS 接管、窗口失焦),按取消
    // 处理而不提交——被打断瞬间的 dropIndex 往往不是用户想要的落点。
    // click 派发语义也随之分叉:pointerup 后会有 click 派发,dragMovedRef 留给
    // click 守卫读完再清;pointercancel / blur 不会派发 click,如果不在此时清,
    // ref 会停在 true 上,下次键盘 Tab+Enter 派发的 synthetic click 会被静默吞掉。
    function handleEnd(isAbort: boolean) {
      const moved = dragMovedRef.current;
      const viz = dragVizRef.current;
      if (!isAbort && moved && viz && dragOrigin) {
        const visible = railProjectsRef.current;
        const draggedVisibleIdx = visible.findIndex((p) => p.id === dragOrigin.draggedId);
        const dropIdx = viz.dropIndex;
        const noop =
          draggedVisibleIdx === -1 ||
          dropIdx === draggedVisibleIdx ||
          dropIdx === draggedVisibleIdx + 1;
        if (!noop) {
          const beforeId = dropIdx < visible.length ? visible[dropIdx].id : null;
          onCommitProjectOrder(
            dragOrigin.draggedId,
            beforeId,
            visible.map((p) => p.id),
          );
        }
      }
      const pointerId = activePointerIdRef.current;
      const pointerNode = activePointerNodeRef.current;
      if (pointerId !== null && pointerNode?.hasPointerCapture(pointerId)) {
        pointerNode.releasePointerCapture(pointerId);
      }
      activePointerIdRef.current = null;
      activePointerNodeRef.current = null;
      pointerStartRef.current = null;
      pendingDragVizRef.current = null;
      if (dragVizRafRef.current !== null) {
        cancelAnimationFrame(dragVizRafRef.current);
        dragVizRafRef.current = null;
      }
      dragVizRef.current = null;
      setDragViz(null);
      setDragOrigin(null);
      if (isAbort || !moved || !dragOrigin) {
        dragMovedRef.current = false;
      } else {
        if (suppressClickResetTimerRef.current !== null) {
          window.clearTimeout(suppressClickResetTimerRef.current);
        }
        suppressClickUntilRef.current = performance.now() + RAIL_SUPPRESS_CLICK_MS;
        suppressClickProjectIdRef.current = dragOrigin.draggedId;
        suppressClickResetTimerRef.current = window.setTimeout(() => {
          dragMovedRef.current = false;
          suppressClickUntilRef.current = 0;
          suppressClickProjectIdRef.current = null;
          suppressClickResetTimerRef.current = null;
        }, RAIL_SUPPRESS_CLICK_MS);
      }
    }

    function handlePointerUp() {
      handleEnd(false);
    }
    function handleAbort() {
      handleEnd(true);
    }

    document.addEventListener("pointermove", handleMove);
    document.addEventListener("pointerup", handlePointerUp);
    document.addEventListener("pointercancel", handleAbort);
    window.addEventListener("blur", handleAbort);
    return () => {
      document.removeEventListener("pointermove", handleMove);
      document.removeEventListener("pointerup", handlePointerUp);
      document.removeEventListener("pointercancel", handleAbort);
      window.removeEventListener("blur", handleAbort);
      if (dragVizRafRef.current !== null) {
        cancelAnimationFrame(dragVizRafRef.current);
        dragVizRafRef.current = null;
      }
    };
  }, [dragOrigin, onCommitProjectOrder]);

  const handleRailItemPointerDown = useCallback(
    (project: Project, event: React.PointerEvent<HTMLButtonElement>) => {
      if (event.button !== 0) return;
      setOpenPanel(null);
      const node = event.currentTarget;
      const rect = node.getBoundingClientRect();
      node.setPointerCapture(event.pointerId);
      activePointerIdRef.current = event.pointerId;
      activePointerNodeRef.current = node;
      pointerStartRef.current = { x: event.clientX, y: event.clientY };
      dragMovedRef.current = false;
      // dragViz 不在 pointerdown 立即 set:纯 click 切项目走不到 handleMove 阈值,
      // 也不该触发浮层 mount / ProjectAvatar 实例化。延后到 handleMove 第一次
      // 跨过 RAIL_DRAG_THRESHOLD_PX 阈值时再初始化。
      setDragOrigin({
        draggedId: project.id,
        offsetX: event.clientX - rect.left,
        offsetY: event.clientY - rect.top,
      });
    },
    [],
  );

  const handleRailItemClick = useCallback(
    (project: Project) => {
      const shouldSuppressClick =
        dragMovedRef.current ||
        (project.id === suppressClickProjectIdRef.current &&
          performance.now() < suppressClickUntilRef.current);
      if (shouldSuppressClick) {
        dragMovedRef.current = false;
        suppressClickUntilRef.current = 0;
        suppressClickProjectIdRef.current = null;
        if (suppressClickResetTimerRef.current !== null) {
          window.clearTimeout(suppressClickResetTimerRef.current);
          suppressClickResetTimerRef.current = null;
        }
        return;
      }
      onSwitch(project);
      setOpenPanel(null);
    },
    [onSwitch],
  );

  const draggedVisibleIndex = dragOrigin
    ? railProjects.findIndex((p) => p.id === dragOrigin.draggedId)
    : -1;
  const draggedProject =
    dragOrigin && draggedVisibleIndex !== -1 ? railProjects[draggedVisibleIndex] : null;
  const draggedProjectActivity = draggedProject
    ? getProjectActivity(projectActivityById, draggedProject.id)
    : EMPTY_PROJECT_ACTIVITY;

  // 招手触发:记录每个项目上一次的待确认数量,数量增加(0→≥1 或 n→n+1)时给该项目
  // 递增一个 nonce,RailItem 据此播一次招手动画。首帧只做初始化播种,不为已有任务招手。
  const prevAttentionRef = useRef<Map<string, number>>(new Map());
  const seededRef = useRef(false);
  const [waveNonces, setWaveNonces] = useState<Map<string, number>>(new Map());

  useEffect(() => {
    const triggered: string[] = [];
    for (const p of railProjects) {
      const count = getProjectActivity(projectActivityById, p.id).attentionCount;
      const prev = prevAttentionRef.current.get(p.id) ?? 0;
      if (seededRef.current && count > prev) triggered.push(p.id);
      prevAttentionRef.current.set(p.id, count);
    }
    seededRef.current = true;
    if (triggered.length === 0) return;
    setWaveNonces((prev) => {
      const next = new Map(prev);
      for (const id of triggered) next.set(id, (next.get(id) ?? 0) + 1);
      return next;
    });
  }, [projectActivityById, railProjects]);

  // 尺寸常量注入 CSS 变量:拖拽落点计算(drag.ts)与布局共用同一来源,避免两边漂移。

  const draggedVisibleIdxForRender = draggedVisibleIndex;

  const previewVars =
    dragViz &&
    ({
      "--rail-preview-x": `${dragViz.previewX}px`,
      "--rail-preview-y": `${dragViz.previewY}px`,
    } as React.CSSProperties);

  const { t } = useI18n();
  const isDark = themeVariant === "dark" || themeVariant === "midnight";

  return (
    <div className="rail-drawer" data-collapsed={collapsed ? "true" : undefined}>
      <div className="rail-brand-header" data-testid="rail-brand-header" title={`${APP_BRAND_ZH}（${APP_BRAND_EN}）`}>
        <img className="rail-brand-logo" src={fenliuLogoUrl} alt={APP_BRAND_NAME} />
        <div className="rail-brand-text">
          <span className="rail-brand-name">{APP_BRAND_NAME}</span>
          <span className="rail-brand-en">{APP_BRAND_EN}</span>
        </div>
      </div>
      <div className="rail-drawer-header">
        <button type="button" className="rail-drawer-add" onClick={onOpen}>
          <Plus size={14} strokeWidth={2.4} />
          <span>{t("welcome.addProject")}</span>
        </button>
        <div className="rail-drawer-search">
          <Search size={13} strokeWidth={2} className="rail-drawer-search-icon" />
          <input
            autoFocus
            className="rail-drawer-search-input"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape" && query) setQuery("");
            }}
            placeholder={t("welcome.searchProjects")}
          />
        </div>
      </div>

      <div ref={railContainerRef} className="rail-drawer-list">
        {railProjects.length === 0 && (
          <div className="rail-drawer-empty">{t("welcome.noMatchingProjects")}</div>
        )}
        {railProjects.map((project, index) => {
          const isDragging = dragOrigin?.draggedId === project.id;
          const activity = getProjectActivity(projectActivityById, project.id);
          const translateY =
            dragOrigin && dragViz && draggedVisibleIndex !== -1
              ? getRailItemTranslateY(
                  index,
                  draggedVisibleIdxForRender,
                  dragViz.dropIndex,
                  DRAWER_ROW_STRIDE,
                )
              : 0;
          return (
            <RailItem
              key={project.id}
              project={project}
              isActive={project.id === activeProjectId}
              status={activity.status}
              attentionCount={activity.attentionCount}
              showBadge={attentionBadge}
              waveNonce={waveNonces.get(project.id) ?? 0}
              isDragging={isDragging}
              translateY={translateY}
              panel={openPanel?.projectId === project.id ? openPanel.panel : null}
              menuEnabled
              onPointerDown={handleRailItemPointerDown}
              onClick={handleRailItemClick}
              onPanelChange={handlePanelChange}
              onUpdateAvatar={onUpdateProjectAvatar}
              onDelete={onDelete}
              onRename={onRenameProject}
            />
          );
        })}
      </div>

      <div className="rail-drawer-footer">
        <button
          type="button"
          className="rail-drawer-footer-btn"
          title={t("appSettings.title")}
          onClick={() => setShowAppSettings(true)}
        >
          <Settings size={14} strokeWidth={1.6} />
        </button>
        <button
          type="button"
          className="rail-drawer-footer-btn"
          title={isDark ? t("theme.switchToLight") : t("theme.switchToDark")}
          onClick={onToggleTheme}
        >
          {isDark ? <Sun size={14} strokeWidth={1.8} /> : <Moon size={14} strokeWidth={1.8} />}
        </button>
        <button
          type="button"
          className="rail-drawer-footer-btn rail-drawer-collapse"
          title={collapsed ? t("rail.expand") : t("rail.collapse")}
          aria-expanded={!collapsed}
          onClick={toggleCollapsed}
        >
          {collapsed ? (
            <PanelLeftOpen size={14} strokeWidth={1.7} />
          ) : (
            <PanelLeftClose size={14} strokeWidth={1.7} />
          )}
        </button>
      </div>

      {showAppSettings && (
        <AppSettingsDialog
          themeVariant={themeVariant}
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
          onClose={() => setShowAppSettings(false)}
        />
      )}

      {draggedProject && previewVars && (
        <div className="rail-drag-preview" style={previewVars}>
          <div className="rail-drag-preview-avatar">
            <ProjectAvatar project={draggedProject} size={28} />
            <AttentionIndicator
              status={draggedProjectActivity.status}
              count={draggedProjectActivity.attentionCount}
              showBadge={attentionBadge}
            />
          </div>
        </div>
      )}
    </div>
  );
}
