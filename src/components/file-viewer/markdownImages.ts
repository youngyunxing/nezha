const REMOTE_IMAGE_RE = /^(?:https?:)?\/\//i;
const UNSUPPORTED_LOCAL_SCHEME_RE = /^(?:data|blob|mailto|tel):/i;
const WINDOWS_ABSOLUTE_RE = /^[a-zA-Z]:[\\/]/;

function decodePath(path: string): string {
  try {
    return decodeURIComponent(path);
  } catch {
    return path;
  }
}

function stripQueryAndHash(path: string): string {
  const query = path.indexOf("?");
  const hash = path.indexOf("#");
  let end = path.length;
  if (query >= 0) end = Math.min(end, query);
  if (hash >= 0) end = Math.min(end, hash);
  return path.slice(0, end);
}

function normalizePath(path: string): string {
  const unified = path.replace(/\\/g, "/");
  const prefix = unified.startsWith("//")
    ? "//"
    : unified.startsWith("/")
      ? "/"
      : /^[a-zA-Z]:\//.test(unified)
        ? unified.slice(0, 3)
        : "";
  const rest = prefix === "//" || prefix === "/"
    ? unified.slice(prefix.length)
    : prefix
      ? unified.slice(3)
      : unified;
  const segments: string[] = [];

  for (const segment of rest.split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      if (segments.length > 0 && segments[segments.length - 1] !== "..") {
        segments.pop();
      } else if (!prefix) {
        segments.push("..");
      }
      continue;
    }
    segments.push(segment);
  }

  if (prefix === "//") return `//${segments.join("/")}`;
  if (prefix === "/") return `/${segments.join("/")}`;
  if (prefix) return `${prefix}${segments.join("/")}`;
  return segments.join("/");
}

function dirname(filePath: string): string {
  const unified = filePath.replace(/\\/g, "/");
  const index = unified.lastIndexOf("/");
  if (index < 0) return "";
  if (WINDOWS_ABSOLUTE_RE.test(unified) && index === 2) return unified.slice(0, 3);
  return unified.slice(0, index) || "/";
}

/**
 * Resolve a Markdown image src against the Markdown file, not the app webview.
 * Returns null for remote/data images and unsupported schemes.
 */
export function resolveMarkdownImagePath(
  rawSrc: string | null,
  markdownFilePath: string,
): string | null {
  if (!rawSrc) return null;
  let src = rawSrc.trim();
  if (!src || REMOTE_IMAGE_RE.test(src) || UNSUPPORTED_LOCAL_SCHEME_RE.test(src)) return null;

  // Remove the angle brackets accepted by Markdown's <path with spaces> form.
  if (src.startsWith("<") && src.endsWith(">")) src = src.slice(1, -1).trim();

  if (src.startsWith("file://")) {
    try {
      const url = new URL(src);
      src = decodePath(url.pathname);
      if (/^\/[a-zA-Z]:\//.test(src)) src = src.slice(1);
    } catch {
      return null;
    }
  } else if (/^[a-zA-Z][a-zA-Z\d+.-]*:/.test(src) && !WINDOWS_ABSOLUTE_RE.test(src)) {
    // Unknown protocols (javascript:, custom-app:, etc.) must never be read as files.
    return null;
  }

  src = decodePath(stripQueryAndHash(src));
  if (!src) return null;

  if (src.startsWith("/") || src.startsWith("//") || WINDOWS_ABSOLUTE_RE.test(src)) {
    return normalizePath(src);
  }

  const base = dirname(markdownFilePath);
  return normalizePath(base ? `${base}/${src}` : src);
}
