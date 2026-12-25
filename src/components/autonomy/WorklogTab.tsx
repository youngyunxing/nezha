import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ExternalLink, Play, RefreshCw } from "lucide-react";
import type { WorklogDetail, WorklogIndexRow } from "../../types";
import { renderSafeMarkdownHtml } from "../../utils/markdownSafe";
import { MarkdownPreviewContent } from "../file-viewer/MarkdownPreviewContent";
import { formatShortDateTime } from "./autonomyFormat";
import { modelShortLabel } from "../../utils/modelSelection";
import { DocSyncSection } from "./DocSyncSection";

export function WorklogTab({
  projectId,
  selectedTaskId,
  onJumpToTask,
}: {
  projectId: string;
  selectedTaskId: string | null;
  onJumpToTask: (taskId: string) => void;
}) {
  const [rows, setRows] = useState<WorklogIndexRow[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detail, setDetail] = useState<WorklogDetail | null>(null);
  const [mode, setMode] = useState<"preview" | "raw">("preview");
  const [loading, setLoading] = useState(false);
  const [notice, setNotice] = useState<{ text: string; tone: string } | null>(null);
  const refreshTimers = useRef<number[]>([]);

  const clearScheduledRefreshes = useCallback(() => {
    for (const id of refreshTimers.current) window.clearTimeout(id);
    refreshTimers.current = [];
  }, []);

  useEffect(() => clearScheduledRefreshes, [clearScheduledRefreshes]);

  const loadList = useCallback(
    async (preferTaskId?: string | null) => {
      setLoading(true);
      try {
        const list = await invoke<WorklogIndexRow[]>("autonomy_list_worklogs", {
          projectId,
          limit: 100,
          offset: 0,
        });
        const arr = Array.isArray(list) ? list : [];
        setRows(arr);
        const nextSel = preferTaskId && arr.some((r) => r.taskId === preferTaskId)
          ? preferTaskId
          : selectedId && arr.some((r) => r.taskId === selectedId)
            ? selectedId
            : arr[0]?.taskId ?? null;
        setSelectedId(nextSel);
        if (nextSel) {
          const d = await invoke<WorklogDetail>("autonomy_get_worklog", { projectId, taskId: nextSel });
          setDetail(d);
        } else {
          setDetail(null);
        }
      } catch (e) {
        setNotice({ text: `加载 worklog 失败：${String(e)}`, tone: "error" });
      } finally {
        setLoading(false);
      }
    },
    [projectId, selectedId],
  );

  useEffect(() => {
    setSelectedId(null);
    void loadList(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectId]);

  const openRow = async (taskId: string) => {
    setSelectedId(taskId);
    try {
      const d = await invoke<WorklogDetail>("autonomy_get_worklog", { projectId, taskId });
      setDetail(d);
    } catch (e) {
      setNotice({ text: `读取详情失败：${String(e)}`, tone: "error" });
    }
  };

  const triggerNow = async (taskId: string) => {
    setNotice({ text: "已加入 worklog 生成队列（后台异步执行，完成后会自动刷新列表）…", tone: "info" });
    try {
      const ack = await invoke<{ note?: string | null }>("autonomy_run_worklog_now", { projectId, taskId });
      if (ack?.note) setNotice({ text: ack.note, tone: "info" });
      clearScheduledRefreshes();
      for (const ms of [5000, 15000, 25000]) {
        const id = window.setTimeout(() => {
          void loadList(taskId);
        }, ms);
        refreshTimers.current.push(id);
      }
    } catch (e) {
      setNotice({ text: `触发生成失败：${String(e)}`, tone: "error" });
    }
  };

  const html = useMemo(
    () => (detail && mode === "preview" ? renderSafeMarkdownHtml(detail.markdown) : ""),
    [detail, mode],
  );

  return (
    <div data-testid="worklog-tab">
      <div className="au-toolbar">
        <span className="au-muted">完成任务退出、会话结束或空闲后自动生成，增量更新不重复消耗 token</span>
        <div className="au-chips">
          {selectedTaskId && (
            <button
              type="button"
              className="au-btn au-btn-primary"
              onClick={() => void triggerNow(selectedTaskId)}
            >
              <Play size={11} />
              为当前会话生成
            </button>
          )}
          <button type="button" className="au-icon-btn" aria-label="刷新记录" onClick={() => void loadList()}>
            <RefreshCw size={14} />
          </button>
        </div>
      </div>

      {notice && (
        <div className="au-notice" data-tone={notice.tone} role="status">
          {notice.text}
        </div>
      )}

      {rows.length === 0 && !loading ? (
        <div className="au-empty" data-testid="worklog-empty">
          还没有工作记录。跑完一段真实任务（或点上方「为当前会话生成」）后，这里会显示自动整理的目标、改动文件、踩坑修复和待办。
        </div>
      ) : (
        <div className="au-card" data-testid="worklog-list-cards">
          {rows.slice(0, 30).map((r) => (
            <button
              key={r.taskId}
              type="button"
              className="au-list-row au-worklog-item"
              data-selected={selectedId === r.taskId}
              aria-pressed={selectedId === r.taskId}
              data-testid={`worklog-row-${r.taskId}`}
              onClick={() => void openRow(r.taskId)}
            >
              <span className="au-row-main">
                <span className="au-row-title">{r.title}</span>
                <span className="au-row-sub">
                  {formatShortDateTime(r.endedAt)} · 文件 {r.fileCount} · 待办 {r.openItemsCount}
                </span>
              </span>
              <span className="au-pill" data-tone={r.status === "done" ? "ok" : "warn"}>
                {r.status === "done" ? "完成" : r.status === "failed" ? "失败" : r.status}
              </span>
            </button>
          ))}
        </div>
      )}

      {detail && (
        <div className="au-card" data-testid="worklog-detail">
          <div className="au-card-head">
            <div className="au-card-title">{rows.find((r) => r.taskId === detail.taskId)?.title || detail.taskId}</div>
            <div className="au-chips">
              <button
                type="button"
                className="au-chip"
                aria-pressed={mode === "preview"}
                onClick={() => setMode("preview")}
              >
                预览
              </button>
              <button
                type="button"
                className="au-chip"
                aria-pressed={mode === "raw"}
                onClick={() => setMode("raw")}
              >
                原文
              </button>
            </div>
          </div>
          <div className="au-meta-row">
            <span className="au-muted">
              {formatShortDateTime(rows.find((r) => r.taskId === detail.taskId)?.endedAt ?? 0)}
              {rows.find((r) => r.taskId === detail.taskId)?.model
                ? ` · ${modelShortLabel(rows.find((r) => r.taskId === detail.taskId)!.model!)}`
                : ""}
            </span>
            <button
              type="button"
              className="au-btn au-btn-ghost"
              onClick={() => onJumpToTask(detail.taskId)}
            >
              <ExternalLink size={11} />
              打开对应会话
            </button>
            <button
              type="button"
              className="au-btn au-btn-ghost"
              onClick={() => void triggerNow(detail.taskId)}
            >
              重新生成
            </button>
          </div>
          {mode === "preview" ? (
            <div className="au-detail-box au-md">
              <MarkdownPreviewContent html={html} onJump={() => {}} />
            </div>
          ) : (
            <pre className="au-pre">{detail.markdown}</pre>
          )}
        </div>
      )}

      <DocSyncSection projectId={projectId} selectedTaskId={selectedTaskId} />
    </div>
  );
}
