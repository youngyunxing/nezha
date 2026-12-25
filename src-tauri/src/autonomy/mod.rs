//! 自主能力与自我迭代后端模块（详见 `docs/autonomy-architecture.md`）。

pub(crate) mod categories;
pub(crate) mod claude_md_sync;
pub(crate) mod docs;
pub(crate) mod error_sig;
pub(crate) mod inject;
pub(crate) mod jobs;
pub(crate) mod rules;
pub(crate) mod store;
pub(crate) mod worklog;

/// 初始化后台作业 worker、worklog handler 与启动期索引对账（在 `lib.rs` setup 中调用；失败不阻塞 App 启动）。
pub(crate) fn init() {
    worklog::register_worklog_job_handler();
    docs::register_doc_job_handler();
    jobs::ensure_worker_started();
    rules::schedule_rebuild_all();
}
