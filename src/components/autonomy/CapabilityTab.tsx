import { useCallback, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { CapabilityEntry, CapabilityInstallCard } from "../../types";
import { CapabilityLocalCatalog } from "./capability/CapabilityLocalCatalog";
import { CapabilityManagedSection } from "./capability/CapabilityManagedSection";
import { CapabilityDiscoverSection } from "./capability/CapabilityDiscoverSection";
import { InstallCardDialog } from "./capability/InstallCardDialog";

export { AuditReportView } from "./capability/AuditReportView";

export function CapabilityTab({ projectId }: { projectId: string }) {
  const [runG1, setRunG1] = useState(false);
  const [activeCard, setActiveCard] = useState<CapabilityInstallCard | null>(null);
  const [cardBusy, setCardBusy] = useState(false);
  const [cardError, setCardError] = useState("");
  const [notice, setNotice] = useState("");
  const [reloadSignal, setReloadSignal] = useState(0);

  const openCard = useCallback((card: CapabilityInstallCard) => {
    setCardError("");
    setActiveCard(card);
  }, []);

  const closeCard = useCallback(() => {
    setActiveCard((cur) => {
      if (cur && cur.stagedToken && !cur.installedEntry) {
        void invoke("capability_discard_staging", { stagedToken: cur.stagedToken }).catch(() => {});
      }
      return null;
    });
    setCardError("");
  }, []);

  const confirmInstall = useCallback(
    async (mountMode: "task" | "project-pin") => {
      const card = activeCard;
      if (!card || !card.canInstall || !card.stagedToken || cardBusy) return;
      setCardBusy(true);
      setCardError("");
      try {
        const entry = await invoke<CapabilityEntry>("capability_confirm_install", {
          stagedToken: card.stagedToken,
          mountMode,
          projectId: mountMode === "project-pin" ? projectId : null,
        });
        setActiveCard(null);
        setNotice(
          `已安装 ${entry.name} v${entry.version}（状态 ${entry.state}）。按需挂载模式下，后续启动含相关关键词的任务会自动加载。`,
        );
        setReloadSignal((n) => n + 1);
      } catch (e) {
        setCardError(String(e));
      } finally {
        setCardBusy(false);
      }
    },
    [activeCard, cardBusy, projectId],
  );

  return (
    <div data-testid="capability-tab">
      <div className="au-toolbar">
        <label className="au-muted">
          <input type="checkbox" checked={runG1} onChange={(e) => setRunG1(e.target.checked)} />{" "}
          同时跑 G1 智能体安全审计（较慢，约 10–60 秒）
        </label>
      </div>

      {notice && (
        <div className="au-notice" data-tone="info" data-testid="capability-tab-notice" role="status">
          {notice}
        </div>
      )}

      <div className="au-set-group">
        <div className="au-set-group-title">本机已有能力（只读目录 + G0/G1 审计）</div>
        <CapabilityLocalCatalog projectId={projectId} runG1={runG1} reloadSignal={reloadSignal} />
      </div>

      <div className="au-set-group">
        <div className="au-set-group-title">受管安装包与 AI 生成 Skill</div>
        <CapabilityManagedSection
          projectId={projectId}
          reloadSignal={reloadSignal}
          onOpenCard={openCard}
          onChanged={() => setReloadSignal((n) => n + 1)}
        />
      </div>

      <div className="au-set-group">
        <div className="au-set-group-title">外部免费源发现（官方 Registry / npm / GitHub / 本地市场）</div>
        <CapabilityDiscoverSection
          projectId={projectId}
          runG1={runG1}
          onOpenCard={openCard}
          onAutoInstalled={() => setReloadSignal((n) => n + 1)}
        />
      </div>

      <InstallCardDialog
        card={activeCard}
        projectId={projectId}
        busy={cardBusy}
        errorText={cardError}
        onConfirm={(mode) => void confirmInstall(mode)}
        onClose={closeCard}
      />
    </div>
  );
}
