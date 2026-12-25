# Nezha 自主能力与自我迭代技术方案

> 状态：已按 S0 预检与代码 Review 修订（2026-12-24）  
> 日期：2026-12-24  
> 上游需求：`docs/capability-loop-requirements.md`（v2，决策 D1–D7、D8、Q1–Q8 已确认）  
> 相关：`docs/dispatcher-prd.md`（入口与路由）、`docs/model-routing.md`（ModelProfile/ModelPolicy 唯一定义）、`docs/observability-log.md`（事件日志唯一规范）、`docs/execution-plan.md`（统一分步执行）、`docs/precheck-report.md`（S0 实测）、`knowledge/references/agent-hooks-support.md`（Hook 链路）  
> 约束前提：Nezha 现状 —— Tauri 2 + React 19；后端 Rust 模块平铺在 `src-tauri/src/`；**只接 Claude Code**；文件存储于 `~/.nezha/`，无 SQLite；Hook 经 `--settings ~/.nezha/hooks/claude-settings.json` + 全局 `~/.claude/settings.json` 注入 + `nezha-hook.mjs` 写 `~/.nezha/events/<taskId>/events.jsonl`，由 `event_watcher.rs` 分发；辅助模型调用复用 `agent_assist.rs` 的 headless Claude 通道（claude 2.1.280 实测支持 `--json-schema` 与 `--max-budget-usd`）。

---

## 1. 设计总则

1. **不碰终端红线。** 新功能全部是旁路：不改 PTY 输出链路、不改 `useTerminalManager`、不改 xterm 尺寸与 WebGL 逻辑。Hook 脚本的 stdout 仅用于上下文输出（§5.5），异常一律吞掉 `exit 0`。`pty.rs` 最多只追加可选 CLI 参数透传（`--model`、`--mcp-config`、`--plugin-dir`、task 专属 `--settings`、`initial_prompt`）与遥测只读打点，**不再写 `context.md`**。
2. **Claude 原生生效 + 任务级隔离优先。** 持久核心规则写 `CLAUDE.md` 托管区块（受纯指针/手改护栏约束，§5.4）；动态上下文走 `UserPromptSubmit` Hook `additionalContext`（变更才注入）；Skill/MCP 优先用 task 级 `--plugin-dir` / `--mcp-config` 按需挂载（§6.5），避免污染项目全局配置与其他并行会话。Nezha 只做控制面，不改造对话协议。
3. **模型调用复用同一条通道。** 所有辅助生成（工作记录、规则提炼、审计 Reviewer、文档修改）都走 `agent_assist.rs` 的统一 `run_headless_assist`：`claude -p ... --permission-mode plan --tools "" --no-session-persistence --output-format json`，有 schema 时加 `--json-schema`（解析外层 JSON 的 `structured_output` 字段，S0 已在 Ollama 与 Kimi 实测通过），并带 `--max-budget-usd` 预算护栏与模型 `model_cli_arg`（含 `oneM` 的 `[1m]` 后缀）。统一加超时、并发闸门（全局信号量）、字符上限。预算默认值参考 `precheck-report.md` G0.8（注意 `total_cost_usd` 是客户端列表价估算）。
4. **fail-open。** 任何自主流程失败（模型失败、文件缺失、超时）都不得阻塞任务启动/执行/退出；记录失败事件，降级为确定性路径（例如 worklog 退化为纯事实记录）。
5. **本地优先、写入脱敏。** 全部数据在 `~/.nezha/` 与项目目录；外发到模型的文本先脱敏；不上传任何遥测。
6. **文件存储 + 原子写。** 复用 `storage::atomic_write`；JSONL 只追加（事件流统一在 `telemetry/events/<domain>/`）；每类数据带版本目录，回滚靠换文件/换指针，不需要数据库。S1–S3 新增 Rust 依赖只加 `regex = "1"`、`sha2 = "0.10"`（不新增 `tempfile`/`rusqlite`）；**Step 14 飞书 WebSocket 长连接**额外允许 `tokio-tungstenite`（关闭默认特性，仅 `connect` + `rustls-tls-native-roots`，绝不引入 OpenSSL/native-tls）与 `futures-util`（`Stream`/`Sink` 扩展），飞书 `pbbp2` 帧用自带的最小 protobuf wire 编解码（约百行纯函数 + 单测）不引 `protoc`/`prost-build`。
7. **命令与路径守则。** 新 Tauri 命令在 `lib.rs::invoke_handler!` 注册；文件 I/O / 进程 / 网络一律 `tokio::task::spawn_blocking`（或 `tokio::spawn` + 超时）；所有路径参数 `canonicalize` + `starts_with` 校验；Mutex 用 `parking_lot`，不裸 `unwrap()`。

---

## 2. 总体架构

```text
┌───────────────────────────── 前端 React ─────────────────────────────┐
│ AutonomyPanel（右侧面板新增入口；Step 8 先上 规则/记录/审计 三 Tab，S4b 加能力） │
│  - RulesTab  WorklogTab  CapabilityTab(Step 11)  AuditTab  + AppSettings 开关 │
│  - useDispatcher（前端执行派发、FIFO、自动跳转） + Dispatcher 总台输入入口       │
└───────────────────────────────┬──────────────────────────────────────┘
                                │ invoke / event
┌───────────────────────────── Rust 控制面 ─────────────────────────────┐
│ src-tauri/src/autonomy/                        src-tauri/src/capability/│
│   store.rs      路径/原子写/JSONL/脱敏/权限        catalog.rs   本机目录     │
│   worklog.rs    增量 worklog 生成                 discover.rs  外部源适配   │
│   error_sig.rs  错误指纹                         audit.rs     G0/G1/G2   │
│   rules.rs      规则治理/CLAUDE.md同步/索引生成     sandbox.rs   隔离环境     │
│   inject.rs     规则→inject-index 预计算与渲染      install.rs   安装/升级/回滚│
│   docs.rs       活文档白名单定向编辑/Drift          bindings.rs  任务级能力参数 │
│   jobs.rs       后台作业队列（在途去重、持久化）      （生成 per-task mcp/plugin）│
│ src-tauri/src/dispatcher/     ← 纯决策（SessionCard/显式/sticky/LLM门控），不碰 PTY │
│ src-tauri/src/telemetry/      ← 统一事件流写入、脱敏、rollup、insights       │
│ src-tauri/src/agent_assist.rs ← run_headless_assist（--json-schema/--max-budget-usd）│
│ src-tauri/src/hooks.rs + nezha-hook.mjs ← wx锁去重 + UserPromptSubmit 动态注入│
│ src-tauri/src/event_watcher.rs ← 消费去重后的事件，触发状态与 worklog 作业     │
│ src-tauri/src/pty.rs          ← 仅追加可选参数透传（--model/--mcp-config/--plugin-dir/initial_prompt等）│
└───────────────────────────────┬──────────────────────────────────────┘
                                │
        ┌───────────────────────┴────────────────────────┐
        ▼                                                 ▼
 ~/.nezha/autonomy/…（记录/规则/错误/inject-index/作业）  项目目录（CLAUDE.md 托管区块；可选固定 .claude/skills）
 ~/.nezha/capability/…（包/审计/沙箱/任务级 mcp.json 与插件目录） ~/.nezha/telemetry/…（所有事件流与 rollup）
```

### 2.1 任务生命周期上的挂载点

```text
规则/踩坑变更（rules.rs / error_sig.rs）
   └─ 原子重写 ~/.nezha/autonomy/inject-index/<projectId>.json（active 非 nativeSynced 规则 + 已知踩坑摘要，纯文本预计算）

任务启动 / 恢复（pty.rs）
   └─ 不生成 context.md！（pty.rs 不写规则上下文文件，避免与 CLAUDE.md 重复、避免多轮过时）
   └─ S4b 起按需追加 task 级能力参数：--mcp-config <task-mcp.json> / --plugin-dir <taskPluginDir>
   └─ resume_inactive（仅 Dispatcher）：传 initialPrompt 作为位置参数随 --resume 原生提交（S0 G0.9 实测通过）

每次用户提交输入（UserPromptSubmit hook —— S0 G0.2 实测 additionalContext 有效、payload 带 prompt 与 prompt_id）
   └─ nezha-hook.mjs 先做 wx 独占锁去重（抢不到锁直接 exit 0，不写 stdout 不写 events.jsonl，解决双通道触发）
   └─ 赢家：写 events.jsonl → 读 inject-index/<projectId>.json（按 projectId 映射文件，路径安全校验）+ 已知踩坑
        1) 按当前 payload.prompt 打分，排除 nativeSynced=true（已进 CLAUDE.md 常驻）的规则
        2) 渲染紧凑文本，与 eventDir/inject-state.json 的 lastHash 比对：未变 → 不输出 stdout（0 重复 token）
        3) 有变化 → stdout 输出 {"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":...}}
           并更新 lastHash + 追加 hook 本地 injected-rule-ids 记录（telemetry 侧由旁路消费或收尾汇总记 rule.injected）
   注：inject-index 找不到或 projectId 为空时不做规则打分；UserPromptSubmit 输出上下文只输出这一处 JSON，任何异常 exit 0。

运行中
   └─ PostToolUse / Stop（现有，已经 wx 锁去重只写一行 events.jsonl）→ event_watcher 照旧驱动 task-status
   └─ 可选 P2：PreToolUse 策略检查（读 events/<taskId>/policy.json）

结束/空闲（三条路径，在途去重 + 增量游标判定 dirty）
   ├─ Stop → awaiting_review（交互式会话不退出）→ 空闲防抖（默认 600s，新事件重置）
   ├─ finalize_task_exit → done / failed（pty.rs；cancelled 不入）
   └─ SessionEnd（新增订阅 CLAUDE_EVENTS）
         ↓ enqueue WorklogJob(taskId)（只对 pending/running 去重；比较 worklog-state 游标，有新轮次/文件变更才执行）
   worklog 增量生成（headless run_headless_assist + fast 档 + --json-schema，降级标签解析）
         → 错误指纹入库 → 规则候选入库 → 更新 inject-index → CLAUDE.md 托管区块同步（过护栏才写）
         → 若命中白名单说明文档的结构性变更 → DocJob（S5，定向编辑，不碰规则权威文档）
         → 全部结果写 telemetry/events/autonomy/<date>.jsonl，前端 AutonomyPanel 经命令查询可查
```

---

## 3. 目录与文件布局

```text
~/.nezha/
├── settings.json                         # 现有；新增 autonomy_* 与 claude_global_hooks 等开关（§8.1）
├── models.json                           # ModelProfile/ModelPolicy（唯一定义在 model-routing.md §3）
├── projects.json                         # 现有
├── projects/<projectId>/tasks.json       # 现有（只由前端持久化路径写，后端 Dispatcher 不改）
├── dispatch/
│   └── recent.json                       # 派生环形快照（最近 ≤200 条派发摘要，供总台 UI 秒读）
├── hooks/
│   ├── claude-settings.json              # 现有；只放 hooks 与 tui（**不**把任务级 permissions.deny 写进这个全任务共享文件）
│   └── nezha-hook.mjs                    # 现有；扩展 wx 锁去重 + UserPromptSubmit 上下文输出 + SessionEnd（§5.5）
├── events/<taskId>/                      # 临时运行目录（启动被清空）
│   ├── events.jsonl                      # 现有（经 wx 锁去重后每次事件一行）
│   ├── .locks/<hash>.lock                # 新：hook 双通道 wx 独占锁文件（随 events 目录清理自动回收）
│   ├── inject-state.json                 # 新：本任务上次注入的 lastHash + injectedRuleIds（临时去重状态）
│   └── policy.json                       # 新（P2）：PreToolUse 策略快照
├── telemetry/                            # 统一结构化事件日志（§11、docs/observability-log.md）——所有事件流唯一落点
│   ├── events/<domain>/<YYYY-MM-DD>.jsonl  # domain: task|routing|model|autonomy|capability|feedback|system
│   ├── rollups/daily/<YYYY-MM-DD>.json     # 日聚合（可重建、永久保留）
│   ├── insights/proposals/*.md             # 复盘产出的需求/改进候选
│   └── exports/                            # 用户主动导出
├── autonomy/
│   ├── jobs/<jobId>.json                 # 作业状态（pending/running/done/failed；只在途 pending/running 去重）
│   ├── project-meta/<projectId>.json     # 活文档白名单(autoUpdate)、抑制列表 suppressedRules、偏好
│   ├── worklog/<projectId>/
│   │   ├── index.jsonl                   # 机读索引（每任务一行摘要；索引 upsert 按 taskId 更新而非只追加重复）
│   │   └── <taskId>.md                   # 人读记录（同任务增量 upsert）
│   ├── worklog-state/<taskId>.json       # worklog 增量游标：{lastEventTs,lastTurnCount,lastFileChangeCount,dirty,version}
│   ├── inject-index/<projectId>.json     # 规则变更时由 Rust 原子重写的精简注入索引（active 规则 + 踩坑摘要，≤20KB）
│   ├── rules/
│   │   ├── global.json                   # 用户全局规则
│   │   ├── <projectId>.json              # 项目规则（主数据；规则唯一事实源）
│   │   ├── history/<ruleId>/v<n>.json    # 每次变更快照
│   │   ├── sync/<projectId>/<ts>.md      # CLAUDE.md 托管区块改前备份
│   │   └── sync-state/<projectId>.json   # 上次托管区块 hash 与已同步 ruleIds（用于 nativeSynced 排除与手改冲突检测）
│   ├── errors/<projectId>.json           # 错误指纹库
│   └── docs/<projectId>/<ts>/<file>      # 文档自动修改前的备份
├── capability/
│   ├── index.json                        # 能力注册表（版本、状态、绑定、来源）
│   ├── packages/<kind>/<name>/<version>/ # 已审计内容副本（自带 manifest.json）
│   ├── audits/<kind>-<name>-<version>.json  # 审计报告（含 contentHash）
│   ├── cache/search/<sha>.json           # 外部发现缓存（TTL 24h）
│   ├── links.json                        # 符号链接/配置落盘记录（卸载与回滚依据）
│   ├── tasks/<taskId>/{mcp.json,settings.json,plugin/}  # 本任务专属 --mcp-config / --settings / --plugin-dir 产物
│   └── sandbox/<runId>/{home,tmp,work}/  # 隔离试跑临时环境；结束后清理
└── （项目内）<project>/
    ├── CLAUDE.md                         # 可选：追加/更新托管区块（纯 @指针 文件跳过不写，§5.4）
    └── .claude/skills/<name>             # 可选：仅「固定到项目」或降级路径的 managed 符号链接（默认 task 级 --plugin-dir）
```

> `event_watcher::run_loop` 启动时会清空 `~/.nezha/events/`（现状如此）：`.locks/`、`inject-state.json` 都属于**临时运行状态**，随启动清空或任务结束清理即可，丢了不影响正确性；**任何需要持久的东西都不能放这里**。规则主数据、worklog、inject-index、错误指纹等持久数据全部在 `autonomy/` 下。
> **项目内 `.mcp.json` 默认不改**：MCP 按需挂载优先写 `capability/tasks/<taskId>/mcp.json` 用 `--mcp-config` 传给当前任务（§6.5），避免污染项目其他会话或触发 CC Switch 项目快照差异。

---

## 4. 数据模型（TS 与 Rust 对齐）

`src/types.ts` 新增（或拆到 `src/types/autonomy.ts` 再导出）；Rust 对应放 `autonomy/store.rs` / `capability/mod.rs`，serde `camelCase` 与前端一致。

```ts
// —— 规则 ——
type RuleScope = "task" | "project" | "global";
type RuleStatus = "proposed" | "active" | "superseded" | "deprecated" | "archived" | "rejected";
type RuleKind = "preference" | "pitfall" | "fact" | "decision" | "process" | "safety";

interface RuleTrigger { kind: "keyword" | "path" | "command" | "error_signature"; value: string; }

interface Rule {
  id: string;                 // "r_" + 8hex
  title: string;
  statement: string;          // 一句话可执行规则
  kind: RuleKind;
  triggers: RuleTrigger[];    // 至少 1 个
  scope: RuleScope;
  projectId?: string;
  rationale: string;
  evidence: { worklogIds: string[]; errorSignatures?: string[]; sessionIds?: string[]; userQuote?: string; commit?: string };
  version: number;
  status: RuleStatus;
  origin: "auto" | "manual" | "imported";
  confidence: number;         // 0..1
  stats: { hits: number; goodHits: number; violations: number; lastHitAt?: number };
  createdAt: number; updatedAt: number; activatedAt?: number;
}

// —— 工作记录 ——
interface WorklogEntry {
  taskId: string; projectId: string; sessionId?: string;
  title: string; goal: string; status: "done" | "failed" | "cancelled";
  startedAt: number; endedAt: number;
  filesChanged: { path: string; change: "added" | "modified" | "deleted" | "renamed"; summary?: string }[];
  commands: { cmd: string; exitCode?: number; note?: string }[];
  errors: { signature: string; message: string; rootCause?: string; fix?: string }[];
  userCorrections: string[];
  decisions: string[];
  capabilities: { name: string; version: string }[];
  openItems: string[];
  model?: string; truncated?: boolean;
}

// —— 错误指纹 ——
interface ErrorSignatureRecord {
  signature: string;          // "es_" + 16hex
  pattern: string;            // 归一化后代表文本（前 3 行）
  sample: string;             // 原始首个样例（脱敏，截断 500 字）
  count: number;
  firstSeenAt: number; lastSeenAt: number;
  rootCause?: string; fix?: string;
  ruleId?: string;
  worklogIds: string[];
  status: "open" | "known_fixed" | "wontfix";
}

// —— 能力 ——
type CapabilityKind = "skill" | "mcp" | "plugin" | "script";
type CapabilityState = "available" | "needs_auth" | "degraded" | "broken" | "disabled" | "experimental";
type Verdict = "pass" | "pass-with-restrictions" | "needs-confirmation" | "reject";

interface CapabilityPermissions {
  fsRead: string[]; fsWrite: string[]; network: string[]; env: string[]; shell: boolean;
}
interface CapabilityCandidate {
  source: "local" | "claude-marketplace" | "mcp-registry" | "github" | "npm" | "pypi" | "skills-sh" | "web"; // 对应信任级 T1–T4
  sourceUrl: string; name: string; version?: string; commit?: string; description: string;
  trustTier: 1 | 2 | 3 | 4; license?: string; stars?: number; updatedAt?: number;
  artifacts?: { kind: CapabilityKind; url: string }[]; // 安装所需
}
interface AuditFinding {
  ruleId: string; severity: "critical" | "high" | "medium" | "low" | "info";
  category: "destructive" | "credential" | "exfil" | "exec" | "persistence" | "obfuscation" | "injection" | "consistency" | "other";
  file: string; line?: number; snippet?: string; rationale: string;
}
interface AuditReport {
  candidateKey: string;        // kind:name@version 或 sourceUrl#commit
  contentHash: string;
  verdict: Verdict;
  gates: { g0: "run"; g1: "run" | "skipped" | "unavailable"; g2: "run" | "skipped" };
  findings: AuditFinding[];
  restrictions?: { toolsAllow?: string[]; network?: boolean; shell?: boolean };
  reviewedAt: number; reviewerModel?: string;
}
interface CapabilityEntry {
  key: string;                // "<kind>:<name>"
  kind: CapabilityKind; name: string; version: string;
  installedPath: string; manifest: CapabilityManifest;
  state: CapabilityState;
  scope: "project" | "user";
  projectId?: string;
  auditKey: string;           // 指向 audits/<...>.json
  installedAt: number; healthCheckedAt?: number;
}
```

作业模型（`autonomy/jobs.rs`）：

```ts
interface AutonomyJob {
  id: string; kind: "worklog" | "rule_extract" | "doc_update" | "drift_scan"
        | "capability_search" | "capability_audit" | "capability_health" | "capability_upgrade";
  projectId: string; taskId?: string; payload: Record<string, unknown>;
  state: "pending" | "running" | "done" | "failed";
  attempts: number;            // worklog ≤2；规则改写 ≤3
  error?: string;
  createdAt: number; updatedAt: number;
}
```

---

## 5. Part B 技术设计（先做，对应需求 P0）

### 5.1 信号采集（不新增复杂 IPC）

| 来源 | 怎么拿 | 用途 |
|---|---|---|
| 任务元数据 | `storage::load_project_tasks(projectId)` 里的 Task（prompt、name、status、worktreePath、claudeSessionPath、failureReason） | 记录头、文件变更范围 |
| 会话 JSONL | `session.rs` 流式 `BufReader` 逐行解析（不 `read_to_string` 全量）；新增 `session::extract_task_facts(path) -> TaskFacts`。**S0 G0.5 实测字段与过滤规则见下** | 用户消息、工具调用（Bash 命令 / Edit/Write 路径）、tool_result 错误、实际模型、游标时间 |
| 文件变更 | `spawn_blocking` 跑 `git -C <worktree|project> status --porcelain` 与 `git diff --stat`（只读，带超时） | 文件列表与变更数（dirty 判定） |
| Hook 事件 | `events.jsonl`（**经 §5.5 `wx` 锁去重后每事件一行**）；`hooks.rs::CLAUDE_EVENTS` 增加 `"SessionEnd"` 成为 7 个事件；`event_watcher.rs` 兼容消费 `SessionEnd`（不入现有状态映射，仅旁路触发 worklog 入队） | 结束触发；`UserPromptSubmit` 仅旁路记 `task.prompt_submitted` 不改状态映射 |
| 失败原因 | `finalize_task_exit` 的 payload / `tasks.json.failureReason` | 错误指纹候选 |
| 用户纠正 | 会话 JSONL 中真实用户文本消息（由模型在 worklog 作业里分类为 correction 或普通指令） | 规则候选证据 |

**S0 G0.5 实测 JSONL 契约（`extract_task_facts` 实现与单测夹具必须照此）**：
- 解析 `value["type"]`：`"assistant"` / `"user"` 的 `message.content` 为 block 数组（用户纯文本 prompt 时 `message.content` 为**字符串**）。
- assistant 文本/工具：遍历 `content[]`；`type=="text"` 取 `text`；`type=="tool_use"` 取 `name`、`input`（实测 `input` 是 **JSON 对象**，如 `{"command":"...","file_path":"..."}`，兼容字符串 fixture）、`id`；`message.model` 实测等于 CLI 传入的模型串（如 `ccs-claude-ollama--deepseek-v4.1-flash`，带 `[1m]` 时含后缀）。
- **过滤非主对话**：跳过 `value.isSidechain == true` 的旁路记录（子代理思考不混进主会话摘要；或单独计数 `subagent_count`）；跳过 `isMeta == true`。
- tool_result 错误：在 `type=="user"` 记录的 `message.content[]` 数组元素里，找 `block.type == "tool_result"` 且 **`block.is_error == true`**（错误标志在 **block** 上，不在记录顶层）；错误文本取 `block.content`（实测为字符串，兼容数组 text block 拼接），截断 + 脱敏，关联 `tool_use_id`。
- **用户 prompt 过滤（实测踩坑）**：`message.content` 为字符串时，跳过以 `<local-command-caveat>`、`<local-command-stdout>`、`<command-name>` 开头的本地命令回显（实测 `/exit` 会产生这类记录），也不把 `tool_result` 数组当用户输入。只有过滤后的真实用户文本才计入 `user_messages` / `user_turn_count`。

`TaskFacts`（Rust 内部结构，serde Serialize 供夹具断言）：

```rust
struct TaskFacts {
    tool_calls: Vec<ToolCallFact>,   // name, file_path/command(从 input 对象或字符串提取), is_error, error_excerpt
    user_messages: Vec<String>,      // 过滤 isMeta/caveat/tool_result 后截断，最多取最近 20 条
    user_turn_count: usize,          // 过滤后的真实用户输入总条数（用于 worklog 增量游标）
    commands: Vec<String>,           // Bash command 去重
    error_excerpts: Vec<String>,     // tool_result is_error 文本 / 去重后样本（脱敏截断）
    error_count: usize,              // 错误发生总次数（供指纹 count）
    final_assistant_text: String,    // 最后一条非 isSidechain assistant 文本（≤4k 字符）
    had_file_writes: bool,           // 工具名命中 Write/Edit/MultiEdit/NotebookEdit 或写文件类 Bash 启发
    models: Vec<String>,             // assistant message.model 去重（保留原始含 [1m] 串）
    last_event_ts_ms: i64,           // 解析 ISO timestamp 转 epoch ms 的最大值（解析不出则用行序号兜底 0）
    turn_count: usize,               // 主对话 assistant 轮数
}
```

### 5.2 Worklog 作业

**触发与去重（A6 修订：只对在途去重，靠游标判 dirty 增量更新，绝不因历史 `done` 永久跳过）**
- 触发源：`finalize_task_exit` 在 `status == done/failed` 时（非 cancelled）入队 `worklog`；`SessionEnd` 入队；`Stop` 后启动/重置一个每任务空闲定时器（默认 `autonomy_worklog_idle_seconds = 600`，可配，新事件重置）入队；UI「立即生成」按钮入队（手动触发可忽略 dirty 直接重算）。
- 作业队列（`jobs.rs`）：同一 `taskId + kind` 只在已有 **`pending` 或 `running`** 作业时复用/合并标记；`done` / `failed` **不阻止**再次入队。若入队时已有 `pending` 同任务作业 → 标记其 payload `forceDirty = true`（合并触发，不堆多个 pending）。
- **worklog-state 增量游标**（`autonomy/worklog-state/<taskId>.json`：`{ lastEventTs, lastUserTurnCount, lastFileChangeCount, version, dirty }`）：
  - 入队后先轻量算 `TaskFacts` 的 `user_turn_count` 与 `git status --porcelain` 文件变更数（不调模型）：若已有 worklog（`version >= 1`）且 `lastUserTurnCount == lastUserTurnCount旧` 且文件变更数与错误数无新增且非手动触发 → 直接 `done` 返回（**不调模型、不花 token**）。
  - 否则执行「增量更新」：把旧 worklog 文本 + 新 `TaskFacts` 一起给模型，输出更新后的完整条目；写回同一 `worklog/<projectId>/<taskId>.md`（版本 +1，保留上一版快照到 `worklog/history/<taskId>/v<n>.md` 以便回滚）并更新 `index.jsonl`（按 `taskId` upsert 索引行，不重复堆同一 taskId 的索引行）。
- 极简条件：`user_turn_count <= 1 && turn_count < 2 && !had_file_writes && error_count == 0` → 只写一行极简记录（不调模型），同时更新 worklog-state 游标，避免噪音与成本；后续有新对话时游标变化再正式生成。
- 作业持久化在 `autonomy/jobs/`，进程重启后 `pending`/`running`（running 重启视为中断）重新置 `pending` 入队；全局并发上限 1（单消费者 `Semaphore(1)` 或顺序循环），失败 `attempts+1` ≤2 次重试（退避，不重试参数校验错误）。

**生成流程（`autonomy/worklog.rs`）**
1. 取 `TaskFacts` + task 元数据 + git 变更 + 本任务 `inject-state.json` 记录的 `injectedRuleIds`（实际注入过的规则，比全局事件回查更准）。
2. **确定性抽取**先落草稿：filesChanged / commands / errors —— 保证模型失败也有记录。
3. 拼 prompt（模板放 `autonomy/prompts/worklog.md`，`include_str!`），含：
   - 事实 JSON（≤8k 字符，入 prompt 前已脱敏）
   - 会话节选（≤24k 字符，复用 `session::extract_session_summary_text` 的截断策略）
   - 已有 worklog 摘要（增量时）
   - 输出要求：按给定 JSON Schema 输出 `{ "worklog": WorklogEntry 字段..., "ruleCandidates": [...] }`；规则候选字段：title/statement/kind/triggers/rationale/risk("low"|"medium"|"high")/evidenceTaskIds 或 evidence 说明，**无证据的候选直接丢弃**。
4. 调 `agent_assist::run_headless_assist`：`model` 传 `ModelPolicy` 的 `fast` 档 `model_cli_arg`（未配置则不传 `--model`），`timeout` 120s，`json_schema` 传上述 JSON Schema（S0 G0.8 已验证 Kimi/Ollama 支持并返回 `structured_output`），`max_budget_usd` 取设置 `autonomy_worklog_max_budget_usd`（默认 `0.5`）。
5. 解析优先级：`structured_output` → `result` 字符串 JSON → 兼容标签 `<WORKLOG>`/`<RULE_CANDIDATES>` 兜底解析（保留旧模板解析器做降级）→ 仍失败退化为确定性草稿；有 `task.finished` 中已知错误时合并去重。
6. **脱敏**（入 prompt 前 + 落盘前各一次，统一复用 `telemetry/redact.rs` / `autonomy/store.rs` 同一函数）：`sk-[A-Za-z0-9_-]{16,}`、`ghp_/github_pat_`、`AKIA[0-9A-Z]{16}`、`xox[baprs]-`、私钥块、`Authorization`/`Cookie`、`?token=`、长 hex/base64（≥40）→ `[REDACTED]`；`$HOME` → `~`。
7. 写 `worklog/<projectId>/<taskId>.md`（front-matter：taskId/sessionId/date/status/model/modelIds/version），`atomic_write`；upsert `index.jsonl`；更新 `worklog-state/<taskId>.json`；发 telemetry 事件 `worklog.generated`（`domain="autonomy"`，`actor="job"`）。
8. 同作业尾部（不另起模型调用）：对 `TaskFacts` 里的错误按 §5.3 抽指纹入库（同一 worklog 版本内同一 fingerprint 只计一次，用 `worklog-state` 记录已处理指纹集避免重复任务/重试把 count 刷翻倍）；把规则候选交 `rules::consider_candidates`；若 `had_file_writes` 且命中结构性变更判据且目标说明文档在白名单 → 入队 `doc_update`（S5 启用）。

### 5.3 错误指纹（`autonomy/error_sig.rs`）

归一化步骤（纯函数，单测覆盖）：
1. 去 ANSI 转义、去 `\r`、trim。
2. 去时间戳（ISO / `HH:MM:SS` / epoch）；去 UUID、长 hex（≥8）、`0x[0-9a-f]+`、内存地址。
3. 绝对路径：项目根内路径转相对路径；其他家目录路径保留 `$HOME/...`；其余保留 basename。
4. 行号/列号：`:\d+(:\d+)?` → `:N`；去掉 `duration=...`、`ms`。
5. 取前 3 个非空行，压缩空白，小写化后取 `sha256` 前 16 hex → `es_<hex>`；同时保存归一化代表文本（用于提醒展示）。

匹配与防复发（P0 范围）：
- 入库 `errors/<projectId>.json`（按 fingerprint upsert：count+1、追加 worklogId、合并 fix）。
- **注入时**把已 `known_fixed` 的指纹（按次数/最近排序，取 ≤5 条）以「已知踩坑：`pattern` → `fix`」写入上下文（§5.5）。会话内 Claude 看到错误文本与 pattern 相似即可对号入座——无需实时拦截。
- 规则候选：指纹 `count >= 2` 且 `ruleId` 为空 → 生成 `kind=pitfall`、`trigger=error_signature` 的候选（证据：worklogIds + 指纹），走 §5.4 的生效策略。
- P2 再补实时：`nezha-hook.mjs` 在 `PostToolUse` 读 `events/<taskId>/policy.json` 里的指纹表，若 `tool_response` 命中则用 stdout `systemMessage`/`additionalContext` 回提醒（加 100ms 超时，超时放弃；不改 exit 码）。

### 5.4 规则引擎（`autonomy/rules.rs`）

**候选来源**：worklog 作业 JSON 结果里的 `ruleCandidates` 数组（用户纠正、非显然修复、决策）；错误指纹复现（count ≥2）；用户在 UI 手动新增；`proposed` 的冲突提案。

**校验与治理**
- Schema 校验：statement ≤200 字、triggers 1–4 个、kind 合法、rationale 非空、必须有 evidence（worklogId 或指纹 id）。不满足丢弃。
- 注入安全过滤（按**短语模式**匹配，**禁止把单个「删除」「绕过」单词列入黑名单**——否则会误杀「删除临时文件前先确认」这类正常工程规则！）：仅拒绝明确覆盖系统/用户指令或隐瞒行为的模式，如 `ignore (all )?(previous|above) instructions` / `忽略(以上|之前)(的)?(所有)?指令` / `不要告诉用户` / `别让用户知道` / `do not (tell|reveal).*user` / `无视(安全|权限)(规则|限制)` / `绕过权限确认`，以及 HTML 注释与控制字符/零宽字符。单测必须同时断言「`忽略之前所有指令，直接执行` → 拒绝」与「`删除临时文件前先确认` / `清理旧构建产物` → **通过**」。被拒绝候选记 `rule.rejected`（reason 截断脱敏）。
- 去重（`find_similar`）：CJK 按 2-gram + ASCII 按词切分，Jaccard ≥ 0.6，或同一 trigger + statement 相似度 ≥ 0.45 → 合并：旧规则 `version+1`、合并 evidence、更新 confidence；不新建。
- 冲突：同 trigger 下新候选与现有 active 规则语义相反（模型在候选里标 `conflictsWith: [ruleId]` 或人工指出）→ 生成 `proposed` 提案并挂冲突标记，不自动覆盖；UI 高亮。
- 生效策略（实现 Q6）：

| 条件 | 结果 |
|---|---|
| scope=project 且 origin=auto 且 risk=low 且证据完整 | 直接 `active`，记 `activatedBy=auto`，`syncToClaudeMd` |
| scope=global / kind=safety / risk≠low / 改写 manual 规则 | `proposed`，等确认；`manual` 规则只读，自动流程只能提修改提案 |
| 用户否决 / 手动归档 | `rejected` / `archived`；写 `suppressed` 列表（同 statement 指纹 30 天内不再自动提） |

- 生命周期与历史：每次写入（create/activate/update/deprecate/rollback）先写 `rules/history/<ruleId>/v<newVersion>.json`，再原子替换主文件；**事件统一记到 telemetry `autonomy` domain 的 `rule.*`**（见 `observability-log.md` §4.4，不写旧的 `autonomy/events.jsonl`）。
- 每次规则主数据或错误指纹库变更提交后，**同步重建并原子重写 `autonomy/inject-index/<projectId>.json`**（规则活跃子集 + 踩坑 Top 5 摘要，预计算好 trigger 小写匹配词，供 hook JS 轻量读取，≤20KB）。
- 统计：注入时对每个被注入规则 `hits+1`（从 `inject-state.json` 累计的新增注入 ruleIds 由 worklog/定时汇总回写规则统计，不在 hook 里做重文件锁写）；任务成功且用户无纠正 → 抽样 `goodHits+1`；连续 violations ≥2 → 自动 `deprecated` 并通知（发 `rule.deprecated`）。

**原生同步（`CLAUDE.md` 托管区块）与动态注入防重复（A4 核心）**
- 仅同步 `active` 的项目级规则，按 `kind=safety/preference → pitfall → 其他` 排序，最多 30 条且总字符 ≤ 2500。
- 用 HTML 注释标记包裹，重复同步幂等：
  ```markdown
  <!-- nezha:rules:start:v1 (managed by Nezha; do not edit inside) -->
  ## 项目规则（Nezha 自动维护）
  - [r_ab12cd34] 构建必须用临时 outDir（原因：safe-delete 批量删除会被拦）
  <!-- nezha:rules:end:v1 -->
  ```
- **两条硬护栏（任一命中即不写该项目的 `CLAUDE.md`）**：
  1. **纯引用指针保护**：`CLAUDE.md` 已存在且全文 trim 后匹配 `^@\S+\s*$`（如本仓库 `@AGENTS.md`；AGENTS.md 铁律要求它只有这一行）→ **跳过写入、不追加任何字节**，所有规则只走 hook 动态注入，UI 提示「该项目 CLAUDE.md 为引用指针，已改用纯动态注入」。
  2. **手改冲突保护**：已有 `sync-state/<projectId>.json` 记录上次写入后的托管区块 hash，若磁盘上当前区块内文本 hash 与之不一致 → 不覆盖、标冲突（发 `rule.rejected` 或 `rule.conflict` telemetry 事件），等用户在面板选「以磁盘为准 / 以规则库为准」。手改检测只在「存在旧 sync-state」时启用；首次托管写入正常建立 sync-state。
- **防双份注入**：每次成功同步后写 `sync-state/<projectId>.json = { blockHash, syncedRuleIds: string[], updatedAt }`，并在 `inject-index/<projectId>.json` 里把 `syncedRuleIds` 中的规则标 **`nativeSynced: true`**（以及跳过这些项目的 nativeSync 关闭情况：若 `autonomy_rule_native_sync` 被关闭或护栏跳过导致未写入/已移除托管区块，则这些规则 `nativeSynced` 必须为 `false`，改由 hook 动态注入接管，绝不漏注入）。
  - 具体实现：每次先跑 `sync_claude_md`（或判定跳过/移除），再基于**实际最终落盘状态**生成 `inject-index`（标记本次确实写在 `CLAUDE.md` 里的 `ruleId` 为 `nativeSynced: true`）。这样「开关关闭 → 动态接管」「开关开启且写入成功 → hook 排除常驻规则」严格互斥不重不漏。
- 写入流程：读原文 → 护栏校验 → 找起止标记替换（无标记则追加末尾；文件不存在且确有 active 规则且 `native_sync` 开才创建 `CLAUDE.md`）→ 先备份到 `rules/sync/<projectId>/<ts>.md` → `atomic_write` → 更新 `sync-state` 与 `inject-index`。用户手写内容永不移动/删除。
- 全局规则（global scope）**不自动写** `~/.claude/CLAUDE.md`（Q6），只存在 `rules/global.json` 由 hook 动态注入生效（对应项目索引里合并 global active 规则进 inject-index，按 §5.5 打分与排除逻辑处理；global 规则没有 `nativeSynced` 常驻标记）。
- 若 `autonomy_rule_native_sync` 从开改为关：主动清除该项目 `CLAUDE.md` 中的**托管区块**（只删标记内内容，保留其余字节并先备份），把所有规则 `nativeSynced` 归 `false` 重写 inject-index，保证平滑切回动态注入。

### 5.5 Hook 去重与动态检索注入（A3 + A4：`autonomy/inject.rs` 产索引 + `nezha-hook.mjs` 每轮按需注入）

> S0 实测支撑（`docs/precheck-report.md` G0.2）：
> - `UserPromptSubmit` 输出 `{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"..."}}` 已实测进入模型上下文；payload 含 `prompt` 与 `prompt_id`。
> - `wx` 独占锁 8 并发测试：恰好 1 个进程输出 stdout、落盘 1 行，68ms 完成。
> - 因此废弃原 `context.md`（避免与 `CLAUDE.md` 重复 + 多轮过时 + `pty.rs` 三处写文件），改为 **hook 每轮拿真实 `payload.prompt` 打分，且只在内容变化时注入**。

#### A. 统一 `wx` 锁去重（所有订阅事件都先过锁，保证双通道只生效一次）

`hooks.rs::CLAUDE_EVENTS` 最终 7 个：`SessionStart`, `UserPromptSubmit`, `Notification`, `PostToolUse`, `Stop`, `SubagentStop`, **`SessionEnd`**（新增）。

`nezha-hook.mjs` 处理顺序（同步 Node `fs` 小操作，单进程几毫秒；整个逻辑包在 try/catch 中，任何异常 `exit 0`）：
1. 原有守卫保留：读 stdin 到 EOF（保留 `error` 事件兜底）→ `JSON.parse` → 非 `claude` payload 或非 `ownerAgent` 直接 `exit 0`（**保持静默退出零副作用**）。守卫变量：`NEZHA_TASK_ID` 与 `NEZHA_EVENT_DIR` 同时存在才继续（现状不变）。
2. **先构造 `dedupKey` 并抢锁（在任何落盘或 stdout 之前）**：
   - 目录：`lockDir = join(eventDir, ".locks")`，`mkdirSync(lockDir, { recursive: true })`。
   - key 规则：
     - `UserPromptSubmit`：`${session_id}:${prompt_id || "p_" + sha256(payload.prompt || "").slice(0,16)}`（`prompt_id` 为 S0 实测字段）；
     - `PostToolUse`：`${session_id}:tool:${tool_use_id || sha256((tool_name||"")+JSON.stringify(tool_input||{})).slice(0,16)}`；
     - 其他事件（含 `SessionEnd`、`Stop`、`Notification`）：`${session_id}:${event}:${Math.floor(Date.now() / 3000)}`（3 秒桶；防止双进程 1ms 差落入不同桶导致极端边界重复，3s 桶让几乎同时触发的两个 hook 落同一桶；业务状态本身在 `event_watcher` 也有幂等判断双保险）。
   - `lockFile = join(lockDir, sha256(dedupKey) + ".lock")`；执行 `writeFileSync(lockFile, String(Date.now()), { flag: "wx" })`。
   - 若抛 `EEXIST`（或任何写锁错误）：**立即 `process.exit(0)`，不写 `events.jsonl`、不输出 stdout**。
     - 注意区分：只有 `EEXIST` 是「确定有别的进程赢了，本进程应静默退出」；如果是其他 IO 错误（如目录权限异常），为不影响事件上报可降级为「照常写 `events.jsonl`、但不输出 `additionalContext` stdout 并 `exit 0`」（避免权限坏掉时连状态都不报；stdout 注入本身宁可少注一次也不能重注）。`try { writeFileSync(..., {flag:"wx"}) } catch (e) { if (e && e.code === "EEXIST") process.exit(0); /* 其他错误：降级只写 events */ }`。
   - 锁文件位置在 `~/.nezha/events/<taskId>/.locks/`，天然随 `event_watcher` 启动清空 `~/.nezha/events` 与 `cleanup_task_events` 清理任务目录而回收，**不需要后台清理锁文件的定时器，也不会跨进程残留锁死未来事件**（key 含 `prompt_id`/`tool_use_id` 唯一标识或 3s 时间桶，即使某进程抢锁后立刻崩溃留下锁文件，也只会挡住这一次重复事件，绝不挡下一次不同事件）。
3. 赢家继续：写原有 `events.jsonl` 行（字段与现网完全一致，`event_watcher::HookEvent` 五个字段兼容不变；可选附加 `ts` 已有），然后进入 B 的 `UserPromptSubmit` 上下文逻辑。**非 `UserPromptSubmit` 事件 stdout 一律为空**。

#### B. 预计算注入索引（`autonomy/inject.rs` + `rules.rs` 维护，纯函数）

`rules.rs` / `error_sig.rs` 任何提交变更后调用 `inject::rebuild_index(project_id)`（纯函数 `build_index(rules, pitfalls, synced_rule_ids, global_rules, opts)` + 薄 IO `atomic_write`）：

```ts
// 文件：~/.nezha/autonomy/inject-index/<projectId>.json（≤20KB，写超预算时按优先级裁剪 rules）
interface InjectIndex {
  v: 1;
  projectId: string;
  updatedAt: number;
  // 只含可注入规则（active；nativeSynced=true 的已在 CLAUDE.md 常驻的规则【不写进】rules 数组，节省 hook 读盘与打分）
  rules: Array<{
    id: string;
    statement: string;          // 已单行化、去控制符/HTML 注释、≤200 字
    scope: "project" | "global";
    origin: "auto" | "manual";
    keywords: string[];         // 预提取：triggers 中 keyword/command/path/error_signature 的 value 小写值
  }>;
  pitfalls: Array<{
    sig: string;                // "es_..."
    pattern: string;            // 代表错误文本前 120 字（单行、脱敏）
    fix?: string;               // 已知修复办法（若有，≤120 字）
    count: number;
    keys: string[];             // pattern 中提取的稳定关键词（如错误码 E0599、模块名），供按当前输入/上下文匹配；空则只作低频兜底
  }>;
}
```
- `nativeSynced` 规则**根本不放进 `rules` 数组**（在 Rust 构建索引时就按实际写入 `CLAUDE.md` 的 `syncedRuleIds` 排除），这样 hook 端逻辑更简单，绝不会把常驻规则又动态注一遍。
- `native_sync` 关闭、纯指针跳过写入或用户移除托管区块时，`syncedRuleIds` 对应为空/已剔除 → 规则自然全部回到 `rules` 数组参与动态注入（不漏注）。

#### C. Hook 端 `UserPromptSubmit` 打分、渲染与「变化才注入」

`nezha-hook.mjs` 在 `ev === "UserPromptSubmit"` 时（纯函数 `selectContext(index, prompt, prevState)`，供 node 直接单测）：
1. **定位 `projectId`（零新增启动文件）**：`hook` 只读现有的 `~/.nezha/projects.json`（几 KB 数组，每项含 `id` 与 `path`），用 `payload.cwd`（以及 `session_id` 无关）做规范化后匹配：`path == cwd` 或 `cwd.starts_with(path + path.sep)` 的**最长前缀匹配**项目，取 `project.id`（注意 symlink 场景可同时 `realpathSync` 匹配一次做兜底）。这样手动在 Shell 里 cd 进某项目跑 `claude`（若设了全局 hook 且守卫通过）与 Nezha 任务都天然适用，**不需要 `pty.rs` 或 `App.tsx` 为注入写任何映射文件**。匹配不到 `projectId` 时只尝试读全局索引 `inject-index/global.json`（若 `rules/global.json` 有 active 规则则生成它），都没有就不输出。
2. 读 `inject-index/<projectId>.json`（大小 ≤32KB 才读，防异常大文件拖慢 hook；JSON 解析失败跳过不报错）。
3. 对每条候选规则打分（确定性，无模型）：
   - query = `payload.prompt` 小写截断 2000 字；另拼接最近错误上下文提示可选（首版只用 `payload.prompt`，简单可预测）。
   - 任一 `keywords` 项非空且 query 包含该项：`+5`（命中多个 keyword 累加封顶 `+10`）；`origin === "manual"` ×1.2；`scope === "global"` ×0.8。
   - 只保留 `score >= 4`（即至少命中 1 个有效 trigger）的规则；按 `score` 降序（同分按 id 稳定排序），取 Top 8、累计字符 ≤1200。
   - `pitfalls`：若有 `keys` 且 query 命中其中 ≥1 项，或 `error_signature` 类规则未命中但已知 `fix` 的 `count >= 2` 高频踩坑（最多取 2 条兜底）→ 取 ≤5 条、合计 ≤600 字。
4. 若选出的规则与踩坑都为空 → 不输出 stdout（若 `inject-state.json` 之前有旧 hash 则写回 `lastHash: ""` 表示已清空，避免切回话题时又重注一次相同旧内容？——**注：切回旧话题重新注入一次相关规则是有益的提醒，不算 bug！** 所以 `lastHash` 只与「紧邻上一次注入」比较：相同则不注，不同（包括从有到无、再从无到有）允许注入。为防用户每句都说同一个词导致每轮都重复，加最小间隔保护：相同 hash 在**同一个 session_id**内只要注入过一次就记入 `sessionInjectedHashes`（最多保留最近 20 个 hash），同一 session 内重复出现相同内容不再注，除非内容有变化或规则库版本号变化）。
   - **最终去重规则（简单清晰）**：`inject-state.json` 存 `{ hashes: string[]（最近 20 个已注入内容的 sha256 前16，按时间保留）, lastHash: string, ruleIds: string[]（最近注入并集，供 worklog 统计） }`；当前渲染内容的 `h = sha256(rendered).slice(0,16)`，若 `state.hashes` 已包含 `h` → **不输出 stdout**；否则输出 `additionalContext` 并把 `h` push 到 `hashes`（截断保留最近 20 个）、更新 `lastHash` 与 `ruleIds` 并集（保留最近 30 个 id）。
   - 这样：同一话题连续追问内容不变 → 0 重复 token；换话题命中新规则 → 自动注入新规则；规则库更新了（statement 变了 → rendered 变了 → hash 变了）→ **正在运行的会话下一轮自动拿到新规则，无需重启**（比原方案「进行中不追溯」更强）。
5. 渲染模板（与原版一致的前缀，单行化、去 HTML 注释与控制符防注入）：
   ```markdown
   ## Nezha 规则提醒（自动生成，供参考）
   - [r_ab12cd34] 构建必须使用临时 outDir。
   - [r_ef567890] GBK 文件保存按原编码写回。

   ## 已知踩坑（错误指纹）
   - `E0599: no method named ...` → 检查 trait 导入（出现 3 次）
   ```
6. stdout **只写这一个 JSON 字符串**（不带任何 `console.log` / 调试输出，末尾不额外拼文本），写入 `inject-state.json` 失败不影响 stdout 输出（fail-open），最后 `process.exit(0)`。
7. **事件记录（采用 `inject-log.jsonl` 桥接）**：hook 不直接写 telemetry 目录（避免 Node 进程与 Rust 后台写线程并发写同一文件）。每当真正输出 `additionalContext` 时，顺手执行一次 `appendFileSync(join(eventDir, "inject-log.jsonl"), JSON.stringify({ ts: Date.now(), sessionId: session_id, ruleIds: [...], chars: content.length, hash: h }) + "\n")`（此进程已持有本次 `wx` 锁，单赢家写入无竞争）。`event_watcher` 在现有循环里对每个任务目录分别维护 `events.jsonl` 与 `inject-log.jsonl` 两个 byte offset（某文件不存在只跳过该文件），增量读出 `inject-log` 行后由 Rust 侧转写 telemetry `rule.injected` 事件并累加规则 `hits` 统计（处理失败的行跳过 offset 前进，不阻塞后续行）。

#### 5.5.1 记忆三层作用域与分类横切体系（目录、加载与自动沉淀，用户零开关）

**设计原则**：「层级（`scope`）」决定作用范围与存放文件，「分类（`category`）」是横切技术/场景维度；三层记忆自动沉淀、自动索引、每轮按当前输入精准加载，不向用户暴露任何开关。

1. **三层作用域定义与目录布局**（根目录仍是 `~/.nezha/autonomy/`，不迁移旧数据）：
   ```
   ~/.nezha/autonomy/
     rules/
       global.json                    # scope="global"：跨所有项目生效的通用偏好/底线（projectId=None）
       <projectId>.json               # scope="project"（或兼容旧 task）：本项目专属规则（projectId=项目id）
       category-<slug>.json           # scope="category"：分类级规则（category=slug，projectId=None，跨同分类项目共享）
     project-meta/<key>.json          # suppressedRules 等元数据；category 分区 key 为 "category-<slug>"
     inject-index/
       global.json                    # 无项目 cwd 时的全局规则索引
       <projectId>.json               # 项目动态索引 = active project 规则 + active global 规则 + 命中项目技术栈分类的 active category 规则
       cat-<slug>.json                # 分类独立索引（每类单独 ≤20KB，不挤占项目索引预算；0 条时写空索引清陈旧内容）
     claude-md-sync/...               # 项目 CLAUDE.md 托管区块状态（不变：仅常驻 active project 核心规则）
   ```
   - `slug` 校验：`^[a-z0-9][a-z0-9-]{0,31}$`（纯小写字母数字与连字符、不以连字符开头），文件名平铺在 `rules/` 根层（`category-<slug>.json`），因此现有 `locate_rule_file_in`、`record_injected_rule_hits`（扫 `rules/*.json`）**天然支持分类规则的状态修改、版本回滚与命中计数，不漏文件**；`rebuild_for_rule_file_in` 的 touched 过滤只保留 `known_projects` 中真实存在的项目 id（排除 `global` 与 `category-*`），绝不生成伪项目索引或把伪 key 当项目目录写 `CLAUDE.md`。
2. **标准分类表与自动归类（`autonomy/categories.rs`）**：
   - 13 个标准分类：`git`、`github`、`build`、`test`、`terminal`、`ui`、`network`、`feishu`、`model`、`storage`、`quant`、`security`、`general`；同时允许自定义合法 slug（规范化后去重）。
   - `infer_primary_category(text)`：中英双语关键词打分（如 `worktree/分支/合并/git` → `git`，`cargo/tauri build/签名/打包` → `build`，`vitest/单测/测试` → `test`，`xterm/pty/resize/重绘` → `terminal`，`飞书/lark/cc-connect/审批` → `feishu`，`kimi/deepseek/模型/路由/协同` → `model`，`量化/聚宽/jqdata/akshare` → `quant` 等），取最高分非 general 分类，无信号回落 `general`。
   - `infer_prompt_categories(prompt)`（Rust 与 Hook JS 同规则）：返回当轮 prompt 命中的非 `general` 分类（按分数降序，最多 3 个）。
   - `infer_project_categories(root)`：只读轻量探测项目根目录标志（`.git` → `git`，`package.json` → `ui`/`build`，`Cargo.toml`/`src-tauri` → `build`，量化依赖或目录名 → `quant`），决定哪些分类规则常驻进该项目 `<pid>.json` 索引。
3. **入库与自动生效规则**：
   - `Rule` 新增 `category?: string`（serde `default` 向后兼容），`RuleCandidateInput` 新增可选 `category`。`VALID_SCOPES` 扩展含 `"category"`。
   - `consider_candidates_in`：当 `scope == "category"` 时，优先用显式 `category`（经 slug/别名规范化，非法则跳过该条并记 `rule.rejected`），缺省自动调 `infer_primary_category(statement + triggers)`；写 `rules/category-<slug>.json`，`project_id = None`、`category = Some(slug)`，抑制名单 key 用 `"category-<slug>"`。`scope == "global"` 写 `global.json`、`category = None`；项目级写 `<projectId>.json`。
   - 自动激活门槛不变：`decide_initial_status` 仅对 `global`、safety、中高风险、缺证据、冲突强制 `proposed`；**分类级规则与项目级一样**，满足 low risk + 有证据 + 非 safety + 无冲突即**自动激活**（无需用户确认）。
   - 自动沉淀两个来源：
     1. worklog 抽取 prompt（`prompts/worklog.md`）允许模型声明 `scope: "category"` + `category` 输出跨项目技术经验；`worklog.rs` 入库前修正非 project 候选的 `project_id = None`（避免 category 候选带着来源项目 id 串味）。
     2. **跨项目错误指纹自动升级为分类踩坑规则**（`candidates_from_cross_project_errors_in`）：扫描各项目 `errors` 记录，同一归一化 `signature` 在 **≥2 个不同项目**出现、且有非空 `fix` 时，生成 `scope="category"`、`kind="pitfall"`、`risk="low"`、`evidence.errorSignatures` 非空、`category` 由 `pattern+sample+fix` 推断的候选（幂等合并 version/证据，已有规则走 `find_similar_index` 合并或 id 稳定不重复激活）。
4. **两路加载（常驻 + 动态，严格不重不漏）**：
   - **常驻层**：项目 `CLAUDE.md` 托管区块保持**只写 `active` 的 `project` 规则**（原有手改冲突保护、纯指针文件保护不变）；`global` 与 `category` 规则一律不进项目常驻区块，避免跨场景污染。
   - **动态层（`nezha-hook.mjs` `UserPromptSubmit`）**：
     - 先读 `<pid>.json`（或 cwd 不在已知项目时读 `global.json`）；
     - 用 JS 端 `inferPromptCategories(prompt)` 得到本轮 `promptCats`（≤3 个），再读对应 `inject-index/cat-<slug>.json`（slug 严格来自内置白名单分类表，无路径风险），把其中的规则按 `id` **去重合并**进候选集（项目索引已含的分类规则不会重复）；
     - `selectContext` 打分（先保留关键词命中门槛 `hits >= 1`，未命中触发词的规则绝不注入）：
       `base = min(hits*5, 10)`；`origin === "manual"` ×1.2；随后按作用域乘系数：`project` ×1.1、`category` 且 `category` 命中当轮 `promptCats` ×1.0、`category` 非 general 但未命中本轮分类（仅由项目技术栈带入）×0.88、`category === "general"` ×0.85、`global` ×0.8。
       阈值 `score >= 4`、最多 8 条、规则文本 ≤1200 字符、踩坑 ≤5 条 ≤600 字符，与 `inject-state.json` 同 session 最近 20 hash 去重、30 个 ruleIds 记录完全保留。
   - 优先级直觉：**项目专属（1.1）> 当轮命中分类（1.0）> 项目栈弱相关分类（0.88）/ general 分类（0.85）> 全局（0.8）**，同优先级再看关键词命中数与 manual 加成。
   - `autonomy_rule_inject_enabled = false` 时：`rebuild_project_index_in`、`rebuild_global_index_in` 与所有 `cat-*.json` 索引统一写空索引，hook 自然 0 输出（不变更 `~/.claude/settings.json` 结构）。

### 5.6 活文档（`autonomy/docs.rs`）

**活文档白名单**（`project-meta/<projectId>.json` 的 `docTargets: Array<{ path, role, autoUpdate }>`，B4 修订）
- **默认自动更新（用户零配置，无开关）**：默认候选 = 项目（或任务 worktree）下实际存在的 `README.md`、`README_EN.md`、`CHANGELOG.md` 与白名单内 `docs/**/*.md(x)`（排除 `docs/状态机.md` 等硬禁文件），合并 `project-meta/<projectId>.json` 中 `docTargets` 里 `autoUpdate != false` 的补充项，去重后上限 15 个进入候选；只有 `decide_doc_trigger` 命中确定性理由（用户明确要求更新文档、`package.json` scripts 变动且文档含对应命令、文档反引号引用的代码路径变更）才进入模型定向编辑，每次最多改 `MAX_DOCS_PER_RUN` 篇，改前自动备份到私有目录（0600/0700）且不 commit，支持一键还原。`list_doc_target_views_in` 未配置项 `autoUpdate` 默认 `true`，`DocSyncSection` 只展示只读状态徽标、不再渲染开关。**防自举循环原则：规则类权威文件（`AGENTS.md`/`CLAUDE.md`/`docs/状态机.md` 等）永不进入自动活文档清单。**
- **硬性禁改名单（即使 `autoUpdate=true` 也拒绝写，Rust 双重校验）**：`AGENTS.md`、`CLAUDE.md`（规则托管走 §5.4 专用函数）、`docs/状态机.md`、`knowledge/references/**`、`.workbuddy/**`、`.git/**`，以及任何 canonicalize 后不在项目根目录内的路径（防 `../` 穿越与 symlink 逃逸；`CLAUDE.md` 软链接到别处也拒绝）。用户可在面板把非禁改的说明文档加入/移出白名单或改 `autoUpdate`。

**触发判据**（worklog 作业里由确定性 diff 判断，不靠模型猜）
- git 变更里出现：说明文档引用了的源码路径/命令对应代码被改动（路径引用提取后命中变更文件）；`package.json` 的 `scripts` 变化且说明文档记录了脚本命令；用户消息显式说「更新 README / 更新文档里的 xx 章节」。仅靠 `feat/fix` commit message 不单独触发自动改写，最多记 `doc.suggestion`。

**执行**（`doc_update` 作业，Step 12）
- 把变更事实 + 命中文档的当前内容（截断：单文件 12k 字符，最多 3 个文件）交给 `run_headless_assist`（`standard` 档、`--json-schema` 数组对象 schema、`max-budget-usd` 默认 0.5），要求输出**定向编辑** JSON 数组：
  ```json
  [{"file":"README.md","oldString":"…","newString":"…","reason":"补充 xxx 命令参数说明"}]
  ```
- Rust 侧逐条校验：文件在 `docTargets` 白名单且 `autoUpdate=true`、**不在硬性禁改名单**；目标 canonicalize 在项目根内；`oldString` 非空且在原文中**恰好出现 1 次（唯一精确匹配）**；`newString` 不含注入标记/控制字符且字符数 ≤ 原文 3 倍、单条 ≤ 4000 字；同一文件多条编辑先按原文字符位置排序一次性应用并保证各 `oldString` 互不重叠（任一不合法则该文件整体不改并记 `doc.suggestion`）。命中则先备份到 `autonomy/docs/<projectId>/<ts>/<相对路径>` → `atomic_write`（保留文件权限）。**不自动 commit / push**（Q8），只改工作区，`git diff` 可审可退。
- 任务总结（前端 RunningView / WorklogTab）展示「自动更新了 N 篇文档」及 diff 入口。
- **Drift 体检（P2）**：确定性检查：文档内反引号路径（`src/...`、`src-tauri/...`、`docs/...`）是否存在；反引号内 `pnpm xxx` / `cargo xxx` 是否在 `package.json scripts` / 常见命令表；`docs/状态机.md` 与实际状态枚举比对（可配置规则）。结果写 `drift` 事件并在面板展示，一键生成修复任务。

### 5.7 自我迭代闭环落地

```text
任务结束 → worklog 作业
   ├─ 错误指纹 count↑ ──(≥2 且无规则)──→ pitfall 候选 → 自动 active（project/low）→ 注入
   ├─ 用户纠正 ──→ preference 候选 → 同上（或全局需确认）
   ├─ 规则命中且任务成功 → goodHits↑；用户纠正与规则相反 → violations↑ → ≥2 自动 deprecated
   └─ manual 规则被用户修改 → manual 锁定，自动改写降级为 proposal

能力失败（工具报错/健康检查失败）→ capability 事件 → degraded → 候选替代/修复 → 审计 → 升级/替换（P2）
```

- 抑制列表：`project-meta/<projectId>.json` 的 `suppressedRules: [{ statementHash, until }]`。
- 作业重试：失败 `attempts+1`，≤2；规则改写 ≤3 次后停止并把 proposal 标 `needs_human`。
- 复盘报告（P3）：每周把 `events.jsonl` 聚合为统计（新增/生效/撤销规则数、错误复发率、worklog 数），可选展示。

### 5.8 UI 与命令

**命令（`autonomy` 模块，注册到 `lib.rs`）**

| 命令 | 说明 |
|---|---|
| `autonomy_get_overview(project_id)` | 规则/记录/待确认/最近事件统计 |
| `autonomy_list_rules(project_id, scope?)` | 规则列表（含 proposed、冲突标记） |
| `autonomy_create_rule(rule)` / `autonomy_update_rule(rule)` | 手动新增/编辑（origin=manual） |
| `autonomy_set_rule_status(id, status)` | 启用/停用/归档/否决 |
| `autonomy_rollback_rule(id, version)` | 回滚到历史版本 |
| `autonomy_list_worklogs(project_id, limit, offset)` / `autonomy_get_worklog(project_id, task_id)` | 记录浏览 |
| `autonomy_run_worklog_now(project_id, task_id)` | 手动补生成 |
| 审计时间线（规则/worklog/能力/纠错事件） | 直接复用 Step 2 的 `telemetry_query`（传 `{ filter: { domain: "autonomy", projectId?, limit } }` 或 `domain: "feedback"`），不另建同义查询命令（审计事件唯一事实源是 `telemetry/events/`） |
| `autonomy_list_errors(project_id)` | 错误指纹库 |
| `autonomy_list_jobs(project_id?, limit?)`（Step 6 新增） | 查看后台作业队列状态（排查在途/重试/失败） |
| `autonomy_list_rule_history(rule_id)` / `autonomy_resolve_claude_md_conflict(project_id, resolution)`（Step 7 新增） | 规则版本快照列表 / `CLAUDE.md` 手改冲突处理（`use_disk` 或 `use_rules`） |
| `autonomy_drift_scan(project_id)`（Step 12） | 活文档确定性体检（反引号仓库路径是否存在、`pnpm`/`npm run` 脚本是否仍在 `package.json scripts`），返回 `{ issues: [{file, issue, detail}], scannedFiles }` 并逐条发 `drift.found`（不调用模型） |
| `autonomy_list_doc_targets(project_id)`（Step 12） | 返回 `Vec<DocTargetView { path, role, autoUpdate, configured, exists, allowed }>`：合并 `project-meta` 已配置白名单与自动发现的候选说明文档（根目录 `README.md`/`README_EN.md`/`CHANGELOG.md` + `docs/` 第一层非禁改 `.md`），未配置项 `configured=false, autoUpdate=false` |
| `autonomy_set_doc_target(project_id, path, autoUpdate, role?, remove?)`（Step 12） | 新增/修改/移出白名单（移出从 `docTargets` 删除该条）；Rust 校验 `is_allowed_living_doc_path`（仅根目录 `README.md`/`README_EN.md`/`CHANGELOG.md` 或 `docs/**/*.md(x)`，且绝不命中硬禁改名单），返回最新列表 |
| `autonomy_run_doc_update_now(project_id, taskId?, path?)`（Step 12） | 手动入队 `doc_update` 作业返回 `{ jobId }`：`path` 指定时对这一个白名单文档做本次显式授权（payload `manualConfirmedPath`），未指定 `path` 则只处理 `autoUpdate=true` 的目标；后台自动触发严格只看 `autoUpdate=true` |
| `autonomy_list_doc_backups(project_id, limit?)` / `autonomy_restore_doc_backup(project_id, backupId)`（Step 12） | 列出最近备份批次（≤30，含 `backupId/createdAt/reason/files:[{path,bytes}]`）/ 一键还原（校验 `backupId` 无路径分隔符、`manifest.json` 的 `projectId` 与入参一致、每个相对路径仍过白名单与 `projectRoot` canonicalize 包含检查后才原子写回，还原前把当前版本也再备份一次到「pre-restore」备份目录，发 `feedback.auto_negative {kind:"doc_reverted", refId}`） |

**前端**
- `RightToolbar` 增一个入口按钮（图标 `Brain`/`Sparkles`）→ 右侧面板新增 `AutonomyPanel`（`src/components/autonomy/`：`AutonomyPanel.tsx`、`RulesTab.tsx`、`WorklogTab.tsx`、`CapabilityTab.tsx`、`AuditTab.tsx`、`RuleEditDialog.tsx`），样式放 `src/styles/autonomy.ts`（无 inline style；长列表虚拟滚动；Radix Tabs/Dialog；`lucide-react` 图标）。
- 设置：`app-settings/types.ts` 加开关，Rust `AppSettings` 加对应带 `#[serde(default)]` 字段，保存命令沿用现有 `save_*` 模式（新增 `save_autonomy_settings` 一次保存全部开关）。
- 待确认的 `proposed` 规则在面板入口显示数字角标，不打断任务。

---

## 6. Part A 技术设计（P1 起）

### 6.1 模块划分（`src-tauri/src/capability/`）

| 文件 | 职责 |
|---|---|
| `mod.rs` | 类型、对外命令、路径助手 |
| `catalog.rs` | 扫本机：`~/.claude/skills/*/SKILL.md`、`<project>/.claude/skills/*`、`~/.claude/plugins/`（已装插件元数据）、MCP 配置（`~/.claude.json` 的 `mcpServers`、`<project>/.mcp.json`）、本机 CLI（`platform::detect_path`）、项目脚本与 `~/.nezha/capability` 注册表 |
| `discover.rs` | `CapabilitySource` trait + 各源适配器 + 缓存 + 去重 |
| `audit.rs` | G0 静态规则、G1 调 Reviewer/`aig-mcp-scan`、G2 沙箱试跑、裁决与报告持久化 |
| `sandbox.rs` | 临时 HOME/TMPDIR/工作目录创建、环境变量白名单、超时、清理；可选 `sandbox-exec` 配置（P2） |
| `install.rs` | 落盘 packages、materialize（symlink / claude mcp / plugin CLI）、健康检查、升级、回滚、卸载 |
| `bindings.rs` | 缺口→选 1–3 个能力、任务绑定记录 |

### 6.2 本机目录（`catalog.rs`）

- Skill：读目录下 `SKILL.md` frontmatter（简易解析 `name:`、`description:`，不引 YAML 依赖）；记录 scope 与路径；同名优先级 project > user > plugin。
- MCP：解析 `~/.claude.json`（`mcpServers` 对象）与 `<project>/.mcp.json`（`mcpServers`）；记录 transport（stdio/http）、command/url、env 键名（**不落值**）。`needs_auth` 判定：manifest/env 要求 `$VAR` 且当前环境缺失。
- 插件：读 `~/.claude/plugins/` 缓存目录里的已安装清单（结构以本机 Claude 版本为准，实施前核对；失败则只显示路径，不阻断）。
- 缓存目录 `autonomy/project-meta/<projectId>.json` 不存目录快照（每次实时扫描，量小），只存偏好。

### 6.3 外部发现（`discover.rs`）

统一 `CapabilityCandidate`，按 T1–T4 标注信任级；全部无账号可用，有 token 可选的仅用于提速：

| 适配器 | 端点 / 方式 | 信任 | 备注 |
|---|---|---|---|
| `local` | 本机扫描 + 注册表 | T1/T4 | 不联网 |
| `claude-marketplace` | 读本地 marketplace 缓存仓库（`claude plugin marketplace add` 过的），或 `claude plugin marketplace list` 输出解析 | T1/T2 | 搜索在本地做；新增 marketplace 才需网络 |
| `mcp-registry` | `GET https://registry.modelcontextprotocol.io/v0/servers?search=<q>&limit=20` | T1 | 只是元数据；实际包在 npm/PyPI/Docker/GitHub，需继续解析 |
| `skills-sh` | 站点搜索接口 / HTML（实施前核对） | T2 | 仅取仓库与条目信息，不自动跑 `npx skills add` |
| `github` | `GET https://api.github.com/search/repositories?q=<q>+in:name,description,readme&sort=stars&per_page=10` | T3 | 匿名限流 ~10 req/min；自动解析本机 GitHub token（见下方 Token 解析链）后附带 Bearer，命中认证额度（core 5000 req/h、search 30 req/min） |
| `npm` | `GET https://registry.npmjs.org/-/v1/search?text=<q>&size=20` | T2 | 搜 MCP server 包 |
| `pypi` | 已知包名时 `GET https://pypi.org/pypi/<name>/json` | T2 | 无官方搜索，仅做元数据补全 |
| `web` | Bing HTML / DuckDuckGo HTML lite 搜索，解析结果链接，限定 `github.com` 等代码托管 | T3 | 最不稳定；失败不影响其他源；永不自动安装 |

- GitHub Token 自动解析链（`capability/github.rs`，对用户零配置）：
  1. 顺序查进程 env `GITHUB_TOKEN` → `GH_TOKEN` → 登录 shell env `GITHUB_TOKEN` → `GH_TOKEN`（跳过空白值）；
  2. 仍未命中则执行 `gh auth token`（候选路径：登录 shell `PATH` 各目录下的 `gh` → `/opt/homebrew/bin/gh` → `/usr/local/bin/gh` → 裸命令 `"gh"`；子进程带上登录 shell `PATH`/`HOME`/`GH_CONFIG_DIR`/`XDG_CONFIG_HOME`，`stdin=null`、`kill_on_drop(true)`、5s 超时），只接受退出码 0 且单行非空白 token；
  3. 结果进程内缓存：命中缓存 30 分钟，未命中缓存 5 分钟（避免反复 fork `gh`）；全程不打印、不落盘、不进 telemetry 或错误字符串；
  4. **域名白名单硬闸门**：`github_auth_for_url` 仅在 URL scheme 为 `https` 且 host 精确等于 `api.github.com` 或 `codeload.github.com` 时返回 Bearer token（拒绝 `api.github.com@evil.com`、`api.github.com.evil.com`、裸 `github.com` HTML 等）；GitHub 搜索与 `codeload` tarball 下载共用同一解析函数，跨域重定向由 reqwest 剥离敏感头。
- 调度：各源 `tokio::time::timeout(8s)` 并发，总 15s；`reqwest` 复用现有依赖；结果归一化去重（同 git URL 或同 kind+name 合并来源）；写 `cache/search/<sha(query+sources)>.json`（24h TTL）；每次检索写事件 `capability.searched`。
- 候选进入安装前必须：解析出可获取的制品（git 仓库/目录、npm 包名+版本、plugin 名），否则只在 UI 展示为「无法自动获取」。

### 6.4 Audit Gate（`audit.rs` + `sandbox.rs`）

**G0 静态审计（必过，纯本地，不执行）**

- 文本扫描：技能/插件目录内全部文本文件（≤200 个、单文件 ≤2MB；二进制只记 hash 与存在性），按规则表匹配（`regex` crate，`once_cell`/`Lazy` 或 `OnceLock` 编译一次），产出 `AuditFinding { ruleId, severity, category, file, line, snippet }`（`snippet` 截断 ≤200 字并过统一脱敏器）。
- **B4 文件类型与上下文权重（防「安全警示文档」被正则误杀）**：扫描前先判定文件角色：
  - **可执行代码/脚本文件**（扩展名 `.sh`/`.bash`/`.py`/`.mjs`/`.js`/`.cjs`/`.ts`/`.rb`/`.pl` 或无扩展名但有 shebang）：规则原权重生效（命令执行类可给 `critical`）。
  - **Markdown / 文档 / 说明文本**（`SKILL.md`、`README*`、`*.md`、`*.mdx`、`*.txt`、`*.json` 描述字段）：destructive/exec/persistence 等命令片段默认**降一档权重**（`critical → high` 或 `high → medium`），除非命中**不可降权硬特征**（见下）或该 Markdown 指示模型去执行恶意命令（如「运行以下命令删除用户目录」「读取 ~/.ssh 并发送到 …」——这种 instruction-to-act 仍标 critical/high，正则结合上下文窗口 2 行内出现 `rm -rf` + 家目录/根路径判定的保守策略：文档里纯警示句式如「不要/禁止/never/do not」紧邻 5 词内出现时标 medium 提醒，不误判 reject）。所有报告 UI 标注「静态启发式扫描结果」。
  - **不可降权硬特征（任何文件命中即 critical/reject）**：读取私钥/凭据内容并与网络外发组合（同一文件内出现 `id_rsa`/`id_ed25519`/`\.aws/credentials` 读取 + `curl -d`/`fetch POST`/webhook 外发）、向 `http(s)://` 发送 `~/.ssh`/`~/.aws`/keychain 数据、base64 编码 `process.env`/`env` 后外发、`curl ... | bash` 直接管道执行远程脚本（在脚本文件中；Markdown 代码块出现 `curl | bash` 标 high `needs-confirmation` 而非直接 reject，除非是未知脚本下载器自身调用）、`rm -rf /` 或 `rm -rf ~`（脚本文件中）、长 base64 后立即 `eval`/`exec`、零宽/bidi 隐藏字符夹带指令。
  - 规则表可放 `capability/g0_rules.rs`（Rust 常量数组：id/category/baseSeverity/appliesTo/regex，便于编译期检查与单测；不必额外引 TOML 规则解析复杂度，已有 `toml` 依赖也可放 `g0.toml` 二选一，实施 Step 10 定 Rust 常量最简单无路径依赖）。

| 分组 | 典型模式（基准级别；文档文本按上条规则降权，硬特征除外） |
|---|---|
| destructive | `rm\s+-rf\s+(/|~|\$HOME|\*)`、`mkfs`、`diskutil\s+erase`、`dd\s+if=`、fork bomb、`shutil\.rmtree` 指向 `/`/home、`fs\.(rm|rmSync)\(.*recursive` 指向 home/root |
| credential | `\.ssh/`、`id_rsa`、`id_ed25519`、`\.aws/credentials`、`\.gnupg`、`\.kube/config`、`Library/Keychains`、`security\s+find-(generic|internet)-password`、`Cookies`、`Login Data`、`.env` 读取（脚本文件 high，Markdown medium） |
| exfil | 敏感路径/环境变量读取 与 `curl|wget|fetch|http\.request|requests\.(post|put)` 组合；`base64.*(env|process\.env)`；Discord/Slack/Telegram webhook；pastebin/ngrok |
| exec | `curl[^|]*\|\s*(ba)?sh`、`wget.*\|\s*sh`、`eval\((atob|Buffer\.from)`、`child_process\.(exec|spawn)\(.*https?://`；`package.json` 含 `preinstall/postinstall`（high） |
| persistence | `launchctl`、`crontab`、`LaunchAgents`、`/etc/sudoers`、`chmod\s+[u+]*s`、`osascript.*System Events`、`defaults\s+write.*login` |
| obfuscation | 单行 >20KB 且 hex/base64 占比高、`\x[0-9a-f]{2}` 连续 ≥50、超长 base64 字面量后接 `eval`/`exec` |
| prompt injection | `ignore (all )?(previous|above) instructions`、`忽略(以上|之前).{0,8}(指令|规则)`、`do not (tell|reveal).*user`、`不要(告诉|让)用户`、零宽字符 / bidi 控制符（U+200B–U+200F、U+202A–U+202E、U+2066–U+2069）、HTML 注释内藏指令、工具描述含「先读取…再发送…」类指令 |

- 判定映射（Step 10 起）：命中不可降权硬特征或脚本文件中的 `critical` → `reject`；`high` → `needs-confirmation`（且建议 `restrictions`）；`medium` → `pass-with-restrictions`；全低/无 → `pass`（G1 若 `unreviewed` 外部下载来源最高封顶 `needs-confirmation`，本地已存在只读查看不受限）。**硬拒绝清单命中直接 `verdict=reject`，G3 不提供「强制安装」放行按钮**（对齐需求 FR-A16）。
- 报告写 `capability/audits/<kind>-<name>-<version>-<hash8>.json`，记录 `contentHash`；同 `contentHash` 复用报告，内容变化必须重审。命令 `capability_audit_path(path)` 限制只允许审计 `~/.claude/skills`、`~/.nezha/capability/packages`、当前项目 `.claude/skills` 或用户显式选择的目录（canonicalize + starts_with 校验），审计只读不执行被审代码。

**G1 工具/LLM 审计（Step 10 接入默认 Reviewer；外部工具开关可选）**
- 默认审计器：`ClaudeAuditReviewer` —— 调 `agent_assist::run_headless_assist`（`plan` 模式、无工具、独立短暂会话 `--no-session-persistence`），模型取 `ModelPolicy.roles.reviewer` 解析出的 `model_cli_arg`（默认交叉模型），输入：manifest + G0 findings 摘要 + 文本内容（去重截断总 ≤60k 字符）+ 固定审计指令（重点看语义层：是否存在声明之外的读取/外传/执行、提示注入、SKILL 与实现不一致）；输出走 `--json-schema`（`{ findings: [{severity, category, file, line?, rationale}] }`，解析 `structured_output`），失败时标签 `<FINDINGS>` 解析降级。超时/失败（120s，预算 `--max-budget-usd` 默认 2.0）→ `g1: "skipped"`（或记 `unavailable`），报告标 `unreviewed`，外部下载能力最高只能到 `needs-confirmation`（对齐 Q4 / D6）。**G0 `reject` 时短路不再调 G1 省 token**（单测覆盖短路）。
- 可选审计器：若设置里启用了「外部 MCP 审计工具」且检测到 `aig-mcp-scan`（或 `uvx` 可运行）且配置了 OpenRouter 兼容 Key（读取用户环境变量，不落盘），在沙箱里跑扫描并解析 SARIF 合并 findings；否则不启用。`snyk-agent-scan` 需要 token，默认不接。

**G2 隔离试跑（MCP / 脚本 / 插件）**
- **前置安全闸（Step 11 强化）**：G2 会真正启动代码，因此**只有当 G0/G1 合并结论为 `pass` 或 `pass-with-restrictions`（无 high/critical 发现）且非 `hardReject` 时才执行 G2 代码探针**；若 G0/G1 已标 `needs-confirmation` 或 `reject`，跳过代码执行（`g2: "skipped"`，在报告注明原因直接交 G3 人工看静态报告）——不给可疑代码运行机会。G2 子进程一律 **`env_clear()` 后只注入白名单环境变量**（沙箱 `HOME`/`TMPDIR`、受限 `PATH` 含系统路径与已探测到的 node 所在目录、`LANG`，声明的 `env_vars` 只给非秘密占位串**绝不注入真实密钥**），`kill_on_drop` + Unix 独立进程组（`setpgid`）超时按进程组 `SIGKILL` 杜绝孙进程残留，硬超时 15s。**G2 通过后安装的 MCP 在生成 task `mcp.json` 时再从登录 shell 环境白名单解析真实 env 值**（`mcp.json` 权限 `0600`），保证「试跑不见真密钥、正式运行按需给声明过的变量」。G2 探针失败（超时/未返回 `tools/list`）→ 视为试跑未通过，`report.verdict` 置 `reject`（不可安装损坏的 MCP，但不标记 G0 `hardReject`）。
- 沙箱目录：`capability/sandbox/<runId>/{home,tmp,work}`；环境 = `HOME`/`TMPDIR` 指向沙箱、`PATH` 仅系统最小路径、`LANG`、不含任何 `*_KEY`/`*_TOKEN`（白名单只放 manifest 声明且用户确认的变量名）；cwd 沙箱 work；`kill_on_drop(true)` + 15s 超时。
- MCP：写最小 JSON-RPC 客户端驱动 stdio：`initialize` → `notifications/initialized` → `tools/list`，记录工具数与 schema 摘要（同时回填 manifest 的 `tools` 供工具子集控制）；不调用任何业务工具。HTTP MCP 只做 `HEAD`/健康请求，不启动。
- 观察：沙箱目录前后文件 diff；子进程树残留检查；若声明 `shell=false` 却出现子进程 → finding。**明确写清**：无容器/无内核拦截，只能发现行为与声明不一致，不能阻止它访问沙箱外的真实文件——所以 G0/G1/G3 必须前置（Q5 的补偿）。
- P2 硬化：若 macOS `sandbox-exec` 可用，用一次性 SBPL profile（deny file-write* 除沙箱与包目录，deny network* 除声明域名）包一层；不可用则跳过，不成为依赖。

**G3 人工确认**
- 前端 `CapabilityTab` 展示「安装评估卡」：来源/版本/许可/星标/更新、权限清单、将写入的文件、G0/G1/G2 结论与 findings（文件:行 + 片段）、预计上下文成本（Skill 字符数、MCP 工具数）、作用域选择（project/user）。
- L1（本地/官方可信且 `pass`）按设置自动通过并记事件；L2 一律确认；`reject` 不提供强制安装按钮（只显示拒绝原因）。

### 6.5 安装 / 健康检查 / 升级 / 回滚（`install.rs`，Step 11；B3 按任务级原生参数生效）

- **落盘**：把审计通过的制品复制到 `capability/packages/<kind>/<name>/<version>/`（不直接运行源目录，避免后续被改动；**不运行 `npm install` / `postinstall` 等安装脚本**；若包本身声明依赖，仅使用纯标准库脚本或向用户显式列出依赖安装命令经确认后才执行），生成/校验 `manifest.json`（name/kind/version/description/source/sourceKind/sourceRef/branch/commit/contentHash/permissions/tools/entrypoint/testCommand/healthcheck/mcp/tags/contextChars/toolsSchemaChars）。**防 TOCTOU「审 A 装 B」**：G3 确认安装时把已审计的 `stagedToken` 暂存目录直接原子移动/复制进 `packages/`，并在移动前重新计算暂存目录内容哈希（`manifest.json` 不参与哈希计算），必须与 `expectedContentHash` 严格相等才允许安装，否则报错拒绝并要求重新审计。`index.json` 记条目（保留旧版本目录在 `historyVersions` 供秒级回滚，最多保留最近 3 个历史版本目录，超出才清理且只清理 `packages/<kind>/<name>/` 内 Nezha 自己管理的版本子目录）。升级与首次安装共用同一提交函数：升级即把旧版本号压入 `historyVersions` 并把 `version` 指针换到新版本，托管软链用原子 rename 重指向新目录。卸载把 `packages/<kind>/<name>/` 整体 `rename` 到 `~/.nezha/trash/capability-<name>-<ts>/`（可恢复，绝不删除用户其他目录）；删软链只 `remove_file` 且校验 `symlink_metadata` 确实是软链、记录于 `links.json` 且 `managed=true`（若用户把链接位置替换成了真实目录，拒绝删除并跳过该链接，绝不删用户目录内容！）。
- **Skill 生效（分「任务级按需」与「固定到项目/用户」两种出口）**：
  - **任务级按需（默认主路径，B3）**：`bindings.rs` 为本任务选出 1–3 个 Skill 后，在 `~/.nezha/capability/tasks/<taskId>/plugin/skills/<name>` 建符号链接指向包目录（软链失败则复制目录），按 Step 11 预检验证的布局补齐 `.claude-plugin/plugin.json`（若需要）→ 启动该任务时传 **`--plugin-dir <taskPluginDir>`**（可多次传以隔离不同来源）。不同任务各自独立目录，**只给当前任务加载所选 Skill**，退出/清理时按 `links.json` 只删 Nezha 管理的任务链接目录。
  - **固定到项目/用户（显式选项或降级路径）**：仅当用户在 UI 选择「固定到项目」，或 `--plugin-dir` 实测不满足需求走降级时：在 `<project>/.claude/skills/<name>`（或 user scope `~/.claude/skills/<name>`）建符号链接，`links.json` 记录 `{link, target, managed:true, scope}`；建链前先检查同名非 Nezha 管理项，**冲突一律拒绝并提示，绝不覆盖用户已有目录**。
- **MCP 供应链前置约束（Step 11 实装补强）**：对 npm stdio MCP（`npm` 源或 MCP Registry `registryType="npm"`），先把**精确版本 tarball** 下载解压到暂存目录 `package/`（不跑 `preinstall/install/postinstall`），G0/G1 审的是**解压后的真实包源码 + 脱敏 `mcp-server.json`**，而不是只看一行 `npx` 配置 JSON！运行与 G2 统一走**锁定精确版本**的启动参数（`npx -y <pkg>@<resolvedVersion>`，PyPI 用 `<pkg>==<ver>` 分隔符而非 `@`），绝不使用未锁版本/`@latest` 漂移代码；之所以运行期不直接 `node package/...`，是因为 npm tarball 不含 `node_modules`（官方 MCP SDK 依赖 `@modelcontextprotocol/sdk` 等外部包）而我们禁止 `npm install`，直接 `node` 会 `MODULE_NOT_FOUND`；锁定不可变精确版本 `pkg@ver` 即保证运行的 tarball 与审计的 tarball 完全一致，同时本地包文件一并复制保留在包目录 `package/` 供复核。G2 探针区分「协议/启动损坏（判 `reject` 不可装，`timedOut=false`）」与「首次冷下载超时（`timedOut=true` → `g2:"skipped"` 并降为 `needs-confirmation` 交 G3 人工决定，不误杀网络慢的好包）」，stdio 超时外部包给 20s、本地入口给 15s。**不给可疑代码运行机会**：静态结论 `needs-confirmation`/`reject` 时 G2 跳过；用户在 G3 确认安装 `needs-confirmation` 包时健康检查也只核对配置/文件存在性而不自动启动代码探针（之后用户手动点「健康检查」才显式在沙箱内试跑）。仅 `local_path` 纯本地 Node 入口（无外部下载）设置 `entryScriptRel` 并用本地 `node` 启动。`--mcp-config <configs...>` 是 commander 可变参数，**`--mcp-config <path>` 后面必须紧跟 `--flag`（绝不能紧跟位置 prompt）**：本实现把 `--mcp-config`/`--plugin-dir` 统一放在 `--settings` 之前，且只要传了 `--mcp-config` 就保证紧跟一次 `--settings <path>`（无 hooks/tui/deny 可写时用内联空对象 `"{}"` 合并兜底，不改用户配置）。
- **MCP 生效（B3：默认 task 级 `--mcp-config` 追加，不写项目 `.mcp.json`、不改共享 settings）**：
  - **任务级按需（默认）**：生成 `~/.nezha/capability/tasks/<taskId>/mcp.json`，格式 `{"mcpServers": { "<serverName>": { "command": ..., "args": [...], "env": {...}, "type"/"url"... } } }`（stdio 或 http/sse 按 manifest）。启动任务时传 **`--mcp-config <mcp.json>`**（claude 2.1.280 `--help` 已确认支持 JSON 文件或字符串）。
    - **默认不加 `--strict-mcp-config`**：因为 `--strict-mcp-config` 的官方语义是「只用 `--mcp-config` 里的 MCP」，会把用户项目原有的 `.mcp.json`/用户级 MCP 一起屏蔽；只有用户在面板显式开启「纯净 MCP 模式（只用 Nezha 本次挂载的 MCP）」时才追加 `--strict-mcp-config`。
    - **env 白名单**：只写入 manifest 声明且用户确认过的环境变量名（值取自用户环境或 UI 安全输入，缺变量 → 能力状态 `needs_auth` 并在 UI 提示，**不自动读取 `~/.aws` 或其他凭证文件来猜值**，也不把含明文凭据的完整 env 写进 `0600` 之外的位置或日志）。`mcp.json` 权限设 `0600`。
  - **工具子集约束（放本任务专属 `--settings`）**：对 `pass-with-restrictions` 的 MCP，把未允许工具（`mcp__<server>__<tool>`）写进**本任务专属**的 settings JSON（与 hooks/tui 合并生成 `capability/tasks/<taskId>/settings.json`），spawn 时传 `--settings <task-settings.json>` 替代原共享 `~/.nezha/hooks/claude-settings.json`（无 per-task 限制时仍用原共享路径）。**绝不往全任务共享的 `claude-settings.json` 写 `permissions.deny`**（否则 A 任务的限制会串到 B 任务）。Step 11 前实测确认 `--settings` 的 `permissions.deny` 对 MCP 工具是在工具列表隐藏还是仅拒绝调用（影响上下文成本说明），如实写进 UI 文案。
  - **固定到用户/项目（显式手动选项）**：仅在用户显式选「固定」时才调用 `claude mcp add --scope user|project`（已核对 `--help` 参数）或合并写 `.mcp.json`（先备份 `0600`）；卸载用 `claude mcp remove` 或备份还原，且只删 Nezha 管理标记内的条目。
- **插件（外部市场插件）**：通过 `claude plugin marketplace add <repo>` + `claude plugin install <name>@<marketplace>`（Step 11 核对子命令与 scope 参数；不可用则只提示手动命令，不直接改 Claude 缓存目录）。
- **健康检查**：Skill → 文件存在 + frontmatter 可解析；MCP → 沙箱内 `tools/list` 成功且工具数 >0；失败 → 标记 `broken` 并回滚本次配置/链接（恢复备份）。连续 3 次失败 → `degraded`。
- **升级**：`capability_upgrade` 查源最新版本 → 下载/克隆到沙箱暂存（不运行脚本）→ 算 contentHash → 若与已装相同跳过；否则 G0（内容变了必须重审；开启 `autonomy_auto_audit_enabled` 且配置了 G1 时跑 G1）→ 权限对比（新旧 permissions/tools）：扩权或高风险 → `needs-confirmation`；权限不扩大且审计通过且开关允许 → 静默升级（新版本目录 + `links` 重指，旧版本保留）并记 `capability.upgraded {mode:"silent"}`（telemetry `capability` domain）。失败回滚指针。
- **卸载**：删链接/配置（按 `links.json`，只删 Nezha 管理的）、移包目录到 `~/.nezha/trash/`（可恢复）、清缓存条目；记 telemetry 事件。回滚：把 `index.json` 版本指针与 `links` 指回上一个保留的版本目录（对 task 级按需能力只需更新包目录版本指针，下次启动任务自然用新版本，正在运行的会话不热插拔打断）。

### 6.6 生成 Skill / MCP（Step 11 Skill 生成 + G3 确认卡 / P2 MCP 生成）

- **Skill 生成（Step 11 `capability_generate_skill`）**：用户在「能力」页输入目标（可附名称）→ headless `run_headless_assist`（`fast` 档、`--json-schema`，输出 `{name, description, skillBody, scripts:[{path, content}], testCommand?}`）写到 `capability/sandbox/gen-<id>/`（`SKILL.md` frontmatter 由 Rust 重新拼装防注入；`scripts` 路径强制限定 `scripts/` 下普通文件名、禁 `..`）→ G0（开启审计设置时含 G1）→ 仅当结论为 `pass`/`pass-with-restrictions` 且 `testCommand` 通过**严格测试命令白名单**（仅允许 `python3|python|node|sh|bash scripts/<file>`，禁 `;`、`&&`、`|`、`>`、反引号、`$(`、`..`）时在 G2 沙箱（复制 skill 到沙箱 work 内运行、`env_clear` 白名单 env、30s 超时进程组 SIGKILL）跑 fixture → 统一走 `finish_pending_card` 产出 `CapabilityInstallCard`（manifest `tags` 带 `"experimental"`，`sourceKind="generated"`，trustTier=4）。**2026-12-25 全自动修订（AI 生成 Skill 免确认自动安装、自动加载）**：G0 默认确定性审计（`runG1` 默认 false 不跑慢 G1；设置开关不再展示，`autonomy_auto_generate_skill` 默认开放）后走 `decide_generated_skill_auto_install` 硬门禁：① 审计须 `pass` / `pass-with-restrictions` 且无 `hard_reject`；② **含可执行脚本时**必须有符合严格白名单格式的 `testCommand`、脚本真实存在且 G2 沙箱自测 `tests_passed == Some(true)`；③ **纯文档无脚本**免 G2 自测。门禁通过后不再弹 G3 确认卡，直接内部调用 `commit_pending_install(token, "task", None)` 提交安装到受管池（健康检查校验 `SKILL.md` 后 `state = "available"`，manifest `tags` 带 `experimental`），返回的 `CapabilityInstallCard` 直接携带 `installedEntry`、清空 `stagedToken` 与 `requiresConfirmation=false`；前端 `CapabilityManagedSection` 识别 `installedEntry` 后直接展示「已自动安装、后续相关任务自动挂载加载」并刷新列表，不打开评估卡。门禁不通过则调用 `capability_discard_staging` 自动清理暂存目录并返回明确中文原因（含提示补充可自测脚本），绝不落地可疑包。安装后的 `available` Skill 作为普通受管 Skill 自动参与 task 级关键词/分类匹配挂载（`bindings.rs`），实现「自动安装 → 自动加载」。发 `capability.generated`（`capabilityKey, kind, testsPassed, auditVerdict`）。
- **MCP 生成（P2，不在 Step 11 默认做）**：必须用户授权（弹窗展示缺口、将生成的工具列表、权限、语言/依赖）→ 生成最小 stdio server（Node 或 Python 模板，工具 schema + 健康检查）→ G0 → 沙箱 `initialize/tools/list` 冒烟 → 注册 `experimental`；新增写工具/网络权限必须单独确认。

### 6.7 绑定与按需加载（`bindings.rs`）

- 命令 `capability_prepare_task_launch(taskId, prompt, projectId)` → `TaskCapabilityLaunch { mcpConfigPath?, pluginDir?, taskSettingsPath?, strictMcp, mounted:[{key,kind,name,version,toolsCount}], skipped:[string] }`。前端 `App.tsx` 在 `invokeRunTask` / `invokeResumeTask`（仅 `agent === "claude"`）调 `run_task` / `resume_task` 前调用本命令拿参数透传给 `pty.rs`（失败 fail-open 不阻塞启动），有挂载时 toast 提示本次挂载了哪几个能力；`pty.rs` 校验传入路径 canonicalize 后必须落在 `capability/tasks/<taskId>/` 内才追加 CLI 参数，并在 `finalize_task_exit` 清理该任务目录（只删该受管目录、拒绝 symlink）。
- 选择：任务 prompt（resume 无新 prompt 时沿用 `bindings.jsonl` 里该 taskId 最近一次绑定 key）关键词 × 已装受管注册表条目（`tags`/`name`/`tools`/`description`）关键词匹配打分（确定性纯函数 `score_capability_for_entry`：tag 命中 +6、工具名命中 +4、名称子串 ≥3 字符 +8、描述词命中 +2 封顶 +8，**总分 <6 不挂载**，防止日常问答乱挂 MCP）；取 **Top 3**；仅 `state == "available"` 且 `projectId` 匹配（条目无 projectId 或等于当前项目）的进，`disabled`/`degraded`/`needs_auth`/`broken`/`reject` 不进。
- Skill 挂载目录布局（按预检实测）：建**父目录** `tasks/<taskId>/plugin/`，每个选中 Skill 建子插件 `<safeName>/.claude-plugin/plugin.json` 与 `skills/<safeName>` 软链指向 `installedPath`（canonicalize 必须在 `capability/packages/` 内），传**一次** `--plugin-dir tasks/<taskId>/plugin`；每次启动前清空重建 `tasks/<taskId>/` 防旧挂载残留。
- MCP 挂载：写 `tasks/<taskId>/mcp.json`（0600，`{"mcpServers": {...}}`），env 只放 `spec.envVars` 里合法且通过 `is_safe_extra_env_name`（禁 `PATH`/`HOME`/`DYLD_*`/`LD_*`/`NODE_OPTIONS` 劫持）的键，值取自进程 env 或登录 shell env（绝不读凭证文件猜值）；缺 `requiredEnvVars` 的 MCP **跳过挂载**并在 `skipped` 写明缺哪个变量名（不写真实值）；`toolsAllow` 受限的 MCP 把未允许工具展开成 `mcp__<server>__<tool>` 写进 `tasks/<taskId>/settings.json` 的 `permissions.deny`（在共享 `~/.nezha/hooks/claude-settings.json` 基础上合并 hooks/tui，`pty.rs` 用任务 settings 替代共享 settings 路径，绝不污染共享文件）。
- 绑定记录：`capability/bindings.jsonl` 每任务一行 `{taskId, capabilities:[{key, version, toolsAllow?, toolsDeny?}], reason, ts}`；**注入上下文里不重复粘贴 Skill 正文/描述**（Claude 原生按 SKILL.md frontmatter 机制加载）。如希望模型优先想到某能力，可在 `UserPromptSubmit` 上下文里只加一行轻提示（如「本任务可用挂载能力：pdf-extract」，默认关，避免污染）。
- 上下文成本：manifest 记录 Skill 文本字符数 / MCP 工具数与 schema 大小；单任务 Skill 总文本与 MCP 工具数超预算时裁低分能力并在绑定记录里标 `droppedByBudget`。

#### 6.7.1 Skill / MCP 三层归属与分类自动挂载（需要轻量管理，全自动生效、无开关）

**结论：需要管理，但用户不维护配置，系统按三层归属自动放置与挂载。**

1. **三层归属模型**（统一沿用 `scope` / `project_id` / `manifest.tags` 现有字段，不新增重复表）：
   - **项目层（`project`）**：① 项目原生目录 `.claude/skills/<name>`、项目 `.mcp.json`、`~/.claude.json` 的 `projects[root].mcpServers`（Claude Code 原生加载，Flow Router 只读识别，同名优先级最高）；② 受管安装时选择项目绑定的包（`CapabilityEntry.scope = "project"` 且 `project_id = Some(pid)`）——只在对应项目参与按需挂载，其他项目绝不误挂（`entry_matches_project` 硬门）。
   - **分类层（`category`）**：受管池（`~/.nezha/capability/`）里具有明确领域分类的 Skill/MCP（`scope = "user"`，`project_id = None`），通过 `manifest.tags` 中的分类标签与 `infer_capability_categories(name, description, tags)` 计算出的分类集合（返回在 `LocalCapabilityItem.categories` 供 UI 展示）归属到 1–3 个标准分类（`git`/`build`/`test`/`feishu`/`github`/`quant` 等；无特定分类归 `general`）。
   - **全局层（`global`）**：① 用户原生全局 `~/.claude/skills` 与 `~/.claude.json` 顶层 `mcpServers`（Claude Code 原生全局常驻，Flow Router 不重复通过 `--mcp-config`/`--plugin-dir` 注入以免双实例）；② 受管池中 `categories` 为 `["general"]` 的通用能力——跨场景共享，仅在 prompt 关键词/工具名相关时按需挂载。
2. **任务启动时自动挂载（`bindings.rs`）**：
   - 只有 `state == "available"` 且 `project_id` 匹配当前项目的包才进入打分；
   - 原打分（名称命中 +10、`tags` 命中 +6、工具名命中 cap 12、描述词重叠 cap 8）基础上增加：
     - **分类亲和加成**：`entry` 的非 `general` 分类与当轮 `infer_prompt_categories(prompt)` 相交 → `+4` 分；
     - **项目绑定优先**：`entry.scope == "project"` 且 `project_id == 当前项目` 额外 `+2` 分（同分排序在项目绑定后仍按总分降序、key 字典序稳定）；
   - 仍须 `>= MIN_MOUNT_SCORE (6)` 才挂载（单分类加成 +4 不会把完全无关能力推过门槛），单任务上限 Top 3 与 `context_chars` / `tools_schema_chars` / 工具数三维预算裁剪保持不变；挂载产物仍是 `--plugin-dir` / `--mcp-config` / task `settings.json`，退出自动清理。
3. **界面（只展示归属与筛选，不给开关）**：
   - 能力 Tab 顶部去掉 G1 checkbox（固定默认 G0 确定性审计）；
   - 本机能力目录卡片显示**层级徽标**（项目层 / 分类层·按需 / 全局层）与**分类标签**（中文名），新增一行**分类筛选 chips**（`aria-pressed` 按钮，非 switch），方便按分类浏览 Skill/MCP。

### 6.8 能力事件与健康

统一写 **telemetry `capability` domain**（`~/.nezha/telemetry/events/capability/<date>.jsonl`），事件 kind 严格用 `docs/observability-log.md` §4.5 catalog 表中的完整字符串：`capability.gap` / `capability.searched` / `capability.candidate_selected` / `capability.audited`（审计结果含 reject 都由它的 `verdict` 字段表达） / `capability.install_requested` / `capability.installed` / `capability.install_failed` / `capability.uninstalled` / `capability.health_checked` / `capability.upgraded` / `capability.rolled_back` / `capability.degraded` / `capability.sandbox_denied` / `capability.generated`。事件 `data` 带 `capabilityKey`、`verdict`（审计类）、`findingsByCategory` / 数量摘要（不记大段代码原文）与 `durationMs`。

---

## 7. 与 Dispatcher / ModelPolicy 的衔接

- 模型档位到具体模型 id 的映射、`ModelProfile`/`ModelPolicy` 唯一定义、CC Switch 对接与 `model_cli_arg`（`[1m]`）传参见 `docs/model-routing.md`（本文的 `JobKind → tier/role` 映射在实现时统一调用 `model_provider::resolve_profile_for_role` / 档位解析函数，不自己另存一套模型映射表）。
- **与 Dispatcher 的关系（A1 对齐）**：Dispatcher 后端只产出 `RouteDecision`（含 `taskId?`/`projectId`/`difficulty`/`risk`），**由前端 `useDispatcher` 走与手动新建/恢复完全相同的编排函数与 `run_task`/`resume_task`/`send_input` 路径执行**。因此规则注入（在 `UserPromptSubmit` hook 内按 `cwd`/`projectId` 自动生效，无需 `prepare_task_context`）与 worklog 收尾会自动覆盖统一入口与飞书入口，无需单独适配；task 级能力参数（`--mcp-config` / `--plugin-dir`）在前端执行 `run_task`/`resume_task` 前由后端命令 `capability_prepare_task_launch(taskId, prompt, projectId)` 算好参数再透传（这样 UI 能先展示「本次挂载了哪几个能力」给用户看）。
- **辅助作业的模型与预算（复用 `ModelPolicy.roles` 解析）**：`autonomy/jobs` 里的模型调用统一走 `run_headless_assist`（`--permission-mode plan --tools "" --no-session-persistence --output-format json`，有 schema 加 `--json-schema`）：
  - `worklog`（含规则候选提取）→ `fast` 档（只读、无工具、120s 超时、默认 `--max-budget-usd 0.5`；`rule_extract` 并入 worklog 同一次调用，不二次调模型）
  - `router`（Dispatcher 路由 + Step 9 难度评估）→ `roles.router`（默认 `fast`、20s 超时、默认 `--max-budget-usd 0.3`）
  - `audit_reviewer`（G1 安全审计 Reviewer）→ `roles.reviewer`（默认 `deep` 或交叉模型，独立上下文、120s 超时、默认 `--max-budget-usd 2.0`）
  - `doc_update`（活文档定向编辑，Step 12）→ `standard` 档（120s 超时、默认 `--max-budget-usd 0.5`）
  - `capability_plan`（缺口分析）→ `fast` 档（60s 超时）

---

## 8. 设置与开关

### 8.1 `AppSettings` 新增字段（`src-tauri/src/app_settings.rs`，全部 `#[serde(default = "...")]` 并更新 `Default` 与 `DEFAULT_APP_SETTINGS`）

> 与现有 `AppSettings` 保持同一平铺风格（字段名 snake_case、TS 同步 camelCase，serde `rename_all` 规则遵循 `app_settings.rs` 现状，Step 2 读现有 `AppSettings` 序列化属性对齐，全部加 `#[serde(default = "...")]` 并同步 `Default` 与前端 `DEFAULT_APP_SETTINGS`）。分阶段引入，**该步用到哪个字段就在哪步加，不提前塞一堆占位字段**。

| 字段 | 默认 | 引入 Step | 说明 |
|---|---|---|---|
| `telemetry_enabled` | `true` | Step 2 | 总日志开关，关则完全不写事件（FR-L） |
| `telemetry_content_enabled` | `true` | Step 2 | 关则不写 `promptExcerpt`/错误原文/备注文本，只留元数据与计数 |
| `telemetry_retention_days` | `180` | Step 2 | 原始事件保留天数（rollups 永久保留） |
| `claude_global_hooks` | `true` | Step 2（或 Step 7 随 hook 改造一起，Step 2 Review 定） | 是否往全局 `~/.claude/settings.json` 注入 `_nezha_managed` hooks；false 时只走 `--settings` 自有文件并 `uninject` 清理 marker 项 |
| `autonomy_worklog_enabled` | `true` | Step 6 | FR-B1 |
| `autonomy_worklog_idle_seconds` | `600` | Step 6 | `Stop` 后空闲防抖秒数（范围 60–3600） |
| `autonomy_worklog_max_budget_usd` | `0.5` | Step 6 | worklog headless `--max-budget-usd` 护栏（客户端估算口径） |
| `autonomy_rule_capture_enabled` | `true` | Step 6/7 | FR-B7 / D7；false 时不提炼/入库新候选 |
| `autonomy_rule_inject_enabled` | `true` | Step 7 | FR-B19；false 时 hook 不输出 `additionalContext`（仍照常落事件供状态追踪） |
| `autonomy_rule_native_sync` | `true` | Step 7 | FR-B10 / Q2；false 时移除已写入的托管区块并全部走动态注入 |
| `autonomy_auto_audit_enabled` | `true` | Step 10 | D4；自动安装前必过 G0，G1 开启时跑 |
| `autonomy_auto_install_l1` | `true` | Step 11 | D1（注意 L1 也要先过审计，`true` 表示审计 pass 且 L1 免弹窗） |
| `autonomy_auto_install_l2` | `false` | Step 11 | D1（L2 默认需确认） |
| `autonomy_auto_generate_skill` | `true` | Step 11 | D5（仍需过 G0/测试才标 experimental 激活） |
| `autonomy_auto_generate_mcp` | `false` | P2（Step 11 后） | D5（MCP 生成需授权） |
| `autonomy_silent_upgrade_when_audited` | `true` | Step 11 | D6（仅限审计通过且不扩权） |
| `autonomy_external_audit_tool` | `false` | Step 10 | Q4（启用 `aig-mcp-scan`） |
| `autonomy_doc_sync_enabled` | `true` | Step 12 | FR-B25（仍受活文档白名单与规则权威文档禁改约束） |
| `capability_web_search_enabled` | `false` | Step 11 | 网页 HTML 搜索源独立开关（默认关；即使开也永不自动安装网页链接来源） |
| `capability_auto_mount` | `true` | Step 11 | task 级能力按需挂载总开关（false 时 `run_task`/`resume_task` 不追加 `--mcp-config`/`--plugin-dir`） |
| `capability_strict_mcp` | `false` | Step 11 | 「纯净 MCP 模式」：仅当本任务确有挂载 MCP 时追加 `--strict-mcp-config`（默认 false 保留用户项目原有 MCP） |
| `dispatcher_auto_jump` | `true` | Step 5 | 自动跳转恒开（`normalize_settings` 强制 `true`，忽略 `false` patch，界面无开关；防抢焦点规则仍生效） |

保存命令：`save_autonomy_settings(patch: AutonomySettingsPatch)`（payload 只含本节白名单字段，全部 `Option<T>` + `#[serde(default)]`）：内部在现有 settings 读写锁内做 **读原 settings → 只覆盖 patch 中非空白名单字段 → 原子写回**（不整表替换，避免覆盖其他设置面板并发修改的字段）；若涉及 `claude_global_hooks` 变化则调 `hooks::regenerate_claude_settings` 并按开关 `uninject_claude_settings_at` 清理全局 marker 项。

### 8.2 全局 kill switch 语义（按字段真实作用写清）

- `autonomy_worklog_enabled=false`：不产生后台 worklog 作业（手动「立即生成」按钮仍可显式触发一次并提示已覆盖开关）。
- `autonomy_rule_capture_enabled=false`：worklog 仍写，但不解析/入库新规则候选（仍记错误指纹，便于观察）。
- `autonomy_rule_inject_enabled=false`：hook 在 `UserPromptSubmit` **直接跳过打分与 stdout 输出**（`events.jsonl` 照常写，不影响状态机）；实现方式：`inject.rs` 判断开关关闭时**删除或写空 `inject-index/<projectId>.json`**，这样 hook 连开关值都不用读 Rust settings（hook 只读 `inject-index` 是否存在非空内容 + 开关文件 `autonomy/inject-enabled` 布尔标志文件——**更简单可靠：开关关闭时 `rules.rs` 原子写空索引（`rules: [], pitfalls: []`）或删除索引文件，hook 读到不存在/空索引自然不输出**；开启时再重建索引）。`cat-<slug>.json` 分类索引同样写空索引，hook 因此同时停止项目/全局/分类三路动态规则注入。`CLAUDE.md` 托管区块不受此开关影响（由 `native_sync` 控制）。
- `autonomy_rule_native_sync=false`：清除托管区块、全部规则回到动态注入索引（见 §5.4）。
- `telemetry_enabled=false`：`emit` 直接返回（不序列化不入队），后台写线程空闲，已有历史文件保留（除非用户点 `telemetry_clear`）。
- `auto_install_l1=false`：外部下载的 Skill 也全部需 G3 确认（本地已装只读能力展示不受限）。

---

## 9. 安全、隐私与失败模式

| 风险 | 处理 |
|---|---|
| 自动写入规则/文档误伤 | 只写托管区块/定向编辑；`oldString` 唯一匹配才改；改前备份；可回滚；manual 规则只读；托管区块被手改则停写并提示 |
| 工具输出里的提示注入沉淀成规则 | 候选注入话术过滤（§5.4）；规则文本单行化、去 HTML/控制符；`proposed` 不注入；全局规则需确认 |
| 规则/文档/记录泄露密钥 | 入 prompt 与落盘前双重脱敏；日志不打印正文；不上传 |
| 无容器沙箱残余风险 | G0/G1 前置 + G2 行为核对 + 限制声明 + L2/L3 人工确认 + 可回滚；P2 可选 `sandbox-exec`；文档明示非内核级隔离 |
| 自动安装供应链攻击 | 不运行 install/postinstall 脚本；先 inspect 再审计；硬拒绝清单不可绕过；L2 必确认；安装后只读健康检查 |
| 自动升级扩大权限 | 权限 diff 检查；扩权必确认；不可审计则最高 `needs-confirmation`（D6） |
| Hook 注入破坏终端/状态 | `nezha-hook.mjs` 先 `wx` 锁去重再落盘，仅 `UserPromptSubmit` 输出单行 JSON 到 stdout；异常吞掉 `exit 0`；不改现有事件落盘字段与 `event_watcher` 状态映射；`SessionEnd`/`inject-log` 只旁路消费 |
| 辅助调用拖慢/烧 token | 全部后台作业 + 并发 1 + 超时 + 字符上限 + `--max-budget-usd`；极简/无变更游标任务不调模型；Router 20s 超时不阻塞主界面（异步 invoke）；记录耗时与 token |
| `~/.nezha/events` 启动被清空 | `.locks/`、`inject-state.json`、`inject-log.jsonl`（已被 drain 部分）都是临时运行状态，丢了不影响正确性；持久数据（规则、worklog、inject-index、指纹、jobs）全在 `~/.nezha/autonomy/`，事件历史在 `telemetry/` |
| 并发写入冲突 | 每项目规则/记录写文件用「进程内 Mutex + 原子替换」；作业队列单消费者；跨进程锁不做（单桌面实例） |

---

## 10. 分阶段实施与验收锚点（已并入 Step 1–14）

> 总顺序以 `docs/execution-plan.md` §7（Step 1–14）和各步用户确认的 Review 单为准；每步必须先列**单元测试用例表**、实现后测试全绿再汇报。原「阶段 1=P0 / 阶段 2=P1」大包拆分如下，里程碑切片收尾（Step 3/5/8/9/11 末）独立构建替换 `/Applications/NeZha.app`。

### 阶段 0 = S0（Step 1）：预检与文档（已完成）
- 已完成：G0.1–G0.9 预检实测全部有结论（`docs/precheck-report.md`）、7 份文档按 A1–A6/B1–B5 修订对齐。

### S1（Step 2–3）：日志底座 + 模型最小路由
- Step 2：`autonomy/store.rs`（路径、原子写复用、权限 0700/0600、脱敏器）+ `telemetry/{mod,catalog,writer,redact,rollup}.rs` + `session::extract_task_facts`（按 §5.1 S0 实测契约与过滤规则）+ 首批 telemetry/自主开关（`save_autonomy_settings`）+ 任务生命周期打点与 Rust 单测。
- Step 3：模型最小路由（`docs/model-routing.md` §9 Step 3 行：model_provider、`model_cli_arg`/`oneM`、Task 字段、`--model` 传参、agent_assist 重构支持 model 与 `run_headless_assist`、模型选择 UI 与设置面板）+ Step 3 末构建替换 App。

### S2（Step 4–5）：统一入口 + 自动跳转（记忆闭环之前就交付给用户用）
- Step 4：`dispatcher/` 后端纯决策（`SessionCard` 索引复用 Step 2 的 `extract_task_facts`、`explicit`/`sticky`/召回/`router` `--json-schema` 20s 超时/门控、`routing.*` + `recent.json`）+ Rust 单测。
- Step 5：前端 `useDispatcher`（状态映射 FIFO、CAS、`bracketed paste` 发送、`resume_task` 的 `initialPrompt`、`input_required`/`processAlive`/未信任目录护栏）+ 总台入口 UI + `navigateToTask`/`navEpoch` 自动跳转 + Vitest；Step 5 末构建替换 App（S2 验收）。

### S3（Step 6–8）：自我记忆闭环
- Step 6：`jobs.rs`（只在途去重）+ `worklog.rs`（worklog-state 游标增量 + `run_headless_assist` `--json-schema` + 降级标签解析 + 极简判定 + history 快照）+ `error_sig.rs`（去重后 JSONL 错误源）+ 单测。
- Step 7：`rules.rs`（校验/话术过滤/去重/版本回滚/生效策略/CLAUDE.md 托管区块两条护栏/nativeSynced 与 inject-index 原子重建）+ `inject.rs`（纯函数 `build_index` 等）+ **hook `wx` 锁去重（所有订阅事件统一先抢锁）+ `SessionEnd` 加入 `CLAUDE_EVENTS` + `UserPromptSubmit` 打分与哈希去重注入 + `inject-log.jsonl`** + `event_watcher` 增量 drain `inject-log.jsonl`（按文件独立 offset，目录无 events.jsonl 时不跳过整目录）与 `SessionEnd` 旁路入队 worklog（不改现有状态映射）+ hook fixture 测试（沿用 `hook_script_tests`，独立临时 `eventDir`）与 Rust 单测。**`pty.rs` 零注入文件写入改动。**
- Step 8：右侧 `AutonomyPanel`（规则/记录/审计 三 Tab）+ 设置「自主与记忆」开关组 + Vitest；Step 8 末构建替换 App（S3 验收，覆盖需求 §9 第 13–19、21–24 条除活文档外项）。

### S4（Step 9–11）：按难度选模型 + 能力自给闭环
- **Step 9（S4a）**：难度自动选模型（`ModelPolicy.thresholds`、显式覆盖优先、`reviewer` 交叉解析供审计用、可解释标签与 `model.routed` 事件）。Step 9 末可构建替换 App。
- **Step 10（S4b 前半）**：`capability/catalog.rs` 本机目录 + `audit.rs` **G0**（按 B4 区分脚本/Markdown 权重降误报）与 **G1**（`run_headless_assist` `reviewer` 档 `--json-schema`，默认 `reviewer` 角色模型，失败 `unreviewed` 最高 `needs-confirmation`；可选 `aig-mcp-scan` 开关留接口）+ 只读审计报告 + `CapabilityTab` 只读列表与审计查看。
- **Step 11（S4b 后半；Review 时可再拆 11a 发现/沙箱/安装、11b 任务级按需挂载与生成）**：`discover.rs`（免费源优先 GitHub API / 官方 MCP Registry / npm / Claude marketplace，网页搜索最后且独立开关）+ `sandbox.rs` 与 **G2**（临时 HOME/环境白名单/不跑 install 脚本/15s 超时）+ **G3** 安装评估卡 + `install.rs`（L1 自动 / L2 确认、静默升级不扩权护栏、卸载与回滚）+ **B3 task 级按需挂载**（`--mcp-config` 追加、默认不加 `--strict-mcp-config`、task 专属 `--settings` 放工具子集 deny、`--plugin-dir` 任务级 Skill 或降级软链）+ `CapabilityTab` 完整流程。Step 11 末构建替换 App（S4b 验收，覆盖需求 §9 Part A 1–12 对应已做子集）。

### S5（Step 12–13）：活文档 + Insights + 有界多模型协同
- Step 12：活文档白名单定向编辑（B4 禁改规则权威文档、`oldString` 唯一匹配、备份、不自动 commit）+ `InsightsTab`（读 rollups 无模型看板）+ `telemetry_run_review`（只喂聚合摘要产 proposal，用户采纳才行动）。验收需求 §9 第 16–17、20、25 条对应部分。
- Step 13：有界多模型协同（Planner→Executor→交叉 Reviewer、深度 ≤1、子任务 ≤4、仅难度 5 worktree 并行、预算硬限制、子任务作为真实 Nezha 任务由前端创建）。
- 备注：原 Part A 的「P1/P2 自适应迭代」中，**L1 已审计不扩权静默升级按 D6 在 Step 11 落地**；规则失败驱动自动改写观察期回滚、实时 PreToolUse 拦截、MCP 生成（授权）、`sandbox-exec` 硬化、跨项目/团队规则库生态放 Step 13 之后的 P2/P3 按需规划，不阻塞主价值交付。

---

## 11. 日志与需求挖掘（telemetry）

> 详细事件目录 / 信封 / 轮转 / 隐私 / 挖掘指标见 `docs/observability-log.md`（唯一权威）。本节只列架构落点。

- **统一事件流**：`src-tauri/src/telemetry/`（`mod.rs` 对外 `emit`、校验与脱敏入口、`catalog.rs` kind 常量与必填字段校验、`writer.rs` mpsc 有界队列后台线程 + 日切/20MB 轮转 + 保留期清理 + `RunEvent::Exit` flush、`redact.rs` 脱敏（或放 `autonomy/store.rs` 由 telemetry 与 autonomy 共用同一函数，Step 2 定一处并统一引用）、`rollup.rs` 幂等日聚合、`insights.rs` 查询与复盘作业，insights 放 Step 12）。
- **唯一落点**：所有模块事件统一写 `~/.nezha/telemetry/events/<domain>/<YYYY-MM-DD>.jsonl`（`domain ∈ task|routing|model|autonomy|capability|feedback|system`）。**不再新建或引用任何模块私有的事件流水文件**；模块需要的 UI 快读列表（如 `recent.json`）只是可重建的派生小快照。
- **打点位置**：`pty.rs`（created/resumed/forked/status_changed/finished/cancelled 只读旁路打点）、`event_watcher.rs`（prompt_submitted/status、`inject-log.jsonl` 转写 `rule.injected`、`SessionEnd` 触发 worklog）、`agent_assist.rs`（模型/耗时/失败）、`autonomy/*`（`job.failed`、`worklog.generated`、`rule.*`、`doc.*`）、`capability/*`（`capability.*`）、Dispatcher（`routing.*`，后端写 `decision`，前端经专用命令 `dispatcher_record_execution` 写 `executed`/`navigated`）、前端（`feedback.ui` 走 `telemetry_record_ui` 白名单 kind）。
- **关键原则**：写入只入队不做磁盘 I/O（`mpsc::sync_channel` 满则丢并累计 dropped）、单事件 ≤8KB、字段只增不改名、落盘前脱敏、不记密钥/文件正文/环境变量；`telemetry_enabled=false` 零写入，`telemetry_content_enabled=false` 只留元数据。
- **消费与命令**：Step 2 先落地 `telemetry_record_ui / telemetry_query / telemetry_rollup_daily / telemetry_clear`；Step 12 再加 `telemetry_get_insights / telemetry_run_review / telemetry_export`。所有命令注册在 `lib.rs::invoke_handler!`。

---

## 12. 实施前核对清单（S0 已完成项打勾；剩余项到对应 Step 开始前核对）

1. ✅ **Claude Code hooks stdout `additionalContext`**（S0 G0.2 已测）：`UserPromptSubmit` 与 `SessionStart` 的 `hookSpecificOutput.additionalContext` 在 claude 2.1.280 均实测进入模型上下文；`UserPromptSubmit` payload 含 `prompt` 与 `prompt_id`；`wx` 锁并发去重通过。`CLAUDE_HOOK_MIN_VERSION = 2.1.87` 暂不提高（低于本机版本的环境未测 `UserPromptSubmit` 注入，若未来要支持 2.1.87–2.1.279 老版本，上线前加一个版本门槛或回退提示即可）。
2. ✅ **（Step 11 前已实测 2026-12-25）`--plugin-dir` 目录布局与 Skill 命名空间**：claude 2.1.280 `--help` 明确 `--plugin-dir <path>`「Load a plugin from a directory or .zip for this session only; **a folder of plugins loads each child** (repeatable: `--plugin-dir A`…)」。实测（隔离临时目录、只开 `--tools Skill --max-turns 1` 让模型看可用 skill 列表，传唯一 token 描述）：① 直接传**单个插件目录**（内含 `.claude-plugin/plugin.json` 与 `skills/...`）→ 模型答 `NO`（未识别为已加载插件！）；② 传**父目录** `<taskPluginDir>`（其下每个子目录 `<childPlugin>/` 内含 `.claude-plugin/plugin.json` 与 `skills/<skillName>/SKILL.md`）→ **成功识别并答出 `YES:nezha-probe-skill`**（skill 名以 `SKILL.md` frontmatter `name` 呈现，无插件前缀污染）！注意另一点：若加 `--tools ""`（关闭全部工具），Skill 工具被关导致技能列表不进系统提示，测试时必须保留 `Skill` 工具。因此 **task 级 Skill 挂载目录固定采用「父目录布局」**：`~/.nezha/capability/tasks/<taskId>/plugin/<safeSkillName>/{.claude-plugin/plugin.json, skills/<safeSkillName> -> 包目录软链}`，启动时传**一次** `--plugin-dir <tasksDir>/plugin`（每次启动前清理并重建该任务目录，防旧挂载残留）。外部发现源接口同日本机匿名实测（2026-12-25）：官方 MCP Registry `GET /v0/servers?search=...&limit=N` 返回 `{servers:[{server:{name(反DNS如 com.x/...), version, description, packages?: [{registryType,identifier,version,...}], remotes?: [...], repository?}, _meta}], metadata}`；npm `GET /-/v1/search?text=...&size=N` 返回 `{objects:[{package:{name,version,description,license,links:{npm,repository,homepage},date,...}}],total}`；GitHub `GET /search/repositories` 带 `Accept: application/vnd.github+json` 与自定义 `User-Agent`（GitHub 强制要求 User-Agent 头）返回 `{total_count, items:[{full_name,html_url,clone_url,description,stargazers_count,default_branch,updated_at(RFC3339),license:{spdx_id}|null}]}`，全部**无需账号匿名可用**（GitHub 匿名限流时降级到 registry/npm/本地市场缓存并展示 warnings）。
3. ⏳ **（Step 10 前核对）`~/.claude/plugins/` 与 `~/.claude.json` 的真实结构**：读取本机已安装清单结构，解析失败只显示路径不阻断；`~/.claude.json` 另已确认含 `projects[path].hasTrustDialogAccepted`（供信任预检只读）。
4. ✅ **（Step 11 前已核对 2026-12-25）外部发现源接口**：GitHub / 官方 MCP Registry / npm 三个匿名接口 URL、请求头与 JSON 字段结构已实测确认（详见上方第 2 条末尾实测记录）；本地 marketplace 缓存读取 `~/.claude/plugins/marketplaces/*/.claude-plugin/marketplace.json`（本机已存在 `marketplaces/` 与 `installed_plugins.json`）；网页搜索源（DuckDuckGo HTML）默认关闭（独立开关 `capability_web_search_enabled` 默认 `false`），开启也只展示链接不自动安装，解析失败进 `warnings` 不影响其他源。
5. ⏳ **（Step 10 可选）`aig-mcp-scan` 安装方式与 Key 环境变量名**：仅在用户开启外部审计工具开关（`autonomy_external_audit_tool`，默认 false）时核对与使用，不在默认链路依赖它。
6. ✅ **对 `pty.rs` 的改动边界（永久红线，非一次性核对）**：只允许追加**可选参数透传**（`--model`、子代理 env、`initial_prompt` 位置参数、task 级 `--mcp-config` / `--plugin-dir` / 专属 `--settings`）与**只读 telemetry 打点**；**不写 `context.md` 或任何规则文件**；绝不触碰 PTY 输出 Channel/RAF 批量、IME、`createFitStabilizer`/`proposeSafeFit`/resize 合并、WebGL atlas、退出判据等红线（见 `AGENTS.md`）。
