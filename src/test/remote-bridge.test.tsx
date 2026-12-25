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
});
