import { useEffect, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Loader2, ShieldAlert, X } from "lucide-react";
import type { CapabilityInstallCard } from "../../../types";
import { AuditReportView } from "./AuditReportView";

export function InstallCardDialog({
  card,
  projectId,
  busy,
  errorText,
  onConfirm,
  onClose,
}: {
  card: CapabilityInstallCard | null;
  projectId: string;
  busy: boolean;
  errorText?: string;
  onConfirm: (mountMode: "task" | "project-pin") => void;
  onClose: () => void;
}) {
  const [mountMode, setMountMode] = useState<"task" | "project-pin">("task");

  useEffect(() => {
    setMountMode("task");
  }, [card?.stagedToken]);

  const canPin = card?.kind === "skill" && Boolean(projectId);
  const openHttp = (u: string) => {
    if (u.startsWith("https://") || u.startsWith("http://")) {
      void openUrl(u).catch(() => {});
    }
  };

  return (
    <Dialog.Root open={card !== null} onOpenChange={(o) => !o && !busy && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="au-overlay" />
        <Dialog.Content className="au-dialog-content au-dialog-content-wide" aria-describedby={undefined}>
          {card && (
            <div data-testid="install-card-dialog" data-can-install={card.canInstall ? "true" : "false"}>
              <div className="au-card-head">
                <Dialog.Title asChild>
                  <span className="au-card-title">
                    安装评估卡：{card.manifest.name}（{card.kind === "mcp" ? "MCP" : "Skill"} v{card.manifest.version}）
                  </span>
                </Dialog.Title>
                <button type="button" className="au-icon-btn" aria-label="关闭安装评估卡" disabled={busy} onClick={onClose}>
                  <X size={14} />
                </button>
              </div>

              <div className="au-meta-row">
                <span className="au-pill">信任级 T{card.candidate.trustTier}</span>
                <span className="au-pill">来源 {card.candidate.source}</span>
                {card.candidate.license && <span className="au-pill">许可 {card.candidate.license}</span>}
                {card.manifest.tags.includes("experimental") && (
                  <span className="au-pill" data-tone="warn">
                    experimental
                  </span>
                )}
                {card.candidate.sourceUrl.startsWith("http") && (
                  <button type="button" className="au-btn au-btn-ghost" onClick={() => openHttp(card.candidate.sourceUrl)}>
                    查看来源网页
                  </button>
                )}
              </div>

              <div className="au-muted">{card.manifest.description || card.candidate.description}</div>

              {card.manifest.mcp && (
                <div className="au-card" data-testid="install-card-mcp-spec">
                  <div className="au-card-title">MCP 启动配置（锁定版本，不写项目 .mcp.json）</div>
                  {card.manifest.mcp.url ? (
                    <div className="au-muted">
                      {card.manifest.mcp.transport || "http"}: {card.manifest.mcp.url}
                    </div>
                  ) : (
                    <pre className="au-pre">
                      {card.manifest.mcp.command} {(card.manifest.mcp.args ?? []).join(" ")}
                    </pre>
                  )}
                  {card.manifest.mcp.envVars.length > 0 && (
                    <div className="au-muted">
                      声明环境变量：{card.manifest.mcp.envVars.join(", ")}
                      {card.manifest.mcp.requiredEnvVars.length > 0
                        ? `（必需：${card.manifest.mcp.requiredEnvVars.join(", ")}）`
                        : ""}
                    </div>
                  )}
                  {card.manifest.tools.length > 0 && (
                    <div className="au-muted">
                      工具（{card.manifest.tools.length}）：{card.manifest.tools.slice(0, 15).join(", ")}
                    </div>
                  )}
                </div>
              )}

              {card.kind === "skill" && (
                <div className="au-meta-row">
                  <span className="au-pill">SKILL.md 约 {card.manifest.contextChars} 字符</span>
                  <span className="au-pill" data-tone={card.manifest.permissions.shell ? "warn" : "ok"}>
                    {card.manifest.permissions.shell ? "含脚本文件" : "纯文档/无脚本"}
                  </span>
                </div>
              )}
              {card.manifest.permissions.network.length > 0 && (
                <div className="au-muted">涉及网络域名：{card.manifest.permissions.network.join(", ")}</div>
              )}

              {card.reasonNotes.length > 0 && (
                <div className="au-details-body">
                  {card.reasonNotes.map((n, i) => (
                    <div key={`${i}-${n.slice(0, 12)}`} className="au-muted">
                      · {n}
                    </div>
                  ))}
                </div>
              )}

              {card.filesPreview.length > 0 && (
                <details className="au-details">
                  <summary>将写入的文件预览（{card.filesPreview.length}）</summary>
                  <pre className="au-pre">{card.filesPreview.slice(0, 40).join("\n")}</pre>
                </details>
              )}

              <AuditReportView report={card.audit} />

              {card.installedEntry ? (
                <div className="au-notice" data-tone="info" data-testid="install-card-already-installed">
                  已通过自动策略安装完成（v{card.installedEntry.version}，状态 {card.installedEntry.state}）。
                </div>
              ) : card.canInstall ? (
                <div className="au-card" data-testid="install-card-mount-mode">
                  <div className="au-card-title">挂载方式</div>
                  <div className="au-chips">
                    <button type="button" className="au-chip" aria-pressed={mountMode === "task"} onClick={() => setMountMode("task")}>
                      按需挂载（仅当前任务，推荐）
                    </button>
                    {canPin && (
                      <button
                        type="button"
                        className="au-chip"
                        aria-pressed={mountMode === "project-pin"}
                        onClick={() => setMountMode("project-pin")}
                      >
                        固定到当前项目 .claude/skills
                      </button>
                    )}
                  </div>
                  <div className="au-muted">
                    {mountMode === "project-pin"
                      ? "会在项目 .claude/skills 下建指向受管包的软链（若同名非 Nezha 目录已存在则拒绝覆盖）。"
                      : card.kind === "mcp"
                        ? "启动匹配关键词的 Claude 任务时通过 --mcp-config 传入；默认不加 --strict-mcp-config，保留原有 MCP。"
                        : "启动匹配关键词的 Claude 任务时通过任务级 --plugin-dir 挂载，不污染项目目录。"}
                  </div>
                </div>
              ) : (
                <div className="au-notice" data-tone="error" data-testid="install-card-rejected">
                  <ShieldAlert size={13} />{" "}
                  {card.audit.hardReject
                    ? "命中硬红线，禁止安装且不提供强制安装按钮。可取消清理暂存文件。"
                    : "审计或沙箱结论为拒绝（reject），禁止安装损坏/高风险包。可取消清理暂存文件。"}
                </div>
              )}

              {errorText && (
                <div className="au-notice" data-tone="error" role="alert">
                  {errorText}
                </div>
              )}
              <div className="au-footer-end">
                <button type="button" className="au-btn au-btn-ghost" disabled={busy} onClick={onClose}>
                  {card.installedEntry ? "关闭" : "取消并清理暂存"}
                </button>
                {!card.installedEntry && card.canInstall && (
                  <button
                    type="button"
                    className="au-btn au-btn-primary"
                    disabled={busy}
                    data-testid="install-card-confirm"
                    onClick={() => onConfirm(mountMode)}
                  >
                    {busy && <Loader2 size={12} className="au-spin" />}
                    {card.candidate.version || card.manifest.version ? "确认安装 / 升级" : "确认安装"}
                  </button>
                )}
              </div>
            </div>
          )}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
