import { describe, expect, it } from "vitest";
import { resolveMarkdownImagePath } from "../components/file-viewer/markdownImages";

describe("resolveMarkdownImagePath", () => {
  const file = "/repo/docs/guide/README.md";

  it("resolves relative images against the Markdown directory", () => {
    expect(resolveMarkdownImagePath("images/logo.png", file)).toBe(
      "/repo/docs/guide/images/logo.png",
    );
    expect(resolveMarkdownImagePath("../assets/chart.png", file)).toBe(
      "/repo/docs/assets/chart.png",
    );
  });

  it("decodes URL-encoded Chinese names and spaces", () => {
    expect(resolveMarkdownImagePath("../assets/%E5%9B%BE%20%E7%89%87.png", file)).toBe(
      "/repo/docs/assets/图 片.png",
    );
  });

  it("supports absolute paths and file URLs", () => {
    expect(resolveMarkdownImagePath("/repo/docs/logo.png", file)).toBe("/repo/docs/logo.png");
    expect(resolveMarkdownImagePath("file:///repo/docs/my%20image.png", file)).toBe(
      "/repo/docs/my image.png",
    );
  });

  it("supports Windows paths and backslash-relative paths", () => {
    expect(
      resolveMarkdownImagePath("..\\assets\\chart.png", "C:\\repo\\docs\\guide\\README.md"),
    ).toBe("C:/repo/docs/assets/chart.png");
  });

  it("leaves remote and data images to the browser", () => {
    expect(resolveMarkdownImagePath("https://example.com/a.png", file)).toBeNull();
    expect(resolveMarkdownImagePath("//cdn.example.com/a.png", file)).toBeNull();
    expect(resolveMarkdownImagePath("data:image/png;base64,AA==", file)).toBeNull();
  });

  it("rejects unsupported schemes and strips URL query/hash", () => {
    expect(resolveMarkdownImagePath("javascript:alert(1)", file)).toBeNull();
    expect(resolveMarkdownImagePath("../assets/a.png?raw=1#preview", file)).toBe(
      "/repo/docs/assets/a.png",
    );
  });
});
