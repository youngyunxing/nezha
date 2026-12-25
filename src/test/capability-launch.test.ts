import { beforeEach, describe, expect, test, vi } from "vitest";
import {
  capabilityLaunchInvokeArgs,
  formatMountedCapabilitiesToast,
  prepareTaskCapabilityLaunch,
} from "../utils/capabilityLaunch";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

describe("capabilityLaunch 前端挂载参数封装", () => {
  beforeEach(() => invokeMock.mockReset());

  test("非 Claude 任务不调用后端直接返回空参数", async () => {
    const res = await prepareTaskCapabilityLaunch("t1", "提取 pdf", "p1", "shell");
    expect(res.mounted).toEqual([]);
    expect(res.mcpConfigPath).toBeNull();
    expect(invokeMock).not.toHaveBeenCalled();
  });

  test("Claude 任务返回 mcp/plugin/settings/strictMcp 并映射成 invoke 参数", async () => {
    invokeMock.mockResolvedValueOnce({
      mcpConfigPath: "/cap/tasks/t1/mcp.json",
      pluginDir: "/cap/tasks/t1/plugin",
      taskSettingsPath: null,
      strictMcp: true,
      mounted: [{ key: "skill:pdf", kind: "skill", name: "pdf", version: "1", toolsCount: 0 }],
      skipped: [],
    });
    const l = await prepareTaskCapabilityLaunch("t1", "pdf 提取", "p1", "claude");
    expect(invokeMock).toHaveBeenCalledWith("capability_prepare_task_launch", {
      taskId: "t1",
      prompt: "pdf 提取",
      projectId: "p1",
    });
    expect(capabilityLaunchInvokeArgs(l)).toEqual({
      mcpConfigPath: "/cap/tasks/t1/mcp.json",
      pluginDir: "/cap/tasks/t1/plugin",
      taskSettingsPath: null,
      strictMcp: true,
    });
    expect(formatMountedCapabilitiesToast(l)).toContain("pdf");
  });

  test("后端抛错时 fail-open 返回空参数不阻塞启动", async () => {
    invokeMock.mockRejectedValueOnce(new Error("backend busy"));
    const l = await prepareTaskCapabilityLaunch("t2", "anything", null, "claude");
    expect(l.mcpConfigPath).toBeNull();
    expect(l.pluginDir).toBeNull();
    expect(l.strictMcp).toBe(false);
    expect(formatMountedCapabilitiesToast(l)).toBeNull();
  });
});
