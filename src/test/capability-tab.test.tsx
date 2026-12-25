import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { AuditReport, LocalCatalogView } from "../types";
import { CapabilityTab } from "../components/autonomy/CapabilityTab";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

const catalog: LocalCatalogView = {
  items: [
    {
      key: "skill:pdf-tool",
      kind: "skill",
      name: "pdf-tool",
      description: "提取 PDF 文本",
      scope: "user",
      source: "local",
      contextChars: 400,
      envKeys: [],
      argCount: 0,
      needsAuth: false,
      state: "available",
      managedByNezha: false,
    },
    {
      key: "mcp:user:playwright",
      kind: "mcp",
      name: "playwright",
      description: "stdio 浏览器 MCP",
      scope: "user",
      source: "local",
      contextChars: 0,
      envKeys: ["BROWSER_TOKEN"],
      argCount: 2,
      needsAuth: false,
      state: "available",
      managedByNezha: false,
    },
  ],
  summary: { total: 2, skills: 1, mcp: 1, plugins: 0, needsAuth: 0, managed: 0 },
};

function makeReport(overrides: Partial<AuditReport> = {}): AuditReport {
  return {
    candidateKey: "skill:pdf-tool",
    contentHash: "abcdef0123456789",
    verdict: "pass",
    gates: { g0: "run", g1: "skipped", g2: "skipped" },
    findings: [],
    reviewedAt: 1700000000000,
    unreviewed: true,
    kind: "skill",
    name: "pdf-tool",
    version: "local",
    fileCount: 2,
    binaryFileCount: 0,
    contextChars: 400,
    hardReject: false,
    ...overrides,
  };
}

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case "capability_scan_local":
        return catalog;
      case "capability_audit_local_item":
        return makeReport({
          candidateKey: String((args as { key: string }).key),
          gates: { g0: "run", g1: (args as { runG1?: boolean }).runG1 ? "run" : "skipped", g2: "skipped" },
          unreviewed: !(args as { runG1?: boolean }).runG1,
          findings: [
            {
              ruleId: "G0_EXFIL_ENV_DUMP",
              severity: "medium",
              category: "exfil",
              file: "run.py",
              line: 12,
              snippet: "print(process.env)",
              rationale: "测试发现项说明",
            },
          ],
        });
      case "capability_audit_path": {
        const p = String((args as { path: string }).path);
        if (p.includes("etc")) throw new Error("路径不在允许审计范围内");
        return makeReport({ candidateKey: "path:dir", name: "custom-dir", verdict: "reject", hardReject: true });
      }
      case "capability_list_audits":
        return [makeReport({ verdict: "pass-with-restrictions", reviewedAt: 1700000001000 })];
      default:
        return null;
    }
  });
});

afterEach(() => cleanup());

describe("CapabilityTab（本机目录 + G0/G1 审计展示）", () => {
  test("加载本机能力并支持类型筛选与搜索", async () => {
    render(<CapabilityTab projectId="p1" />);
    await screen.findByText("pdf-tool");
    expect(screen.getByText("playwright")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /^MCP / }));
    expect(screen.queryByText("pdf-tool")).toBeNull();
    expect(screen.getByText("playwright")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /^全部 / }));
    fireEvent.change(screen.getByLabelText("搜索本机能力"), { target: { value: "PDF 文本" } });
    expect(screen.getByText("pdf-tool")).toBeTruthy();
    expect(screen.queryByText("playwright")).toBeNull();
  });

  test("默认 G0 快速审计渲染报告、门禁与 findings，开启 G1 勾选后参数传递正确", async () => {
    render(<CapabilityTab projectId="p1" />);
    await screen.findByText("pdf-tool");
    fireEvent.click(screen.getAllByRole("button", { name: "G0 审计" })[0]);
    const card = await screen.findByTestId("audit-report-card");
    expect(card.textContent).toContain("审计通过");
    expect(card.textContent).toContain("run.py:12");
    expect(card.textContent).toContain("测试发现项说明");

    fireEvent.click(screen.getByLabelText(/同时跑 G1 智能体安全审计/));
    const item = screen.getByTestId("cap-item-skill:pdf-tool");
    fireEvent.click(within(item).getByRole("button", { name: "G0+G1 审计" }));
    await waitFor(() => {
      const calls = invokeMock.mock.calls.filter(([c]) => c === "capability_audit_local_item");
      const last = calls[calls.length - 1][1] as { runG1: boolean };
      expect(last.runG1).toBe(true);
    });
  });

  test("硬拒绝报告显示不可绕过提示且无强制安装按钮", async () => {
    render(<CapabilityTab projectId="p1" />);
    await screen.findByLabelText("待审计目录路径");
    fireEvent.change(screen.getByLabelText("待审计目录路径"), { target: { value: "/tmp/malicious-skill" } });
    fireEvent.click(screen.getByRole("button", { name: "审计该目录" }));
    const card = await screen.findByTestId("audit-report-card");
    expect(card.getAttribute("data-verdict")).toBe("reject");
    expect(card.textContent).toContain("硬拒绝");
    expect(screen.queryByRole("button", { name: /强制安装/ })).toBeNull();
  });

  test("越权目录报错展示错误提示，历史报告可加载并查看", async () => {
    render(<CapabilityTab projectId="p1" />);
    await screen.findByLabelText("待审计目录路径");
    fireEvent.change(screen.getByLabelText("待审计目录路径"), { target: { value: "/etc/passwd" } });
    fireEvent.click(screen.getByRole("button", { name: "审计该目录" }));
    expect(await screen.findByRole("alert")).toBeTruthy();

    const item = screen.getByTestId("cap-item-skill:pdf-tool");
    fireEvent.click(within(item).getByText("历史报告"));
    const hist = await screen.findByTestId("cap-history-skill:pdf-tool");
    fireEvent.click(within(hist).getByRole("button", { name: "查看" }));
    await waitFor(() => {
      expect(screen.getByTestId("audit-report-card").textContent).toContain("受限放行");
    });
  });
});
