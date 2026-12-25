# Nezha 自主智能体总体方案 Review 与统一执行规划

> 日期：2026-12-24
> 状态：**Step 1（S0 预检与文档对齐）已于 2026-12-24 完成**；Step 2–14 按 §7 分步 Review 机制推进（每步用户确认后才执行）  
> 定位：本文是跨专题的**统一阶段顺序总纲 + 修订决议记录**。各专题细节看对应文档；A1–A6 / B1–B5 及 S0 实测结论已回写到各专题权威文档（实测数据见 `docs/precheck-report.md`），后续步骤若再调整设计，随该步 Review 单先改对应权威文档再写代码。

涉及专题文档：

| 专题 | 权威文档 | 本文对齐后的位置 |
|---|---|---|
| 统一入口 / 路由 / 自动跳转 / 多模型协同 / 飞书 | `docs/dispatcher-prd.md` | 阶段 S2 / S4a / S5 / S6 |
| 模型路由与 CC Switch 聚合对接 | `docs/model-routing.md` | 阶段 S1 / S4a（**ModelProfile / ModelPolicy 唯一定义处**） |
| 日志、可观测与需求挖掘 | `docs/observability-log.md` | 阶段 S1 起贯穿（**所有事件日志唯一落点**） |
| 记忆 / 规则 / 活文档 / 能力自给技术方案 | `docs/autonomy-architecture.md` | 阶段 S3（记忆规则）/ S4b（能力闭环）/ S5（活文档） |
| 自主能力需求与验收指标 | `docs/capability-loop-requirements.md` | 验收口径来源（§9 各条映射到 S1–S5） |
| 原 P0 执行清单 | `docs/p0-execution-checklist.md` | 拆入 S0–S1（M0–M2）与 S3（M3）、S4b（M4）中执行，不再作为单一「P0 大包」一次性交付 |

---

## 1. 总体可行性结论

**结论：核心方向整体可行，底层关键依赖已实测打通；但有 6 个会造成实际故障的代码级/架构级冲突（A 类）必须先调整，另有 5 项体验与风险控制调整（B 类）建议一并采纳。不建议按原文档原样直接开写。**

### 1.1 已经实测验证、可以作为地基的事实（非纸面假设）

1. **CC Switch 聚合按模型名选模型可行**：本机 CC Switch v4.0.44 聚合（proxy/stack）模式下，本地代理 `127.0.0.1:15721` 按 `ccs-claude-<stackKey>--<stackModel>` 路由。已在 claude 2.1.280 实测：
   - `claude -p ... --model ccs-claude-kimi--k3.1-pro-highspeed` → 200，落到 Kimi（~4.2s）；
   - `claude -p ... --model ccs-claude-ollama--deepseek-v4.1-flash` → 200，落到 Ollama（~1.6s）。
   - 会话内 `/model` 手动切换与 Nezha 启动时传 `--model` 互不冲突。
2. **Claude Code 2.1.280 CLI 原生能力充足**（本次复核 `claude --help` 与 `claude mcp add --help` 确认存在）：
   - `--model` / `--fallback-model` / `--settings <file-or-json>`（支持直接传 JSON 字符串或文件路径）；
   - `--mcp-config <configs...>` 与 `--strict-mcp-config`、`--plugin-dir <path>`（可多次传）、`--append-system-prompt`；
   - `--output-format json` 配套 **`--json-schema <schema>`**（结构化输出校验）与 **`--max-budget-usd <amount>`**（headless 预算上限）；
   - `claude mcp add --scope local|user|project`。
3. **自动跳转成本低**：Nezha 是单窗口 SPA，导航原语集中在 `src/App.tsx`（`activeProject` / `projectViews` / `updateProjectView` / `mountProject` / `mountedProjectIds`），新建/resume/fork 已有自动跳转先例，抽 `navigateToTask` 即可（PRD §5.8 判断正确）。
4. **现有代码底座可直接复用**：`agent_assist.rs` 的 headless 调用（带超时 kill）与 `extract_session_summary_text`、hook 桥 `nezha-hook.mjs`（任何异常吞掉 `exit 0`）、`event_watcher.rs`、`storage::atomic_write`、`storage.rs` 自带的 `dto_fields_match_frontend_task` 字段一致性测试、G0 沙箱「独立目录 + 临时 HOME」无需容器方案。

---

## 2. A 类：必须先调整的 6 项硬冲突（不改会出故障）

### A1. Dispatcher 执行层不能放在后端直接调 `run_task` / `resume_task`

- **代码证据**：
  - `pty.rs:753` `run_task` 与 `pty.rs:1021` `resume_task` 都需要前端传入 `on_output: Channel<String>`，输出直投 `useTerminalManager`（前端 `tm.createOutputChannel(task.id)` 创建），还依赖 `tm.waitForMeasuredSize` / `getSpawnSize` / `reapplyTerminalSize`。后端自己起 `run_task` 拿不到前端的 `Channel` 与终端管理器 → **终端收不到输出（黑屏/失联）**。
  - 任务列表与持久化由前端 `App.tsx` 独占（`tasks` state + `persistTasks`），`storage.rs` `save_project_tasks(project_id, tasks)` 是**全量覆盖写** `~/.nezha/projects/<projectId>/tasks.json`。后端若直接改 `tasks.json` 新建任务，会被前端下一次用旧内存数组保存时**直接覆盖抹掉**，且左侧列表不刷新。
  - `resume_task` 第 4 个参数叫 `_prompt: String`（`pty.rs:1028`），**函数体内根本没有使用它**——调 `resume_task` 只会把会话恢复进交互式 TUI 停在输入框，不会自动发送新需求。
- **调整方案（后端决策、前端执行）**：
  - Rust 新增 `src-tauri/src/dispatcher/` 只做**决策**：显式指令解析、sticky、候选召回（读 tasks.json + JSONL 摘要，只读）、Router LLM（`run_headless_assist` + fast 档 + `--json-schema` + **默认 20s 超时**（S0 G0.8 实测带 schema 小请求端到端 5.7–11.9s，原拟 8s 会误超时））、置信门控、审计事件。产出 `RouteDecision` 返回前端。
  - 前端新增 `src/hooks/useDispatcher.ts` 负责**执行**：把 `App.tsx` 中现有的「新建提交（`handleSubmitTask` 核心）/ 恢复（`invokeResumeTask` 上层）/ 发送输入 / fork」抽成可复用函数，Dispatcher 与手动操作共用同一套 `tm` Channel、`setTasks`、`persistTasks` 与跳转逻辑。单线程 JS 侧按 `taskId` 维护 Promise 链式 FIFO，天然无并发竞态。
  - **唤醒后发送（S0 G0.9 已实测通过）**：给 `resume_task` 新增**独立可选参数 `initial_prompt: Option<String>`**（前端 `initialPrompt`，`#[serde(default)]`），仅非空时作为位置参数追加到 `claude --resume <sid>`（或 `--session-id`）末尾。注意**不能复用现有 `_prompt` 参数**——`App.tsx` 手动恢复目前传的是旧 `task.prompt`，若复用会导致手动点恢复重发旧首条需求；手动恢复传 `initialPrompt: undefined` 保持原行为。退路（未采用为主）：等会话就绪后 bracketed paste 发送。另新增 FR-11b：未信任目录 TUI 弹信任确认且默认 `No, exit`（S0 实测发现），**绝不代点信任**，未信任时不发 prompt、提示用户先确认。
  - 飞书/外部入口在桌面 App 运行期间同样 emit 决策给前端执行，保证 PTY 输出链路只有一条。

### A2. 任务状态名、队列排空条件与 `input_required` 边界不符合 `docs/状态机.md`

- **证据**：PRD §6.3 用了 `busy / waiting / dormant` 等不存在的状态名。真实状态（`docs/状态机.md`）为 `pending / idle / running / input_required / awaiting_review / interrupted / done / failed / cancelled`，外加 `processAlive` 布尔值。
  - **`awaiting_review` 只有「任务在前台且窗口有焦点被看过」才回落 `idle`**。若 FIFO 队列等到 `idle` 才发下一条，后台刚答完的任务会永远卡住不发。
  - `input_required`（权限确认 / AskUserQuestion 卡住）时往 PTY 写文字 + 回车，可能**误选权限菜单选项**，违背「Router 永远不能代批权限」。
  - `interrupted` 且 `processAlive=true`（上次强退但进程还活着）若直接 `resume_task` 会起**第二个进程写同一个 session**。
- **调整方案**：统一映射并写进 PRD §5.4 / §6.3：

| 路由判断 | 对应真实状态 | Dispatcher 行为 |
|---|---|---|
| 立即可发送（continue） | `idle`、`awaiting_review` | bracketed paste 文本 + `\r` 发送 |
| 忙碌需排队 | `running`、`pending` | 前端 FIFO 入队；状态变为 **`idle` 或 `awaiting_review`** 时自动排空发送 |
| 等你确认（禁止代发） | `input_required` | **不发送输入、不自动排队盲发**；跳转过去 + toast/入口提示「目标正在等你确认权限/回答问题」，或挂起等用户处理后再手动点发 |
| 休眠可唤醒（resume） | `interrupted` 且 `processAlive=false`、`done`、`failed`（有 `claudeSessionId`） | `resume_task`（沿用 A1 的 prompt 透传方案）；transcript 为空时现有 `--session-id` 兜底逻辑已覆盖 |
| 断连但进程仍活 | `interrupted` 且 `processAlive=true` | **不重复 spawn**；返回 `clarify`/提示用户先在界面「重连」，重连后变 `idle` 再发 |
| 已取消 | `cancelled` | 默认不自动唤醒，需用户显式确认后新建或恢复 |

> 附带勘误：`docs/状态机.md` 表格把 `PermissionRequest` 列为 hook 触发源，但 `hooks.rs:34-43` `CLAUDE_EVENTS` 只订阅 6 个事件（不含 `PermissionRequest`），实际靠 `Notification`（`permission_prompt`）进入 `input_required`。S0 同步修正该表格措辞。

### A3. Hook 双通道重复触发 → 上下文双份注入、事件双写

- **代码证据**：`hooks.rs:405` 把 hooks 写进 Nezha 自有 `claude-settings.json` 并以 `--settings` 传给任务；同时 `hooks.rs:414-425` 又往全局 `~/.claude/settings.json` 注入同一脚本（为了让手动敲的 `claude` 也上报）。源码注释明确承认：「任务的 hook 会触发两次」，现在靠 `event_watcher` 去重状态硬吃。
  - 一旦给 hook 加 `SessionStart` / `UserPromptSubmit` stdout `additionalContext`，**同一段规则会被注入两遍**；新增 `SessionEnd` 会触发两次；错误指纹按事件计数会翻倍；`PostToolUse` 每次工具调用起 2 个 node 进程。
  - 另外 CC Switch 切换供应商/同步通用配置时会重写 `~/.claude/settings.json`，可能把全局 hook 项冲掉（重启 Nezha 才恢复）。
- **调整方案**：
  - 保留现有 `--settings` + 全局注入机制不拆，**在 `nezha-hook.mjs` 内做「单赢家」原子锁去重**：在 `finish()` 解析 payload 后、落盘与任何 stdout 输出**之前**，向 `eventDir/.locks/<event>-<dedupKey>.lock` 执行 `writeFileSync(path, "", { flag: "wx" })`（独占创建，已存在则抛错）。抢不到锁的进程**直接 `exit 0`：不写 stdout、不写 `events.jsonl`**。抢锁与输出包在同一个 try/catch 里，异常一律 `exit 0`。
    - `dedupKey` 规则：`PostToolUse` 用 `session_id + tool_use_id`（缺则退回工具名+入参哈希+10s 时间桶）；`UserPromptSubmit` 用 `session_id + sha256(prompt).slice(0,16)`；其他事件用 `session_id + event + Math.floor(Date.now()/3000)`（3 秒桶）。
    - 锁放在 `eventDir/.locks/` 下，天然随 `event_watcher` 启动清空 `~/.nezha/events` 和 `cleanup_task_events` 一起回收，**永不残留跨天锁**。
  - 新增设置项 `claude_global_hooks`（默认 `true` 维持现状）。若用户希望彻底不与 CC Switch 共享 `settings.json`，可关掉它（代价：Shell 面板里手动敲的 `claude` 不再自动上报，仅 Nezha 创建的任务有 hook）。
  - S0 G0.2 实测必须断言：一次事件只输出一次 `additionalContext`、`events.jsonl` 只新增一行。

### A4. 规则「CLAUDE.md 全量托管区块 + SessionStart context.md」重复且对多轮对话失效

- **证据**：
  - 原 P0 M3 同时做 `sync_claude_md`（把全部 active 项目规则 ≤30 条写进 `<project>/CLAUDE.md`）和 `inject.rs`（把 active Top 8 规则写进 `context.md` 由 `SessionStart` 注入）→ **同一批规则在一个会话里出现两遍**。
  - `SessionStart` 只在进程启动 / resume 时触发一次。Nezha 任务大多是**常驻交互式会话**，第 2、3…N 轮用户换了话题，注入的还是第 1 轮的 `context.md`，规则过时且无法更新。
  - 本仓库自己的 `CLAUDE.md` 内容就是一行 `@AGENTS.md`（AGENTS.md 铁律：「CLAUDE.md 只有一行 `@AGENTS.md`，避免两套规范漂移」）。自动往 `CLAUDE.md` 追加托管区块会直接破坏这条约定；CC Switch「项目快照」也可能同步/覆盖 `CLAUDE.md`。
- **调整方案（规则唯一源 + 每轮按需、变更才注入）**：
  - 规则唯一事实源 = `~/.nezha/autonomy/rules/<projectId>.json`（及 `global.json`）。
  - Rust `rules.rs` 在规则每次增删改/启停时，原子重写一份精简预计算索引 `~/.nezha/autonomy/inject-index/<projectId>.json`（只含 active 规则的 `id/statement/triggers/weight/nativeSynced` 等纯文本字段，不含证据原文，≤20KB）。
  - **`nezha-hook.mjs` 在 `UserPromptSubmit` 事件里做动态注入**（payload 自带当前 `prompt`，S0 G0.2 实测确认字段名）：
    - 读该项目的 `inject-index` + 本任务已知踩坑摘要，按关键词/CJK 2-gram/trigger 命中做轻量打分（纯 JS 纯函数，Node 几毫秒完成，不调模型）；
    - **排除 `nativeSynced: true`**（已写进 `CLAUDE.md` 的规则）避免与常驻文件重复；
    - 渲染结果与 `eventDir/inject-state.json` 里记录的 `lastHash` 比较：**内容没变就不输出任何 stdout**（沿用原方案「防每轮重复」的初衷，0 额外 token）；只有话题切换命中新规则或踩坑列表变化时才输出 `additionalContext`。
    - 配合 A3 的 `wx` 锁，同一次提交只输出一次。
  - **收益**：`pty.rs` 的 `run_task` / `resume_task` / `fork_task` **不需要任何写 `context.md` 的改动**（M3 对 `pty.rs` 的 3 处注入点归零），`context.md` 机制整体废弃，只用事件目录 `.locks/` 和 `inject-state.json` 临时文件。
  - `CLAUDE.md` 托管区块保留（满足 Q2 已确认的 `native_sync=true`），但加两条硬护栏：
    1. 若 `CLAUDE.md` 是纯引用指针（内容匹配 `^@\S+\s*$`，如本仓库 `@AGENTS.md`）→ **不写入、不改标记规则**，该项目全部走 hook 动态注入并在 UI 标注原因；
    2. 托管区块 hash 与上次同步记录不一致（用户手改过）→ 停止覆盖、标冲突，备份保留。

### A5. 数据模型与日志/存储路径存在多套冲突定义

- **发现的冲突（均已核对原文）**：
  1. **`ModelProfile` / `ModelPolicy` 有两份不同结构**：`dispatcher-prd.md` §7.4 是 `{id, provider:"claude-code"|"custom", model, effort, ...}` 与 `{router, planner, reviewer, executorByDifficulty, maxDelegationDepth...}`；`model-routing.md` §3 是 `{id, label, provider, contextWindow?, ...}` 与 `{tiers:{fast,standard,deep,reviewer,subagent}, fallbacks, thresholds...}`。同名不同类型，写代码必撞车。
  2. **事件日志路径仍指旧文件**：`model-routing.md` §4.6 与 §7 写「`autonomy/events.jsonl` 记 `model.routed`」；`autonomy-architecture.md` §6.8 写「统一写 `~/.nezha/autonomy/events.jsonl`」。而 `observability-log.md` 与架构 §11 已明确废弃该文件、并入 `~/.nezha/telemetry/events/<domain>/<date>.jsonl`。
  3. **派发审计双份**：PRD FR-27 要求写 `dispatch.jsonl`，`observability-log.md` 已定义 `routing.*` 事件流（含 `routing.decided / executed / failed / feedback / navigated`）。
  4. PRD §12「待定问题」里「模型档位具体映射」早已在 `model-routing.md` 定完，仍挂待定。
- **调整方案**：
  - `ModelProfile` / `ModelPolicy` **只以 `docs/model-routing.md` §3 为唯一定义**，合并角色映射：`ModelPolicy` 在 `tiers` 基础上增加 `roles?: { router?: string; planner?: string; reviewer?: string; subagent?: string }`（值引用 tier 名或具体 `ModelProfile.id`）以及协同上限字段（`maxDelegationDepth` / `maxSubtasks` / `maxTaskCostUsd?`）。PRD §7.4 删除内联接口，只留指针。存 `~/.nezha/models.json`。
  - 所有模块事件一律写 telemetry `events/<domain>/<date>.jsonl`，清除文档中残留的 `autonomy/events.jsonl` 字样。
  - Dispatcher 不再写独立的完整 `dispatch.jsonl` 日志：完整决策/执行/反馈轨迹写 telemetry `routing.*`；另维护一个轻量环形文件 `~/.nezha/dispatch/recent.json`（最近 200 条派发摘要，原子写）供总台入口秒开「最近派发 / 不是这个」列表，避免每次扫全量历史 JSONL。
  - PRD §12 将已定项标记已决并附权威文档链接。

### A6. Worklog 作业去重会永久漏记后续轮次；自由文本标签解析脆弱

- **证据**：`p0-execution-checklist.md` §3.1 写「同 `taskId` 去重（已有 pending/running/**done** 则复用/跳过）」。交互式任务大部分工作发生在多轮对话里，第一次 600s 空闲生成 worklog（job 变 `done`）后，**后续所有轮次乃至最终收尾都会被 `done` 去重直接跳过**，worklog 永远停留在第一次草稿。
  - 另外 M3 用 `<WORKLOG>{json}</WORKLOG>` 自由文本标签解析规则候选，`fast` 档模型（ollama deepseek-flash）输出长 JSON 的格式稳定性未验证；而本机 claude 2.1.280 原生支持 `--json-schema` 与 `--max-budget-usd`。
- **调整方案**：
  - 作业去重**只针对在途状态（`pending` / `running`）**；`done` / `failed` 不阻止再次入队。为每个任务维护 `worklog-state/<taskId>.json`：`{ lastEventTs, lastTurnCount, lastFileChangeCount, dirty, version }`。只有距上次 worklog 产生了新轮次、新文件变更或新错误（`dirty=true`）才执行增量更新；产物仍是同一个 `worklog/<projectId>/<taskId>.md`（覆盖更新摘要并保留修订历史摘要或版本号 +1）+ 更新 `index.jsonl` 索引。
  - `agent_assist.rs` 抽取 `pub(crate) async fn run_headless_assist(opts: { prompt, model, timeout, json_schema: Option<Value>, max_budget_usd: Option<f64>, cwd })`：默认 `--output-format json`，有 schema 时加 `--json-schema`，优先解析返回 JSON 的 `structured_output` / `result` 字段；若 `--json-schema` 在 CC Switch 某模型上不兼容（S0 G0.8 实测），自动降级为纯文本标签解析 + 失败重试 1 次。headless 辅助统一传 `--max-budget-usd`（如 worklog $0.5、审计 $1.0 可配）兜底防失控。

---

## 3. B 类：建议采纳的 5 项优化（不改能跑，改了明显更稳更省）

### B1. 原「P0 四合一」拆成可独立安装的小步切片，统一入口与自动跳转提前

- 原 `p0-execution-checklist.md` 把 telemetry + 模型路由 + 记忆闭环 + 能力目录/G0 + 四 Tab UI 捆成一个大 P0，全部做完才构建替换 App，周期长、出 bug 难定位；而且**不含用户最近最强烈要求的「统一入口 → 自动路由 → 自动跳转」**。
- 调整：按本文 §4 的 **S0 → S1 → S2 → S3 → S4a/S4b → S5 → S6** 推进，**每个阶段（或 S4a/S4b 子阶段）独立跑全套测试、签名构建、替换 `/Applications/NeZha.app` 交付使用**。G0 静态审计从「提前到 P0 只读扫描」移回 S4b 与安装流程一起交付（只审不能装在独立阶段价值低）。

### B2. CC Switch 私有 DB 读取降级为「可选加速器」，主路径不依赖私有 schema

- `cc-switch.db` 表结构与 `meta.stackModels` 是 CC Switch 私有实现，升级可能变。调整优先级：
  1. 已保存的 `~/.nezha/models.json` + **手动添加/粘贴模型 id**（一等公民，任何模式可用）；
  2. `~/.claude/settings.json` env 解析兜底（判断代理地址、当前默认模型、1M 配置）；
  3. `live-state.json` + `sqlite3 -readonly`（或 URI `mode=ro`）导入聚合成员作为「自动发现候选」——读取严格白名单列（`id, name, meta`），**永不读取 `settings_config`、token、`contract.key`**，失败静默降级。
- 代理模式前置检查：`models_get_state` 返回 `proxyReachable` 与 `stackModeActive`；若 `--model` 启动导致任务「从未产生会话即失败」（状态机判据），前端提示并提供**一键「去掉指定模型重试」**（可设自动重试一次）。

### B3. 能力按需加载改用 task 级原生参数，不污染项目配置与共享 settings

- 原架构把 Skill 软链到项目 `.claude/skills`、MCP 写 `.mcp.json` + 往共享 `~/.nezha/hooks/claude-settings.json` 写 `permissions.deny`：
  - MCP 一旦写进项目 `.mcp.json` 就对该目录下**所有会话**生效，且 MCP 工具 schema 很占上下文，不符合「不需要就不要给它」；共享静态 `claude-settings.json` 也没法表达「只对某个任务 deny 某些 MCP 工具」（会互相串）。
- 调整（S4b 实施，S0/P1 先核对参数细节）：
  - **MCP 按需**：Nezha 把本任务选中的 MCP 生成独立文件 `~/.nezha/capability/tasks/<taskId>/mcp.json`，启动时传 **`--mcp-config <path>`**（原生支持追加 JSON 文件/字符串）。**默认不加 `--strict-mcp-config`**（因为 `--help` 明确它会屏蔽用户项目原有的 MCP 配置，除非用户开「纯净模式」）。工具子集限制写进**本任务专属的 `--settings <per-task-settings.json>`**（用 `--settings` JSON 字符串或 per-task 文件合并 hook 与 deny，绝不写共享文件）。项目 `.mcp.json` 只在用户显式「固定到项目」时写入。
  - **Skill 按需**：默认用 **`--plugin-dir <taskPluginDir>`** 指向任务级临时插件目录（目录内 `skills/<name>` 软链到 `capability/packages/...` 中本次选中的 1–3 个 Skill），实现真正 task 级隔离、退出即清理链接记录；`--plugin-dir` 下 Skill 的命名空间与自动触发在 S4b 预检验证，若不达预期则退回项目 `.claude/skills` 软链 + 任务结束摘除 `managed:true` 链接。UI 另保留「固定到项目 `.claude/skills`」手动选项。
- `contextWindow` 保守策略：自定义模型 headless 显示 `200000` 可能只是客户端不认识模型名按默认 200K 估算，而 CC Switch 代理端仍可能按 `oneM:true` 开启 1M。S0 G0.4 实测确认后再决定是否在任务 env 设置 `CLAUDE_CODE_MAX_CONTEXT_TOKENS`；**未验证前一律不改该 env**，避免设 960K 导致上游超窗报错。

### B4. G0 静态审计降误报；活文档不碰「规则权威文档」

- G0 正则会误伤文档中「**不要**执行 `rm -rf`」这类安全警示：
  - 区分文件类型：可执行脚本（`.sh/.py/.mjs/.js` 等）里的高置信危险命令权重高；Markdown 正文/code block 中的示例默认降一级并展示上下文行。凭据读取+外发组合、硬编码删根目录/家目录等硬特征保持 `reject` 不可绕过。
  - 报告文案标注「静态启发式扫描结果」，允许人工查看 findings 后确认（硬拒绝清单除外）。
- **活文档白名单与规则分离**：活文档 `docs.rs` 只允许修改用户/项目显式登记的说明类文档（如 `README.md`、指定 `docs/*.md` 指南），**默认禁止自动改 `AGENTS.md`、`CLAUDE.md`、`docs/状态机.md` 等规则/状态契约权威文档**，防止「自动改规则改变自身行为」的自举循环。规则只走 `rules/*.json` 与 hook/`CLAUDE.md` 托管区块。

### B5. 飞书远程边界写清楚：App 运行期间可用，完全退出后不承诺

- 在「前端编排执行」架构下，只要 Nezha 桌面 App 进程还在（窗口最小化/隐藏不影响 webview 运行与 IPC），飞书 WebSocket 长连接（无需公网 IP / 内网穿透）收到消息即可执行派发并回卡片；窗口不可见时遵守 FR-33 不跳屏、只置未读。
- **用户完全退出 Nezha App 后**也能收飞书并跑 PTY，需要独立后台 daemon 与脱离 `Channel` 的 PTY 输出汇，属于另一量级的改造 → 明确列为非目标（如未来需要再立 ADR）。

---

## 4. 统一分阶段执行规划（推荐顺序 A）

> 工作量数字为「专注开发日当量」（含单测与联调），仅作排期参考，不作硬工期承诺。
> 代码推进按 §7.2 的 **Step 1–14 分步 Review** 执行；**里程碑切片收尾时**（Step 3 末=S1、Step 5 末=S2、Step 8 末=S3、Step 9 末=S4a、Step 11 末=S4b，或某步 Review 单特别约定时）独立做全量验收、签名构建、替换 `/Applications/NeZha.app`，并保留上一版 `.app` 备份以便回滚。中间步骤只跑测试与临时 outDir 构建，不动已安装 App。不顺手 git commit（需要提交时单独说）。

### 阶段 S0 = Step 1：预检闸门 + 文档对齐（✅ 2026-12-24 已完成）

**产出与验收证据**：`docs/precheck-report.md`（完整命令、数据、清理记录）；7 份专题/规范文档已回写对齐，`docs/p0-execution-checklist.md` 已改为 Step 映射索引 + 修正后的素材库；全 `docs/` 仅 `model-routing.md` §3 一处定义 `ModelProfile`/`ModelPolicy`；`docs/状态机.md` 已勘误 `PermissionRequest` 未订阅表述。业务代码零改动，`git status` 仅 `.workbuddy/` 与未提交 `docs/*.md`；所有 `/tmp/nezha-precheck` 临时脚本与探针 JSONL 已清理。

关键实测结论（后续步骤直接照此实现，不再重测）：

- **G0.1**：基线 `cargo test` **83**、`pnpm test` **388**（56 文件）、`pnpm lint` 全绿。
- **G0.2**：`UserPromptSubmit`（主用）与 `SessionStart` 的 `additionalContext` 均实测进入模型上下文；`UserPromptSubmit` payload 带 `prompt` 与 **`prompt_id`**；`wx` 锁 8 并发只有 1 份 stdout 与 1 行落盘（68ms）。
- **G0.3**：进程 env `CLAUDE_CODE_SUBAGENT_MODEL` 聚合名覆盖实测生效（主 Kimi / 子 Ollama 双验证）。
- **G0.4**：1M 窗口靠 **`[1m]` 后缀**（`model_cli_arg` 在 `oneM=true` 时拼 `id + "[1m]"`），`modelUsage.contextWindow` 实测变为 `1000000`，代理自动剥 `[1m]` 路由；**不设 `CLAUDE_CODE_MAX_CONTEXT_TOKENS`**。`ModelProfile.id` 存基础名、`oneM` 单独存字段。
- **G0.5**：JSONL `message.model` = CLI 传入原串；`tool_use.input` 为对象；错误标志在 `tool_result` block 的 `is_error`；用户文本需过滤 `isMeta` 与 `<local-command-caveat>` / `<command-name>` 本地回显，assistant 过滤 `isSidechain`。
- **G0.6 / G0.7**：`sqlite3 -readonly` 9ms 可读（SQL 只取 `id,name,meta`，内存只取 `stackModels`/`apiFormat`）；`--model` 聚合名多次复验 200。**当晚 Kimi `stackModels` 从 `k3.1-pro-highspeed` 变为 `k3.2-flash`**，证实模型 id 必须动态发现、绝不写死。
- **G0.8**：两模型都支持 `--json-schema` 并在返回 JSON 中带 **`structured_output`** 字段，支持 `--max-budget-usd`；注意预算是客户端列表价估算（小请求已估 $0.089–0.146），护栏默认 worklog $0.5 / router $0.3 / audit $2.0；带 schema 调用端到端 5.7–11.9s → **Router 超时默认改为 20s**（原拟 8s 作废）。
- **G0.9**：`claude --resume <sid> "<prompt>"` 位置 prompt 交互实测 **5.9s** 成功执行新输入；bracketed paste 多行中文实测作为**单条用户消息**完整提交（`PASTE_OK`）。实现上给 `resume_task` 加**独立 `initial_prompt` 参数**（不复用旧 `_prompt`，避免手动恢复重发 `task.prompt`）。
- **新发现边界（FR-11b）**：未信任目录交互 TUI 弹信任确认且**默认选中 `No, exit`** → Dispatcher 只读查 `~/.claude.json` `hasTrustDialogAccepted`，**绝不代点信任**，未信任时不发 prompt 并提示用户确认。

`AGENTS.md` 模块表留到 Step 2 真正新增模块时按「先文档后代码」在该步 Review 单里一起更新（顺手清理表中已不存在的 `skills.rs` 过时条目）。

---

### 阶段 S1：模型最小路由 + Telemetry 日志底座（2–3 天）

对应原清单 M1 + M2（微调）。

- **Telemetry**：`Cargo.toml` 加 `regex`、`sha2`（仅此两个新依赖）；`autonomy/store.rs`（路径/原子写/0700·0600/脱敏器，供 telemetry 与后续 worklog 共用）；`telemetry/{mod,catalog,writer,redact,rollup}.rs`（mpsc 后台写线程、≤8KB 截断、日切+20MB 轮转、保留期默认 180 天、`RunEvent::Exit` flush、幂等日聚合、开关 `telemetry_enabled` / `telemetry_content_enabled`）；打点 `task.*`（created/resumed/forked/status_changed/finished/cancelled/prompt_submitted）、`model.*`、`hook.error`、`feedback.ui`；命令 `telemetry_record_ui / query / rollup_daily / clear`。
- **模型路由最小**：
  - `model_provider.rs`：手动添加 + settings env 兜底 + 可选 CC Switch DB 只读导入（白名单字段）；`~/.nezha/models.json` 存统一后的 `ModelProfile` / `ModelPolicy`；代理健康与聚合模式检查。
  - `Task` 增 `modelId?` / `modelTier?`（TS + Rust `storage.rs` 同步，`dto_fields_match_frontend_task` 测试自动把关）。
  - `pty.rs`：`build_claude_cmd` 支持可选 `--model`，`run_task/resume_task/fork_task` 增加 `Option<String>` 参数透传与可选 `CLAUDE_CODE_SUBAGENT_MODEL`（**只做参数追加，不碰输出/尺寸/退出判据逻辑**）。
  - `agent_assist.rs`：支持 `model` 参数与 `run_headless_assist`（含 G0.8 验证后的 schema/标签双路径）；`generate_task_name` 默认走 `fast` 档（未配置不传 `--model`）。
  - UI：任务创建模型选择（自动/档位/具体模型）、任务列表/头部模型标签、设置页「模型路由」面板（显示 CC Switch 状态、五档映射、手动增删、可用性探测按钮）。

**验收**：选 `deep` → 代理日志 request_model 为 Kimi 聚合名；选 `fast` → Ollama；选「自动」→ 与改动前行为 100% 一致；`resume` 沿用原模型；会话内 `/model` 仍可切；指定模型启动失败有一键去模型重试；telemetry 开关与内容脱敏开关生效；`cargo test` / `pnpm test` / `pnpm lint` / 临时 outDir `tsc+vite build` 全绿；签名构建替换 App 回归抽检通过。

---

### 阶段 S2：统一入口 MVP + 自动跳转（3–4 天）

对应 Dispatcher Phase 1 + PRD §5.8。

- **后端 `dispatcher/`（纯决策，不碰 PTY）**：
  - `SessionCard` 轻量索引（项目、分支、标题、首条意图、最近 3–5 条用户输入摘要、最近活跃时间、真实 `status` + `processAlive`、上下文估算），数据来自 `storage.rs` tasks + `session::extract_task_facts`（本阶段把 JSONL 事实抽取函数建好，S3 worklog 直接复用！），`spawn_blocking` 执行。
  - 决策顺序：显式 `@项目/#会话//new//fork//fast//deep/@model` 短路 → 5 分钟 sticky 短跟进 → 关键词/时间召回 Top 候选（≤20）→ `run_headless_assist`（fast 档、`model_cli_arg` 含 `oneM` 后缀、20s 超时、`--max-budget-usd` 默认 0.3、`--json-schema` 输出 `{action, taskId?, projectId?, confidence, reason, taskName?, difficulty?}`，解析 `structured_output`）→ 置信门控（按 A2 状态表与 PRD §6.2 阈值；解析失败/超时/目标不存在 → `clarify` 或需确认 `create_new`，绝不盲发）。
  - `routing.*` 事件写入 telemetry；`~/.nezha/dispatch/recent.json` 维护最近 200 条环形记录；命令 `dispatcher_decide(request)` / `dispatcher_record_execution(input)` / `dispatcher_recent()` / `dispatcher_feedback(requestId, correction)`。
- **前端执行与导航**：
  - 从 `App.tsx` 抽出复用任务编排函数（新建提交、恢复、发送输入、fork），`useDispatcher.ts` 按 `RouteDecision` 调它们执行；按 `taskId` Promise 链 FIFO；按 A2 规则处理 `idle/awaiting_review/running/pending/input_required/interrupted`。
  - 发送输入统一走 bracketed paste（`\x1b[200~...\x1b[201~` + 延时 `\r`）；若 G0.9 验证 `--resume <sid> "<prompt>"` 可用，`resume_inactive` 直接带 prompt 恢复。
  - 全局总台入口 UI（顶部或侧栏入口 + 可配全局快捷键，入口常驻不卸载、草稿保留）：输入框、最近派发结果、「不是这个 / 重新派发」纠错、低置信候选确认卡片（含新建）、排队状态提示。
  - 自动跳转 `navigateToTask` + `navEpoch` 防抢焦点 + 窗口不可见只置未读 + 5s「返回」撤销 toast + `dispatcher_auto_jump` 开关 + `routing.navigated` / `revert_jump` 打点。

**验收**（PRD §11 MVP 7 条 + 自动跳转 6 条）：
1. 活跃匹配直接转入不新建；`running` 排队、`awaiting_review` 也正确排空；`input_required` 不代发。
2. 休眠（`interrupted`/`done`）唤醒并自动带上新需求；`processAlive=true` 不重复 spawn。
3. 无匹配自动命名、加入正确项目、左侧立即可见可继续对话。
4. 两候选接近走 `clarify` 不跳屏；模型超时/异常不盲发。
5. 自动跳转成功；路由中用户手动切走不抢焦点（改 toast「前往」）；点「返回」回到原视图并记录纠错事件。
6. 派发记录可在入口与 telemetry 中查到；既有终端/Markdown/GBK 功能回归正常。

---

### 阶段 S3：自我记忆闭环（worklog → 指纹 → 规则 → 每轮按需注入）（3–4 天）

对应原清单 M3（按 A3/A4/A6 修订后）+ 原 M5 的规则/记录/审计 UI。

- **作业与存储**：`autonomy/jobs.rs`（在途去重，单消费者，≤2 次重试，重启恢复）、`worklog-state` 增量游标（A6）；`autonomy/error_sig.rs`（归一化去时间戳/路径/行号/hex → sha256 前 16 `es_<hex>`，错误事实优先取去重后的 JSONL `tool_result` 错误，避免 hook 双写干扰）。
- **Worklog**：触发点 `finalize_task_exit`（done/failed）、`SessionEnd`（加入 `CLAUDE_EVENTS` 并用 A3 锁去重）、`Stop` 后空闲 600s（新事件重置计时器）；极简任务不调模型；事实 JSON + 会话节选 + git `status/diff --stat`（只读）→ `run_headless_assist`（`fast` 档、`--json-schema` 或标签降级、`--max-budget-usd`）→ 原子写 `<taskId>.md` + 更新索引；`worklog.generated` 打点。
- **规则**：`rules.rs` 校验/注入话术过滤/CJK 2-gram Jaccard 去重/版本历史与回滚/30 天 suppressed；生效策略沿用已确认 Q6（project + auto + low risk → active，global/safety/manual 改 → proposed/确认）；`sync_claude_md` 带 A4 两条护栏（纯 `@引用` 跳过、hash 冲突停写）与改前备份。
- **注入**：规则变更时写 `inject-index/<projectId>.json`；`nezha-hook.mjs` 在 `UserPromptSubmit` 打分（排除 `nativeSynced`），与 `inject-state.json` 的 `lastHash` 比对**只在变化时输出 `additionalContext`**；A3 `wx` 锁保证单份输出；失败一律 `exit 0` 不影响 agent；打 `rule.injected`。
- **UI**：右侧面板 `RightPanel` 增 `"autonomy"`（`useProjectPanels.ts` / `RightToolbar.tsx` / `ProjectPage.tsx` / `src/components/autonomy/` / `styles/autonomy.ts`，无 inline style、Radix + lucide、单文件 ≤400 行、长列表虚拟滚动）：`规则` / `记录` / `审计` 三个 Tab（`能力` Tab 等 S4b 一起上）+ 设置页「自主与记忆」开关组（总 kill switch 与各子开关独立生效）。

**验收**（需求 §9 第 13–19、21–24 条中除活文档外）：完成一次真实改码任务自动出 worklog；说一句「以后不要 X」→ 生成项目规则且可见证据/版本；下一条相关输入当轮即注入规则（**不需要重开会话**），下一条无关输入不重复注入；错误指纹二次出现进「已知踩坑」；停用规则/关闭注入开关立即生效；手改 `CLAUDE.md` 托管区块不被覆盖；`CLAUDE.md` 为 `@AGENTS.md` 的项目文件保持不变。

---

### 阶段 S4：按难度自动选模型 + 能力自给闭环（拆 S4a / S4b 两次独立交付）

#### S4a：难度自动选模型（1–1.5 天）

对应 Dispatcher Phase 2 前半 + `model-routing.md` P1。

- 新建任务 / 显式 `/new` 时（以及用户开启「自动评估当前任务模型」时），Router 同一调用顺带输出 `difficulty(1–5) / risk / taskType`（显式 `/fast` `/deep` `/model` 优先级最高），按 `ModelPolicy.thresholds`（默认 ≤2 `fast`、3 `standard`、≥4 `deep`）映射档位，LLM 不直接填模型 id。
- `reviewer` 交叉配置先存好备用；`resume` 默认沿用原模型不硬切，换档走确认后 fork。
- `model.routed` 带 difficulty/reason；UI 展示「为何选这档」并允许一键改档重开/fork。
- **本阶段不上 Planner/Reviewer 多代理工作流**，把「模型选错」与「多代理编排出错」解耦。

**验收**：简单问答/改名走 `fast`、普通多文件功能走 `standard`、复杂重构走 `deep`（以模型标签 + 代理日志 + `model.routed` 三方一致为准）；显式覆盖永远优先；路由异常默认回 `standard` 不上 `deep`。

#### S4b：能力自给闭环 L1 自动 + 审计 + task 级按需加载（3–4 天）

对应 Part A 的 P1 核心（原清单 M4 并入此处）。

- `capability/catalog.rs`：本机 Skill / MCP（`~/.claude.json`、`.mcp.json` 只读 env 键名）/ 已装插件清单扫描；`CapabilityTab`（列表 + 审计报告查看）。
- `capability/audit.rs`：**G0**（按 B4 区分脚本/文本权重，硬拒绝清单不可绕过）+ **G1**（默认 Claude headless Reviewer 走 `--json-schema` 与 `reviewer` 档，可选 `aig-mcp-scan` 开关）+ **G2**（独立目录 + 临时 HOME/TMPDIR + 环境变量白名单 + 超时 + 权限白名单沙箱试跑，文档明示非内核隔离）+ **G3**（L2/MCP/扩权确认卡 UI）。
- `capability/discover.rs`：免费源优先 `claude marketplace` / GitHub 公开 API（未认证低限额 + 缓存）/ 官方 MCP Registry / npm registry；网页搜索（Bing/DuckDuckGo HTML）放最后且独立开关，解析失败不影响其他源。半成品/生成 Skill（L1 允许，生成后标 `experimental` 先 G0–G2 再激活）可放本切片尾部或下一小步；自动写 MCP 默认关闭（D5）。
- `capability/install.rs`：包存 `capability/packages/<kind>/<name>/<version>/`，不跑 `install/postinstall` 脚本；L1 自动 / L2 确认；升级前权限 diff，审计通过且不扩权才静默升级（D6），否则交用户；完整回滚与卸载。
- **按需生效（B3）**：每次派发或手动启动任务前，`bindings.rs` 按任务需求选 ≤3 个已激活能力 → 生成 task 专属 `mcp.json`（`--mcp-config` 传入，默认不加 `--strict-mcp-config`）与 `taskPluginDir`（`--plugin-dir` 传入）或项目软链（经 S4b 预检二选一为主），`pty.rs` 只追加可选参数；`permissions.deny` 走 task 专属 `--settings` 文件。

**验收**（需求 §9 Part A 1–12）：真实安装 1 个 Skill + 1 个 MCP（L2 确认）走完 发现→G0/G1→沙箱→确认→安装→健康检查；恶意样本（`rm -rf ~`、读 `~/.ssh`、外传 `.aws` 凭据、提示注入）被 G0 `reject`；**未选中的 MCP/Skill 不出现在该任务的可用列表里**，不同并行任务挂载的能力互不串扰；回滚后文件与链接恢复原状。

---

### 阶段 S5：活文档 + 有界多模型协同 + Insights 需求挖掘（4–5 天）

- **活文档（Part B 剩余）**：`autonomy/docs.rs` 仅改白名单说明类文档（B4 禁改规则权威文档），`oldString` 唯一精确匹配，改前备份，只改工作区不 commit；写入 worklog 摘要与 `doc.updated` 事件。
- **多模型协同（PRD Phase 2 后半 + Phase 3）**：
  - 难度 ≥4 或用户显式 `/deep --workflow` 才启用：Planner（只读 headless `plan` 权限，独立上下文产计划）→ Executor（真实 Nezha 任务执行）→ Reviewer（独立新会话、`reviewer` 档交叉模型、只收原文/验收标准/计划/diff/测试输出，只输出 findings 不改代码，Executor 据此修复 1 轮或达上限）。
  - 有界 `delegate`：深度 ≤1、子任务 ≤4、仅难度 5 允许并行 worktree；预算（时间/token/`maxTaskCostUsd`）耗尽即暂停问用户。子任务作为真实 Nezha 任务左侧分组可见（前端同一编排函数创建，复用 `worktreePath` 字段）。
- **Insights 与需求挖掘（Part C 收尾）**：`InsightsTab`（无模型读 `rollups/daily` 展示完成率/返工/Top 错误/规则命中与抑制/模型 A/B/能力漏斗/路由准确率）+ `telemetry_run_review`（只喂聚合摘要产 `insights/proposals/*.md` 候选，用户点采纳才转行动，绝不自动改代码）+ 导出脱敏 JSON。

**验收**：需求 §9 第 16–17、20、25 条；难度 4 任务走完 Planner→Executor→Reviewer 且 Reviewer 不拿 Executor 思维链；超预算硬停；活文档改错可一键还原；Insights 数字与 hand-count 事件一致。

---

### 阶段 S6：飞书与远程入口（2–3 天）

对应 Dispatcher Phase 4（B5 边界）。

- Feishu WebSocket 长连接 Adapter（无需公网回调地址）；App ID/Secret 存系统钥匙串或 `0600` 私有配置且不进任何日志。
- 单聊/话题绑定默认任务、用户/群白名单、`message_id` 幂等去重、入站 `[from: sender]` 归属标记。
- 复用 S2 `RouteDecision` → 前端执行通道（App 运行中即可）；回复卡片显示目标项目/任务、动作、模型档位、置信度与「不是这个/纠正」按钮；权限审批仍回 Nezha 界面或卡片（卡片只转发现有权限链路，不扩大权限）；窗口不可见时不跳屏只置未读。
- 明确提示：Nezha App 完全退出后飞书暂停响应（卡片/下次上线补提示），不承诺离线守护。

---

## 5. 阶段顺序备选（B 顺序：先记忆后入口）与取舍

| 对比项 | **顺序 A（推荐，本文 §4）**：S0→S1 模型/日志→S2 入口/跳转→S3 记忆→S4a 难度模型→S4b 能力→S5 协同/活文档/Insights→S6 飞书 | 顺序 B（原 P0 思路扩展）：S0→S1 模型/日志→S3 记忆规则→S2 入口/跳转→其余相同 |
|---|---|---|
| 最快日常用起来 | **第 1 个切片 S1 就能按任务选 Kimi/Ollama；第 2 个切片 S2 就能统一入口+自动跳转** | 要等多做一整个 S3（3–4 天）才能用上统一入口与自动跳转 |
| 组件复用 | S2 先建好会话索引与 `extract_task_facts`，S3 worklog 直接复用；S2 攒下的真实路由/纠错/模型数据给 S3 规则与 S5 Insights 提供语料 | S3 先用 `session.rs` 抽取，S2 建索引时再整合一次 |
| 风险 | 记忆闭环晚一个切片落地，但每个切片都小而可验 | 记忆逻辑（规则、注入）在尚未有统一入口前先在分散手动会话里跑，注入面反而更广 |
| 适合情形 | 你最想尽快用「一个入口说完自动跳过去 + 按难度/手动选模型」 | 你觉得「重复犯错」比「找会话/建会话麻烦」更痛、想先治记忆 |

---

## 6. 全局安全红线与回滚总表（每个阶段都必须满足）

1. **终端红线不动**：PTY 输出 `Channel` + RAF 批量、IME 抑制、`createFitStabilizer`/`proposeSafeFit`、WebGL 两阶段 atlas 一律不改；`pty.rs` 只允许追加可选参数（`--model`、`--mcp-config`、`--plugin-dir`、`--settings`、env、resume 初始 prompt 位置参数）和 telemetry 只读打点。
2. **不碰 CC Switch 领地**：不修改 `~/.claude/settings.json` 的 `env` 与 CC Switch 配置；不动 `~/.cc-switch/` 任何文件（只读白名单）；不把 token 写进任何代码、配置或日志。
3. **权限不代批**：Router / Planner / Reviewer 永远不能替用户点权限确认；`input_required` 状态不发送文本输入。
4. **全自动可回滚**：每个子系统独立开关 + 全局 kill switch；`CLAUDE.md`/活文档改前备份 + 冲突检测；规则有历史版本与回滚；能力有版本目录与卸载回滚；telemetry 可一键清空。
5. **失败 fail-open / fail-closed 分清**：hook 脚本自身异常一律 `exit 0`（fail-open，绝不卡死 agent）；路由 LLM 异常/超时/解析失败一律不自动派发（fail-closed，转候选确认）。

---

## 7. 分步 Review 执行机制与单元测试要求（2026-12-24 用户确认采用）

> 用户原话：「以及单元测试也要设计加上。内容太多了，我建议你分步骤吧。每一个步骤让我review，review完你就执行吧。」

### 7.1 分步 Review 节奏（2026-12-25 01:14 起切换为「一次性连续执行 + 统一验收」）

> **用户最新授权（2026-12-25 01:14）**：原话「后续全部执行吧。执行完之后我统一验收；有问题的你就在最后列出来。等你把所有的步骤执行完成之后，告诉我怎么验收。」
> 自该指令起，**Step 5 → Step 15 不再逐步停等 Review**，按本文既定 A1–A6 / B1–B5 基线与各专题文档连续执行；**每步内部单元测试与全量测试仍必须全绿、不改文档先行铁律、不自动 git commit、不强杀用户正在运行的 NeZha 进程**。各阶段里程碑的签名构建替换合并到 Step 15 完成后统一执行一次（中间步骤只做 `cargo test` / `pnpm test` / `lint` / `tsc` 与临时 outDir 构建验证）。需要用户外部凭证或账号才能实测的环节（如飞书 App ID/Secret）完成全部代码与离线协议单测，并在最终报告「问题与待配置清单」中如实列出。
> 以下为 2026-12-24 的逐步 Review 原始规则（已被上述指令覆盖，仅留档）：

1. ~~**一次只发一步**~~（暂停执行，见上方授权）：每一步开始前，先给一份控制在一屏左右的「本步 Review 单」，固定包含 5 块：

1. **一次只发一步**：每一步开始前，先给一份控制在一屏左右的「本步 Review 单」，固定包含 5 块：
   - 本步目标与边界（做什么、明确不做什么）；
   - 计划新增/修改的文件清单；
   - 关键设计要点（只写本步用到的 A/B 修订，不重复全量背景）；
   - **本步单元测试用例清单**（测试文件位置 + 每条用例名称与断言点）；
   - 验收命令与手工验收方式。
2. ~~**用户确认后才执行**~~（由上方 2026-12-25 一次性授权取代，Step 5–15 连续执行）。
4. **默认基线**：不再要求一次性拍板大包。默认按**顺序 A**推进，A1–A6 与 B1–B5 作为默认设计基线；用户在单步 Review 时有权修改或推翻涉及本步的具体设计，以单步确认结果为准。

### 7.2 可独立 Review 的步骤索引（主功能 Step 1–14 + 后置品牌 Step 15）

> **当前总状态（2026-12-25）**：Step 1–15 **全部已完成**；按用户 01:14 一次性授权统一在 Step 15 完成后做了一次签名构建并替换 `/Applications/NeZha.app`（未 git commit、未强杀运行中的旧实例）。统一验收步骤与问题清单见 `docs/统一验收与问题清单.md`。

| Step | 对应阶段 | 本步独立交付物 | 是否改业务代码 |
|---|---|---|---|
| **Step 1** | S0 | G0 预检实测报告 + 6 份专题文档对齐（消除全部冲突定义） | 否（只跑隔离预检、改 `docs/`） |
| **Step 2（✅ 已完成 2026-12-25）** | S1 前半 | 存储/脱敏工具 + telemetry 事件日志与 rollup 底座 + 开关与单测（Rust 122 绿 +39 新增、前端 390 绿 +2、tsc/lint/临时 outDir 构建全过） | 是（后端为主） |
| **Step 3（✅ 已完成 2026-12-25）** | S1 后半 | 模型路由最小闭环（model_provider、`--model`/`[1m]`、模型选择/设置 UI、命名走 fast）；Rust 142 绿+2 实机探针通过、前端 398 绿；已签名构建替换 `/Applications/NeZha.app`（备份在 `/tmp/nezha-prev-0pZm6k/NeZha.app`，为不中断旧实例 7+ 会话未强杀旧进程，手动退出重开生效） | 是 |
| **Step 4（✅ 已完成 2026-12-25）** | S2 后端 | Dispatcher 纯决策模块（`dispatcher/` 8 文件 + 4 命令；显式 `@/#` `/new` `/fork` `/fast` `/deep` `@model:` 短路 + sticky 5 分钟 + 两阶段粗筛/JSONL 事实召回 + LLM schema 路由与状态/信任/白名单门控 + `recent.json` 200 环形 + `routing.*` 打点 + TS/Rust 字段一致性测试；新建项目优先级=显式 `@项目` > LLM 选出项目 > `projectIdHint` 兜底；Rust 175 绿（+33）+1 真实 Router LLM 冒烟 4 例全过（22s，跨项目 `create_new` 在 `projectIdHint` 干扰下正确选目标项目），全目标 `-D warnings` 零警告，前端 399 绿 + lint/tsc 过；未碰 PTY/`tasks.json`，未替换 App） | 是（后端） |
| **Step 5（✅ 代码与测试已完成 2026-12-25，统一随 Step 15 构建替换）** | S2 前端 | 前端 Dispatcher 执行（FIFO/状态映射）+ 统一入口 UI + 自动跳转与撤销：`dispatchExec.ts`/`dispatchExecutor.ts`/`useDispatcher.ts` + `components/dispatcher/` 4 组件 + `styles/dispatcher.css`（`⌘K` capture 快捷键 + TaskPanel「统一入口」按钮 + 5s 返回撤销 + `dispatcher_auto_jump` 开关）；`RouteDecision` 补 `cleanPrompt` 防路由斜杠指令误入 Claude TUI；`pty.rs` `resume_task` 独立 `initial_prompt` 透传 + 防 `-` 旗标注入；`handleSubmitTask` 返回 `string\|null`、`invokeResumeTask` 可选 `initialPrompt`（复用 `pendingResumeStartsRef` 终端就绪后再拉起）；Rust 178 绿零警告、前端 429 绿（+30）、lint/tsc/临时 outDir 构建全过 | 是（前端为主） |
| **Step 6（✅ 代码与测试已完成 2026-12-25）** | S3 前半 | `autonomy/jobs.rs`（只对 `pending`/`running` 去重合并 `forceDirty`、`running` 期到达记 `rerunRequested` 完成补跑、退避重试 worklog≤2、重启恢复 `running→pending`、终态裁剪、单消费者线程 + handler 注册表 + `autonomy_list_jobs`）；`worklog.rs`（`worklog-state` 游标 dirty 判定、`is_minimal_task` 极简短路不调模型、git porcelain/diff 只读超时、`--json-schema` + `<WORKLOG>`/JSON 降级解析 + `errorIndex` 防幻觉、`errorFixes`/`ruleCandidates`、`<taskId>.md` + `history/v<n>.md` 备份 + `index.jsonl` 按 taskId upsert、退出 done/failed / Stop 空闲防抖（新事件取消）触发、4 个查询/手动命令）；`error_sig.rs`（去 ANSI/时间戳/UUID/hex/行号/路径 token 归一化 `es_<sha256:16>`、`counted_fingerprints` 防重试翻倍、`autonomy_list_errors` 返回 `records+pitfalls`）；`store.rs` 补 `sha256_hex`/`hash16_hex`/`write_text_atomic`；`AppSettings` 加 `autonomy_worklog_*` 三开关；Rust **199 绿**（+21）、零警告，前端 **429 绿** + lint/tsc 过；真实 LLM worklog 冒烟通过（12.69s 产出真实总结与 4 条规则候选） | 是（后端为主） |
| **Step 7（✅ 代码与测试已完成 2026-12-25）** | S3 后半 | `autonomy/rules.rs`（注入话术短语过滤不误杀正常「删除临时文件前确认」、CJK2-gram+ASCII Jaccard ≥0.6/同trigger≥0.45 合并 version+1、Q6 生效策略 project+auto+low→active 其余 proposed、30 天 suppressed、history 快照与回滚、manual 规则只读保护、8 个 Tauri 命令 + 启动/开关对账重建）+ `claude_md_sync.rs`（纯 `@指针` 跳过 0 字节改动、手改 hash 冲突停写 + `use_disk`/`use_rules` 冲突解决、改前备份保留权限、关闭 `native_sync` 移除区块回动态、`nativeSynced` 精确取磁盘区块真实 ruleId 与 `inject-index` 严格互斥）+ `inject.rs`（≤20KB 紧凑原子索引 + `global.json`）+ `nezha-hook.mjs`（全 7 事件含 `SessionEnd` 先过 `wx` 独占锁去重：EEXIST 静默退、其他 IO 错误降级只写事件不输出 stdout；`UserPromptSubmit` cwd 最长前缀匹配项目 + 打分渲染 + 最近 20 hash 去重 + `inject-log.jsonl` + `inject-state.json` ruleIds 并集 + `NEZHA_DATA_DIR` 测试隔离）+ `event_watcher.rs`（`events.jsonl` 与 `inject-log.jsonl` 各自独立 offset 按字节完整行消费、坏行跳 offset、`rule.injected` 转写与 `hits` 累加不改版本、`SessionEnd` 旁路入队 worklog 不改状态映射）+ `claude_global_hooks` 与 `autonomy_rule_*` 4 开关（patch 联动全局 inject/uninject 与索引重建）+ `worklog` 尾部规则候选与复现 ≥2 指纹候选自动入库；Rust **220 绿**（+21）零警告（含 8 并发 Node 实测 1 赢家、纯函数 import 单测），前端 **429 绿** + lint/tsc 过 | 是 |
| **Step 8（✅ 代码与测试已完成 2026-12-25，统一随 Step 15 构建替换）** | S3 UI | 右侧 `RightToolbar` 新增 Brain 图标「自主与记忆」（`RightPanel` 加 `"autonomy"`，打开自动扩宽到 ≥380px），`src/components/autonomy/`（`AutonomyPanel` + `RulesTab`（筛选/启用/拒绝/停用/编辑 Radix Dialog chip 选择器无 Select Portal/历史回滚/`CLAUDE.md` 冲突「以磁盘为准 / 以规则库为准」/错误指纹折叠区/待确认角标）+ `WorklogTab`（列表/消毒 Markdown 预览 `MarkdownPreviewContent` 与原文切换/为当前会话生成（延迟自动刷新列表）/重算/打开对应会话）+ `AuditTab`（domain 筛选 chips/只看当前项目/后台作业队列状态/事件点击展开详情））+ 设置页 `AutonomySettingsPanel`（nav `autonomy`：worklog/规则捕获/注入/原生同步/全局 hook/自动跳转/telemetry 开关 + 空闲秒数/预算/保留天数数字项，snake_case 读 camelCase patch 写 `save_autonomy_settings`）+ `styles/autonomy.css`（`au-*` 自包含无 inline）+ `utils/markdownSafe.ts`；前端 **442 绿**（+13）+ lint/tsc/临时打包过 | 是（前端） |
| **Step 9（✅ 代码与测试已完成 2026-12-25）** | S4a | 两档难度自动选模型：`model_provider.rs` 纯函数 `tier_for_difficulty`（默认 `fastUpToDifficulty=3` → `fast`，`deepAtDifficulty=4` → `deep`，中间 → `standard`（两档=fast）；`None`/越界恒回 `standard` 绝不上 `deep`；阈值倒挂防御不 panic）、`model_id_for_tier`（指定档→standard→fast 回落链 + 剥 `[1m]` + `is_safe_model_arg` 校验）、`heuristic_difficulty`（0ms 保守本地启发式，日常问答/脚本 1–2 分走 DeepSeek，重构/并发/迁移/事务多组信号叠加 ≥4 走 Kimi）、`resolve_difficulty_choice` 与命令 `models_evaluate_difficulty`；接入 `dispatcher_decide` 的 **`create_new` 且无显式 `model_id`/`model_tier`** 时自动填 `model_tier` + 具体 `modelId`（显式 `/fast` `/deep` `/standard` `@model:` 优先不动；`router_error` 回 `standard`；`/new`/无候选短路走 `heuristic_difficulty`；LLM Router 用其输出的 `difficulty`），追加 `reason` 可解释文案并打 `model.routed { reason: "difficulty_auto", modelId, modelTier, difficulty }`；`continue_active`/`resume_inactive` 不硬切原会话模型（沿用 `task.modelId`）；手动 `NewTaskDialog` 保持两档手选与默认自动不变；补 `reviewer` 交叉模型（`reviewCrossModel` 开关）单测与前端「高级/复杂档 / 基础/快速档」友好标签（不显示 raw tier 代码） | 是 |
| **Step 10（✅ 代码与测试已完成 2026-12-25）** | S4b 前半 | 新增 `src-tauri/src/capability/`（与 Tauri ACL `src-tauri/capabilities/` 无关）：`mod.rs` 共享类型（`CapabilityManifest`/`CapabilityPermissions`/`McpManifestSpec`（只存 env 变量名不存值）/`CapabilityEntry`/`AuditReport`（含 `hardReject`）等）与路径/注册表读取；`catalog.rs` 扫描本机 Skill（frontmatter 简易解析含折叠块、同名 project>user 去重、跳过隐藏目录与 `.DS_Store`、记录 `contextChars`）/MCP（`~/.claude.json` 全局 + `projects[path]` + `<project>/.mcp.json` 去重，**只取 env 键名**、`$VAR`/`${VAR}` 或空串判 `needsAuth`、URL 去 userinfo/query/fragment 只留 `scheme://host[:port]`、program 只取首 token 脱敏）/插件（`installed_plugins.json` 容错解析）/Nezha 受管注册表；`g0_rules.rs` + `audit.rs` G0（脚本/文档权重、警示语境降权、≤4 行滑窗凭据+上传参数组合与 env base64 外传硬红线、零宽 U+200B 等但排除 Emoji ZWJ、package.json pre/postinstall、可执行二进制与 symlink 逃逸检测、确定性 `contentHash`）+ G1（`reviewer` 角色 `--json-schema`、G0 `reject` 短路不调用（原子计数单测证明）、G1 `critical` 降为 `high` 不伪造硬拒绝、外部来源未审 `unreviewed` 封顶 `needs-confirmation` 本机只读不受限、同 `contentHash` 缓存复用）+ 4 命令（`capability_scan_local`/`capability_audit_local_item`/`capability_audit_path`（白名单根校验）/`capability_list_audits`）；设置加 `autonomy_auto_audit_enabled` / `autonomy_external_audit_tool` 开关与 UI；前端 `CapabilityTab.tsx`（能力列表筛选/搜索/分页、G0 快速或 G0+G1 审计、报告门禁与 findings 展示、历史报告查看、指定目录审计）接入右侧 `AutonomyPanel` 第 4 个 Tab「能力」；Rust **239 绿**（+15）零警告、真实本机只读扫描实测出 89 Skill/3 MCP/3 插件零泄露，前端 **446 绿**（+4）+ lint/tsc/打包过 | 是 |
| **Step 11（✅ 代码与测试已完成 2026-12-25，统一随 Step 15 构建替换）** | S4b 后半 | 外部发现（`capability/discover.rs`：MCP Registry / npm / GitHub / 本地 marketplace 并发超时隔离 + 24h 缓存 + 网页 HTML 源独立开关且永不自动安装）+ G2 沙箱（`sandbox.rs`：`env_clear` 白名单 env + 占位密钥 + 进程组超时 SIGKILL + stderr 脱敏回传 + 保持 stdin 直到 tools/list 返回；`timedOut` 区分冷下载超时降 `needs-confirmation` 与协议损坏 `reject`）+ G3 确认（`InstallCardDialog`：权限/MCP 锁定参数/文件预览/findings，`canInstall=false` 无强制安装按钮）+ `install.rs`（`stagedToken` 内存同源 + TOCTOU 哈希复核 + 不跑 install/postinstall + 保留 3 个历史版本 + `links.json` 只动托管软链 + 卸载移 `~/.nezha/trash/` + 静默升级限审计 pass/受限 pass 且不扩权非跨 major）+ `generate.rs` AI 生成 Skill（白名单 `testCommand` 沙箱自测 → experimental 仍走 G3）+ `bindings.rs` task 级按需挂载（`capability_prepare_task_launch` + `App.tsx` `invokeRunTask`/`invokeResumeTask` 透传，Skill 父目录子插件布局 `--plugin-dir`、MCP `mcp.json` 0600 必需 env 缺失跳过、`toolsAllow` 子集写任务专属 `settings.json` 不改共享 settings，`--mcp-config` 后紧跟 `--settings` 旗标防可变参数吞 prompt，`pty.rs` canonicalize 路径闸门与退出清理）；修复实测抓出的 `copy_dir_sanitized` 未 canonicalize `src` 与 `src_root` 比对导致文件全被过滤、内容哈希计入不复制 symlink 两处真 bug；14 个新 Tauri 命令注册 + 设置页「能力获取与按需挂载」7 开关；Rust **267 绿**（+28）零警告 + 实机 live 测试通过（40 外部候选 0 告警、官方 `@modelcontextprotocol/server-memory` tarball 源码 G0 审计、G2 `npx` 握手拿到 9 工具、安装落盘与任务 `mcp.json` 生成），前端 **454 绿**（+8）+ lint/tsc/临时 outDir 打包全过 | 是 |
| **Step 12（✅ 代码与测试已完成 2026-12-25，统一随 Step 15 构建替换）** | S5 部分 | 活文档 `autonomy/docs.rs`（白名单仅根目录 README/README_EN/CHANGELOG 与 `docs/**/*.md(x)`，硬禁改 AGENTS/CLAUDE/状态机/knowledge/references 等 Rust 双校验 + canonicalize/拒软链逃逸；路径引用/`package.json` 脚本/用户显式指令三类确定性触发，commit message 单独不触发；`oldString` 含重叠匹配恰好 1 次、同文件多条非重叠批量逆序应用、`newString` ≤4000 字 ≤3 倍且无控制/注入/HTML 注释标记，单文件任一不合法整体不改并记 `doc.suggestion`；改前备份 `autonomy/docs/<pid>/<id>` 0600 私有且**项目内用 `storage::atomic_write` 保留原 mode 不动父目录 0755**（单测断言根目录仍 0755、README 仍 0644）+ 一键还原前自动再备份 + 可撤销还原；`autonomy_drift_scan` 路径存在性与脚本漂移检查；`doc_update` 作业接入 worklog 尾部与手动命令，diff 只读 8s 超时、standard 档模型 120s 预算 0.5）+ `telemetry/insights.rs`（流式原始事件纯确定性聚合 `telemetry_get_insights`（只数已登记 kind，单测逐字段 hand-count 对齐 + 项目过滤 + 空窗口边界）、`telemetry_run_review` 只喂聚合 JSON 给 fast 档产 `proposals/*.md`+`.json`、`telemetry_list_proposals`、`telemetry_set_proposal_status`（采纳写 `action-backlog.json` 绝不改代码，`rule_update` 额外入 `risk=medium` 的 `proposed` 规则候选 + `feedback.ui`）、`telemetry_export` JSONL/MD 0600、`telemetry_clear("all")` 同步清 `insights/`、启动后台每周节流 7 天最多一次复盘）+ 前端 `InsightsTab`（第 5 个「洞察」Tab，SVG 柱状趋势无 inline style、KPI/模型 A/B/规则/能力漏斗/Top 错误、提案采纳/忽略/稍后、导出路径展示）与 `DocSyncSection`（嵌入记录 Tab：白名单开关默认关、自定义添加、定向更新、漂移体检、近期文档事件、备份一键还原）+ 6 个活文档命令与 5 个 insights 命令注册 + 设置加 `autonomy_doc_sync_enabled`、`telemetry_weekly_review`（默认均 true）；Rust **280 绿**（+13）零警告，前端 **459 绿**（+5）+ lint/tsc/临时 outDir 打包全过 | 是 |
| **Step 13（✅ 代码与测试已完成 2026-12-25，统一随 Step 15 构建替换）** | S5 部分 | 有界多模型协同 `src-tauri/src/collab/`（`policy` 纯策略：子任务 `min(policy.maxSubtasks,4)`、深度恒 ≤1、并行 worktree 仅难度 5 且用户勾选开启、`maxFixRounds` 默认 1 clamp 0..2、三维预算时间/token/估算成本窗口；`store` `~/.nezha/collab/runs/<runId>.json` 0600 原子写不改 `Task` DTO；Planner/Reviewer 走 `run_headless_assist` 固定 `--tools ""` `--permission-mode plan` `--no-session-persistence` 只读无工具 + `$1.5` CLI 预算 + 120s 超时，Planner 附带只读「项目画像」摘要，Reviewer 只收原文/验收标准/计划摘要/按 `baseRef` merge-base 的 git diff（含未跟踪文本与密钥脱敏）/`validate_session_path` 后命令与工具错误事实（**绝不传 `final_assistant_text` 或会话全文**）+ 可选用户授权验证命令直接 exec 无 shell `env_clear` 四元白名单 env 60s 进程组 kill，`resolve_profile_for_role` 交叉模型并如实标 `crossModelApplied`，`effectivePass` Rust 硬复核；5+2 个命令注册）+ 前端 `CollabRunner` 纯 TS 状态机（控制令牌防旧循环污染、落盘 Promise 链防乱序覆盖、`handleSubmitTask`/`resumeDispatchTask` 驱动真实 Executor 与 worktree Worker、顺序创建 worktree 防 `Date.now()` taskId 碰撞、取消时清理刚创建孤儿任务、预算暂停不杀现场、追加预算恢复、断点恢复与页面重载防重拉 PTY）+ `CollabConfirmDialog` 预算确认卡（统一入口 chip 或 `/collab`、`--workflow` 触发，普通发送不静默起多代理）与 `CollabStatusBanner` 底部卡片（任务分组 chips 跳转、计划/findings 展示、追加预算继续/跳过 Planner/保留现场结束/取消）；Rust **293 绿**（+13）零警告 + **真实 LLM 冒烟通过**（Planner 33.6s 产 6 步 6 验收标准，Reviewer 18.6s Kimi `k3.2-flash` 与 DeepSeek Executor 交叉 `crossModelApplied=true` 准确判出 `Number()` 隐式转换缺陷 3 findings，授权验证命令退出码 0），前端 **479 绿**（+20）+ lint/tsc/临时打包全过 | 是 |
| **Step 14（✅ 代码与测试已完成 2026-12-25；无真实 App ID/Secret 未做云端联调，统一随 Step 15 构建替换）** | S6 | 新增 `src-tauri/src/feishu/`（依赖 `tokio-tungstenite 0.28`（`connect`+`handshake`+`rustls-tls-native-roots`，rustls 0.23）+ `futures-util`）：`pb` 自写最小 protobuf wire（**对照官方 `lark-oapi 1.10.0` 源码核实 `CONTROL=0`/`DATA=1`、`Header`/`Frame` 字段号**；单测以官方 `pbbp2_pb2.Frame.SerializeToString()` 黄金 hex **逐字节比对 ping 与 ACK 编码** + 500 组随机字节/截断不 panic）；`ws` `/callback/ws/endpoint` 握手（`AppID`/`AppSecret` body，域硬白名单 `open.feishu.cn`/`open.larksuite.com`）+ 单写者 sink 队列 + DATA 立即 ACK（`{"code":200}`，分片未齐不 ACK 按 `message_id` 聚合 5s 窗口 `seq` 顺序拼接）+ ping/pong 动态 `PingInterval` + `watch` 立即关停 + 单后台任务处理业务不占 WS 读循环（满足 3s 时限）+ token 内存缓存提前 300s 刷新与失效码重试一次、`/reply` 失败回退发 `chat_id`（错误 `.without_url()` 无 token）；**本地 127.0.0.1 真实 WebSocket 回环集成测试通过**（乱序分片未齐不 ACK、齐后 ACK 含 `biz_rt` 且回调收到完整中文消息）；`model`/`cards` 白名单 fail-closed（单聊提示本人 open_id 供自查；空用户白名单默认拒全部，显式开关才可单聊全放）/`message_id` 内存 2000+落盘 1000 持久去重/`sender_type!="user"` 防机器人自循环/群 `@_user_` 提及剥离/`[from: ou_前6位]` 归属前缀（Router 用原文、执行 prompt 加归属）/绑定 key（`p2p:<chat_id>`、`thread:<thread_id>`（回退 `root_id`）、`gs:<chat_id>:<open_id>`）与 `/bind` `/unbind` `/help` `/status` 文字指令/绑定状态机硬护栏（`input_required`/`cancelled`/`interrupted` 不自动写入）/B5 离线积压（建连前 >60s）跳过并回执与重连上线补提示（≤3 个绑定群）；卡片用 **JSON 2.0 按钮直放 `body.elements` + `behaviors` 回调**触发新版 `card.action.trigger`（旧版不支持长连接已按官方文档规避），「确认执行/忽略/不是这个纠正」按钮带**服务端一次性 token（10min 过期、白名单/发起人校验）**，「不是这个」走 `dispatcher_feedback(..., "reassign")`；9 个 Tauri 命令注册 + 启动自动连（`enabled` 且有凭证才连）/退出关停并写 `last_offline_ts`。前端共用**同一个** `DispatchExecutor` 单例新增 `executePrecomputedDecision` 与 `patchChannel`/`notifyChannel` 非桌面守卫（不二次路由、不改桌面弹窗 phase/banner/lastMessage、不弹桌面 toast、不 `navigateToTask`/`restoreView`、不清未读 `markTaskRead`，排队项记 `channel` 排空也不清未读/不弹 toast），`useDispatcher` 监听 `dispatcher:execute` 并在 `recordExecution` 附带回报 `feishu_report_execution`（非飞书 requestId 后端立即返回 false 零网络动作；`queued`/`fork created` 为进度回报保留 pending 到终态结果）；飞书唤醒会话允许窗口隐藏执行（`resumeDispatchTask` 可选第 4 参 `allowHiddenWindow` 仅 `channel==="feishu"` 传 true，桌面默认 false 不变）；设置弹窗新增「飞书远程入口」页 `FeishuSettingsPanel`（掩码 secret 不回传原文、测试连通性返回后台配置 tips、连接/断开/状态计数/绑定解绑/最近动态）。Rust **312 绿**（+19）零警告，前端 **485 绿**（+6）+ lint/tsc/打包过；**待用户在飞书后台建自建应用后实测云端长连接（见最终问题清单）** | 是 |
| **Step 15（✅ 已完成并统一签名替换 `/Applications/NeZha.app`，2026-12-25）** | 品牌与发布收尾 | 显示名 `productName`/窗口标题/`CFBundleDisplayName`/`CFBundleName`/`<title>` 全改 **「分流」**（英文副名拼音 `Fenliu`），新增 `constants/brand.ts` 与项目栏顶部 `.rail-brand-header` 品牌标（展开「分流 Fenliu」、收起仅方向 A 图标）；方向 A 母版 `concept-a` 经 `tauri icon` 生成全套 PNG/`icon.icns`（`bundle.icon` 保持 PNG 列表防 `~/Downloads` EPERM），README Logo 与 favicon 同步换方向 A；`README.md`/`README_EN.md` 按已落地真实功能重写（保留签名打包与避坑说明及 GPL 上游鸣谢），`AGENTS.md` 概述与品牌护栏更新；品牌护栏单测（Rust 2 条 + Vitest 2 条，断言 bundle id `com.hanshutx.nezha` 不变、`~/.nezha` 路径不变、crate 名不变、图标资产一致）；全套测试 **Rust 314 绿零警告、前端 487 绿 + lint/tsc/打包全过**；签名构建（`Apple Development: Your Name (YOUR_TEAM_ID)` Team `YOUR_TEAM_ID`，hardened runtime，DR 非 cdhash）后用**方式 A** 原子替换 `/Applications/NeZha.app`（旧二进制 inode `138816842` 保留在 `/tmp/nezha-prev-s15-2qijNC/NeZha.app`，旧运行进程 PID 75916 与其 Claude 子会话全程未杀仍在运行），新安装包 `codesign --verify --deep --strict` 与 `cmp` 通过；完整验收步骤与问题/待配置清单见 [`docs/统一验收与问题清单.md`](./统一验收与问题清单.md) | 是（主要配置/资源/文档 + 品牌头组件） |

> **Step 15 范围与护栏备忘（用户 2026-12-24 提出并明确「先放到迭代计划里往后放」）**：
> - **内容**：① 应用显示名改「分流」：窗口标题、`tauri.conf.json` `productName`、macOS 菜单/关于信息、UI 左上角项目名（项目栏 Header/抽屉顶部）、i18n 文案（`en` 语言名待 Step 15 Review 时给用户选项，如拼音 `Fenliu` 或英文副标题 `Flow Router`）；② `README.md` 与 `README_EN.md` 按「分流」定位重写（只写当时已真正落地的功能与截图，不提前吹未实现能力；保留并更新构建签名说明）；③ 重新设计 Logo 与应用图标：先出 2–3 个概念稿（如「多流汇聚→智能分发」极简几何/流线图）给用户挑，选定后用 `tauri icon` 生成 `src-tauri/icons/` 全套（含 `icon.icns`、`icon.ico`、各尺寸 png），同步 UI 内 Logo；④ `AGENTS.md`「项目概述」段同步更新名称与定位（遵循先文档后代码）。
> - **不破坏数据与签名（红线）**：
>   - **`~/.nezha` 数据目录不改名**（`projects.json`、`tasks.json`、规则、worklog、telemetry 全在里面，改目录名会让用户数据像丢了）；crate/库名 `nezha` 与代码内部模块标识保持不动（内部标识不动不影响对外显示名）。
>   - 是否改 `.app` 文件名/安装路径（`/Applications/NeZha.app` → `/Applications/分流.app` 或保留英文 bundle 文件名仅改 CFBundleDisplayName）与 `bundle.identifier`：在 Step 15 Review 单给用户选。**推荐方案：保留 bundle identifier 不变**（避免 macOS 权限/钥匙串/签名校验身份变化），`productName` 或 `CFBundleDisplayName` 改「分流」并验证 `FORK-tools/tauri.signing.json` 签名配置能正常签出、`codesign --verify --deep --strict` 通过；若替换安装路径则把旧 `/Applications/NeZha.app` 先备份确认新 App 正常后再进废纸篓（避免桌面出现两个 App）。
> - 单元测试与验证：品牌步也带测试（vitest 检查 i18n/应用标题常量同步、Rust 测试确保 `~/.nezha` 路径常量未被误改）；构建后验证 Dock/菜单栏显示「分流」且打开后原有项目、任务、规则、日志完整可见。
> - **候选视觉稿位置（2026-12-24 已出稿）**：`docs/design/brand-concepts/` 下 3 个方向 —— **A「汇流分岔」**（亮靛蓝底，1 进 3 出三色流线，`concept-a.svg` / `concept-a.png` / `card-a.png`）；**B「棱镜分光」**（深青玉底，圆角菱形棱镜折射金/白/蓝直线光束，`concept-b.svg` / `concept-b.png` / `card-b.png`）；**C「曜石轨道」**（深曜石底，橙/蓝/绿三管道扇形展开，`concept-c.svg` / `concept-c.png` / `card-c.png`）；总对比图 `overview.png`。用户选定方向：**已选 A「汇流分岔」（2026-12-24 用户确认「我也选 A」）**。Step 15 以 `docs/design/brand-concepts/concept-a.svg` 为母版：用 `tauri icon` 生成 `src-tauri/icons/` 全套（含 `icon.icns`、`icon.ico`、`32x32.png`、`128x128.png`、`128x128@2x.png`、`icon.png` 等），并按其流线元素派生侧边栏字标与单色 template 图标；B/C 源稿保留在设计目录作备份。（正式替换图标与改名仍等 Step 15 执行，除非用户明确要求提前替换。）

### 7.3 单元测试设计规范（每一步 Review 单与实现都必须包含）

结合仓库现有测试设施（已核对 `Cargo.toml`、`package.json`、`src/test/`）：

1. **Rust 单测**（`cargo test`，模块内 `#[cfg(test)]` 或 `tests`）：
   - 逻辑写成**纯函数优先**（解析、脱敏、打分、指纹、Jaccard 去重、状态映射、置信门控、rollup、ModelPolicy 映射、规则渲染），IO/Tauri State 只留薄壳调纯函数，保证不依赖真实 `~/.claude` 或真实网络即可测。
   - 文件系统测试用 `std::env::temp_dir()` + `uuid::Uuid::new_v4()` 建独立目录并提供 Drop 清理守卫（已有 `uuid` 依赖，**不新增 `tempfile` 等 dev-dependencies**）。
   - 外部命令 / CC Switch DB 解析测试：纯解析函数喂夹具字符串/JSON；本机真实环境验证用 `#[ignore]` 集成测试并注明原因，默认 `cargo test` 不碰真实 `~/.cc-switch` 写操作。
   - 异步测试写 `#[tokio::test]` 默认 flavor（当前 `Cargo.toml` 的 tokio features 只有 `rt`、**没有 `rt-multi-thread`**，不要写 `flavor = "multi_thread"`，除非显式加 feature）。
2. **Hook 脚本单测**：沿用 `hooks.rs::hook_script_tests` 现有模式，用 Node 子进程 + 临时目录 + stdin fixture 测 `nezha-hook.mjs`；每个用例独立 `eventDir` 防止 `.locks/` 互相污染，测完清理。
3. **前端单测**：用仓库已装的 **Vitest + `@testing-library/react` + `@testing-library/user-event` + `@testing-library/jest-dom`**，沿用 `src/test/*.test.ts(x)` 模式（必要时包 `I18nProvider`，`vi.mock` 掉 `@tauri-apps/api/core` 的 `invoke` 与 Channel）。重点测纯函数（状态映射、FIFO 门控、模型档位计算、`navEpoch` 跳转守卫）与关键交互/命令 payload。
4. **每步 DoD（Definition of Done）**：
   - 本步 Review 单里列出的单元测试用例全部实现并通过；**既有测试用例数不减少、不用 `skip`/`it.skip` 掩盖失败**；
   - `cd src-tauri && cargo test` 全绿；`pnpm test` 全绿；`pnpm lint` 通过；
   - 改动了前端 TS/TSX 时额外跑 `pnpm exec tsc --noEmit`（打包验证用 `pnpm exec vite build --outDir /tmp/nezha-dist-check --emptyOutDir` 绕开 `dist/assets` safe-delete 拦截，不在中间步骤替换 `/Applications/NeZha.app`，除非该步 Review 单明确约定做阶段构建替换）；
   - `Task` 字段变更必须 TS/Rust 同步并通过既有 `dto_fields_match_frontend_task` 测试。

### 7.4 阶段 C：Flow Router 全自动与本地 cc-connect 桥改造（2026-12-25，分步 commit 已交付）

用户授权改为「先提交一版基线再改，改一步提交一部分方便回滚」，并推翻早期部分人工确认/不自动合并/不远程代批约束。执行结果：

- 基线 `4377f00`：Step 1–15 全量入库（`.gitignore` 增 `.workbuddy/`、`*.miora`）。
- `2c2bbb0`：品牌主名 `Flow Router`（中文副标「分流」），`productName`/窗口标题/`Flow Router.app` 产物，bundle id 与 `/Applications/NeZha.app` 路径不变。
- `626d8a3`：`capability/github.rs` 自动 token 链（进程/login shell env → `gh auth token` 5s 超时、TTL 缓存、仅 api.github.com/codeload 附 Bearer）；live 实测认证 core 5000/h、search 30/min。
- `db76016`：`TaskPanel` 底部常驻 `DispatcherInlineBar`（`⌘K` 聚焦不弹模态窗，确认/排队上方浮卡），自动跳转恒开（后端 `dispatcher_auto_jump` 强制 true），设置撤「自主与记忆」「飞书远程入口」两页，活文档默认全部自动更新（`select_auto_doc_candidates` 修复空 docTargets 不更新问题，`DocSyncSection` 去开关）。
- `af0030a`：三层记忆（`global`/`project`/`category`，`rules/category-<slug>.json`）+ `categories.rs` 13 标准分类 + ≥2 项目共享修复错误自动升级分类踩坑 + `cat-<slug>.json` 索引与 Hook 合并加权（project 1.1 / cat 1.0 / global 0.8）+ Skill/MCP `categories` 亲和挂载与层级/分类筛选 UI（去开关）。
- `19010b8`：`nlIntent.ts` 自然语言模型/协同/提交意图解析，`DispatchExecutor` 模型覆盖与 `autoCollab` 免确认直接启动协同（撤 App 中 `CollabConfirmDialog` 挂载），并行系统判定（`difficulty` 未知或 ≥3 + 独立子任务 ≥2），`worktree_sync.rs` 原子工作区自动合并（不动 HEAD 不 commit）与用户说「提交」才 `git commit -F` 并安全清理一致 worktree。
- `f0f654e`：AI 生成 Skill `decide_generated_skill_auto_install` 门禁通过后直接 `commit_pending_install` 自动安装为 `available` 自动挂载，不弹确认卡；失败清暂存报错。
- `16b8c8e`：`cc_bridge.rs` 复用本地 `cc-connect` `claude-weixin`（`/setup/feishu/begin|poll|save` 追加飞书平台保留微信、`allow_from` 锁本人、备份后 `/restart` exec 自重启并用 `uptime_seconds` 确认、`RemoteBridgePanel` 右栏无开关状态与一键接入），远程权限/问答审批由 cc-connect `default` 模式原生权限卡承担。
- 收尾文档与本节：验收指南见 `docs/统一验收与问题清单.md` 顶部「阶段 C 分步提交验收指南」。

**阶段 C DoD 实测结果**：Rust `-D warnings` 全量 337 passed / 0 failed；前端 eslint 0 警告、`tsc --noEmit` 0 错、vitest 499 passed / 0 failed；Apple Development 签名（Team `YOUR_TEAM_ID`）构建 `Flow Router.app` 并方式 A 无中断替换 `/Applications/NeZha.app`，`codesign --verify --deep --strict` 与二进制 `cmp` 均通过；旧 NeZha 进程与 `cc-connect` 进程全程未杀。

### 7.5 阶段 D：飞流改名、空闲自动退出恢复与右侧统一会话面板（2026-12-25 交付）

- `931087e`：中文品牌名「分流」改「飞流」（英文保持 `Flow Router`，`productName`/`Flow Router.app` 不变；`~/.nezha`、`com.hanshutx.nezha`、`/Applications/NeZha.app` 内部标识护栏不变）。
- `c49ea4e`：`session_idle.rs` 默认无开关空闲自动停：仅 `claude` 未删任务连续 `idle`/`awaiting_review` 满 30 分钟（running/pending/input_required 重置计时、写前二次核对状态、5min 冷却）→ PTY 写 `/exit`+`\r`，既有 `finalize_task_exit` 落 `done`；`classifyTargetForContinue` 对 `idle`/`awaiting_review` 且 `processAlive === false` 也归一为 `resume`；`DispatchExecutor` 对 `done` 且有 session 的队列目标自动 `resumeWithPrompt` 唤醒续发队首（队列项不再丢弃）。
- `e32e2a2`：右栏 `RightToolbar` 第一位（文件浏览器上方、大脑上方）新增「统一会话」按钮（`RightPanel="unified"`，`openPanel`），`UnifiedSessionPanel` 默认显示并聚焦输入框，`⌘K` 展开右栏面板并聚焦；移除左栏底部 `DispatcherInlineBar`。后端 `unified_session.rs`（`records.json` 0600、上限 200、按 `requestId` 幂等）记录 `onDispatchActivity`（queued/delivered/waiting_reply/auto_collab），并在 `event_watcher` `Stop` 输出安静 emit `awaiting_review` 后用 `extract_task_facts` 把「原始用户话 + final_assistant_text」按 FIFO 回填待回复记录（直接终端轮次也生成 `source=terminal` 卡），广播 `unified-session:changed`。面板合并 `snapshot.queue` 显示排队第 N 位/取消按钮；点击卡片调 App 回调跳 `RunningView`（活跃终端 / done 回放）或 `LocalSessionView`。
- 核验：Rust `-D warnings` 342 passed / 0 failed；eslint 0 警告、`tsc` 0 错、vitest 503 passed / 0 failed；签名 `Flow Router.app` 方式 A 替换 `/Applications/NeZha.app`，保留运行中 PID `14059`（inode `139066083`）与 `cc-connect` PID `1363` 未中断，`codesign --deep --strict` 与 `cmp` 均通过。
