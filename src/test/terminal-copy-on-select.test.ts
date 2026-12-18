import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createSelectionCopyController } from "../components/terminalCopyHelper";

function harness(initialKey = "1,0:1,4") {
  let key = initialKey;
  let enabled = true;
  const copy = vi.fn().mockResolvedValue(true);
  const controller = createSelectionCopyController({
    delayMs: 220,
    isEnabled: () => enabled,
    getSelectionKey: () => key,
    copy,
  });
  return {
    controller,
    copy,
    setKey: (next: string) => { key = next; },
    setEnabled: (next: boolean) => { enabled = next; },
  };
}

describe("terminal copy-on-select", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("waits for a quiet period before copying", async () => {
    const h = harness();
    h.controller.selectionChanged();
    await vi.advanceTimersByTimeAsync(219);
    expect(h.copy).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(1);
    expect(h.copy).toHaveBeenCalledTimes(1);
  });

  it("does not copy the same selection twice", async () => {
    const h = harness();
    h.controller.selectionChanged();
    await vi.advanceTimersByTimeAsync(220);
    h.controller.selectionChanged();
    await vi.advanceTimersByTimeAsync(500);
    expect(h.copy).toHaveBeenCalledTimes(1);
  });

  it("copies keyboard selections after the pause", async () => {
    const h = harness("2,0:2,4");
    h.controller.selectionChanged();
    await vi.advanceTimersByTimeAsync(220);
    expect(h.copy).toHaveBeenCalledTimes(1);
  });

  it("waits for pointerup instead of copying intermediate drags", async () => {
    const h = harness();
    h.controller.pointerDown();
    h.setKey("1,0:1,2");
    h.controller.selectionChanged();
    await vi.advanceTimersByTimeAsync(500);
    expect(h.copy).not.toHaveBeenCalled();

    h.setKey("1,0:4,8");
    h.controller.selectionChanged();
    h.controller.pointerUp();
    await vi.advanceTimersByTimeAsync(220);
    expect(h.copy).toHaveBeenCalledTimes(1);
  });

  it("clears the dedupe key when the selection is emptied", async () => {
    const h = harness();
    h.controller.selectionChanged();
    await vi.advanceTimersByTimeAsync(220);

    h.setKey("");
    h.controller.selectionChanged();
    h.setKey("1,0:1,4");
    h.controller.selectionChanged();
    await vi.advanceTimersByTimeAsync(220);

    expect(h.copy).toHaveBeenCalledTimes(2);
  });

  it("does nothing while the setting is disabled", async () => {
    const h = harness();
    h.setEnabled(false);
    h.controller.selectionChanged();
    await vi.advanceTimersByTimeAsync(500);
    expect(h.copy).not.toHaveBeenCalled();
  });
});
