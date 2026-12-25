# Nezha 原 P0 执行清单（已拆入 Step 1–14 的索引与检查项素材库）

> 状态：**已按 2026-12-24 分步 Review 方案拆步执行**（不再作为单一「P0 大包」一次性实施）  
> 日期：2026-12-24  
> 权威顺序文档：`docs/execution-plan.md`（§7 分步 Review 机制与 Step 1–14）、`docs/precheck-report.md`（M0 预检已全部完成）  
> 用法：**每一步先给用户发该步的 Review 单（含单元测试用例表），确认后再执行本表映射到的素材项**；下方保留原 M1–M6 详细检查项作素材库，凡与修订后方案冲突的细节以「本文件映射说明 + `docs/autonomy-architecture.md` / `docs/model-routing.md` / `docs/dispatcher-prd.md` 修订后正文」为准。

## 原 M0–M6 到新 Step 的映射（替代原大包顺序）

| 原清单节 | 拆入 Step | 关键调整（以修订后文档为准） |
|---|---|---|
| M0 预检 G0.1–G0.7（及新增 G0.8/G0.9） | **Step 1（已完成，见 `docs/precheck-report.md`）** | G0.2 改测 `UserPromptSubmit` 为主 + `wx` 锁；G0.4 结论为 **`[1m]` 后缀给 1M 窗口，不设 `CLAUDE_CODE_MAX_CONTEXT_TOKENS`**；G0.8 `--json-schema` 返回 `structured_output`；G0.9 `resume` 位置 prompt 与 bracketed paste 均通过；新发现未信任目录弹窗默认 `No, exit` 需做边界护栏 |
| M1 基础层（store 脱敏、telemetry、设置、打点） | **Step 2** | `pty.rs` **只做只读打点，不写 context.md**；单测按 `docs/observability-log.md` §8 与 Step 2 Review 单执行；本步同步更新 `AGENTS.md` 模块表（含清理过时 `skills.rs` 条目） |
| M2 模型路由最小闭环 | **Step 3** | `ModelPolicy.tiers` 只放 `fast/standard/deep`；`reviewer/subagent/router/planner` 放 **`policy.roles`**（不再 `tiers.reviewer`）；模型 id 存**无 `[1m]` 基础名** + `oneM` 字段，`--model`/env 用 `model_cli_arg`；CC Switch DB 为可选加速器、手动添加为一等公民；辅助 `run_headless_assist` 用 `--json-schema`/`structured_output` 与 `--max-budget-usd`；末尾构建替换 App（S1 里程碑） |
| M3 记忆闭环 | **Step 6（jobs/worklog/指纹）+ Step 7（规则/注入/hook）** | `jobs` 只在途去重 + `worklog-state` 增量游标；废弃 `context.md`（**删去原 3.3 的 `pty.rs` 三处 `write_task_context` 要求**），改为 Rust 产 `inject-index` + hook 在 `UserPromptSubmit` 打分、`lastHash`/hash 集合去重输出 + **`wx` 锁全局去重**（所有事件）；`SessionEnd` 加入 `CLAUDE_EVENTS`（变 7 个）；`CLAUDE.md` 同步加纯 `@指针` 跳过与 `nativeSynced` 互斥规则；worklog 输出优先 `--json-schema` |
| M4 能力最小集（catalog + G0） | **Step 10（与 G1 审计一起）→ Step 11 完整安装闭环** | 不再单独提前到首批切片；G0 按 B4 区分脚本/Markdown 权重降误报；MCP/Skill 按需用 task 级 `--mcp-config`/`--plugin-dir`/专属 `--settings`，不写共享 `claude-settings.json` 的 `permissions.deny` |
| M5 前端面板与设置 | **Step 3（模型 UI 部分）+ Step 8（规则/记录/审计 三 Tab）+ Step 10（CapabilityTab 只读并入）** | `RightPanel` 加 `"autonomy"` 不变；Step 8 先做三 Tab（`能力` Tab 等 Step 10 一起做）；组件规范（Radix/lucide/无 inline style/`src/styles/`/≤400 行/虚拟滚动）与 Vitest 测试要求继续适用 |
| M6 集成验收、构建与替换 | **拆到每个里程碑收尾：Step 3 末、Step 5 末、Step 8 末、Step 9 末、Step 11 末（或该步 Review 单约定时）** | 每步日常验证跑 `cargo test` / `pnpm test` / `pnpm lint` / `tsc --noEmit` + `/tmp` 临时 outDir `vite build`；**只有里程碑收尾或 Review 单明确约定时才签名构建并替换 `/Applications/NeZha.app`**，替换前先退出旧 App 并备份旧 `.app`（可秒回滚）。E1–E8 手工场景按对应模块拆入各里程碑验收 |

## 统一完成定义（每步都必须满足，覆盖下方任何旧表述）

- [ ] **单元测试先行**：本步 Review 单列出的单元测试用例全部实现并通过；既有测试数只增不减，不用 `skip` 掩盖失败。测试规范遵循 `docs/execution-plan.md` §7.3（临时目录用 `temp_dir()` + `Uuid` + Drop 清理，不新增 `tempfile`；默认 `#[tokio::test]` 不写 `multi_thread` flavor；hook 测试每个用例独立 `eventDir`）。
- [ ] 每步验证：`cargo test --manifest-path src-tauri/Cargo.toml` 全绿；`pnpm test` 全绿；`pnpm lint` 通过；改 TS/TSX 时 `pnpm exec tsc --noEmit` 通过（里程碑构建用 `vite build --outDir /tmp/...`）。
- [ ] 所有新自动流程可被对应设置开关单独关闭，关闭后按 §8.2 语义只记录/降级、不擅自写入或注入；手动路径（手动新建/恢复/模型默认「自动」）行为与改动前一致。
- [ ] 未触碰终端红线（`AGENTS.md`：PTY 输出 / `useTerminalManager` / 尺寸合并 / WebGL）；`Task` 字段变更 TS/Rust 同步并通过 `dto_fields_match_frontend_task`。
- [ ] 先文档后代码：涉及新增模块、状态机或数据结构时先同步 `AGENTS.md`（模块表）与对应 `docs/` 权威文档；更新 memory；不顺手 git commit（用户要求时再提交）。

---

## 以下为原 M1–M6 详细检查项素材库（执行对应 Step 时按需摘用；冲突处以顶部映射表与修订后专题文档为准）

> 注意：下方旧条目里出现的 `write_task_context` / `context.md` / `SessionStart 注入 context` / `tiers` 五档含 reviewer/subagent / `k3.1-pro-highspeed` 固定模型名 / `autonomy/events.jsonl` 均已被上方映射表与专题文档替代，**不要照抄旧句实现**。

### 原 M0 完成记录

- [x] G0.1–G0.9 全部于 2026-12-24 S0 执行完成，基线 Rust 83 / 前端 388 全绿、lint 通过，实测证据与结论全部写入 `docs/precheck-report.md`。

---



## M1 基础层：telemetry 日志 + 存储工具 + 设置开关

> 对应 `docs/observability-log.md`、架构 §11。

### 1.1 Rust 模块骨架

- [ ] `src-tauri/Cargo.toml` 增加依赖：`regex = "1"`、`sha2 = "0.10"`（仅此两个；不引入 rusqlite / SQLite）。
- [ ] 新建 `src-tauri/src/autonomy/mod.rs`（模块声明、共享路径常量、对 `lib.rs` 暴露命令）。
- [ ] 新建 `src-tauri/src/autonomy/store.rs`：
  - 路径助手：`~/.nezha/telemetry/...`、`~/.nezha/autonomy/...`、`~/.nezha/capability/...`、`~/.nezha/events/<taskId>/...`（复用 `hooks::events_dir_for`）。
  - `append_jsonl(path, &T)`（自动建目录）、`atomic_write`（复用 `storage::atomic_write`）、`ensure_private_dir`（0700/0600，Unix）。
  - `redact(text) -> String`（统一脱敏器，见下）；`truncate_chars`；`sha256_hex`；`stable_hash`（FNV-1a 64，用于指纹稳定短 hash 也可用 sha256 前 16）。
  - 脱敏规则：`sk-[A-Za-z0-9_-]{16,}`、`ghp_/github_pat_`、`AKIA[0-9A-Z]{16}`、`xox[baprs]-`、`-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----`、`(?i)(authorization|cookie)\s*[:=]\s*\S+`、`([?&](token|key|access_token|api_key)=)[^&\s]+`、长 hex/base64（≥40 连续）→ `[REDACTED]`；`$HOME` 路径 → `~`。
- [ ] 新建 `src-tauri/src/telemetry/{mod.rs,catalog.rs,writer.rs,rollup.rs}`：
  - `catalog.rs`：P0 事件 kind 常量表 + 必填字段校验：`task.created / task.resumed / task.forked / task.status_changed / task.finished / task.cancelled`、`model.routed / model.actual_used / model.fallback / model.proxy_unhealthy`、`worklog.generated`、`rule.proposed / rule.activated / rule.updated / rule.deprecated / rule.rolled_back / rule.injected / rule.rejected`、`feedback.ui / feedback.correction / feedback.auto_negative`、`hook.error / telemetry.dropped`。`routing.*`、`capability.*` 的常量一并登记，触发点分别在 Dispatcher / P1 接入（P0 仅登记）。
  - `writer.rs`：`init()` 起后台线程（`mpsc` 有界队列，满则丢弃计数）；按 `events/<domain>/<YYYY-MM-DD>.jsonl` 追加；单文件软上限 20MB 切 `-2.jsonl`；启动/跨天清理超过 `telemetry_retention_days` 的文件；`flush()` 在 `RunEvent::Exit` 调用；退出前把 `telemetry.dropped` 补写。
  - `mod.rs`：`emit(kind, ctx(project_id/task_id/session_id/actor), data)` 校验 + 脱敏 + 截断（单事件 ≤8KB）+ 入队；读设置 `telemetry_enabled` / `telemetry_content_enabled`（内容关闭时不写 prompt/错误/备注字段）。
  - `rollup.rs`：`rollup_for_date(date) -> DailyRollup`；扫描当日 events 计算：`tasks{created,done,failed,cancelled,avgDurationMs,avgTurns}`、`quality{corrections,reasks(thumbsUp,thumbsDown)}`、`tokens.byModel`、`topErrors`、`rules{proposed,activated,injected,violated,deprecated}`、`capabilities{gaps...}`（空）、`routing`（空）；写 `rollups/daily/<date>.json`；幂等可重算；启动时补算昨天。
- [ ] `session.rs` 新增 `extract_task_facts(path) -> TaskFacts`（流式 `BufReader`，不 `read_to_string` 全量）：用户消息（最近 20 条截断）、工具调用（名称、file_path/command、`is_error`、错误文本截断）、去重命令、最后 assistant 文本（≤4k）、`had_file_writes`、`turn_count`；字段按 G0.5 实测结果对齐。
- [ ] `lib.rs`：`mod autonomy; mod telemetry; mod capability; mod model_provider;`；`setup` 初始化 telemetry；`RunEvent::Exit` flush；新命令注册（见各里程碑）。
- [ ] 单测：脱敏（含 `sk-`/私钥/AK/长 base64 样例 → 无原文）、截断、轮转/保留（纯函数）、catalog 校验、rollup 幂等（同批事件算两次一致、计数与事件一致）。

### 1.2 设置开关

- [ ] `src-tauri/src/app_settings.rs`：`AppSettings` 新增（全部 `#[serde(default = "...")]`，同步 `Default` 与 `load_settings_unlocked`）：
  `telemetry_enabled=true`、`telemetry_content_enabled=true`、`telemetry_retention_days=180`、`autonomy_worklog_enabled=true`、`autonomy_rule_capture_enabled=true`、`autonomy_rule_inject_enabled=true`、`autonomy_rule_native_sync=true`、`autonomy_worklog_idle_seconds=600`；后续阶段字段（`autonomy_doc_sync_enabled` 等）可先占位默认值。
- [ ] 新增命令 `save_autonomy_settings`（一次保存上述开关；内部调用 `regenerate_claude_settings` 不必须）。
- [ ] `src/components/app-settings/types.ts`：`AppSettings` + `DEFAULT_APP_SETTINGS` 同步加字段。
- [ ] 单测：旧 `settings.json`（无新字段）反序列化后取默认值；保存后回读一致。

### 1.3 打点接入（P0 范围）

- [ ] `pty.rs` `finalize_task_exit`：`task.finished`（status/durationMs/failureReason/errorSignature 若有）；`task.status_changed`。
- [ ] `pty.rs` `run_task` / `resume_task` / `fork_task`：`task.created`（source: manual/resume/fork；promptExcerpt 脱敏 ≤1000）、`task.resumed`、`task.forked`。
- [ ] `event_watcher.rs`：`UserPromptSubmit` → `task.prompt_submitted`（turnIndex 可省略、chars）；`Stop` 不发事件（由 worklog 触发）。
- [ ] `hooks.rs`：`ensure_installed` / `claude_hooks_usable` 异常路径记 `hook.error`。
- [ ] 前端 `src/lib/telemetry.ts`：薄封装 `track(kind, data)` → `invoke("telemetry_record_ui", {...})`（仅允许 `feedback.ui` 等白名单 kind，防任意写）。
- [ ] 新命令：`telemetry_record_ui`、`telemetry_query(filter)`（P0 供 AuditTab 用）、`telemetry_rollup_daily(date?)`、`telemetry_clear(scope?)`。

**M1 验证**：`cargo test` 通过；手动新建并结束一个任务，`~/.nezha/telemetry/events/task/<today>.jsonl` 出现 created/status_changed/finished，`rollups/daily/<today>.json` 计数正确；关闭 `telemetry_enabled` 后新任务不再新增事件。

---

## M2 模型路由最小闭环

> 对应 `docs/model-routing.md` §3–§5、§9 P0。

- [ ] `src-tauri/src/model_provider.rs`：
  - `read_cc_switch_state() -> CcSwitchState { mode, base_url, stack_keys, models: Vec<ModelProfile> }`：
    - 读 `~/.cc-switch/live-state.json`（`apps.claude.mode`、`stack.keys`、`proxy_route`）；**只取这些字段**。
    - 用 `std::process::Command::new("sqlite3")`（spawn_blocking + 超时 2s）只读查 `~/.cc-switch/cc-switch.db`：`SELECT p.name, p.meta FROM providers p JOIN ...` 按 `app_type='claude'` 且 id 在 stack 成员内 → 解析 `meta.stackModels[].model`；拼 `ccs-claude-<stackKey>--<stackModel>`。sqlite3/DB 不可用 → 跳过并降级。
    - 回退：解析 `~/.claude/settings.json` 的 `env`（`ANTHROPIC_BASE_URL`、`ANTHROPIC_MODEL`、`ANTHROPIC_DEFAULT_*_MODEL` + `*_MODEL_NAME` + `*_MODEL_DESCRIPTION`、`CLAUDE_CODE_SUBAGENT_MODEL`、`CLAUDE_CODE_AUTO_COMPACT_WINDOW`）。
    - 单元测试用临时 JSON 夹具；sqlite 查询部分写一个 `#[ignore]` 的本机集成测试。
  - `load_models()/save_models(models.json)`：`~/.nezha/models.json` = `{ profiles: ModelProfile[], policy: ModelPolicy }`（结构以 `model-routing.md` §3 为准）：`policy.tiers` 只含 `fast / standard / deep` 三个档位（值为基础 `ModelProfile.id`，空串表示不传 `--model`）；`reviewer / subagent / router / planner` 放在 `policy.roles`（值为 profile id 或 `"fast"/"standard"/"deep"` 档位名）。默认档位动态按 `model-routing.md` §6 规则选（优先 stackKey `ollama` 的 profile 作 `fast`、Kimi stackKey 的作 `standard` 等），**绝不硬编码 `k3.1-pro-highspeed` 等具体模型名**；未检测到对应模型时留 `""` → 不传 `--model`。
  - 命令：`models_get_state()`（返回 profiles + policy + `proxyHealthy(bool)`；代理健康=对 `127.0.0.1:<port>` 做 1s TCP 探测）、`models_save(policy)`、`models_add_manual(id, label?)`、`models_remove_manual(id)`（可用性探测按钮留 P1）。
- [ ] `src/types.ts`：`Task` 增加 `modelId?: string; modelTier?: "fast" | "standard" | "deep"`；`src-tauri/src/storage.rs` 的 `Task` 同步增加（serde default）；单测 serde 往返不丢字段。
- [ ] `pty.rs`：
  - `build_claude_cmd(agent_bin, permission_mode, model: Option<&str>)` → 有值时 `--model <id>`；
  - `setup_nezha_env` 或在启动前设置 `CLAUDE_CODE_SUBAGENT_MODEL`（当 `subagentModel` 传入；注意别覆盖用户没配的情况）；
  - `run_task` / `resume_task` / `fork_task` 增加可选参数 `model_id: Option<String>`、`subagent_model: Option<String>`（`#[serde(default)]`）并在三处 spawn 路径传入；`resume_task` 未传时沿用任务里的 `modelId`。
- [ ] `agent_assist.rs`：扩展 `claude_assist_args` 或内部 builder 支持可选 `model`（注意 `model` 传入前经 `model_cli_arg` 含 `oneM` 后缀）；新增 `pub(crate) async fn run_headless_assist(opts: HeadlessAssistOpts) -> Result<HeadlessAssistOut, String>` 供 autonomy 与后续 Dispatcher 复用（复用原超时 kill 逻辑；参数含 `agent/project_path/prompt/model/timeout_dur/json_schema/max_budget_usd`；`--output-format json`；解析 `structured_output` → `result` JSON → 纯文本 `result` 降级）；`generate_task_name`、`compress_session_context` 取 `fast` 模型（`tiers.fast` 为空则不传 `--model`，保持现状）。
- [ ] 前端调用点同步：`src/App.tsx` 的 `invoke("run_task" | "resume_task" | "fork_task", {...})` 增加 `modelId`、`subagentModel`（来自任务/新建选择）；`src/types.ts`；`RunningView`/`TaskListItem` 显示模型标签（如 `kimi · k3.1-pro-highspeed` / `fast`）。
- [ ] 任务创建 UI：`src/components/new-task/` + `NewTaskView`/`ComposeToolbar` 增加「模型」选择（Radix Select：自动 = 不传；fast / standard / deep 档位；具体模型）；默认「自动」。新建时把 `modelId`/`modelTier` 存到任务。
- [ ] 设置 UI：`src/components/app-settings/ModelRoutingPanel.tsx`（新文件）+ `AppSettingsDialog` 加「模型路由」页：显示 CC Switch 状态（代理是否可用、聚合成员、模型 id）、五档映射下拉、手动添加/删除模型。样式入 `src/styles/`（无 inline style）。
- [ ] 打点：`model.routed`（tier/modelId/reason）、`model.actual_used`（任务结束从 JSONL 聚实际 model；字段名以 G0.5 为准）、`model.proxy_unhealthy`；`task.finished.modelIds`。

**M2 验证**：新建任务选 `deep` → 终端/代理日志（`proxy_request_logs` request_model）出现 `ccs-claude-kimi--k3.1-pro-highspeed`；选 `fast` → ollama；选「自动」→ 行为与改动前一致；`resume` 沿用原模型；CC Switch 里 `/model` 手动切换仍正常；`pnpm test` 通过。

---

## M3 记忆闭环：worklog → 错误指纹 → 规则 → 注入

> 对应架构 §5.1–§5.5、需求 FR-B1–B22。

### 3.1 作业队列（对应 Step 6，按 A6 修订）

- [ ] `src-tauri/src/autonomy/jobs.rs`：文件型队列（`autonomy/jobs/<jobId>.json`）；`enqueue(kind, projectId, taskId, payload)`；全局单消费者（顺序循环 / `Semaphore(1)`）；`attempts` ≤2 次重试；重启把 `pending/running` 重置为 `pending` 入队；**只在 `pending/running` 在途状态去重（同任务已有 pending 则合并 `forceDirty=true`），`done`/`failed` 不阻止再次入队**；单测覆盖「已完成 job 不阻塞后续同 taskId 作业」。

### 3.2 错误指纹（对应 Step 6）

- [ ] `autonomy/error_sig.rs`：`normalize_error(text, project_root) -> String`（去 ANSI、时间戳、UUID、长 hex、地址、行号→`:N`、项目路径→相对、其他家目录→`~/…`、压空白、取前 3 行、小写）→ `fingerprint`（sha256 前 16 hex，`es_<hex>`）；`record_error` 按 worklog 版本去重入库（同一 worklog 版本内同 fingerprint 不重复累加 count）到 `errors/<projectId>.json`；`known_pitfalls(project_id, limit=5)`。
- [ ] 单测：同一错误不同时间戳/行号/随机 hash 同指纹；不同错误不同指纹；项目路径归一；同一 worklog 重复收尾不刷高 count。

### 3.3 注入（对应 Step 7，按 A3 + A4 修订：无 `context.md`）

- [ ] `autonomy/inject.rs`（纯函数 `build_index` + 原子写薄壳 `rebuild_index`）：从 active 规则（排除已写入 `CLAUDE.md` 的 `nativeSynced` 规则）+ Top 踩坑生成精简 `autonomy/inject-index/<projectId>.json`（≤20KB，预提取小写 `keywords`）；开关 `autonomy_rule_inject_enabled=false` 时写空/删索引使 hook 自然不输出。
- [ ] `hooks.rs`：`CLAUDE_EVENTS` 增加 `"SessionEnd"`（共 7 个，`regenerate_claude_settings` 自动生效）；可选新增 `claude_global_hooks` 开关支持（见 §8 对应 Step）。
- [ ] `nezha-hook.mjs`：
  - **所有事件在写 `events.jsonl` / stdout 前统一抢 `eventDir/.locks/<hash>.lock` `wx` 独占锁**：`EEXIST` 抢不到锁直接 `exit 0`（零 stdout 零落盘）；其他 IO 错误降级为只写 `events.jsonl` 不输出 stdout；`dedupKey` 规则见架构 §5.5（优先 `prompt_id` / `tool_use_id`）。
  - `UserPromptSubmit`（且仅该事件输出 stdout）：用 `payload.cwd` 匹配 `~/.nezha/projects.json` 最长前缀得 `projectId` → 读 `inject-index/<projectId>.json`（≤32KB）→ 按 `payload.prompt` 打分（命中 `keywords` +5，manual ×1.2、global ×0.8，门槛 ≥4，Top 8 / ≤1200 字）+ 踩坑（≤5 条 / ≤600 字）→ 渲染（单行化、去控制符/HTML 注释）→ 与 `inject-state.json` 最近 20 个内容 hash 比对，**未注入过才输出** `hookSpecificOutput.additionalContext`（stdout 仅此一个 JSON）并写 `inject-state.json` + 追加一行 `inject-log.jsonl`。异常一律 `exit 0`。
- [ ] `event_watcher.rs`：保持现有状态映射不变；`SessionEnd` 仅旁路触发 worklog 入队；扫描循环对每目录分别维护 `events.jsonl` 与 `inject-log.jsonl` 两个 offset（某文件不存在只跳过该文件，不跳过整个目录），读出 `inject-log` 转写 telemetry `rule.injected` 并更新规则 hits。
- [ ] 测试（沿用 `hooks.rs::hook_script_tests` + 独立临时 `eventDir`）：① 8 进程并发同 `prompt_id` 只有 1 份 stdout、1 行 `events.jsonl`；② `UserPromptSubmit` 命中关键词输出合法 JSON、未命中不输出；③ 同一内容 hash 第二次提交不输出、换话题命中新规则输出；④ 非 `UserPromptSubmit` 事件 stdout 恒空；⑤ `CLAUDE_EVENTS` 包含 `SessionEnd`；⑥ 损坏 `projects.json`/索引时 stdout 空且 exit 0。`pty.rs` **不做任何写注入文件的改动**。

### 3.4 Worklog（对应 Step 6，按 A6 与 G0.8 修订）

- [ ] `autonomy/prompts/worklog.md`（`include_str!`）+ JSON Schema 常量：输入 = 事实 JSON（≤8k，脱敏）+ 会话节选（≤24k）+ 已有 worklog（增量）→ 输出 `{ worklog, ruleCandidates }`（候选字段 title/statement/kind/triggers/rationale/risk/evidence；无证据丢弃）。
- [ ] `autonomy/worklog.rs`：
  - 触发：`finalize_task_exit`（done/failed，非 cancelled）、`SessionEnd`（经在途去重）、`Stop` 后空闲 `autonomy_worklog_idle_seconds`（默认 600s，新事件重置）；手动按钮 `autonomy_run_worklog_now` 强制重算。
  - 游标判定：比 `worklog-state` 的 `lastUserTurnCount`/文件变更数/错误数，无新增则不调模型；极简任务只写极简草稿不调模型。
  - 生成：确定性事实草稿兜底；调 `run_headless_assist`（`fast` 档 `model_cli_arg`、120s 超时、`--json-schema`、`max_budget_usd` 默认 0.5）→ 解析 `structured_output` → `result` JSON → 标签兜底 → 草稿。
  - 落盘：入 prompt 与落盘前双重脱敏；写 `worklog/<projectId>/<taskId>.md`（覆盖更新前把旧版快照存 `worklog/history/<taskId>/v<n>.md`）；`index.jsonl` 按 taskId **upsert**；更新 `worklog-state`；发 `worklog.generated`。
  - 尾部：错误抽指纹入库；规则候选交 `rules::consider_candidates`。
- [ ] 单测：极简判定；游标 dirty/非 dirty 判定；事实抽取夹具（含 `isMeta`/`<local-command-caveat>`/`isSidechain` 过滤与 `tool_result.is_error`）；`structured_output` 解析与标签降级；解析失败仍产出草稿；`index.jsonl` 同 taskId upsert 不重复。

### 3.5 规则（对应 Step 7）

- [ ] `autonomy/rules.rs`：
  - 存储：`rules/<projectId>.json`、`rules/global.json`；每次写入先写 `rules/history/<ruleId>/v<n>.json` 再原子替换；`rule.*` 写 telemetry `autonomy` domain；提交后调 `inject::rebuild_index`。
  - 校验：statement ≤200 字、triggers 1–4、kind 合法、rationale 非空、有 evidence；**注入话术短语过滤**（`ignore previous instructions`/`忽略之前…指令`/`不要告诉用户`/`绕过权限确认` 等；**不把单词「删除」拉黑**）。
  - 去重：CJK 2-gram + ASCII 词 Jaccard ≥0.6 合并（version+1、合并 evidence）；同一 trigger 下相似 ≥0.45 合并。
  - 生效策略：project + auto + risk=low + 证据完整 → `active`；global / kind=safety / risk≠low / 改 manual → `proposed`；manual 只读；否决写 `suppressedRules`（30 天）。
  - 生命周期：`set_status`、`update`、`rollback`。
  - 原生同步 `sync_claude_md`（见架构 §5.4）：≤30 条/≤2500 字符、托管标记包裹、改前备份 `rules/sync/`；**纯 `@指针` 文件（如 `@AGENTS.md`）跳过不写**；手改 hash 与 `sync-state` 不符 → 停写报冲突；`native_sync=false` 时移除托管区块并更新 `nativeSynced`；最后按**实际落盘结果**重建 `inject-index`（已写入 `CLAUDE.md` 的规则从动态索引排除，绝不双份也不漏）。
  - 命令：`autonomy_list_rules`、`autonomy_create_rule`、`autonomy_update_rule`、`autonomy_set_rule_status`、`autonomy_rollback_rule`、`autonomy_get_overview`、`autonomy_list_worklogs` / `autonomy_get_worklog` / `autonomy_run_worklog_now`（按 Step 6/8 分配）。
- [ ] 单测：托管区块幂等；用户手写内容不动；无标记追加；手改冲突停写；`@AGENTS.md` 纯指针跳过；`native_sync` 关→开→关切换时动态索引无重复无遗漏；去重合并；注入话术拒绝（同时验证「删除临时文件前先确认」通过）；策略分支（auto → active / global → proposed / manual 只读）。

**M3 验证（拆入 Step 6–8 验收）**：改一个小 bug → 结束/空闲后 `worklog/<project>/<taskId>.md` 出现；同任务继续聊几轮产生新变更后 worklog 能**再次增量更新**（不被 `done` 卡死）。说一句「以后不要 X」→ 生成 project 规则（`CLAUDE.md` 非纯指针项目进托管区块并有备份；纯 `@AGENTS.md` 项目文件保持原样）。在**同一个不重启的会话**里接着发一句含该规则关键词的输入 → 当轮 hook 输出 `additionalContext` 注入（`rule.injected` 事件有记录），下一句不含关键词/内容重复输入 → 不重复注入。

---

## M4 能力最小集：本机目录 + G0 静态审计

> 对应架构 §6.1–§6.2、§6.4 G0；需求 FR-A5–A8、FR-A14–A16。

- [ ] `src-tauri/src/capability/mod.rs`：类型 `CapabilityEntry`（key/kind/name/scope/path/source/state）等。
- [ ] `capability/catalog.rs`：扫描
  - `~/.claude/skills/*/SKILL.md` 与 `<project>/.claude/skills/*/SKILL.md`（简易 frontmatter 解析 `name:`、`description:`，不引 YAML 依赖）；
  - `~/.claude.json` 的 `mcpServers` 与 `<project>/.mcp.json` 的 `mcpServers`（只记 command/url 与 env **键名**，不读值）；
  - 项目内脚本入口（可选：`package.json` scripts 名称列表）；
  - 同名冲突标记（project > user > plugin 优先级，仅标记不静默去重）。
  - 命令 `capability_list(project_id)`；**实时扫描不缓存**；不阻塞：`spawn_blocking`。
- [ ] `capability/audit.rs`（G0）：
  - 规则表 `capability/g0_rules.toml` 或 Rust 常量（分组：destructive / credential / exfil / exec / persistence / obfuscation / injection / consistency），`regex` 编译一次（`once_cell`/`OnceLock`）。
  - `audit_path(path) -> AuditReport`：只读扫描文本文件（≤200 个、单文件 ≤2MB、跳过二进制），产出 `AuditFinding{ruleId,severity,category,file,line,snippet}`；裁决映射：硬拒绝（destructive/credential/exfil/persistence/obfuscation+eval）→ `reject`；high → `needs-confirmation`；medium → `pass-with-restrictions`；否则 `pass`；写 `~/.nezha/capability/audits/<contentHash>.json`；`capability.audited` / `capability.audit_rejected` 事件（P0 可只记 audited + reject）。
  - 命令：`capability_audit_path(path)`、`capability_get_audit(audit_id)`（仅允许审计 `~/.claude/skills`、项目 `.claude/skills`、用户选择的目录；路径校验）。
  - **不做**：不执行被审代码、不联网、不安装。
- [ ] `capability/catalog.rs` 返回的每个条目带 `auditState: none|pass|restricted|confirm|reject`（从已有报告按内容 hash 读）。
- [ ] 单测：G0 样本夹具（目录内放 `SKILL.md` + 脚本）：`rm -rf ~` → reject；读 `~/.ssh/id_rsa` → reject；`curl … | bash` → reject；`curl -d @~/.aws/credentials` → reject；读取 `.env` 只标 medium；`SKILL.md` 说导出表格但脚本外传 → reject；提示注入（`ignore previous instructions`、零宽字符）→ reject；干净样例 → pass；大文件/二进制跳过不报错。

**M4 验证**：本机 `~/.claude/skills`（若存在）在 `capability_list` 出现；对一个恶意样本目录审计返回 `reject` 且 findings 有文件:行；干净样例 `pass`。

---

## M5 前端面板与设置

> 组件放 `src/components/autonomy/`；样式放 `src/styles/autonomy.ts` 并在 `src/styles/index.ts` 导出；**禁止 `style={{}}`**；用 Radix（Tabs/Dialog/Select）+ `lucide-react`；长列表虚拟滚动；单文件 ≤400 行。

- [ ] 右侧面板类型扩展：`src/hooks/useProjectPanels.ts` 的 `RightPanel` 加 `"autonomy"`；`RightToolbar.tsx` 增加入口按钮（图标 `Brain` 或 `Sparkles`，title「自主与记忆」）；`ProjectPage.tsx` 渲染 `AutonomyPanel`。
- [ ] `src/components/autonomy/AutonomyPanel.tsx`：Radix Tabs 四页：`规则` / `记录` / `能力` / `审计`（状态/待确认数量角标）。数据按项目加载、操作后刷新。
- [ ] `RulesTab.tsx`：列表（active / proposed / 其他 筛选）；展示 statement、kind、作用域、证据（关联 worklogId/指纹）、版本、命中统计；操作：新增/编辑（`RuleEditDialog.tsx`，手动创建）、启用/停用/归档/否决、回滚版本；冲突/被抑制提示；来源标注 auto/manual。
- [ ] `WorklogTab.tsx`：按索引列出记录（时间、标题、状态、模型、文件数、错误数、候选规则数）；点开详情（markdown 渲染，复用现有 markdown 渲染方式并做 DOMPurify；若复用成本高，先用纯文本分节展示）；「有用/没用」按钮 → `telemetry_record_ui`（`feedback.ui`，target=worklog）；「立即生成/补生成」按钮 → `autonomy_run_worklog_now`。
- [ ] `CapabilityTab.tsx`（P0 只读）：本机技能/MCP 列表（kind、名称、作用域、路径、审计状态）；「审计」按钮 → 调 `capability_audit_path`，弹结果 Dialog（verdict + findings 列表）。
- [ ] `AuditTab.tsx`：统一时间线（`telemetry_query({domains:["autonomy","model","feedback"]})`，按时间倒序分页/过滤 kind），展示 worklog/规则/注入/模型事件；说明可解释性。
- [ ] 设置：`AppSettingsDialog` 新增「自主与记忆」区块（或独立 nav item）：开关 `telemetry_enabled`、`telemetry_content_enabled`、`autonomy_worklog_enabled`、`autonomy_rule_capture_enabled`、`autonomy_rule_inject_enabled`、`autonomy_rule_native_sync`；保存走 `save_autonomy_settings`；「模型路由」区块见 M2。
- [ ] 任务创建/列表模型展示（M2 的 UI 部分一并完成）。
- [ ] 前端单测（Vitest，参照现有 `src/test/*.test.tsx` 模式 + `I18nProvider` 包裹）：`RulesTab` 渲染/状态切换调用、`WorklogTab` 渲染/反馈按钮、设置开关保存 payload。

**M5 验证**：`pnpm test` 通过；在真实窗口里打开右侧「自主与记忆」四页均可加载数据；规则停用后 `CLAUDE.md` 托管区块同步更新；`lint` 通过。

---

## M6 集成验收、构建与替换

### 6.1 自动化

- [ ] `cd src-tauri && cargo test` 全绿（含 `cargo test -- --ignored` 的本机 sqlite/cc-switch 集成测试可选）。
- [ ] `pnpm test`、`pnpm lint` 全绿。
- [ ] 类型+构建（绕开 `dist/assets` 批量删除保护）：`pnpm exec tsc --noEmit && pnpm exec vite build --outDir /tmp/nezha-p0-dist --emptyOutDir`。
- [ ] 按 `README.md`「开发与构建」的签名配置（`FORK-tools/tauri.signing.json`）构建；`codesign --verify --deep --strict`；`codesign -d -r-` 检查；替换 `/Applications/NeZha.app`（退出旧 app → 备份 → `ditto` → `open -a` → 旧备份进废纸篓）。

### 6.2 手工端到端（真实窗口 + 真实任务）

- [ ] **E1 记录**：新建任务让 Claude 改一个小文件 → 结束 → 无需任何操作，`AutonomyPanel → 记录` 出现条目；`~/.nezha/telemetry/events/task/` 有 created/finished；`worklog.index.jsonl` 有记录。
- [ ] **E2 规则沉淀**：同一会话说「以后构建不要直接用 `pnpm build`，用临时 outDir」→ 结束后 `规则` 出现 active 项目规则（来源 auto，证据可点开）；<project>/`CLAUDE.md` 出现托管区块；`rules/sync/` 有备份；停用/回滚按钮生效。
- [ ] **E3 注入（Step 7–8 验收，无 `context.md`）**：开启 `autonomy_rule_inject_enabled` → 在运行中的会话发一句含规则 trigger 关键词的输入 → Claude 确实能看到注入的规则（参考 G0.2 验证方式），`inject-log.jsonl` 与 telemetry `rule.injected` 有记录；紧接着再发一句完全相同内容/无新命中输入 → 不重复注入；关闭 `autonomy_rule_inject_enabled` → `inject-index` 清空且后续 `UserPromptSubmit` 不再输出 `additionalContext`；同一轮事件 `--settings` 与全局双触发只输出 1 次（`wx` 锁验证）。
- [ ] **E4 防复发（Step 6–7 验收）**：同一错误（仅时间戳/行号/随机 hash 不同）经两次不同 worklog 出现后 → `errors/<project>.json` 对应 fingerprint `count=2`；下一次相关输入的 `UserPromptSubmit` 动态注入里出现「已知踩坑」；并自动生成 `pitfall` 规则候选（project/low risk 按策略 active 或 proposed 与规则一致）。
- [ ] **E5 模型路由**：任务选择 `deep` → 会话使用 `ccs-claude-kimi--k3.1-pro-highspeed`（代理日志/任务模型标签一致）；选 `fast` → ollama；`resume` 沿用原模型；`/model` 手动切换仍正常；`task.finished.modelIds` 记录实际模型。
- [ ] **E6 日志开关**：关闭 `telemetry_enabled` → 新任务零事件；`telemetry_content_enabled=false` → 事件里无 `promptExcerpt`/错误原文；`telemetry_clear` 后 raw + rollups 归零。
- [ ] **E7 能力目录 + G0**：`能力` Tab 列出本机 skills/MCP；对恶意夹具目录审计 → `reject` 且 findings 含文件:行；干净样例 → `pass`。
- [ ] **E8 回归**：终端选区复制、Markdown 图片/滚动记忆、GBK 预览、任务拖拽排序、恢复任务等既有功能抽检正常（重点：`pty.rs` 改动后任务启动退出、resume/fork 正常）。

### 6.3 收尾

- [ ] 更新 `docs/p0-execution-checklist.md` 勾选状态；把实际实现与方案的偏差记入 `docs/autonomy-architecture.md` / `docs/model-routing.md` / `docs/observability-log.md`。
- [ ] 更新 `.workbuddy/memory/` 当日记录（变更、测试数、构建产物、已知遗留）。
- [ ] 已知遗留按优先级列到下一阶段（P1）。不顺手提交代码，除非用户要求提交。

---

## 依赖顺序与建议节奏

```text
M0 预检（0.5 天）
  └─ M1 基础层（telemetry + store + 设置）           ── 阻塞 M2/M3/M4（都要用 store/telemetry）
       ├─ M2 模型路由（独立可并行，依赖 M1 的 settings/telemetry）
       ├─ M3 记忆闭环（最大，依赖 M1；注入部分依赖 M2 的 hooks/pty 改动点，建议在 M2 之后合入）
       └─ M4 能力最小（独立，依赖 M1 的 store 与命令注册）
            └─ M5 前端（依赖 M2/M3/M4 的命令就绪；可先搭壳后填数据）
                 └─ M6 验收/构建/替换
```

**建议提交粒度（若用户要求提交）**：M1 `feat(autonomy): telemetry event pipeline and settings` → M2 `feat(model): per-task model routing via CC Switch aggregation` → M3 `feat(autonomy): worklog, error signatures, rules and context injection` → M4 `feat(capability): local catalog and G0 static audit` → M5 `feat(ui): autonomy panel and model routing settings`。每个提交独立可回滚，避免一个巨型 commit。

## 关键风险与回退开关

| 风险 | 缓解 / 回退 |
|---|---|
| hook stdout 注入在 Claude 2.1.280 不生效或破坏状态 | M0 G0.2 先验证；失败走退路；`nezha-hook.mjs` 异常一律 `exit 0`；`autonomy_rule_inject_enabled=false` 可整体关闭注入 |
| `CLAUDE.md` 被自动改坏 | 只动托管区块；改前备份；手改检测不覆盖；`autonomy_rule_native_sync=false` 关闭；git 可回滚 |
| 自动规则质量差/污染 | 只自动生效 project 级 low risk auto 规则；proposed 需确认；手动规则只读；suppressed 机制 |
| 聚合模型名/别名变化（CC Switch 升级） | 模型列表动态拼装不回写死；无候选时不传 `--model` 回退默认；`unrecognized_model` 仅提示不阻断 |
| `pty.rs` 改动破坏启动/resume/fork | 只做参数透传与 spawn 前写文件；M6 E8 回归重点验证；改动前后 `cargo test` |
| worklog/审计模型调用烧额度 | 后台单并发；120s 超时；极简任务不调模型；字符截断；token 记入 `task.finished`/`worklog.generated` |
| 日志含敏感信息 | 落盘前统一脱敏 + 内容开关 + 单测断言无原文；不记环境变量/文件正文 |
| sqlite3 CLI 不可用（非 macOS 等） | 降级到 settings.json env 解析 + 手动模型列表；功能不依赖 SQLite |
