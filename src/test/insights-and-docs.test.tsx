import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { DocTargetView, InsightProposal, InsightsSummary } from "../types";
import { InsightsTab } from "../components/autonomy/InsightsTab";
import { DocSyncSection } from "../components/autonomy/DocSyncSection";
import { actionTypeLabel, formatDurationShort, formatRate, modelSuccessRate } from "../utils/insightsFormat";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

function makeSummary(): InsightsSummary {
  return {
    days: 7,
    projectId: null,
    dateFrom: "2026-12-19",
    dateTo: "2026-12-25",
    eventsScanned: 120,
    tasksCreated: 4,
    tasksDone: 2,
    tasksFailed: 1,
    tasksCancelled: 1,
    completionRate: 0.5,
    avgDurationMs: 65000,
    avgTurns: 5.5,
    promptSubmissions: 10,
    corrections: 1,
    reasks: 2,
    thumbsUp: 3,
    thumbsDown: 1,
    routeDecisions: 4,
    routeAuto: 3,
    routeConfirm: 1,
    routeCorrections: 2,
    routeAccuracyRate: 0.5,
    models: [
      { modelId: "deepseek-fast", routed: 3, done: 2, failed: 0 },
      { modelId: "kimi-deep", routed: 1, done: 0, failed: 1 },
    ],
    byTierRouted: { fast: 3, deep: 1 },
    rulesProposed: 2,
    rulesActivated: 1,
    rulesInjected: 6,
    rulesDeprecated: 0,
    rulesRolledBack: 0,
    capGaps: 1,
    capSearched: 2,
    capAudited: 2,
    capRejected: 1,
    capInstalled: 1,
    capGenerated: 0,
    docsUpdatedFiles: 2,
    docSuggestions: 1,
    driftFound: 0,
    topErrors: [{ signature: "es_1234abcd", count: 3 }],
    daily: [
      { date: "2026-12-24", created: 1, done: 1, failed: 0 },
      { date: "2026-12-25", created: 3, done: 1, failed: 1 },
    ],
  };
}

function makeProposal(overrides: Partial<InsightProposal> = {}): InsightProposal {
  return {
    id: "pr_test001",
    createdAt: 1700000000000,
    updatedAt: 1700000000000,
    projectId: "p1",
    days: 7,
    title: "补一条构建防复发规则",
    evidence: "es_1234abcd 出现 3 次",
    hypothesis: "缺少构建命令模板",
    actionType: "rule_update",
    priority: "P1",
    effort: "小",
    suggestion: "构建失败先用临时 outDir 验证",
    status: "pending",
    statusNote: "",
    ...overrides,
  };
}

const targetList: DocTargetView[] = [
  { path: "README.md", role: "说明文档", autoUpdate: false, configured: false, exists: true, allowed: true },
  { path: "AGENTS.md", role: "权威文件", autoUpdate: false, configured: false, exists: true, allowed: false },
];

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case "telemetry_get_insights":
        return makeSummary();
      case "telemetry_list_proposals":
        return [makeProposal()];
      case "telemetry_run_review":
        return makeProposal({ id: "pr_new999", title: "新复盘候选：路由确认占比高" });
      case "telemetry_set_proposal_status": {
        const a = args as { proposalId: string; status: string };
        return makeProposal({
          id: a.proposalId,
          status: a.status,
          statusNote: a.status === "adopted" ? "已写入洞察待办，并生成 1 条「待确认」规则候选" : "",
        });
      }
      case "telemetry_export":
        return { path: "/home/.nezha/telemetry/exports/test.jsonl", count: 120, bytes: 4096, format: (args as { format: string }).format };
      case "autonomy_list_doc_targets":
        return targetList;
      case "autonomy_set_doc_target": {
        const a = args as { path: string; autoUpdate: boolean };
        if (!targetList.some((t) => t.path === a.path)) {
          throw new Error(`该路径不在活文档白名单或属于硬性禁改文档：${a.path}`);
        }
        return targetList.map((t) => (t.path === a.path ? { ...t, autoUpdate: a.autoUpdate, configured: true } : t));
      }
      case "autonomy_list_doc_backups":
        return [
          {
            backupId: "1735000000000-ab12cd",
            createdAt: 1735000000000,
            projectId: "p1",
            projectRoot: "/proj",
            reason: "活文档自动定向更新（worklog）",
            files: [{ path: "README.md", bytes: 100, mode: 420 }],
          },
        ];
      case "autonomy_restore_doc_backup":
        return { restoredFiles: ["README.md"], preRestoreBackupId: "1735000000999-zz99zz" };
      case "autonomy_drift_scan":
        return { issues: [{ file: "README.md", issue: "missing_path", detail: "src/not_exist.rs" }], scannedFiles: 2 };
      case "autonomy_run_doc_update_now":
        return { jobId: "job_doc1" };
      case "telemetry_query":
        return [{ id: "e1", ts: 1735000000000, kind: "doc.updated", data: { files: ["README.md"] } }];
      default:
        return null;
    }
  });
});

afterEach(() => cleanup());

describe("Step 12 纯格式化函数", () => {
  test("比率、耗时、模型成功率与标签映射", () => {
    expect(formatRate(0.5)).toBe("50%");
    expect(formatDurationShort(65000)).toBe("1m5s");
    expect(formatDurationShort(0)).toBe("—");
    expect(modelSuccessRate({ modelId: "m", routed: 3, done: 2, failed: 1 })).toBeCloseTo(2 / 3);
    expect(modelSuccessRate({ modelId: "m", routed: 1, done: 0, failed: 0 })).toBeNull();
    expect(actionTypeLabel("rule_update")).toBe("规则调整");
  });
});

describe("InsightsTab 看板、复盘与导出", () => {
  test("确定性聚合数字正确渲染，切换项目过滤传递 projectId", async () => {
    render(<InsightsTab projectId="p1" />);
    const cr = await screen.findByTestId("kpi-completion-rate");
    expect(cr.textContent).toBe("50%");
    expect(screen.getByTestId("kpi-route-accuracy").textContent).toBe("50%");
    expect(screen.getByText("deepseek-fast")).toBeTruthy();
    expect(screen.getByText("成功率 100%")).toBeTruthy();
    expect(screen.getByText("es_1234abcd")).toBeTruthy();

    fireEvent.click(screen.getByRole("switch", { name: "只看当前项目" }));
    await waitFor(() => {
      const calls = invokeMock.mock.calls.filter(([c]) => c === "telemetry_get_insights");
      expect((calls[calls.length - 1][1] as { projectId: string | null }).projectId).toBe("p1");
    });
  });

  test("生成复盘候选、采纳提案更新状态与导出 JSONL 路径展示", async () => {
    render(<InsightsTab projectId="p1" />);
    await screen.findByTestId("proposal-pr_test001");

    fireEvent.click(screen.getByRole("button", { name: "生成复盘候选" }));
    await screen.findByTestId("proposal-pr_new999");
    const runCalls = invokeMock.mock.calls.filter(([c]) => c === "telemetry_run_review");
    expect(runCalls[0][1]).toEqual({ projectId: null, days: 7 });

    const card = screen.getByTestId("proposal-pr_test001");
    fireEvent.click(within(card).getByRole("button", { name: "采纳" }));
    await waitFor(() => {
      const calls = invokeMock.mock.calls.filter(([c]) => c === "telemetry_set_proposal_status");
      expect(calls[calls.length - 1][1]).toEqual({ proposalId: "pr_test001", status: "adopted" });
    });
    expect(card.textContent).toContain("已采纳");
    expect(card.textContent).toContain("待确认」规则候选");

    fireEvent.click(screen.getByRole("button", { name: "导出 JSONL" }));
    const exp = await screen.findByTestId("export-result");
    expect(exp.textContent).toContain("/home/.nezha/telemetry/exports/test.jsonl");
    expect(exp.textContent).toContain("120 条事件");
  });
});

describe("DocSyncSection 活文档白名单、备份还原与漂移体检", () => {
  test("白名单开关、禁改保护展示与手动定向更新", async () => {
    render(<DocSyncSection projectId="p1" selectedTaskId="t1" />);
    const sw = await screen.findByRole("switch", { name: "自动更新 README.md" });
    expect(sw.getAttribute("aria-checked")).toBe("false");

    expect(screen.queryByRole("switch", { name: "自动更新 AGENTS.md" })).toBeNull();
    expect(screen.getByText("禁改保护")).toBeTruthy();

    fireEvent.click(sw);
    await waitFor(() => {
      const calls = invokeMock.mock.calls.filter(([c]) => c === "autonomy_set_doc_target");
      expect(calls[calls.length - 1][1]).toEqual({
        projectId: "p1",
        path: "README.md",
        autoUpdate: true,
        role: "说明文档",
      });
    });

    fireEvent.click(screen.getByRole("button", { name: "定向更新" }));
    await waitFor(() => {
      const calls = invokeMock.mock.calls.filter(([c]) => c === "autonomy_run_doc_update_now");
      expect(calls[calls.length - 1][1]).toEqual({ projectId: "p1", taskId: "t1", path: "README.md" });
    });
  });

  test("添加非法文档路径显示后端拒绝原因；备份一键还原与漂移体检可用", async () => {
    render(<DocSyncSection projectId="p1" selectedTaskId={null} />);
    await screen.findByRole("switch", { name: "自动更新 README.md" });

    fireEvent.change(screen.getByLabelText("添加活文档白名单路径"), { target: { value: "CLAUDE.md" } });
    fireEvent.click(screen.getByRole("button", { name: "加入白名单" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("硬性禁改文档");

    const backupsCard = screen.getByTestId("doc-backups-card");
    fireEvent.click(within(backupsCard).getByRole("button", { name: "一键还原" }));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c]) => c === "autonomy_restore_doc_backup")).toBe(true);
    });

    fireEvent.click(screen.getByRole("button", { name: "文档漂移体检" }));
    const drift = await screen.findByTestId("drift-result");
    expect(drift.textContent).toContain("src/not_exist.rs");
  });
});
