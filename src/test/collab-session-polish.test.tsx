import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../i18n";
import { CollabStatusBanner } from "../components/collab/CollabStatusBanner";
import { CollabMarkdown } from "../components/collab/CollabMarkdown";
import { renderChatMarkdownHtml } from "../utils/markdownSafe";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { CollabRunRecord } from "../types";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(async () => undefined) }));

function mkRun(overrides: Partial<CollabRunRecord> = {}): CollabRunRecord {
  return {
    runId: "run_polish",
    projectId: "p1",
    objective: "小红书视频协同与图文自动化",
    originalPrompt: "小红书视频协同与图文自动化",
    stage: "executing",
    statusNote: "执行中 · 已运行 12 秒",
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
    steerMessages: [],
    ...overrides,
  };
}

function renderSession(run: CollabRunRecord, extra: Partial<React.ComponentProps<typeof CollabStatusBanner>> = {}) {
  return render(
    <I18nProvider>
      <CollabStatusBanner
        run={run}
        visible
        sessionView
        tasks={[]}
        onClose={vi.fn()}
        onJumpTask={vi.fn()}
        onCancel={vi.fn()}
        onResume={vi.fn()}
        onFinishNow={vi.fn()}
        onSteer={vi.fn(async () => ({ ok: true }))}
        {...extra}
      />
    </I18nProvider>,
  );
}

describe("协同总入口会话渲染与体验美化", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    // 模拟测试里常见的无返回值 invoke（返回 undefined 也不允许抛 .then of undefined）
    invokeMock.mockReturnValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: vi.fn(async () => undefined) },
      configurable: true,
    });
  });

  afterEach(() => {
    cleanup();
    window.getSelection()?.removeAllRanges();
  });

  it("renderChatMarkdownHtml 正确渲染粗体/代码/列表并保留单换行，且 DOMPurify 拦截 XSS 与危险链接", () => {
    const html = renderChatMarkdownHtml(
      "**重点** 已改 `src/login.ts`\n接着这一行不换段\n\n- 第一条\n- 第二条\n\n<script>alert(1)</script><img src=x onerror=\"alert(2)\">[坏链接](javascript:alert(3))",
    );
    expect(html).toContain("<strong>重点</strong>");
    expect(html).toContain("<code>src/login.ts</code>");
    expect(html).toContain("<ul>");
    expect(html).toContain("<li>第一条</li>");
    // breaks: true 保证单个换行变成 <br>，不被并成同一行
    expect(html).toMatch(/<br\s*\/?>/);
    expect(html).not.toContain("<script");
    expect(html).not.toContain("onerror");
    expect(html.toLowerCase()).not.toMatch(/href\s*=\s*["']?\s*javascript:/);
  });

  it("协同总控气泡走 Markdown 渲染不再裸露 ** 符号；用户自己发的原话仍保留纯文本不解析", () => {
    const r = mkRun({
      steerMessages: [
        { id: "u1", role: "user", text: "请保留 **原文符号** 不要转义", createdAt: 1700000000000 },
        {
          id: "h1",
          role: "hub",
          text: "已改好 **登录页** 样式，见 `login.tsx`：\n\n- 深色背景\n- 圆角卡片",
          createdAt: 1700000060000,
        },
      ],
    });
    renderSession(r);

    const userMsg = screen.getByTestId("collab-steer-msg-user");
    expect(userMsg.textContent).toContain("**原文符号**"); // 用户原文原样展示
    expect(userMsg.querySelector("strong")).toBeNull();

    const hubMsg = screen.getByTestId("collab-steer-msg-hub");
    const md = hubMsg.querySelector(".cl-md .md-preview") as HTMLElement;
    expect(md).toBeTruthy();
    expect(md.querySelector("strong")?.textContent).toBe("登录页");
    expect(md.querySelector("code")?.textContent).toBe("login.tsx");
    expect(md.querySelectorAll("li")).toHaveLength(2);
    expect(hubMsg.textContent).not.toContain("**"); // 不再裸露 Markdown 星号
    expect(hubMsg.querySelector(".cl-msg-time")).toBeTruthy();
  });

  it("总控气泡里的外部链接点击走系统浏览器 openUrl 并阻止 WebView 内跳转，危险协议不打开", async () => {
    const { container } = render(
      <CollabMarkdown text={'请看 [官方文档](https://example.com/guide) 和 [危险链接](javascript:alert(1))'} />,
    );
    const goodLink = screen.getByRole("link", { name: "官方文档" });
    expect(fireEvent.click(goodLink)).toBe(false);
    expect(openUrl).toHaveBeenCalledWith("https://example.com/guide");

    const badLink = container.querySelector('a[href^="javascript:"]');
    // DOMPurify 已剥掉 javascript: href，若还有 a 标签点击也不会触发 openUrl
    vi.mocked(openUrl).mockClear();
    if (badLink) fireEvent.click(badLink);
    expect(openUrl).not.toHaveBeenCalled();
  });

  it("智能钉底：用户在底部时新汇报自动跟随；往上翻历史时新汇报不拽屏并显示「回到底部」按钮", () => {
    const base = mkRun({
      steerMessages: [
        { id: "m1", role: "user", text: "第一条问题", createdAt: 1 },
        { id: "m2", role: "hub", text: "第一条回复", createdAt: 2 },
      ],
    });
    const view = renderSession(base);
    const thread = screen.getByTestId("collab-steer-thread") as HTMLDivElement;
    Object.defineProperty(thread, "scrollHeight", { value: 1200, configurable: true });
    Object.defineProperty(thread, "clientHeight", { value: 400, configurable: true });

    // 初始在底部：新消息自动滚底
    thread.scrollTop = 800;
    const next1 = mkRun({
      steerMessages: [...base.steerMessages!, { id: "m3", role: "hub", text: "第二条自动汇报", createdAt: 3 }],
    });
    view.rerender(
      <I18nProvider>
        <CollabStatusBanner
          run={next1}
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
    expect(thread.scrollTop).toBe(1200);
    expect(screen.queryByTestId("collab-jump-bottom-btn")).toBeNull();

    // 用户往上翻历史（距底部 700px > 56px 阈值）
    thread.scrollTop = 100;
    fireEvent.scroll(thread);
    const next2 = mkRun({
      steerMessages: [...next1.steerMessages!, { id: "m4", role: "hub", text: "第三条自动汇报", createdAt: 4 }],
    });
    view.rerender(
      <I18nProvider>
        <CollabStatusBanner
          run={next2}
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
    expect(thread.scrollTop).toBe(100); // 不被拽到底部
    const btn = screen.getByTestId("collab-jump-bottom-btn");
    fireEvent.click(btn);
    expect(thread.scrollTop).toBe(1200);
    expect(screen.queryByTestId("collab-jump-bottom-btn")).toBeNull();
  });

  it("总控思考期间输入框不锁死可先写下一句；发送即清空、失败退回且不覆盖新草稿", async () => {
    let resolveFirst: ((v: { ok: boolean; error?: string }) => void) | null = null;
    const onSteer = vi
      .fn()
      .mockImplementationOnce(
        () =>
          new Promise<{ ok: boolean; error?: string }>((resolve) => {
            resolveFirst = resolve;
          }),
      )
      .mockResolvedValueOnce({ ok: false, error: "模型源暂时超时" });

    renderSession(mkRun(), { onSteer });
    const input = screen.getByTestId("collab-steer-input") as HTMLTextAreaElement;

    fireEvent.change(input, { target: { value: "先让图文发布继续" } });
    fireEvent.keyDown(input, { key: "Enter" });
    // 按下即清空输入框，thinking 气泡出现，输入框仍可编辑
    expect(input.value).toBe("");
    expect(input.disabled).toBe(false);
    expect(screen.getByTestId("collab-steer-thinking")).toBeTruthy();

    // 总控还没想完，先打下一句话；返回 ok:true 后新草稿保留不被抹掉
    fireEvent.change(input, { target: { value: "顺便把封面改成浅色" } });
    await act(async () => {
      resolveFirst!({ ok: true });
    });
    await waitFor(() => expect(screen.queryByTestId("collab-steer-thinking")).toBeNull());
    expect(input.value).toBe("顺便把封面改成浅色");

    // 再发一条，期间没有打新草稿时失败退回原文；这里先留着新草稿触发失败也不覆盖
    fireEvent.keyDown(input, { key: "Enter" });
    expect(input.value).toBe(""); // 发送即清空
    await waitFor(() => expect(screen.getByTestId("collab-steer-error").textContent).toContain("模型源暂时超时"));
    expect(input.value).toBe("顺便把封面改成浅色"); // 退回失败原草稿
  });
});
