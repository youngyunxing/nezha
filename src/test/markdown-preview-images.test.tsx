import { render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MarkdownPreviewContent } from "../components/file-viewer/MarkdownPreviewContent";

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

  it("loads a local image relative to the Markdown file", async () => {
    vi.mocked(invoke).mockResolvedValue(preview);
    render(
      <MarkdownPreviewContent
        html={'<p><img src="../assets/my%20image.png" alt="diagram"></p>'}
        filePath="/repo/docs/guide/README.md"
        projectPath="/repo"
        onJump={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByAltText("diagram")).toHaveAttribute("src", preview.dataUrl);
    });
    expect(invoke).toHaveBeenCalledWith("read_image_preview", {
      path: "/repo/docs/assets/my image.png",
      projectPath: "/repo",
    });
  });

  it("does not invoke the backend for remote images", () => {
    render(
      <MarkdownPreviewContent
        html={'<img src="https://example.com/a.png" alt="remote">'}
        filePath="/repo/docs/README.md"
        projectPath="/repo"
        onJump={vi.fn()}
      />,
    );

    expect(screen.getByAltText("remote")).toHaveAttribute(
      "src",
      "https://example.com/a.png",
    );
    expect(invoke).not.toHaveBeenCalled();
  });

  it("marks missing images without affecting the rest of the preview", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("missing"));
    render(
      <MarkdownPreviewContent
        html={'<p>Before</p><img src="missing.png" alt="missing"><p>After</p>'}
        filePath="/repo/docs/README.md"
        projectPath="/repo"
        onJump={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(screen.getByAltText("missing")).toHaveClass("md-image-load-error");
    });
    expect(screen.getByText("Before")).toBeInTheDocument();
    expect(screen.getByText("After")).toBeInTheDocument();
  });
});
