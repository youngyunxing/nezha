//! 统一会话历史记录（`docs/dispatcher-prd.md` §5.1 FR-3b）：
//! - 落盘 `~/.nezha/unified-session/records.json`（0700/0600 原子写，最多 200 条）；
//! - 前端统一入口派发经 `unified_session_record_activity` 写入排队/等待回复记录（按 `requestId` 幂等）；
//! - 会话一轮结束（`Stop` 输出安静后 emit `awaiting_review`）由 `record_stopped_turn` 用 `extract_task_facts`
//!   提取本轮原始用户输入（引用原话）与最终回复，回填给该任务最早匹配待回复记录（FIFO 一一对应）；
//!   **只记录统一入口产生的对话**：用户直接在左侧/终端输入的轮次不新建记录；旧 `source="terminal"` 记录读取过滤、写盘清理；
//! - 每次变更 emit `unified-session:changed` 通知前端刷新。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::autonomy::store::{hash16_hex, read_json_from, truncate_chars, write_json_atomic};

const MAX_RECORDS: usize = 200;
const MAX_USER_CHARS: usize = 600;
const MAX_REPLY_CHARS: usize = 3000;
const DUP_REPLY_WINDOW_MS: i64 = 120_000;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedSessionRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default)]
    pub task_title: String,
    pub user_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_path: Option<String>,
    pub status: String,
    pub source: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collab_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_record_id: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedActivityInput {
    pub kind: String,
    #[serde(default)]
    pub request_id: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub task_label: Option<String>,
    #[serde(default)]
    pub reply_text: Option<String>,
    #[serde(default)]
    pub collab_run_id: Option<String>,
    #[serde(default)]
    pub reply_to_record_id: Option<String>,
}

pub(crate) struct TurnReplyInput {
    task_id: String,
    project_id: Option<String>,
    session_id: Option<String>,
    session_path: Option<String>,
    orig_user: String,
    reply_text: String,
}

fn store_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

fn records_file_path() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let dir = home.join(".nezha").join("unified-session");
    crate::autonomy::store::ensure_private_dir(&dir)?;
    Ok(dir.join("records.json"))
}

fn sort_newest_first(list: &mut Vec<UnifiedSessionRecord>) {
    list.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
}

fn prune_and_save(path: &Path, list: &mut Vec<UnifiedSessionRecord>) -> Result<(), String> {
    sort_newest_first(list);
    if list.len() > MAX_RECORDS {
        list.truncate(MAX_RECORDS);
    }
    write_json_atomic(path, list)
}

/// 规范化 prompt 用于跨「前端派发文本」与「JSONL 用户消息」匹配：剥离 `[from: ...]` 前缀、压缩空白。
pub(crate) fn normalize_prompt_match(s: &str) -> String {
    let mut t = s.trim();
    for _ in 0..2 {
        if t.starts_with("[from: ") {
            if let Some(nl) = t.find('\n') {
                t = t[nl + 1..].trim();
            } else {
                break;
            }
        }
    }
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn prompt_texts_match(a: &str, b: &str) -> bool {
    let na = normalize_prompt_match(a);
    let nb = normalize_prompt_match(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    let ca: String = na.chars().take(120).collect();
    let cb: String = nb.chars().take(120).collect();
    ca == cb
}

fn clean_user_text(raw: &str) -> String {
    let clean = crate::telemetry::redact::redact_text(raw);
    truncate_chars(clean.trim(), MAX_USER_CHARS).0
}

fn clean_reply_text(raw: &str) -> String {
    truncate_chars(raw.trim(), MAX_REPLY_CHARS).0
}

fn fallback_title(project_id: Option<&str>) -> String {
    project_id
        .and_then(|pid| {
            crate::storage::load_projects()
                .ok()?
                .into_iter()
                .find(|p| p.id == pid)
                .map(|p| p.name)
        })
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "新会话".to_string())
}

/// 纯函数：应用前端派发活动（queued / delivered / waiting_reply / auto_collab），返回是否有记录变更。
pub(crate) fn apply_activity_in(list: &mut Vec<UnifiedSessionRecord>, a: &UnifiedActivityInput, now: i64) -> bool {
    let req_id = a.request_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let user_text = clean_user_text(&a.prompt);
    let label_opt = a.task_label.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let title = label_opt
        .map(|s| truncate_chars(s, 40).0)
        .unwrap_or_else(|| {
            if !user_text.is_empty() {
                truncate_chars(&user_text, 24).0
            } else {
                fallback_title(a.project_id.as_deref())
            }
        });

    match a.kind.as_str() {
        "queued" => {
            if let Some(rid) = req_id.as_deref() {
                if list.iter().any(|r| r.request_id.as_deref() == Some(rid)) {
                    return false;
                }
            }
            list.push(UnifiedSessionRecord {
                id: format!("us_{}", &hash16_hex(&format!("{req_id:?}:{now}"))[..12]),
                request_id: req_id,
                task_id: a.task_id.clone(),
                project_id: a.project_id.clone(),
                task_title: title,
                user_text,
                reply_text: None,
                session_id: None,
                session_path: None,
                status: "queued".into(),
                source: "unified".into(),
                created_at: now,
                updated_at: now,
                finished_at: None,
                collab_run_id: a.collab_run_id.clone(), reply_to_record_id: a.reply_to_record_id.clone(),
            });
            true
        }
        "delivered" | "waiting_reply" => {
            // 先按 requestId 精确找到 queued 记录原地更新（保证 3 条排队各自对应自己的记录）
            let mut found_idx = req_id.as_deref().and_then(|rid| list.iter().position(|r| r.request_id.as_deref() == Some(rid)));
            if found_idx.is_none() {
                // 兜底：该 task 下最老的匹配 prompt 的 queued 记录
                found_idx = list
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| {
                        r.status == "queued"
                            && a.task_id.is_some()
                            && r.task_id.as_deref() == a.task_id.as_deref()
                            && prompt_texts_match(&r.user_text, &user_text)
                    })
                    .map(|(i, _)| i)
                    .min_by_key(|i| list[*i].created_at);
            }
            if let Some(idx) = found_idx {
                let r = &mut list[idx];
                r.status = "waiting_reply".into();
                r.updated_at = now;
                if a.task_id.is_some() {
                    r.task_id = a.task_id.clone();
                }
                if a.project_id.is_some() {
                    r.project_id = a.project_id.clone();
                }
                if !user_text.is_empty() {
                    r.user_text = user_text;
                }
                if a.reply_to_record_id.is_some() {
                    r.reply_to_record_id = a.reply_to_record_id.clone();
                }
                // 早期无 taskName 时落的占位标题（如旧版「会话 179066...」或「新会话」）在拿到真实标签后回填
                if let Some(lbl) = label_opt {
                    if r.task_title == "新会话" || r.task_title.starts_with("会话 ") {
                        r.task_title = truncate_chars(lbl, 40).0;
                    }
                }
                return true;
            }
            if !user_text.is_empty() {
                list.push(UnifiedSessionRecord {
                    id: format!("us_{}", &hash16_hex(&format!("d:{req_id:?}:{now}:{}", user_text.len()))[..12]),
                    request_id: req_id,
                    task_id: a.task_id.clone(),
                    project_id: a.project_id.clone(),
                    task_title: title,
                    user_text,
                    reply_text: None,
                    session_id: None,
                    session_path: None,
                    status: "waiting_reply".into(),
                    source: "unified".into(),
                    created_at: now,
                    updated_at: now,
                    finished_at: None,
                    collab_run_id: a.collab_run_id.clone(), reply_to_record_id: a.reply_to_record_id.clone(),
                });
                return true;
            }
            false
        }
        "auto_collab" => {
            if let Some(rid) = req_id.as_deref() {
                if list.iter().any(|r| r.request_id.as_deref() == Some(rid)) {
                    return false;
                }
            }
            list.push(UnifiedSessionRecord {
                id: format!("us_{}", &hash16_hex(&format!("c:{req_id:?}:{now}"))[..12]),
                request_id: req_id,
                task_id: None,
                project_id: a.project_id.clone(),
                task_title: if title.starts_with("会话 ") { "多模型协同".into() } else { title },
                user_text,
                reply_text: Some("已自动进入多模型协同（Planner → Executor → 交叉 Reviewer），进度见底部协同进度卡；点此条可打开目标项目。".into()),
                session_id: None,
                session_path: None,
                status: "collab".into(),
                source: "unified".into(),
                created_at: now,
                updated_at: now,
                finished_at: Some(now),
                collab_run_id: a.collab_run_id.clone(), reply_to_record_id: a.reply_to_record_id.clone(),
            });
            true
        }
        "collab_steer_turn" => {
            // 右侧统一输入框被分拣到协同总控的一轮对话：先落「正在回复」，总控回复后按同一 requestId 原地回填
            let reply_clean = a.reply_text.as_deref().map(clean_reply_text).filter(|s| !s.is_empty());
            let has_reply = reply_clean.is_some();
            let next_status = if has_reply { "completed" } else { "waiting_reply" }.to_string();
            if let Some(rid) = req_id.as_deref() {
                if let Some(idx) = list.iter().position(|r| r.request_id.as_deref() == Some(rid)) {
                    let r = &mut list[idx];
                    r.status = next_status;
                    r.updated_at = now;
                    if has_reply {
                        r.finished_at = Some(now);
                        r.reply_text = reply_clean;
                    }
                    if let Some(lbl) = label_opt {
                        r.task_title = truncate_chars(lbl, 40).0;
                    }
                    if let Some(cr) = a.collab_run_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        r.collab_run_id = Some(cr.to_string());
                    }
                    if a.reply_to_record_id.is_some() {
                        r.reply_to_record_id = a.reply_to_record_id.clone();
                    }
                    return true;
                }
            }
            if user_text.is_empty() {
                return false;
            }
            list.push(UnifiedSessionRecord {
                id: format!("us_{}", &hash16_hex(&format!("st:{req_id:?}:{now}:{}", user_text.len()))[..12]),
                request_id: req_id,
                task_id: None,
                project_id: a.project_id.clone(),
                task_title: title,
                user_text,
                reply_text: reply_clean,
                session_id: None,
                session_path: None,
                status: next_status,
                source: "unified".into(),
                created_at: now,
                updated_at: now,
                finished_at: if has_reply { Some(now) } else { None },
                collab_run_id: a.collab_run_id.clone(), reply_to_record_id: a.reply_to_record_id.clone(),
            });
            true
        }
        "close_reply_record" => {
            // 定向追问因目标卡在 input_required / 唤醒失败未能发出：立即把 pending 卡关成「已完成」并写明原因，防永远转圈
            let Some(rid) = req_id.as_deref() else { return false; };
            let Some(idx) = list.iter().position(|r| r.request_id.as_deref() == Some(rid)) else { return false; };
            let msg = a
                .reply_text
                .as_deref()
                .map(clean_reply_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "本条追问未能送达，请打开原会话后重试。".into());
            let r = &mut list[idx];
            r.status = "completed".into();
            r.reply_text = Some(msg);
            r.finished_at = Some(now);
            r.updated_at = now;
            true
        }
        _ => false,
    }
}

/// 纯函数：某会话一轮结束回填回复。FIFO 严格配对：优先找 prompt 匹配的最早未完成记录，其次最早的 `waiting_reply`；
/// 无匹配统一入口待回复记录时返回 false、不新建记录（用户直接在左侧/终端聊的轮次不进统一会话时间线）。
pub(crate) fn record_turn_reply_in(list: &mut Vec<UnifiedSessionRecord>, t: &TurnReplyInput, now: i64) -> bool {
    let orig = clean_user_text(&t.orig_user);
    if orig.is_empty() {
        return false;
    }
    let reply = clean_reply_text(&t.reply_text);
    let reply_final = if reply.is_empty() { "（本轮已结束，详细输出请点击查看会话窗口。）".to_string() } else { reply };

    // 去重：同任务、同原话、同回复，且刚完成（120s 内）→ 同一轮重复 Stop，跳过
    let dup = list.iter().any(|r| {
        r.status == "completed"
            && r.task_id.as_deref() == Some(t.task_id.as_str())
            && r.finished_at.map(|ft| now.saturating_sub(ft) < DUP_REPLY_WINDOW_MS).unwrap_or(false)
            && prompt_texts_match(&r.user_text, &orig)
            && r.reply_text.as_deref() == Some(reply_final.as_str())
    });
    if dup {
        return false;
    }

    // 1) prompt 文本匹配的最早未完成记录（queued 或 waiting_reply）
    let mut target_idx: Option<usize> = list
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            (r.status == "queued" || r.status == "waiting_reply")
                && r.task_id.as_deref() == Some(t.task_id.as_str())
                && prompt_texts_match(&r.user_text, &orig)
        })
        .map(|(i, _)| i)
        .min_by_key(|i| list[*i].created_at);

    // 2) 兜底：该任务最早的 waiting_reply（覆盖 bracketed paste / 微差前缀情况）
    if target_idx.is_none() {
        target_idx = list
            .iter()
            .enumerate()
            .filter(|(_, r)| r.status == "waiting_reply" && r.task_id.as_deref() == Some(t.task_id.as_str()))
            .map(|(i, _)| i)
            .min_by_key(|i| list[*i].created_at);
    }

    if let Some(idx) = target_idx {
        let r = &mut list[idx];
        r.reply_text = Some(reply_final);
        r.status = "completed".into();
        r.finished_at = Some(now);
        r.updated_at = now;
        if !t.session_id.as_deref().unwrap_or("").is_empty() {
            r.session_id = t.session_id.clone();
        }
        if !t.session_path.as_deref().unwrap_or("").is_empty() {
            r.session_path = t.session_path.clone();
        }
        if r.project_id.is_none() {
            r.project_id = t.project_id.clone();
        }
        return true;
    }

    false
}

/// 纯函数：把某任务仍处于 `queued` / `waiting_reply` 的记录统一关闭为 `completed` 并写入说明，
/// 用于超时、失败、被中断/拒绝后停下等不会再触发正常 Stop 回填的场景，避免卡片永久转圈。
pub(crate) fn close_waiting_records_for_task_in(
    list: &mut Vec<UnifiedSessionRecord>,
    task_id: &str,
    note: &str,
    now: i64,
) -> bool {
    let mut changed = false;
    for r in list.iter_mut() {
        if r.task_id.as_deref() == Some(task_id) && (r.status == "queued" || r.status == "waiting_reply") {
            r.status = "completed".into();
            r.reply_text = Some(note.to_string());
            r.finished_at = Some(now);
            r.updated_at = now;
            changed = true;
        }
    }
    changed
}

/// 后台直接关闭某任务的统一会话未完成卡片并通知前端刷新（不阻塞主线程调用方时使用）。
pub(crate) fn close_task_waiting_records(app: &AppHandle, task_id: &str, note: &str) {
    let now = chrono::Local::now().timestamp_millis();
    if let Ok(true) = mutate_records(|list| close_waiting_records_for_task_in(list, task_id, note, now)) {
        notify_changed(app);
    }
}

/// 纯函数：剔除历史遗留的 `source == "terminal"` 记录（统一会话只保留统一入口来源），返回是否剔除了条目。
pub(crate) fn prune_terminal_records(list: &mut Vec<UnifiedSessionRecord>) -> bool {
    let before = list.len();
    list.retain(|r| r.source != "terminal");
    list.len() != before
}

/// 仅匹配旧版占位标题「会话 <纯数字ID>」，不误伤「会话 超时怎么修」这类真实标题。
fn is_numeric_session_placeholder(title: &str) -> bool {
    let t = title.trim();
    let Some(rest) = t.strip_prefix("会话 ") else { return false };
    let r = rest.trim();
    !r.is_empty() && r.chars().all(|c| c.is_ascii_digit())
}

fn record_label_from_parts(
    project_name: Option<&str>,
    task_name: Option<&str>,
    task_prompt: &str,
    user_text: &str,
) -> String {
    let named = task_name.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let prompt_sum = {
        let p = clean_user_text(task_prompt);
        if p.is_empty() { String::new() } else { truncate_chars(&p, 24).0 }
    };
    let base = named.or_else(|| if prompt_sum.is_empty() { None } else { Some(prompt_sum) }).unwrap_or_else(|| {
        let u = user_text.trim();
        if u.is_empty() { "新会话".to_string() } else { truncate_chars(u, 24).0 }
    });
    match project_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pn) => format!("{pn} · {base}"),
        None => base,
    }
}

/// 纯函数：把历史遗留的数字占位 `task_title`（`会话 <纯数字ID>`）替换为真实可读标签；
/// 已完成/已关闭的旧记录同样回填（原逻辑只在新的 delivered/waiting_reply 事件里回填，存量完成记录永远不改）。
pub(crate) fn backfill_numeric_placeholder_titles_in(
    list: &mut Vec<UnifiedSessionRecord>,
    resolver: &dyn Fn(&UnifiedSessionRecord) -> String,
) -> bool {
    let mut changed = false;
    for r in list.iter_mut() {
        if !is_numeric_session_placeholder(&r.task_title) {
            continue;
        }
        let next = truncate_chars(resolver(r).trim(), 40).0;
        if !next.is_empty() && !is_numeric_session_placeholder(&next) && r.task_title != next {
            r.task_title = next;
            changed = true;
        }
    }
    changed
}

/// 有占位标题才读项目/任务元数据（平时零额外磁盘 IO）；只按记录所属 projectId 定向加载对应 tasks.json。
fn backfill_numeric_placeholder_titles_from_storage(list: &mut Vec<UnifiedSessionRecord>) -> bool {
    if !list.iter().any(|r| is_numeric_session_placeholder(&r.task_title)) {
        return false;
    }
    let projects = crate::storage::load_projects().unwrap_or_default();
    let mut tasks_by_project: std::collections::HashMap<String, Vec<crate::storage::Task>> = std::collections::HashMap::new();
    for r in list.iter().filter(|r| is_numeric_session_placeholder(&r.task_title)) {
        if let Some(pid) = r.project_id.as_deref().filter(|s| !s.trim().is_empty()) {
            if !tasks_by_project.contains_key(pid) {
                if let Ok(ts) = crate::storage::load_project_tasks(pid.to_string()) {
                    tasks_by_project.insert(pid.to_string(), ts);
                }
            }
        }
    }
    backfill_numeric_placeholder_titles_in(list, &|r| {
        let pid = r.project_id.as_deref().unwrap_or("");
        let tid = r.task_id.as_deref().unwrap_or("");
        let proj_name = projects.iter().find(|p| p.id == pid).map(|p| p.name.as_str());
        let task = tasks_by_project.get(pid).and_then(|ts| ts.iter().find(|t| t.id == tid));
        match task {
            Some(t) => record_label_from_parts(proj_name, t.name.as_deref(), &t.prompt, &r.user_text),
            None => {
                let u = r.user_text.trim();
                if !u.is_empty() {
                    truncate_chars(u, 24).0
                } else if let Some(pn) = proj_name.filter(|n| !n.trim().is_empty()) {
                    pn.to_string()
                } else {
                    fallback_title(r.project_id.as_deref())
                }
            }
        }
    })
}

fn mutate_records<F: FnOnce(&mut Vec<UnifiedSessionRecord>) -> bool>(f: F) -> Result<bool, String> {
    let _guard = store_lock().lock();
    let path = records_file_path()?;
    let mut list: Vec<UnifiedSessionRecord> = read_json_from(&path, Vec::new());
    let mut changed = f(&mut list);
    // 写盘顺手清理旧 terminal 记录与数字占位标题；即便本轮返回 false 只要清了旧数据也算有变更触发前端刷新
    if prune_terminal_records(&mut list) {
        changed = true;
    }
    if backfill_numeric_placeholder_titles_from_storage(&mut list) {
        changed = true;
    }
    if changed {
        prune_and_save(&path, &mut list)?;
    }
    Ok(changed)
}

fn notify_changed(app: &AppHandle) {
    let _ = app.emit("unified-session:changed", ());
}

#[tauri::command]
pub async fn unified_session_list_records(limit: Option<usize>) -> Result<Vec<UnifiedSessionRecord>, String> {
    tokio::task::spawn_blocking(move || {
        let _guard = store_lock().lock();
        let path = records_file_path()?;
        let mut list: Vec<UnifiedSessionRecord> = read_json_from(&path, Vec::new());
        let mut changed = prune_terminal_records(&mut list);
        if backfill_numeric_placeholder_titles_from_storage(&mut list) {
            changed = true;
        }
        sort_newest_first(&mut list);
        if changed {
            // 持久化自愈结果（注意不能用调用方较小的 limit 截断落盘，prune_and_save 只按 MAX_RECORDS 封顶）
            prune_and_save(&path, &mut list)?;
        }
        let cap = limit.unwrap_or(100).min(MAX_RECORDS);
        list.truncate(cap);
        Ok(list)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn unified_session_record_activity(app: AppHandle, activity: UnifiedActivityInput) -> Result<(), String> {
    let now = chrono::Local::now().timestamp_millis();
    let changed = tokio::task::spawn_blocking(move || mutate_records(|list| apply_activity_in(list, &activity, now)))
        .await
        .map_err(|e| e.to_string())??;
    if changed {
        notify_changed(&app);
    }
    Ok(())
}

/// 在 `Stop` 输出安静、状态落为 `awaiting_review` 后调用（后台线程执行，绝不阻塞 event_watcher）。
pub(crate) fn record_stopped_turn(app: &AppHandle, task_id: &str, session_id_hint: &str, transcript_path_hint: &str) {
    if task_id.trim().is_empty() {
        return;
    }
    // 解析任务归属与 JSONL 路径
    let mut project_id: Option<String> = None;
    let mut task_session_id: Option<String> = None;
    let mut task_session_path: Option<String> = None;

    if let Ok(projects) = crate::storage::load_projects() {
        for p in &projects {
            if let Ok(tasks) = crate::storage::load_project_tasks(p.id.clone()) {
                if let Some(t) = tasks.into_iter().find(|t| t.id == task_id) {
                    project_id = Some(p.id.clone());
                    task_session_id = t.claude_session_id.clone();
                    task_session_path = t.claude_session_path.clone();
                    break;
                }
            }
        }
    }

    let path = if !transcript_path_hint.is_empty() && Path::new(transcript_path_hint).is_file() {
        transcript_path_hint.to_string()
    } else {
        task_session_path.clone().unwrap_or_default()
    };
    if path.is_empty() || !Path::new(&path).is_file() {
        return;
    }

    let Ok(facts) = crate::session::extract_task_facts(&path) else { return };
    let orig_user = facts.user_messages.last().cloned().unwrap_or_default();
    if orig_user.trim().is_empty() {
        return;
    }

    let sid = if session_id_hint.trim().is_empty() { task_session_id } else { Some(session_id_hint.to_string()) };
    let input = TurnReplyInput {
        task_id: task_id.to_string(),
        project_id: project_id.clone(),
        session_id: sid.filter(|s| !s.trim().is_empty()),
        session_path: Some(path),
        orig_user,
        reply_text: facts.final_assistant_text,
    };
    let now = chrono::Local::now().timestamp_millis();
    if let Ok(true) = mutate_records(|list| record_turn_reply_in(list, &input, now)) {
        notify_changed(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(kind: &str, rid: &str, task: &str, prompt: &str) -> UnifiedActivityInput {
        UnifiedActivityInput {
            kind: kind.into(),
            request_id: Some(rid.into()),
            prompt: prompt.into(),
            task_id: if task.is_empty() { None } else { Some(task.into()) },
            project_id: Some("p1".into()),
            task_label: Some("测试会话".into()),
            reply_text: None,
            collab_run_id: None, reply_to_record_id: None,
        }
    }

    fn by_rid<'a>(list: &'a [UnifiedSessionRecord], rid: &str) -> &'a UnifiedSessionRecord {
        list.iter().find(|r| r.request_id.as_deref() == Some(rid)).unwrap()
    }

    #[test]
    fn task_title_never_falls_back_to_raw_project_id_and_backfills_label() {
        let mut list: Vec<UnifiedSessionRecord> = Vec::new();
        let mut a = act("waiting_reply", "r-title-1", "t-title-1", "看一下期权辅助面板通知");
        a.task_label = None;
        assert!(apply_activity_in(&mut list, &a, 100));
        assert_eq!(list[0].task_title, "看一下期权辅助面板通知", "无标签时回落需求摘要，绝不拼 projectId");
        // 旧版遗留的数字占位标题在有真实标签后回填
        list[0].task_title = "会话 1790662975367".into();
        a.task_label = Some("JQuanStrategy · 期权辅助面板".into());
        assert!(apply_activity_in(&mut list, &a, 200));
        assert_eq!(list[0].task_title, "JQuanStrategy · 期权辅助面板");
    }

    #[test]
    fn numeric_placeholder_titles_backfill_completed_records_and_keep_real_titles() {
        let mut list = vec![
            UnifiedSessionRecord {
                id: "us_old_done".into(), request_id: Some("r-legacy".into()),
                task_id: Some("t-legacy".into()), project_id: Some("1790662975367".into()),
                task_title: "会话 1790662975367".into(),
                user_text: "嗯，加一个二级超跌吧，以中证全指为准".into(),
                reply_text: Some("已完成的真实回复".into()), session_id: None, session_path: None,
                status: "completed".into(), source: "unified".into(),
                created_at: 100, updated_at: 200, finished_at: Some(200), collab_run_id: None, reply_to_record_id: None,
            },
            UnifiedSessionRecord {
                id: "us_real_title".into(), request_id: None, task_id: None, project_id: None,
                task_title: "会话 超时怎么修".into(), user_text: "u".into(), reply_text: None,
                session_id: None, session_path: None, status: "waiting_reply".into(), source: "unified".into(),
                created_at: 90, updated_at: 90, finished_at: None, collab_run_id: None, reply_to_record_id: None,
            },
            UnifiedSessionRecord {
                id: "us_no_task".into(), request_id: None, task_id: Some("t-gone".into()), project_id: None,
                task_title: "会话 12345".into(), user_text: "已删除任务的原话需求".into(), reply_text: None,
                session_id: None, session_path: None, status: "completed".into(), source: "unified".into(),
                created_at: 80, updated_at: 80, finished_at: Some(80), collab_run_id: None, reply_to_record_id: None,
            },
        ];
        let resolver = |r: &UnifiedSessionRecord| match r.id.as_str() {
            "us_old_done" => record_label_from_parts(Some("JQuanStrategy"), None, "然后看一下期权辅助面板，一级超接和二级超接会通知我的飞书吗", &r.user_text),
            _ => r.user_text.clone(),
        };
        assert!(backfill_numeric_placeholder_titles_in(&mut list, &resolver));
        assert_eq!(list[0].task_title, "JQuanStrategy · 然后看一下期权辅助面板，一级超接和二级超接会通知");
        assert_eq!(list[0].status, "completed", "只改标题，绝不触碰已完成回复与状态");
        assert_eq!(list[0].reply_text.as_deref(), Some("已完成的真实回复"));
        assert_eq!(list[1].task_title, "会话 超时怎么修", "非数字的真实标题绝不被覆盖");
        assert!(!is_numeric_session_placeholder(&list[2].task_title));
        // 幂等：再次执行返回 false，不触发多余写盘
        assert!(!backfill_numeric_placeholder_titles_in(&mut list, &resolver));
        // 解析器异常返回仍是数字占位时不写入
        let mut bad = list.clone();
        bad[0].task_title = "会话 999".into();
        assert!(!backfill_numeric_placeholder_titles_in(&mut bad, &|_| "会话 888".to_string()));
        assert_eq!(bad[0].task_title, "会话 999");
    }

    #[test]
    fn close_waiting_records_for_task_closes_queued_and_waiting_only() {
        let mut list: Vec<UnifiedSessionRecord> = Vec::new();
        assert!(apply_activity_in(&mut list, &act("waiting_reply", "r1", "t1", "第一条"), 100));
        assert!(apply_activity_in(&mut list, &act("waiting_reply", "r2", "t1", "第二条"), 200));
        assert!(apply_activity_in(&mut list, &act("waiting_reply", "r3", "t2", "别的任务"), 300));
        assert!(close_waiting_records_for_task_in(&mut list, "t1", "中途已停下，可补充继续", 500));
        assert_eq!(by_rid(&list, "r1").status, "completed");
        assert_eq!(by_rid(&list, "r2").status, "completed");
        assert_eq!(by_rid(&list, "r2").reply_text.as_deref(), Some("中途已停下，可补充继续"));
        assert_eq!(by_rid(&list, "r3").status, "waiting_reply", "其他任务的等待不受影响");
        // 已关闭后再次关闭幂等返回 false
        assert!(!close_waiting_records_for_task_in(&mut list, "t1", "重复", 600));
    }

    #[test]
    fn three_queued_questions_pair_fifo_one_to_one_without_mixing() {
        let mut list: Vec<UnifiedSessionRecord> = Vec::new();
        // 用户连说 3 件事到同一个会话 t1：第 1 件先发（waiting_reply），第 2、3 件还在排队
        assert!(apply_activity_in(&mut list, &act("queued", "r1", "t1", "第一件事：改标题"), 100));
        assert!(apply_activity_in(&mut list, &act("delivered", "r1", "t1", "第一件事：改标题"), 200));
        assert!(apply_activity_in(&mut list, &act("queued", "r2", "t1", "第二件事：补单测"), 300));
        assert!(apply_activity_in(&mut list, &act("queued", "r3", "t1", "第三件事：更新文档"), 400));

        // 第 1 轮 Stop 回复回来：只能回填 r1，r2/r3 保持排队不动！
        let t1 = TurnReplyInput {
            task_id: "t1".into(), project_id: Some("p1".into()),
            session_id: Some("sid-1".into()), session_path: Some("/tmp/s1.jsonl".into()),
            orig_user: "第一件事：改标题".into(), reply_text: "标题已改好。".into(),
        };
        assert!(record_turn_reply_in(&mut list, &t1, 10_000));
        assert_eq!(by_rid(&list, "r1").status, "completed");
        assert_eq!(by_rid(&list, "r1").reply_text.as_deref(), Some("标题已改好。"));
        assert_eq!(by_rid(&list, "r2").status, "queued");
        assert!(by_rid(&list, "r2").reply_text.is_none());
        assert_eq!(by_rid(&list, "r3").status, "queued");

        // 队列排空第 2 件（delivered），随后第 2 轮 Stop 回复
        assert!(apply_activity_in(&mut list, &act("delivered", "r2", "t1", "第二件事：补单测"), 20_000));
        let t2 = TurnReplyInput { orig_user: "第二件事：补单测".into(), reply_text: "单测已补齐并通过。".into(), ..t1_clone(&t1) };
        assert!(record_turn_reply_in(&mut list, &t2, 30_000));
        assert_eq!(by_rid(&list, "r2").reply_text.as_deref(), Some("单测已补齐并通过。"));
        assert!(by_rid(&list, "r3").reply_text.is_none());

        // 第 3 件
        assert!(apply_activity_in(&mut list, &act("delivered", "r3", "t1", "第三件事：更新文档"), 40_000));
        let t3 = TurnReplyInput { orig_user: "第三件事：更新文档".into(), reply_text: "文档已更新。".into(), ..t1_clone(&t1) };
        assert!(record_turn_reply_in(&mut list, &t3, 50_000));
        assert_eq!(by_rid(&list, "r3").status, "completed");
        assert_eq!(list.len(), 3, "exactly 3 records for 3 questions, never duplicated");
    }

    fn t1_clone(t: &TurnReplyInput) -> TurnReplyInput {
        TurnReplyInput {
            task_id: t.task_id.clone(),
            project_id: t.project_id.clone(),
            session_id: t.session_id.clone(),
            session_path: t.session_path.clone(),
            orig_user: t.orig_user.clone(),
            reply_text: t.reply_text.clone(),
        }
    }

    #[test]
    fn direct_terminal_turn_creates_no_record_and_legacy_terminal_records_pruned() {
        let mut list: Vec<UnifiedSessionRecord> = Vec::new();
        let t = TurnReplyInput {
            task_id: "t9".into(), project_id: Some("p2".into()),
            session_id: Some("sid-9".into()), session_path: Some("/tmp/s9.jsonl".into()),
            orig_user: "[from: ou_123]\n直接帮我把这个 bug 修了".into(),
            reply_text: "已经修好并通过编译。".into(),
        };
        assert!(!record_turn_reply_in(&mut list, &t, 5_000));
        assert!(list.is_empty(), "直接在左侧/终端聊的轮次绝不新建记录");
        // 重复 Stop 也不新建
        assert!(!record_turn_reply_in(&mut list, &t, 6_000));
        assert!(list.is_empty());

        // 历史已落盘的 terminal 记录被清理，unified 记录完整保留且回填不受影响
        let mut legacy = UnifiedSessionRecord {
            id: "us_old_t".into(), request_id: None, task_id: Some("t9".into()), project_id: Some("p2".into()),
            task_title: "旧终端".into(), user_text: "以前直接在终端聊的".into(), reply_text: Some("旧回复".into()),
            session_id: None, session_path: None, status: "completed".into(), source: "terminal".into(),
            created_at: 100, updated_at: 200, finished_at: Some(200), collab_run_id: None, reply_to_record_id: None,
        };
        list.push(legacy.clone());
        legacy.id = "us_old_u".into();
        legacy.source = "unified".into();
        legacy.status = "waiting_reply".into();
        legacy.reply_text = None;
        legacy.finished_at = None;
        list.push(legacy);
        assert!(prune_terminal_records(&mut list));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "us_old_u");
        assert!(record_turn_reply_in(&mut list, &t, 10_000), "统一入口发出的记录仍正常 FIFO 回填回复");
        assert_eq!(list[0].status, "completed");
    }

    #[test]
    fn collab_steer_turn_upserts_pending_then_reply_and_is_not_stolen_by_pty_turns() {
        let mut list: Vec<UnifiedSessionRecord> = Vec::new();
        let base = UnifiedActivityInput {
            kind: "collab_steer_turn".into(),
            request_id: Some("req-steer-1".into()),
            prompt: "小红书那个先别发视频".into(),
            task_id: None,
            project_id: Some("p1".into()),
            task_label: Some("协同：小市值策略在QMT运行".into()),
            reply_text: None,
            collab_run_id: Some("run_video_1".into()),
            reply_to_record_id: None,
        };
        assert!(apply_activity_in(&mut list, &base, 1_000));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].status, "waiting_reply");
        assert_eq!(list[0].collab_run_id.as_deref(), Some("run_video_1"));
        assert!(list[0].reply_text.is_none());

        // 其他后台 PTY 会话的 Stop 回填绝不会抢走这条无 taskId 的协同记录
        assert!(!record_turn_reply_in(
            &mut list,
            &TurnReplyInput {
                task_id: "some-other-task".into(),
                project_id: Some("p1".into()),
                session_id: None,
                session_path: None,
                orig_user: "小红书那个先别发视频".into(),
                reply_text: "无关会话回复".into(),
            },
            1_500,
        ));
        assert_eq!(list[0].status, "waiting_reply");

        // 同一 requestId 回填总控回复 → 原地变 completed，不新增第二条
        let done = UnifiedActivityInput { reply_text: Some("已通知图文子 Agent 完成收尾后先不发视频。".into()), ..base };
        assert!(apply_activity_in(&mut list, &done, 2_000));
        assert_eq!(list.len(), 1);
        let r = by_rid(&list, "req-steer-1");
        assert_eq!(r.status, "completed");
        assert_eq!(r.finished_at, Some(2_000));
        assert_eq!(r.reply_text.as_deref(), Some("已通知图文子 Agent 完成收尾后先不发视频。"));
        assert_eq!(r.task_id, None);
    }

    #[test]
    fn targeted_followup_keeps_reply_to_record_id_through_queue_deliver_reply_and_closes_on_block() {
        let mut list: Vec<UnifiedSessionRecord> = Vec::new();
        let queued = UnifiedActivityInput {
            reply_to_record_id: Some("us_parent_card".into()),
            ..act("queued", "req-fu-1", "t-exec", "阈值改成 5% 行不行")
        };
        assert!(apply_activity_in(&mut list, &queued, 1_000));
        // 模拟 DispatchExecutor 后续发出 delivered / waiting_reply（不带 replyToRecordId）也不丢引用关联
        assert!(apply_activity_in(&mut list, &act("delivered", "req-fu-1", "t-exec", "阈值改成 5% 行不行"), 1_200));
        assert_eq!(by_rid(&list, "req-fu-1").reply_to_record_id.as_deref(), Some("us_parent_card"));
        assert_eq!(by_rid(&list, "req-fu-1").status, "waiting_reply");

        // PTY Stop 正常回填回复，且保留 reply_to_record_id 便于卡片显示「↩ 回复：…」
        assert!(record_turn_reply_in(
            &mut list,
            &TurnReplyInput {
                task_id: "t-exec".into(),
                project_id: Some("p1".into()),
                session_id: None,
                session_path: None,
                orig_user: "阈值改成 5% 行不行".into(),
                reply_text: "可以，改成 5% 后已经跑通测试。".into(),
            },
            5_000,
        ));
        let done = by_rid(&list, "req-fu-1");
        assert_eq!(done.status, "completed");
        assert_eq!(done.reply_to_record_id.as_deref(), Some("us_parent_card"));
        assert_eq!(done.reply_text.as_deref(), Some("可以，改成 5% 后已经跑通测试。"));

        // 若追问因权限弹窗未发出：close_reply_record 立即落原因，不永久转圈
        assert!(apply_activity_in(&mut list, &act("queued", "req-fu-2", "t-exec", "再追加一条"), 6_000));
        assert!(apply_activity_in(
            &mut list,
            &UnifiedActivityInput { reply_text: Some("未发送：目标会话正在等你确认权限，处理后再发即可。".into()), ..act("close_reply_record", "req-fu-2", "t-exec", "再追加一条") },
            6_100,
        ));
        let closed = by_rid(&list, "req-fu-2");
        assert_eq!(closed.status, "completed");
        assert!(closed.reply_text.as_deref().unwrap().contains("未发送"));
        assert_eq!(closed.finished_at, Some(6_100));
    }

    #[test]
    fn prompt_match_strips_from_prefix_and_whitespace() {
        assert!(prompt_texts_match("[from: ou_abc]\n修复   登录 bug", "修复 登录 bug"));
        assert!(!prompt_texts_match("修 A", "修 B"));
        assert!(!prompt_texts_match("", "修 B"));
    }
}
