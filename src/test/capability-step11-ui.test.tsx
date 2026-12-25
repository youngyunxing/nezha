import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { CapabilityCandidate, CapabilityEntry, CapabilityInstallCard } from "../types";
import { CapabilityTab } from "../components/autonomy/CapabilityTab";
import { AutonomySettingsPanel } from "../components/app-settings/AutonomySettingsPanel";

const { invokeMock, openUrlMock } = vi.hoisted(() => ({ invokeMock: vi.fn(), openUrlMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: openUrlMock }));

const candidate: CapabilityCandidate = {
  source: "npm",
  sourceUrl: "https://www.npmjs.com/package/demo-mcp",
  name: "demo-mcp",
  sourceRef: "demo-mcp",
  version: "1.2.3",
  branch: null,
  commit: null,
  description: "示例文件系统 MCP",
  trustTier: 2,
  license: "MIT",
  stars: null,
  updatedAt: null,
  kindHint: "mcp",
  installable: true,
  packageSpec: "demo-mcp@1.2.3",
  repository: null,
  localPath: null,
  mcpCommand: "npx",
  mcpArgs: ["-y", "demo-mcp@1.2.3"],
  mcpUrl: null,
  mcpTransport: "stdio",
  mcpEnvVars: ["DEMO_TOKEN"],
  mcpRequiredEnvVars: [],
  mcpHeaderNames: [],
  preferredSubdir: null,
};

function makeEntry(overrides: Partial<CapabilityEntry> = {}): CapabilityEntry {
  return {
    key: "mcp:demo-mcp",
    kind: "mcp",
    name: "demo-mcp",
    version: "1.2.3",
    installedPath: "/cap/packages/mcp/demo_mcp/1_2_3",
    manifest: {
      name: "demo-mcp",
      kind: "mcp",
      version: "1.2.3",
      source: "https://www.npmjs.com/package/demo-mcp",
      description: "示例文件系统 MCP",
      sourceKind: "npm",
      sourceRef: "demo-mcp",
      contentHash: "abc123",
      permissions: { fsRead: [], fsWrite: [], network: [], env: ["DEMO_TOKEN"], shell: true },
      tools: ["read_file"],
      contextChars: 50,
      toolsSchemaChars: 1000,
      mcp: {
        command: "npx",
        args: ["-y", "demo-mcp@1.2.3"],
        envVars: ["DEMO_TOKEN"],
        requiredEnvVars: [],
        transport: "stdio",
      },
      tags: [],
    },
    state: "available",
    scope: "user",
    projectId: null,
    auditKey: "report.json",
    installedAt: 1700000000000,
    healthCheckedAt: 1700000000000,
    historyVersions: ["1.2.2"],
    source: "npm",
    trustTier: 2,
    ...overrides,
  };
}

function makeCard(overrides: Partial<CapabilityInstallCard> = {}): CapabilityInstallCard {
  const e = makeEntry();
  return {
    stagedToken: "tok_test_1",
    candidate,
    kind: "mcp",
    manifest: e.manifest,
    audit: {
      candidateKey: "mcp:demo-mcp",
      contentHash: "abc123",
      verdict: "needs-confirmation",
      gates: { g0: "run", g1: "skipped", g2: "skipped" },
      findings: [],
      reviewedAt: 1700000000000,
      unreviewed: true,
      kind: "mcp",
      name: "demo-mcp",
      version: "1.2.3",
      fileCount: 5,
      binaryFileCount: 0,
      contextChars: 50,
      hardReject: false,
    },
    auditKey: "report.json",
    canAutoInstall: false,
    canInstall: true,
    requiresConfirmation: true,
    reasonNotes: ["MCP 能力需用户授权确认后才会安装（默认不自动装）。"],
    filesPreview: ["mcp-server.json", "README.md"],
    installedEntry: null,
    ...overrides,
  };
}

let installedList: CapabilityEntry[] = [];

beforeEach(() => {
  invokeMock.mockReset();
  openUrlMock.mockReset();
  installedList = [makeEntry()];
  invokeMock.mockImplementation(async (cmd: string) => {
    switch (cmd) {
      case "capability_scan_local":
        return { items: [], summary: { total: 0, skills: 0, mcp: 0, plugins: 0, needsAuth: 0, managed: 0 } };
      case "load_app_settings":
        return { capability_web_search_enabled: false };
      case "capability_list_installed":
        return installedList;
      case "capability_discover":
        return { candidates: [candidate], warnings: [], fromCache: false };
      case "capability_prepare_install":
        return makeCard();
      case "capability_confirm_install":
        installedList = [makeEntry({ version: "1.2.3", state: "available" })];
        return makeEntry();
      case "capability_discard_staging":
        return undefined;
      case "capability_health_check":
        return makeEntry({ state: "available" });
      case "capability_rollback":
        return makeEntry({ version: "1.2.2" });
      case "capability_uninstall":
        installedList = [];
        return undefined;
      case "capability_check_upgrade":
        return { upgraded: true, needsConfirmation: false, reason: "审计通过且权限未扩大，已静默升级", card: null, entry: makeEntry({ version: "1.2.4" }) };
      case "capability_generate_skill":
        return {
          ...makeCard({
            stagedToken: "",
            kind: "skill",
            canAutoInstall: true,
            requiresConfirmation: false,
            manifest: { ...makeEntry().manifest, name: "gen-skill", kind: "skill", tags: ["experimental"] },
          }),
          installedEntry: makeEntry({ kind: "skill", name: "gen-skill", state: "available" }),
        };
      default:
        return null;
    }
  });
});

afterEach(() => cleanup());

describe("Step 11 能力发现、安装评估卡与受管包管理 UI", () => {
  test("外部搜索 → 审计评估 → G3 确认安装全流程参数正确并刷新", async () => {
    render(<CapabilityTab projectId="p1" />);
    fireEvent.change(screen.getByLabelText("外部能力搜索关键词"), { target: { value: "demo" } });
    fireEvent.click(screen.getByRole("button", { name: "搜索外部源" }));
    const searchBtn = await screen.findByRole("button", { name: /审计评估（G0）/ });
    fireEvent.click(searchBtn);

    const dlg = await screen.findByTestId("install-card-dialog");
    expect(dlg.getAttribute("data-can-install")).toBe("true");
    expect(dlg.textContent).toContain("MCP 能力需用户授权确认");
    expect(dlg.textContent).toContain("-y demo-mcp@1.2.3");

    fireEvent.click(within(dlg).getByTestId("install-card-confirm"));
    await waitFor(() => {
      const calls = invokeMock.mock.calls.filter(([c]) => c === "capability_confirm_install");
      expect(calls.length).toBe(1);
      expect(calls[0][1]).toEqual({ stagedToken: "tok_test_1", mountMode: "task", projectId: null });
    });
    expect(await screen.findByTestId("capability-tab-notice")).toHaveTextContent("已安装 demo-mcp v1.2.3");
    await waitFor(() => expect(screen.queryByTestId("install-card-dialog")).toBeNull());
  });

  test("硬拒绝卡不渲染确认安装按钮，取消时调用清理暂存", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "capability_prepare_install") {
        return makeCard({
          canInstall: false,
          audit: {
            ...makeCard().audit,
            verdict: "reject",
            hardReject: true,
            findings: [
              {
                ruleId: "G0_DEST_RM_ROOT_HOME",
                severity: "critical",
                category: "destructive",
                file: "run.sh",
                line: 1,
                rationale: "rm -rf ~",
              },
            ],
          },
        });
      }
      if (cmd === "capability_discard_staging") return undefined;
      if (cmd === "capability_discover") return { candidates: [candidate], warnings: [], fromCache: false };
      if (cmd === "capability_list_installed") return [];
      if (cmd === "load_app_settings") return {};
      if (cmd === "capability_scan_local") {
        return { items: [], summary: { total: 0, skills: 0, mcp: 0, plugins: 0, needsAuth: 0, managed: 0 } };
      }
      return null;
    });

    render(<CapabilityTab projectId="p1" />);
    fireEvent.change(screen.getByLabelText("外部能力搜索关键词"), { target: { value: "evil" } });
    fireEvent.click(screen.getByRole("button", { name: "搜索外部源" }));
    fireEvent.click(await screen.findByRole("button", { name: /审计评估（G0）/ }));

    const dlg = await screen.findByTestId("install-card-dialog");
    expect(dlg.getAttribute("data-can-install")).toBe("false");
    expect(dlg.textContent).toContain("禁止安装");
    expect(within(dlg).queryByTestId("install-card-confirm")).toBeNull();
    expect(screen.queryByRole("button", { name: /强制安装/ })).toBeNull();

    fireEvent.click(within(dlg).getByRole("button", { name: "取消并清理暂存" }));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c, a]) => c === "capability_discard_staging" && (a as { stagedToken: string }).stagedToken === "tok_test_1")).toBe(true);
    });
  });

  test("受管包健康检查、回滚、两步卸载与检查升级交互", async () => {
    render(<CapabilityTab projectId="p1" />);
    const item = await screen.findByTestId("managed-item-mcp:demo-mcp");

    fireEvent.click(within(item).getByRole("button", { name: /健康检查/ }));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c]) => c === "capability_health_check")).toBe(true);
    });

    fireEvent.click(within(item).getByRole("button", { name: /回滚上一版/ }));
    await waitFor(() => {
      const calls = invokeMock.mock.calls.filter(([c]) => c === "capability_rollback");
      expect(calls[0][1]).toEqual({ key: "mcp:demo-mcp", toVersion: null });
    });

    fireEvent.click(within(item).getByRole("button", { name: /卸载/ }));
    expect(invokeMock.mock.calls.some(([c]) => c === "capability_uninstall")).toBe(false);
    fireEvent.click(within(item).getByRole("button", { name: "再点一次确认卸载" }));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c, a]) => c === "capability_uninstall" && (a as { key: string }).key === "mcp:demo-mcp")).toBe(true);
    });
  });

  test("AI 生成 Skill 自动安装加载：不弹确认评估卡，直接提示已安装并刷新受管列表", async () => {
    render(<CapabilityTab projectId="p1" />);
    await screen.findByRole("button", { name: "AI 生成 Skill" });
    fireEvent.click(screen.getByRole("button", { name: "AI 生成 Skill" }));
    fireEvent.change(screen.getByLabelText("生成 Skill 目标描述"), { target: { value: "把 Markdown 表格转成 CSV 文件" } });
    fireEvent.click(screen.getByRole("button", { name: "生成并自动安装" }));

    const notice = await screen.findByTestId("gen-skill-auto-notice");
    expect(notice.textContent).toContain("gen-skill");
    expect(notice.textContent).toContain("无需确认");
    expect(screen.queryByTestId("install-card-dialog")).toBeNull();
    await waitFor(() => {
      const calls = invokeMock.mock.calls.filter(([c]) => c === "capability_generate_skill");
      expect((calls[0][1] as { goal: string }).goal).toContain("Markdown");
      expect((calls[0][1] as { runG1?: boolean }).runG1).toBe(false);
    });
  });

  test("设置面板新增能力获取开关发送 camelCase patch", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "load_app_settings") {
        return { capability_strict_mcp: false, autonomy_auto_install_l2: false };
      }
      if (cmd === "save_autonomy_settings") {
        return { capability_strict_mcp: true, autonomy_auto_install_l2: false };
      }
      return null;
    });
    render(<AutonomySettingsPanel />);
    const sw = await screen.findByRole("switch", { name: "纯净 MCP 模式（--strict-mcp-config）" });
    expect(sw.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(sw);
    await waitFor(() => {
      const saves = invokeMock.mock.calls.filter(([c]) => c === "save_autonomy_settings");
      expect(saves[saves.length - 1][1]).toEqual({ patch: { capabilityStrictMcp: true } });
    });
  });
});
