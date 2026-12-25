import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { LocalCapabilityItem, Rule } from "../types";
import { RulesTab } from "../components/autonomy/RulesTab";
import { CapabilityLocalCatalog } from "../components/autonomy/capability/CapabilityLocalCatalog";
import { capabilityLayerLabel, ruleScopeLabelZh } from "../utils/ruleCategory";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

function mkRule(id: string, scope: string, category?: string): Rule {
  return {
    id,
    title: `规则-${id}`,
    statement: `${id} 的规则内容`,
    kind: "process",
    triggers: [{ kind: "keyword", value: "git" }],
    scope: scope as Rule["scope"],
    projectId: scope === "project" ? "p1" : null,
    category: category ?? null,
    rationale: "测试",
    evidence: { worklogIds: ["w1"] },
    version: 1,
    status: "active",
    origin: "auto",
    confidence: 0.8,
    stats: { hits: 0, goodHits: 0, violations: 0 },
    createdAt: 1,
    updatedAt: 1,
  };
}

function mkCap(key: string, name: string, categories: string[], opts?: Partial<LocalCapabilityItem>): LocalCapabilityItem {
  return {
    key,
    kind: "skill",
    name,
    description: `${name} 描述`,
    scope: "user",
    source: "local",
    argCount: 0,
    envKeys: [],
    needsAuth: false,
    state: "available",
    managedByNezha: true,
    contextChars: 100,
    categories,
    ...opts,
  };
}

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "autonomy_list_rules") {
      return [
        mkRule("r_p", "project"),
        mkRule("r_c", "category", "git"),
        mkRule("r_g", "global"),
      ];
    }
    if (cmd === "autonomy_get_overview") {
      return { projectId: "p1", activeRules: 1, proposedRules: 0, totalRules: 1, globalActiveRules: 1, worklogCount: 0, errorCount: 0, conflict: false };
    }
    if (cmd === "autonomy_list_errors") {
      return { records: [], pitfalls: [] };
    }
    if (cmd === "capability_scan_local") {
      return {
        items: [
          mkCap("skill:g", "git-flow", ["git"], { managedByNezha: true }),
          mkCap("skill:q", "quant-factor", ["quant"], { managedByNezha: true }),
          mkCap("skill:u", "user-native-ui", [], { managedByNezha: false, categories: undefined, scope: "user" }),
        ],
        summary: { total: 3, skills: 3, mcp: 0, plugins: 0, needsAuth: 0, managed: 2 },
      };
    }
    return null;
  });
});

afterEach(() => {
  cleanup();
});

describe("三层记忆与 Skill/MCP 分类分层 UI", () => {
  test("层级与分类标签纯函数映射符合三层模型", () => {
    expect(ruleScopeLabelZh({ scope: "category", category: "git" })).toBe("分类·Git");
    expect(ruleScopeLabelZh({ scope: "global" })).toBe("全局");
    expect(ruleScopeLabelZh({ scope: "project" })).toBe("项目");
    expect(capabilityLayerLabel({ scope: "project", projectId: "p1", categories: ["git"] })).toBe("项目层");
    expect(capabilityLayerLabel({ scope: "user", managedByNezha: true, categories: ["git"] })).toBe("分类层·按需");
    expect(capabilityLayerLabel({ scope: "user", managedByNezha: false, categories: [] })).toBe("全局层（原生）");
  });

  test("RulesTab 显示分类徽标，层级筛选 chips 过滤无 switch", async () => {
    render(<RulesTab projectId="p1" />);
    await screen.findByText("r_c 的规则内容");
    expect(screen.getByText("分类·Git")).toBeTruthy();
    expect(document.querySelectorAll('[role="switch"]').length).toBe(0);

    const scopeRow = screen.getByTestId("rule-scope-filter-row");
    fireEvent.click(within(scopeRow).getByRole("button", { name: "分类级" }));
    expect(screen.getByText("r_c 的规则内容")).toBeTruthy();
    expect(screen.queryByText("r_p 的规则内容")).toBeNull();
    expect(screen.queryByText("r_g 的规则内容")).toBeNull();

    fireEvent.click(within(scopeRow).getByRole("button", { name: "全部层级" }));
    expect(screen.getByText("r_p 的规则内容")).toBeTruthy();
  });

  test("CapabilityLocalCatalog 显示层级徽标并支持分类筛选（纯 chips 无开关）", async () => {
    render(<CapabilityLocalCatalog projectId="p1" runG1={false} reloadSignal={0} />);
    await screen.findByText("git-flow");
    expect(screen.getAllByText("分类层·按需").length).toBe(2);
    expect(screen.getByText("全局层（原生）")).toBeTruthy();
    expect(document.querySelectorAll('[role="switch"]').length).toBe(0);

    const catRow = screen.getByTestId("cap-category-filter-row");
    fireEvent.click(within(catRow).getByRole("button", { name: "量化" }));
    expect(screen.getByText("quant-factor")).toBeTruthy();
    expect(screen.queryByText("git-flow")).toBeNull();
    expect(screen.queryByText("user-native-ui")).toBeNull();

    fireEvent.click(within(catRow).getByRole("button", { name: "全部分类" }));
    expect(screen.getByText("git-flow")).toBeTruthy();
  });
});
