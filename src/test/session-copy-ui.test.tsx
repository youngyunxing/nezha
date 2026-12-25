import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { Project, UnifiedSessionRecord } from "../types";
import type { useDispatcher } from "../hooks/useDispatcher";

const invokeMock = vi.fn();
const writeTextMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

import { SessionView } from "../components/SessionView";
import { UnifiedSessionPanel } from "../components/unified/UnifiedSessionPanel";
import { SessionManageMenu } from "../components/running-view/SessionManageMenu";
import { I18nProvider } from "../i18n";
import { ToastProvider } from "../components/Toast";
import { formatTurnPairText } from "../sessionText";

function selectElementContents(el: Element) {
  const range = document.createRange();
  range.selectNodeContents(el);
  const sel = window.getSelection()!;
  sel.removeAllRanges();
  sel.addRange(range);
}

beforeEach(() => {
  invokeMock.mockReset();
  writeTextMock.mockReset();
  writeTextMock.mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    value: { writeText: writeTextMock },
    configurable: true,
  });
});

afterEach(() => {
  cleanup();
  window.getSelection()?.removeAllRanges();
});

describe("会话回放归档与抢救来源提示", () => {
  test("archive 来源显示归档徽标提示，原返回为数组时兼容不报错", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "read_session_replay") {
        return { source: "archive", messages: [{ role: "assistant", content: [{ type: "text", text: "这是归档里的完整回复" }] }] };
      }
      return null;
    });
    render(
      <I18nProvider>
        <SessionView sessionPath="/tmp/deleted-original.jsonl" themeVariant="light" />
      </I18nProvider>,
    );
    await screen.findByTestId("session-source-archive");
    expect(screen.getByText("这是归档里的完整回复")).toBeTruthy();
    expect(invokeMock.mock.calls.some(([c]) => c === "read_session_replay")).toBe(true);
    expect(screen.queryByTestId("session-source-screen")).toBeNull();
  });

  test("screen 来源显示屏幕快照抢救说明", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "read_session_replay") {
        return { source: "screen", messages: [{ role: "assistant", content: [{ type: "text", text: "快照里还原出来的句子" }] }] };
      }
      return null;
    });
    render(
      <I18nProvider>
        <SessionView sessionPath="/tmp/deleted-original.jsonl" themeVariant="light" />
      </I18nProvider>,
    );
    await screen.findByTestId("session-source-screen");
    expect(screen.getByTestId("session-source-screen").textContent).toContain("30 天保留期");
    expect(screen.getByText("快照里还原出来的句子")).toBeTruthy();
  });
});

describe("会话回放页复制按钮支持选中局部文字", () => {
  test("AI 回复：有选区只复制选区，无选区复制本条全文，复制本轮问答含提问", async () => {
    const aiRaw = "前半段重要结论。\n\n后半段细节不需要复制。";
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "read_session_replay" || cmd === "read_session_messages") {
        return {
          source: "live",
          messages: [
            { role: "user", content: [{ type: "text", text: "原始提问一二三" }] },
            { role: "assistant", content: [{ type: "text", text: aiRaw }] },
          ],
        };
      }
      return null;
    });

    const { container } = render(
      <I18nProvider>
        <SessionView sessionPath="/tmp/s.jsonl" themeVariant="light" />
      </I18nProvider>,
    );
    await screen.findByText("前半段重要结论。");

    // 选中 AI 回复的第一个 <p>（前半段），点「复制本条」只应复制选区
    const firstP = container.querySelector(".assistant-message-block .session-prose p") as HTMLElement;
    expect(firstP.textContent).toContain("前半段重要结论");
    selectElementContents(firstP);
    const copyOne = screen.getByTestId("assistant-msg-copy-btn");
    fireEvent.mouseDown(copyOne);
    fireEvent.click(copyOne);
    await waitFor(() => expect(writeTextMock).toHaveBeenCalledWith(firstP.textContent));

    // 不选中时复制本条完整回复
    window.getSelection()?.removeAllRanges();
    fireEvent.click(copyOne);
    await waitFor(() => expect(writeTextMock).toHaveBeenLastCalledWith(aiRaw));

    // 复制本轮问答：包含提问和完整回答
    fireEvent.click(screen.getByTestId("assistant-msg-copy-turn-btn"));
    await waitFor(() => expect(writeTextMock).toHaveBeenLastCalledWith(formatTurnPairText("原始提问一二三", aiRaw)));

    // 用户气泡选中部分也支持
    const userTextEl = container.querySelector(".user-msg-text") as HTMLElement;
    selectElementContents(userTextEl);
    fireEvent.click(screen.getByTestId("user-msg-copy-btn"));
    await waitFor(() => expect(writeTextMock).toHaveBeenLastCalledWith("原始提问一二三"));
  });
});

describe("会话管理菜单复制子菜单", () => {
  function renderMenu() {
    invokeMock.mockResolvedValue([
      { role: "user", content: [{ type: "text", text: "我的问题" }] },
      { role: "assistant", content: [{ type: "text", text: "AI 的详细回复" }] },
    ]);
    render(
      <I18nProvider>
        <ToastProvider>
          <div>
            <p data-testid="outside-para">这是一段被选中的内容</p>
            <SessionManageMenu
              sessionPath="/tmp/s.jsonl"
              assistantLabel="Claude Code"
              canFork={false}
              canExport={false}
              exporting={false}
              onFork={() => {}}
              onHandoff={() => {}}
              onExport={() => {}}
            />
          </div>
        </ToastProvider>
      </I18nProvider>,
    );
  }

  test("打开菜单时快照选区，显示「复制当前选中的文字」并按快照复制", async () => {
    renderMenu();
    selectElementContents(screen.getByTestId("outside-para"));
    fireEvent.click(screen.getByTitle("会话管理"));
    fireEvent.click(await screen.findByText("复制会话"));

    const selectedBtn = await screen.findByTestId("session-copy-selected-btn");
    // 打开后即使选区已变化，也按打开时快照复制
    window.getSelection()?.removeAllRanges();
    fireEvent.click(selectedBtn);
    await waitFor(() => expect(writeTextMock).toHaveBeenCalledWith("这是一段被选中的内容"));
  });

  test("无选区时不显示「复制选中」，「仅复制 AI 回复」只输出 AI 内容", async () => {
    renderMenu();
    window.getSelection()?.removeAllRanges();
    fireEvent.click(screen.getByTitle("会话管理"));
    fireEvent.click(await screen.findByText("复制会话"));

    await screen.findByTestId("session-copy-only-assistant");
    expect(screen.queryByTestId("session-copy-selected-btn")).toBeNull();
    fireEvent.click(screen.getByTestId("session-copy-only-assistant"));
    await waitFor(() => {
      const lastText = writeTextMock.mock.calls[writeTextMock.mock.calls.length - 1]?.[0] as string;
      expect(lastText).toContain("AI 的详细回复");
      expect(lastText).toContain("Claude Code");
      expect(lastText).not.toContain("我的问题");
    });
  });
});

describe("统一会话卡片复制按钮与拖选防误跳转", () => {
  test("卡片内选中文字点复制只复制选区；无选区复制完整问答；拖选后点卡片不跳转", async () => {
    const longReply = "详细回复内容一二三四五六。".repeat(40); // > 420 字触发卡片内截断
    const rec: UnifiedSessionRecord = {
      id: "us_r1",
      taskId: "t1",
      projectId: "p1",
      taskTitle: "示例任务",
      userText: "原始需求描述",
      replyText: longReply,
      status: "completed",
      source: "unified",
      createdAt: 1000,
      updatedAt: 1100,
      ...({} as Partial<UnifiedSessionRecord>),
    } as UnifiedSessionRecord;
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "unified_session_list_records") return [rec];
      return null;
    });

    const onOpenTarget = vi.fn();
    const dispatcher = {
      draft: "",
      setDraft: vi.fn(),
      snapshot: {
        queue: [],
        phase: "idle",
        queueNote: "",
        lastMessage: "",
        lastTone: "muted",
        decision: null,
      },
      submit: vi.fn(),
      confirm: vi.fn(),
      feedback: vi.fn(),
      cancelQueued: vi.fn(),
      dismissConfirm: vi.fn(),
      jumpToTaskOnly: vi.fn(),
    } as unknown as ReturnType<typeof useDispatcher>;

    render(
      <UnifiedSessionPanel
        dispatcher={dispatcher}
        tasks={[]}
        projects={[{ id: "p1", name: "Demo", path: "/tmp/demo" } as Project]}
        onOpenTarget={onOpenTarget}
      />,
    );

    await screen.findByTestId("us-copy-r-us_r1");
    const replyEl = document.querySelector(".us-reply-text") as HTMLElement;
    const textNode = replyEl.firstChild as Text;
    // 选中回复前 4 个字「详细回复」
    const range = document.createRange();
    range.setStart(textNode, 0);
    range.setEnd(textNode, 4);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);

    const copyBtn = screen.getByTestId("us-copy-r-us_r1");
    fireEvent.mouseDown(copyBtn);
    fireEvent.click(copyBtn);
    await waitFor(() => expect(writeTextMock).toHaveBeenCalledWith("详细回复"));
    expect(onOpenTarget).not.toHaveBeenCalled();

    // 有非空选区时点卡片本身不跳转
    fireEvent.click(screen.getByTestId("us-card-r-us_r1"));
    expect(onOpenTarget).not.toHaveBeenCalled();

    // 无选区时复制完整问答（用未截断的完整 replyText），点卡片正常跳转
    window.getSelection()?.removeAllRanges();
    fireEvent.click(copyBtn);
    await waitFor(() =>
      expect(writeTextMock).toHaveBeenLastCalledWith(formatTurnPairText("原始需求描述", longReply)),
    );
    fireEvent.click(screen.getByTestId("us-card-r-us_r1"));
    expect(onOpenTarget).toHaveBeenCalledTimes(1);
  });
});
