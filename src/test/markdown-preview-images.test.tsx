import { render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { inlineMarkdownImages } from "../components/file-viewer/markdownImages";
import { FileViewer } from "../components/FileViewer";
import { I18nProvider } from "../i18n";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(() => Promise.resolve()),
}));

const preview = {
  dataUrl: "data:image/png;base64,AA==",
  mimeType: "image/png",
  byteLength: 1,
};

describe("Markdown preview images", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset();
  });

  it("rewrites a local image to a data URL inside the HTML string", async () => {
    const loadImage = vi.fn().mockResolvedValue(preview.dataUrl);
    const html = await inlineMarkdownImages(
      '<p><img src="../assets/my%20image.png" alt="diagram"></p>',
      "/repo/docs/guide/README.md",
      loadImage,
    );

    expect(loadImage).toHaveBeenCalledWith("/repo/docs/assets/my image.png");
    expect(html).toContain(`src="${preview.dataUrl}"`);
    expect(html).toContain('data-md-local-src="/repo/docs/assets/my image.png"');
  });

  it("leaves remote images untouched", async () => {
    const loadImage = vi.fn();
    const html = '<img src="https://example.com/a.png" alt="remote">';
    expect(await inlineMarkdownImages(html, "/repo/docs/README.md", loadImage)).toBe(html);
    expect(loadImage).not.toHaveBeenCalled();
  });

  it("marks missing images inside the HTML string", async () => {
    const html = await inlineMarkdownImages(
      '<img src="missing.png" alt="missing">',
      "/repo/docs/README.md",
      vi.fn().mockRejectedValue(new Error("missing")),
    );

    expect(html).toContain('class="md-image-load-error"');
    expect(html).toContain('data-md-image-error="true"');
    expect(html).toContain("Image unavailable: /repo/docs/missing.png");
  });

  it("keeps local images through the full Markdown rendering pipeline", async () => {
    const filePath = "/repo/docs/guide/文章.md";
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "read_file_content") {
        return Promise.resolve("正文\n\n![累计净值](figs/nav.png)");
      }
      if (command === "read_image_preview") return Promise.resolve(preview);
      return Promise.reject(new Error(`Unexpected command: ${command}`));
    });

    render(
      <I18nProvider>
        <FileViewer
          tabs={[{ path: filePath, name: "文章.md" }]}
          activeFilePath={filePath}
          projectPath="/repo"
          themeVariant="light"
          previewModes={{ [filePath]: true }}
        />
      </I18nProvider>,
    );

    await waitFor(() => {
      expect(screen.getByAltText("累计净值")).toHaveAttribute("src", preview.dataUrl);
    });
    expect(invoke).toHaveBeenCalledWith("read_image_preview", {
      path: "/repo/docs/guide/figs/nav.png",
      projectPath: "/repo",
    });
  });
});
