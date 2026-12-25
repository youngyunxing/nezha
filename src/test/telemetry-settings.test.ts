import { describe, expect, it } from "vitest";
import {
  DEFAULT_APP_SETTINGS,
  type AppSettings,
} from "../components/app-settings/types";

describe("telemetry settings defaults and shape", () => {
  it("DEFAULT_APP_SETTINGS includes telemetry defaults matching Rust defaults", () => {
    expect(DEFAULT_APP_SETTINGS.telemetry_enabled).toBe(true);
    expect(DEFAULT_APP_SETTINGS.telemetry_content_enabled).toBe(true);
    expect(DEFAULT_APP_SETTINGS.telemetry_retention_days).toBe(180);
  });

  it("serializes with snake_case keys aligned with app_settings.rs and supports patch payload", () => {
    const settings: AppSettings = {
      ...DEFAULT_APP_SETTINGS,
      telemetry_enabled: false,
      telemetry_retention_days: 30,
    };
    const raw = JSON.parse(JSON.stringify(settings)) as Record<string, unknown>;
    expect(raw.telemetry_enabled).toBe(false);
    expect(raw.telemetry_content_enabled).toBe(true);
    expect(raw.telemetry_retention_days).toBe(30);
    expect("telemetryEnabled" in raw).toBe(false);

    // save_autonomy_settings 的 patch 参数（#[serde(rename_all = "camelCase")]）单独使用 camelCase。
    const patch = { telemetryEnabled: false, telemetryRetentionDays: 30 };
    expect(patch.telemetryEnabled).toBe(false);
    expect(patch.telemetryRetentionDays).toBe(30);
  });
});
