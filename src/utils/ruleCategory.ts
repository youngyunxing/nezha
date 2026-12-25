export const CATEGORY_LABELS: Record<string, string> = {
  git: "Git",
  github: "GitHub",
  build: "构建",
  test: "测试",
  terminal: "终端",
  ui: "界面",
  network: "网络",
  feishu: "飞书",
  model: "模型",
  storage: "存储",
  quant: "量化",
  security: "安全",
  general: "通用",
};

export const CATEGORY_ORDER = Object.keys(CATEGORY_LABELS);

export function categoryLabelZh(cat?: string | null): string {
  if (!cat) return "通用";
  return CATEGORY_LABELS[cat] ?? cat;
}

export function ruleScopeLabelZh(r: { scope: string; category?: string | null }): string {
  if (r.scope === "global") return "全局";
  if (r.scope === "category") return `分类·${categoryLabelZh(r.category)}`;
  return "项目";
}

/** Skill/MCP 三层归属徽标（§6.7.1）：项目层 / 分类层·按需 / 全局受管·按需 / 全局层（原生）。 */
export function capabilityLayerLabel(item: {
  scope: string;
  projectId?: string | null;
  managedByNezha?: boolean;
  categories?: string[];
}): string {
  if (item.projectId || item.scope === "project") return "项目层";
  if (item.managedByNezha) {
    const specific = (item.categories ?? []).filter((c) => c !== "general");
    return specific.length > 0 ? "分类层·按需" : "全局受管·按需";
  }
  return "全局层（原生）";
}
