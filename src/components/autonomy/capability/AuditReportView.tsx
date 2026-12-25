import { X } from "lucide-react";
import type { AuditFinding, AuditReport } from "../../../types";

export function verdictMeta(v: string): { label: string; tone: string } {
  switch (v) {
    case "pass":
      return { label: "审计通过", tone: "ok" };
    case "pass-with-restrictions":
      return { label: "受限放行", tone: "accent" };
    case "needs-confirmation":
      return { label: "需人工确认", tone: "warn" };
    case "reject":
      return { label: "硬拒绝", tone: "danger" };
    default:
      return { label: v, tone: "accent" };
  }
}

function sevTone(s: string): string {
  if (s === "critical") return "danger";
  if (s === "high") return "warn";
  if (s === "medium") return "accent";
  return "accent";
}

const SEV_ORDER: Record<string, number> = { critical: 0, high: 1, medium: 2, low: 3, info: 4 };

export function AuditReportView({ report, onClose }: { report: AuditReport; onClose?: () => void }) {
  const vm = verdictMeta(report.verdict);
  const sorted: AuditFinding[] = [...report.findings].sort(
    (a, b) => (SEV_ORDER[a.severity] ?? 9) - (SEV_ORDER[b.severity] ?? 9),
  );
  return (
    <div className="au-card" data-testid="audit-report-card" data-verdict={report.verdict}>
      <div className="au-card-head">
        <div className="au-card-title">
          审计报告：{report.name || report.candidateKey}
          {report.version && report.version !== "local" ? ` v${report.version}` : ""}
        </div>
        <div className="au-chips">
          <span className="au-pill" data-tone={vm.tone}>
            {vm.label}
          </span>
          {onClose && (
            <button type="button" className="au-icon-btn" aria-label="关闭审计报告" onClick={onClose}>
              <X size={13} />
            </button>
          )}
        </div>
      </div>

      <div className="au-meta-row">
        <span className="au-pill">G0 静态: {report.gates.g0}</span>
        <span className="au-pill" data-tone={report.gates.g1 === "run" ? "ok" : "accent"}>
          G1 智能体: {report.gates.g1 === "run" ? "已审" : "未审"}
        </span>
        <span className="au-pill">G2 沙箱: {report.gates.g2}</span>
      </div>
      {report.unreviewed && (
        <div className="au-muted">未做 G1 智能体审计；外部下载能力在未做 G1 审计时结论最高只能到「需人工确认」。</div>
      )}
      {report.hardReject && (
        <div className="au-notice" data-tone="error">
          命中硬红线（凭据外传 / 删根目录 / 提权绕过 / 隐藏指令等），结论为「硬拒绝」且不允许强制安装。
        </div>
      )}
      <div className="au-muted">
        hash {report.contentHash.slice(0, 12)} · 扫描文件 {report.fileCount} 个 · 二进制 {report.binaryFileCount} 个 · 上下文约 {report.contextChars} 字符
      </div>

      {sorted.length === 0 ? (
        <div className="au-muted">未发现风险项。</div>
      ) : (
        sorted.map((f, i) => (
          <div key={`${f.ruleId}-${f.file}-${i}`} className="au-card" data-testid="audit-finding">
            <div className="au-meta-row">
              <span className="au-pill" data-tone={sevTone(f.severity)}>
                {f.severity}
              </span>
              <span className="au-pill">{f.category}</span>
              <span className="au-muted">
                {f.file}
                {f.line ? `:${f.line}` : ""}
              </span>
            </div>
            {f.snippet && <pre className="au-pre">{f.snippet}</pre>}
            <div className="au-muted">{f.rationale}</div>
          </div>
        ))
      )}
    </div>
  );
}
