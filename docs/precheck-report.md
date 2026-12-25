# Nezha 自主能力 S0 预检报告（G0 实测）

> 日期：2026-12-24（晚 22:19–22:45 实测）
> 环境：macOS Apple Silicon · Claude Code **2.1.280** · CC Switch **v4.0.44**（proxy/stack 聚合模式，本地代理 `127.0.0.1:15721`）· sqlite3 CLI **3.51.0**
> 隔离与清理：所有临时 hook 脚本、settings 文件、日志均放 `/tmp/nezha-precheck-*`（已删除整个目录）；测试用 `--session-id` / `-p` 会话产生的 2 个探针 JSONL 文件已按精确路径删除并确认不存在；未向 Nezha `tasks.json` 写入任何任务；未修改 `~/.claude/settings.json`、`~/.claude.json`、CC Switch 任何文件（`~/.claude.json` 中也未新增 precheck 项目条目）。
> 结论：**G0.1–G0.9 全部完成并有明确结论；无未决阻塞项。** 预检中发现 6 个对方案有实质影响的细节（见 §3），已全部并入各权威文档。

---

## 1. 基线与逐项实测结果

### G0.1 改动前基线测试（全绿）

| 项 | 命令 | 结果 |
|---|---|---|
| Rust | `cargo test --manifest-path src-tauri/Cargo.toml` | **83 passed; 0 failed; 0 ignored**（lib 测试 83；main.rs 0；doc-tests 0） |
| 前端 | `pnpm test` | **56 个测试文件全过，388 tests passed**（8.58s；jsdom 有已知 `HTMLCanvasElement.getContext` 提示噪音，非失败） |
| ESLint | `pnpm lint`（`eslint src --max-warnings 0`） | 通过，0 warning |

### G0.2 Hook stdout `additionalContext` 与双触发去重（通过，采用主用 `UserPromptSubmit`）

临时脚本模拟「解析 stdin → `eventDir/.locks/<sha256(dedupKey)>.lock` 以 `fs.writeFileSync(..., { flag: "wx" })` 独占创建（抢不到立即 `exit 0`，不写 stdout/日志）→ 赢家写 `events.jsonl` 并输出 `{"hookSpecificOutput":{"hookEventName":<ev>,"additionalContext":"PROBE_MARKER=<marker>"}}`」；通过临时 `--settings <file.json>`（只挂被测事件）传给 `claude -p`（`--model ccs-claude-ollama--deepseek-v4.1-flash --output-format json --permission-mode plan --tools "" --no-session-persistence`）。

| 测试 | 实测结果 | 判定 |
|---|---|---|
| **8 进程并发同 payload**（纯本地） | 8/8 全部 `exit 0`；**恰好 1 个**进程 stdout 非空；`events.jsonl` **恰好 1 行**；总耗时 **68ms** | 通过（解决 `--settings` + 全局 settings 双触发） |
| **`UserPromptSubmit`** 注入 | `is_error=false`，模型原样回复 `UPS_7F3A`（标记完整进入上下文），墙钟 8.30s | **主用注入事件确认可用** |
| **`SessionStart`** 注入 | `is_error=false`，模型原样回复 `SS_9B2C`，墙钟 7.29s | 备用/首次启动场景可用（本方案默认不用它注规则，避免与 `CLAUDE.md` 重复） |
| `UserPromptSubmit` payload keys | `["cwd","hook_event_name","permission_mode","prompt","prompt_id","session_id","transcript_path"]` | **`prompt` 字段存在**；另有 **`prompt_id`**（原生唯一提交 id，作去重首选 key） |
| `SessionStart` payload keys | `["cwd","hook_event_name","session_id","source","transcript_path"]` | `source` 区分 startup/resume/clear/compact |

- `dedupKey` 最终规则：`UserPromptSubmit` = `session_id + ":" + (prompt_id || sha256(prompt)前16)`；`PostToolUse` = `session_id + ":" + (tool_use_id || sha256(tool_name+tool_input)前16)`；其他事件 = `session_id + ":" + event + ":" + floor(now/3000)`。

### G0.3 子代理 `CLAUDE_CODE_SUBAGENT_MODEL` 聚合名覆盖（通过）

- 主模型 `--model ccs-claude-kimi--k3.2-flash`；进程 env `CLAUDE_CODE_SUBAGENT_MODEL=ccs-claude-ollama--deepseek-v4.1-flash`；`--agents` 定义无工具 `probe_sub`，`--permission-mode plan --allowedTools Agent Task`。
- 结果：`is_error=false`、`result="SUB_OK"`、墙钟 13.55s（`duration_api_ms=9657`，2 turns）。
- `modelUsage` 同时出现两个模型（说明主/子代理分别统计）：
  - 主：`ccs-claude-kimi--k3.2-flash`（input 7604 / output 1029）
  - 子：`ccs-claude-ollama--deepseek-v4.1-flash`（input 653 / output 51）
- CC Switch `proxy_request_logs` 同窗口新增行同时包含两条 `request_model`（均 200）：
  `ccs-claude-kimi--k3.2-flash` → `model=k3.2-flash`；`ccs-claude-ollama--deepseek-v4.1-flash` → `model=deepseek-v4.1-flash`。
- **结论**：`CLAUDE_CODE_SUBAGENT_MODEL` 传进程 env 可以直接覆盖 `settings.json`（本机 settings 当前该项未设值）并用聚合名路由，无需改全局文件。

### G0.4 1M 上下文窗口（通过：用模型名 `[1m]` 后缀，**不改** `CLAUDE_CODE_MAX_CONTEXT_TOKENS`）

- 不带 `[1m]`：`--model ccs-claude-ollama--deepseek-v4.1-flash` → `modelUsage` 中 `contextWindow = 200000`。
- 本机 CC Switch 当前写入 `~/.claude/settings.json` 的四个别名已经是带 `[1m]` 的聚合名（`ANTHROPIC_DEFAULT_*_MODEL = "ccs-claude-ollama--deepseek-v4.1-flash[1m]"`）。据此补测：
  - `--model "ccs-claude-ollama--deepseek-v4.1-flash[1m]"` → `is_error=false`、`result="OK"`、墙钟 6.74s；`modelUsage` **`contextWindow = 1000000`**；代理日志 `request_model = ccs-claude-ollama--deepseek-v4.1-flash`（**代理自动剥离 `[1m]`**）、上游 `model = deepseek-v4.1-flash`、status 200。
  - `--model "ccs-claude-kimi--k3.2-flash[1m]"` → `is_error=false`、`result="OK"`、墙钟 3.22s；`contextWindow = 1000000`；代理 `request_model = ccs-claude-kimi--k3.2-flash`、上游 `model = k3.2-flash`、status 200。
- **最终设计决策**：
  1. `ModelProfile.id` 存**不含 `[1m]` 的基础聚合名**（如 `ccs-claude-kimi--k3.2-flash`），配 `oneM?: boolean`（自动导入取自 `stackModels[].oneM`；手动粘贴带 `[1m]` 的 id 时自动剥后缀并设 `oneM=true`）。
  2. 统一由 `model_cli_arg(profile)` 计算真正传给 `--model` / `CLAUDE_CODE_SUBAGENT_MODEL` / `agent_assist --model` 的字符串：`oneM == true` 时返回 `id + "[1m]"`，否则返回 `id`。
  3. **不需要、也不去设置 `CLAUDE_CODE_MAX_CONTEXT_TOKENS`**（`[1m]` 已让客户端原生拿到 1,000,000 窗口，上游 env 保持 CC Switch 管理）。
  4. 统计与对账注意：JSONL `message.model` 记录的是**传给 CLI 的原始模型串（含 `[1m]`）**，而 CC Switch `proxy_request_logs.request_model` 是**去掉 `[1m]` 的基础名**——跨源对账时先 `strip_suffix("[1m]")` 归一。

### G0.5 会话 JSONL 字段结构（已用真实文件核对）

1. **assistant 行**：`type="assistant"`，`message` 内含 `content`（数组：`{type:"text", text}` / `{type:"tool_use", id, name, input}`）、`model`、`stop_reason`、`usage`；顶层含 `isSidechain`（布尔，子代理旁路为 true）、`timestamp`、`sessionId`、`uuid`。
   - `message.model` 实测值 = `ccs-claude-ollama--deepseek-v4.1-flash`（与 `--model` 参数一致；带 `[1m]` 调用会带后缀）。
2. **tool_use block**（在 `message.content[]` 内）：keys = `["id","input","name","type"]`；**`input` 实测为 JSON 对象**（如 `{"command":"echo ...","description":"..."}`；兼容字符串形式的旧 fixture）。
3. **tool_result block**（在 `type="user"` 行的 `message.content[]` 数组元素里）：keys = `["content","is_error","tool_use_id","type"]`。
   - **错误标志在 block 的 `is_error`**（布尔），不在顶层记录上；顶层另有 `toolUseResult`（对象）与 `sourceToolAssistantUUID`。
   - `block.content` 实测为字符串，解析时兼容数组文本块。
4. **用户文本行过滤陷阱**：真实 JSONL 里 `/exit` 等本地命令会产生 `content` 以 `<local-command-caveat>` / `<command-name>` / `<local-command-stdout>` 开头的字符串记录，部分带 `isMeta: true`、`origin`、`promptSource`、`turnOrigin`、`promptId`。
   - **`extract_task_facts` 抽取 `user_messages` 时必须过滤**：`isMeta === true`、`<local-command-` 或 `<command-name>` 前缀、以及含 `tool_result` block 的条目；主对话 assistant 摘要过滤 `isSidechain === true`。

### G0.6 CC Switch 只读解析与 sqlite3（通过）

- `/usr/bin/sqlite3` 存在（3.51.0），`sqlite3 -readonly /Users/example/.cc-switch/cc-switch.db "SELECT id, name, meta FROM providers WHERE app_type='claude';"` 返回 exit 0，**9ms**，stderr 为空；Python `uri=True` `file:...?mode=ro` 同样可用。
- **只取白名单**：SQL 只查 `id, name, meta`；内存中 `json.loads(meta)` 后**只读取 `stackModels`（与 `apiFormat`）字段**，绝不读取/打印 `settings_config`、token、`contract.key`。
- `live-state.json` `apps.claude.mode == "proxy"`，`stack.keys` = `kimi`、`ollama`。
- 代理 `/v1/models` 仍返回空数组，不用于枚举。

### G0.7 `--model` 聚合名路由复核（通过，本轮多次复验）

- 本轮 G0.2/G0.3/G0.8/G0.9 全部任务都通过 `--model` 指定聚合名运行成功并落代理日志 200；`[1m]` 后缀形式同样 200。
- 老聚合名失效风险实例：此前测过的 `k3.1-pro-highspeed` 已不再出现在 `providers.meta.stackModels` 里（当前是 `k3.2-flash`），因此**严禁硬编码默认模型 id**，必须按 §G0.6 动态发现 + `models.json` 配置覆盖。

### G0.8 `--json-schema` + `--max-budget-usd`（通过：两个模型都原生返回 `structured_output`）

- 参数：`--output-format json --json-schema '<JSON Schema>' --max-budget-usd 0.2 --permission-mode plan --tools "" --no-session-persistence`。
- 外层 JSON 新增关键字段 `structured_output`（对象，已按 schema 校验后的结果），同时 `result` 是序列化后的 JSON 字符串、`subtype = "success"`、`is_error = false`。
- 实测结果：

| 模型（`--model`） | 墙钟耗时 | `structured_output` | 外层 `total_cost_usd`（客户端估算值） |
|---|---|---|---|
| `ccs-claude-ollama--deepseek-v4.1-flash` | 11.94s | `{"difficulty":1,"risk":"low","task_type":"code_rename"}` | 0.146 |
| `ccs-claude-kimi--k3.2-flash` | 5.68s | `{"difficulty":2,"risk":"medium","task_type":"refactor"}` | 0.089 |

- **决策**：
  1. `run_headless_assist` 默认加 `--output-format json` + 业务对应 `--json-schema`，解析 **`structured_output`**（若缺失再解析 `result` JSON 字符串），再失败降级标签解析；若进程 `is_error=true` 或 schema 报错（非超时）允许去掉 `--json-schema` 重试 1 次。
  2. `--max-budget-usd` 作为客户端侧预算护栏（注意它按 Claude 列表价估算成本，代理订阅/第三方计价下是近似护栏而非精确账单）：默认值不宜太小（一次几行的小 schema 请求估算已达 $0.089–0.146），建议 **worklog 默认 0.5、Router 路由 0.3、G1 审计 2.0**（均可配置，写 `models.json` / `settings`）。
  3. **Router 超时默认值从原拟 8s 调整为 20s**（实测带 schema 小请求端到端 5.7–11.9s，8s 会频繁误超时触发 fail-closed）；UI 显示「正在路由（可取消）」，超时走候选确认，绝不盲发。

### G0.9 交互式唤醒带 prompt 与 bracketed paste 多行投递（通过；发现目录信任弹窗边界）

- 在已信任目录（`/Users/example/Downloads/GitCode/nezha`，仅做纯文本回复，`--tools "" --permission-mode plan`，测后删除本次 `<SID>.jsonl`）用 Python 标准库 `pty` 伪终端（winsize 40×140）实测：

| 阶段 | 命令 / 动作 | 结果 |
|---|---|---|
| P1 指定 session-id + 位置 prompt | `claude --session-id <uuid> "Reply with exactly: FIRST_OK" --model ...` | **14.0s** assistant 回复 `FIRST_OK`；`/exit` 干净退出 |
| P2 resume + 位置 prompt | `claude --resume <uuid> "Reply with exactly: RESUME_OK" --model ...` | **5.9s** 同一会话追加新 user prompt，assistant 回复 `RESUME_OK` |
| P3 resume 后 bracketed paste 多行中文 | 起 `claude --resume <uuid> --model ...`（不带 prompt），TUI 静置后写 `\x1b[200~第一行：多行中文粘贴测试\n第二行：请只回复 PASTE_OK\x1b[201~`，0.4s 后写 `\r` | JSONL 新增**单条** user 消息且完整保留换行 `第一行：…\n第二行：…`，assistant 回复 `PASTE_OK`；总耗时 **12.3s**（含重新启动 TUI） |

- **关键实现落点（修正此前 A1 描述中的参数隐患）**：
  - 现有 `pty.rs::resume_task` 第 4 个参数 `_prompt` 未使用，且 `App.tsx::invokeResumeTask` 目前传的是 `prompt: task.prompt`（旧 prompt）！
  - 因此**不能直接把现有 `prompt` 参数改成「非空就传给位置参数」**（否则用户手动点「恢复」会把旧首条 prompt 重发一遍！）。
  - **改为给 `run_task` / `resume_task` / `fork_task` 统一新增独立可选参数 `initial_prompt: Option<String>`（`#[serde(default)]`，camelCase 前端传 `initialPrompt`）**：
    - `run_task` 现有行为保持（`task.prompt` 作为主 prompt 逻辑不动，或统一收敛为内部同一参数由调用方传值——实施时保证手动路径传参不变）；
    - `resume_task` **仅当 `initial_prompt` 为非空 `Some`** 时在 `claude` 参数末尾追加位置参数 `initial_prompt`（`--resume` 与 `--session-id` 两条分支都已验证支持位置 prompt）；`None` 时维持现状（纯恢复进交互界面）。
    - 手动 `invokeResumeTask` 不传 `initialPrompt`（保持原样）；Dispatcher 的 `resume_inactive` 传 `initialPrompt = 本次新需求`。
  - `continue_active`（会话已在跑、无需 resume）走 `send_input`：`\x1b[200~<text>\x1b[201~` 后隔 50–150ms 再发 `\r`（文本内换行不会提前提交）。
- **新发现的边界：未信任目录的信任确认弹窗（Trust Dialog）**
  - 在未信任目录 `/tmp/nezha-precheck/pty-work` 首次启动交互 `claude` 时，TUI 停在「Quick safety check: Is this a project you created or one you trust?」，**默认选中 `❯ No, exit`**（选「Yes, I trust this folder」需下方向键 + Enter），期间不会创建会话、不会执行 prompt。
  - **对策（写进 Dispatcher 安全需求）**：
    1. 路由决策与执行前只读检查 `~/.claude.json` 的 `projects[<canonicalPath>].hasTrustDialogAccepted === true`（真实路径 `/private/tmp` 与 `/tmp` 做 canonicalize 匹配）。
    2. 未信任时**绝不自动按键替用户通过信任确认**（信任弹窗是防恶意目录 hook/配置的防线）：已新建/跳转到该会话时不发送 prompt、提示「请先在终端里确认信任此目录」，或路由结果转 `clarify`/提示先在前台完成信任确认；已挂起的本次派发在检测到任务进入 `idle`（会话就绪）后询问/自动继续（设置项控制，默认跳转过去提示用户）。

---

## 2. 预检后方案选择汇总（后续步骤直接按此实现）

| 决策点 | S0 实测后最终选择 |
|---|---|
| 规则/踩坑动态注入事件 | **`UserPromptSubmit` `additionalContext`**（每轮可按最新输入匹配；靠 `inject-state.json` `lastHash` 只在变化时输出 + 排除 `nativeSynced` 常驻规则防重复） |
| Hook 双触发处理 | `eventDir/.locks/` 下 `wx` 独占锁（优先用 `prompt_id` / `tool_use_id` 做 key），输家零 stdout 零落盘直接 `exit 0` |
| `resume_inactive` 发需求 | `resume_task` 新增独立可选参数 **`initialPrompt`**，作为位置 prompt 传给 `claude --resume <sid> "<prompt>"`（不传则纯恢复） |
| `continue_active` 发需求 | `idle` / `awaiting_review` 时用 `send_input` 发 bracketed paste（`\x1b[200~...\x1b[201~`）+ 延时 `\r` |
| 模型 ID 与 1M 窗口 | `ModelProfile.id` = 无 `[1m]` 基础聚合名；`oneM: true` 时 `model_cli_arg` 拼 `id + "[1m]"` 传给 CLI/env；不设 `CLAUDE_CODE_MAX_CONTEXT_TOKENS` |
| 模型候选来源 | 手动添加（一等公民）+ settings env 兜底 + CC Switch `live-state` + `sqlite3 -readonly` 只读 `id,name,meta`（仅取 `stackModels`/`apiFormat`）动态导入；不硬编码 `k3.1-pro-highspeed` 等具体名 |
| 辅助模型输出协议 | `--output-format json` + `--json-schema` 解析 `structured_output`（降级 `result` 字符串 JSON / 标签解析），带 `--max-budget-usd` 护栏；worklog $0.5 / Router $0.3 / 审计 $2.0 默认值 |
| Router 超时 | 默认 **20s**（可配），超时/异常/JSON 不合规一律 fail-closed 到候选确认，不盲发 |
| 子代理模型覆盖 | 进程 env `CLAUDE_CODE_SUBAGENT_MODEL = model_cli_arg(subagentProfile)`（实测覆盖生效） |
| 目录未信任 | 只读查 `~/.claude.json` `hasTrustDialogAccepted`；未信任不代点信任，提示用户确认后再发 |
