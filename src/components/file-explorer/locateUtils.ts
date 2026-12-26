/** 纯函数：会话文件夹自动定位的路径规划与根目录计算（不碰 FS、不碰 React，便于直接单测）。 */

export interface SessionFileLocateContext {
  taskId: string;
  sessionPath?: string | null;
  workDir: string;
}

export interface SessionLocatePlan {
  rootPath: string;
  highlightPath: string | null;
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
 * 根据「会话亲自修改过的文件（已按最近修改倒序）」计算定位计划：
 * - 展开最近修改文件的所有祖先目录，使该文件直接可见并高亮；
 * - 自动过滤越界路径（必须在浏览根 rootPath 内）、`.git` 内部文件并去重。
 */
export function computeLocatePlan(rootPath: string, modifiedFiles: readonly string[]): SessionLocatePlan {
  const root = normalizeFsPath(rootPath);
  const valid: string[] = [];
  for (const raw of modifiedFiles) {
    const p = normalizeFsPath(raw);
    if (!p || p === root || !isPathWithinRoot(root, p)) continue;
    if (p.includes("/.git/")) continue;
    if (!valid.includes(p)) valid.push(p);
  }
  if (valid.length === 0) {
    return { rootPath: root, highlightPath: null, expandDirs: [], modifiedFiles: [] };
  }
  const target = valid[0];
  const dirs: string[] = [];
  let cur = parentDirOf(target);
  while (cur && isPathWithinRoot(root, cur) && cur !== root) {
    dirs.unshift(cur);
    cur = parentDirOf(cur);
  }
  return { rootPath: root, highlightPath: target, expandDirs: dirs, modifiedFiles: valid };
}
