const STORAGE_KEY = "nezha:md-scroll-positions";
const MAX_ENTRIES = 200;

export type MarkdownScrollPosition = {
  /** 0..1 position inside the scrollable document. */
  ratio: number;
  /** Pixel fallback for the case where layout height is not available yet. */
  top: number;
  updatedAt: number;
};

type ScrollStore = Record<string, MarkdownScrollPosition>;

function readStore(): ScrollStore {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as ScrollStore;
    if (!parsed || typeof parsed !== "object") return {};
    return parsed;
  } catch {
    return {};
  }
}

function writeStore(store: ScrollStore) {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(store));
  } catch {
    // localStorage can be unavailable or full; losing a scroll position is harmless.
  }
}

function validEntry(entry: MarkdownScrollPosition | undefined): entry is MarkdownScrollPosition {
  return !!entry
    && Number.isFinite(entry.ratio)
    && entry.ratio >= 0
    && entry.ratio <= 1
    && Number.isFinite(entry.top);
}

export function loadMarkdownScroll(filePath: string): MarkdownScrollPosition | null {
  const entry = readStore()[filePath];
  return validEntry(entry) ? entry : null;
}

export function markdownScrollTarget(saved: MarkdownScrollPosition, maxScroll: number): number {
  if (maxScroll > 0) {
    return Math.min(maxScroll, Math.max(0, Math.round(saved.ratio * maxScroll)));
  }
  return Math.max(0, Math.round(saved.top));
}

export function saveMarkdownScroll(filePath: string, scrollTop: number, maxScroll: number) {
  if (!filePath || !Number.isFinite(scrollTop) || !Number.isFinite(maxScroll)) return;

  const store = readStore();
  if (scrollTop <= 0.5 || maxScroll <= 0) {
    delete store[filePath];
    writeStore(store);
    return;
  }

  store[filePath] = {
    ratio: Math.min(1, Math.max(0, scrollTop / maxScroll)),
    top: Math.round(scrollTop),
    updatedAt: Date.now(),
  };

  const entries = Object.entries(store)
    .sort(([, a], [, b]) => b.updatedAt - a.updatedAt)
    .slice(0, MAX_ENTRIES);
  writeStore(Object.fromEntries(entries));
}
