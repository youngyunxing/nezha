# Claude Code 的 Hook 支持（最新版本）

- **描述**：Claude Code 当前版本的 hook 事件 / payload 字段 / 配置方式 / 信任机制，以及 Nezha 实际订阅哪些事件、为何这样映射，面向 hook 链路开发与排查。
- **标签**：`hooks`, `claude-code`, `event-watcher`, `session-discovery`, `input-required`, `references`

> 本文是**外部能力 + Nezha 用法**的对照参考。官方在快速迭代，事件清单以官方文档为准（[Claude](https://code.claude.com/docs/en/hooks)），本文聚焦「Nezha 依赖的子集 + 易踩的字段/信任差异」。截至 2026-06。
>
> Nezha 现在只接 Claude Code，其他进程的 hook 事件一律被 `nezha-hook.mjs` 丢弃。

---

## 1. 整体流程

Nezha 不直接调 agent API，而是给 agent 注入一个共享 hook 脚本，脚本把事件落盘成 `events.jsonl`，后端轮询解析后驱动任务状态。

```mermaid
flowchart TD
    subgraph install["安装期 (一次性)"]
      A["hooks::ensure_installed()"] --> B["写 ~/.nezha/hooks/nezha-hook.mjs"]
      A --> C["写 ~/.nezha/hooks/claude-settings.json<br/>(Claude 专用, --settings 传入)"]
    end
    subgraph run["任务运行期"]
      E["pty.rs 启动 agent<br/>注入 NEZHA_TASK_ID/EVENT_DIR/AGENT"] --> F["agent 触发 hook event"]
      F --> G["nezha-hook.mjs 读 stdin JSON<br/>守卫: 无 NEZHA_TASK_ID 则 exit 0"]
      G --> H["追加一行到<br/>~/.nezha/events/&lt;task_id&gt;/events.jsonl"]
      H --> I["event_watcher 增量读行"]
      I --> J["按 event 字段 dispatch<br/>→ task-status / task-session"]
    end
```

**代码路径：**

```
src-tauri/src/hooks.rs
  ├─ ensure_installed()              ← 安装入口:写脚本 + Claude settings
  ├─ build_claude_settings_value()  ← Claude: 仅含 hooks 的 JSON,经 --settings 传入
  ├─ claude_hooks_usable()              ← 三条满足(node+已装+版本)才信任 hook,否则回退轮询
  └─ CLAUDE_HOOK_MIN_VERSION        ← 版本门槛
src-tauri/src/nezha-hook.mjs
  ├─ pick(payload, ...keys)         ← 字段名多 key 兜底
  └─ agentFromPayload()             ← 只认 Claude；其他 agent 事件直接 exit 0
src-tauri/src/pty.rs
  ├─ build_claude_cmd() + --settings <nezha_claude_settings_path>
  └─ NEZHA_TASK_ID / NEZHA_EVENT_DIR / NEZHA_AGENT 环境变量注入
src-tauri/src/event_watcher.rs
  └─ dispatch()                     ← event → task-status / task-session 映射
```

---

## 2. Nezha 落盘的事件行（统一契约）

每次 hook 触发，`nezha-hook.mjs` 把 payload 归一成同一行写入 `events.jsonl`：

```json
{
  "ts": 1733300000000,
  "task_id": "<NEZHA_TASK_ID>",
  "agent": "claude",
  "event": "SessionStart | Stop | PostToolUse | ...",
  "session_id": "<会话 id>",
  "transcript_path": "<jsonl 路径>",
  "cwd": "<工作目录>",
  "tool_name": "<工具名>",
  "permission_mode": "<权限模式>"
}
```

> **注意**：`event` / `session_id` / `transcript_path` 这三个字段靠 `pick()` 多 key 兜底拉平（见 §3.2）。后端 `event_watcher::HookEvent` 只反序列化 `task_id / agent / event / session_id / transcript_path` 五个字段。`agent` 不是 `"claude"` 的一律不写入（其他 agent 的事件被脚本直接丢弃）。

---

## 3. 字段 / 规则详解

### 3.1 Claude Code 事件支持

Claude 当前版本的 hook 事件远超 Nezha 所需（含 `PostToolBatch`、`FileChanged`、`TaskCreated`、`SubagentStart`、`PermissionDenied`、`StopFailure`、`SessionEnd` 等数十个）。**Nezha 仅订阅 6 个**（`hooks.rs::CLAUDE_EVENTS`）：

| 事件 | Nezha 用途 | 触发时机要点 |
|------|-----------|-------------|
| `SessionStart` | 注册 session（matcher: `startup`/`resume`/`clear`/`compact`） | 会话开始/恢复；resume 时 `source=resume` 会再触发 |
| `UserPromptSubmit` | 复位 `input_required` → `running` | 用户提交 prompt，Claude 处理前 |
| `Notification` | 置 `input_required`（仅工具审批时即时） | matcher: `permission_prompt`/`idle_prompt`/`auth_success`。**`idle_prompt` 约空闲 60s 才触发**（见 §5 与 [[hook_claude_stop_badge_delay]]） |
| `PostToolUse` | 复位 `input_required` → `running` | 工具成功后；工具审批不触发 `UserPromptSubmit`，必须靠它复位 |
| `Stop` | 置 `awaiting_review`（本轮结束、等待查看） | AI 完成一轮响应。**Nezha 主要依赖项**，不靠 `Notification` 兜底 |
| `SubagentStop` | 不主动 emit，交 PTY exit monitor | 子代理结束，主代理仍在工作 |

Claude 端关键能力：
- **配置合并语义**：`hooks` 是数组型 key，跨 settings 来源 **concat + 按 command 去重**，不会覆盖用户 hook。Nezha 据此走 `--settings <自有文件>`，**完全不改用户 `~/.claude/settings.json`**。
- **退出码**：`exit 0` = 成功（stdout 可回传 JSON 决策/上下文）；`exit 2` = 阻断（对 `Stop`/`SubagentStop` 意味"继续工作"，须查 `stop_hook_active` 防死循环）。Nezha 脚本永远 `exit 0`，纯观测不干预。
- **handler 类型**：`command` / `http` / `mcp_tool` / `prompt` / `agent`。Nezha 用 `command`。

### 3.2 payload 字段名差异（最易踩）

`nezha-hook.mjs::pick()` 按优先级多 key 兜底，防止不同版本字段名漂移导致取到空值：

| 语义 | Claude 字段 | 兜底顺序 |
|------|------------|----------|
| 事件名 | `hook_event_name` | `hook_event_name` → `hookEventName` → `event` |
| 会话 id | `session_id` | `session_id` → `sessionId`，再退 `CLAUDE_CODE_SESSION_ID` 环境变量 |
| 转录路径 | `transcript_path` | `transcript_path` → `transcriptPath` |
| 权限模式 | `permission_mode` | `permission_mode` → `permissionMode` |

> **认人规则**：`agentFromPayload()` 只认 `hook_event_name` / `transcript_path` 为 Claude；缺少这两个字段的 payload 判为 `"other"` 并直接 `exit 0`。这样嵌套在 Claude 任务里的其他进程不会覆盖父任务的会话绑定。

### 3.3 Nezha 的 event → task-status 映射

`event_watcher.rs::dispatch()` 把归一后的 event 映射为任务状态：

```
SessionStart                       → handle_session_start (注册 session + emit task-session，不改状态)
Notification                       → 仅 permission_prompt / elicitation_dialog → input_required
                                     (idle_prompt 等忽略：那只是 Stop 后等输入 ~60s 的延迟通知，
                                      覆盖会把 Stop 已发的 awaiting_review 打掉)
UserPromptSubmit | PostToolUse     → running (复位 input_required；工具审批不触发
                                     UserPromptSubmit，只能靠 PostToolUse 复位)
Stop                               → awaiting_review (本轮结束、进程不退、等用户验收)
SubagentStop | 其它                → 不处理 (终态交 PTY exit monitor，覆写 done/failed)
```

> 除 hook 之外还有一处会写活动态：PTY spawn 成功时发一次 `idle`
> （run_task / resume_task / fork_task）。
>
> `Stop` 不立即发 `awaiting_review`：先等 PTY 输出安静 1s（上限 15s），因为 Stop 常比最后一段输出早到数秒，过早发会让「还在回复」的任务显示成「空闲待命」。等待期间新 prompt / 工具事件会让旧 Stop 作废。
>
> `emit_active_status` 带 `child_handles` 存活守卫：进程真退出后不再误发 `input_required`/`running`，终态统一归 PTY exit monitor。

### 3.4 注入方式

| 维度 | Claude |
|------|--------|
| 配置入口 | 命令行 `--settings <~/.nezha/hooks/claude-settings.json>` |
| command 形态 | 裸 `node "<script>"`(单字符串,跨 shell 安全) |
| 是否改用户配置 | **否**（自有文件，靠 merge 语义共存） |
| 升级/卸载幂等 | 删自有文件 + 清理旧版残留注入 |

---

## 4. 版本门槛（claude_hooks_usable 判定）

`hooks.rs::claude_hooks_usable()` 三条**同时**满足才信任 hook 链路、关掉轮询兜底；任一不满足回退 `/status` 轮询。版本号统一走 `app_settings` 的全局带缓存探测（不再读项目级 config）。

- 最低版本：`2.1.87`（`CLAUDE_HOOK_MIN_VERSION`）——沿用现代会话机制门槛（已具备 SessionStart/Notification/UserPromptSubmit）。命令走裸 `node "<script>"` shell form，跨平台/跨 shell 均成立，无需更高门槛。
- 三条件：① `node` 可用（`detect_node()`，realpath 绕开 nvm/asdf shim）② 已安装 hook ③ 版本 ≥ 门槛。

---

## 5. 错误处理与拒绝条件

| 条件 | 行为 | 后果 / 排查 |
|------|------|-----------|
| `node` 不在 PATH | `ensure_installed` 返回 `error="node not found"`，`claude_hooks_usable` 恒 false | 全部回退轮询；hook 脚本是 .mjs，无 node 无法运行 |
| Claude 版本 < 门槛 | `readiness.reason="version_too_low"`，`claude_hooks_usable`=false | 回退轮询 |
| hook 未安装 | `reason="not_installed"` | 回退轮询 |
| 取到空 `session_id` | `handle_session_start` 提前 return | session 注册不上。多 key + 环境变量兜底防御（§3.2） |
| **Claude 等输入角标晚 ~60s** | 误依赖 `Notification(idle_prompt)` 兜底 | `idle_prompt` 空闲约 60s 才触发；**必须用 `Stop` 即时驱动结束态**（实测 Stop→Notification 恰 +60s）。详见 [[hook_claude_stop_badge_delay]] |
| 脚本无 `NEZHA_TASK_ID`/`NEZHA_EVENT_DIR` | `nezha-hook.mjs` 立即 `exit 0` | 用户手动跑 agent 时零副作用（守卫设计） |
| 脚本内部任何异常 | catch 吞掉，`exit 0` | 绝不让 hook 失败阻塞 agent |
| **Windows 报 `hook exited with code 1`** | Node 读管道 stdin 到 EOF 抛 `EOF: end of file, read` 的 `'error'` 事件，无监听器 → 未捕获异常 → 进程 exit 1 | Unix 干净触发 `'end'`，Windows 抛 `'error'`（agent 写完 payload 关闭管道触发）。修复：`nezha-hook.mjs` 必须给 `process.stdin.on('error', finish)` + `process.on('uncaughtException', finish)`（finish 幂等，用已收 payload 落盘并 `exit 0`）。脚本落盘逻辑全在 try/catch 内，exit 1 永远来自 stdin 流的未捕获 error，而非落盘逻辑 |
| **Windows 报 `UnexpectedToken` / hook 启动失败** | hook command 交 shell 执行（Claude:Git Bash 不存在时兜底 PowerShell）；带引号的 node 全路径 `"<node>" "<script>"` 在 **PowerShell** 下首个 `"quoted"` token 被当成字符串字面量,第二个路径处报 UnexpectedToken（即"字符串 + 另一个字符串"） | **生效配置:`~/.nezha/hooks/claude-settings.json`,由生成器（`build_claude_settings_value`）写出,`ensure_installed` 启动期每次重写。** 修复:命令统一改为**裸 `node "<script>"`**——首个 token 是裸命令名,cmd.exe / PowerShell / Git Bash / sh 都按「调用 PATH 上的 node」解析,一套写法无需 exec form / 版本门槛。**反模式**:带引号的 node 全路径在前;**误区**:给 PowerShell 加 `&` 只在 PowerShell 成立,bash/cmd 下反而报错。代码改完须重启 app(或调 `install_hooks`)重写磁盘旧配置 |

---

## 6. 典型示例：Claude 跑完一轮等输入（happy path）

`events.jsonl` 增量行：

```json
{"ts":1733300000000,"task_id":"t_abc","agent":"claude","event":"Stop","session_id":"sess_x","transcript_path":"/Users/u/.claude/projects/.../sess_x.jsonl","cwd":"/repo","tool_name":"","permission_mode":"default"}
```

**dispatch 结果**：

```
event = "Stop"  → 等 PTY 输出安静后 emit awaiting_review   ← 角标即时亮起,不等 60s Notification
```

---

## 7. 历史背景

Nezha 早期版本曾直接向用户 `~/.claude/settings.json` 内联注入带 `_nezha_managed` marker 的条目；现已改为命令行 `--settings` 传自有文件，`uninject_claude_settings_at` 仅用于清理旧版残留。本文件只保留 Claude Code 相关内容。

---

**相关文档：**

- 记忆 [[hook_claude_stop_badge_delay]] — Claude 等输入角标晚 60s 真因：必须用 Stop 而非 Notification(idle_prompt) 驱动结束态
