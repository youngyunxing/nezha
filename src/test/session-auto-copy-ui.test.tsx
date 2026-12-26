import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../i18n";
import { CollabStatusBanner } from "../components/collab/CollabStatusBanner";
import { SessionView } from "../components/SessionView";
import { LocalSessionView } from "../components/LocalSessionView";
import { UnifiedSessionPanel } from "../components/unified/UnifiedSessionPanel";
import type { CollabRunRecord, UnifiedSessionRecord } from "../types";
import type { useDispatcher } from "../hooks/useDispatcher";

type DispatcherApi = ReturnType<typeof useDispatcher>;

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

const writeTextMock = vi.fn(async (_text: string) => {});

function selectInElement(el: HTMLElement, start: number, end: number) {
  const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
  const firstText = walker.nextNode();
  if (!firstText) throw new Error("no text node in element");
  const range = document.createRange();
  range.setStart(firstText, start);
  range.setEnd(firstText, end);
  const sel = window.getSelection()!;
  sel.removeAllRanges();
  sel.addRange(range);
  document.dispatchEvent(new Event("selectionchange"));
}

async function settleAfterPointerUp(target: Element) {
  fireEvent.pointerUp(document, { button: 0 });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 260));
  });
  void target;
}

function mkRun(): CollabRunRecord {
  return {
    runId: "run_copy",
    projectId: "p1",
    objective: "演示协同需求",
    originalPrompt: "演示协同需求",
    stage: "executing",
    statusNote: "执行中",
    limits: { maxSubtasks: 4, maxFixRounds: 10, maxDurationMinutes: 0, maxTotalTokens: 10000, maxEstimatedCostUsd: 5 },
    parallelWorkers: false,
    verifyCommand: null,
    allowVerify: false,
    permissionMode: "full_access",
    modelId: null,
    plan: null,
    executorTaskId: "t1",
    workerTaskIds: ["t1"],
    fixRoundsCompleted: 0,
    reviews: [],
    startedAt: 1000,
    updatedAt: 2000,
    stageStartedAt: 1000,
    executorStartedAt: 1000,
    budgetWindowStartedAt: 1000,
    budgetPauseReason: null,
    pausedFromStage: null,
    error: null,
    usedTotalTokens: 0,
    steerMessages: [
      { id: "m1", role: "user", text: "帮我把登录页改成深色", createdAt: 1100 },
      { id: "m2", role: "hub", text: "已收到并安排执行器把登录页改成深色主题", createdAt: 1200 },
    ],
  };
}

function mkStubDispatcher(): DispatcherApi {
  return {
    draft: "",
    setDraft: vi.fn(),
    snapshot: {
      phase: "idle",
      queue: [],
      queueNote: "",
      lastMessage: "",
      decision: null,
    },
    submit: vi.fn(async () => {}),
    confirm: vi.fn(async () => {}),
    feedback: vi.fn(),
    cancelQueued: vi.fn(),
    dismissConfirm: vi.fn(),
    jumpToTaskOnly: vi.fn(),
  } as unknown as DispatcherApi;
}

describe("各会话界面选中文字自动复制到剪贴板", () => {
  beforeEach(() => {
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: writeTextMock },
      configurable: true,
    });
    writeTextMock.mockClear();
    invokeMock.mockReset();
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "load_app_settings") return { terminal_copy_on_select: true };
      if (cmd === "read_session_replay") {
        return {
          source: "live",
          messages: [
            { role: "user", content: [{ type: "text", text: "会话记录里的原始需求文本" }] },
            { role: "assistant", content: [{ type: "text", text: "这是会话助手给出的实现总结与说明" }] },
          ],
        };
      }
      if (cmd === "unified_session_list_records") {
        const rec: UnifiedSessionRecord = {
          id: "ur_copy_1",
          requestId: "req_copy_1",
          taskTitle: "统一入口会话",
          userText: "统一入口收到的需求",
          replyText: "统一入口给出的回复内容已准备好",
          status: "done",
          source: "wechat",
          createdAt: 1000,
          updatedAt: 2000,
        };
        return [rec];
      }
      return null;
    });
  });

  afterEach(() => {
    cleanup();
    window.getSelection()?.removeAllRanges();
  });

  it("协同总入口会话（sessionView）选中对话文字松手即自动复制", async () => {
    render(
      <I18nProvider>
        <CollabStatusBanner
          run={mkRun()}
          visible
          sessionView
          tasks={[]}
          onClose={vi.fn()}
          onJumpTask={vi.fn()}
          onCancel={vi.fn()}
          onResume={vi.fn()}
          onFinishNow={vi.fn()}
          onSteer={vi.fn(async () => ({ ok: true }))}
        />
      </I18nProvider>,
    );

    const bubbles = document.querySelectorAll(".cl-steer-text");
    expect(bubbles.length).toBeGreaterThanOrEqual(2);
    const hubBubble = bubbles[bubbles.length - 1] as HTMLElement;
    const text = hubBubble.textContent!;
    const start = text.indexOf("把登录页改成深色");
    expect(start).toBeGreaterThanOrEqual(0);

    fireEvent.pointerDown(hubBubble, { button: 0 });
    selectInElement(hubBubble, start, start + "把登录页改成深色".length);
    await settleAfterPointerUp(hubBubble);

    expect(writeTextMock).toHaveBeenCalledWith("把登录页改成深色");
  });

  it("任务会话记录（SessionView）与本地会话回放（LocalSessionView 复用）都自动复制选中文字", async () => {
    render(
      <I18nProvider>
        <SessionView sessionPath="/tmp/session-copy-a.jsonl" themeVariant="light" active />
      </I18nProvider>,
    );
    const el1 = await screen.findByText("这是会话助手给出的实现总结与说明");
    const start1 = el1.textContent!.indexOf("实现总结");
    fireEvent.pointerDown(el1, { button: 0 });
    selectInElement(el1, start1, start1 + 4);
    await settleAfterPointerUp(el1);
    expect(writeTextMock).toHaveBeenCalledWith("实现总结");

    writeTextMock.mockClear();
    cleanup();
    render(
      <I18nProvider>
        <LocalSessionView
          session={{
            sessionId: "s-copy-local",
            sessionPath: "/tmp/session-copy-b.jsonl",
            preview: "本地会话预览",
            updatedAt: 1,
            sizeBytes: 100,
          }}
          themeVariant="light"
          onResume={vi.fn()}
          active
        />
      </I18nProvider>,
    );
    const el2 = await screen.findByText("会话记录里的原始需求文本");
    const start2 = el2.textContent!.indexOf("原始需求");
    fireEvent.pointerDown(el2, { button: 0 });
    selectInElement(el2, start2, start2 + 4);
    await settleAfterPointerUp(el2);
    expect(writeTextMock).toHaveBeenCalledWith("原始需求");
  });

  it("右侧统一会话（UnifiedSessionPanel）选中回复内容自动复制", async () => {
    render(
      <I18nProvider>
        <UnifiedSessionPanel
          dispatcher={mkStubDispatcher()}
          tasks={[]}
          projects={[]}
          onOpenTarget={vi.fn()}
          active
        />
      </I18nProvider>,
    );

    await screen.findByText("统一入口给出的回复内容已准备好");
    const target = document.querySelector<HTMLElement>(".us-reply-text")!;
    const text = target.textContent!;
    const start = text.indexOf("回复内容");
    expect(start).toBeGreaterThanOrEqual(0);
    fireEvent.pointerDown(target, { button: 0 });
    selectInElement(target, start, start + 4);
    await settleAfterPointerUp(target);

    expect(writeTextMock).toHaveBeenCalledWith("回复内容");
  });
});
