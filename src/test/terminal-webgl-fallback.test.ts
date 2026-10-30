import { describe, expect, it } from "vitest";
import {
  recordTextureAtlasChange,
  TEXTURE_ATLAS_FAILURE_WINDOW_MS,
} from "../components/webglAtlasFallback";

describe("WebGL 图集故障降级", () => {
  it("前两次图集变化仍尝试重画", () => {
    const first = recordTextureAtlasChange([], 1000);
    const second = recordTextureAtlasChange(first.times, 2000);
    expect(first.shouldFallback).toBe(false);
    expect(second.shouldFallback).toBe(false);
  });

  it("短时间内反复重建时降级到 DOM renderer", () => {
    const first = recordTextureAtlasChange([], 1000);
    const second = recordTextureAtlasChange(first.times, 2000);
    const third = recordTextureAtlasChange(second.times, 3000);
    expect(third.shouldFallback).toBe(true);
  });

  it("窗口外的旧变化不计入故障次数", () => {
    const now = 50_000;
    const expired = now - TEXTURE_ATLAS_FAILURE_WINDOW_MS - 1;
    const first = recordTextureAtlasChange([expired], now);
    expect(first.times).toEqual([now]);
    expect(first.shouldFallback).toBe(false);
  });
});
