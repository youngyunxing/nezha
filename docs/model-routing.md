# Nezha 模型路由与 CC Switch 对接方案

> 状态：已按 S0 预检修订；**`ModelProfile` / `ModelPolicy` 唯一定义文档**（其他文档不得再定义同名接口）  
> 日期：2026-12-24  
> 相关：`docs/dispatcher-prd.md` §7（难度 → 模型档位）、`docs/autonomy-architecture.md` §7（ModelPolicy 与作业模型档位）、`docs/precheck-report.md`（S0 实测）、`docs/execution-plan.md`（分步执行）  
> 结论先行：**CC Switch 当「路由层」，Nezha 当「调度层」**。Nezha 不建第二个网关、不存各家 key、不改 `~/.claude/settings.json`；它只决定「这个任务用哪个模型」，在启动 Claude Code 时通过 `--model`（及子代理 env）按任务传参，请求经 CC Switch 的本地代理按模型名转发到对应供应商。

---

## 1. 本机现状（2026-12-24 探查，仅记录结构，不含任何凭据）

| 项 | 现状（2026-12-24 S0 预检复核） |
|---|---|
| CC Switch | v4.0.44，设置 `enableLocalProxy: true`；Claude Code 处于 **proxy / stack（聚合）** 模式，本地代理 `127.0.0.1:15721` |
| stack 成员（**动态变化，勿写死**） | 当前 `live-state.json` `stack.keys` = `kimi`（Kimi For Coding，Anthropic 协议）与 `ollama`；**S0 当晚实测发现 Kimi 的 `meta.stackModels` 已从白天的 `k3.1-pro-highspeed` 变为 `[{"model":"k3.2-flash","oneM":true}]`**，ollama 为 `[{"model":"deepseek-v4.1-flash","oneM":true}]`。用户在 CC Switch 里改聚合模型后 stackModels 立即变化，代码与默认 policy **必须动态读取、绝不硬编码模型 id** |
| `~/.claude/settings.json` env（只读） | `ANTHROPIC_BASE_URL=http://127.0.0.1:15721`；`ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU,FABLE}_MODEL` 当前为 `"ccs-claude-ollama--deepseek-v4.1-flash[1m]"`（`*_MODEL_NAME` = `deepseek-v4.1-flash`）；`CLAUDE_CODE_AUTO_COMPACT_WINDOW=960000`；`CLAUDE_CODE_SUBAGENT_MODEL` 当前未设置（env 值随时可能被 CC Switch 切换改动，每次按 mtime 重读） |
| 其他 | CC Switch 的 `auto_failover_enabled` 为 `0`（关闭）；代理 `/v1/models` 返回空数组，**不能靠它枚举模型** |
| 聚合模型名与 `[1m]` 后缀（关键） | 基础聚合模型名 = `ccs-claude-<stackKey>--<stackModel>`（如 `ccs-claude-ollama--deepseek-v4.1-flash`、`ccs-claude-kimi--k3.2-flash`）。**S0 G0.4 实测：在模型名末尾加 `[1m]`（如 `ccs-claude-ollama--deepseek-v4.1-flash[1m]`）传给 `--model`，Claude Code `modelUsage.contextWindow` 立即变为 `1000000`**，CC Switch 代理自动剥离 `[1m]` 再按基础名路由（`request_model` 记录无后缀基础名、上游 `model` 为 `stackModel`、status 200） |
| 本机实测（claude 2.1.280，详见 `docs/precheck-report.md`） | ① `--model` 带聚合名（含 `[1m]`）在 Ollama 与 Kimi 均 200 通过；② 进程 env `CLAUDE_CODE_SUBAGENT_MODEL=ccs-claude-ollama--deepseek-v4.1-flash` 覆盖实测生效（主模型 Kimi、子代理走 Ollama，代理日志与 `modelUsage` 双重确认）；③ stderr 的 `[claude-code:unrecognized_model]` 与 auto-mode classifier 提示仅为警告，不影响请求 |

由此得到五条直接结论：

1. **不能靠「切 CC Switch 当前供应商」来做任务级选模型**——那是全局单槽切换，会改写 `~/.claude/settings.json`，影响正在跑的任务。任务级选模型必须用 **每进程 `--model`**。
2. **聚合模式按模型名分发路由**：传基础聚合名 + 按 `oneM` 决定是否带 `[1m]` 后缀（见 `model_cli_arg`）即可精确指定目标模型，不需要改四个别名或切当前供应商。
3. **Claude Code 会话里 `/model` 仍可手动切换**，Nezha 不拦截；实际用了哪个模型以会话 JSONL `message.model`（含传入后缀）聚合统计，与 CC Switch `request_model` 对账时先剥 `[1m]` 归一。
4. **stackModels 会随用户在 CC Switch 的操作实时变化**（S0 当天 `k3.1-pro-highspeed` 已不在列表）：候选列表每次动态读取 + `models.json` 存用户选择/手动添加；模型从 CC Switch 移除导致带 `--model` 启动「从未产生会话即失败」时，提供「去掉 `--model` 重试」兜底。
5. CC Switch 已经解决了「多 provider 凭据 + 协议转换 + 按模型名转发 + 故障转移 + 用量看板」，Nezha **不要重做**这些。

---

## 2. 分工边界

| 层 | 负责 | 不负责 |
|---|---|---|
| **CC Switch** | provider 凭据、当前全局配置切换、聚合模型列表、本地代理（127.0.0.1:15721）、同档故障转移、用量看板 | 任务语义、难度判断、按任务选模型 |
| **Nezha** | 任务难度/风险 → 档位 → 模型 id；`--model` / 子代理 env 按任务传参；模型使用的记录与统计；成本闸门与跨档降级；辅助作业（命名/worklog/审计/文档）的模型分档 | 存 key、协议转换、替代 CC Switch 代理、修改 `~/.claude/settings.json` |

> `~/.claude/settings.json` 是 CC Switch 的写入领地：Nezha 自己生成的是 `~/.nezha/hooks/claude-settings.json`（通过 `--settings` 传入，只含 hooks 与 `tui`）。两者靠 Claude Code 的 settings 合并语义共存，Nezha 不碰前者。

---

## 3. 三层模型选择规则

优先级：**显式指定 > 难度路由 > 默认档**。

| 优先级 | 来源 | 行为 |
|---|---|---|
| 1 显式 | 任务创建 UI 选「自动 / fast / standard / deep / 指定模型」；Dispatcher 的 `/fast`、`/deep`、`@model`；**统一入口自然语言模型指定**（「用 Kimi」「用 DeepSeek」「用高级/复杂模型」「用快速/基础模型」） | 直接落到 `Task.modelId` / `modelTier`，不再由 Router 决定；自然语言优先于默认协同（用户指定模型则走该模型单执行，除非同时明确要求协同） |
| 2 自动 | 新任务创建时 Router 判定 `difficulty(1–5) + risk + taskType`（见 `dispatcher-prd.md` §7.2），由 `ModelPolicy` 映射档位 | 写入 `Task.modelTier`，再解析成具体 `modelId` |
| 3 默认 | Router 失败、未启用路由、手动新建不选 | `standard`（若未配置 `models.json` 则不传 `--model`，走 Claude Code 默认，向后兼容） |

**难度 / 任务类型 → 档位 / 工作流**（沿用 Dispatcher PRD §7.3，并补上辅助作业）：

| 场景 | 档位 | 工作流 |
|---|---|---|
| 难度 1–2：小改、单文件修复、问答、文档 | `fast` | 单模型 |
| 难度 3：普通功能、修 bug、小重构 | `standard` | 单模型（可选轻量 Reviewer） |
| 难度 4–5 / 高风险 / 跨模块 / 疑难 | `deep` | Plan → Execute → Review（Reviewer 优先不同模型） |
| 会话内子代理（Explore/Task 等） | `subagent`（默认同 `fast`，可设上限） | — |
| 辅助：任务命名、worklog 摘要、规则提炼、缺口分析 | `fast` | headless 无工具（`agent_assist`） |
| 辅助：文档定向编辑 | `standard` | headless 无工具 |
| 辅助：安全审计 Reviewer、独立复核 | `reviewer` | headless 无工具、独立上下文、只读 |

`ModelPolicy`（`~/.nezha/models.json`，TS/Rust 对齐）：

> **唯一定义声明（2026-12-24 起）**：全项目 `ModelProfile` / `ModelPolicy` **只在本节定义**。`dispatcher-prd.md` §7.4 与其他文档一律只引用本节，不再内联另一份字段不同的同名接口。持久化位置：`~/.nezha/models.json` = `{ profiles: ModelProfile[], policy: ModelPolicy }`（`policy.roles` / `tiers` 的值一律引用 `ModelProfile.id` 基础名或档位名，解析规则见下）。

```ts
type ModelTierName = "fast" | "standard" | "deep";

interface ModelProfile {
  id: string;                 // 基础聚合模型名（**不含 [1m] 后缀**），如 "ccs-claude-kimi--k3.2-flash"；手动模型也归一到基础名
  label: string;              // 展示名，如 "Kimi For Coding · k3.2-flash"
  provider: string;           // 来源标签：聚合 stackKey（"kimi" / "ollama"）或 "manual" / "settings"
  oneM?: boolean;             // 是否 1M 窗口（自动导入取 stackModels[].oneM；手填 "xxx[1m]" 时自动剥后缀并设 true）
  contextWindow?: number;     // 派生展示值：oneM=true → 1_000_000；否则默认 200_000（或用户手填参考值）；不靠它设 env
  supportsTools?: boolean;    // 默认 true；小模型可设 false：不进入主执行档，只做无工具辅助
  supportsVision?: boolean;   // 默认 true（未验证图片能力的可设 false，带图任务跳过）
  costTier?: "low" | "mid" | "high";
  source?: "cc-switch-stack" | "settings-env" | "manual";  // 候选来源
  verifiedAt?: number;        // 最近一次 headless 探测通过的时间（epoch ms）
  lastProbeError?: string;    // 最近一次探测失败原因（脱敏、截断 ≤200 字）
}

interface ModelPolicy {
  tiers: {
    fast: string;             // ModelProfile.id（基础名）；"" 表示「不传 --model，走默认」
    standard: string;
    deep: string;
  };
  roles: {                    // 角色 → ModelProfile.id 或档位名（"fast"/"standard"/"deep"）
    router?: string;          // 默认 "fast"（若 tiers.fast 为空则回落 standard → 再回落不传 --model）
    planner?: string;         // 默认 "deep"
    reviewer?: string;        // 默认 "deep"（reviewCrossModel=true 时优先选与 Executor 不同的 profile）
    subagent?: string;        // 默认 "fast"；传给 CLAUDE_CODE_SUBAGENT_MODEL 时同样经 model_cli_arg 转换
  };
  fallbacks?: Partial<Record<ModelTierName | "reviewer", string>>;  // 跨档降级备选 ModelProfile.id（后续阶段启用）
  thresholds: { fastUpToDifficulty: number; deepAtDifficulty: number };  // 默认 { fastUpToDifficulty: 3, deepAtDifficulty: 4 }（用户 2026-12-25 两档决策）：难度 1–3 走基础快速（standard 与 fast 同模型），≥4 走高级 deep
  reviewCrossModel: boolean;  // 默认 true
  dailyDeepLimit?: number;    // 可选成本/次数闸门：超出后 deep 自动降为 standard 并提示（S5）
  // 有界多模型协同上限（S5 启用；先放进同一 schema 避免后期文件迁移）
  maxDelegationDepth: number; // 默认 1
  maxSubtasks: number;        // 默认 4
  maxTaskCostUsd?: number;    // 可选单任务预算提示/上限（注意成本为估算值）
}
```

**纯函数约定（Rust 与前端同语义，单测覆盖）**：
- `normalize_model_id(raw: string) -> { id, oneM }`：trim；若以 `"[1m]"` 结尾 → 去掉后缀得基础 `id` 且 `oneM = true`，否则 `oneM` 取默认/配置；按基础 `id` 去重。
- `model_cli_arg(profile) -> string`：`profile.oneM ? profile.id + "[1m]" : profile.id`。**传给 `--model`、`CLAUDE_CODE_SUBAGENT_MODEL`、`agent_assist --model` 的一律用这个返回值**（S0 实测带 `[1m]` 客户端拿 1M 窗口、代理自动剥后缀路由）。
- `resolve_profile_for_role(policy, role, currentExecutorId?) -> ModelProfile | null`：`roles[role]` 若是 `"fast"/"standard"/"deep"` 则取 `tiers[该档]`，否则视为 profile id；空串/找不到对应 profile → 回落 `tiers.standard` → 再回落 `tiers.fast` → 都为 `""` 时返回 `null`（不传 `--model`）。`reviewer` 且 `reviewCrossModel=true` 且解析结果等于 `currentExecutorId` 时，尝试改用另一可用模型。

---

## 4. 传参方式（实现落点）

1. **数据结构**：`src/types.ts` 的 `Task` 增加 `modelId?: string`（存 `ModelProfile.id` **基础名**，不含 `[1m]`）与 `modelTier?: "fast" | "standard" | "deep"`；`src-tauri/src/storage.rs` 的 `Task` 同步加 `#[serde(default, skip_serializing_if = "Option::is_none", rename = "modelId")] pub model_id: Option<String>` 与对应 `model_tier`（AGENTS.md 铁律：两边必须同步；已有 `dto_fields_match_frontend_task` 测试自动校验字段一致）。同时落盘前/启动前统一存基础 `id`，避免同一模型因 `[1m]` 后缀存成两条不同 id。
2. **命令参数**：`pty.rs` 的 `run_task` / `resume_task` / `fork_task` 增加可选参数 `model_id: Option<String>`（调用方传入前已用 `model_cli_arg` 转成最终 CLI 模型串，或后端由 `modelId`+profile 解析——**统一约定：Rust 侧内部存基础 `id`，spawn 前调用纯函数 `model_cli_arg(profile)` 拼 `--model`**；`pty.rs` 接收 `model_id: Option<String>` 时接收的是已解析好的最终 CLI 字符串，函数注释写明「调用方负责 `[1m]` 转换，pty 只透传」，二选一实施时固定写清，测试保证不含两次 `[1m]`），另增 `subagent_model: Option<String>`（同样为最终 env 值）：
   ```rust
   if let Some(model) = model {
       c.arg("--model"); c.arg(model);
   }
   if let Some(sub) = subagent_model {
       c.env("CLAUDE_CODE_SUBAGENT_MODEL", sub);
   }
   ```
   - **子代理 env 覆盖已 S0 G0.3 实测通过**：进程 env `CLAUDE_CODE_SUBAGENT_MODEL=ccs-claude-ollama--deepseek-v4.1-flash` 覆盖生效（主 Kimi、子代理 Ollama 在代理日志和 `modelUsage` 同时验证）。当 `subagent_model` 为 `None` 时不设置该 env（尊重用户 settings/全局默认）。若 `subagent_model` 对应 profile `oneM=true`，传 `id + "[1m]"`（与 CC Switch 自己在 settings 里写 `[1m]` 格式一致；Step 3 验证时可顺手复核一次子代理带 `[1m]` 的代理日志，失败则退回无后缀基础名——已有无后缀实测通过打底）。
   - **1M 窗口已 S0 G0.4 实测闭环**：`oneM=true` 的 profile 传 `--model "<id>[1m]"` 后 `modelUsage.contextWindow = 1000000`，CC Switch 代理自动剥 `[1m]` 路由到正确上游模型。**不需要也不去设置 `CLAUDE_CODE_MAX_CONTEXT_TOKENS`**，不改 `~/.claude/settings.json` 任何 env。
   - **`model` 为 `None`**：不传 `--model` → 走 CC Switch 当前别名映射，行为与改动前完全一致。
   - **参数边界校验**：`--model` 值只允许来自 `ModelProfile` 列表或校验过的非空字符串（拒绝含空白字符/控制符/以 `-` 开头的值，防参数注入；Tauri 参数本身是结构化 argv 不经 shell，仍加校验更稳）。
3. **不硬切长会话**（FR-26）：`resume_task` 默认沿用原任务的 `modelId`（即按 `modelId` 找到 profile 重新算 `model_cli_arg`，因为 CC Switch 里模型配置可能被更新）；只有用户显式换档或 Dispatcher 判定升级时才用 `fork_task` 新建会话、由新会话使用新模型（或在 `resume` 时用户显式选「本次换模型」才传新 `modelId`）。`fork_task` 允许换模型。
   - 关联参数 `initialPrompt`（Dispatcher `resume_inactive` 专用，Step 5）：`resume_task` 新增独立可选参数 `initial_prompt: Option<String>`（`#[serde(default)]`，前端传 `initialPrompt`）；**仅当非空 `Some` 时**在 `claude` 参数末尾追加位置参数 `prompt`（`--resume` 和 `--session-id` 两分支均已实测可用）。现有 `_prompt` 形参改名为 `prompt` 仅作兼容保留但不用于自动发送，手动恢复调用传 `initialPrompt: undefined` 行为完全不变。
4. **headless 辅助（`agent_assist.rs`）**：
   - 提取统一入口 `pub(crate) async fn run_headless_assist(opts: HeadlessAssistOpts) -> Result<HeadlessAssistOut, String>`（内部复用原 `run_assist_agent_with_timeout` 的 spawn + `kill_on_drop` + timeout kill 逻辑）：参数含 `agent`（默认 `"claude"`）、`project_path`、`prompt`、`model: Option<String>`（**调用方传 `model_cli_arg(profile)` 结果**）、`timeout_dur`、`json_schema: Option<serde_json::Value>`、`max_budget_usd: Option<f64>`。
   - 有 `model` 时传 `--model <model>`；有 `json_schema` 时传 `--json-schema <json>`；有 `max_budget_usd` 时传 `--max-budget-usd <val>`；统一 `--output-format json --permission-mode plan --tools "" --no-session-persistence`。
   - 解析外层 JSON：优先取 `structured_output`（对象/数组直接用），其次把 `result` 字符串当 JSON 解析，再退化纯文本 `result`；若外层 `is_error == true` 且是 schema 相关错误，可去掉 `--json-schema` 重试 1 次（不重试业务超时）。默认预算护栏：worklog `$0.5`、路由 `$0.3`、G1 审计 `$2.0`（S0 G0.8 实测几行小任务估算 $0.089–0.146，上限不要定成 $0.05 这类过低值）。
   - `generate_task_name`、`compress_session_context` 使用 `fast` 档 `model_cli_arg`（无 `models.json` 或未配 `fast` 时仍不传 `--model`，保持现状）。
5. **会话内临时切换**：Claude Code TUI 里 `/model` 仍可用，Nezha 不拦截；下一任务回到策略档位。实际用了哪个模型以会话 JSONL 里 assistant `message.model` 为准（S0 实测其值 = 传给 `--model` 的字符串含 `[1m]`；聚合时同时保留原始值与 `strip_suffix("[1m]")` 基础名 `baseModelId`）。
6. **展示与事件**：任务列表 / RunningView 头显示当前档位与模型标签（如 `k3.2-flash · 1M` / `fast`）；事件写入 **telemetry `model` domain**（`docs/observability-log.md`）：`model.routed { taskId?, tier?, modelId(基础名), cliModelArg?, difficulty?, reason, jobKind? }`、`model.actual_used { taskId, modelIds(原始含后缀), baseModelIds(剥[1m]), switchedInSession }`、`model.fallback`、`model.proxy_unhealthy`、`model.probe`。模型模块不另建私有事件流水文件。

---

## 5. 模型清单怎么来（与 CC Switch 聚合同步，只读）

新增 `src-tauri/src/model_provider.rs`。**B2 原则：不依赖 CC Switch 私有 DB schema 也能用；DB 只读导入只是「自动发现候选」的可选加速器，任何一步失败都静默降级。**

候选合并顺序与优先级（按基础 `id` 去重，已存 `models.json` 的用户选择优先）：

1. **已保存的 `~/.nezha/models.json` + 手动添加（一等公民）**：
   - 设置面板允许手填模型 id（从 CC Switch / Claude Code `/model` 列表复制，如 `ccs-claude-kimi--k3.2-flash[1m]` 或任意 Claude Code 支持的模型名）；保存时经 `normalize_model_id` 归一（剥 `[1m]` 进 `oneM` 字段），`source="manual"`。
   - 即使完全没有 CC Switch 或非聚合模式，手动模型照样可用。
2. **`~/.claude/settings.json` 的 `env`（兜底 + 状态判断，只读）**：
   - 只解析白名单键：`ANTHROPIC_BASE_URL`（判断是否走 localhost 代理、提取端口）、`ANTHROPIC_MODEL` / `ANTHROPIC_DEFAULT_*_MODEL` + `*_MODEL_NAME` / `*_MODEL_DESCRIPTION`（当前别名默认指向与展示名）、`CLAUDE_CODE_SUBAGENT_MODEL`、`CLAUDE_CODE_AUTO_COMPACT_WINDOW`。
   - 若 `ANTHROPIC_DEFAULT_*_MODEL` 值本身形如 `ccs-claude-<key>--<model>[1m]`，也用 `normalize_model_id` 归一成候选（`source="settings-env"`）。**绝不读取或序列化 `env` 里的 `*_API_KEY` / `*_TOKEN` / `ANTHROPIC_AUTH_TOKEN` 等任何凭据键**（代码用白名单键名读取，不做全 map 拷贝打印）。
   - 每次打开设置/创建任务按 mtime 重新解析，不缓存死。
3. **CC Switch 聚合自动导入（可选加速器）**：
   - 读 `~/.cc-switch/live-state.json`：只取 `apps.claude.mode`、`apps.claude.stack.keys`（`stackKey -> providerId`）。**不读 `contract` 或任何含 key 字段**；若非 `proxy` 模式或 `stack.keys` 为空 → 跳过导入并返回 `stackModeActive=false`。
   - 用系统 `sqlite3` CLI **`-readonly -json`** 参数（Step 3 实测 `/usr/bin/sqlite3` 3.51 支持；注意 3.51 的默认文本输出会把控制字符如 `\x1f` 转义成可见文本 `^_`，所以不能用控制字符当行内分隔符，必须用 `-json` 输出！）执行（2s 超时，`spawn_blocking`；**不新增 rusqlite**）：
     ```sql
     SELECT id, name,
            json_extract(meta, '$.stackModels') AS stack_models,
            json_extract(meta, '$.apiFormat') AS api_format
     FROM providers WHERE app_type = 'claude';
     ```
     **直接在 SQL 里用 `json_extract` 只取 `stackModels` 与 `apiFormat` 两列**，连整段 `meta` 字符串都不拉出数据库（比拉 meta 再本地筛更严格）。
   - Rust 端按 JSON 数组反序列化这 4 列（忽略任何多余字段），从 `stack_models` JSON 字符串数组中只取元素的 `model` 字符串与 `oneM` 布尔；`apiFormat` 非空且 ≠ `"anthropic"` 时跳过。绝不解析/打印 `settings_config`、token、`contract.key`。只有 `provider.id` 出现在 `stack.keys` 值集合里的行才拼聚合候选：`id = "ccs-claude-" + stackKey + "--" + stackModel`（用 `stack.keys` 的键名 `stackKey` 拼），`label = "<provider name> · <stackModel>"`，`oneM = stackModel.oneM`，`provider = stackKey`，`source = "cc-switch-stack"`。
   - sqlite3 不可用 / DB 被锁 / schema 变了 / 解析失败 → 跳过本来源，返回 `ccSwitchAutoImportError: "..."`（仅一句脱敏提示）并在 UI 标注「自动导入不可用，可手动添加模型 id」，不影响其他来源。
4. **不用代理 `/v1/models`**（本机实测返回空数组 `{"data":[]}`）。
5. **可用性探测**（设置页「检测可用模型」按钮 + 单个「测试」按钮）：
   - 对每个待探测 `ModelProfile` 跑 `claude -p "Reply with exactly: OK" --model <model_cli_arg(profile)> --output-format json --permission-mode plan --tools "" --no-session-persistence`，超时 25s、**并发 1**（S0 实测快时 1.6–3.2s，慢时 6–12s）。
   - 解析外层 JSON `is_error == false` 且退出码 0 → 记 `verifiedAt`、清 `lastProbeError`；失败记 `lastProbeError`（脱敏截断）并标灰提示。结果缓存 10 分钟，只在对用户显式点击或明确未验证时跑，**不在每次打开面板时自动连发模型请求烧额度**。
6. **代理健康与运行模式检查**：`ANTHROPIC_BASE_URL` 指向 localhost 时，对端口做 1s TCP 探测；`models_get_state()` 返回 `proxyHealthy`、`stackModeActive`、`baseUrl`、`mode`。若传了 `modelId` 但 `stackModeActive == false`（用户切出了聚合模式）→ 前端提示「CC Switch 当前非聚合模式，指定聚合模型可能不可用」，允许一键改用「自动（不传 --model）」；若 `--model` 任务「从未产生会话即 failed」（`docs/状态机.md` 判据），UI 提供**一键「去掉指定模型重试」**（不做无提示静默降级掩盖配置错误）。

---

## 6. 针对本机「Ollama + Kimi」的档位建议

> **用户两档制决策（2026-12-25 拍板）**：用户当前只有 DeepSeek（Ollama `deepseek-v4.1-flash`，量大管饱）和 Kimi 两个模型，明确「分两档就够了：Kimi 干高级的，DeepSeek 做低级的；判断模型、快速模型、基础的事情都用 DeepSeek，只有特别高级的才用 Kimi」。因此落地规则为：
> - **UI 只露出两档**，且选项文案直接带真实模型名（不写看不懂的 `fast/standard/deep` 黑话）：
>   - 「**基础 / 快速**」→ 存内部 `fast`（映射 `tiers.fast`，默认 `ccs-claude-ollama--deepseek-v4.1-flash`）；
>   - 「**高级 / 复杂**」→ 存内部 `deep`（映射 `tiers.deep`，默认 `ccs-claude-kimi--k3.2-flash`）。
> - 具体模型列表保留在下拉下方供单独手选；「自动」选项文案明确为「沿用默认映射（不传 `--model`）」。
> - **`tiers.standard` 与 `tiers.fast` 永远同步**（首次默认生成即如此，`ModelRoutingPanel` 保存时强制把 `tiers.standard` 设为 `tiers.fast`），保证任何引用 `standard` 的逻辑也都走 DeepSeek。
> - 角色默认值：`router` / `subagent` 默认 `fast`（DeepSeek，判断与子代理量大省额度）；`planner` 默认 `deep`（Kimi）；`reviewer` 默认 `deep` 且 `reviewCrossModel=true`（与执行模型交叉）。
> - 难度阈值默认改为 **`fastUpToDifficulty: 3`、`deepAtDifficulty: 4`**（Step 9 启用自动难度选模型时：难度 1–3 走基础快速 DeepSeek，难度 ≥4 才上 Kimi）。
> - **角色「默认」与「显式关闭」语义区分**：`roles.* = None`（undefined）= 用角色默认；`roles.* = Some("")`（UI 选「不指定 / 关闭覆盖」）= **显式关闭**（例如 `subagent` 返回 `None` 不注入 `CLAUDE_CODE_SUBAGENT_MODEL`）。`normalize_policy` 必须保留 `Some("")` 不被抹成 `None`。

两个来源都是 Anthropic 协议、`oneM: true`（加 `[1m]` 客户端拿 1M 窗口），聚合模式按模型名分工。**`ModelPolicy` 里存的 `tiers.*` / `roles.*` 一律存基础 `id`（不含 `[1m]`）**，传 CLI 时由 `model_cli_arg` 补后缀：

| 档位 / 角色 | 默认选择规则（不写死具体 stackModel，按 §5 动态导入结果匹配） | 当前本机示例（2026-12-24 晚实测状态，随时可能被 CC Switch 修改） | 理由 |
|---|---|---|---|
| `tiers.fast` | 优先选 stackKey 为 `ollama` 且 `supportsTools != false` 的 `ModelProfile`；找不到再选延迟低/`costTier=low` 的；都没有则留 `""`（不传 `--model`） | `ccs-claude-ollama--deepseek-v4.1-flash`（`oneM: true`） | 探测快、成本低；承担命名 / worklog / 规则提炼 / 摘要 / 路由 / 子代理等高调用量任务 |
| `tiers.standard` | 两档制下始终跟随 `tiers.fast`（保存 UI 时强制同步） | 同 `fast`（当前 `ccs-claude-ollama--deepseek-v4.1-flash`） | 「只要不是特别高级都走 DeepSeek」，避免普通任务意外走 Kimi |
| `tiers.deep` | 默认选与 `fast` 不同来源的模型（如 Kimi）；用户可在面板改配 | `ccs-claude-kimi--k3.2-flash`（`oneM: true`） | 高级 / 复杂任务专属档 |
| `roles.router` | 默认 `"fast"` | 解析到 `tiers.fast` | 路由 JSON 小输出，用 `fast` + 20s 超时 + `$0.3` 预算护栏 |
| `roles.planner` | 默认 `"deep"` | 解析到 `tiers.deep` | S5 协同启用 |
| `roles.reviewer` | 默认 `"deep"`；`reviewCrossModel=true` 时优先与 Executor 不同 provider/model | Executor=Kimi → Reviewer 选 Ollama profile；反之亦然 | 交叉复核减少同模型自我确认偏差 |
| `roles.subagent` | 默认 `"fast"` | `tiers.fast` | **S0 G0.3 已实测 `CLAUDE_CODE_SUBAGENT_MODEL` 传聚合基础名可覆盖生效**；若该 profile `oneM=true`，默认也用 `model_cli_arg`（带 `[1m]`）或保守退回基础名（Step 3 实现时以单测 + 一次实测确认记录为准） |

补充：
- 模型名一律以「当前 §5 发现的候选 + 手动添加且探测通过的」为准：S0 当天已发生 `k3.1-pro-highspeed` 从 `stackModels` 消失、`settings.json` 四个别名改写为带 `[1m]` 聚合名、`CLAUDE_CODE_SUBAGENT_MODEL` 被取消设置的变化——证明**只能动态发现，绝不写死**。
- 若「Ollama」还包含**本机 `localhost:11434` 的小模型**：只适合放 `fast` 的离线兜底（命名/摘要）；若工具调用不稳定设 `supportsTools: false`，不进 `standard/deep` 主任务档。
- 若某模型不支持图片：`supportsVision: false`，带图任务路由时跳过它并回落到支持图片的档位。
- CC Switch 的自动故障转移（`auto_failover_enabled`）目前关闭。约定：**同档故障转移交给 CC Switch（用户可自行打开），跨档降级（deep→standard）由 Nezha 做**；Nezha 只对「任务尚未产生任何会话记录/输出就失败」做一次降级或「去模型重试」（UI 可见，不静默掩盖错误）。
- 聚合模式下别名（`claude-opus-5` 等）只是「当前供应商默认模型」入口；要精确指定模型一律用 `ccs-claude-<stackKey>--<stackModel>`（按需 `model_cli_arg` 加 `[1m]`）。

---

## 7. 成本与统计

- 所有模型事件统一写 **telemetry `model` domain**（`~/.nezha/telemetry/events/model/<date>.jsonl`）：`model.routed`、`model.actual_used`、`model.fallback`、`model.probe` 等（字段见 `docs/observability-log.md` §4.3）。模型模块不维护自己的独立事件流水文件。
- 实际模型从会话 JSONL `message.model` 聚合（S0 G0.5 实测它等于 `--model` 传入串含 `[1m]`；用户会话内 `/model` 切换也能统计到）；统计模型维度时同时给出 `baseModelIds`（剥 `[1m]`）以便和 CC Switch `proxy_request_logs.request_model`（不含 `[1m]`）对账。
- `dailyDeepLimit` / 每任务 token 预算：从 `analytics.rs`（已有会话 JSONL token 指标）与 CC Switch 用量看板对账；超限自动降 `standard` 并在 UI 提示。headless 辅助调用另受 `--max-budget-usd` 保护（注意客户端按列表价估算，作近似护栏）。
- 难度判定失败或 Router 不可用 → 默认 `standard`，**不自动上 deep**。

---

## 8. 不与 CC Switch 打架的注意事项

- **不改 `~/.claude/settings.json` 的模型/env 配置**：Nezha 模型路由与 headless 调用只读解析 `settings.json` 的白名单 env 键 + 每进程传 `--model` / env / 参数。
  - **现状如实说明（避免文档与代码打架）**：Nezha 现有的 `hooks::ensure_installed()` 为了支持「在 Nezha Shell 终端里手动敲 `claude` 也上报事件」，目前同时做了两件事：① 生成 `~/.nezha/hooks/claude-settings.json` 供任务用 `--settings` 传入；② 往 `~/.claude/settings.json` 注入带 `_nezha_managed` 标记的 hooks 项（源码注释承认因此任务的 hook 会触发两次）。**这与 CC Switch 共存在一个风险**：CC Switch 切换供应商/同步配置重写 `settings.json` 时可能覆盖掉这些 hook（重启 Nezha 才恢复），或反过来把 hook 项带到别的配置快照里。
  - **本次方案的对策（不扩大改动面）**：① 模型路由绝不往 `~/.claude/settings.json` 写任何键；② 新增设置开关 `claude_global_hooks`（默认 `true` 维持现状；关掉后 `ensure_installed` 只写 Nezha 自有 `claude-settings.json` 并调用 `uninject` 清理带 marker 的全局 hook 项，代价仅是 Shell 终端里手动敲的 `claude` 不再上报 hook）；③ **所有 hook 事件统一在 `nezha-hook.mjs` 内用 `wx` 锁去重**（见 `docs/autonomy-architecture.md` §5.5 与 `precheck-report.md` G0.2），因此即使 `--settings` 与全局 settings 同时触发，stdout `additionalContext` 也只输出一份、`events.jsonl` 只写一行。
- **CC Switch「项目快照 / 通用配置同步」与项目文件**：CC Switch 可能管理供应商、MCP、Skills 或记忆文件快照。约定：
  - Nezha 规则主数据只放 `~/.nezha/autonomy/rules/*.json`，`CLAUDE.md` 托管区块只作受保护的投影（纯 `@AGENTS.md` 指针文件跳过不写；手改冲突即停写；每次写前备份；托管区块边界为 `<!-- nezha:rules:start:v1 ... -->` / `<!-- nezha:rules:end:v1 -->`）。
  - Nezha 按需 MCP / Skill 默认用 **task 级 `--mcp-config` / `--plugin-dir` / 专属 `--settings`**（见 `autonomy-architecture.md` §6.5），**默认不改项目 `.mcp.json`、不依赖往共享 `claude-settings.json` 写 `permissions.deny`**，从根源避开 CC Switch 快照与 Nezha 能力安装互相覆盖。
- 不把此前已移除的 Codex / Kimi 独立 agent 适配重新带回（见 `AGENTS.md`）；Kimi 在这里是经 Claude Code + CC Switch 的 Anthropic 兼容通道使用，不是独立 agent 链路。

---

## 9. 实施顺序（映射到 Step 计划）

| 阶段 | 对应 Step | 交付 |
|---|---|---|
| **最小模型路由** | **Step 3（S1 后半）** | `model_provider.rs`：手动添加（一等公民）+ `~/.claude/settings.json` env 白名单兜底 + 可选 `live-state` `stack.keys` + `sqlite3 -readonly` 只读 `providers(id,name,meta)` 中 `meta.stackModels`/`apiFormat` 导入 → 基础 `id`（无 `[1m]`）+ `oneM` 字段；`normalize_model_id` / `model_cli_arg` / `resolve_profile_for_role` 纯函数；`~/.nezha/models.json`；`Task` 加 `modelId`（基础 id）/`modelTier`（TS + Rust 同步，`dto_fields_match_frontend_task` 把关）；`build_claude_cmd` 与 `run_task/resume_task/fork_task` 支持可选 `model_id`/`subagent_model`（不碰 PTY 其他逻辑）；`agent_assist` 支持 `model`（命名走 `fast`）并抽 `run_headless_assist`（`--json-schema` → `structured_output`、降级解析、`--max-budget-usd`）；任务创建模型选择 UI（自动/档位/具体）+ 设置页「模型路由」面板（显示代理与聚合状态、手动增删、可用性探测按钮、指定模型失败「去掉模型重试」）。Step 3 末构建替换 `/Applications/NeZha.app`（S1 里程碑）。 |
| **按难度自动选模型** | **Step 9（S4a）** | **两档决策落地口径（2026-12-25 对齐）**：① **统一入口 Dispatcher 的 `create_new`**：走 LLM Router 时直接复用同一调用输出的 `difficulty(1–5)` 按 `ModelPolicy.thresholds`（默认 `fastUpToDifficulty=3` / `deepAtDifficulty=4`）映射到 `fast`（1–3 档 → `tiers.fast` DeepSeek）或 `deep`（≥4 → `tiers.deep` Kimi），中间档若存在映射 `standard`（两档下 `standard==fast`）；`/new` 短路、无候选直接新建等**未调 Router LLM** 的分支用 0ms 本地纯函数 `heuristic_difficulty(prompt)`（长度与重构/并发/迁移/跨服务/安全等复杂度信号组计分，默认保守偏基础档）估难度。结果同时填 `RouteDecision.modelTier` 与具体基础 `modelId`（前端 `pty.rs` 直接传 `--model`），在 `reason` 附「难度 X → 基础/高级模型」可解释文案，并打 `model.routed { reason: "difficulty_auto", modelId, modelTier, difficulty }`。**显式 `/fast` `/deep` `/standard` `@model:` 永远优先**，不参与自动选档。② **路由 LLM 异常/超时/未给难度**：`tier_for_difficulty(None, policy)` **默认回 `standard`（不上 `deep`）**。③ **已有会话不硬切模型**：`continue_active` / `resume_inactive` 默认沿用原会话模型（`task.modelId`），不在长会话中途硬换模型（FR-26）。**例外（用户显式指定模型优先）**：用户在统一入口用自然语言明确说「用 Kimi / DeepSeek / 高级 / 快速模型」（或显式模型指令）时，`resume_inactive` 用该模型 `resumeWithPrompt` 启动；若 Router 把带显式模型指定的需求判给 `continue_active` 活跃会话，为尊重指定模型改为按该模型新建任务执行，绝不在运行中的 PTY 硬切 `--model`。④ **手动新建弹窗 `NewTaskDialog`**：保持用户已拍板的两档手选与默认「自动（不传 `--model`）」不变（该弹窗创建时尚无提示词可评估难度）。⑤ **`roles.reviewer` 交叉模型**：`resolve_profile_for_role(..., "reviewer", ..., Some(executorId))` 在 `reviewCrossModel=true` 且解析结果与 Executor 相同且存在其他 `supportsTools != false` 模型时自动换成交叉模型（供 Step 10 G1 审计与 Step 13 协同调用）。纯函数与辅助计算命令 `models_evaluate_difficulty` 同时暴露。 |
| **成本与画像硬化（后续）** | Step 12–13 及以后 | `dailyDeepLimit` / 单任务 token 预算（`analytics.rs` 对账 + 客户端估算护栏）；模型 A/B 对比报告（按模型：任务数/返工/耗时/token）；`supportsTools`/`supportsVision` 路由约束；无 `sqlite3` 环境的纯手动模型模式完善。 |

### 实施前核对（S0 已全部完成，详情见 `docs/precheck-report.md`）
1. ✅ **`claude --model <id>` 聚合模型可调通**：已实测通过（claude 2.1.280，2026-12-24）：当前有效聚合模型（动态读取，如 `ccs-claude-ollama--deepseek-v4.1-flash` 与 `ccs-claude-kimi--k3.2-flash`）基础名与 `[1m]` 后缀均返回正确内容、代理 200；stderr 的 `[claude-code:unrecognized_model]` 仅为提示。注意原 `k3.1-pro-highspeed` 当晚已从 `stackModels` 消失，**不得硬编码进默认值代码**（只作历史记录/测试夹具字符串）。
2. ✅ **进程 env `CLAUDE_CODE_SUBAGENT_MODEL` 聚合名覆盖**：已实测通过（G0.3：主 Kimi、子代理 Ollama，`modelUsage` 与 `proxy_request_logs` 双重确认）。子代理 env 对 `oneM=true` profile 默认传 `model_cli_arg`（带 `[1m]`），Step 3 实现时顺手做一次子代理带 `[1m]` 复核，若代理不兼容子代理 `[1m]` 则退回基础名（基础名已验证）。
3. ✅ **会话 JSONL `model` 字段**：为 `message.model`，取值 = **传给 CLI 的模型串原样**（含传入的 `[1m]` 后缀），非上游裸模型名；统计时保留原始 `modelIds` 并提供剥 `[1m]` 的 `baseModelIds` 供对账；旁路子代理行 `isSidechain == true`。
4. ✅ **`contextWindow` 与 1M 窗口**：不带 `[1m]` 客户端报 `200000`；**加 `[1m]` 后缀后 `modelUsage.contextWindow = 1000000`**（Ollama 与 Kimi 均已实测 200），代理自动剥 `[1m]` 路由。因此用 `model_cli_arg` 加后缀解决，**Nezha 不设置 `CLAUDE_CODE_MAX_CONTEXT_TOKENS`**。
5. ✅ **`--json-schema` 与 `--max-budget-usd`**：Ollama 与 Kimi 均支持，外层 JSON 返回已校验的 `structured_output` 对象（`is_error=false`, `subtype="success"`）。预算参数是客户端列表价估算护栏，默认 worklog `$0.5`、router `$0.3`、G1 audit `$2.0`，不要设过低导致正常小任务被误截断；Router 超时默认 **20s**（实测小 schema 调用端到端 5.7–11.9s）。
