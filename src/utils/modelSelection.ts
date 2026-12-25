import type { ModelPolicy, ModelProfile, ModelTier } from "../types";

export const MODEL_AUTO_VALUE = "auto";
const VALID_TIERS: ModelTier[] = ["fast", "standard", "deep"];

export interface ModelSelection {
  modelId?: string;
  modelTier?: ModelTier;
}

/** 归一化用户输入的模型 id：剥掉末尾 [1m] 后缀并记入 oneM，trim 空白。 */
export function normalizeModelInput(raw: string): { id: string; oneM: boolean } {
  const t = raw.trim();
  if (t.toLowerCase().endsWith("[1m]")) {
    return { id: t.slice(0, -4).trim(), oneM: true };
  }
  return { id: t, oneM: false };
}

/** 把 NewTaskDialog 下拉的 value 解析成 Task 的 modelId（基础 id）与 modelTier。 */
export function resolveModelSelection(
  optionValue: string,
  policy: ModelPolicy | null | undefined,
): ModelSelection {
  if (!optionValue || optionValue === MODEL_AUTO_VALUE) {
    return {};
  }
  if (optionValue.startsWith("tier:")) {
    const tier = optionValue.slice("tier:".length) as ModelTier;
    if (!VALID_TIERS.includes(tier)) return {};
    const mapped = policy?.tiers?.[tier]?.trim() ?? "";
    if (mapped) {
      const base = mapped.endsWith("[1m]") ? mapped.slice(0, -4) : mapped;
      return { modelId: base, modelTier: tier };
    }
    return { modelTier: tier };
  }
  if (optionValue.startsWith("model:")) {
    const raw = optionValue.slice("model:".length);
    const { id } = normalizeModelInput(raw);
    return id ? { modelId: id } : {};
  }
  return {};
}

function tierTargetLabel(
  tier: "fast" | "deep",
  profiles: ModelProfile[],
  policy: ModelPolicy | null | undefined,
  fallbackName: string,
): string {
  const targetId = policy?.tiers?.[tier]?.trim() ?? "";
  if (targetId) {
    const base = targetId.endsWith("[1m]") ? targetId.slice(0, -4) : targetId;
    const p = profiles.find((item) => item.id === base);
    return `${p?.label ?? base}`;
  }
  return fallbackName;
}

/** 两档制模型下拉（2026-12-25 用户拍板）：自动 + 基础/快速（DeepSeek）+ 高级/复杂（Kimi）+ 具体模型。
 *  标签里直接带上对应真实模型名；值仍用内部 `tier:fast` / `tier:deep` 以兼容存储。 */
export function buildModelOptions(
  profiles: ModelProfile[],
  policy: ModelPolicy | null | undefined,
  autoLabel: string,
): Array<{ value: string; label: string }> {
  const options: Array<{ value: string; label: string }> = [
    { value: MODEL_AUTO_VALUE, label: autoLabel },
    {
      value: "tier:fast",
      label: `基础 / 快速（${tierTargetLabel("fast", profiles, policy, "未指定模型")}）`,
    },
    {
      value: "tier:deep",
      label: `高级 / 复杂（${tierTargetLabel("deep", profiles, policy, "未指定模型")}）`,
    },
  ];
  const seen = new Set<string>();
  for (const p of profiles) {
    if (!p.id || seen.has(p.id)) continue;
    seen.add(p.id);
    options.push({ value: `model:${p.id}`, label: `指定模型：${p.label || p.id}` });
  }
  return options;
}

/** 展示用的短模型名（去掉 ccs-claude-<key>-- 前缀，避免占满窄侧栏）。 */
export function modelShortLabel(modelId: string): string {
  let s = modelId;
  if (s.startsWith("ccs-claude-")) {
    const rest = s.slice("ccs-claude-".length);
    const sep = rest.indexOf("--");
    if (sep >= 0) s = rest.slice(sep + 2);
  }
  if (s.length > 22) {
    return `${s.slice(0, 20)}…`;
  }
  return s;
}

/** 任务上的模型小标签；老任务未设模型时返回 null（不渲染徽标）。 */
export function taskModelLabel(task: {
  modelId?: string;
  modelTier?: string;
}): string | null {
  if (task.modelId && task.modelId.trim()) {
    return modelShortLabel(task.modelId);
  }
  if (task.modelTier && task.modelTier.trim()) {
    return task.modelTier;
  }
  return null;
}
