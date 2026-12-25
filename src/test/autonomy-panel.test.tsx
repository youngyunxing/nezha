import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { ErrorLibraryView, Rule, WorklogDetail, WorklogIndexRow } from "../types";
import { I18nProvider } from "../i18n";
import { AutonomyPanel } from "../components/autonomy/AutonomyPanel";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
// WorklogTab 里 MarkdownPreviewContent 的外部链接会调 opener.openUrl，测试里直接 mock
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));

function mkRule(id: string, status: Rule["status"], title: string, statement: string): Rule {
  return {
    id,
    title,
    statement,
    kind: "process",
    triggers: [{ kind: "keyword", value: "构建" }],
    scope: "project",
    projectId: "p1",
    rationale: "测试依据",
    evidence: { worklogIds: ["w1"] },
    version: 1,
    status,
    origin: "auto",
    confidence: 0.85,
    stats: { hits: 2, goodHits: 0, violations: 0 },
    createdAt: 1000,
    updatedAt: 2000,
  };
}

const state = {
  rules: [] as Rule[],
  conflict: false,
  worklogRows: [] as WorklogIndexRow[],
  worklogDetail: null as WorklogDetail | null,
  telemetryDomain: undefined as unknown,
};

beforeEach(() => {
  state.rules = [
    mkRule("r_prop", "proposed", "待确认规则", "待确认的规则内容"),
    { ...mkRule("r_act", "active", "生效中规则", "生效中的规则内容"), version: 2 },
  ];
  state.conflict = false;
  state.worklogRows = [
    {
      taskId: "t-w1",
      projectId: "p1",
      title: "登录修复记录",
      status: "done",
      version: 2,
      startedAt: 1000,
      endedAt: 2000,
      updatedAt: 2000,
      fileCount: 2,
      errorCount: 1,
      openItemsCount: 0,
      model: "deepseek-v4.1-flash",
      modelUsed: true,
    },
  ];
  state.worklogDetail = { taskId: "t-w1", projectId: "p1", markdown: "# 目标\n\n修复登录刷新\n\n<script>window.bad=1</script>" };
  state.telemetryDomain = undefined;

  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case "autonomy_list_rules":
        return state.rules;
      case "autonomy_get_overview": {
        const proposed = state.rules.filter((r) => r.status === "proposed").length;
        return {
          projectId: "p1",
          activeRules: state.rules.length - proposed,
          proposedRules: proposed,
          totalRules: state.rules.length,
          globalActiveRules: 0,
          worklogCount: state.worklogRows.length,
          errorCount: 1,
          conflict: state.conflict,
        };
      }
      case "autonomy_list_errors": {
        const view: ErrorLibraryView = {
          records: [],
          pitfalls: [],
        };
        return view;
      }
      case "autonomy_set_rule_status": {
        const { ruleId, status } = args as { ruleId: string; status: Rule["status"] };
        state.rules = state.rules.map((r) => (r.id === ruleId ? { ...r, status } : r));
        return undefined;
      }
      case "autonomy_create_rule":
        return state.rules[0];
      case "autonomy_list_rule_history":
        return [{ ...mkRule("r_act", "active", "v2 版", "新版内容"), version: 2 }, { ...mkRule("r_act", "active", "v1 版", "旧版内容"), version: 1 }];
      case "autonomy_rollback_rule":
        return mkRule("r_act", "active", "回滚后", "旧版内容");
      case "autonomy_resolve_claude_md_conflict":
        state.conflict = false;
        return undefined;
      case "autonomy_list_worklogs":
        return state.worklogRows;
      case "autonomy_get_worklog":
        return state.worklogDetail;
      case "autonomy_run_worklog_now":
        return { queued: true, jobId: "job_1", note: null };
      case "autonomy_list_jobs":
        return [
          {
            id: "job_1",
            kind: "worklog",
            projectId: "p1",
            state: "done",
            attempts: 1,
            createdAt: 1,
            updatedAt: 2,
            payload: {},
          },
        ];
      case "telemetry_query": {
        const filter = (args?.filter ?? {}) as { domain?: string | null };
        state.telemetryDomain = filter.domain ?? null;
        return [
          {
            id: "ev1",
            ts: 1700000000000,
            kind: "rule.activated",
            domain: "autonomy",
            data: { ruleId: "r_act", activatedBy: "auto" },
          },
        ];
      }
      default:
        return null;
    }
  });
});

afterEach(() => {
  cleanup();
});

function renderPanel(onJump = vi.fn()) {
  return {
    onJump,
    ...render(
      <I18nProvider>
        <AutonomyPanel projectId="p1" selectedTaskId="t-w1" width={400} onJumpToTask={onJump} />
      </I18nProvider>,
    ),
  };
}

describe("AutonomyPanel 规则 / 记录 / 审计 三 Tab", () => {
  test("默认显示规则 Tab、待确认角标与筛选切换，确认启用走 set_rule_status", async () => {
    renderPanel();
    expect(await screen.findByTestId("rules-tab")).toBeTruthy();
    expect(await screen.findByText("待确认规则")).toBeTruthy();
    expect(screen.getByText("生效中规则")).toBeTruthy();
    const badge = screen.getByLabelText("1 条规则待确认");
    expect(badge.textContent).toBe("1");

    fireEvent.click(screen.getByRole("button", { name: /待确认 1/ }));
    expect(screen.queryByText("生效中规则")).toBeNull();
    expect(screen.getByText("待确认规则")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "确认启用" }));
    await waitFor(() => {
      const call = invokeMock.mock.calls.find(([c]) => c === "autonomy_set_rule_status");
      expect(call?.[1]).toMatchObject({ ruleId: "r_prop", status: "active" });
    });
  });

  test("手动新增规则表单校验：缺触发词拒绝提交，补齐后调 create_rule 并关闭弹窗", async () => {
    renderPanel();
    await screen.findByTestId("rules-tab");
    fireEvent.click(screen.getByRole("button", { name: /新增规则/ }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.change(within(dialog).getByLabelText("规则内容"), {
      target: { value: "提交前先运行 pnpm lint 检查代码风格" },
    });
    // 未填触发词直接提交 → 报错且不调 create_rule
    fireEvent.click(within(dialog).getByRole("button", { name: "创建并启用" }));
    expect(await within(dialog).findByRole("alert")).toBeTruthy();
    expect(invokeMock.mock.calls.some(([c]) => c === "autonomy_create_rule")).toBe(false);

    fireEvent.change(within(dialog).getByLabelText("新触发关键词"), { target: { value: "lint" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "添加" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "创建并启用" }));

    await waitFor(() => expect(invokeMock.mock.calls.some(([c]) => c === "autonomy_create_rule")).toBe(true));
    const call = invokeMock.mock.calls.find(([c]) => c === "autonomy_create_rule");
    const input = (call?.[1] as { input: { statement: string; triggers: Array<{ value: string }> } }).input;
    expect(input.statement).toContain("pnpm lint");
    expect(input.triggers.map((t) => t.value)).toContain("lint");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  test("历史回滚与 CLAUDE.md 冲突解决入口", async () => {
    state.conflict = true;
    renderPanel();
    await screen.findByTestId("claude-md-conflict-banner");
    fireEvent.click(screen.getByText("以磁盘为准"));
    await waitFor(() => {
      const c = invokeMock.mock.calls.find(([cmd]) => cmd === "autonomy_resolve_claude_md_conflict");
      expect(c?.[1]).toEqual({ projectId: "p1", resolution: "use_disk" });
    });

    const card = await screen.findByTestId("rule-card-r_act");
    fireEvent.click(within(card).getByText("历史/回滚"));
    const hist = await screen.findByTestId("rule-history-r_act");
    fireEvent.click(within(hist).getByText("回滚到此版"));
    await waitFor(() => {
      const c = invokeMock.mock.calls.find(([cmd]) => cmd === "autonomy_rollback_rule");
      expect(c?.[1]).toMatchObject({ ruleId: "r_act", targetVersion: 1 });
    });
  });

  test("记录 Tab 展示列表与消毒 Markdown 预览、原文切换、打开会话与手动生成", async () => {
    const { onJump } = renderPanel();
    fireEvent.click(await screen.findByRole("tab", { name: "记录" }));
    await screen.findByTestId("worklog-detail");
    await waitFor(() => expect(document.querySelector(".au-md")).toBeTruthy());
    expect(document.querySelector(".au-md script")).toBeNull();
    expect(document.querySelector(".au-md")?.textContent).toContain("修复登录刷新");

    fireEvent.click(screen.getByRole("button", { name: "原文" }));
    expect(screen.getByText(/<script>/)).toBeTruthy();

    fireEvent.click(screen.getByText("打开对应会话"));
    expect(onJump).toHaveBeenCalledWith("t-w1");

    fireEvent.click(screen.getByRole("button", { name: /为当前会话生成/ }));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c]) => c === "autonomy_run_worklog_now")).toBe(true);
    });
  });

  test("审计 Tab 拉取作业队列与 telemetry_query，切换 domain 与展开详情", async () => {
    renderPanel();
    fireEvent.click(await screen.findByRole("tab", { name: "审计" }));
    await screen.findByTestId("audit-tab");
    await waitFor(() => expect(state.telemetryDomain).toBe("autonomy"));
    expect(screen.getByText("rule.activated")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "路由分流" }));
    await waitFor(() => expect(state.telemetryDomain).toBe("routing"));

    fireEvent.click(screen.getByText("rule.activated"));
    await waitFor(() => expect(document.querySelector(".au-pre")).toBeTruthy());
  });
});
