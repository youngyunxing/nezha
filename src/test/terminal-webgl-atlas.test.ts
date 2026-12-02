import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Terminal } from "@xterm/xterm";
import {
  initTerminal,
  refreshTerminalDisplay,
  unregisterActiveTerminal,
} from "../components/terminalShared";

describe("WebGL shared texture atlas recovery", () => {
  const terminals: Terminal[] = [];
  let frames: Map<number, FrameRequestCallback>;
  let nextFrameId: number;

  beforeEach(() => {
    frames = new Map();
    nextFrameId = 1;
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => {
      const id = nextFrameId++;
      frames.set(id, callback);
      return id;
    });
    vi.spyOn(window, "cancelAnimationFrame").mockImplementation((id) => {
      frames.delete(id);
    });
  });

  afterEach(() => {
    for (const term of terminals) {
      unregisterActiveTerminal(term);
      term.dispose();
    }
    terminals.length = 0;
    frames.clear();
    vi.restoreAllMocks();
  });

  function mountTerminal(name: string, calls: string[]): Terminal {
    const { term } = initTerminal("light", 1000, 12, "monospace");
    Object.defineProperty(term, "element", {
      configurable: true,
      value: document.createElement("div"),
    });
    Object.defineProperty(term, "clearTextureAtlas", {
      configurable: true,
      value: vi.fn(() => calls.push(`clear:${name}`)),
    });
    vi.spyOn(term, "refresh").mockImplementation(() => {
      calls.push(`refresh:${name}`);
    });
    terminals.push(term);
    return term;
  }

  function runAnimationFrames() {
    const pending = [...frames.values()];
    frames.clear();
    for (const callback of pending) callback(0);
  }

  it("clears every shared atlas before refreshing any terminal", () => {
    const calls: string[] = [];
    const first = mountTerminal("a", calls);
    mountTerminal("b", calls);
    mountTerminal("c", calls);

    refreshTerminalDisplay(first);
    expect(calls).toEqual([]);
    runAnimationFrames();

    expect(calls).toEqual([
      "clear:a",
      "clear:b",
      "clear:c",
      "refresh:a",
      "refresh:b",
      "refresh:c",
    ]);
  });

  it("coalesces simultaneous atlas changes into one global repaint", () => {
    const calls: string[] = [];
    const first = mountTerminal("a", calls);
    const second = mountTerminal("b", calls);

    refreshTerminalDisplay(first);
    refreshTerminalDisplay(second);
    expect(frames.size).toBe(1);
    runAnimationFrames();

    expect(calls).toEqual(["clear:a", "clear:b", "refresh:a", "refresh:b"]);
  });

  it("still repaints every terminal when one atlas clear fails", () => {
    const calls: string[] = [];
    const first = mountTerminal("a", calls);
    mountTerminal("b", calls);
    vi.mocked(first.clearTextureAtlas).mockImplementation(() => {
      calls.push("clear-failed:a");
      throw new Error("context lost");
    });

    refreshTerminalDisplay(first);
    runAnimationFrames();

    expect(calls).toEqual([
      "clear-failed:a",
      "clear:b",
      "refresh:a",
      "refresh:b",
    ]);
  });
});
