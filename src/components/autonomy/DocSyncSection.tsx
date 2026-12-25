import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FileSearch, History, Loader2, Play, RotateCcw, ShieldCheck } from "lucide-react";
import type { DocBackupBatch, DocTargetView, DriftIssue } from "../../types";
import { formatShortDateTime } from "./autonomyFormat";

export function DocSyncSection({
  projectId,
  selectedTaskId,
}: {
  projectId: string;
  selectedTaskId: string | null;
}) {
  const [targets, setTargets] = useState<DocTargetView[]>([]);
  const [backups, setBackups] = useState<DocBackupBatch[]>([]);
  const [events, setEvents] = useState<Array<{ id?: string; ts: number; kind: string; data?: Record<string, unknown> }>>([]);
  const [newPath, setNewPath] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [driftIssues, setDriftIssues] = useState<DriftIssue[] | null>(null);
  const [driftScanned, setDriftScanned] = useState(0);
  const timersRef = useRef<number[]>([]);

  const clearTimers = () => {
    for (const t of timersRef.current) window.clearTimeout(t);
    timersRef.current = [];
  };

  useEffect(() => () => clearTimers(), []);

  const load = useCallback(async () => {
    setError("");
    try {
      const [tList, bList, evList] = await Promise.all([
        invoke<DocTargetView[]>("autonomy_list_doc_targets", { projectId }),
        invoke<DocBackupBatch[]>("autonomy_list_doc_backups", { projectId, limit: 8 }),
        invoke<Array<{ id?: string; ts: number; kind: string; data?: Record<string, unknown> }>>("telemetry_query", {
          filter: { domain: "autonomy", projectId, days: 7, limit: 80 },
        }),
      ]);
      setTargets(Array.isArray(tList) ? tList : []);
      setBackups(Array.isArray(bList) ? bList : []);
      const evs = Array.isArray(evList)
        ? evList.filter((e) => e.kind === "doc.updated" || e.kind === "doc.suggestion").slice(0, 8)
        : [];
      setEvents(evs);
    } catch (e) {
      setError(String(e));
    }
  }, [projectId]);

  useEffect(() => {
    void load();
  }, [load]);

  const scheduleRefresh = () => {
    clearTimers();
    for (const ms of [8000, 20000]) {
      timersRef.current.push(window.setTimeout(() => void load(), ms));
    }
  };

  const toggleAuto = async (v: DocTargetView) => {
    if (!v.allowed) return;
    setBusy(`toggle:${v.path}`);
    setError("");
    try {
      const next = await invoke<DocTargetView[]>("autonomy_set_doc_target", {
        projectId,
        path: v.path,
        autoUpdate: !v.autoUpdate,
        role: v.role,
      });
      setTargets(Array.isArray(next) ? next : []);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const addCustom = async () => {
    const p = newPath.trim();
    if (!p) return;
    setBusy("add");
    setError("");
    try {
      const next = await invoke<DocTargetView[]>("autonomy_set_doc_target", {
        projectId,
        path: p,
        autoUpdate: false,
        role: "说明文档",
      });
      setTargets(Array.isArray(next) ? next : []);
      setNewPath("");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const runNow = async (path: string | null) => {
    setBusy(path ? `run:${path}` : "run:all");
    setError("");
    try {
      const res = await invoke<{ jobId?: string }>("autonomy_run_doc_update_now", {
        projectId,
        taskId: selectedTaskId || null,
        path,
      });
      setNotice(
        `已入队活文档检查作业（${res?.jobId ?? "后台队列"}）。通过唯一匹配与安全校验的修改会备份后写入工作区（不 commit），可稍后刷新或点「还原」。`,
      );
      scheduleRefresh();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const restoreBackup = async (b: DocBackupBatch) => {
    setBusy(`restore:${b.backupId}`);
    setError("");
    try {
      const res = await invoke<{ restoredFiles?: string[] }>("autonomy_restore_doc_backup", {
        projectId,
        backupId: b.backupId,
      });
      setNotice(`已还原 ${res?.restoredFiles?.length ?? b.files.length} 个文档到备份版本（还原前版本已自动另存备份，可再次还原来撤销）。`);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const runDrift = async () => {
    setBusy("drift");
    setError("");
    try {
      const res = await invoke<{ issues?: DriftIssue[]; scannedFiles?: number }>("autonomy_drift_scan", { projectId });
      setDriftIssues(Array.isArray(res?.issues) ? res.issues : []);
      setDriftScanned(res?.scannedFiles ?? 0);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <details className="au-details" data-testid="doc-sync-section" open>
      <summary>活文档与白名单（只改说明类文档，禁改规则/状态契约）</summary>
      <div className="au-details-body">
        <div className="au-muted">
          仅允许 `README.md`/`README_EN.md`/`CHANGELOG.md` 与 `docs/**/*.md`；`AGENTS.md`/`CLAUDE.md`/`docs/状态机.md` 等硬性禁改。
          开启自动更新后，只有命中文档引用代码变更或脚本变更才触发模型定向编辑，且 `oldString` 必须唯一精确匹配。
        </div>

        {error && (
          <div className="au-notice" data-tone="error" role="alert">
            {error}
          </div>
        )}
        {notice && (
          <div className="au-notice" data-tone="info" role="status">
            {notice}
          </div>
        )}

        {targets.map((v) => (
          <div key={v.path} className="au-list-row" data-testid={`doc-target-${v.path}`}>
            <div className="au-row-main">
              <div className="au-row-title">{v.path}</div>
              <div className="au-row-sub">
                {v.exists ? "文件存在" : "未创建"} · {v.role}
                {!v.allowed ? " · 硬性禁改保护" : ""}
              </div>
            </div>
            {v.allowed ? (
              <div className="au-chips">
                <button
                  type="button"
                  role="switch"
                  aria-label={`自动更新 ${v.path}`}
                  aria-checked={v.autoUpdate}
                  className="au-switch"
                  data-checked={v.autoUpdate ? "true" : "false"}
                  disabled={busy !== null}
                  onClick={() => void toggleAuto(v)}
                />
                <button
                  type="button"
                  className="au-btn au-btn-ghost"
                  disabled={busy !== null || !v.exists}
                  onClick={() => void runNow(v.path)}
                >
                  定向更新
                </button>
              </div>
            ) : (
              <span className="au-pill">禁改保护</span>
            )}
          </div>
        ))}

        <div className="au-chips">
          <input
            className="au-input"
            aria-label="添加活文档白名单路径"
            placeholder="添加 docs/xxx.md（默认先不自动更新）"
            value={newPath}
            onChange={(e) => setNewPath(e.target.value)}
          />
          <button type="button" className="au-btn" disabled={busy !== null || !newPath.trim()} onClick={() => void addCustom()}>
            加入白名单
          </button>
        </div>

        <div className="au-chips">
          <button type="button" className="au-btn" disabled={busy !== null} onClick={() => void runNow(null)}>
            {busy === "run:all" ? <Loader2 size={11} className="au-spin" /> : <Play size={11} />}
            检查已开启自动更新的文档
          </button>
          <button type="button" className="au-btn au-btn-ghost" disabled={busy !== null} onClick={() => void runDrift()}>
            <FileSearch size={11} />
            文档漂移体检
          </button>
        </div>

        {driftIssues && (
          <div className="au-card" data-testid="drift-result">
            <div className="au-card-title">
              <ShieldCheck size={12} /> 漂移体检（扫描 {driftScanned} 篇文档）
            </div>
            {driftIssues.length === 0 ? (
              <div className="au-muted">未发现失效路径引用或过期脚本命令。</div>
            ) : (
              driftIssues.map((it, idx) => (
                <div key={`${it.file}-${idx}`} className="au-muted">
                  {it.file}：{it.issue === "missing_path" ? "路径不存在" : "脚本不存在"} — {it.detail}
                </div>
              ))
            )}
          </div>
        )}

        {events.length > 0 && (
          <div className="au-card" data-testid="doc-events-card">
            <div className="au-card-title">近期活文档动态</div>
            {events.map((e, i) => (
              <div key={`${e.id ?? i}-${e.ts}`} className="au-muted">
                [{e.kind}] {formatShortDateTime(e.ts)}
                {e.data?.file ? ` · ${String(e.data.file)}` : ""}
                {Array.isArray(e.data?.files) ? ` · ${(e.data?.files as string[]).join(", ")}` : ""}
              </div>
            ))}
          </div>
        )}

        {backups.length > 0 && (
          <div className="au-card" data-testid="doc-backups-card">
            <div className="au-card-title">
              <History size={12} /> 活文档备份与一键还原
            </div>
            {backups.map((b) => (
              <div key={b.backupId} className="au-list-row" data-testid={`doc-backup-${b.backupId}`}>
                <div className="au-row-main">
                  <div className="au-row-title">{b.files.map((f) => f.path).join(", ")}</div>
                  <div className="au-row-sub">
                    {formatShortDateTime(b.createdAt)} · {b.reason}
                  </div>
                </div>
                <button
                  type="button"
                  className="au-btn"
                  disabled={busy !== null}
                  onClick={() => void restoreBackup(b)}
                >
                  <RotateCcw size={11} />
                  一键还原
                </button>
              </div>
            ))}
          </div>
        )}
      </div>
    </details>
  );
}
