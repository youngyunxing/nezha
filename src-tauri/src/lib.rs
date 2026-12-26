use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;

mod agent_assist;
mod analytics;
mod app_settings;
mod autonomy;
mod capability;
mod cc_bridge;
mod collab;
mod config;
mod dispatcher;
mod event_watcher;
mod fs;
mod fs_watcher;
mod feishu;
mod git;
mod hooks;
mod model_provider;
mod platform;
mod pty;
mod session;
mod session_archive;
mod session_idle;
mod storage;
mod telemetry;
mod unified_session;
mod remote_hub;
mod wechat;
mod worktree_sync;
pub mod flow_tool;

use session::ClaudeSessionInfo;

pub struct TaskManager {
    pub(crate) pty_masters: Mutex<HashMap<String, Box<dyn portable_pty::MasterPty + Send>>>,
    pub(crate) pty_writers: Mutex<HashMap<String, Box<dyn Write + Send>>>,
    pub(crate) pty_sizes: Mutex<HashMap<String, (u16, u16)>>,
    pub(crate) child_handles:
        Mutex<HashMap<String, Arc<std::sync::Mutex<Box<dyn portable_pty::Child + Send + Sync>>>>>,
    pub(crate) cancelled_tasks: Mutex<HashSet<String>>,
    pub(crate) claude_sessions: Mutex<HashMap<String, ClaudeSessionInfo>>,
    pub(crate) claimed_session_paths: Mutex<HashSet<String>>,
}

impl TaskManager {
    /// Atomically remove a task/shell from all PTY maps (masters, writers, children).
    /// Locks are acquired in a fixed order to prevent deadlocks.
    pub(crate) fn remove_pty_handles(&self, id: &str) {
        let mut masters = self.pty_masters.lock();
        let mut writers = self.pty_writers.lock();
        let mut children = self.child_handles.lock();
        let mut sizes = self.pty_sizes.lock();
        masters.remove(id);
        writers.remove(id);
        children.remove(id);
        sizes.remove(id);
        drop(masters);
        drop(writers);
        drop(children);
        drop(sizes);
        crate::pty::clear_pty_output_state(id);
        crate::pty::cancel_pending_pty_resize(id);
    }

    /// 退出前终止所有仍在运行的任务/Shell 子进程。
    /// forkpty 出来的子进程自成会话,父进程退出不会带走它们,不清理就会留下孤儿
    /// claude 继续占用 CPU / API 额度。由 RunEvent::Exit 调用。
    /// 先 clone 出 Arc 再逐个 kill,避免持有 `child_handles` 锁期间做阻塞调用。
    pub(crate) fn kill_all_children(&self) {
        let children: Vec<_> = self.child_handles.lock().values().cloned().collect();
        for arc in children {
            if let Ok(mut child) = arc.lock() {
                let _ = child.kill();
            }
        }
    }
}

/// macOS: 把主窗口收起到 Dock(hide 而非退出)。
///
/// 原生全屏窗口独占一个 Space,直接 hide 会留下空 Space(黑屏),必须先退出全屏。
/// 但退出全屏是带动画的异步过渡:动画结束前 `is_fullscreen()` 仍为 true,且刚结束
/// 的一小段时间内 `hide()` 仍会被系统忽略。故先轮询等退出完成,再间隔多次 hide,
/// 让稍晚的调用落在 Space 收起之后生效(对已隐藏窗口为无操作)。
/// 见 tauri-apps/tauri#12056、electron/electron#20263。
fn hide_window_to_dock(window: tauri::Window) {
    use std::time::Duration;
    if !window.is_fullscreen().unwrap_or(false) {
        let _ = window.hide();
        return;
    }
    let _ = window.set_fullscreen(false);
    std::thread::spawn(move || {
        // 轮询等退出全屏完成(~5s 兜底)。
        let mut exited = false;
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(50));
            if !window.is_fullscreen().unwrap_or(false) {
                exited = true;
                break;
            }
        }
        // 仍处于全屏(退出失败/超时)时绝不 hide,否则会重新留下黑屏的空 Space。
        if !exited {
            return;
        }
        // 退出后仍可能短暂忽略 hide,间隔多次覆盖 Space 收起的残余时间。
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(120));
            let _ = window.hide();
        }
    });
}

/// 前端 Cmd+W 走此命令收起窗口,复用与关闭按钮一致的全屏感知隐藏逻辑。
/// 仅 macOS 有实际行为(其他平台前端不会触发,见 App.tsx)。
#[tauri::command]
fn hide_main_window(window: tauri::Window) {
    hide_window_to_dock(window);
}

/// Dock 图标角标：前端算出「未读等待」总数（等你确认 + 有新回复，且你还没看过那个
/// 项目）后调它，0 清除。用 label 而不是 count 是为了能显示「99+」。
#[tauri::command]
fn set_dock_badge(window: tauri::Window, count: u32) -> Result<(), String> {
    let label = match count {
        0 => None,
        n if n > 99 => Some("99+".to_string()),
        n => Some(n.to_string()),
    };
    window.set_badge_label(label).map_err(|e| e.to_string())
}

/// 把主窗口重新显示并聚焦(唤回)。
/// 窗口可能同时处于 hidden + minimized,故先 unminimize 再 show + focus。
/// Windows: 托盘左键 / 托盘菜单「显示」/ 单实例第二实例唤回都走这里。
/// macOS: 点 Dock 图标(Reopen)唤回走这里。
fn show_main_window(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();

    builder
        .setup(|app| {
            // 遥测后台写线程需在 event_watcher 之前初始化，避免漏掉启动初期的状态事件。
            crate::telemetry::init();
            // 后台预热 login shell 环境，避免第一次启动任务时阻塞
            std::thread::spawn(|| {
                crate::app_settings::get_login_shell_path();
            });
            // 安装 hook 脚本与用户级配置注入(失败不阻塞启动,前端可查询状态)。
            // 结果写入缓存,供 run_task/resume_task 的 hook 信任检查零阻塞读取。
            // 之后再跑一次 regenerate:即使 hooks 不可用(如未装 node),只要用户开启
            // force_default_tui 也能保证 Nezha settings 文件按 AppSettings 状态落盘,
            // 避免 pty.rs 把 --settings 指向不存在的路径。
            std::thread::spawn(|| {
                crate::hooks::cache_status(crate::hooks::ensure_installed());
                let _ = crate::hooks::regenerate_claude_settings();
            });
            // 启动 hook 事件文件 watcher
            crate::event_watcher::start(app.handle().clone());
            // 文件树的 fs 事件监听(watch_dir/unwatch_dir 的托管状态与防抖线程)
            crate::fs_watcher::init(app);
            // 自主后台作业队列（worklog 等）单消费者启动；失败不阻塞主界面。
            crate::autonomy::init();
            crate::feishu::init(app.handle().clone());
            crate::session_idle::init_idle_reaper(app.handle().clone());
            crate::session_archive::start_session_archive_worker();
            crate::remote_hub::init_remote_hub(app.handle().clone());
            crate::wechat::init_wechat(app.handle().clone());
            // 纯同步文件操作：释放 flow-tool CLI、飞流 logo 固定副本与两个内置 Skills（失败绝不阻塞或 panic 启动）
            std::thread::spawn(|| {
                crate::flow_tool::install_runtime_assets();
            });
            Ok(())
        })
        .manage(TaskManager {
            pty_masters: Mutex::new(HashMap::new()),
            pty_writers: Mutex::new(HashMap::new()),
            pty_sizes: Mutex::new(HashMap::new()),
            child_handles: Mutex::new(HashMap::new()),
            cancelled_tasks: Mutex::new(HashSet::new()),
            claude_sessions: Mutex::new(HashMap::new()),
            claimed_session_paths: Mutex::new(HashSet::new()),
        })
        .on_window_event(|window, event| {
            // macOS: 点关闭按钮(红灯)时隐藏窗口而非退出,与 Cmd+W 行为一致;
            // 点 Dock 图标可唤回(见下方 Reopen 处理)。
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                hide_window_to_dock(window.clone());
                api.prevent_close();
            }
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            hide_main_window,
            set_dock_badge,
            pty::run_task,
            pty::resume_task,
            pty::fork_task,
            pty::cancel_task,
            pty::get_active_task_ids,
            pty::reset_task_process,
            pty::send_input,
            pty::resize_pty,
            fs::read_dir_entries,
            fs_watcher::watch_dir,
            fs_watcher::unwatch_dir,
            fs::open_in_system_file_manager,
            fs::read_file_content,
            fs::read_text_file,
            fs::read_image_preview,
            fs::read_image_as_data_url,
            fs::write_file_content,
            fs::write_text_file,
            fs::create_file,
            fs::create_directory,
            fs::delete_path,
            fs::list_project_files,
            fs::search_project_files,
            git::discover_git_roots,
            agent_assist::generate_task_name,
            agent_assist::compress_session_context,
            git::git_status,
            git::git_list_branches,
            git::git_create_branch,
            git::git_checkout_branch,
            git::git_log,
            git::git_commit_detail,
            git::git_show_diff,
            git::git_show_file_diff,
            git::git_file_diff,
            git::git_stage,
            git::git_unstage,
            git::git_stage_files,
            git::git_unstage_files,
            git::git_stage_all,
            git::git_unstage_all,
            git::git_discard_file,
            git::git_discard_files,
            git::git_push,
            git::git_pull,
            git::git_remote_counts,
            git::create_task_worktree,
            git::merge_task_worktree,
            git::remove_task_worktree,
            git::worktree_diff_stats,
            analytics::read_session_metrics,
            session::read_session_messages,
            session::read_session_replay,
            session_archive::session_archive_status,
            session_archive::session_archive_set_pin,
            session_archive::session_archive_get_info,
            session::search_session_texts,
            session::list_local_claude_sessions,
            session::session_file_size,
            session::session_modified_files,
            session::export_session_markdown,
            config::get_agent_config_file_path,
            config::read_agent_config_file,
            config::write_agent_config_file,
            storage::load_projects,
            storage::save_projects,
            storage::load_project_tasks,
            storage::save_project_tasks,
            storage::save_project_meta,
            storage::find_project_id_by_path,
            storage::save_task_screen,
            storage::load_task_screen,
            storage::delete_task_screen,
            app_settings::load_app_settings,
            app_settings::save_agent_paths,
            app_settings::save_send_shortcut,
            app_settings::save_shift_enter_newline,
            app_settings::save_claude_force_default_tui,
            app_settings::save_terminal_scrollback,
            app_settings::save_terminal_copy_on_select,
            app_settings::detect_agent_paths,
            app_settings::detect_agent_versions_for_settings,
            app_settings::get_system_fonts,
            app_settings::save_autonomy_settings,
            model_provider::models_get_state,
            model_provider::models_save,
            model_provider::models_add_manual,
            model_provider::models_remove_manual,
            model_provider::models_probe_model,
            model_provider::models_evaluate_difficulty,
            dispatcher::dispatcher_decide,
            dispatcher::dispatcher_recent,
            dispatcher::dispatcher_feedback,
            dispatcher::dispatcher_record_execution,
            telemetry::telemetry_record_ui,
            telemetry::telemetry_query,
            telemetry::telemetry_rollup_daily,
            telemetry::telemetry_clear,
            telemetry::insights::telemetry_get_insights,
            telemetry::insights::telemetry_run_review,
            telemetry::insights::telemetry_list_proposals,
            telemetry::insights::telemetry_set_proposal_status,
            telemetry::insights::telemetry_export,
            autonomy::jobs::autonomy_list_jobs,
            autonomy::docs::autonomy_list_doc_targets,
            autonomy::docs::autonomy_set_doc_target,
            autonomy::docs::autonomy_run_doc_update_now,
            autonomy::docs::autonomy_list_doc_backups,
            autonomy::docs::autonomy_restore_doc_backup,
            autonomy::docs::autonomy_drift_scan,
            autonomy::worklog::autonomy_list_worklogs,
            autonomy::worklog::autonomy_get_worklog,
            autonomy::worklog::autonomy_run_worklog_now,
            autonomy::error_sig::autonomy_list_errors,
            autonomy::rules::autonomy_get_overview,
            autonomy::rules::autonomy_list_rules,
            autonomy::rules::autonomy_create_rule,
            autonomy::rules::autonomy_update_rule,
            autonomy::rules::autonomy_set_rule_status,
            autonomy::rules::autonomy_rollback_rule,
            autonomy::rules::autonomy_list_rule_history,
            autonomy::rules::autonomy_resolve_claude_md_conflict,
            capability::catalog::capability_scan_local,
            capability::catalog::capability_audit_local_item,
            capability::audit::capability_audit_path,
            capability::audit::capability_list_audits,
            capability::discover::capability_discover,
            capability::discover::capability_discover_clear_cache,
            capability::install::capability_list_installed,
            capability::install::capability_prepare_install,
            capability::install::capability_confirm_install,
            capability::install::capability_discard_staging,
            capability::install::capability_health_check,
            capability::install::capability_pin_to_project,
            capability::install::capability_unpin_from_project,
            capability::install::capability_rollback,
            capability::install::capability_uninstall,
            capability::install::capability_check_upgrade,
            capability::bindings::capability_prepare_task_launch,
            capability::generate::capability_generate_skill,
            collab::collab_get_config,
            collab::collab_run_planner,
            collab::collab_steer_decide,
            collab::collab_classify_input,
            collab::collab_run_reviewer,
            collab::collab_get_session_usage,
            collab::collab_task_progress_signals,
            collab::collab_save_run,
            collab::collab_check_budget,
            collab::collab_list_runs,
            worktree_sync::worktree_merge_to_workspace,
            worktree_sync::worktree_commit_and_merge,
            cc_bridge::cc_bridge_get_status,
            cc_bridge::cc_bridge_start_feishu_bind,
            cc_bridge::cc_bridge_open_auth_page,
            remote_hub::remote_hub_get_status,
            remote_hub::remote_hub_set_default_project,
            remote_hub::remote_hub_collab_steer_reply,
            remote_hub::remote_hub_notify_peers,
            remote_hub::remote_hub_execution_result,
            wechat::wechat_save_config,
            wechat::wechat_import_from_cc_connect,
            unified_session::unified_session_list_records,
            unified_session::unified_session_record_activity,
            feishu::feishu_get_config,
            feishu::feishu_save_config,
            feishu::feishu_connect,
            feishu::feishu_disconnect,
            feishu::feishu_test_connection,
            feishu::feishu_report_execution,
            feishu::feishu_list_bindings,
            feishu::feishu_unbind,
            feishu::feishu_list_activity,
            hooks::get_hook_status,
            hooks::get_hook_readiness,
            hooks::install_hooks,
            hooks::uninstall_hooks,
        ])
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|app_handle, event| {
            use tauri::Manager;
            // 窗口被 Cmd+W 或红灯隐藏后,点 Dock 图标触发 Reopen:此时没有可见窗口,
            // 需手动显示并聚焦。
            if let tauri::RunEvent::Reopen { .. } = event {
                show_main_window(app_handle);
            }
            // 退出前终止仍在运行的 agent/shell 子进程。forkpty 出来的子进程自成会话,
            // 父进程退出不会带走它们——不清理就会留下孤儿 claude 继续占用
            // CPU 和 API 额度。
            if let tauri::RunEvent::Exit = event {
                crate::pty::mark_app_exiting();
                crate::wechat::stop_wechat_loop();
                crate::feishu::shutdown();
                app_handle.state::<TaskManager>().kill_all_children();
                crate::telemetry::flush_and_shutdown(std::time::Duration::from_secs(2));
            }
        });
}

#[cfg(test)]
mod brand_guardrail_tests {
    use std::path::{Path, PathBuf};

    #[test]
    fn brand_display_name_changed_but_identifiers_and_data_dir_untouched() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json valid json");
        assert_eq!(conf["productName"].as_str(), Some("飞流"), "productName should be 飞流");
        assert_eq!(conf["app"]["windows"][0]["title"].as_str(), Some("飞流"), "window title should be 飞流");
        assert_eq!(
            conf["identifier"].as_str(),
            Some("com.hanshutx.nezha"),
            "bundle identifier must never change (TCC/Keychain identity guardrail)"
        );

        // bundle.icon 保持 PNG 列表（避开 ~/Downloads 下 .icns 复制 EPERM 已知坑）
        let icons = conf["bundle"]["icon"].as_array().unwrap();
        assert!(icons.iter().all(|v| v.as_str().unwrap_or("").ends_with(".png")));

        // crate 名与 lib 名不改
        let cargo_toml = include_str!("../Cargo.toml");
        assert!(cargo_toml.contains("name = \"nezha\""));
        assert!(cargo_toml.contains("default-run = \"nezha\""), "package default-run must stay nezha so sidecar never becomes app main binary");
        assert!(cargo_toml.contains("[[bin]]\nname = \"nezha\"\npath = \"src/main.rs\""), "explicit main [[bin]] nezha required for tauri-cli");
        assert!(cargo_toml.contains("name = \"nezha_lib\""));

        // ~/.nezha 数据目录路径前缀硬编码未改
        let feishu_dir = crate::feishu::config::feishu_dir_in(Path::new("/tmp/brand-test-home"));
        assert_eq!(
            feishu_dir,
            PathBuf::from("/tmp/brand-test-home/.nezha/channels/feishu"),
            "data root must stay .nezha not renamed brand folder"
        );
    }

    #[test]
    fn direction_a_icon_assets_exist_and_are_used() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for f in ["icons/32x32.png", "icons/128x128.png", "icons/128x128@2x.png", "icons/icon.png", "icons/icon.icns"] {
            let p = manifest_dir.join(f);
            let len = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            assert!(len > 500, "icon asset {f} must exist and be non-trivial (got {len} bytes)");
        }
        let public_svg = include_str!("../../public/fenliu-logo.svg");
        assert!(
            public_svg.contains("<svg")
                && public_svg.contains("#FF6A00")
                && public_svg.contains("#FFFFFF")
                && !public_svg.contains("<linearGradient")
                && !public_svg.contains("#FF8E1A")
                && !public_svg.contains("#1B2A5B")
                && !public_svg.contains("#2D67F2"),
            "brand svg should be Concept A vivid-orange + all-white flow lines master artwork"
        );
        let internal_asset = include_str!("../../src/assets/fenliu-logo.svg");
        assert_eq!(public_svg.trim(), internal_asset.trim(), "public favicon and in-app logo use the same master svg");
    }
}
