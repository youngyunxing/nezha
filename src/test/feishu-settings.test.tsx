import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { FeishuConfigView } from "../types";
import { FeishuSettingsPanel } from "../components/app-settings/FeishuSettingsPanel";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

function makeView(overrides: Partial<FeishuConfigView> = {}): FeishuConfigView {
  return {
    appId: "cli_aabbcc",
    hasAppSecret: true,
    appSecretMasked: "****wxyz",
    domain: "https://open.feishu.cn",
    enabled: false,
    allowAllUsersInDm: false,
    allowedUserOpenIds: ["ou_saved"],
    allowedChatIds: [],
    status: {
      state: "disconnected",
      detail: "未连接",
      connectedAt: null,
      lastInboundAt: null,
      lastError: null,
      receivedCount: 2,
      sentCount: 3,
      dedupedCount: 1,
      skippedOfflineCount: 0,
      reconnectCount: 0,
      inflightCount: 0,
    },
    ...overrides,
  };
}

let currentView = makeView();
let bindings = [
  {
    bindingKey: "p2p:oc_1",
    taskId: "t_task1",
    projectId: "p1",
    label: "登录修复",
    chatId: "oc_1",
    updatedAt: 100,
  },
];

beforeEach(() => {
  invokeMock.mockReset();
  currentView = makeView();
  bindings = [
    {
      bindingKey: "p2p:oc_1",
      taskId: "t_task1",
      projectId: "p1",
      label: "登录修复",
      chatId: "oc_1",
      updatedAt: 100,
    },
  ];
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case "feishu_get_config":
        return currentView;
      case "feishu_list_bindings":
        return bindings;
      case "feishu_list_activity":
        return [{ ts: 123, kind: "inbound", summary: "收到飞书消息：测试" }];
      case "feishu_save_config": {
        const payload = (args as { input: Record<string, unknown> }).input;
        currentView = {
          ...currentView,
          appId: String(payload.appId ?? ""),
          enabled: Boolean(payload.enabled),
          allowAllUsersInDm: Boolean(payload.allowAllUsersInDm),
          allowedUserOpenIds: (payload.allowedUserOpenIds as string[]) ?? [],
          allowedChatIds: (payload.allowedChatIds as string[]) ?? [],
        };
        return currentView;
      }
      case "feishu_connect":
        currentView = { ...currentView, enabled: true, status: { ...currentView.status, state: "connecting", detail: "连接中" } };
        return currentView;
      case "feishu_disconnect":
        currentView = { ...currentView, enabled: false, status: { ...currentView.status, state: "disconnected" } };
        return currentView;
      case "feishu_test_connection":
        return { ok: true, message: "凭证与长连接接入点均校验通过！", tips: "请确认订阅 im.message.receive_v1" };
      case "feishu_unbind": {
        const key = (args as { bindingKey: string }).bindingKey;
        bindings = bindings.filter((b) => b.bindingKey !== key);
        return bindings;
      }
      default:
        return null;
    }
  });
});

afterEach(() => cleanup());

describe("FeishuSettingsPanel 飞书设置面板", () => {
  test("只显示掩码密钥、密码框留空不泄漏原 secret，保存时传 appSecret=null 保留旧密钥", async () => {
    render(<FeishuSettingsPanel />);
    const pw = (await screen.findByLabelText("飞书 App Secret")) as HTMLInputElement;
    expect(pw.value).toBe("");
    expect(screen.getByText(/已保存 \*\*\*\*wxyz/)).toBeTruthy();
    expect(document.body.textContent).not.toContain("raw-secret");

    const userTa = screen.getByLabelText("用户白名单 open_id") as HTMLTextAreaElement;
    expect(userTa.value).toBe("ou_saved");
    fireEvent.change(userTa, { target: { value: "ou_a, ou_b ou_a\nou_c" } });
    fireEvent.click(screen.getByRole("button", { name: "保存配置" }));

    await waitFor(() => {
      const saves = invokeMock.mock.calls.filter(([c]) => c === "feishu_save_config");
      expect(saves.length).toBe(1);
      const input = (saves[0][1] as { input: Record<string, unknown> }).input;
      expect(input.appSecret).toBeNull();
      expect(input.allowedUserOpenIds).toEqual(["ou_a", "ou_b", "ou_c"]);
    });
  });

  test("测试连通性渲染返回 tips；连接与断开调用对应命令；绑定可解绑", async () => {
    render(<FeishuSettingsPanel />);
    await screen.findByText(/飞书远程入口（WebSocket 长连接/);

    fireEvent.click(screen.getByRole("button", { name: "测试凭证与连通性" }));
    const res = await screen.findByTestId("feishu-test-result");
    expect(res.textContent).toContain("校验通过");
    expect(res.textContent).toContain("im.message.receive_v1");

    fireEvent.click(screen.getByRole("button", { name: "保存并连接" }));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c]) => c === "feishu_connect")).toBe(true);
    });

    fireEvent.click(screen.getByRole("button", { name: "断开连接" }));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c]) => c === "feishu_disconnect")).toBe(true);
    });

    const row = await screen.findByTestId("feishu-binding-p2p:oc_1");
    fireEvent.click(within(row).getByRole("button", { name: "解绑" }));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c]) => c === "feishu_unbind")).toBe(true);
    });
  });
});
