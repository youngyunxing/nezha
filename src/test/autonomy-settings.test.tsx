import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { DEFAULT_APP_SETTINGS } from "../components/app-settings/types";
import { AutonomySettingsPanel } from "../components/app-settings/AutonomySettingsPanel";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

let failSave = false;

beforeEach(() => {
  failSave = false;
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "load_app_settings") {
      return { ...DEFAULT_APP_SETTINGS, autonomy_rule_inject_enabled: true };
    }
    if (cmd === "save_autonomy_settings") {
      if (failSave) throw new Error("disk write denied");
      const patch = (args?.patch ?? {}) as Record<string, unknown>;
      // 模拟后端 camelCase patch → snake_case AppSettings 回写
      const next = { ...DEFAULT_APP_SETTINGS };
      if ("autonomyRuleInjectEnabled" in patch) next.autonomy_rule_inject_enabled = Boolean(patch.autonomyRuleInjectEnabled);
      if ("telemetryEnabled" in patch) next.telemetry_enabled = Boolean(patch.telemetryEnabled);
      if ("autonomyWorklogIdleSeconds" in patch) next.autonomy_worklog_idle_seconds = Number(patch.autonomyWorklogIdleSeconds);
      return next;
    }
    return null;
  });
});

afterEach(() => cleanup());

describe("AutonomySettingsPanel", () => {
  test("加载 snake_case AppSettings 并用 camelCase patch 保存动态注入开关", async () => {
    render(<AutonomySettingsPanel />);
    const sw = screen.getByRole("switch", { name: "每轮按需动态注入规则" });
    await waitFor(() => expect(sw.getAttribute("aria-checked")).toBe("true"));
    fireEvent.click(sw);
    await waitFor(() => {
      const call = invokeMock.mock.calls.find(([c]) => c === "save_autonomy_settings");
      expect(call?.[1]).toEqual({ patch: { autonomyRuleInjectEnabled: false } });
      expect(sw.getAttribute("aria-checked")).toBe("false");
    });
  });

  test("telemetry 开关 patch 使用 camelCase 键而非 snake_case 键", async () => {
    render(<AutonomySettingsPanel />);
    const sw = await screen.findByRole("switch", { name: "结构化事件日志总开关" });
    await waitFor(() => expect(sw.getAttribute("aria-checked")).toBe("true"));
    fireEvent.click(sw);
    await waitFor(() => {
      const call = invokeMock.mock.calls.find(([c]) => c === "save_autonomy_settings");
      expect(call?.[1]).toEqual({ patch: { telemetryEnabled: false } });
    });
  });

  test("数值项（空闲秒数）保存走 patch 并显示已保存反馈", async () => {
    render(<AutonomySettingsPanel />);
    const input = await screen.findByLabelText("空闲触发秒数");
    await waitFor(() => expect((input as HTMLInputElement).value).toBe("600"));
    fireEvent.change(input, { target: { value: "120" } });
    fireEvent.click(input.parentElement!.querySelector("button")!);
    await waitFor(() => {
      const call = invokeMock.mock.calls.find(
        ([c, a]) => c === "save_autonomy_settings" && (a?.patch as Record<string, unknown>)?.autonomyWorklogIdleSeconds === 120,
      );
      expect(call).toBeTruthy();
    });
    expect(await screen.findByText("已保存")).toBeTruthy();
  });

  test("保存失败显示错误提示不更新开关状态", async () => {
    render(<AutonomySettingsPanel />);
    const sw = await screen.findByRole("switch", { name: "自动生成工作记录（worklog）" });
    await waitFor(() => expect(sw.getAttribute("aria-checked")).toBe("true"));
    failSave = true;
    fireEvent.click(sw);
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(sw.getAttribute("aria-checked")).toBe("true");
  });
});
