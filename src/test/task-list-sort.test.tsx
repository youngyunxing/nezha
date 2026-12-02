import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Task, TaskStatus } from "../types";
import { TaskList } from "../components/task-panel/TaskList";
import { I18nProvider } from "../i18n";

afterEach(cleanup);

const NOW = new Date(2026, 0, 15, 12, 0, 0).getTime();

function task(
  id: string,
  title: string,
  status: TaskStatus,
  updatedAt: number,
  order?: number,
): Task {
  return {
    id,
    projectId: "p1",
    name: title,
    prompt: title,
    agent: "claude",
    permissionMode: "full_access",
    status,
    createdAt: updatedAt,
    updatedAt,
    ...(order === undefined ? {} : { order }),
  };
}

/** 渲染一批任务，返回列表里的文字顺序（用来断言排序）。 */
function renderOrder(tasks: Task[], selectedId: string | null = null) {
  const { container } = render(
    <I18nProvider>
      <TaskList
        tasks={tasks}
        taskDisplayWindow="all"
        query=""
        selectedId={selectedId}
        isNewTask={false}
        localSessions={[]}
        selectedLocalSessionId={null}
        onSelectLocalSession={vi.fn()}
        onResumeLocalSession={vi.fn()}
        onSelectTask={vi.fn()}
        onDeleteTask={vi.fn()}
        onRestoreTask={vi.fn()}
        onResumeTask={vi.fn()}
        onToggleTaskStar={vi.fn()}
        onRenameTask={vi.fn()}
        renamingTaskId={null}
        onRenamingTaskIdChange={vi.fn()}
        onTaskDisplayWindowChange={vi.fn()}
        onReorderTasks={vi.fn()}
      />
    </I18nProvider>,
  );
  const text = container.textContent ?? "";
  const at = (title: string) => text.indexOf(title);
  return { at, text };
}

describe("任务列表排序：结束态沉底", () => {
  it("已完成的任务排在还没结束的后面（哪怕它更新时间更晚）", () => {
    const { at } = renderOrder([
      task("done1", "刚完成的", "done", NOW),
      task("run1", "还在跑的", "running", NOW - 60_000),
      task("pend1", "刚排队的", "pending", NOW - 120_000),
    ]);
    expect(at("还在跑的")).toBeGreaterThanOrEqual(0);
    expect(at("还在跑的")).toBeLessThan(at("刚完成的"));
    expect(at("刚排队的")).toBeLessThan(at("刚完成的"));
  });

  it("失败 / 已取消同样算结束态", () => {
    const { at } = renderOrder([
      task("fail1", "跑挂了的", "failed", NOW),
      task("canc1", "被取消的", "cancelled", NOW - 1000),
      task("run1", "还在跑的", "running", NOW - 60_000),
    ]);
    expect(at("还在跑的")).toBeLessThan(at("跑挂了的"));
    expect(at("还在跑的")).toBeLessThan(at("被取消的"));
  });

  it("等你 / 待恢复 仍排在最前（这次改动不动它们）", () => {
    const { at } = renderOrder([
      task("run1", "还在跑的", "running", NOW),
      task("wait1", "等你的", "input_required", NOW - 600_000),
      task("int1", "待恢复的", "interrupted", NOW - 700_000),
    ]);
    expect(at("等你的")).toBeLessThan(at("还在跑的"));
    expect(at("待恢复的")).toBeLessThan(at("还在跑的"));
  });

  it("同一档里还是按时间倒序", () => {
    const { at } = renderOrder([
      task("a", "早一点的", "running", NOW - 600_000),
      task("b", "晚一点的", "running", NOW - 60_000),
    ]);
    expect(at("晚一点的")).toBeLessThan(at("早一点的"));
  });
});

describe("恢复会话与已完成任务的分组", () => {
  it("旧 idle 会话仍在今天的已完成任务上方", () => {
    const { at, text } = renderOrder([
      task("done", "今天完成的", "done", NOW),
      task("restored", "几天前恢复的会话", "idle", NOW - 10 * 24 * 60 * 60 * 1000),
    ]);
    expect(text).toContain("活跃");
    expect(at("几天前恢复的会话")).toBeGreaterThanOrEqual(0);
    expect(at("几天前恢复的会话")).toBeLessThan(at("今天完成的"));
  });
});

describe("拖动排序与「展示范围」共存", () => {
  it("窗口外那些更旧的任务，切到「所有任务」后不会压到手排结果上面", () => {
    // 场景：用户在某个分组里拖过顺序（order 0）；另一个更旧的任务之前被展示范围挡住、
    // 没有 order。切到「所有任务」后，旧任务不该跑到手排结果前面 —— 它只是刚才没显示。
    const { at } = renderOrder([
      task("hidden", "窗口外的旧任务", "running", NOW - 900_000),
      task("ordered", "手排过的任务", "running", NOW - 600_000, 0),
    ]);
    expect(at("手排过的任务")).toBeLessThan(at("窗口外的旧任务"));
  });

  it("没排过的新任务仍在手排结果上面（新活别沉底）", () => {
    const { at } = renderOrder([
      task("new", "刚来的新任务", "running", NOW),
      task("ordered", "手排过的任务", "running", NOW - 600_000, 0),
    ]);
    expect(at("刚来的新任务")).toBeLessThan(at("手排过的任务"));
  });

  it("活跃任务按最近活跃时间上浮，旧手排位次不挡住它", () => {
    const { at } = renderOrder([
      task("first", "位次第一但较早", "running", NOW - 600_000, 0),
      task("second", "位次第二但刚活跃", "running", NOW, 1),
    ]);
    expect(at("位次第二但刚活跃")).toBeLessThan(at("位次第一但较早"));
  });

  it("已结束任务仍按手排位次，时间不参与", () => {
    const { at } = renderOrder([
      task("second", "位次第二", "done", NOW, 1),
      task("first", "位次第一", "done", NOW - 600_000, 0),
    ]);
    expect(at("位次第一")).toBeLessThan(at("位次第二"));
  });
});

describe("后台运行状态", () => {
  it("只有未选中且真实运行的任务显示后台运行，恢复待命仍显示空闲待命", () => {
    const { text } = renderOrder([
      task("pending", "启动任务", "pending", NOW),
      task("running", "运行任务", "running", NOW - 1000),
      task("idle", "待命任务", "idle", NOW - 2000),
    ]);
    expect(text.match(/后台运行/g)).toHaveLength(1);
    expect(text).toContain("启动中");
    expect(text).toContain("空闲待命");
  });

  it("当前选中的运行任务仍显示正在处理", () => {
    const { text } = renderOrder(
      [task("running", "前台任务", "running", NOW)],
      "running",
    );
    expect(text).toContain("正在处理");
    expect(text).not.toContain("后台运行");
  });

  it("等待处理和待恢复不弱化成后台运行", () => {
    const { text } = renderOrder([
      task("wait1", "等待任务", "input_required", NOW),
      task("review", "回复任务", "awaiting_review", NOW - 1000),
      task("interrupted", "中断任务", "interrupted", NOW - 2000),
    ]);
    expect(text).not.toContain("后台运行");
  });

  it("后台运行仍属于活跃任务，排在已结束任务之前", () => {
    const { at, text } = renderOrder([
      task("done", "已经结束", "done", NOW),
      task("background", "后台任务", "running", NOW - 60_000),
    ]);
    expect(text).toContain("后台运行");
    expect(at("后台任务")).toBeLessThan(at("已经结束"));
  });
});
