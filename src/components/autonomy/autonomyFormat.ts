import type { Rule } from "../../types";

export function ruleStatusMeta(status: string): { label: string; tone: string } {
  switch (status) {
    case "active":
      return { label: "生效中", tone: "ok" };
    case "proposed":
      return { label: "待确认", tone: "warn" };
    case "deprecated":
      return { label: "已停用", tone: "muted" };
    case "archived":
      return { label: "已归档", tone: "muted" };
    case "rejected":
      return { label: "已拒绝", tone: "danger" };
    default:
      return { label: status || "未知", tone: "muted" };
  }
}

export function ruleKindLabel(kind: string): string {
  switch (kind) {
    case "preference": return "偏好";
    case "pitfall": return "踩坑";
    case "fact": return "事实";
    case "decision": return "决策";
    case "process": return "流程";
    case "safety": return "安全";
    default: return kind;
  }
}

export function formatHm(ts: number): string {
  if (!ts) return "-";
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}:${String(d.getSeconds()).padStart(2, "0")}`;
}

export function formatShortDateTime(ts: number): string {
  if (!ts) return "-";
  const d = new Date(ts);
  return `${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")} ${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/** 审计事件列表单行摘要（纯函数：只取几个关键元数据字段，避免把大段 JSON 直接铺出来）。 */
export function summarizeEventData(data: unknown): string {
  if (!data || typeof data !== "object") return "";
  const d = data as Record<string, unknown>;
  const parts: string[] = [];
  const push = (v: unknown) => {
    if (typeof v === "string" && v.trim()) parts.push(v.length > 40 ? `${v.slice(0, 40)}…` : v);
    else if (typeof v === "number" || typeof v === "boolean") parts.push(String(v));
  };
  for (const key of [
    "ruleId",
    "chosenAction",
    "result",
    "worklogId",
    "trigger",
    "version",
    "status",
    "from",
    "to",
    "correction",
    "modelId",
    "verdict",
    "jobKind",
  ]) {
    if (key in d) push(d[key]);
  }
  if (Array.isArray(d.ruleIds) && d.ruleIds.length) parts.push(`规则 ${d.ruleIds.length} 条`);
  return parts.slice(0, 4).join(" · ");
}

export function ruleMatchesFilter(r: Rule, filter: "all" | "proposed" | "active" | "inactive"): boolean {
  if (filter === "all") return true;
  if (filter === "proposed") return r.status === "proposed";
  if (filter === "active") return r.status === "active";
  return r.status !== "active" && r.status !== "proposed";
}
