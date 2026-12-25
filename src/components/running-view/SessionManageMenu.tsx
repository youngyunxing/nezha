import { useEffect, useState } from "react";
import type React from "react";
import * as Popover from "@radix-ui/react-popover";
import { invoke } from "@tauri-apps/api/core";
import {
  ArrowRightLeft,
  Bookmark,
  BookmarkCheck,
  ChevronLeft,
  ClipboardCopy,
  Download,
  GitFork,
  MoreHorizontal,
} from "lucide-react";
import { useI18n } from "../../i18n";
import { useToast } from "../Toast";
import { sessionMessagesToText, type CopyableMessage } from "../../sessionText";
import { writeClipboardText } from "../file-explorer/clipboard";
import { getActiveSelectedText } from "../../utils/selectionCopy";
import s from "../../styles";

const DEFAULT_COUNT = 5;

/**
 * 「会话管理」：会话视图右上角那个 ⋯，收着对**整段会话**做的四个操作
 * （fork / 流转 / 复制 / 导出）。
 *
 * 它们原先是铺在右下角那一排里的 —— 那一排应该是"随手要用"的位置（快捷输入、
 * 切会话记录），而这四个都是一次性动作、用得没那么勤，铺着反而把常用的挤到边上。
 * 收进 ⋯ 里，右上角留一个总入口。
 *
 * 「复制」自己还有一层（整段 / 最近 N 条），所以菜单是两屏：主菜单 → 复制。
 * 不嵌套 Popover —— 同一个 Popover 里换一屏，简单也不会点着点着两个都开着。
 */
export function SessionManageMenu({
  sessionPath,
  assistantLabel,
  canFork,
  canExport,
  exporting,
  onFork,
  onHandoff,
  onExport,
}: {
  sessionPath: string;
  /** assistant 那一侧的署名，例如 Claude Code */
  assistantLabel: string;
  canFork: boolean;
  canExport: boolean;
  exporting: boolean;
  onFork: () => void;
  onHandoff: () => void;
  onExport: () => void;
}) {
  const { t } = useI18n();
  const { showToast } = useToast();
  const [open, setOpen] = useState(false);
  const [view, setView] = useState<"main" | "copy">("main");
  const [count, setCount] = useState(String(DEFAULT_COUNT));
  const [busy, setBusy] = useState(false);
  // 打开菜单瞬间快照当前选区：Popover 打开后焦点切换可能导致 window.getSelection() 塌陷，快照保证点「复制选中」拿到原文
  const [selectedSnapshot, setSelectedSnapshot] = useState("");
  const [archiveInfo, setArchiveInfo] = useState<{ pinned: boolean; archived: boolean; reason?: string } | null>(null);
  const [archiveBusy, setArchiveBusy] = useState(false);

  // 打开菜单时查询本会话归档状态（手动钉住 / 已归档 / 冷却评估中）
  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    invoke<{ pinned?: boolean; archived?: boolean; reason?: string }>("session_archive_get_info", { sessionPath })
      .then((info) => {
        if (!cancelled && info) {
          setArchiveInfo({ pinned: !!info.pinned, archived: !!info.archived, reason: info.reason });
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [open, sessionPath]);

  /** 复制选中的文字 / 整段会话 / 仅单方发言 / 最近 N 条（N 自己填，1 就是最近一条）。 */
  async function copy(lastN?: number, roleFilter?: "user" | "assistant") {
    if (busy) return;
    setBusy(true);
    try {
      const messages = await invoke<CopyableMessage[]>("read_session_messages", { sessionPath });
      const text = sessionMessagesToText(messages, {
        assistantLabel,
        youLabel: t("copySession.you"),
        ...(lastN === undefined ? {} : { count: lastN }),
        ...(roleFilter ? { roleFilter } : {}),
      });
      if (!text) {
        showToast(t("copySession.empty"), "warning");
        return;
      }
      await writeClipboardText(text);
      const scoped = roleFilter ? messages.filter((m) => m.role === roleFilter) : messages;
      const copied = scoped.filter((m) => m.content.some((c) => c.type === "text" && c.text)).length;
      if (roleFilter) {
        showToast(
          t("copySession.copiedRole", { label: roleFilter === "user" ? "我的发言" : "AI 回复", count: copied }),
          "success",
        );
      } else {
        showToast(
          lastN === undefined
            ? t("copySession.copiedAll", { count: copied })
            : t("copySession.copiedRecent", { count: Math.min(lastN, copied) }),
          "success",
        );
      }
      setOpen(false);
    } catch (error) {
      showToast(t("copySession.failed", { error: String(error) }), "error");
    } finally {
      setBusy(false);
    }
  }

  async function copySelected() {
    if (busy) return;
    const snapshot = selectedSnapshot;
    if (!snapshot.trim()) {
      showToast(t("copySession.empty"), "warning");
      return;
    }
    setBusy(true);
    try {
      await writeClipboardText(snapshot);
      showToast(t("copySession.copiedChars", { count: snapshot.trim().length }), "success");
      setOpen(false);
    } catch (error) {
      showToast(t("copySession.failed", { error: String(error) }), "error");
    } finally {
      setBusy(false);
    }
  }

  const parsedCount = Number.parseInt(count, 10);
  const validCount = Number.isFinite(parsedCount) && parsedCount > 0;

  const togglePin = async () => {
    if (archiveBusy) return;
    const nextPinned = !(archiveInfo?.pinned ?? false);
    setArchiveBusy(true);
    try {
      const res = await invoke<{ pinned?: boolean; archived?: boolean; reason?: string }>(
        "session_archive_set_pin",
        { sessionPath, pinned: nextPinned },
      );
      setArchiveInfo({ pinned: !!res?.pinned, archived: !!res?.archived, reason: res?.reason });
      showToast(
        res?.reason || (nextPinned ? "已永久归档到飞流档案库" : "已取消手动归档"),
        "success",
      );
    } catch (e) {
      showToast(`归档操作失败：${String(e)}`, "error");
    } finally {
      setArchiveBusy(false);
    }
  };

  const item = (
    icon: React.ReactNode,
    label: string,
    onClick: () => void,
    disabled = false,
    testId?: string,
  ) => (
    <button
      type="button"
      data-testid={testId}
      disabled={disabled}
      onClick={onClick}
      className="file-viewer-tab-menu-item"
      style={s.sessionManageItem}
    >
      {icon}
      <span>{label}</span>
    </button>
  );

  return (
    <Popover.Root
        open={open}
        onOpenChange={(next) => {
          if (next) setSelectedSnapshot(getActiveSelectedText());
          else setSelectedSnapshot("");
          setOpen(next);
          if (!next) setView("main");
        }}
      >
        <Popover.Trigger asChild>
          <button
            type="button"
            className="quick-input-trigger"
            style={s.sessionManageBtn}
            title={t("session.manage")}
          >
            <MoreHorizontal size={13} strokeWidth={2.3} />
            <span>{t("session.manage")}</span>
          </button>
        </Popover.Trigger>
        <Popover.Portal>
          <Popover.Content
            className="file-viewer-tab-menu"
            style={s.sessionManageMenu}
            side="bottom"
            align="end"
            sideOffset={6}
            onOpenAutoFocus={(event) => event.preventDefault()}
          >
            {view === "main" ? (
              <>
                {item(
                  <GitFork size={12} strokeWidth={2.3} />,
                  t("running.forkSession"),
                  () => {
                    setOpen(false);
                    onFork();
                  },
                  !canFork,
                )}
                {item(
                  <ArrowRightLeft size={12} strokeWidth={2.3} />,
                  t("handoff.button"),
                  () => {
                    setOpen(false);
                    onHandoff();
                  },
                )}
                {item(
                  archiveInfo?.pinned ? (
                    <BookmarkCheck size={12} strokeWidth={2.3} />
                  ) : (
                    <Bookmark size={12} strokeWidth={2.3} />
                  ),
                  archiveBusy
                    ? "正在更新归档…"
                    : archiveInfo?.pinned
                      ? "取消手动归档钉住"
                      : archiveInfo?.archived
                        ? "已归档（点此钉住永久锁定）"
                        : "归档此会话（永久保留）",
                  () => void togglePin(),
                  archiveBusy,
                  "session-archive-pin-btn",
                )}
                {item(
                  <ClipboardCopy size={12} strokeWidth={2.3} />,
                  t("copySession.button"),
                  () => setView("copy"),
                  false,
                )}
                {item(
                  <Download size={12} strokeWidth={2.3} />,
                  exporting ? t("running.exporting") : t("running.exportSession"),
                  () => {
                    setOpen(false);
                    onExport();
                  },
                  !canExport || exporting,
                )}
              </>
            ) : (
              <>
                {item(
                  <ChevronLeft size={12} strokeWidth={2.3} />,
                  t("session.backToManage"),
                  () => setView("main"),
                  false,
                )}
                <div className="radix-select-separator" />
                {selectedSnapshot.trim() && (
                  <button
                    type="button"
                    className="file-viewer-tab-menu-item"
                    data-testid="session-copy-selected-btn"
                    style={s.sessionManageItem}
                    disabled={busy}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => void copySelected()}
                  >
                    <span>{t("copySession.copySelected")}</span>
                  </button>
                )}
                <button
                  type="button"
                  className="file-viewer-tab-menu-item"
                  style={s.sessionManageItem}
                  disabled={busy}
                  onClick={() => void copy()}
                >
                  <span>{t("copySession.copyAll")}</span>
                </button>
                <button
                  type="button"
                  className="file-viewer-tab-menu-item"
                  data-testid="session-copy-only-mine"
                  style={s.sessionManageItem}
                  disabled={busy}
                  onClick={() => void copy(undefined, "user")}
                >
                  <span>{t("copySession.onlyMine")}</span>
                </button>
                <button
                  type="button"
                  className="file-viewer-tab-menu-item"
                  data-testid="session-copy-only-assistant"
                  style={s.sessionManageItem}
                  disabled={busy}
                  onClick={() => void copy(undefined, "assistant")}
                >
                  <span>{t("copySession.onlyAssistant")}</span>
                </button>
                <div style={s.copySessionRecentRow}>
                  <span style={s.copySessionRecentLabel}>{t("copySession.recentPrefix")}</span>
                  <input
                    style={s.copySessionCountInput}
                    value={count}
                    inputMode="numeric"
                    onChange={(event) => setCount(event.target.value.replace(/[^\d]/g, ""))}
                  />
                  <span style={s.copySessionRecentLabel}>{t("copySession.recentSuffix")}</span>
                  <button
                    type="button"
                    style={{
                      ...s.copySessionCopyBtn,
                      opacity: busy || !validCount ? 0.5 : 1,
                      cursor: busy || !validCount ? "not-allowed" : "pointer",
                    }}
                    disabled={busy || !validCount}
                    onClick={() => void copy(parsedCount)}
                  >
                    {t("copySession.copy")}
                  </button>
                </div>
              </>
            )}
          </Popover.Content>
        </Popover.Portal>
    </Popover.Root>
  );
}
