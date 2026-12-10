import { beforeEach, describe, expect, it } from "vitest";
import {
  loadMarkdownScroll,
  markdownScrollTarget,
  saveMarkdownScroll,
} from "../components/file-viewer/markdownScroll";

describe("Markdown scroll positions", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("stores a ratio and pixel fallback per file", () => {
    saveMarkdownScroll("/repo/docs/a.md", 300, 1000);

    const saved = loadMarkdownScroll("/repo/docs/a.md");
    expect(saved?.ratio).toBeCloseTo(0.3);
    expect(saved?.top).toBe(300);
    expect(loadMarkdownScroll("/repo/docs/b.md")).toBeNull();
  });

  it("computes the restore target from the current layout", () => {
    saveMarkdownScroll("/repo/docs/a.md", 300, 1000);
    const saved = loadMarkdownScroll("/repo/docs/a.md")!;

    expect(markdownScrollTarget(saved, 2000)).toBe(600);
    expect(markdownScrollTarget(saved, 0)).toBe(300);
  });

  it("clears the entry when the user is back at the top", () => {
    saveMarkdownScroll("/repo/docs/a.md", 300, 1000);
    saveMarkdownScroll("/repo/docs/a.md", 0, 1000);
    expect(loadMarkdownScroll("/repo/docs/a.md")).toBeNull();
  });

  it("ignores corrupt storage", () => {
    window.localStorage.setItem("nezha:md-scroll-positions", "{not-json");
    expect(loadMarkdownScroll("/repo/docs/a.md")).toBeNull();
  });
});
