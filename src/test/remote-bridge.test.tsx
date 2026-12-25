import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { RemoteBridgePanel } from "../components/remote/RemoteBridgePanel";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

function makeStatus(wechatConnected = true, feishuConnected = true) {
  return {
    mode: "unified-hub",
    wechat: {
      enabled: true,
      hasToken: true,
      connected: wechatConnected,
      state: wechatConnected ? "connected" : "connecting",
      detail: wechatConnected ? "微信 iLink 长轮询已连接（直连统一入口）" : "连接中",
      lastInboundAt: null,
      lastError: null,
    },
    feishu: {
      enabled: true,
      state: feishuConnected ? "connected" : "disconnected",
      connected: feishuConnected,
      detail: feishuConnected ? "长连接在线" : "未连接",
      lastInboundAt: null,
    },
    pendingReplies: 2,
    inputRequiredCount: 1,
    activePeers30m: 1,
  };
}

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "remote_hub_get_status") return makeStatus();
    return null;
  });
});

afterEach(() => cleanup());

describe("远程入口面板（微信+飞书都直连统一入口，无开关无配置表单）", () => {
  test("显示微信和飞书两个原生通道已连接统一入口、纯文本免卡片回调说明与队列统计", async () => {
    const { container } = render(<RemoteBridgePanel />);
    await screen.findByTestId("rb-wechat-pill");
    expect(container.querySelectorAll("input").length).toBe(0);
    expect(container.querySelectorAll('[role="switch"]').length).toBe(0);
    expect(invokeMock.mock.calls.some(([c]) => c === "remote_hub_get_status")).toBe(true);
    expect(invokeMock.mock.calls.some(([c]) => c === "cc_bridge_start_feishu_bind")).toBe(false);
    expect(screen.getByTestId("rb-wechat-pill").textContent).toContain("直连统一入口");
    expect(screen.getByTestId("rb-feishu-pill").textContent).toContain("直连统一入口");
    expect(screen.getByTestId("rb-pending-count").textContent).toBe("2");
    expect(screen.getByTestId("rb-input-required-count").textContent).toBe("1");
    expect(screen.getByText(/免卡片回调配置/)).toBeTruthy();
  });

  test("未连接时徽标显示未连接状态，点刷新按钮重新拉取", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "remote_hub_get_status") return makeStatus(false, true);
      return null;
    });
    render(<RemoteBridgePanel />);
    await screen.findByTestId("rb-wechat-pill");
    expect(screen.getByTestId("rb-wechat-pill").textContent).not.toContain("已连接");
    fireEvent.click(screen.getByTestId("rb-refresh-btn"));
    await waitFor(() => {
      expect(invokeMock.mock.calls.filter(([c]) => c === "remote_hub_get_status").length).toBeGreaterThanOrEqual(2);
    });
  });

  function unconfiguredStatus() {
    const s = makeStatus(false, false);
    s.wechat.enabled = false;
    s.wechat.hasToken = false;
    s.wechat.state = "disabled";
    s.feishu.enabled = false;
    s.feishu.state = "disabled";
    return { ...s, setup: { wechatAllowedUsersCount: 0, feishuHasAppId: false, feishuAllowedUsersCount: 0, wechatBindExpiresAt: null, feishuBindExpiresAt: null } };
  }

  test("未配置时才显示首次配置表单，保存微信与飞书时调用对应命令并刷新状态", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "remote_hub_get_status") return unconfiguredStatus();
      return { connected: true };
    });
    render(<RemoteBridgePanel />);
    await screen.findByTestId("wechat-setup-card");
    expect(screen.getByTestId("feishu-setup-card")).toBeTruthy();

    fireEvent.change(screen.getByTestId("wechat-token-input"), { target: { value: "wx_tok_123" } });
    fireEvent.click(screen.getByTestId("wechat-save-btn"));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c, a]) => c === "wechat_save_config" && (a as { input?: { token?: string } })?.input?.token === "wx_tok_123")).toBe(true);
    });

    fireEvent.change(screen.getByTestId("feishu-app-id-input"), { target: { value: "cli_test123" } });
    fireEvent.change(screen.getByTestId("feishu-app-secret-input"), { target: { value: "sec_test_456" } });
    fireEvent.click(screen.getByTestId("feishu-save-btn"));
    await waitFor(() => {
      const call = invokeMock.mock.calls.find(([c]) => c === "feishu_save_config");
      expect(call).toBeTruthy();
      const input = (call?.[1] as { input?: Record<string, unknown> })?.input;
      expect(input).toMatchObject({ appId: "cli_test123", appSecret: "sec_test_456", unifiedHubMode: true, enabled: true, allowAllUsersInDm: false });
    });
  });

  test("从 cc-connect 导入微信按钮调用导入命令并展示结果提示（已配置后不再显示表单）", async () => {
    let imported = false;
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "remote_hub_get_status") {
        if (!imported) return unconfiguredStatus();
        return { ...makeStatus(), setup: { wechatAllowedUsersCount: 1, feishuHasAppId: false, feishuAllowedUsersCount: 0 } };
      }
      if (cmd === "wechat_import_from_cc_connect") {
        imported = true;
        return { warning: "已从 cc-connect 导入并锁定 1 个用户", allowedUsersCount: 1 };
      }
      return null;
    });
    render(<RemoteBridgePanel />);
    await screen.findByTestId("wechat-import-cc-btn");
    fireEvent.click(screen.getByTestId("wechat-import-cc-btn"));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c]) => c === "wechat_import_from_cc_connect")).toBe(true);
    });
    await waitFor(() => {
      expect(screen.queryByTestId("wechat-setup-card")).toBeNull();
    });
    expect(screen.getByText(/已锁定 1 个用户/)).toBeTruthy();
  });

  test("默认新建落点项目下拉框展示项目列表，切换时调用设置命令且不产生 input 输入框", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "remote_hub_get_status") {
        return { ...makeStatus(), setup: { defaultProjectId: "p-jquan", wechatAllowedUsersCount: 1 } };
      }
      if (cmd === "load_projects") {
        return [
          { id: "p-jquan", name: "JQuanStrategy", path: "/Users/me/JQuanStrategy" },
          { id: "p-work", name: "工作", path: "/Users/me/Desktop/工作" },
        ];
      }
      return null;
    });
    const { container } = render(<RemoteBridgePanel />);
    const sel = (await screen.findByTestId("rb-default-project-select")) as HTMLSelectElement;
    await waitFor(() => {
      expect(sel.value).toBe("p-jquan");
      expect(screen.getByText(/工作（/)).toBeTruthy();
    });
    fireEvent.change(sel, { target: { value: "p-work" } });
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c, a]) => c === "remote_hub_set_default_project" && (a as { projectId?: string })?.projectId === "p-work")).toBe(true);
    });
    expect(container.querySelectorAll("input").length).toBe(0);
  });
});
