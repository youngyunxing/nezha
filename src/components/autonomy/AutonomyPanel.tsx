import { useCallback, useEffect, useLayoutEffect, useRef, useState, type Ref } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Brain, RefreshCw } from "lucide-react";
import type { AutonomyOverview } from "../../types";
import { RulesTab } from "./RulesTab";
import { WorklogTab } from "./WorklogTab";
import { AuditTab } from "./AuditTab";
import { CapabilityTab } from "./CapabilityTab";
import { InsightsTab } from "./InsightsTab";

export type AutonomyTabKey = "rules" | "worklog" | "capability" | "insights" | "audit";

export function AutonomyPanel({
  projectId,
  selectedTaskId,
  width,
  onJumpToTask,
}: {
  projectId: string;
  selectedTaskId: string | null;
  width: number;
  onJumpToTask: (taskId: string) => void;
}) {
  const [tab, setTab] = useState<AutonomyTabKey>("rules");
  const [overview, setOverview] = useState<AutonomyOverview | null>(null);
  const [refreshKey, setRefreshKey] = useState(0);
  const rootRef = useRef<HTMLDivElement | null>(null);

  // 宽度由可拖拽分隔条连续变化：用 ref 写根节点宽度，避免 JSX `style={{}}` 字面量（符合 AGENTS 样式规范）。
  useLayoutEffect(() => {
    if (rootRef.current) {
      rootRef.current.style.width = `${width}px`;
    }
  }, [width]);

  const loadOverview = useCallback(async () => {
    try {
      const ov = await invoke<AutonomyOverview>("autonomy_get_overview", { projectId });
      setOverview(ov);
    } catch {
      /* 角标加载失败不阻塞面板 */
    }
  }, [projectId]);

  useEffect(() => {
    void loadOverview();
  }, [loadOverview, refreshKey]);

  const tabs: Array<{ key: AutonomyTabKey; label: string }> = [
    { key: "rules", label: "规则" },
    { key: "worklog", label: "记录" },
    { key: "capability", label: "能力" },
    { key: "insights", label: "洞察" },
    { key: "audit", label: "审计" },
  ];

  return (
    <div ref={rootRef as Ref<HTMLDivElement>} className="au-root" data-testid="autonomy-panel">
      <div className="au-header">
        <span className="au-title">
          <Brain size={14} color="var(--accent)" />
          自主与记忆
        </span>
        <button
          type="button"
          className="au-icon-btn"
          aria-label="刷新自主与记忆"
          onClick={() => setRefreshKey((k) => k + 1)}
        >
          <RefreshCw size={13} />
        </button>
      </div>

      <div className="au-tabs" role="tablist" aria-label="自主与记忆视图">
        {tabs.map((t) => (
          <button
            key={t.key}
            type="button"
            role="tab"
            className="au-tab"
            aria-selected={tab === t.key}
            onClick={() => setTab(t.key)}
          >
            {t.label}
            {t.key === "rules" && overview && overview.proposedRules > 0 && (
              <span className="au-badge" aria-label={`${overview.proposedRules} 条规则待确认`}>
                {overview.proposedRules}
              </span>
            )}
          </button>
        ))}
      </div>

      <div className="au-body">
        {tab === "rules" && (
          <RulesTab
            key={`rules-${projectId}-${refreshKey}`}
            projectId={projectId}
            onCountsChanged={() => void loadOverview()}
          />
        )}
        {tab === "worklog" && (
          <WorklogTab
            key={`worklog-${projectId}-${refreshKey}`}
            projectId={projectId}
            selectedTaskId={selectedTaskId}
            onJumpToTask={onJumpToTask}
          />
        )}
        {tab === "capability" && <CapabilityTab key={`capability-${projectId}-${refreshKey}`} projectId={projectId} />}
        {tab === "insights" && <InsightsTab key={`insights-${projectId}-${refreshKey}`} projectId={projectId} />}
        {tab === "audit" && <AuditTab key={`audit-${projectId}-${refreshKey}`} projectId={projectId} />}
      </div>
    </div>
  );
}
