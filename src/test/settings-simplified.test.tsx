import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { AppSettingsDialog } from "../components/AppSettingsDialog";
import { DocSyncSection } from "../components/autonomy/DocSyncSection";
import { I18nProvider } from "../i18n";
import type { DocTargetView } from "../types";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

afterEach(() => {
  cleanup();
});

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "autonomy_list_doc_targets") {
      const views: DocTargetView[] = [
        { path: "README.md", role: "说明文档", autoUpdate: true, configured: false, exists: true, allowed: true },
        { path: "docs/状态机.md", role: "说明文档", autoUpdate: false, configured: false, exists: true, allowed: false },
      ];
      return views;
    }
    if (cmd === "autonomy_list_doc_backups") return [];
    if (cmd === "telemetry_query") return [];
    return null;
  });
});

describe("精简设置与自动化默认（无成堆开关）", () => {
  test("AppSettingsDialog 不再展示「自主与记忆」与「飞书远程入口」大表单导航", () => {
    render(
      <I18nProvider>
        <AppSettingsDialog
          onClose={() => {}}
          themeVariant="dark"
          terminalFontSize={13}
          onTerminalFontSizeChange={() => {}}
          taskDisplayWindow="all"
          onTaskDisplayWindowChange={() => {}}
          attentionBadge={false}
          onAttentionBadgeChange={() => {}}
          terminalScrollback={2000}
          onTerminalScrollbackChange={() => {}}
          uiFontFamily=""
          onUiFontFamilyChange={() => {}}
          monoFontFamily=""
          onMonoFontFamilyChange={() => {}}
        />
      </I18nProvider>,
    );
    expect(screen.queryByRole("button", { name: /自主与记忆/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /飞书远程入口/ })).toBeNull();
    expect(screen.getByRole("button", { name: /模型路由/ })).toBeTruthy();
  });

  test("DocSyncSection 默认展示自动更新徽标且不渲染开关", async () => {
    render(<DocSyncSection projectId="p1" selectedTaskId={null} />);
    await waitFor(() => expect(screen.getByTestId("doc-target-README.md")).toBeTruthy());
    expect(document.querySelectorAll('[role="switch"]').length).toBe(0);
    expect(screen.getByTestId("doc-auto-pill-README.md").textContent).toContain("自动更新");
    expect(screen.getByText("禁改保护")).toBeTruthy();
  });

  test("设置里提供「远程入口」导航项，点击后挂载统一远程状态面板（已配置时无输入框）", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "remote_hub_get_status") {
        return {
          mode: "unified-hub",
          wechat: {
            enabled: true,
            hasToken: true,
            connected: true,
            state: "connected",
            detail: "微信 iLink 长轮询已连接",
            lastInboundAt: null,
            lastError: null,
          },
          feishu: {
            enabled: true,
            state: "connected",
            connected: true,
            detail: "长连接在线",
            lastInboundAt: null,
          },
          setup: { wechatAllowedUsersCount: 1, feishuHasAppId: true, feishuAllowedUsersCount: 1 },
          pendingReplies: 0,
          inputRequiredCount: 0,
          activePeers30m: 0,
        };
      }
      return null;
    });
    render(
      <I18nProvider>
        <AppSettingsDialog
          onClose={() => {}}
          themeVariant="dark"
          terminalFontSize={13}
          onTerminalFontSizeChange={() => {}}
          taskDisplayWindow="all"
          onTaskDisplayWindowChange={() => {}}
          attentionBadge={false}
          onAttentionBadgeChange={() => {}}
          terminalScrollback={2000}
          onTerminalScrollbackChange={() => {}}
          uiFontFamily=""
          onUiFontFamilyChange={() => {}}
          monoFontFamily=""
          onMonoFontFamilyChange={() => {}}
        />
      </I18nProvider>,
    );
    const remoteNavBtn = screen.getByRole("button", { name: "远程入口" });
    expect(remoteNavBtn).toBeTruthy();
    fireEvent.click(remoteNavBtn);
    const container = await screen.findByTestId("settings-remote-panel");
    await screen.findByTestId("rb-wechat-pill");
    expect(container.querySelector('[data-testid="remote-bridge-panel"]')).toBeTruthy();
    expect(container.querySelectorAll("input").length).toBe(0);
  });
});
