import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { CcBridgeStatus } from "../types";
import { RemoteBridgePanel } from "../components/remote/RemoteBridgePanel";

const { invokeMock, listenMock, listeners } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
  listeners: new Map<string, (ev: { payload: unknown }) => void>(),
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: listenMock }));

function baseStatus(overrides: Partial<CcBridgeStatus> = {}): CcBridgeStatus {
  return {
    configFound: true,
    managementEnabled: true,
    managementReachable: true,
    version: "v1.4.1",
    targetProjectName: "claude-weixin",
    weixinPlatformPresent: true,
    feishuConfigured: false,
    feishuRunning: false,
    agentMode: "default",
    remoteApprovalSupported: false,
    bind: { inProgress: false, status: "idle", message: "", qrUrl: null },
    ...overrides,
  };
}

let currentStatus = baseStatus();

beforeEach(() => {
  listeners.clear();
  currentStatus = baseStatus();
  invokeMock.mockReset();
  listenMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "cc_bridge_get_status") return currentStatus;
    if (cmd === "cc_bridge_start_feishu_bind") return null;
    if (cmd === "cc_bridge_open_auth_page") return null;
    return null;
  });
  listenMock.mockImplementation(async (name: string, cb: (ev: { payload: unknown }) => void) => {
    listeners.set(name, cb);
    return () => {
      listeners.delete(name);
    };
  });
});

afterEach(() => cleanup());

describe("远程入口面板（cc-connect 微信同款桥，无开关无配置表单）", () => {
  test("显示自动探测与远程审批说明；一键接入→收到 qr_ready 事件→打开官方授权页（不向前端传任意 URL）", async () => {
    const { container } = render(<RemoteBridgePanel />);
    await screen.findByText("claude-weixin");
    expect(container.querySelectorAll("input").length).toBe(0);
    expect(container.querySelectorAll('[role="switch"]').length).toBe(0);
    expect(screen.getByText("原微信通道保留")).toBeTruthy();
    expect(screen.getByTestId("rb-approval-mode").textContent).toContain("default");

    fireEvent.click(screen.getByTestId("rb-bind-btn"));
    await screen.findByTestId("rb-bind-btn");
    expect(invokeMock.mock.calls.some(([c]) => c === "cc_bridge_start_feishu_bind")).toBe(true);

    const cb = listeners.get("cc-bridge:bind-progress");
    expect(cb).toBeTruthy();
    act(() => {
      cb!({
        payload: {
          inProgress: true,
          status: "qr_ready",
          message: "请打开飞书官方授权页确认",
          qrUrl: "https://accounts.feishu.cn/oauth/verify?flow=abc",
        },
      });
    });

    expect(await screen.findByTestId("rb-bind-message").then((el) => el.textContent)).toContain("请打开飞书官方授权页确认");
    const openBtn = await screen.findByTestId("rb-open-auth-btn");
    fireEvent.click(openBtn);
    await screen.findByTestId("rb-open-auth-btn");
    const openCalls = invokeMock.mock.calls.filter(([c]) => c === "cc_bridge_open_auth_page");
    expect(openCalls.length).toBe(1);
    expect(openCalls[0][1]).toBeUndefined();
  });

  test("飞书已上线时隐藏接入按钮，展示已上线与已支持远程按钮审批", async () => {
    currentStatus = baseStatus({
      feishuConfigured: true,
      feishuRunning: true,
      remoteApprovalSupported: true,
      bind: { inProgress: false, status: "connected", message: "已上线", qrUrl: null },
    });
    render(<RemoteBridgePanel />);
    await screen.findByTestId("rb-feishu-pill");
    expect(screen.getByTestId("rb-feishu-pill").textContent).toContain("飞书已上线");
    expect(screen.getByTestId("rb-approval-mode").textContent).toContain("已支持远程按钮审批");
    expect(screen.queryByTestId("rb-bind-btn")).toBeNull();
  });
});
