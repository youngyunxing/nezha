import { useEffect, useRef, type MouseEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { normalizeExternalHttpUrl } from "../../utils/externalUrl";
import { resolveMarkdownImagePath } from "./markdownImages";

export type MarkdownLinkAction =
  | { kind: "external"; url: string }
  | { kind: "heading"; id: string }
  | { kind: "blocked" };

export function classifyMarkdownHref(rawHref: string | null): MarkdownLinkAction {
  if (rawHref === null) return { kind: "blocked" };

  const href = rawHref.trim();
  if (!href) return { kind: "blocked" };

  if (href.startsWith("#")) {
    try {
      const id = decodeURIComponent(href.slice(1));
      return id ? { kind: "heading", id } : { kind: "blocked" };
    } catch {
      return { kind: "blocked" };
    }
  }

  const url = normalizeExternalHttpUrl(href);
  return url ? { kind: "external", url } : { kind: "blocked" };
}

export function MarkdownPreviewContent({
  html,
  onJump,
  filePath,
  projectPath,
}: {
  html: string;
  onJump: (id: string) => void;
  filePath?: string;
  projectPath?: string;
}) {
  const previewRef = useRef<HTMLDivElement>(null);
  const imageCacheRef = useRef(new Map<string, Promise<string>>());

  useEffect(() => {
    const root = previewRef.current;
    if (!root || !filePath || !projectPath) return;
    let cancelled = false;

    for (const image of Array.from(root.querySelectorAll("img"))) {
      const rawSrc = image.getAttribute("src");
      const resolved = resolveMarkdownImagePath(rawSrc, filePath);
      if (!resolved) continue;

      image.dataset.mdLocalSrc = resolved;
      image.classList.add("md-image-loading");

      let request = imageCacheRef.current.get(resolved);
      if (!request) {
        request = invoke<{ dataUrl: string }>("read_image_preview", {
          path: resolved,
          projectPath,
        }).then((preview) => preview.dataUrl);
        imageCacheRef.current.set(resolved, request);
      }

      request
        .then((dataUrl) => {
          if (cancelled) return;
          image.src = dataUrl;
          image.classList.remove("md-image-loading", "md-image-load-error");
          image.removeAttribute("data-md-image-error");
        })
        .catch(() => {
          if (cancelled) return;
          imageCacheRef.current.delete(resolved);
          image.classList.remove("md-image-loading");
          image.classList.add("md-image-load-error");
          image.dataset.mdImageError = "true";
          image.title = `Image unavailable: ${resolved}`;
        });
    }

    return () => {
      cancelled = true;
    };
  }, [html, filePath, projectPath]);

  const handleClick = (event: MouseEvent<HTMLDivElement>) => {
    const target = event.target;
    if (!(target instanceof Element)) return;

    const anchor = target.closest("a");
    if (!anchor || !event.currentTarget.contains(anchor)) return;

    // Never let a rendered document navigate the application webview.
    event.preventDefault();

    const action = classifyMarkdownHref(anchor.getAttribute("href"));
    if (action.kind === "heading") {
      onJump(action.id);
      return;
    }
    if (action.kind === "external") {
      void openUrl(action.url).catch(() => {
        console.warn("Failed to open Markdown link in the system browser");
      });
    }
  };

  return (
    <div ref={previewRef} className="md-preview" onClick={handleClick} dangerouslySetInnerHTML={{ __html: html }} />
  );
}
