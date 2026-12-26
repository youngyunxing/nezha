/** 纯函数：会话文件夹自动定位的路径规划与根目录计算（不碰 FS、不碰 React，便于直接单测）。 */

export interface SessionFileLocateContext {
  taskId: string;
  sessionPath?: string | null;
  workDir: string;
}

export interface SessionLocatePlan {
  rootPath: string;
  /** 关联度最高的文件夹（含本会话修改文件最多的直接父目录，并列时取最近修改的文件所在目录）；无改动时为 null。 */
  primaryDir: string | null;
  /** 本会话涉及的全部直接父目录（含根目录本身若有根下改动），按关联度从高到低排序。 */
  relatedDirs: string[];
  /** 关联目录绝对路径 → 本会话在该目录直接修改的文件数（供树内目录角标展示）。 */
  relatedDirCounts: Record<string, number>;
  /** 首次定位需要展开的目录集合：主目录展开到自身（露出里面改过的文件）+ 前 6 个关联目录展开祖先链（露出角标行）。 */
  expandDirs: string[];
  modifiedFiles: string[];
}

export function normalizeFsPath(p: string): string {
  const norm = (p || "").replace(/\\/g, "/").replace(/\/+/g, "/");
  if (norm === "/") return norm;
  return norm.replace(/\/+$/, "");
}

export function isAbsoluteFsPath(p: string): boolean {
  return p.startsWith("/") || /^[A-Za-z]:[\\/]/.test(p);
}

export function isPathWithinRoot(root: string, target: string): boolean {
  const r = normalizeFsPath(root);
  const t = normalizeFsPath(target);
  if (!r || !t) return false;
  return r === "/" ? t.startsWith("/") : t === r || t.startsWith(`${r}/`);
}

export function parentDirOf(p: string): string {
  const n = normalizeFsPath(p);
  const idx = n.lastIndexOf("/");
  if (idx <= 0) return idx === 0 ? "/" : "";
  return n.slice(0, idx);
}

export function baseNameOf(p: string): string {
  const n = normalizeFsPath(p);
  const idx = n.lastIndexOf("/");
  return idx >= 0 ? n.slice(idx + 1) || n : n;
}

/** 会话浏览根：会话在独立 worktree 干活（workDir 不同于项目根）时直接切到 workDir 工作文件夹，否则用项目根。 */
export function initialBrowseRootForTask(ctx: SessionFileLocateContext | null | undefined, projectRoot: string): string {
  if (ctx?.workDir && isAbsoluteFsPath(ctx.workDir)) return normalizeFsPath(ctx.workDir);
  return normalizeFsPath(projectRoot);
}

/**
 * 结合会话实际改动文件决定最终浏览根：
 * - 默认用会话 workDir（worktree 会话直接进它的工作树）；
 * - 若会话有明确改动文件但全都不在该 workDir 下、而落在项目根下（例如只改了主仓文档），改切项目根以便能直接高亮。
 */
export function chooseBrowseRootAfterFiles(
  ctx: SessionFileLocateContext | null | undefined,
  projectRoot: string,
  modifiedFiles: readonly string[],
): string {
  const preferred = initialBrowseRootForTask(ctx, projectRoot);
  const root = normalizeFsPath(projectRoot);
  if (preferred === root || modifiedFiles.length === 0) return preferred;
  const inPreferred = computeLocatePlan(preferred, modifiedFiles).modifiedFiles.length > 0;
  if (inPreferred) return preferred;
  const inProject = computeLocatePlan(root, modifiedFiles).modifiedFiles.length > 0;
  return inProject ? root : preferred;
}

/** 计算 target 相对 root 的展示路径（不在 root 下时返回完整路径，供芯片短标签使用）。 */
export function relativePathWithin(root: string, target: string): string {
  const r = normalizeFsPath(root);
  const t = normalizeFsPath(target);
  if (r && t !== r && isPathWithinRoot(r, t)) {
    return t.slice(r.length).replace(/^\/+/, "");
  }
  return baseNameOf(t);
}

/**
 * 计算 root 内某个目录 dir 需要展开的目录链（有序、根目录本身不在结果里）：
 * - includeSelf = false：返回 dir 的所有祖先目录（不含 root、不含 dir 自身，使 dir 这一行可见）；
 * - includeSelf = true：额外包含 dir 自身（连 dir 里面的内容也展开）。
 */
export function dirChainUnderRoot(rootPath: string, dirPath: string, includeSelf: boolean): string[] {
  const root = normalizeFsPath(rootPath);
  const dir = normalizeFsPath(dirPath);
  if (!root || !dir || dir === root || !isPathWithinRoot(root, dir)) return [];
  const out: string[] = [];
  let cur = includeSelf ? dir : parentDirOf(dir);
  while (cur && cur !== root && isPathWithinRoot(root, cur)) {
    if (!cur.split("/").includes(".git")) out.unshift(cur);
    cur = parentDirOf(cur);
  }
  return out;
}

/**
 * 根据「会话亲自修改过的文件（已按最近修改倒序）」计算多目录关联定位计划：
 * - 按直接父目录聚合修改文件数（关联度 = 数量降序，并列时取该目录最近一次修改排名更靠前的）；
 * - primaryDir 为关联度最高的文件夹，relatedDirCounts/relatedDirs 供树内其他关联目录打角标；
 * - expandDirs：主目录连同祖先一起展开（让主目录里的改动文件直接可见），同时展开前 6 个关联目录的祖先链
 *   （不展开它们的全部子内容，避免几十个目录把树撑爆，但保证它们的彩色角标行直接可见）；
 * - 自动过滤越界路径（必须在浏览根 rootPath 内）、`.git` 目录内文件并去重。
 */
export function computeLocatePlan(rootPath: string, modifiedFiles: readonly string[]): SessionLocatePlan {
  const root = normalizeFsPath(rootPath);
  const valid: string[] = [];
  for (const raw of modifiedFiles) {
    const p = normalizeFsPath(raw);
    if (!p || p === root || !isPathWithinRoot(root, p)) continue;
    if (p.split("/").includes(".git")) continue;
    if (!valid.includes(p)) valid.push(p);
  }
  if (valid.length === 0) {
    return {
      rootPath: root,
      primaryDir: null,
      relatedDirs: [],
      relatedDirCounts: {},
      expandDirs: [],
      modifiedFiles: [],
    };
  }

  const statByDir = new Map<string, { count: number; firstIndex: number }>();
  valid.forEach((file, index) => {
    const dir = parentDirOf(file);
    if (!dir || !isPathWithinRoot(root, dir)) return;
    const prev = statByDir.get(dir);
    if (prev) prev.count += 1;
    else statByDir.set(dir, { count: 1, firstIndex: index });
  });

  const sorted = Array.from(statByDir.entries()).sort(
    (a, b) => b[1].count - a[1].count || a[1].firstIndex - b[1].firstIndex,
  );
  const relatedDirs = sorted.map(([d]) => d);
  const relatedDirCounts: Record<string, number> = {};
  for (const [d, s] of sorted) relatedDirCounts[d] = s.count;

  const primaryDir = relatedDirs[0] ?? null;
  const expandSet = new Set<string>();
  for (const dir of relatedDirs.slice(0, 6)) {
    for (const d of dirChainUnderRoot(root, dir, dir === primaryDir)) {
      expandSet.add(d);
    }
  }

  return {
    rootPath: root,
    primaryDir,
    relatedDirs,
    relatedDirCounts,
    expandDirs: Array.from(expandSet),
    modifiedFiles: valid,
  };
}
