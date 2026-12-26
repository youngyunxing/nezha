import type { CreateKind, FlatRow, FsEntry, TreeNode } from "./types";

export function pathSeparator(path: string): "/" | "\\" {
  return path.includes("\\") && !path.includes("/") ? "\\" : "/";
}

export function joinPath(parent: string, name: string): string {
  const sep = pathSeparator(parent);
  const trimmed = parent.replace(/[\\/]+$/, "");
  return `${trimmed}${sep}${name}`;
}

export function parentPathOf(path: string): string {
  const idx = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return idx > 0 ? path.slice(0, idx) : path;
}

export function findNode(items: TreeNode[], path: string): TreeNode | null {
  for (const item of items) {
    if (item.path === path) return item;
    if (item.children) {
      const found = findNode(item.children, path);
      if (found) return found;
    }
  }
  return null;
}

export function isSameEntry(a: FsEntry, b: FsEntry) {
  return (
    a.path === b.path &&
    a.name === b.name &&
    a.is_dir === b.is_dir &&
    a.extension === b.extension &&
    a.is_gitignored === b.is_gitignored
  );
}

export function updateNode(
  items: TreeNode[],
  path: string,
  updater: (node: TreeNode) => TreeNode,
): TreeNode[] {
  let changed = false;
  const nextItems = items.map((item) => {
    if (item.path === path) {
      const nextItem = updater(item);
      if (nextItem !== item) changed = true;
      return nextItem;
    }

    if (!item.children) return item;

    const nextChildren = updateNode(item.children, path, updater);
    if (nextChildren === item.children) return item;

    changed = true;
    return { ...item, children: nextChildren };
  });

  return changed ? nextItems : items;
}

export async function loadTreeNodes(
  path: string,
  previousNodes: TreeNode[],
  readEntries: (path: string) => Promise<FsEntry[] | null>,
): Promise<TreeNode[] | null> {
  const entries = await readEntries(path);
  if (entries === null) return null;

  const previousByPath = new Map(previousNodes.map((node) => [node.path, node]));
  let changed = entries.length !== previousNodes.length;
  const nextNodes: TreeNode[] = [];

  for (const [index, entry] of entries.entries()) {
    const previous = previousByPath.get(entry.path);
    const expanded = previous?.expanded ?? false;
    let children: TreeNode[] | null = null;

    if (entry.is_dir) {
      if (expanded) {
        const nextChildren = await loadTreeNodes(entry.path, previous?.children ?? [], readEntries);
        if (nextChildren === null) return null;
        children = nextChildren;
      } else {
        children = previous?.children ?? null;
      }
    }

    const previousAtIndex = previousNodes[index];
    if (!previousAtIndex || previousAtIndex.path !== entry.path) {
      changed = true;
    }

    if (previous && isSameEntry(previous, entry) && previous.children === children) {
      nextNodes.push(previous);
      continue;
    }

    changed = true;
    nextNodes.push({ ...entry, expanded, children });
  }

  return changed ? nextNodes : previousNodes;
}

/** 用某个根目录的最新一层 entries 生成根子节点列表，尽量保留同名已加载节点的展开/子树状态。 */
export function buildDirNodesFromEntries(entries: FsEntry[], previousNodes: TreeNode[]): TreeNode[] {
  const prevByPath = new Map(previousNodes.map((n) => [n.path, n]));
  return entries.map((entry) => {
    const prev = prevByPath.get(entry.path);
    return {
      ...entry,
      expanded: entry.is_dir ? (prev?.expanded ?? false) : false,
      children: entry.is_dir ? (prev?.children ?? null) : null,
    };
  });
}

/**
 * 一次性原子把 entriesByDir 中的目录都设为已展开并挂上新加载的 children（纯函数，递归任意深度）：
 * 用于会话自动定位时整条祖先链一次展开，避免逐层 handleToggle 的异步时序竞态。未在 map 里的已展开目录保留原状。
 */
export function applyExpandedDirs(
  nodes: TreeNode[],
  entriesByDir: Map<string, FsEntry[]>,
): TreeNode[] {
  const applyDir = (node: TreeNode): TreeNode => {
    if (node.is_dir && entriesByDir.has(node.path)) {
      const entries = entriesByDir.get(node.path)!;
      const prevChildren = node.children ?? [];
      const prevByPath = new Map(prevChildren.map((c) => [c.path, c]));
      const children = entries.map((entry) => {
        const prev = prevByPath.get(entry.path);
        const base: TreeNode = prev
          ? { ...entry, expanded: prev.expanded, children: prev.children }
          : { ...entry, expanded: false, children: null };
        return applyDir(base);
      });
      return { ...node, expanded: true, children };
    }
    if (node.is_dir && node.expanded && node.children) {
      return { ...node, children: node.children.map(applyDir) };
    }
    return node;
  };
  return nodes.map(applyDir);
}

export function mergeDirLevel(entries: FsEntry[], previousNodes: TreeNode[]): TreeNode[] {
  const previousByPath = new Map(previousNodes.map((node) => [node.path, node]));
  let changed = entries.length !== previousNodes.length;
  const nextNodes: TreeNode[] = [];

  for (const [index, entry] of entries.entries()) {
    const previous = previousByPath.get(entry.path);
    const previousAtIndex = previousNodes[index];
    if (!previousAtIndex || previousAtIndex.path !== entry.path) {
      changed = true;
    }
    if (previous && isSameEntry(previous, entry)) {
      nextNodes.push(previous);
      continue;
    }
    changed = true;
    nextNodes.push({
      ...entry,
      expanded: previous?.expanded ?? false,
      children: entry.is_dir ? (previous?.children ?? null) : null,
    });
  }

  return changed ? nextNodes : previousNodes;
}

/**
 * 收集需要 watch 的目录:项目根 + 所有「可见的已展开」目录。
 * 折叠分支不 watch——重新展开时 handleToggle 本来就会整层重拉,不依赖折叠期间的事件。
 */
export function collectWatchTargets(nodes: TreeNode[], rootPath: string): Set<string> {
  const targets = new Set<string>([rootPath]);
  function walk(items: TreeNode[]) {
    for (const node of items) {
      if (!node.is_dir || !node.expanded) continue;
      targets.add(node.path);
      if (node.children) walk(node.children);
    }
  }
  walk(nodes);
  return targets;
}

export function flattenVisible(
  nodes: TreeNode[],
  rootPath: string,
  creating: { parentPath: string; kind: CreateKind } | null,
): FlatRow[] {
  const result: FlatRow[] = [];
  if (creating && creating.parentPath === rootPath) {
    result.push({ kind: "input", parentPath: rootPath, depth: 0, createKind: creating.kind });
  }
  function walk(items: TreeNode[], depth: number) {
    for (const n of items) {
      result.push({ kind: "node", node: n, depth });
      if (n.is_dir && n.expanded && n.children) {
        if (creating && creating.parentPath === n.path) {
          result.push({
            kind: "input",
            parentPath: n.path,
            depth: depth + 1,
            createKind: creating.kind,
          });
        }
        walk(n.children, depth + 1);
      }
    }
  }
  walk(nodes, 0);
  return result;
}
