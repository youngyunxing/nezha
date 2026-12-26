import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { I18nProvider } from "../i18n";
import { FileExplorer } from "../components/FileExplorer";
import {
  chooseBrowseRootAfterFiles,
  computeLocatePlan,
  dirChainUnderRoot,
  relativePathWithin,
  type SessionFileLocateContext,
} from "../components/file-explorer/locateUtils";
import {
  applyExpandedDirs,
  buildDirNodesFromEntries,
  flattenVisible,
} from "../components/file-explorer/treeUtils";
import type { FsEntry, TreeNode } from "../components/file-explorer/types";

const invokeMock = vi.fn();

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  confirm: vi.fn().mockResolvedValue(false),
}));

beforeAll(() => {
  (globalThis as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  // jsdom 默认 clientHeight 为 0 会把虚拟列表裁到只渲染前 6 行；模拟真实面板可视高度 600px
  Object.defineProperty(HTMLElement.prototype, "clientHeight", {
    configurable: true,
    get() {
      return 600;
    },
  });
});

function entry(path: string, isDir: boolean): FsEntry {
  const name = path.split("/").filter(Boolean).pop() ?? path;
  const ext = !isDir && name.includes(".") ? name.split(".").pop() : undefined;
  return {
    name,
    path,
    is_dir: isDir,
    extension: ext,
    is_gitignored: false,
  };
}

function dirEntries(map: Record<string, FsEntry[]>) {
  return async (_cmd: string, args: Record<string, unknown>) => {
    const p = String(args.path ?? "");
    if (map[p]) return map[p];
    throw new Error(`ENOENT: ${p}`);
  };
}

function renderExplorer(opts: {
  projectPath?: string;
  sessionContext?: SessionFileLocateContext | null;
  onFileSelect?: (path: string, name: string) => void;
}) {
  const projectPath = opts.projectPath ?? "/proj";
  const onFileSelect = opts.onFileSelect ?? vi.fn();
  const view = render(
    <I18nProvider>
      <FileExplorer
        projectPath={projectPath}
        projectName="演示项目"
        onFileSelect={onFileSelect}
        active
        width={320}
        sessionContext={opts.sessionContext ?? null}
      />
    </I18nProvider>,
  );
  return { ...view, onFileSelect };
}

describe("会话文件定位纯函数", () => {
  it("computeLocatePlan 按修改数选出关联度最高文件夹，多目录统计角标并过滤越界与 .git", () => {
    const plan = computeLocatePlan("/proj", [
      "/proj/.git/config",
      "/outside/x.ts",
      "/proj/src/a/a.ts",
      "/proj/src/b/b.ts",
      "/proj/src/a/c.ts",
      "/proj/src/a/a.ts",
    ]);
    expect(plan.primaryDir).toBe("/proj/src/a");
    expect(plan.relatedDirs).toEqual(["/proj/src/a", "/proj/src/b"]);
    expect(plan.relatedDirCounts).toEqual({
      "/proj/src/a": 2,
      "/proj/src/b": 1,
    });
    // 主目录连同祖先一起展开，其他关联目录也展开到能看到它所在行
    expect(plan.expandDirs).toEqual(["/proj/src", "/proj/src/a"]);
    expect(plan.modifiedFiles).toEqual([
      "/proj/src/a/a.ts",
      "/proj/src/b/b.ts",
      "/proj/src/a/c.ts",
    ]);

    // 并列数量时取「最近改的文件所在目录」（firstIndex 更小）
    const tie = computeLocatePlan("/proj", [
      "/proj/src/b/first.ts",
      "/proj/src/a/a1.ts",
      "/proj/src/a/a2.ts",
      "/proj/src/b/second.ts",
    ]);
    expect(tie.primaryDir).toBe("/proj/src/b");

    const empty = computeLocatePlan("/proj", ["/other/f.ts", "/proj/.git/HEAD"]);
    expect(empty).toEqual({
      rootPath: "/proj",
      primaryDir: null,
      relatedDirs: [],
      relatedDirCounts: {},
      expandDirs: [],
      modifiedFiles: [],
    });
  });

  it("dirChainUnderRoot 支持只展开父链或连目录本身一起展开，根目录自身返回空", () => {
    expect(dirChainUnderRoot("/proj", "/proj/a/b/c.ts", false)).toEqual(["/proj/a", "/proj/a/b"]);
    expect(dirChainUnderRoot("/proj", "/proj/a/b", true)).toEqual(["/proj/a", "/proj/a/b"]);
    expect(dirChainUnderRoot("/proj", "/proj", true)).toEqual([]);
    expect(dirChainUnderRoot("/proj", "/outside/a", true)).toEqual([]);
  });

  it("chooseBrowseRootAfterFiles 默认进 worktree，改动都在主仓时回退项目根", () => {
    const wtCtx: SessionFileLocateContext = {
      taskId: "t1",
      workDir: "/proj/.nezha/worktrees/t1",
    };
    expect(chooseBrowseRootAfterFiles(wtCtx, "/proj", ["/proj/.nezha/worktrees/t1/a.ts"])).toBe(
      "/proj/.nezha/worktrees/t1",
    );
    expect(chooseBrowseRootAfterFiles(wtCtx, "/proj", ["/proj/README.md"])).toBe("/proj");
    expect(chooseBrowseRootAfterFiles(wtCtx, "/proj", [])).toBe("/proj/.nezha/worktrees/t1");
    expect(relativePathWithin("/proj", "/proj/src/a.ts")).toBe("src/a.ts");
  });

  it("applyExpandedDirs 一次性原子展开多级目录且不折叠其他已展开目录", () => {
    const rootEntries = [entry("/proj/src", true), entry("/proj/other", true)];
    const base = buildDirNodesFromEntries(rootEntries, []);
    const preExpanded: TreeNode[] = base.map((n) =>
      n.path === "/proj/other"
        ? { ...n, expanded: true, children: [{ ...entry("/proj/other/keep.ts", false), expanded: false, children: null }] }
        : n,
    );
    const map = new Map<string, FsEntry[]>([
      ["/proj/src", [entry("/proj/src/nested", true)]],
      ["/proj/src/nested", [entry("/proj/src/nested/deep.ts", false)]],
    ]);
    const next = applyExpandedDirs(preExpanded, map);
    const rows = flattenVisible(next, "/proj", null)
      .filter((r) => r.kind === "node")
      .map((r) => (r.kind === "node" ? r.node.path : ""));
    expect(rows).toContain("/proj/src/nested/deep.ts");
    expect(rows).toContain("/proj/other/keep.ts");
  });
});

describe("FileExplorer 会话自动定位", () => {
  beforeEach(() => {
    cleanup();
    invokeMock.mockReset();
  });

  it("切到文件面板自动展开当前会话最近修改文件并高亮，但不自动调用 onFileSelect 顶掉会话", async () => {
    const fsMap: Record<string, FsEntry[]> = {
      "/proj": [entry("/proj/other", true), entry("/proj/src", true), entry("/proj/README.md", false)],
      "/proj/src": [entry("/proj/src/index.ts", false), entry("/proj/src/nested", true)],
      "/proj/src/nested": [entry("/proj/src/nested/deep.ts", false)],
      "/proj/other": [entry("/proj/other/keep.ts", false)],
    };
    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === "read_dir_entries") return dirEntries(fsMap)(cmd, args);
      if (cmd === "session_modified_files") {
        return ["/proj/src/nested/deep.ts", "/proj/README.md"];
      }
      if (cmd === "watch_dir") return true;
      return null;
    });

    const onFileSelect = vi.fn();
    renderExplorer({
      sessionContext: { taskId: "t1", sessionPath: "/sess/t1.jsonl", workDir: "/proj" },
      onFileSelect,
    });

    expect(await screen.findByText("deep.ts")).toBeInTheDocument();
    expect(screen.getByText("src/nested/deep.ts")).toBeInTheDocument();
    expect(screen.getAllByText("README.md").length).toBeGreaterThanOrEqual(2);
    expect(screen.getByTestId("file-session-locate-box").textContent).toContain("共 2 个关联目录、2 个文件");
    const badges = screen.getAllByTestId("session-related-dir-badge");
    const mainBadge = badges.find((el) => el.getAttribute("data-dir") === "/proj/src/nested");
    expect(mainBadge).toBeTruthy();
    expect(mainBadge!.getAttribute("data-primary")).toBe("true");
    expect(mainBadge!.textContent).toBe("主 1");
    // 根目录 /proj 是 browseRoot 自身（树里没有根行），它的关联数体现在顶部「根目录」目录芯片里
    expect(badges).toHaveLength(1);
    const rootDirChip = screen
      .getAllByTestId("session-related-dir-chip")
      .find((el) => el.getAttribute("data-path") === "/proj")!;
    expect(rootDirChip).toBeTruthy();
    expect(rootDirChip.getAttribute("data-count")).toBe("1");
    expect(rootDirChip.textContent).toContain("根目录");
    expect(invokeMock).toHaveBeenCalledWith("session_modified_files", {
      sessionPath: "/sess/t1.jsonl",
      sessionCwd: "/proj",
      projectPath: "/proj",
    });
    // 自动定位只展开+高亮+滚动，绝不替用户打开文件
    expect(onFileSelect).not.toHaveBeenCalled();

    // 点芯片才打开对应文件
    const chip = screen
      .getAllByTestId("session-changed-file-chip")
      .find((el) => el.getAttribute("data-path") === "/proj/src/nested/deep.ts")!;
    fireEvent.click(chip);
    expect(onFileSelect).toHaveBeenCalledWith("/proj/src/nested/deep.ts", "deep.ts");
  });

  it("涉及多个文件夹时定位关联度最高目录，其余关联目录树内打色标并展开可见，点目录芯片只跳树不开文件", async () => {
    const fsMap: Record<string, FsEntry[]> = {
      "/proj": [
        entry("/proj/alpha", true),
        entry("/proj/beta", true),
        entry("/proj/gamma", true),
      ],
      "/proj/alpha": [
        entry("/proj/alpha/a1.ts", false),
        entry("/proj/alpha/a2.ts", false),
        entry("/proj/alpha/a3.ts", false),
      ],
      "/proj/beta": [entry("/proj/beta/b1.ts", false)],
      "/proj/gamma": [entry("/proj/gamma/deep", true)],
      "/proj/gamma/deep": [entry("/proj/gamma/deep/d1.ts", false)],
    };
    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === "read_dir_entries") return dirEntries(fsMap)(cmd, args);
      if (cmd === "session_modified_files") {
        return [
          "/proj/alpha/a1.ts",
          "/proj/beta/b1.ts",
          "/proj/alpha/a2.ts",
          "/proj/gamma/deep/d1.ts",
          "/proj/alpha/a3.ts",
        ];
      }
      if (cmd === "watch_dir") return true;
      return null;
    });

    const onFileSelect = vi.fn();
    renderExplorer({
      sessionContext: { taskId: "multi", sessionPath: "/sess/multi.jsonl", workDir: "/proj" },
      onFileSelect,
    });

    // 主目录 alpha（3 个改动文件，关联度最高）被展开且其内部文件直接可见，行上带实心「主 3」角标
    expect(await screen.findByText("a1.ts")).toBeInTheDocument();
    const badges = screen.getAllByTestId("session-related-dir-badge");
    const alphaBadge = badges.find((el) => el.getAttribute("data-dir") === "/proj/alpha")!;
    expect(alphaBadge.getAttribute("data-primary")).toBe("true");
    expect(alphaBadge.textContent).toBe("主 3");

    // 其他关联目录 beta 与深层 gamma/deep 的树内行都可见并带浅色数量角标（gamma 祖先被展开但 deep 子内容未全部展开）
    expect(document.querySelector('[data-row-path="/proj/beta"]')).not.toBeNull();
    expect(document.querySelector('[data-row-path="/proj/gamma/deep"]')).not.toBeNull();
    expect(screen.queryByText("d1.ts")).not.toBeInTheDocument();
    const betaBadge = badges.find((el) => el.getAttribute("data-dir") === "/proj/beta")!;
    const deepBadge = badges.find((el) => el.getAttribute("data-dir") === "/proj/gamma/deep")!;
    expect(betaBadge.getAttribute("data-primary")).toBe("false");
    expect(betaBadge.textContent).toBe("1");
    expect(deepBadge.textContent).toBe("1");

    // 目录芯片按关联度排序：alpha 第一，beta 第二，gamma/deep 第三
    const dirChips = screen.getAllByTestId("session-related-dir-chip");
    expect(dirChips.map((el) => el.getAttribute("data-path"))).toEqual([
      "/proj/alpha",
      "/proj/beta",
      "/proj/gamma/deep",
    ]);
    expect(dirChips[0].getAttribute("data-primary")).toBe("true");
    expect(dirChips[1].getAttribute("data-primary")).toBe("false");

    // 点第三个目录芯片 gamma/deep：展开 deep 露出 d1.ts，但仍不调用 onFileSelect 顶走主区会话
    fireEvent.click(dirChips[2]);
    expect(await screen.findByText("d1.ts")).toBeInTheDocument();
    expect(onFileSelect).not.toHaveBeenCalled();
  });

  it("worktree 会话切到 workDir 根目录并支持一键切回项目根目录", async () => {
    const wt = "/proj/.nezha/worktrees/task-9";
    const fsMap: Record<string, FsEntry[]> = {
      [wt]: [entry(`${wt}/pkg`, true)],
      [`${wt}/pkg`]: [entry(`${wt}/pkg/worker.ts`, false)],
      "/proj": [entry("/proj/src", true), entry("/proj/README.md", false)],
    };
    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === "read_dir_entries") {
        const p = String(args.path ?? "");
        if (fsMap[p]) return fsMap[p];
        throw new Error(`unexpected dir ${p}`);
      }
      if (cmd === "session_modified_files") return [`${wt}/pkg/worker.ts`];
      if (cmd === "watch_dir") return true;
      return null;
    });

    renderExplorer({
      sessionContext: { taskId: "task-9", sessionPath: "/sess/t9.jsonl", workDir: wt },
    });

    expect(await screen.findByText("worker.ts")).toBeInTheDocument();
    expect(screen.getByText("pkg/worker.ts")).toBeInTheDocument();
    expect(screen.getByText("演示项目 · task-9")).toBeInTheDocument();
    expect(invokeMock).toHaveBeenCalledWith("read_dir_entries", {
      path: wt,
      projectPath: wt,
    });

    fireEvent.click(screen.getByTestId("file-locate-project-root-btn"));
    await waitFor(() => {
      expect(screen.getByText("演示项目")).toBeInTheDocument();
    });
    expect(screen.getByTestId("file-session-locate-box")).toHaveTextContent("已切回项目根目录");
  });

  it("会话无写文件工具记录时兜底用 git_status 未提交改动定位", async () => {
    const fsMap: Record<string, FsEntry[]> = {
      "/proj": [entry("/proj/docs", true)],
      "/proj/docs": [entry("/proj/docs/guide.md", false)],
    };
    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === "read_dir_entries") return dirEntries(fsMap)(cmd, args);
      if (cmd === "session_modified_files") return [];
      if (cmd === "git_status") return [{ path: "docs/guide.md", status: "M", staged: false }];
      if (cmd === "watch_dir") return true;
      return null;
    });

    renderExplorer({
      sessionContext: { taskId: "t2", sessionPath: "/sess/t2.jsonl", workDir: "/proj" },
    });

    expect(await screen.findByText("guide.md")).toBeInTheDocument();
    expect(screen.getByText("docs/guide.md")).toBeInTheDocument();
  });

  it("面板保持打开时切换会话会重新定位到新会话目录，忽略旧会话迟到响应", async () => {
    let resolveFirstFiles: ((v: string[]) => void) | null = null;
    const fsMap: Record<string, FsEntry[]> = {
      "/proj": [entry("/proj/a", true), entry("/proj/b", true)],
      "/proj/a": [entry("/proj/a/first.ts", false)],
      "/proj/b": [entry("/proj/b/second.ts", false)],
    };
    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === "read_dir_entries") return dirEntries(fsMap)(cmd, args);
      if (cmd === "session_modified_files") {
        const sp = String(args.sessionPath);
        if (sp.includes("one")) {
          return new Promise<string[]>((resolve) => {
            resolveFirstFiles = resolve;
          });
        }
        return ["/proj/b/second.ts"];
      }
      if (cmd === "watch_dir") return true;
      return null;
    });

    const view = renderExplorer({
      sessionContext: { taskId: "one", sessionPath: "/sess/one.jsonl", workDir: "/proj" },
    });
    await waitFor(() => expect(resolveFirstFiles).not.toBeNull());

    view.rerender(
      <I18nProvider>
        <FileExplorer
          projectPath="/proj"
          projectName="演示项目"
          onFileSelect={vi.fn()}
          active
          width={320}
          sessionContext={{ taskId: "two", sessionPath: "/sess/two.jsonl", workDir: "/proj" }}
        />
      </I18nProvider>,
    );

    expect(await screen.findByText("second.ts")).toBeInTheDocument();
    await act(async () => {
      resolveFirstFiles!(["/proj/a/first.ts"]);
      await new Promise((r) => setTimeout(r, 20));
    });
    expect(screen.queryByText("first.ts")).not.toBeInTheDocument();
    expect(screen.queryByTestId("session-changed-file-chip")?.getAttribute("data-path")).toBe(
      "/proj/b/second.ts",
    );
  });
});
