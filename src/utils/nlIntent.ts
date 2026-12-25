import type { ModelPolicy } from "../types";

/**
 * 自然语言调度意图解析（纯函数，无需命令）：
 * - 指定模型优先（Kimi / DeepSeek / 高级·快速模型 / @model:<id>）；
 * - 协同/单模型意图（明确说协同才强制协同；明确说直接改/不用协同则不协同）；
 * - 「提交」短指令识别（避免把「提交按钮报错」之类正常需求当提交执行）。
 */

export interface ModelIntent {
  explicitModel: boolean;
  tier?: "fast" | "deep";
  modelId?: string;
}

export interface CollabIntent {
  noCollab: boolean;
  forceCollab: boolean;
}

const REJECT_ADJACENT = /[a-z0-9_.@/\\-]/i;

/** 判断英文词是否作为独立词出现（排除 `kimi.tsx`、`src/kimi`、`deepseek-v3` 这类文件名/标识符子串）。 */
export function hasStandaloneToken(lowerText: string, token: string): boolean {
  const t = token.toLowerCase();
  let from = 0;
  for (;;) {
    const idx = lowerText.indexOf(t, from);
    if (idx < 0) return false;
    const before = idx > 0 ? lowerText[idx - 1] : "";
    const afterIdx = idx + t.length;
    const after = afterIdx < lowerText.length ? lowerText[afterIdx] : "";
    const beforeOk = !before || !REJECT_ADJACENT.test(before);
    const afterOk = !after || !REJECT_ADJACENT.test(after);
    if (beforeOk && afterOk) return true;
    from = idx + t.length;
  }
}

/** 解析自然语言指定模型（命令 `/fast`、`/deep` 由原有显式链路处理，这里专注大白话）。 */
export function parseModelIntent(text: string, policy?: ModelPolicy | null): ModelIntent {
  const raw = String(text || "");
  const lower = raw.toLowerCase();

  const atModel = raw.match(/@model:([^\s]+)/i);
  if (atModel?.[1]) {
    return { explicitModel: true, modelId: atModel[1] };
  }

  let tier: "fast" | "deep" | undefined;
  if (hasStandaloneToken(lower, "kimi")) {
    tier = "deep";
  } else if (hasStandaloneToken(lower, "deepseek") || raw.includes("深度求索")) {
    tier = "fast";
  } else if (/高级模型|复杂模型|深度模型|更强的模型|更好的模型|高配模型|用高级|用复杂|用深度/.test(raw)) {
    tier = "deep";
  } else if (/快速模型|基础模型|轻量模型|便宜模型|快一点的模型|用快速|用基础|用轻量/.test(raw)) {
    tier = "fast";
  }

  if (!tier) return { explicitModel: false };
  const resolved = policy?.tiers?.[tier]?.trim() || undefined;
  return { explicitModel: true, tier, modelId: resolved };
}

/** 是否包含显式命令模型参数（`/fast` `/deep` `/standard` `@model:`），用于决定是否算「用户指定了模型」。 */
export function hasExplicitModelCommand(text: string): boolean {
  const raw = String(text || "");
  return /(?:^|\s)\/(?:fast|deep|standard)(?=\s|$)/i.test(raw) || /@model:[^\s]+/i.test(raw);
}

const NO_COLLAB_PHRASES = [
  "不用协同", "不需要协同", "不要协同", "别开协同", "别协同", "不用多模型", "不要多模型",
  "直接改", "直接做", "直接写", "直接修", "不用规划", "不需要规划", "不要规划",
  "不用 review", "不用review", "不用审查", "不要审查", "别审查", "单模型", "一个人改",
  "no collab", "without collab",
];

const FORCE_COLLAB_PHRASES = [
  "协同", "多模型", "先规划再改", "先出方案再改", "先规划后实现", "交叉审查", "交叉 review", "交叉review",
  "找人审查", "找人 review", "找人review", "互相审查", "互相 review", "另一个模型审查", "另一个模型复核",
  "plan then execute",
];

export function parseCollabIntent(text: string): CollabIntent {
  const raw = String(text || "").toLowerCase();
  const noCollab = NO_COLLAB_PHRASES.some((p) => raw.includes(p));
  const forceCollab = !noCollab && FORCE_COLLAB_PHRASES.some((p) => raw.includes(p));
  return { noCollab, forceCollab };
}

export interface WorkflowDecision {
  mode: "single" | "collab";
  forcedByUser: boolean;
  explicitModel: boolean;
  modelIntent: ModelIntent;
  reason: string;
}

/**
 * 工作流模式决策（优先级从上到下）：
 * 1. 用户明确不要协同/直接改 → single；
 * 2. 用户明确要求协同/多模型/交叉审查 → collab（强制协同，可叠加指定 Executor 模型）；
 * 3. 用户指定了模型（自然语言或命令）→ single（用户说了用什么模型就优先听用户的）；
 * 4. 系统默认：新建需求难度 ≥4 或 risk=high → collab；简单需求或非新建跟进 → single（按难度自动选模型档位）。
 */
export function decideWorkflowMode(input: {
  text: string;
  difficulty?: number | null;
  risk?: string | null;
  action?: string;
  hasCommandModel?: boolean;
  policy?: ModelPolicy | null;
}): WorkflowDecision {
  const modelIntent = parseModelIntent(input.text, input.policy);
  const collab = parseCollabIntent(input.text);
  const explicitModel = modelIntent.explicitModel || Boolean(input.hasCommandModel);

  if (collab.noCollab) {
    return { mode: "single", forcedByUser: false, explicitModel, modelIntent, reason: "用户自然语言要求直接执行/不用协同" };
  }
  if (collab.forceCollab) {
    return { mode: "collab", forcedByUser: true, explicitModel, modelIntent, reason: "用户自然语言明确要求协同" };
  }
  if (explicitModel) {
    return { mode: "single", forcedByUser: false, explicitModel, modelIntent, reason: "用户指定了模型，优先按指定模型单执行" };
  }
  const d = input.difficulty ?? 0;
  if (input.action === "create_new" && (d >= 4 || input.risk === "high")) {
    return { mode: "collab", forcedByUser: false, explicitModel, modelIntent, reason: `复杂新建需求（难度 ${d || "高风险"}）默认自动进入协同` };
  }
  return { mode: "single", forcedByUser: false, explicitModel, modelIntent, reason: "简单任务默认单模型直接执行" };
}

const COMMIT_NEGATIVES = ["不要", "别", "先不", "不提交", "未提交", "没提交", "不用提交", "勿提交"];

/** 解析用户是否在说「提交」这条短指令（排除长句需求与否定句）。 */
export function parseCommitIntent(text: string): boolean {
  const raw = String(text || "").trim();
  if (!raw || COMMIT_NEGATIVES.some((n) => raw.toLowerCase().includes(n))) return false;

  const compact = raw.replace(/[\s，。！!~～、,.]+/g, "");
  if (compact.length > 16) return false;

  const zh = /^(?:帮我|帮忙|麻烦|请|现在|直接|立刻|可以)?提交(?:一下|代码|改动|这些改动|所有改动|并合并|合并|到本地|到主分支)*(?:吧|啊|呀|谢谢)?$/;
  if (zh.test(compact)) return true;

  const enCompact = compact.toLowerCase();
  if (/^(?:please)?(?:auto)?commit(?:changes|code|all|andmerge|merge)*$/.test(enCompact)) return true;

  // 带空格的英文自然表达（如 "commit and merge"）
  const enSpaced = raw.toLowerCase().replace(/[.!,]/g, "").replace(/\s+/g, " ").trim();
  return /^(?:please\s+)?commit(?:\s+(?:changes|code|all|and\s+merge|merge))*\s*$/.test(enSpaced);
}
