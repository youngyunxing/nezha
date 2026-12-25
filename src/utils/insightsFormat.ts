import type { ModelPerf } from "../types";

/** 完成率小数（0..1）转百分比文本。 */
export function formatRate(rate: number): string {
  if (!Number.isFinite(rate)) return "—";
  return `${Math.round(rate * 100)}%`;
}

export function formatDurationShort(ms: number): string {
  if (!ms || ms <= 0) return "—";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(1)}s`;
  return `${Math.floor(s / 60)}m${Math.round(s % 60)}s`;
}

export function modelSuccessRate(m: ModelPerf): number | null {
  const denom = m.done + m.failed;
  if (denom <= 0) return null;
  return m.done / denom;
}

export function actionTypeLabel(t: string): string {
  switch (t) {
    case "rule_update":
      return "规则调整";
    case "capability_gap":
      return "能力缺口";
    case "doc_update":
      return "文档更新";
    case "product_backlog":
      return "产品待办";
    default:
      return t;
  }
}

export function proposalStatusMeta(status: string): { label: string; tone: string } {
  switch (status) {
    case "adopted":
      return { label: "已采纳", tone: "ok" };
    case "ignored":
      return { label: "已忽略", tone: "accent" };
    case "later":
      return { label: "稍后处理", tone: "warn" };
    default:
      return { label: "待审阅", tone: "accent" };
  }
}
