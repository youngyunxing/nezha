//! 工作区自动合并与用户指令提交合并（`docs/dispatcher-prd.md` §11「2026-12-25 全自动修订」）：
//! - 跑完自动把工作树改动原子合入主工作区：`git apply --check` → `git apply`（不带 `--reject` / `--index` / `--3way`，全有或全无，不动 `HEAD`、不 commit）；
//! - 幂等：`git apply --check --reverse` 已通过说明该补丁已在工作区中 → 跳过不重复应用（无需额外状态表，重启后同样幂等）；
//! - 安全：worktree 一律由后端按 `project_id` 从 `storage` Task 记录解析并校验与主仓共享 git common dir，拒绝前端传任意路径；
//! - 用户说「提交」才执行：`git add -A` → fast 档模型生成单行 message（失败回退确定文案）→ `git commit -F`（尊重仓库 hooks）；
//!   仅清理与提交后新 HEAD 内容完全一致、且无未跟踪非忽略文件的 worktree（零代码丢失）。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::autonomy::store::{ensure_private_dir, ensure_private_file, truncate_chars};

#[derive(Clone, Debug)]
pub(crate) struct WorktreeTarget {
    pub task_id: String,
    pub worktree_path: PathBuf,
    pub branch: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConflictedWorktree {
    pub task_id: String,
    pub branch: String,
    pub reason: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMergeReport {
    pub applied: Vec<String>,
    pub skipped_already: Vec<String>,
    pub skipped_empty: Vec<String>,
    pub conflicted: Vec<ConflictedWorktree>,
    pub summary: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommitMergeReport {
    pub committed: bool,
    pub commit_hash: Option<String>,
    pub message: String,
    pub merged_summary: String,
    pub removed_task_ids: Vec<String>,
    pub summary: String,
}

fn git_output(cwd: &Path, args: &[&str]) -> Result<Output, String> {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("调用 git 失败：{e}"))
}

fn git_str(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_output(cwd, args)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(truncate_chars(&err, 200).0);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn prepare_tmp_dir() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "找不到用户目录".to_string())?;
    let dir = home.join(".nezha").join("worktree-sync");
    ensure_private_dir(&dir)?;
    Ok(dir)
}

fn write_private_tmp(dir: &Path, name_hint: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    ensure_private_dir(dir)?;
    let hash = sha256_hex(name_hint.as_bytes());
    let p = dir.join(format!("tmp-{}-{}.dat", &hash[..12], chrono::Local::now().timestamp_millis()));
    fs::write(&p, bytes).map_err(|e| format!("写临时补丁文件失败：{e}"))?;
    ensure_private_file(&p)?;
    Ok(p)
}

fn same_git_common_dir(project_root: &Path, wt: &Path) -> bool {
    let Ok(a) = git_str(project_root, &["rev-parse", "--path-format=absolute", "--git-common-dir"]) else { return false };
    let Ok(b) = git_str(wt, &["rev-parse", "--path-format=absolute", "--git-common-dir"]) else { return false };
    let ca = PathBuf::from(&a).canonicalize().unwrap_or_else(|_| PathBuf::from(a));
    let cb = PathBuf::from(&b).canonicalize().unwrap_or_else(|_| PathBuf::from(b));
    ca == cb
}

/// 纯同步核心：把指定 worktrees 的全部改动（含分支 commit 与未 commit、未跟踪新文件）原子合入主工作区。
/// 主仓 `HEAD` 不变、不产生 commit；已合入补丁通过 reverse check 幂等跳过。
pub(crate) fn merge_worktrees_to_main_sync(
    project_root: &Path,
    targets: &[WorktreeTarget],
    tmp_dir: &Path,
) -> WorkspaceMergeReport {
    let mut report = WorkspaceMergeReport::default();
    let root_canon = match project_root.canonicalize() {
        Ok(p) => p,
        Err(_) => {
            report.summary = "主项目目录不存在，跳过工作区合并".into();
            return report;
        }
    };
    let Ok(main_head) = git_str(&root_canon, &["rev-parse", "HEAD"]) else {
        report.summary = "主仓库尚无可用的 HEAD commit，未自动合并（避免丢失基线）".into();
        return report;
    };

    let mut seen_tasks: BTreeSet<&str> = BTreeSet::new();
    for t in targets {
        if !seen_tasks.insert(t.task_id.as_str()) {
            continue;
        }
        let Ok(wt) = t.worktree_path.canonicalize() else {
            report.conflicted.push(ConflictedWorktree { task_id: t.task_id.clone(), branch: t.branch.clone(), reason: "worktree 目录已不存在".into() });
            continue;
        };
        if wt == root_canon {
            // 非隔离 worktree（就在主目录执行）：改动本来就在主工作区，无需 apply
            report.skipped_already.push(t.task_id.clone());
            continue;
        }
        if !same_git_common_dir(&root_canon, &wt) {
            report.conflicted.push(ConflictedWorktree { task_id: t.task_id.clone(), branch: t.branch.clone(), reason: "目录不属于当前项目同一 git 仓库，已拒绝跨仓合并".into() });
            continue;
        }

        // intent-to-add：让未跟踪新文件进入 diff，不创建 commit/tree 提交
        let add_n = git_output(&wt, &["add", "-N", "--", "."]);
        if !matches!(add_n, Ok(ref o) if o.status.success()) {
            report.conflicted.push(ConflictedWorktree { task_id: t.task_id.clone(), branch: t.branch.clone(), reason: "读取 worktree 新文件失败".into() });
            continue;
        }
        let base = git_str(&wt, &["merge-base", "HEAD", &main_head]).unwrap_or_else(|_| main_head.clone());
        let patch = git_output(&wt, &["diff", "--binary", "--full-index", &base])
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout)
            .unwrap_or_default();

        if patch.iter().all(|b| b.is_ascii_whitespace()) {
            report.skipped_empty.push(t.task_id.clone());
            continue;
        }

        let Ok(patch_file) = write_private_tmp(tmp_dir, &format!("patch-{}", t.task_id), &patch) else {
            report.conflicted.push(ConflictedWorktree { task_id: t.task_id.clone(), branch: t.branch.clone(), reason: "写临时补丁失败".into() });
            continue;
        };
        let pf_str = patch_file.to_string_lossy().to_string();

        // 已在工作区中（reverse 预检通过）→ 幂等跳过
        let already = matches!(
            git_output(&root_canon, &["apply", "--check", "--reverse", "--whitespace=nowarn", &pf_str]),
            Ok(ref o) if o.status.success()
        );
        if already {
            let _ = fs::remove_file(&patch_file);
            report.skipped_already.push(t.task_id.clone());
            continue;
        }

        let check = git_output(&root_canon, &["apply", "--check", "--whitespace=nowarn", &pf_str]);
        let applied_ok = match check {
            Ok(ref o) if o.status.success() => {
                // 不加 --reject / --index / --3way → git apply 全有或全无，不动暂存区与 HEAD
                matches!(git_output(&root_canon, &["apply", "--whitespace=nowarn", &pf_str]), Ok(ref a) if a.status.success())
            }
            _ => false,
        };
        let _ = fs::remove_file(&patch_file);

        if applied_ok {
            report.applied.push(t.task_id.clone());
        } else {
            report.conflicted.push(ConflictedWorktree {
                task_id: t.task_id.clone(),
                branch: t.branch.clone(),
                reason: "与主工作区已有改动或其他子任务修改重叠，已原子放弃该补丁、保留原 worktree".into(),
            });
        }
    }

    let mut summary = format!("已自动合入 {} 项子任务改动到主工作区（未 commit，主分支 HEAD 不变）", report.applied.len());
    if !report.skipped_already.is_empty() {
        summary.push_str(&format!("，{} 项此前已在工作区", report.skipped_already.len()));
    }
    if !report.skipped_empty.is_empty() {
        summary.push_str(&format!("，{} 项无文件改动", report.skipped_empty.len()));
    }
    if !report.conflicted.is_empty() {
        summary.push_str(&format!("；{} 项因重叠冲突暂未合入（原 worktree 保留未丢代码）", report.conflicted.len()));
    }
    summary.push_str("。说「提交」我再自动提交");
    report.summary = summary;
    report
}

/// 清理与 `new_head` 内容完全一致、无未跟踪非忽略文件的 worktree（内容一致才删，绝不丢代码）。
pub(crate) fn cleanup_identical_worktrees_sync(
    project_root: &Path,
    targets: &[WorktreeTarget],
    new_head: &str,
) -> Vec<String> {
    let mut removed = Vec::new();
    let Ok(root_canon) = project_root.canonicalize() else { return removed };
    let main_branch = git_str(&root_canon, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();

    for t in targets {
        if t.branch.trim().is_empty() || t.branch == main_branch || matches!(t.branch.as_str(), "main" | "master" | "HEAD") {
            continue;
        }
        let Ok(wt) = t.worktree_path.canonicalize() else { continue };
        if wt == root_canon || !same_git_common_dir(&root_canon, &wt) {
            continue;
        }
        // 工作树（含已跟踪与 intent-to-add 文件）与新 HEAD 完全一致 + 无未跟踪非忽略文件
        let clean_tracked = matches!(git_output(&wt, &["diff", "--quiet", new_head]), Ok(ref o) if o.status.success());
        let untracked = git_str(&wt, &["ls-files", "--others", "--exclude-standard"]).unwrap_or_else(|_| "nonempty".to_string());
        if !clean_tracked || !untracked.is_empty() {
            continue;
        }
        let wt_arg = wt.to_string_lossy().to_string();
        let rm_ok = matches!(git_output(&root_canon, &["worktree", "remove", "--force", &wt_arg]), Ok(ref o) if o.status.success());
        if !rm_ok {
            continue;
        }
        let branch_ok = matches!(git_output(&root_canon, &["branch", "-D", &t.branch]), Ok(ref o) if o.status.success());
        if branch_ok || !branch_still_exists(&root_canon, &t.branch) {
            removed.push(t.task_id.clone());
        }
    }
    removed
}

fn branch_still_exists(repo: &Path, branch: &str) -> bool {
    git_output(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).map(|o| o.status.success()).unwrap_or(false)
}

fn sanitize_commit_message(raw: &str) -> Option<String> {
    let first = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let cleaned = first.trim_matches(|c| matches!(c, '"' | '\'' | '`' | '“' | '”')).trim();
    if cleaned.is_empty() || cleaned.starts_with('-') || cleaned.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(truncate_chars(cleaned, 72).0)
}

fn load_project_and_targets(project_id: &str, task_ids: Option<Vec<String>>, all_for_commit: bool) -> Result<(PathBuf, String, Vec<WorktreeTarget>), String> {
    let proj = crate::storage::load_projects()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|p| p.id == project_id)
        .ok_or_else(|| "找不到目标项目".to_string())?;
    let tasks = crate::storage::load_project_tasks(project_id.to_string()).map_err(|e| e.to_string())?;
    let filter_ids: Option<BTreeSet<String>> = task_ids.map(|ids| ids.into_iter().collect());
    let mut targets: Vec<WorktreeTarget> = Vec::new();
    for t in tasks {
        let Some(wt_path) = t.worktree_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) else { continue };
        if t.worktree_discarded == Some(true) {
            continue;
        }
        let Some(ids) = filter_ids.as_ref() else {
            if !all_for_commit {
                continue;
            }
            targets.push(WorktreeTarget { task_id: t.id.clone(), worktree_path: PathBuf::from(wt_path), branch: t.worktree_branch.clone().unwrap_or_default() });
            continue;
        };
        if !ids.contains(&t.id) {
            continue;
        }
        targets.push(WorktreeTarget { task_id: t.id.clone(), worktree_path: PathBuf::from(wt_path), branch: t.worktree_branch.clone().unwrap_or_default() });
    }
    Ok((PathBuf::from(&proj.path), proj.path, targets))
}

#[tauri::command]
pub async fn worktree_merge_to_workspace(project_id: String, task_ids: Option<Vec<String>>) -> Result<WorkspaceMergeReport, String> {
    tokio::task::spawn_blocking(move || {
        let (root, _, targets) = load_project_and_targets(&project_id, task_ids, false)?;
        let tmp = prepare_tmp_dir()?;
        Ok(merge_worktrees_to_main_sync(&root, &targets, &tmp))
    })
    .await
    .map_err(|e| format!("合并任务异常：{e}"))?
}

#[tauri::command]
pub async fn worktree_commit_and_merge(
    project_id: String,
    task_ids: Option<Vec<String>>,
    message: Option<String>,
) -> Result<CommitMergeReport, String> {
    let (root, project_path_str, targets) = load_project_and_targets(&project_id, task_ids, true)?;

    // 1) 先把尚未合入的 worktree 补丁原子合入主工作区 + git add -A 准备暂存，取 diff --stat 供写 message
    let (merge_summary, has_staged, diff_stat, conflicted_count, already_merged) = tokio::task::spawn_blocking({
        let root = root.clone();
        let targets = targets.clone();
        move || -> Result<(String, bool, String, usize, bool), String> {
            let tmp = prepare_tmp_dir()?;
            let m = merge_worktrees_to_main_sync(&root, &targets, &tmp);
            let add = git_output(&root, &["add", "-A"])?;
            if !add.status.success() {
                return Err("git add -A 失败".to_string());
            }
            let has_staged = !matches!(git_output(&root, &["diff", "--cached", "--quiet"]), Ok(ref o) if o.status.success());
            let stat = git_str(&root, &["diff", "--cached", "--stat"]).unwrap_or_default();
            let already_merged = !m.applied.is_empty() || !m.skipped_already.is_empty();
            Ok((m.summary, has_staged, truncate_chars(&stat, 3000).0, m.conflicted.len(), already_merged))
        }
    })
    .await
    .map_err(|e| format!("准备提交异常：{e}"))??;

    if !has_staged {
        let summary = if already_merged {
            "工作区改动已就绪（当前内容已包含主分支，无新增差异可提交）".to_string()
        } else {
            "当前工作区没有需要提交的改动".to_string()
        };
        return Ok(CommitMergeReport {
            committed: false,
            commit_hash: None,
            message: String::new(),
            merged_summary: merge_summary.clone(),
            removed_task_ids: Vec::new(),
            summary: format!("{summary}。{merge_summary}"),
        });
    }

    // 2) commit message：用户显式给定 > fast 档模型总结 > 确定性中文回落
    let user_msg = message.as_deref().and_then(sanitize_commit_message);
    let commit_msg = if let Some(m) = user_msg {
        m
    } else {
        let f = crate::model_provider::load_models_internal();
        let model_arg = crate::model_provider::cli_arg_for_model_id(&f.policy.tiers.fast, &f.profiles);
        let opts = crate::agent_assist::HeadlessAssistOpts {
            agent: "claude".to_string(),
            project_path: project_path_str,
            prompt: format!(
                "根据以下已暂存改动统计写一句简洁中文 git commit message（可用 feat:/fix:/refactor:/chore: 前缀，单行不超过 60 字，不要引号、不要解释、不要多行，直接输出 message 正文）。\n\n改动统计：\n{diff_stat}"
            ),
            model: model_arg,
            timeout: std::time::Duration::from_secs(25),
            json_schema: None,
            output_json: false,
            max_budget_usd: Some(0.2),
        };
        let generated = crate::agent_assist::run_headless_assist(opts).await.ok().filter(|o| !o.is_error).and_then(|o| sanitize_commit_message(&o.text));
        generated.unwrap_or_else(|| "chore: 自动提交工作台合并改动".to_string())
    };

    // 3) 写临时 message 文件并 git commit -F（尊重仓库 hooks），随后清理内容已完全一致进入新 HEAD 的 worktree
    let msg_inside = commit_msg.clone();
    let (commit_hash, short_hash, removed_task_ids) = tokio::task::spawn_blocking(move || -> Result<(String, String, Vec<String>), String> {
        let tmp = prepare_tmp_dir()?;
        let add = git_output(&root, &["add", "-A"])?;
        if !add.status.success() {
            return Err("提交前 git add 失败".to_string());
        }
        let msg_file = write_private_tmp(&tmp, &format!("msg-{}", sha256_hex(msg_inside.as_bytes())), msg_inside.as_bytes())?;
        let mf_str = msg_file.to_string_lossy().to_string();
        let commit_out = git_output(&root, &["commit", "-F", &mf_str])?;
        let _ = fs::remove_file(&msg_file);
        if !commit_out.status.success() {
            let stderr = String::from_utf8_lossy(&commit_out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&commit_out.stdout).trim().to_string();
            return Err(truncate_chars(&format!("git commit 未成功（已保留暂存改动，未强推）：{stderr}{stdout}"), 300).0);
        }
        let full_hash = git_str(&root, &["rev-parse", "HEAD"])?;
        let short = git_str(&root, &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|_| full_hash[..7.min(full_hash.len())].to_string());
        let removed = cleanup_identical_worktrees_sync(&root, &targets, &full_hash);
        Ok((full_hash, short, removed))
    })
    .await
    .map_err(|e| format!("提交任务异常：{e}"))??;

    let mut summary = format!("已自动提交到主分支（{short_hash}）：「{commit_msg}」，工作区合并已完成");
    if !removed_task_ids.is_empty() {
        summary.push_str(&format!("，已安全清理 {} 个内容完全一致的 worktree", removed_task_ids.len()));
    }
    if conflicted_count > 0 {
        summary.push_str(&format!("；另有 {} 个重叠冲突 worktree 已保留在原目录未丢弃", conflicted_count));
    }
    Ok(CommitMergeReport {
        committed: true,
        commit_hash: Some(commit_hash),
        message: commit_msg,
        merged_summary: merge_summary,
        removed_task_ids,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;
    use std::process::Output as ProcOutput;

    fn test_git(cwd: &Path, args: &[&str]) -> ProcOutput {
        let mut c = Command::new("git");
        c.args(args).current_dir(cwd).stdin(Stdio::null());
        // 测试隔离全局 git 配置（防用户全局 hooksPath / GPG 签名干扰），生产路径不走这里
        c.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        c.output().unwrap()
    }

    fn ok_git(cwd: &Path, args: &[&str]) {
        let out = test_git(cwd, args);
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    }

    fn init_repo(root: &Path) {
        fs::create_dir_all(root).unwrap();
        ok_git(root, &["init"]);
        ok_git(root, &["checkout", "-B", "main"]);
        ok_git(root, &["config", "user.email", "test@example.com"]);
        ok_git(root, &["config", "user.name", "Test User"]);
        ok_git(root, &["config", "commit.gpgsign", "false"]);
        ok_git(root, &["config", "core.hooksPath", "/dev/null"]);
        fs::write(root.join("a.txt"), "line1\nline2\nline3\n").unwrap();
        ok_git(root, &["add", "."]);
        ok_git(root, &["commit", "-m", "init"]);
    }

    fn make_worktree(repo: &Path, branch: &str) -> PathBuf {
        let wt = repo.parent().unwrap().join(format!("wt-{branch}"));
        ok_git(repo, &["worktree", "add", "-b", branch, &wt.to_string_lossy(), "HEAD"]);
        ok_git(&wt, &["config", "user.email", "test@example.com"]);
        ok_git(&wt, &["config", "user.name", "Test User"]);
        wt
    }

    #[test]
    fn merge_to_workspace_keeps_main_head_unchanged_includes_new_files_and_is_idempotent() {
        let tmp = temp_dir("wt-merge-ok");
        let repo = tmp.path.join("repo");
        init_repo(&repo);
        let tmp_dir = tmp.path.join("priv-tmp");

        let wt1 = make_worktree(&repo, "feat-a");
        fs::write(wt1.join("b_new.txt"), "new file from worker 1\n").unwrap();
        fs::write(wt1.join("a.txt"), "line1\nline2 edited by w1\nline3\n").unwrap();
        // Worker 在分支内 commit 一部分，再留未 commit 一部分
        ok_git(&wt1, &["add", "b_new.txt", "a.txt"]);
        ok_git(&wt1, &["commit", "-m", "worker1 change"]);
        fs::write(wt1.join("c_uncommitted.txt"), "uncommitted in worktree\n").unwrap();

        let wt2 = make_worktree(&repo, "feat-b");
        fs::write(wt2.join("z_only.txt"), "only worker2 touches this\n").unwrap();

        let head_before = git_str(&repo, &["rev-parse", "HEAD"]).unwrap();
        let targets = vec![
            WorktreeTarget { task_id: "t1".into(), worktree_path: wt1.clone(), branch: "feat-a".into() },
            WorktreeTarget { task_id: "t2".into(), worktree_path: wt2.clone(), branch: "feat-b".into() },
        ];
        let r1 = merge_worktrees_to_main_sync(&repo, &targets, &tmp_dir);
        assert_eq!(r1.applied.len(), 2, "both disjoint worktrees applied: {r1:?}");
        assert!(r1.conflicted.is_empty());
        assert_eq!(git_str(&repo, &["rev-parse", "HEAD"]).unwrap(), head_before, "main HEAD must NOT move");
        assert_eq!(fs::read_to_string(repo.join("b_new.txt")).unwrap(), "new file from worker 1\n");
        assert_eq!(fs::read_to_string(repo.join("c_uncommitted.txt")).unwrap(), "uncommitted in worktree\n");
        assert_eq!(fs::read_to_string(repo.join("z_only.txt")).unwrap(), "only worker2 touches this\n");

        // 幂等：再跑一次不重复应用，全部归入 skipped_already
        let r2 = merge_worktrees_to_main_sync(&repo, &targets, &tmp_dir);
        assert_eq!(r2.applied.len(), 0);
        assert_eq!(r2.skipped_already.len(), 2);
        assert_eq!(git_str(&repo, &["rev-parse", "HEAD"]).unwrap(), head_before);
    }

    #[test]
    fn conflicting_patch_is_atomic_failure_and_preserves_other_merges() {
        let tmp = temp_dir("wt-merge-conflict");
        let repo = tmp.path.join("repo");
        init_repo(&repo);
        let tmp_dir = tmp.path.join("priv-tmp");

        let wt1 = make_worktree(&repo, "feat-clean");
        fs::write(wt1.join("clean_new.txt"), "clean addition\n").unwrap();

        let wt2 = make_worktree(&repo, "feat-conflict");
        fs::write(wt2.join("a.txt"), "line1\nCONFLICTING LINE\nline3\n").unwrap();

        // 主工作区同时有本地未提交改动改同一行 a.txt
        fs::write(repo.join("a.txt"), "line1\nLOCAL USER EDIT\nline3\n").unwrap();

        let head_before = git_str(&repo, &["rev-parse", "HEAD"]).unwrap();
        let targets = vec![
            WorktreeTarget { task_id: "t2".into(), worktree_path: wt2, branch: "feat-conflict".into() },
            WorktreeTarget { task_id: "t1".into(), worktree_path: wt1, branch: "feat-clean".into() },
        ];
        let r = merge_worktrees_to_main_sync(&repo, &targets, &tmp_dir);
        assert_eq!(r.applied, vec!["t1".to_string()]);
        assert_eq!(r.conflicted.len(), 1);
        assert_eq!(r.conflicted[0].task_id, "t2");
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "line1\nLOCAL USER EDIT\nline3\n", "conflicting patch must not partially overwrite user edit");
        assert_eq!(fs::read_to_string(repo.join("clean_new.txt")).unwrap(), "clean addition\n");
        assert_eq!(git_str(&repo, &["rev-parse", "HEAD"]).unwrap(), head_before);

        // 清理守卫：冲突 worktree 内容与新 HEAD 不同，绝不能被清理
        let removed = cleanup_identical_worktrees_sync(&repo, &targets, &head_before);
        assert!(removed.is_empty(), "worktree with content not in HEAD must never be removed");
    }

    #[test]
    fn commit_and_cleanup_only_removes_content_identical_worktrees() {
        let tmp = temp_dir("wt-commit-clean");
        let repo = tmp.path.join("repo");
        init_repo(&repo);
        let tmp_dir = tmp.path.join("priv-tmp");

        let wt = make_worktree(&repo, "feat-commit-me");
        fs::write(wt.join("feature.txt"), "complete feature\n").unwrap();
        ok_git(&wt, &["add", "feature.txt"]);
        ok_git(&wt, &["commit", "-m", "worker commit"]);

        let targets = vec![WorktreeTarget { task_id: "t1".into(), worktree_path: wt.clone(), branch: "feat-commit-me".into() }];
        let m = merge_worktrees_to_main_sync(&repo, &targets, &tmp_dir);
        assert_eq!(m.applied, vec!["t1".to_string()]);
        // 在 commit 之前清理 → 主 HEAD 未含此文件，绝不能删 worktree
        let before_commit_clean = cleanup_identical_worktrees_sync(&repo, &targets, &git_str(&repo, &["rev-parse", "HEAD"]).unwrap());
        assert!(before_commit_clean.is_empty() && wt.exists(), "never clean worktree before its content is committed");

        ok_git(&repo, &["add", "-A"]);
        ok_git(&repo, &["commit", "-m", "user asked commit"]);
        let new_head = git_str(&repo, &["rev-parse", "HEAD"]).unwrap();
        let removed = cleanup_identical_worktrees_sync(&repo, &targets, &new_head);
        assert_eq!(removed, vec!["t1".to_string()], "identical worktree cleaned after commit");
        assert!(!wt.exists(), "worktree dir removed");
        assert!(!branch_still_exists(&repo, "feat-commit-me"), "worktree branch deleted");
        assert_eq!(fs::read_to_string(repo.join("feature.txt")).unwrap(), "complete feature\n");
    }

    #[test]
    fn commit_message_sanitizer_rejects_multiline_and_danger() {
        assert_eq!(sanitize_commit_message("feat: 支持自动合并\n第二行解释").as_deref(), Some("feat: 支持自动合并"));
        assert_eq!(sanitize_commit_message("\"fix: 修复登录\"").as_deref(), Some("fix: 修复登录"));
        assert!(sanitize_commit_message("--amend").is_none());
        assert!(sanitize_commit_message("   ").is_none());
    }
}
