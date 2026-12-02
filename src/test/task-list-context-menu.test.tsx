import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));
import type { Task } from "../types";
import { TaskList } from "../components/task-panel/TaskList";
import { I18nProvider } from "../i18n";

afterEach(() => {
  cleanup();
  invokeMock.mockReset();
});

function makeTask(over: Partial<Task> = {}): Task {
  return {
    id: "t1",
    projectId: "p1",
    prompt: "修一下登录页的报错",
    agent: "claude",
    permissionMode: "full_access",
    status: "running",
    createdAt: Date.now(),
    ...over,
  };
}

function renderList(
  over: Partial<Omit<Parameters<typeof TaskList>[0], "renamingTaskId" | "onRenamingTaskIdChange">> & {
    /** 初始改名态（真的接一层 useState，跟 App 里的行为一致） */
    renamingTaskId?: string | null;
  } = {},
) {
  const handlers = {
    onSelectLocalSession: vi.fn(),
    onResumeLocalSession: vi.fn(),
    onSelectTask: vi.fn(),
    onDeleteTask: vi.fn(),
    onRestoreTask: vi.fn(),
    onResumeTask: vi.fn(),
    onToggleTaskStar: vi.fn(),
    onRenameTask: vi.fn(),
    onRenamingTaskIdChange: vi.fn(),
    onTaskDisplayWindowChange: vi.fn(),
    onReorderTasks: vi.fn(),
  };
  const { renamingTaskId: initialRenaming = null, ...rest } = over;
  const props = {
    tasks: [makeTask()],
    taskDisplayWindow: 3 as const,
    query: "",
    selectedId: null,
    isNewTask: false,
    localSessions: [],
    selectedLocalSessionId: null,
    ...handlers,
    ...rest,
  };
  function Wrapper() {
    const [renamingTaskId, setRenamingTaskId] = useState<string | null>(initialRenaming);
    return (
      <TaskList
        {...props}
        renamingTaskId={renamingTaskId}
        onRenamingTaskIdChange={(id) => {
          handlers.onRenamingTaskIdChange(id);
          setRenamingTaskId(id);
        }}
      />
    );
  }
  render(
    <I18nProvider>
      <Wrapper />
    </I18nProvider>,
  );
  return handlers;
}

describe("任务列表右键菜单与改名", () => {
  it("右键一行弹出菜单", () => {
    renderList();
    fireEvent.contextMenu(screen.getByText("修一下登录页的报错"));
    expect(screen.getByText("重命名")).toBeTruthy();
    expect(screen.getByText("收藏")).toBeTruthy();
    expect(screen.getByText("删除")).toBeTruthy();
  });

  it("菜单里的「重命名」把改名态交给上层（标签右键也用同一条路）", () => {
    const handlers = renderList();
    fireEvent.contextMenu(screen.getByText("修一下登录页的报错"));
    fireEvent.click(screen.getByText("重命名"));
    expect(handlers.onRenamingTaskIdChange).toHaveBeenCalledWith("t1");
    // 菜单关掉，改名输入框出现
    expect(screen.queryByText("删除")).toBeNull();
    expect(screen.getByPlaceholderText("修一下登录页的报错")).toBeTruthy();
  });

  it("菜单里的收藏 / 删除走原来的回调", () => {
    const handlers = renderList();
    fireEvent.contextMenu(screen.getByText("修一下登录页的报错"));
    fireEvent.click(screen.getByText("收藏"));
    expect(handlers.onToggleTaskStar).toHaveBeenCalledWith("t1");

    fireEvent.contextMenu(screen.getByText("修一下登录页的报错"));
    fireEvent.click(screen.getByText("删除"));
    expect(handlers.onDeleteTask).toHaveBeenCalledWith("t1");
  });

  it("改名态由上层给：直接传 renamingTaskId 也能出输入框并提交", () => {
    const handlers = renderList({ renamingTaskId: "t1" });
    const input = screen.getByPlaceholderText("修一下登录页的报错") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "登录页报错" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(handlers.onRenameTask).toHaveBeenCalledWith("t1", "登录页报错");
    expect(handlers.onRenamingTaskIdChange).toHaveBeenCalledWith(null);
  });

  it("窗口外的老任务不显示，但底下告诉你还有几个（点「显示全部」切过去）", () => {
    const old = makeTask({
      id: "old1",
      prompt: "很久以前的任务",
      // 展示范围只收「已完成」的旧任务；活跃任务无论多旧都留在列表里。
      status: "done",
      createdAt: Date.now() - 40 * 24 * 60 * 60 * 1000,
      updatedAt: Date.now() - 40 * 24 * 60 * 60 * 1000,
    });
    const handlers = renderList({ tasks: [old], taskDisplayWindow: 3 });
    expect(screen.queryByText("很久以前的任务")).toBeNull();
    expect(screen.getByText("还有 1 个更早的任务")).toBeTruthy();

    fireEvent.click(screen.getByText("显示全部"));
    expect(handlers.onTaskDisplayWindowChange).toHaveBeenCalledWith("all");
  });

  it("恢复出来的活跃会话再旧也不被展示范围藏起来", () => {
    const old = makeTask({
      id: "idle1",
      prompt: "很久以前恢复的空闲会话",
      status: "idle",
      createdAt: Date.now() - 40 * 24 * 60 * 60 * 1000,
      updatedAt: Date.now() - 40 * 24 * 60 * 60 * 1000,
    });
    renderList({ tasks: [old], taskDisplayWindow: 3 });
    expect(screen.getByText("很久以前恢复的空闲会话")).toBeTruthy();
    expect(screen.queryByText(/还有 1 个更早的任务/)).toBeNull();
  });

  it("显示范围是「所有任务」时不出现那行提示", () => {
    const old = makeTask({
      id: "old1",
      prompt: "很久以前的任务",
      createdAt: Date.now() - 40 * 24 * 60 * 60 * 1000,
      updatedAt: Date.now() - 40 * 24 * 60 * 60 * 1000,
    });
    renderList({ tasks: [old], taskDisplayWindow: "all" });
    expect(screen.getByText("很久以前的任务")).toBeTruthy();
    expect(screen.queryByText(/更早的任务/)).toBeNull();
  });

  it("收藏 / 等你的任务不受窗口影响，也不计进那行提示", () => {
    const old = Date.now() - 40 * 24 * 60 * 60 * 1000;
    renderList({
      tasks: [
        makeTask({ id: "s1", prompt: "收藏的老任务", starred: true, createdAt: old, updatedAt: old }),
        makeTask({ id: "w1", prompt: "等你的老任务", status: "input_required", createdAt: old, updatedAt: old }),
      ],
      taskDisplayWindow: 3,
    });
    expect(screen.getByText("收藏的老任务")).toBeTruthy();
    expect(screen.getByText("等你的老任务")).toBeTruthy();
    expect(screen.queryByText(/更早的任务/)).toBeNull();
  });

  it("删掉的任务落到「历史」组；纯终端那条点开只选中（看上次屏幕），不恢复", () => {
    const handlers = renderList({
      tasks: [makeTask({ id: "a1", deleted: true, prompt: "删掉的任务" })],
    });
    // 名字还在（软删除保留记录），但它在「历史」组里，不在正常任务流里
    expect(screen.getByText("历史")).toBeTruthy();
    // 选中即挂载 → 主区域显示那块上次屏幕。**点开不恢复**：没点「恢复」就一直是历史
    fireEvent.click(screen.getByText("删掉的任务"));
    expect(handlers.onSelectTask).toHaveBeenCalledWith("a1");
    expect(handlers.onRestoreTask).not.toHaveBeenCalled();
    // 也不会因为"看起来没有任务了"而顶一句空态在历史组上面
    expect(screen.queryByText("还没有任务")).toBeNull();
  });

  it("同一条会话挂了多条记录时，历史组里只出一条", () => {
    renderList({
      tasks: [
        // RedAlert 的 main / 红警复刻 就是这种：同一个会话文件、两条任务记录
        makeTask({
          id: "old",
          deleted: true,
          name: "main",
          claudeSessionId: "same-session",
          claudeSessionPath: "/tmp/same.jsonl",
          updatedAt: 100,
        }),
        makeTask({
          id: "new",
          deleted: true,
          name: "红警复刻",
          claudeSessionId: "same-session",
          claudeSessionPath: "/tmp/same.jsonl",
          updatedAt: 200,
        }),
      ],
    });
    expect(screen.getByText("红警复刻")).toBeTruthy();
    expect(screen.queryByText("main")).toBeNull();
  });

  it("有会话的那种点开是预览（复用本地会话那一套），不恢复", () => {
    const handlers = renderList({
      tasks: [
        makeTask({
          id: "a2",
          deleted: true,
          name: "删掉的会话",
          claudeSessionId: "s-1",
          claudeSessionPath: "/tmp/s1.jsonl",
        }),
      ],
    });
    fireEvent.click(screen.getByText("删掉的会话"));
    expect(handlers.onSelectLocalSession).toHaveBeenCalledWith(
      expect.objectContaining({
        sessionId: "s-1",
        sessionPath: "/tmp/s1.jsonl",
        // 预览那一条用的名字就是任务名（不是会话首句）——这就是"名字保持不变"
        preview: "删掉的会话",
      }),
    );
    expect(handlers.onRestoreTask).not.toHaveBeenCalled();
  });

  it("改名态属于别的任务时，这一行还是普通标题", () => {
    renderList({ renamingTaskId: "t2" });
    expect(screen.getByText("修一下登录页的报错")).toBeTruthy();
    expect(screen.queryByPlaceholderText("修一下登录页的报错")).toBeNull();
  });
});

describe("本地会话行的右键菜单", () => {
  const session = {
    sessionId: "11111111-2222-3333-4444-555555555555",
    sessionPath: "/tmp/local.jsonl",
    preview: "本地会话预览",
    updatedAt: Date.now(),
    sizeBytes: 1024,
  };

  it("右键弹出菜单，只有「恢复会话」", () => {
    renderList({ tasks: [], localSessions: [session] });
    fireEvent.contextMenu(screen.getByText("本地会话预览"));
    expect(screen.getByText("恢复会话")).toBeTruthy();
    // 任务那套操作不该出现在本地会话上（它不是 Nezha 任务）
    expect(screen.queryByText("删除")).toBeNull();
    expect(screen.queryByText("收藏")).toBeNull();
  });

  it("点「恢复会话」把这条会话交给上层去续跑", () => {
    const handlers = renderList({ tasks: [], localSessions: [session] });
    fireEvent.contextMenu(screen.getByText("本地会话预览"));
    fireEvent.click(screen.getByText("恢复会话"));
    expect(handlers.onResumeLocalSession).toHaveBeenCalledWith(session);
  });
});

describe("任务搜索：会话正文（走后端）", () => {
  it("名字和提示词都不命中、但会话正文命中时也显示", async () => {
    invokeMock.mockResolvedValue(["/tmp/s.jsonl"]);
    renderList({
      tasks: [
        makeTask({
          name: "不相干的名字",
          prompt: "不相干的提示词",
          claudeSessionPath: "/tmp/s.jsonl",
        }),
      ],
      query: "登录页",
    });
    // 搜索带 250ms 防抖，机器忙时别用默认的 1s 超时
    await waitFor(() => expect(screen.getByText("不相干的名字")).toBeTruthy(), { timeout: 3000 });
    expect(invokeMock).toHaveBeenCalledWith("search_session_texts", {
      sessionPaths: ["/tmp/s.jsonl"],
      query: "登录页",
    });
  });

  it("后端说没命中就不显示，并给出「没有匹配的任务」", async () => {
    invokeMock.mockResolvedValue([]);
    renderList({ tasks: [makeTask({ name: "不相干的名字", prompt: "也不相干" })], query: "登录页" });
    await waitFor(() => expect(screen.getByText("没有匹配的任务")).toBeTruthy(), { timeout: 3000 });
    expect(screen.queryByText("不相干的名字")).toBeNull();
  });

  it("「本地会话」也能按会话正文搜到（不只是标题和首条消息）", async () => {
    invokeMock.mockResolvedValue(["/tmp/local.jsonl"]);
    renderList({
      tasks: [],
      localSessions: [
        {
          sessionId: "11111111-2222-3333-4444-555555555555",
          sessionPath: "/tmp/local.jsonl",
          preview: "无关的首条消息",
          updatedAt: Date.now(),
          sizeBytes: 1024,
        },
      ],
      query: "登录页",
    });
    await waitFor(() => expect(screen.getByText(/无关的首条消息/)).toBeTruthy(), {
      timeout: 3000,
    });
    expect(invokeMock).toHaveBeenCalledWith("search_session_texts", {
      sessionPaths: ["/tmp/local.jsonl"],
      query: "登录页",
    });
  });

  it("名字命中就立刻显示，不必等后端（本地同步匹配）", () => {
    invokeMock.mockResolvedValue([]);
    renderList({ tasks: [makeTask({ name: "登录页报错", prompt: "无关" })], query: "登录页" });
    expect(screen.getByText("登录页报错")).toBeTruthy();
  });
});

describe("任务搜索匹配哪些字段", () => {
  it("按名字搜得到（改过名的任务）", () => {
    renderList({
      tasks: [makeTask({ name: "登录页报错", prompt: "完全不相关的提示词" })],
      query: "登录页",
    });
    expect(screen.getByText("登录页报错")).toBeTruthy();
  });

  it("按提示词搜得到（老行为没丢）", () => {
    renderList({ tasks: [makeTask({ name: "别的名字", prompt: "修一下登录页的报错" })], query: "登录页" });
    expect(screen.getByText("别的名字")).toBeTruthy();
  });

  it("按命令搜得到（纯终端任务）", () => {
    renderList({
      tasks: [
        makeTask({ name: "terminal-1", prompt: "", agent: "shell", command: "pnpm dev" }),
      ],
      query: "pnpm",
    });
    expect(screen.getByText("terminal-1")).toBeTruthy();
  });

  it("快捷指令建的任务（prompt 为空）也能靠名字搜到", () => {
    renderList({ tasks: [makeTask({ name: "claude-123", prompt: "" })], query: "claude-123" });
    expect(screen.getByText("claude-123")).toBeTruthy();
  });

  it("都不匹配就不显示", () => {
    renderList({ tasks: [makeTask({ name: "甲", prompt: "乙", command: "丙" })], query: "丁" });
    expect(screen.queryByText("甲")).toBeNull();
  });
});
