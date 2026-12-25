# Nezha 统一入口与任务路由（Dispatcher）

> 状态：已按 S0 预检与代码 Review 修订（2026-12-24）  
> 日期：2026-12-24  
> 范围：先做 Nezha 桌面总台；架构上预留飞书 Adapter；首版不引入自由多 Agent 编排。  
> 总纲与实测依据：统一执行顺序与分步 Review 以 `docs/execution-plan.md`（§7 Step 1–14）为准；预检实测数据见 `docs/precheck-report.md`。模型数据结构唯一定义见 `docs/model-routing.md` §3；事件日志唯一落点见 `docs/observability-log.md`。

---

## 1. 结论

在 Nezha 里新增一个 **总台（Dispatcher）**：

```text
用户只说需求
  → 找目标：继续已有会话 / 唤醒休眠会话 / 新建会话
  → 定模型：按任务难度选模型与工作流
  → 有边界地协同：需要时才拆给 Planner / Reviewer / 子任务
  → 执行并在左侧任务列表里可见、可继续、可审计
```

核心原则：

1. **先找对上下文，再谈模型。** 路由错误比模型选错更贵。
2. **错接比新建更糟。** 高置信才直发；中置信分叉或确认；低置信新建/追问。
3. **模型选择由 LLM 判断难度、由配置决定模型。** 不让模型自由编造模型名。
4. **多模型协同必须有边界。** 默认单模型；只有达到难度/风险阈值才进入带预算的 Plan-Execute-Review。

---

## 2. 四个参考产品研究

### 2.1 Native Task Router

最贴合“一个入口，一句话落到正确原生会话”的产品。

参考机制：

- 四层合同：`Entry → Router → Provider → Surface`；原始会话文件/进程是事实源，路由层只保留有界 `SessionCard` 索引。
- 项目置信度与线程/会话置信度分开。
- 分级门控：
  - 项目 ≥ 0.95 且会话 ≥ 0.85：直接写入/续接原会话；
  - 项目 ≥ 0.85 但会话置信度不够：自动 **fork** 一个带上下文的新会话，原会话不动；
  - 低于自动门槛：列出候选让用户选；
  - 模型报错/超时：绝不自动发送。
- 5 分钟内的“继续/ok”等短跟进，直接回到上一入口目标，不调路由模型。
- 发送前复核：目标 tab 对应的进程/会话是否仍存在、是否停在审批框、是否忙碌；忙碌则排队，绝不给同一会话再起第二个进程。
- fork/自动新建时正文前加“路由说明”，让 Agent 发现不相关时停止并报告，避免误改。
- 用真实 253 条样本评估：自动发送占 28%，自动发送中 5/6 完全正确，直接写入原会话档没有出现错项目。

评价：

- 路由结果抽象、置信度门控、fork 安全档、发送前复核，非常值得直接借鉴。
- 它靠 xterm/TUI 的屏幕解析和模拟键盘，不适合 Nezha；Nezha 已有结构化 PTY/任务状态，应把精力放在决策层。
- 规模极小（约 1 star），不能当依赖，只能当设计参考。

### 2.2 pi-router-agent

更偏“多项目、多工作区、单入口调度器”，路由 + 执行闭环最完整。

参考机制：

- 分层路由：Layer 0 显式 `@项目/#会话` 短路 → Layer 0.5 决策模型快通道 → Layer 1 上下文筛选 → Layer 2/3 通用 LLM 终审。
- 工作区画像：Git 状态、技术栈、别名、最近活跃、模块摘要参与匹配。
- 多动作：`reuse / new / carry_over / clarify`；同一会话过长（默认 12 轮）自动 `carry_over`，新开会话并注入前情摘要，防上下文腐化。
- 并发：不同会话并行；同一会话 FIFO 排队。
- `--fix`：上一条分错了，一键纠偏并重新派发。
- 审计与评测：记录 workspace/session/action/confidence/reason；有 135 条分层评测集，区分误派率与打扰率。
- 路由模型可换；其评测结论显示：轻量路由模型 + 分级快通道可把 P50 降到几百毫秒，而单用快模型误派率可能偏高，因此需要确定性护栏。

评价：

- 值得借鉴：显式短路、工作区画像、FIFO、`carry_over`、`--fix`、审计与评测口径。
- 不要照搬完整四层模型链和复杂评测参数；Nezha 首版只需要“确定性预筛 + 一个路由 LLM + 门控”。
- 项目极早期（约 1 star，协议状态需确认）；不选为依赖。

### 2.3 OpenLobby

更偏“IM 风格的多会话管理器 + 大厅经理”。

参考机制：

- **Lobby Manager（LM）** 是专职元智能体：只做会话查找、创建、导航、绑定；显式禁止写代码/执行任务，且用 `allowedTools` 白名单限制为 `lobby_*` 工具。
- IM 风格房间：一个聊天入口切换多个会话；企业微信/Telegram 桥接，飞书列为可扩展。
- 工具审批卡片统一用于 Web 与 IM；`AskUserQuestion` 也走卡片。
- Adapter 抽象隔离不同 CLI；会话数据以原生 JSONL 为事实源，SQLite 只存索引/绑定。
- IM 消息带 `[from: sender]` 归属标记，避免多用户时模型猜发送者。

评价：

- 值得借鉴：**元智能体权限边界**、统一的审批/问答卡片、Channel 与 Session 解耦、消息发送者归属。
- 不要借鉴它的“每个新会话都要用户确认”交互——与“统一入口自动处理”目标冲突；自动档只在低置信时确认。
- 它约 10 stars，且没有 Nezha 需要的语义匹配已有会话语义；主要借鉴交互与权限模型。

### 2.4 dsh-router-agent

项目级 Router Agent，安全边界和一致性设计最严谨。

参考机制：

- `route / fork / new / ask` 四动作；fork 精确落到某个 turn boundary，不污染父会话。
- **提议与执行分离**：Router 只能写 proposal；Host 在用户确认后执行。自动执行必须用户显式开启。
- token + `lastSeq` 校验；确认时如果目标会话已有新事件，返回 `409 target-changed`，不把任务塞进已经变了的上下文。
- Router 只有 4 个只读/提议工具，没有 fs/bash/web/subagent；靠能力缺失保证“不读不写代码”。
- 路由模型与新会话默认模型分开配置；默认只跟踪最近 7 天，更早进入未跟踪；支持恢复跟踪。
- 有上下文占用显示与压缩入口；不做“交接包”，新建会话首条就是任务原文。
- 本地 sidecar 记录派发历史、brief、proposal，支持审计。

评价：

- 值得借鉴：proposal/execution 分离、CAS/lastSeq 防并发、Router 工具白名单、路由模型与业务模型分离、按边界 fork、上下文占用与压缩。
- 不要照搬 DSH 专属插件 API、画布 UI、sidecar 路径和“全默认人工确认”；Nezha 需要可配置自动档。

### 2.5 借鉴清单

| 来源 | 直接借鉴 | 不借鉴 / 调整 |
|---|---|---|
| Native Task Router | 分级置信度门控、fork 作为安全中间档、5 分钟 sticky 跟进、发送前复核、路由说明、fail-closed | xterm 屏幕解析、模拟按键、iTerm 绑定 |
| pi-router-agent | 显式 `@/#` 短路、工作区画像、FIFO 排队、carry_over、`--fix`、审计/评测 | 多层模型链一开始全上、复杂评分配置 |
| OpenLobby | 元智能体权限白名单、审批/问答卡片统一、Channel Router、IM 归属标记 | 每次新建都确认、以房间为中心而非语义路由 |
| dsh-router-agent | 提议/执行分离、CAS + lastSeq 防重、只读/受限 Router 工具、Router 模型与任务模型分离、上下文占用/压缩 | DSH 插件 API、强制人工确认、画布 UI |

---

## 3. 目标与非目标

### 3.1 目标

- 用户只需在一个入口描述需求，不再手动找会话、切项目、建任务。
- 自动判断：继续活跃会话 / 唤醒休眠会话 / 新建项目内会话。
- 自动新建的任务与手动创建完全一致：左侧可见、可点进去聊、可恢复、可归档。
- 按任务难度自动选择模型档位；必要时启用带预算的多模型协同。
- 所有自动决策可解释、可拦截、可纠正、可审计。
- 飞书接入时只需要新增 Adapter，不改路由核心。

### 3.2 非目标（首版）

- 不做无限自治、自由互聊的多 Agent 社会。
- 不让 Router 直接改代码、跑命令、审批权限。
- 不自动合并分支、不自动推送、不自动部署。
- 不做跨机器会话路由。
- 不把已删除的 Codex/Kimi 入口重新带回来。

---

## 4. 用户需求与场景

### 场景 A：继续活跃任务

用户：“把登录过期的问题再加个单元测试。”

- 活跃会话「修复登录 token 刷新」匹配；
- 直接发送；若正在运行则进入该任务 FIFO 队列；
- 回复：“已转给「修复登录 token 刷新」（活跃会话）”。

### 场景 B：唤醒休眠任务

用户：“上周那个 ETF 回测再跑一下。”

- 活跃会话都不匹配；
- 休眠任务「ETF 动量回测」匹配；
- resume 激活会话，再发送；
- 左侧该任务回到活跃组，用户可点进去。

### 场景 C：新建任务

用户：“写个脚本统计 nginx 5xx 每小时数量。”

- 没有可复用会话；
- 解析项目：需求无明确项目时用默认项目/收件箱项目；
- 生成标题「Nginx 5xx 每小时统计」；
- 创建任务、启动 Claude、写入左侧任务列表；
- 回复带项目名和任务名。

### 场景 D：歧义

用户：“把那个接口改一下。”

- 两个会话都像目标，置信度不足；
- 不自动发送，列出 2–3 个候选（含“新建”），默认选最可能项，回车即发。

### 场景 E：难度触发模型升级

用户：“把整个鉴权模块重构成插件式，并兼容旧 session。”

- 难度 4，风险中高；
- 走 Planner（强模型）→ Executor（强模型）→ Reviewer（独立只读）；
- 在任务头部展示每一步用的模型和状态，用户可临时改成 `/fast` 或 `/deep`。

---

## 5. 功能需求

### 5.1 统一入口

- FR-1（2026-12-25 右侧「统一会话」面板修订）：统一入口放在**右侧工具栏第一个图标「统一会话」**（位于文件浏览器 `files` 按钮上面、也在大脑 `autonomy` 按钮上方）对应的右侧 `UnifiedSessionPanel` 中；点开右侧按钮进入面板，**输入框固定在面板底部**（进入即自动聚焦可打字；上方整块区域留给会话记录流，形成「上看记录、底部输入」的聊天布局），左栏底部不再重复放输入框，也不弹模态窗口。全局 `⌘K` 触发 `nezha:open-unified-session`：自动展开右侧统一会话面板并聚焦输入框。**重启或首次打开 App 时，右侧默认展开「统一会话」（`unified`）面板并显示输入框（`useProjectPanels` 初始 `rightPanel = "unified"`，仅当前可见项目自动聚焦输入框）。**自动跳转**恒开启且界面无开关**。
- FR-3b（统一会话历史记录与「引用原话 + 回复」回填）：右侧面板**上方（底部输入框之上）显示统一会话记录时间线（按时间正序，最新在输入框上方；新消息/新回复到达且接近底部时自动滚到底部）**，持久化在 `~/.nezha/unified-session/records.json`（0700/0600，最多保留 200 条，`requestId` 幂等）：
  - 每条卡片上方为「引用你的原话」（`userText`）与目标项目/会话标题、时间、状态徽标；下方为助手回复文本（`replyText`）；
  - **每轮会话结束（`Stop` 且 PTY 输出安静后 emit `awaiting_review` 的时刻，`event_watcher` 触发 `unified_session::record_stopped_turn`）**：后端用 `session::extract_task_facts` 从 Claude JSONL 取本轮**真实最后一条用户输入**（引用原话）与 `final_assistant_text`（回复）：
    - 若该 `taskId` 有未完成的统一会话派发记录（优先匹配 prompt 文本前缀一致的，其次最早 `waiting_reply`）→ 回填到该条并置 `status = "completed"`；FIFO 严格一一对应（Q1 完成只回填 Q1，不会错配给后排的 Q3）；
    - 若没有匹配到统一入口待回复记录（例如用户直接在左侧/终端里手动敲了一轮）→ **不新建任何记录**（2026-12-25 用户拍板：统一会话只展示通过统一会话/统一入口对话产生的记录，自己在左侧会话里产生的不重复展示；微信/飞书远程统一入口派发的消息也走 `DispatchExecutor` 写 `source="unified"` 活动记录，故照常展示回填）；旧版已落盘的 `source = "terminal"` 记录由读取过滤与写盘清理自动剔除；同任务同问同答 120 秒内去重防重复 Stop 双写；
  - **排队可视化**：`DispatchExecutor` 通过 `onDispatchActivity` 把 `queued`（入队）/`delivered`（发送）/`waiting_reply`（新建或恢复等待回复）/`auto_collab` 实时写入统一会话记录；前端把 `snapshot.queue` 里的排队项与持久化记录按 `requestId` 合并成**同一条时间线**，依次显示「排队第 N 位（等上一条回复完自动发）」「回复中…」「已完成（带回复内容）」，`queueNote`（如 `input_required` 权限审批挂起提示）直接显示在时间线上方，排队项可点取消；
  - **点击某条记录 → 左侧/主工作区显示对应会话窗口**：目标是非删除任务（活跃或已停休眠）→ 切到该项目并选中任务，`RunningView` 原生在活跃时显示实时终端、非活跃/`done` 时显示 `SessionView` 完整 JSONL 回放（含恢复按钮）；目标是无未删任务但带 `sessionPath` 的历史会话 → 主舞台以 `LocalClaudeSession` 打开 `LocalSessionView` 回放窗口（带恢复按钮）。点击后右侧统一会话面板保持打开方便连续查看。
- FR-2：支持显式短路：
  - `@项目` / `@项目别名`
  - `#会话`
  - `/new`、`/fork`、`/deep`、`/fast`
  - `@model`（指定模型档位）
- FR-3：显示最近一次派发目标和结果；允许“不是这个 / 撤销 / 重新派发”。

### 5.2 会话索引

- FR-4：每个任务维护 `SessionCard`：项目、分支、标题、首条意图、最近 3-5 条用户输入、最近助手回复摘要、关键词/实体/文件、活跃时间、上下文占用、状态、是否存在 live 进程。
- FR-5：事实源：Claude JSONL + Nezha 任务元数据 + 进程表；卡片可重建，不复制完整对话。
- FR-6：索引增量更新；默认召回活跃会话全部 + 休眠最近 30 天（可配）。
- FR-7：支持 FTS/关键词候选召回；不做纯向量依赖作为 MVP 前置条件。

### 5.3 路由决策

- FR-8：动作集合：
  - `continue_active`：发到已活着的会话（`idle` / `awaiting_review` 立即发，`running` / `pending` 入 FIFO 队列）；
  - `resume_inactive`：唤醒休眠会话并附带本次新需求一起发送；
  - `fork`：从已有会话分叉（二期，安全中间档）；
  - `create_new`：新建任务；
  - `clarify`：返回候选，不发送、不跳转。
- FR-9：5 分钟内短跟进（“继续/ok/再改一下”）直接回上一次目标，不调模型。
- FR-10：路由输出结构化字段：`action/taskId/projectId/confidence/reason/taskName/alternatives/difficulty?/risk?`。用 `agent_assist` headless + fast 档 + `--json-schema`（S0 已实测返回 `structured_output` 对象），模型名只能由 `ModelPolicy` 映射，LLM 不能自造模型 id。**Schema 必填项**为 `action/confidence/reason/difficulty/taskName`（`difficulty` 恒为 1～5 整数；`taskName` 为非新建动作可填空字符串 `""`，解析时去空白空串归 `None`；解析兼容整数、整数值浮点如 `2.0` 与数字字符串如 `"2"`）。为压缩 LLM 输入 token 降低路由延迟，送入 Router LLM prompt 的候选会话只取按相关度排序后的**前 8 条**（每条最多 2 条最近意图、候选行总字节预算 4500；项目列表仍最多 20 个、用户输入放 prompt 末尾且截断 2000 字；策略门 `GateParams` 仍持有完整召回候选集不受影响）；`scored.is_empty()`、`/new`/`#会话`/`@项目` 显式指令与 5 分钟短跟进 sticky 均为 0ms 本地短路不调模型。`create_new` 自动选模型档位时，非 `router_error` 但 LLM 未给 `difficulty` 的走本地启发式 `heuristic_difficulty` 兜底选档，并把算出的难度**回写 `decision.difficulty`**（保证审计与 `routing.decision` 遥测反映真实生效难度；`router_error` 保持 `standard` 且 `difficulty=None`）。
- FR-11（**2026-12-25 修订「默认新建」覆盖旧低置信确认**）：**统一入口找不到合适现有会话时默认新建一个会话直接执行，不再拿低置信度退回给用户打字确认**。后端 `policy::apply_default_new_fallback` 统一把 `low_confidence`（含 LLM 返回 `clarify`、目标续聊/唤醒置信度 < `0.85`）、`router_error`（路由模型异常/超时/JSON 解析失败）、`target_missing`（目标会话不存在）转成 `action = "create_new"`、`auto_execute = true`（`reason` 注明「未匹配到合适现有会话，默认新建执行」）；`gate_new` 对 `create_new` 本身**不再设置 `confidence < 0.85` 拦截**（新建不写入任何已有会话，风险低）。**保留不自动执行的安全/状态硬门（绝不转新建绕过）**：`empty_prompt`（空输入）、`target_input_required`（目标正卡在权限/提问确认）、`process_alive`（进程在跑但断连防双进程）、`fork_confirm`（显式 `/fork` 确认）、`untrusted_dir`（目录未通过 Claude 信任确认，见 FR-11b）、以及完全无已知项目时的 `project_unresolved`。`clarify` 动作本身仍恒 `auto_execute = false`（只是低置信路由场景现在直接产 `create_new` 而非 `clarify`）。UI 保留路由进行中取消按钮。
- FR-11b（S0 实测新增·目录信任边界）：派发/新建前只读检查 `~/.claude.json` 的 `projects[<canonicalPath>].hasTrustDialogAccepted === true`（路径 canonicalize 后匹配，注意 macOS `/tmp` → `/private/tmp`）。未信任时：Claude Code TUI 会停在信任确认弹窗且**默认选中 `No, exit`**。Dispatcher **绝不自动按键替用户通过信任确认**；行为 = 不发送 prompt，跳转过去提示「请先在终端确认信任此目录」（或 `clarify` 让用户先在前台打开信任），信任完成后用户点「继续发送」或（可配置）检测到 `idle` 后续发。

### 5.4 执行与并发

- FR-12：发送前复核目标是否仍有 live 进程、`claudeSessionId` 是否变化、`status` / `processAlive` 是否变化（CAS：派发单带 `expectedStatus` + 提交时最新状态比对）。
- FR-13：同一 `taskId` FIFO 排队（**在前端 `useDispatcher` 内按 `taskId` 维护 Promise 链**，单线程天然串行）；不同任务并行。**队列排空触发条件 = 目标状态进入 `idle` 或 `awaiting_review`**（依据 `docs/状态机.md`：`awaiting_review` 只有前台看过才回落 `idle`，若死等 `idle` 后台任务队列永远发不出去）。**同一目标会话连续来 2–3 条需求时（用户问题「上一个还没回完，或有 3 个怎么办」）**：第 1 条立即发（或已在 running 时全部按到达顺序 FIFO 入队），其余严格按 FIFO 排队，**绝不并发往同一个正在生成的终端里贴文本**；发出一条后进入 **drain latch**（未观察到 `running`/`pending` 前不抢发下一条，`DRAIN_LATCH_TIMEOUT_MS` 超时兜底释放防死锁）；卡在 `input_required` 时队列挂起绝不代按权限，人工/远程审批完回到 `idle`/`awaiting_review` 自动续发。若排队目标恰好变成已正常退出的 `done`（如空闲自动休眠停进程）且有 `claudeSessionId`/`claudeSessionPath`，**队列项不丢弃**，自动用队首 prompt 作为 `initialPrompt` 走 `resumeWithPrompt` 唤醒会话续发，后续项继续按状态门排空（`cancelled`/`failed`/已删除仍取消队列项防死循环）。
- FR-14：活跃但忙碌（`running` / `pending`）：提示“已排队”，不打断当前轮。
- FR-15：休眠任务 resume 失败：保留任务状态（`interrupted` / `failed`），界面停留并明确报错，不重复创建新进程/新任务。
- FR-15b：真实状态与派发动作映射（与 `docs/状态机.md` 唯一对齐，不使用 `busy/waiting/dormant` 等虚构状态名）：

| 真实 `status`（及条件） | 类别 | Dispatcher 行为 |
|---|---|---|
| `idle`、`awaiting_review` 且 `processAlive != false` | 可直接发送 | `send_input` 发 bracketed paste（`\x1b[200~<prompt>\x1b[201~`）+ 间隔 50–150ms 再发 `\r`（S0 G0.9 实测多行中文单条完整提交） |
| `idle`、`awaiting_review` 但 `processAlive === false` | 休眠可唤醒 | 进程已不在，走 `resume_task` 传 `initialPrompt`（不发 `send_input` 到死 PTY） |
| `running`、`pending` | 忙碌 | FIFO 入队；状态变为 `idle` 或 `awaiting_review` 时排空发送 |
| `input_required` | 等权限/提问 | **禁止自动写 PTY 文本**（防止误选权限菜单，Router 永不代批权限）；跳转过去 + 提示，队列挂起等待人工处理 |
| `interrupted` 且 `processAlive=false`、`done`、`failed`（有 `claudeSessionId`） | 休眠可唤醒 | `resume_task` 并传**新增独立可选参数 `initialPrompt`**（位置 prompt 传给 `claude --resume <sid> "<prompt>"`；`None` 时不传位置参数、纯恢复进 TUI。注意：`pty.rs` 现有 `_prompt` 参数未使用，且 `App.tsx` 手动恢复传的是旧 `task.prompt`，**绝不能复用旧 `prompt` 参数直接发**，否则手动点恢复会重发首条旧需求；`--resume` 和 `--session-id` 两分支传位置 prompt 均已 S0 实测通过） |
| `interrupted` 且 `processAlive=true` | 断连但进程仍活 | **禁止重复 spawn**（防两个进程写同一 session）；返回提示/候选让用户先在界面「重连」，重连后状态 `idle` 再发 |
| `cancelled` | 已取消 | 不自动唤醒；需用户显式确认后恢复或新建 |

- FR-16：所有派发带 `requestId`（兼 `dispatchId`）幂等键；同一次提交重试不重复发送；飞书另做 `message_id` 幂等。
- **会话空闲自动停进程（`src-tauri/src/session_idle.rs`，默认开启、无开关）**：会话一轮结束后若**连续**处于 `idle` 或 `awaiting_review` 满 **30 分钟**（`IDLE_TIMEOUT_SECS = 1800`），后端自动向该 Claude PTY 发送 `/exit` 再发 `\r` 优雅退出 CLI，让会话完整落盘并释放内存/进程句柄；后续用到时由 Dispatcher 自动 `resume_task`（`--resume <sessionId>` + `initialPrompt`）恢复继续聊。安全护栏：① 仅 `agent == "claude"` 且未删除的任务（嵌入式 shell 终端绝不停）；② `running`/`pending` 干活中绝不停，`input_required`（等权限/提问）绝不停且**重置空闲计时**（批准后重新计满 30 分钟）；③ 写 `/exit` 前再次核对实时 `last_status` 仍为空闲，防止刚好新来的输入撞上；④ 每次写完 5 分钟冷却，不重复敲 `/exit`；⑤ 不修改 `Task` 字段结构、不在后端主动改任务 `status` 或 `updatedAt`——进程真实退出后由既有 `pty.rs` `spawn_exit_monitor` → `finalize_task_exit` 走标准状态机置 `done`（`claudeSessionId` 在前端任务里保留，可恢复）。

### 5.5 自动新建

- FR-17（2026-12-25 修订与「默认新建」配套）：新建项目解析确定性顺序为 **`explicit @项目` → 模型明确给出的已知 `project_id`（`apply_default_new_fallback` 兜底转换时只采纳已通过信任确认的项目，低置信候选会话的 `project_id` 不盲目采信）→ 入口上下文 `context_project_id`（桌面当前活跃项目等 hint）→ `default_project_id`**。`default_project_id` 由 `dispatcher_decide` 预计算：**已通过 Claude 信任确认的项目优先，再按 `last_opened_at` 降序（最近活跃），最后按 `id` 字典序保证确定性**——优先落已信任目录可避开 Claude 首启「Trust this folder?」弹窗（FR-11b）。**不自动新建磁盘目录**；仅当已知项目列表完全为空（连一个可用项目都没有）时才返回 `project_unresolved` 并提示先在桌面添加项目。
- FR-18：自动标题：优先 `generate_task_name`（`fast` 档），失败/超时用本地规则提取标题；同名加后缀；先乐观用本地截断标题立即上屏、模型命名完成后异步改名也可以。
- FR-19（A1 修订·前端执行所有权）：任务记录创建、列表 state 与 `tasks.json` 持久化**全部由前端执行路径负责**（复用从 `App.tsx::handleSubmitTask` 抽出的编排函数：生成 `Task` → `setTasks` + `persistTasks`（`save_project_tasks` 全量覆盖写 `~/.nezha/projects/<id>/tasks.json`）→ `tm.createOutputChannel` 调 `run_task` → 更新 `projectViews`）。**禁止后端 Dispatcher 直接改 `tasks.json` 或直接调 `run_task`/`resume_task`**（否则前端旧内存数组下次保存会把新任务覆盖掉，且后端无前端 `Channel` 导致终端收不到输出）。前端乐观上屏 → 左侧立即可见 → 发 `task-status`/`task-session` 事件。
- FR-20：新建目录（若未来允许）必须限制在配置的工作区根目录内（`canonicalize` + `starts_with`），不能依据飞书文本任意路径建目录；新建后的目录仍需过 FR-11b 的 Claude 信任检查（新建空目录首次进 Claude Code 默认弹信任确认）。

### 5.6 模型选择与协同

- FR-21：按任务难度输出 `modelPlan`；用户可用 `/fast`、`/deep`、`@model` 覆盖。
- FR-22：模型档位来自配置，不由模型自由编造。
- FR-23：高难度/高风险任务可走 Plan-Execute-Review；Reviewer 只读且默认不复用 Executor 的完整思维链。
- FR-24：多模型协同有硬上限：最大子任务数、最大深度、token/成本/时间预算。
- FR-25：Router 模型与 Executor/Planner/Reviewer 模型分离；Router 默认使用便宜快速模型。
- FR-26：模型切换默认只作用于新任务/新子任务；不要在已有长会话中硬换模型，避免上下文签名/风格漂移；需要升级时走 carry_over/fork 新会话。

### 5.7 审计、纠错、恢复

- FR-27：审计轨迹统一写 telemetry 的 `routing.*` 事件流（`routing.decision` / `routing.executed` / `routing.feedback` / `routing.navigated`，字段与 `docs/observability-log.md` §4.2 一致）；**不再单独写完整流水 `dispatch.jsonl`**。另维护派生环形文件 `~/.nezha/dispatch/recent.json`（最多 200 条，原子写，仅存 id/动作/状态/时间/摘要），供总台入口秒开「最近派发 / 不是这个」。
- FR-28：支持 `--fix` 式纠错：用户说“不是这个，是另一个/新建”，重新派发并把旧派发作废（记 `routing.feedback correction:"reassign"`；已发出的 PTY 输入无法撤回时明确提示用户，不伪装撤回）。
- FR-29：长上下文防腐化：轮次 ≥12 或上下文 ≥85% 时建议 carry_over，生成结构化摘要并新建子会话，旧会话归档/链接。
- FR-30：飞书 Adapter 只负责收发与卡片，不承载路由逻辑。

### 5.8 自动跳转（路由完成后 UI 导航）

> 需求来源：入口说一句话 → 路由到已有会话 / 唤醒休眠会话 / 新建会话后，**界面自动跳到目标会话并停在可继续对话的视图**；不用用户再去左侧列表里找。

- FR-31：路由结果确定且派发/创建成功后，前端自动跳转到目标：切到目标项目（`activeProject`）→ 选中目标任务（`projectViews[projectId].selectedTaskId`）→ 主区域落在 RunningView/终端（活跃/唤醒）或该任务的会话视图；左侧任务列表选中项滚动可见、项目栏高亮。
- FR-32：四种动作的跳转：
  - `continue_active`：跳过去；`idle`/`awaiting_review` 立即用 bracketed paste 发送；`running`/`pending` 跳过去并提示已排队（到 `idle`/`awaiting_review` 自动发）；`input_required` 仍跳过去但**只提示需处理权限/提问，不发文本输入**；
  - `resume_inactive`：跳过去 + 前端 `resume_task`（传 `initialPrompt` 新需求，由 CLI 位置参数原生提交；`processAlive=true` 不重复 spawn 而是提示先重连；失败留在目标并明确报错，不重复建任务）；
  - `create_new`：复用前端手动新建流程（`handleSubmitTask` 抽出的乐观路径）——先切视图/项目、乐观入 `tasks`、再起 PTY（若遇未信任目录弹窗按 FR-11b 提示用户确认，不代点）；新项目需同步进前端 `projects`/`mountedProjectIds`；
  - `fork`：同现有 fork 流程（已有自动跳转先例）。
- FR-33：不抢用户操作：
  - 路由是异步的（可能数秒）：提交时记一个 `navEpoch`，期间用户若已手动切换项目/任务/新建页 → **不再跳转**，改为 toast「已派发到「项目 · 会话」 [前往]」，并保留目标未读提示；
  - 窗口不可见/未聚焦（Dock 隐藏、最小化）时同样不跳，只置未读/角标；回到窗口后可点通知进入；
  - 终端里有拖选时跳转不破坏选区（跳转走视图切换，不重建终端）。
- FR-34：可撤销与可返回：自动跳转后 toast 显示「已跳转到「项目 · 会话」 [返回]」约 5 秒；点返回回到跳转前视图（项目 / 任务或新建页）；跳回即视为一次路由纠错信号（写 `routing.feedback correction:"revert_jump"`）。
- FR-35：不丢草稿：入口保持全局（不随项目切换卸载）；被路由走时用户正在输入的下一条内容保留；如果入口按项目嵌入，则草稿按项目持久化。
- FR-36：`clarify` / 低置信确认时不跳转：留在入口展示候选/确认卡片，用户点选后再跳。
- FR-37：飞书等外部入口（Step 14）：后端完成决策后 emit `dispatcher:execute`（携带 `RouteDecision`）给前端 webview，由前端 `useDispatcher` 统一执行 `create/resume/send`（保证 PTY Channel 与前端任务列表一致）并执行内部 `navigateToTask`；前端若缺少该项目/任务，先 `load_projects` / `load_project_tasks` 同步再执行/跳转；窗口不可见则不跳、仅置未读/角标并回执飞书卡片。桌面端自动跳转恒开启（`dispatcher_auto_jump` 后端强制归一化为 `true`，忽略外部 `false` patch，界面不渲染开关；仅保留防抢焦点保护——用户手动切走/窗口隐藏时不强跳，给 5s「返回」或「前往」条），外部入口跳转不抢桌面屏幕。执行结果通过 `dispatcher_report_execution` 回报后端发飞书回执卡。
- FR-38：打点（经专用命令 `dispatcher_record_execution` 写入 telemetry `routing` domain，见 `observability-log.md` §4.2）：`routing.executed { requestId, action, targetTaskId?, targetProjectId?, result, durationMs, error? }` 与 `routing.navigated { requestId, action, targetProjectId?, targetTaskId?, elapsedMs, blockedReason? }`；`blockedReason` ∈ `user_navigated` / `window_hidden` / `clarify` / `auto_jump_disabled`。

**技术落点（已核对现有代码）**：Nezha 是单窗口 SPA，导航状态集中在 `src/App.tsx`：`activeProject`、`projectViews`（`{ selectedTaskId, isNewTask, localSession }`）、`mountedProjectIds`、`updateProjectView`、`mountProject`、`markTaskRead`。现有新建/恢复/fork 已经有同样的三连跳转（`handleSubmitTask` L1078–1084：`setActiveProject` + `mountProject` + `updateProjectView({selectedTaskId})`；resume/fork 同）。实施时抽出统一 `navigateToTask(projectId, taskId, { source, requestId })` 并在 Dispatcher 结果/事件处调用；无需新路由库、不改后端窗口模型。

---

## 6. 路由策略

### 6.1 决策顺序

```text
1. 显式指令解析（0ms）
2. Sticky 短跟进（0ms）
3. 候选召回：活跃 + 休眠统一打分
4. 轻量 Router LLM 判断（必要时升级强模型）
5. 门控
6. 执行前 CAS 复核
7. 执行 / 排队 / 确认
```

### 6.2 置信度门控（初值，可标定）

| 动作 | 自动条件 | 不满足 |
|---|---|---|
| `continue_active` | 项目 ≥ 0.95，会话 ≥ 0.85，领先候选 ≥ 0.20 | 降级为候选确认或 fork |
| `resume_inactive` | 项目 ≥ 0.95，会话 ≥ 0.85 | 候选确认 |
| `fork`（二期） | 项目 ≥ 0.85，会话 ≥ 0.70 | 候选确认 |
| `create_new` | 项目 ≥ 0.95；无项目锚点时不自动建目录 | 确认项目；无把握先问 |
| 模型错误/超时 | — | 绝不自动发送 |

### 6.3 候选排序特征

- 项目一致性（路径/仓库/别名/分支）
- 任务标题 + 最近用户输入 + 最近助手回复
- 关键词/实体/文件路径/技术栈
- 最近活跃时间
- 上下文占用（过高降权，提示 carry_over）
- 状态（直接用 `docs/状态机.md` 真实枚举）：`idle` / `awaiting_review`（可发）、`running` / `pending`（排队）、`input_required`（等权限/提问，降权且禁自动写输入）、`interrupted`（结合 `processAlive` 区分可恢复/断连）、`done` / `failed`（可唤醒）、`cancelled`（不自动选）
- 用户纠错历史（同入口最近选择作为正向信号）

---

## 7. 模型选择与多模型协同

### 7.1 三个模型角色

| 角色 | 职责 | 默认档位 | 备注 |
|---|---|---|---|
| Router | 匹配会话、判断难度、选流程 | fast | 结构化 JSON、低温度、超时严格 |
| Planner | 拆解复杂任务、产出计划 | deep | 只读，不改代码 |
| Executor | 实际改代码/跑测试 | 按难度 | 可继承已有会话上下文 |
| Reviewer | 独立验收/找错 | deep 或不同模型 | 只读、新上下文，不看 Executor 思维链 |

### 7.2 难度评估

LLM 输出结构化结果，不让它直接选模型：

```json
{
  "difficulty": 1,
  "taskType": "bugfix|feature|refactor|question|ops|research",
  "risk": "low|medium|high",
  "needsPlan": false,
  "needsReview": false,
  "canParallelize": false,
  "estimatedScope": "single_file|multi_file|module|multi_repo",
  "confidence": 0.9,
  "reasons": ["单文件小改动"]
}
```

确定性信号先参与：

- 提示长度、是否包含“架构/重构/并发/迁移/安全/跨模块/全部/批量”
- 提及文件数/模块数/仓库数
- 是否出现报错堆栈/性能/生产环境
- 是否会写文件/跑命令/部署
- 项目画像（文件数、语言、测试覆盖率等）

### 7.3 难度 → 工作流

> 默认档位阈值以 `docs/model-routing.md` `ModelPolicy.thresholds` 为准（默认 `fastUpToDifficulty: 3`、`deepAtDifficulty: 4`，即 1–3 → 基础快速（`fast` 与 `standard` 同模型，默认 DeepSeek）、≥4 → `deep`（高级复杂，默认 Kimi；用户 2026-12-25 拍板两档制），用户可在设置中调整）。下表「默认模型档位」与默认阈值一致；**Step 9（S4a）只落地「难度 → 档位」自动选模型（单 Executor）**，Planner/Reviewer/并行工作流在 **Step 13（S5）** 才启用，避免变量混在一起难排查。

| 难度 | 典型任务 | 默认工作流（Step 9 阶段一律单 Executor） | 默认模型档位（默认阈值下） | Step 13 可启用工作流 |
|---|---|---|---|---|
| 1 | 查询、解释、改名、简单补全 | 单 Executor | `fast` | 单 Executor |
| 2 | 单文件小修、补测试 | 单 Executor | `fast` | 单 Executor |
| 3 | 多文件普通功能/bug | 单 Executor | `standard`（必要时用户手动 `/deep`） | 可选轻量 Planner → Executor |
| 4 | 重构、并发、迁移、安全、跨模块 | 单 Executor（`deep` 档） | `deep` | Planner → Executor → Reviewer（交叉独立上下文） |
| 5 | 跨仓库/大批量迁移/长时任务 | 单 Executor（`deep` 档） | `deep` | 有界并行 Worker（worktree，≤4，预算硬上限）→ Reviewer |

### 7.4 模型配置

**本节不重复定义 `ModelProfile` / `ModelPolicy` 接口。** 唯一的 TypeScript/Rust 数据结构与解析函数（`normalize_model_id`、`model_cli_arg`、`resolve_profile_for_role`）定义在 **`docs/model-routing.md` §3**，持久化在 `~/.nezha/models.json`。各角色与难度的对应关系在该文件的 `ModelPolicy.tiers`（`fast/standard/deep`）与 `ModelPolicy.roles`（`router/planner/reviewer/subagent`）中配置：

- `router` → `roles.router`（默认 `"fast"`）；`planner` → `roles.planner`（默认 `"deep"`）；`reviewer` → `roles.reviewer`（默认 `"deep"`，`reviewCrossModel` 时与 Executor 交叉）；`subagent` → `roles.subagent`（默认 `"fast"`）。
- `Executor`（主任务执行）按难度经 `ModelPolicy.thresholds`（默认 `fastUpToDifficulty: 3`、`deepAtDifficulty: 4`）映射到基础快速（难度 ≤3，`tiers.fast` 与 `tiers.standard` 同模型）或 `tiers.deep`（难度 ≥4）。
- 传给 Claude Code CLI 的模型字符串由 `model_cli_arg(profile)` 生成（`oneM: true` 时自动带 `[1m]` 后缀让客户端拿到 1M 窗口，基础 `id` 不含后缀）；详见 `model-routing.md` §4 与 `docs/precheck-report.md` G0.4。

说明：

- Nezha 当前只保留 Claude Code + shell，**首版模型档位映射到 CC Switch 聚合成员 / Claude Code 兼容模型 id**（如当前本机的 `kimi` 与 `ollama` 聚合成员，模型名动态读取不写死）；不要把已删除的 Codex/Kimi 独立 agent 链路重新带回（Kimi 模型是经 CC Switch 聚合代理给 Claude Code 用的，不是独立 Kimi agent）。
- 如果未来要接非 Claude Code 的独立 provider runtime，作为独立 `ProviderRuntime` 能力另立 ADR，不与本 Router 强绑定。

### 7.5 多模型怎样“自己协调”

不做自由聊天式多 Agent，做 **有界工作流**：

```text
Router 判难度
  → 简单：Executor
  → 中等：Planner（可选）→ Executor
  → 困难：Planner → Executor → Reviewer
  → 可并行：Planner 拆 2–4 个子任务 → 并行 Worker → Lead 汇总 → Reviewer
```

协同协议：

- Lead/Planner 只能调用 `delegate(role, objective, contextRefs, budget)`。
- Host 强制：角色白名单、最大子任务数（默认 4）、最大深度（默认 1）、token/成本/时间预算。
- Planner/Reviewer 只读；Executor 才允许写。
- Reviewer 使用新会话，只接收：任务原文、验收标准、计划、diff、测试结果；不接收 Executor 的思维链，减少自我确认偏差。
- 子任务作为真实 Nezha 任务挂在父任务下，左侧分组可见；父任务汇总状态。
- 升级条件：Worker 连续失败 ≥2 次、测试仍失败、上下文 ≥85%、或用户 `/deep`；升级优先新开 carry_over 子会话，不直接覆盖旧会话。

### 7.6 防止多模型失控

- **协同功能默认开启、自然语言驱动（无需 `/collab` 或 `--workflow` 命令，不再弹预算确认框阻塞）**：新建需求难度 ≥4 / `risk == "high"` 或用户用自然语言明确要求协同/审查时，自动进入 Planner → Executor → 交叉 Reviewer；预算内自动连续执行，三维预算耗尽时才进入 `paused_budget` 由底部进度卡提供「追加预算继续 / 保留现场结束 / 取消」。用户用自然语言指定模型（「用 Kimi」「用 DeepSeek」「用高级/快速模型」）或要求「直接改 / 不用协同」时优先按用户指定走单模型。详见 §11 Step 13 协同落地段（2026-12-25 全自动修订）。
- 不允许子 Agent 再无限派生子 Agent（深度 1）。
- 预算耗尽：暂停并询问用户，不静默继续。
- Reviewer 只输出 findings，不自动修改；修复由 Executor 下一轮完成。
- 模型名不可由 LLM 自由填写；只能从 ModelRegistry 里选 ID。

---

## 8. 技术架构

### 8.1 总体架构

```text
┌──────────────┐   ┌──────────────────────────────┐
│ Nezha 总台 UI │   │ Feishu Adapter（Step 14 接入） │
└──────┬───────┘   └──────────────┬───────────────┘
       │ invoke("dispatcher_decide")│ 内部调用同一决策函数
       ▼                          ▼
┌────────────────────────────────────────────────────────────┐
│ Rust 纯决策层（src-tauri/src/dispatcher/）——不碰 PTY、不写 tasks.json │
│ RequestNormalizer（显式/幂等） → Sticky → SessionIndex 召回       │
│ → RouterEngine（headless LLM + --json-schema + 置信门控）         │
│ → ModelPolicy 解析档位（引用 model-routing 唯一接口）             │
└──────────────────────────┬─────────────────────────────────┘
                           ▼ 返回 RouteDecision（含 autoExecute 标记）
┌────────────────────────────────────────────────────────────┐
│ 前端编排执行层（src/hooks/useDispatcher.ts + App.tsx 复用函数）       │
│ 确认/自动执行 → CAS 复核（status/processAlive/initial prompt）       │
│ → 按 taskId FIFO（排空条件 idle 或 awaiting_review）               │
│ → 调用从 App.tsx 抽出的 createTask / resumeTask / sendInput 函数    │
│   （它们持有 tm.createOutputChannel、setTasks、persistTasks）        │
│ → navigateToTask（navEpoch 防抢焦点）→ 回报 telemetry routing.*    │
└──────────┬──────────────────────────────┬──────────────────┘
           ▼                              ▼
    Nezha pty.rs / TaskManager     model_provider / agent_assist
    （PTY/Channel/生命周期/权限）     （--model/model_cli_arg、fast 辅助调用）

审计与快照：所有 routing.* 事件 → ~/.nezha/telemetry/events/routing/<date>.jsonl（主数据）；
最近派发派生快照 → ~/.nezha/dispatch/recent.json（≤200 条，可重建）。
飞书远程执行时序（App 运行中）：Feishu 消息 → 后端决策 → emit("dispatcher:execute", RouteDecision) → 前端 webview 执行上面同一 useDispatcher → 完成后经命令/回调返回结果给飞书 Adapter 发卡片（保证 PTY Channel 与 tasks state 仍在前端单例内）。
```

### 8.2 模块划分（Rust 决策 + 前端执行）

后端新增目录（真正加模块时在该步 Review 单先更新 `AGENTS.md` 模块表）：

```text
src-tauri/src/dispatcher/
  mod.rs            # Tauri 命令 dispatcher_decide / dispatcher_recent / dispatcher_feedback / dispatcher_record_execution；事件常量
  types.rs          # DispatchRequest / RouteDecision / RouteCandidate（TS 在 src/types.ts 对齐）
  explicit.rs       # @项目 / #会话 / /new /fork /fast /deep / @model 解析（纯函数）
  sticky.rs         # 5 分钟短跟进判定（纯函数，基于 recent.json 最后成功派发）
  index.rs          # SessionCard 只读构建（读 tasks + extract_task_facts + processAlive）与关键词召回打分（纯函数为主）
  router.rs         # 路由 prompt 模板、JSON Schema、run_headless_assist 调用、结果校验与置信门控（门控为纯函数）
  policy.rs         # 难度→档位映射的薄封装（调用 model_provider 的 ModelPolicy 解析，不重复定义 ModelProfile/ModelPolicy）
  audit.rs          # 写 telemetry routing.* 事件 + 原子维护 recent.json 环形 200 条（纯函数 push_capped 便于单测）
  channels/         # Step 14 才加 feishu WebSocket adapter（只收发与幂等，调 dispatcher 决策函数）
```

前端新增/改动：

```text
src/hooks/useDispatcher.ts        # 派发执行器：CAS、状态映射（FR-15b 表）、按 taskId FIFO、调用注入的编排函数
src/dispatcher/                   # 纯逻辑便于 Vitest：statePolicy.ts（状态→动作映射）、explicit.ts（与后端同语义或仅本地展示）、navGuard.ts（navEpoch 跳转守卫）
src/App.tsx                       # 把 handleSubmitTask / invokeResumeTask 上层逻辑抽成可复用编排函数（createAndRunTask、resumeAndRunTask、sendToTask）并传给 useDispatcher；保留手动路径行为不变
src/components/dispatcher/        # DispatcherEntry（总台输入/候选确认卡/最近派发/返回 toast），样式入 src/styles/
```

存储：不引入 SQLite。`recent.json` 在 `~/.nezha/dispatch/`；SessionCard 在内存缓存（按 `taskId` + `claudeSessionPath` mtime 失效重算，`parking_lot::Mutex` 不裸 `unwrap`），不落过期卡片副本；`routing.*` 全量历史在 telemetry。

### 8.3 数据模型（TS；Rust serde camelCase 对齐）

```ts
type TaskStatusName =
  | "pending" | "idle" | "running" | "input_required" | "awaiting_review"
  | "interrupted" | "done" | "failed" | "cancelled";

interface SessionCard {
  taskId: string;
  projectId: string;
  projectPath: string;
  title: string;
  status: TaskStatusName;           // 真实 Task.status（与 docs/状态机.md 一致），不用 dormant/busy/waiting
  processAlive: boolean;            // 来自后端进程表/任务管理器真实进程存活判断
  lastActiveAt: number;             // epoch ms（updatedAt ?? createdAt）
  firstPrompt?: string;             // 截断 ≤200 字、脱敏
  recentUserIntents: string[];      // 过滤 isMeta/caveat/tool_result 后最近 ≤5 条，各 ≤200 字
  lastAssistantDigest?: string;     // 非 isSidechain 最近 assistant 文本 ≤200 字
  keywords: string[];               // 标题+意图关键词分词（CJK 2-gram / ASCII 词）
  touchedFiles: string[];           // extract_task_facts 抽到的文件路径相对化，最多 20 个
  turnCount: number;                // extract_task_facts.user_turn_count 或 turn_count
  claudeSessionId?: string;         // Task.claudeSessionId
  claudeSessionPath?: string;       // Task.claudeSessionPath
}

interface RouteDecision {
  requestId: string;
  action: "continue_active" | "resume_inactive" | "fork" | "create_new" | "clarify";
  taskId?: string;
  projectId?: string;
  confidence: number;
  reason: string;                   // 可解释原因（展示给用户）
  candidates: Array<{ taskId?: string; projectId?: string; score: number; reason?: string }>;
  taskName?: string;
  modelTier?: "fast" | "standard" | "deep";  // 档位（Step 9 起自动按难度，之前固定/手动）
  modelId?: string;                 // 具体 ModelProfile.id（基础名）；不设则由 modelTier 解析
  difficulty?: number;
  risk?: "low" | "medium" | "high";
  autoExecute: boolean;             // 后端门控结论：true 前端可直接执行；false 前端必须展示候选/确认卡（clarify 恒 false）
  blockReason?: string;             // 未自动执行原因（low_confidence / router_timeout / untrusted_dir / process_alive / explicit_mention 等）
}
```

### 8.4 执行时序

桌面入口（同步 invoke 决策 + 前端执行）：

```text
用户输入提交（总台 UI）
  → 前端记录 navEpoch 起点 + 乐观禁用重复提交（不清草稿，FR-35）
  → invoke("dispatcher_decide", { request: { requestId?, prompt, projectIdHint? } })（后端 async，内部 spawn_blocking / run_headless_assist 带 20s 超时）
  → 后端：显式/sticky 快路径 → SessionCard 召回 → LLM 路由 → 门控（含目标状态与信任预检建议 blockReason）→ 写 telemetry routing.decision + recent.json
  → 返回 RouteDecision：
     ├─ autoExecute=false（含 clarify）→ 留在总台展示候选/原因，不跳转、不发送（FR-36）
     └─ autoExecute=true → 前端 useDispatcher.execute(decision)：
          1) 前端 CAS 复核：目标任务最新 status / processAlive / sessionId 是否仍符合预期（期间被手动改过则转确认提示）
          2) 执行前再次过 FR-15b 状态映射（后端给的是建议动作，最终以执行瞬间的真实状态决定发/排队/提示）
          3) 调前端复用编排函数 createAndRunTask / resumeAndRunTask(initialPrompt) / sendToTask(bracketed paste)
          4) navigateToTask（过 navEpoch 守卫与窗口可见性判断）→ 调专用命令 dispatcher_record_execution 由后端写 telemetry routing.executed / routing.navigated（不开放给 telemetry_record_ui 以免 UI 伪造）

已落地的 4 个 Tauri 命令与前端 invoke 参数（camelCase，Step 5 直接照此调用）：
  - dispatcher_decide      → invoke("dispatcher_decide", { request: { requestId?, prompt, projectIdHint? } }) → RouteDecision
    - `projectIdHint` = 用户当前所在项目（入口上下文）：仅作兜底与 prompt 提示；`create_new` 的项目优先级为 **显式 `@项目` > LLM 选出的已知 `projectId` > `projectIdHint` 兜底**，绝不会用当前项目盖掉 LLM 显式判断的目标项目。
  - dispatcher_recent      → invoke("dispatcher_recent") → RecentDispatch[]（`{ requestId, ts, promptExcerpt, action, targetTaskId?, targetProjectId?, status, reason }`，status ∈ decided/executed_ok/executed_failed/needs_attention/queued/rejected）
  - dispatcher_feedback    → invoke("dispatcher_feedback", { requestId, correction })，correction ∈ reassign / new_session / edit_prompt / revert_jump
  - dispatcher_record_execution → invoke("dispatcher_record_execution", { input: { requestId, action, result, targetTaskId?, targetProjectId?, durationMs?, queuePosition?, error?, navigated?, blockedReason?, elapsedMs? } }) → { ok: true }
    - result ∈ `sent | resumed_with_prompt | created | queued | blocked_input_required | need_trust | need_reconnect | failed`（映射到 recent.json：前三者+sent→executed_ok，queued→queued，failed→executed_failed，其余拦截项→needs_attention）
    - navigated ∈ boolean 或省略；要记 `routing.navigated` 时传 `navigated` 或 `blockedReason`（blockedReason ∈ user_navigated / window_hidden / clarify / auto_jump_disabled），`elapsedMs` 为跳转耗时。
  → toast「已转到「项目 · 会话」 [返回]」（5s）
```

外部入口（飞书，Step 14）：Adapter 收到文本 → 调后端同一决策函数 → 若 `autoExecute` 则 `app.emit("dispatcher:execute", decision)`（或后台决策结果放入前端订阅通道）→ 前端 webview（即使窗口隐藏也在运行）走上面同一个 `useDispatcher.execute` → 执行完成后前端 `invoke("dispatcher_report_execution", ...)` 写 `routing.executed` 并把结果文本返回给飞书 Adapter 发卡片。窗口不可见时不跳屏只置未读（FR-33）。

### 8.5 与 Nezha 现有代码的衔接（按已核对代码修正）

- **执行唯一入口在前端**：复用 `App.tsx` 现有 `tm`（`useTerminalManager`）与 `setTasks`/`persistTasks`/`mountProject`/`updateProjectView` 原语。后端 `TaskManager` 继续由前端经 `run_task`/`resume_task`/`fork_task`/`send_input` 调用；后端 Dispatcher **不直接持有 PTY 句柄做任务编排**。
- **`pty.rs` 最小增量**：仅给 `run_task`/`resume_task`/`fork_task` 追加 `Option` 参数（`model_id`/`subagent_model` 见 `model-routing.md` §4，以及 `resume_task` 独立新参数 `initial_prompt: Option<String>` 仅非空时附加位置参数），并在退出/创建点加只读 telemetry 打点；不改 PTY 输出 Channel 读取、尺寸合并、WebGL、退出码判据。
- **`send_input` 发送提示词**：统一在前端封装 `sendPromptToLiveTask(taskId, text)` → 调 `invoke("send_input", { taskId, data: "\x1b[200~" + text + "\x1b[201~" })`，50–150ms 后再 `send_input` `"\r"`（避免两条 invoke 合并；可加一个小 helper 串行 await 延时）。绝不把多行文本不带 bracketed paste 直接裸写进 PTY。
- **自动命名**：复用 `generate_task_name`（fast 档）；失败或超时用本地截断。左侧列表由前端 state + `task-status`/`task-session` 事件自然刷新，无需新事件总线机制（`dispatcher:navigate` 仅作为飞书异步通知前端跳转的可选辅助事件；主路径直接在前端调 `navigateToTask` 更简单可靠）。
- **权限与目录信任**：Router 永远不代批权限（`input_required` 不发送文本）；不代点目录信任确认（FR-11b）。
- **模型与记忆注入联动**：启动时模型按 `modelId`/`modelTier` 经 `ModelPolicy` 解析为 `model_cli_arg` 传 `--model`；规则注入已在 `UserPromptSubmit` hook 内按当轮输入动态完成（`docs/autonomy-architecture.md` §5.5），**Dispatcher 与 `pty.rs` 都不需要写注入上下文文件**，因此手动入口、统一入口、飞书入口自然享受同一套模型与规则策略。

---

## 9. Feishu 后续接入

### 9.0 微信与飞书统一远程通道（2026-12-25 下午最终拍板：都直连 Flow Router 统一入口，只对接一个地方；cc-connect 仅保留其他 bot 与 cron）

用户在微信实测发现回复是 `你好！… *ccs-claude-kimi--k3.2-flash[1m] · out 40 · in 52.6k … ~/Downloads/ClaudeWorkWeixin*`，明确指出这是 **cc-connect 自己在 `ClaudeWorkWeixin` 目录里跑的一个独立 Claude 会话**，绕过了 Flow Router 统一入口与模型/会话/规则体系。据此拍板：**微信和飞书都对接到统一入口、只对接一个地方，原 cc-connect 对微信与飞流这两个通道的 Agent 对接不要了**；cc-connect 进程本身保留运行（其余 6 个飞书 bot 与 10 个定时任务全部在 `claude-cron` 等别的项目下，完全不受影响）。

- **架构（唯一汇合点 = 后端 `src-tauri/src/remote_hub.rs`）**：
  ```
  微信 iLink 长轮询（src-tauri/src/wechat/ 原生 Rust） ─┐
                                                        ├─→ remote_hub::handle_incoming（唯一汇合点）
  飞书 WS 长连接（feishu/ WS Adapter + unified_hub_mode）─┘         │ ① 纯文字远程权限审批短路（仅 input_required 硬门）
                                                                    │ ② 其余消息 → dispatcher_decide（统一入口决策）
                                                                    ▼
                                              emit "remote-hub:execute" → 前端单例 DispatchExecutor
                                              （executeRemotePrecomputedDecision，ctx.remote 透传；
                                                channel != "desktop" 绝不跳屏、不改桌面 draft/状态）
                                                                    │ ③ 通过 remote_hub_execution_result 回报执行结果
                                                                    ▼
                                      remote_hub 按 taskId FIFO 登记期望回复 → 发简短受理回执到原渠道
                                                                    │ ④ 目标会话 Stop（输出安静）触发 on_task_turn_completed
                                                                    ▼
                                      按 taskId FIFO 取最早一条期望 → 取 JSONL final_assistant_text → 发回原渠道
                                      （同时统一会话记录里也有同一组「引用原话+回复」，统一会话一处可见）
  ```
- **微信原生适配器（`src-tauri/src/wechat/`）**：
  - 凭证：从原 `~/.cc-connect/config.toml` 的 `weixin` 平台只读迁移一次到 `~/.nezha/channels/wechat/config.json`（serde camelCase：`baseUrl`、`cdnBaseUrl`、`token`、`enabled`、`allowedUserIds`），**0600** 私有文件；同时迁移 cc-connect `get_updates.buf` 原始游标与 `context_tokens.json` 到 `state.json`（`syncBuf`、`contextTokens`）防切换窗口丢消息。`allowedUserIds` 非空时仅放行白名单 `from_user_id`（fail-closed 防陌生人远程执行）；token 只发给官方 `ilinkai.weixin.qq.com` / `*.weixin.qq.com` 域名（URL host 白名单校验 + `redirect(Policy::none())`），绝不写日志或前端 DTO。
  - 协议：`POST /ilink/bot/getupdates`（`Authorization: Bearer <token>`、`AuthorizationType: ilink_bot_token`、`X-WECHAT-UIN: base64(uint32)`，body `{ get_updates_buf, base_info: { channel_version } }`，超时随响应 `longpolling_timeout_ms` 调整，请求超时按正常空轮询处理）；游标 `get_updates_buf` 每批原子写 `state.json`（0600），重启从游标续拉不丢消息；`context_token` 按 `from_user_id` 持久化供回发；按 `from|message_id|seq|create_time_ms|client_id` 去重（最近 500 条落盘）并跳过启动前 60 秒以上的离线积压；只收 `message_type` 0/1 且非 bot 自循环。
  - 回发：`POST /ilink/bot/sendmessage`（`message_type=2`、`message_state=2`、`text_item`、`context_token`、UUID `client_id`），长回复按字符安全切成 ≤2800 字分片顺序发送，检查 `ret == 0`；`errcode=-14` 标记会话过期并在状态里提示需重扫码。
  - 图片：`item.type == 2` 用 `media.encrypt_query_param` 下载 `<cdn_base>/download?encrypted_query_param=...`，AES key 优先取 `image_item.aeskey`（32 位 hex 16 字节）否则 `media.aes_key`（base64 16 字节或 base64(32 hex)），用**纯 Rust AES-128-ECB + PKCS#7 去填充**解密（零新增 Cargo 依赖，FIPS-197 官方向量单测验证）落盘为本地图片文件。
- **飞书原生适配器改造（复用 Step 14 长连接）**：
  - `FeishuConfig` 新增 `unifiedHubMode`（serde camelCase，Rust 字段 `unified_hub_mode`，默认 false 兼容旧测试；本机开启写 `true`）：为 true 时 `process_inbound_message` 在**完成原有白名单校验、离线 60s 积压跳过与 message_id 持久去重之后**直接调用 `remote_hub::handle_feishu_inbound` 并返回——**不执行旧的 `/bind` 绑定优先绕过逻辑、不弹按钮确认卡**（全部回复走纯文本 `send_text_message`，因此**完全不需要配置 `card.action.trigger` 卡片回调**，永久避开「尚未配置卡片回调」弹窗！）。白名单 fail-closed：从 `cli_a909` 项目会话 `user_sessions` 键 `feishu:<chat_id>:<open_id>` 提取本应用作用域 `open_id` 写入 `allowedUserOpenIds`，`allowAllUsersInDm=false`、`allowedChatIds=[]`（用户本人私聊与拉群均可用，其他人一律拦截；飞书 `open_id` 按应用隔离，不能拿别的 bot 的 `ou_`）。
  - 图片支持：`parse_message_receive_event` 放行 `message_type == "image"` 并提取 `image` 与 `post` 富文本里的 `image_key` 列表到 `image_keys`；`remote_hub` 调 `/open-apis/im/v1/messages/{message_id}/resources/{file_key}?type=image` 下载字节落盘为本地图片（0600），`cardkit:card:write` 和 `im:resource` 权限已实测具备。
- **媒体出站与内置工具 / 会话内自造 Skill（2026-12-25 落地）**：
  - **微信媒体出站**（`wechat/media.rs`）：对齐 cc-connect `platform/weixin` 源码——`ilink/bot/getuploadurl`（`filekey`/`media_type` 1图2视频3文件/`to_user_id`/`rawsize`/`rawfilemd5`（纯 Rust MD5）/`filesize`（PKCS#7 密文长）/`no_need_thumb:true`/`aeskey` hex）→ 生成随机 16B AES key，用 `crypto.rs` 新增 **AES-128-ECB 加密 + PKCS#7 填充**（FIPS-197 官方向量与多长度往返单测）加密文件 → POST `application/octet-stream` 密文到 CDN（优先 `upload_full_url` 但**强制校验官方微信 CDN 域名**，非法回落 `cdn_base_url/upload?encrypted_query_param=...&filekey=...`；5xx/网络错最多 3 次，4xx 不重试）→ 取响应头 `x-encrypted-param` → 组 `media{encrypt_query_param, aes_key: base64(hex字符串), encrypt_type:1}` + `image_item{mid_size}`/`file_item{file_name,len}`/`video_item{video_size}` 发 `ilink/bot/sendmessage`。**`sendmessage` 绝不自动重试，`ret=-2` 限流立即报错停止**（对齐上游 issue #1742 防加重处罚）。
  - **飞书媒体出站**（`feishu/media.rs`）：纯 Rust 手写 `multipart/form-data`（安全过滤 boundary/文件名 CR/LF/引号）传 `/open-apis/im/v1/images`（`image_type=message` ≤10MB）或 `/im/v1/files`（`file_type=stream` ≤30MB）→ 拿 `image_key`/`file_key` 复用通用 JSON `post_im_card` 发 `msg_type="image"`/`"file"`（支持 `chat_id` 与 `open_id` 两种 `receive_id_type` 白名单），token 失效自动刷新一次；权限错误返回中文补 scope 指引（`im:image`/`im:resource`）；**原生媒体消息非卡片，不需要 `card.action.trigger`**。
  - **任务来源原路回传**：`remote_hub_execution_result` 在 `status="sent"` 登记期望回复时顺带把 `(task_id → channel, chatKey)` 写入 `~/.nezha/remote-hub/task-origins.json`（0600、保留最近 500 条）。`flow-tool` 进程内读自身已有的 `NEZHA_TASK_ID` 即可找到来源聊天原路回传图片/文件，无需改动 PTY env 或前端派发签名。
  - **`flow-tool` CLI 与 `SKILL.md` 原生挂载**：独立 bin（`src/bin/flow_tool.rs` → `nezha_lib::flow_tool::run_from_env()`）支持 `send-file` 与 `audit-skill`（G0 自检）；`send-file` 强制敏感路径拦截（canonicalize 后判定 `.ssh`/`.aws`/`.env`/`*.key`/`*.pem`/`~/.nezha/channels` 等）和外部目标 `--confirm-external` 确认门，顺序逐渠道发送并写审计日志。启动时 `install_runtime_assets` 原子释放二进制到 `~/.nezha/bin/flow-tool`、写 Logo 副本 `~/.nezha/assets/flow-logo.png`、同步 `flow-remote-send` 与 `flow-skill-forge` 两个内置 Skill 到 `~/.claude/skills/`（带 marker 才覆盖升级）。Claude 会话内自造 Skill 走「写标准 `SKILL.md`+脚本 → 临时目录自测 → `flow-tool audit-skill` G0 自检 → 本轮当场用脚本办完任务 → 后续跨会话由 Claude 原生 Skills 目录自动触发」。
- **图片进入会话方式**：`remote_hub` 把图片下载到私有 `~/.nezha/remote-hub/attachments/`（0700/0600），在执行 prompt 末尾附上图片绝对路径提示「请用 Read 工具查看图片」（Claude Code 原生 `Read` 工具直接多模态读本地图片，且路径不污染路由匹配关键词）。
- **统一入口决策与执行衔接**：
  - `remote_hub` 调 `dispatcher_decide(app, DispatchRequest { request_id, prompt, project_id_hint: None })`；`decision.auto_execute == true` 时 emit `"remote-hub:execute"` `{ decision, remote: { channel, chatKey, userText, requestId } }` 给前端 `useDispatcher`（新增监听），调 `executor.executeRemotePrecomputedDecision(d, rawPrompt, remote, channel)` 走与普通桌面统一入口完全相同的 `runRoute` / `DispatchExecutor`（按 taskId FIFO 队列、latch 防抢跑、`input_required` 门、`resume_task` 带 `initialPrompt`、难度自动模型档位、能力自动挂载全部一致）。因 `ctx.channel != "desktop"`，`patchChannel`/`notifyChannel`/`afterSuccess` 不修改桌面 `useDispatcher` 弹窗/draft 状态、不跳屏、不弹桌面 banner。
  - `!decision.auto_execute`（自「默认新建」规则后**仅剩安全/状态硬门**，低置信路由已默认新建不再到此分支）不弹桌面卡：按 `block_reason` 回**具体原因与可执行指引**（如 `target_input_required` → 该会话正等你批权限/提问，可回「允许/拒绝」处理权限，或发「/new 需求」强制新建；`untrusted_dir` → 请先在桌面打开该项目确认信任；`process_alive` → 进程连接异常请先在桌面重连；`project_unresolved` → 请先在桌面添加项目），并记入 `pending_clarifies`（按 `(channel, chatKey)` 隔离，10 分钟有效）供用户补充说明后重走路由（回「新建」仍加 `/new` 前缀强制新建，`decide_direct_new` 走 `default_project_id` 兜底自动执行）。
  - 执行结果通过 Tauri 命令 `remote_hub_execution_result` 回报（**登记期望回复的唯一时机是 prompt 真正下发到 PTY 或 resume 启动成功的那一刻，绝不在入队时提前登记**，防止把前一条正在跑的轮次回复错发给后排排队需求）：
    - `status: "sent"`（已下发/已 resume 启动，已知目标 `taskId`）：写入 `state.json` 的 `pending_replies`（按 `taskId` FIFO），并立即给远程聊天发简洁受理回执（**绝无 `*model tokens ctx%` 尾注**）；随后 `Stop` 完成时由 `on_task_turn_completed(task_id, transcript_path_hint)` 优先直接用 Hook 上报的 `transcript_path`（缺失再回落任务 `claude_session_path`）取 `final_assistant_text`，按该 `taskId` 最早一条期望发回原渠道并移除。目标 `failed` 时立即回报失败原因并清理期望。
    - `status: "queued"`（前端 `DispatchExecutor` 队列排队中，`QueuedDispatchItem` 携带 `remote` 上下文）：只发排队位置回执，**不写 `pending_replies`**；等队列排空真正 `deliverPasteNow` / `startResumeDrainOne` 成功时再上报 `sent` 登记期望。排队项过期、目标会话死亡/取消、手动取消或排空时被 `input_required` 挡住时，上报 `immediate`（`kind: cancelled` / `input_required`）明确通知原远程聊天不静默丢消息。分叉 `fork` 失败或无项目/无目标等未执行分支同样上报 `immediate` 原因。
    - 超时保护（2026-12-25 起按「最近活跃时间」计龄 + 双上限）：`PendingReply` 新增 `last_activity_at`（登记时初始化为 `created_at`，兼容旧数据缺失字段回落 `created_at`），当目标会话产生 `UserPromptSubmit` 或 `PostToolUse` 时按 60 秒节流刷新（预检无待回期望或距上次刷新 <60s 时零写盘）。下文「时长」均指距 `last_activity_at.unwrap_or(created_at)` 的**无活动时长 `idle_age`**（另记距 `created_at` 的绝对时长 `abs_age`）：满 15 分钟若目标仍在 `running`/`pending` 活跃处理中，只发一次「仍在处理中」进度提示（`slowNotified` 标记）**不删除期望**，`input_required` 与 `awaiting_review`（Stop 已触发、回复正在回填/发回原渠道途中）安静保留不删除；启动后 60 秒宽限期内不做「非活跃满 15 分钟」孤儿清理（也不跑僵尸 `input_required` 结算），避免重启恢复暂态 `idle` 误删期望与统一会话等待卡片；宽限期后非活跃（非 `running`/`pending`/`input_required`/`awaiting_review`）满 15 分钟才清理并提示。硬清理双上限：**`idle_age` 超 2 小时（`PENDING_REPLY_HARD_TIMEOUT_MS`）或 `abs_age` 超 6 小时绝对上限（`PENDING_REPLY_ABSOLUTE_TIMEOUT_MS`）**任一命中即清理，任何时候不受宽限期或回复在途保护豁免（跨轮续跑/长构建会被工具与用户输入持续刷新 `idle_age`，但绝不无限延期）。
    - `status: "immediate"`：立即把结果文本发回远程聊天（例如目标正 `input_required` 时直接提示该会话正在等审批并给出文字审批指引，同时挂起权限通知）。
- **权限策略与纯文字远程权限审批（2026-12-25 用户拍板：普通权限不需要我审批，只有敏感权限如删文件才需要，微信与飞书统一；不依赖任何卡片回调）**：
  - **智能放权门禁在 `PreToolUse` Hook 层拦截，而非事后弹窗再隐藏**：默认 `full_access`（界面标签「智能放权」）改为 `--permission-mode default` + 进程环境变量 `NEZHA_SMART_PERM=1`（不再传 `--dangerously-skip-permissions`，避免连删文件都不问；`ask`/`auto_edit` 保持原 CLI 参数并设 `NEZHA_SMART_PERM=0`）。`hooks.rs` `CLAUDE_EVENTS` 新增 `PreToolUse`（8 事件），启动时 `ensure_installed` + `regenerate_claude_settings` 自动写入 `~/.nezha/hooks/claude-settings.json` 并刷新全局 `_nezha_managed` 项；能力挂载的 `task_settings.json` 本身复制共享 `hooks`，天然覆盖。
  - `decidePreToolPermission(toolName, toolInput)` 纯函数规则：
    - **非敏感直接 `allow`**（零弹窗、零 `input_required`、零远程推送）：`Read`/`Glob`/`Grep`/`TodoWrite`/`BashOutput`/`WebSearch`/`WebFetch`/`Task`/`Skill`；文件写入（`Edit`/`Write`/`NotebookEdit`）目标不在敏感路径时 `allow`；`Bash` 命令未命中敏感模式即 `allow`（构建、测试、`ls`、`cat`、`grep`、`git status/diff/add/commit`、普通非 `--hard` `git reset`、`git checkout -b` 等全部直接跑）。
    - **敏感命令/路径 `ask`**（强制弹权限确认 → `permission_prompt` → `input_required`）：命令位置 `rm`/`rmdir`/`unlink`/`shred`/`srm`（`rm` 判定锚定命令起始/分隔符边界，不误伤 `grep rm file` 参数文本）、`find ... -delete`、`git clean` 带 `-f`、脚本删除 API（`shutil.rmtree(`/`os.remove(`/`os.unlink(`/`fs.rmSync(`/`fs.unlinkSync(`）、`Remove-Item`；`mkfs`/`dd of=`/`diskutil erase`；命令位置 `sudo`/`su`；`git reset --hard`/`git push --force|-f`/`git branch -D`/`git checkout --`/`git checkout .`/`git restore --worktree|.`；`pkill`/`killall`/`kill -9`；`curl|wget | sh`；重定向/`tee` 写 `/etc`、`/System`、`~/.ssh` 等，或 `Edit`/`Write` 写 `/etc/`、`/System/`、`~/.ssh`、`~/.gnupg`、`~/.aws/credentials`、`~/.claude/settings.json`。
    - **绝不自动 `allow`**（返回 `none` 不输出 decision）：`AskUserQuestion`（提问必须人选）、`ExitPlanMode`、所有 `mcp__*` 工具（尊重能力挂载 `permissions.deny` 与原生规则）、未知工具、`NEZHA_SMART_PERM != "1"`、非飞流任务（`NEZHA_TASK_ID`/`NEZHA_EVENT_DIR` 缺失）。
    - **多通道确定性**：PreToolUse 权限决策不写 `wx` 输家即退分支——每个 hook 进程独立算纯函数并输出同一份 `hookSpecificOutput`（`permissionDecision` + 简短中文 `permissionDecisionReason`），`events.jsonl` 落盘仍用 `tool_use_id` 独占锁去重；`event_watcher` 对 `PreToolUse` 落到 `_ => {}` 不改任务状态。
  - **权限与提问严格区分（`attention_kind`）**：`event_watcher::emit_active_status` 在 `status == "input_required"` 时记录 `LAST_ATTENTION_KIND[task_id] = normalize(ev.notification_type)`（`""` 兼容归一 `permission_prompt`），离开 `input_required` 或 `note_status` 非 `input_required` 时清除；同状态重复通知也先刷新 kind 再走去重早退。
    - `event_watcher::emit_active_status` 通知 `remote_hub::on_task_input_required`（离开该状态时清除 `perm_notified`）：`permission_prompt` 向**最近 30 分钟内有发消息记录的远程聊天（微信/飞书）**推送「🔒 敏感权限请求」提示（说明普通权限已自动放行，附会话标题、工具目标摘要与「允许 / 全部允许 / 拒绝」指引）；`elicitation_dialog`（提问/选项）只推「请到桌面选择选项，防远程误选」提示，不附审批关键词，10min 去重。
    - `handle_incoming` 收到审批意图词（`允许/同意/可以/y/allow/yes`、`全部允许/允许所有`、`拒绝/不允许/no/n/deny`）时：
      - 若存在 `input_required` 且 `attention_kind == "permission_prompt"` 的任务：二次确认仍实时满足后写 PTY（Allow `\r`、AllowAll `\x1b[B\r`、Deny `\x1b`），回执确认并清 `perm_notified`；
      - 若没有 `permission_prompt` 但存在 `elicitation_dialog` 提问任务：直接回复提示该会话在提问而非权限审批、请去桌面选择（**绝不写回车乱选菜单项**，也不把「允许」误当新需求派发）；
      - 若没有任何 `input_required`：「允许」等词按**普通需求**正常走统一入口。
- **cc-connect 侧切换（一次性迁移操作）**：先从 `config.toml` 读出微信 `token`/`base_url` 与「飞流」`app_id`/`app_secret` 保存到 Flow Router 的 `0600` 配置（全部 serde camelCase：`~/.nezha/channels/wechat/config.json` 写 `baseUrl`/`cdnBaseUrl`/`token`/`enabled=true`/`allowedUserIds`，`~/.nezha/channels/feishu/config.json` 写 `appId`/`appSecret`/`domain`/`enabled=true`/`unifiedHubMode=true`/`allowAllUsersInDm=false`/`allowedUserOpenIds`/`allowedChatIds=[]`）；备份原 `config.toml` 后**删除整个 `claude-weixin` 的 `[[projects]]` 块**（已核实 `claude-weixin` 下零 cron 任务、10 个 cron 全在 `claude-cron` 下），`POST /api/v1/restart` 优雅自重启并确认剩余 6 个项目与 10 个 cron 全部正常且 `claude-weixin` 已消失。严格保证 **cc-connect 先停掉这两个平台后，Flow Router 再连同一个微信 token / 同一个飞书 `app_id`**，绝不双跑抢消息。「设置 → 远程入口」面板展示这两个原生通道直连统一入口的实时状态（已配置无开关无输入框，仅未配置显示首次表单；右栏不放远程入口图标，统一会话图标为聊天 MessageSquare）。
- **运行边界（如实说明）**：微信与飞书原生适配器跑在 Flow Router App 进程内（App 最小化/隐藏到 Dock 持续在线，红叉关窗也是收起到 Dock 不断线）；**只有 `⌘Q` 完全退出 App 时两个远程通道暂停**，重开 App 自动恢复长轮询游标与 WS 连接。其他 6 个飞书机器人和 cron 定时任务由常驻 cc-connect 承载，不受 Flow Router 开关影响。

### 9.0A 历史方案存档：曾用本地 `cc-connect` 桥承载微信与飞书（已被上文替代，不再作为默认）

用户拍板：飞书不再让用户在设置里手填 App ID / App Secret（设置里也不展示开关与表单），直接复用本机正在运行的 `cc-connect`——把「给微信用的那个（`claude-weixin` 项目）」也给飞书用，并**支持远程权限与问答审批**（推翻早期「权限永不远程代批」约束）。以下结论全部对照本机运行的 `cc-connect v1.4.1` 官方源码（`core/setup.go`、`core/management.go`、`core/engine.go`、`config/config.go`、`platform/feishu/ws_shared.go`、`cmd/cc-connect/main.go`）逐行核实。

- **零配置本地发现与安全凭证处理（后端 `src-tauri/src/cc_bridge.rs`）**：
  - 自动读取 `~/.cc-connect/config.toml`（`toml` crate 解析通用 `toml::Value`），取 `[management]` 的 `enabled`/`port`（默认 9820）/`token` 与 `[[projects]]` 列表；不弹任何配置框。
  - 目标项目解析：优先名为 `claude-weixin` 的项目，否则第一个平台含 `weixin` 的 `[[projects]]`（用户「给微信用的那个」所指对象）。目标项目与它的 `platforms` 中判断 `feishu_configured`（是否已配 `feishu`/`lark` 平台）。
  - `management.token` 只存在后端变量/参数里，**绝不放进 Serialize DTO、绝不写日志/telemetry**；所有管理 API 请求 URL 硬编码为 `http://127.0.0.1:<port>`（回环字面量，不接受前端 host），token 只走 `Authorization: Bearer` Header；`reqwest` 客户端固定 `.redirect(Policy::none())` 防 Bearer token 被重定向带走；错误一律 `.without_url()`。
- **备选接入方式（用户直接给出已有飞书应用 `app_id`/`app_secret`，免扫码建应用）**：当用户已有一个现成飞书机器人（例如名为「飞流」的机器人）并提供 `app_id` 与 `app_secret` 时，无需走扫码 `PersonalAgent` 建应用流程，直接：
  1. 先只读核对 `config.toml` 所有项目的 platforms，确认该 `app_id` **未被其他项目占用**（若已挂在别的项目下，绝不重复 append 到目标项目，防止同 app_id 多 platform 共享长连接导致单聊重复回复），并确认 `~/.nezha/channels/feishu/config.json` 不存在或不是同一 `app_id`（防跨进程抢 WS）；
  2. 备份原 `config.toml` 到私有 0600 目录并记录 cron 列表与平台基线后，调官方 `POST /api/v1/projects/{target}/add-platform`，body `{ type: "feishu", options: { app_id, app_secret, allow_from: "*" }, work_dir: "", agent_type: "" }`（`claude-weixin` 已有平台存在时 `work_dir`/`agent_type` 不会覆盖原 agent 配置，原 `weixin` 平台保留）；
  3. 将 `config.toml` 权限收紧为 `0600`，调 `POST /api/v1/restart` 优雅自重启并验证 `uptime_seconds` 回落、`claude-weixin` 同时有 `weixin` 与 `feishu` 且 `connected=true`、cron 总数与启用数与重启前一致，再用飞书 `/auth/v3/tenant_access_token/internal` 与 `/bot/v3/info` 只读验证凭证有效。`app_secret` 只落 `~/.cc-connect/config.toml`（0600），绝不写进仓库代码、文档或 git 提交。
- **接入流程（扫码方式，用户唯一动作：飞书官方授权确认一次，无需手填任何凭证）**：
  1. `cc_bridge_start_feishu_bind` 预检：`management` 可用、找到目标微信桥项目；若目标项目已配置飞书平台则直接提示已接入不重复覆盖（保护现有机器人配置）。`AtomicBool` 单飞防并发。
  2. 调 `POST /api/v1/setup/feishu/begin`（cc-connect 服务端走飞书官方 `accounts.feishu.cn` PersonalAgent 设备注册 `archetype=PersonalAgent`），拿 `{ device_code, qr_url, interval, expires_in }` 存内存 `BIND_STATE` 快照（不落盘、不写日志），emit `cc-bridge:bind-progress`。
  3. **打开官方授权页**（生成独立 `app_id`，不碰现有 6 个飞书 bot、不与其长连接抢消息）：前端点「打开飞书授权页」调 `cc_bridge_open_auth_page`——后端只打开 `BIND_STATE` 中由 `begin` 返回的那个 `qr_url`，并二次校验必须以 `https://accounts.feishu.cn/` 或 `https://accounts.larksuite.com/` 开头，用 Rust `tauri_plugin_opener` `open_url` 打开（不走 webview opener ACL scope，也不接受前端传任意 URL）。用户可在浏览器直接确认授权，或用飞书 App 扫页面上的官方二维码。
  4. 后台任务按 `max(interval, 2)` 秒轮询 `/api/v1/setup/feishu/poll`（body 带 `{ device_code, base_url }`，每次回传响应里的最新 `base_url` 以支持 feishu→lark 自动切换；`slow_down` 额外退避 2s；总超时 `min(max(expires_in, 60), 900)` 秒）。`denied`/`expired`/`error` 立即终止并把原因写进快照。
  5. `completed`（得 `app_id`/`app_secret`/`owner_open_id`/`platform`）后：
     - 先备份原 `~/.cc-connect/config.toml` 到 `~/.nezha/backups/cc-connect/config-<ms>.toml`（目录 0700、文件 0600，绝不打印内容）；
     - `POST /api/v1/setup/feishu/save`，body `{ project: target_name, app_id, app_secret, platform_type, owner_open_id, work_dir: "", agent_type: "" }`。源码核实 `EnsureProjectWithFeishuPlatform` 对已有项目采用**纯文本行插入追加 `[[projects.platforms]]` 块**——**原 `weixin` 平台、agent 配置、`work_dir`、注释与其他项目全部不动**；`SaveFeishuPlatformCredentials` 只更新新追加的该 feishu 块，并设 `allow_from = owner_open_id`（**只扫码者本人 `open_id` 可用**，其他飞书用户发消息会被拒绝）；
     - `POST /api/v1/restart` body `{}`：源码核实 `handleReload` 不会热加平台，官方路径是 `RestartCh` 优雅关停（关闭平台连接与内存调度器）→ `instanceLock.Release()` → `syscall.Exec` 原地自重启（**PID 不变**，重启后从磁盘 `CronStore` 自动重载定时任务、`claude-weixin` 微信会话 transcript 保留可 `--resume`）。用 `/api/v1/status` 的 `uptime_seconds` 比重启前变小来**确认 `exec` 重启真实发生**（超时 60s），再轮询 `GET /api/v1/projects/{name}` 直到 `platforms` 里出现 `feishu`/`lark` 运行实例（超时 45s）。
  - 状态查询 `cc_bridge_get_status` 同时返回实时探测状态与内存 `BIND_STATE` 快照，前端 `RemoteBridgePanel` 收起/重开、切项目重挂都能恢复当前二维码链接与进度文案。
- **远程权限与问答审批（支持远程）**：
  - 本机 `claude-weixin` 实测 `agent.type="claudecode"`、`mode="default"`。源码核实 cc-connect 在 `default` 模式下把 Claude Code 权限请求渲染为交互按钮卡（`允许` / `拒绝` / `全部允许`，回调 `perm:allow` / `perm:deny` / `perm:allow_all`），提问渲染选项按钮卡，由 cc-connect 原生 `--permission-prompt-tool stdio`/stdio 控制协议把用户选择送回对应 Claude 进程；
  - 权限安全由 cc-connect 原生机制保证：`allow_from` 锁定扫码者 `open_id` + 引擎核对点击者 `user_id`（回答他人 prompt 需 authenticated `user_id`）+ 会话归属当前 session_key；
  - 这条远程链路跑在独立常驻的 `cc-connect` 进程里：**即使 Flow Router App 完全退出，飞书远程对话与远程权限审批依然在线**（优于旧内嵌 WS 只在 App 运行期响应的方案）。远程会话不会向桌面 Nezha PTY 盲发按键；桌面端 `input_required` 不代按回车的前端安全门保持不变。
- **与旧 Step 14 内嵌飞书直连 WS 的关系**：原 `src-tauri/src/feishu/` 代码与测试完整保留作未启用的备选；本机未生成 `~/.nezha/channels/feishu/config.json` 时它启动即不联网。设置弹窗不渲染手填 App ID 的 `FeishuSettingsPanel`，也不渲染自治开关表单；统一由「设置 → 远程入口」面板展示 `remote_hub` 原生通道状态（`cc_bridge` 与旧 `FeishuSettingsPanel` 均不挂载界面）。

### 9.1 Step 14 飞书 WebSocket 适配器实装规格（2026-12-25 对照官方 `lark-oapi 1.10.0` 源码与开放平台文档定稿；协议实现由 §9.0 复用并开启 `unifiedHubMode`，旧 `/bind` + 卡片按钮流程仅作历史兼容）

- **协议与依赖（官方一手参数，非纸面猜测）**：
  - 新增依赖 `tokio-tungstenite`（`default-features=false`，仅 `connect` + `handshake` + `rustls-tls-native-roots`）与 `futures-util`（`std` + `sink`）；复用现有 `reqwest(rustls)`，不引 OpenSSL/native-tls、不引 `protoc`。
  - **Endpoint 握手**：`POST <domain>/callback/ws/endpoint`（`domain` **硬白名单仅限** `https://open.feishu.cn` 或 `https://open.larksuite.com`，防止改配置把 AppSecret 外泄到攻击者域名），Header `locale: zh`、非空 `User-Agent`，JSON body `{ "AppID": app_id, "AppSecret": app_secret }`（官方 Python SDK `_get_conn_url` 原样做法，**无需先换 token 即可拉 WS 端点**）。响应 `{ code:0, data:{ URL:"wss://...?device_id=...&service_id=...", ClientConfig:{ ReconnectCount, ReconnectInterval, ReconnectNonce, PingInterval } } }`；校验 `code==0`、`URL` 以 `wss://` 开头且 query 含整数 `service_id`（与 `device_id`）。
  - **自写最小 protobuf wire（`feishu/pb.rs`，零运行时 proto 依赖）**：`Header{1:key(string),2:value(string)}`；`Frame{1:SeqID(varint u64),2:LogID(varint u64),3:service(int32 varint),4:method(int32 varint),5:headers(嵌套 message 重复),6:payload_encoding(string),7:payload_type(string),8:payload(bytes),9:LogIDNew(string)}`。解码器全边界检查、按 wire type（0/1/2/5）跳过未知字段、拒绝非法 wire type，防畸形包 panic。单测用**官方 `pbbp2_pb2.Frame.SerializeToString()` 生成的黄金 hex** 逐字节比对 ping 与 ACK 编码。
  - **帧语义（与官方一致，`method` 易写反已按官方枚举核实）**：`method=0` 为 CONTROL、`method=1` 为 DATA；`type` header 取值为 `"ping"|"pong"|"event"|"card"`。客户端定时发 ping：`SeqID=0,LogID=0,method=0,service=<URL service_id>,headers=[{type,ping}]`；收到 `pong` 更新 `PingInterval`（兼容后续 `ClientConfig` 推送）。DATA 帧 header `sum>1` 时按 `message_id` 聚合 `seq` 分片（5 秒过期清理窗口，按 `seq=0..sum-1` 顺序拼接，总缓冲上限 10MB）。
  - **3 秒时限与立即 ACK（绝不阻塞 WS 读循环）**：所有 DATA 帧**读完立刻经独立 writer 任务通道回 ACK 二进制帧**（克隆入帧字段与 headers、追加 `biz_rt` 耗时 header、`payload = {"code":200}`——当 `type=="event"` 且 `header.event_type=="card.action.trigger"` 时，纯内存处理返回 toast 可随 ACK 带 `"data": base64(JSON)` 一起发出，其余消息一律先回 `{"code":200}` 再 `tokio::spawn` 后台处理，保证 <3s ACK 且 ping/pong 不积压）。单写者 writer task 独占 WS sink（ACK/ping 统一经 mpsc 队列发送，杜绝并发写帧交错）。
  - **卡片回传必须走新版 `card.action.trigger`**：官方明确「旧版消息卡片回传交互不支持长连接」。所有回复卡片采用 **JSON 2.0**（`"schema":"2.0"`, `body.elements` **直接放 button 组件，不放已废弃的 `action` 容器**），按钮用 `behaviors:[{"type":"callback","value":{...}}]`；回调里自定义参数在 `event.action.value`、点击者 `event.operator.open_id`、群会话 `event.context.open_chat_id`（回退 `context.chat_id`）、消息 `event.context.open_message_id`（已核对官方 `P2CardActionTrigger` 模型类）。

- **凭证、权限与隐私红线**：
  - 存 `~/.nezha/channels/feishu/config.json`（目录 0700、文件 **0600** 原子写），**不进 `AppSettings`、不进任何 telemetry 事件、不写日志**；`feishu_get_config` 返回给前端的视图只含 `hasAppSecret` 与掩码 `****后4位`，绝不回传完整 `appSecret`；reqwest 错误一律 `.without_url()`。`tenant_access_token` 走 `POST <domain>/open-apis/auth/v3/tenant_access_token/internal` 内存缓存（提前 300s 过期刷新，失效码重试一次），不落盘。
  - **白名单 fail-closed**：默认 `allowedUserOpenIds` 为空时**拒绝所有消息**（在单聊拒绝回执里回显发送者本人的完整 `open_id` 方便用户自查配置，群聊只给简短提示不公开他人 open_id）；可显式勾选 `allowAllUsersInDm`（默认 false）才放开所有单聊。`allowedChatIds` 非空时群消息还须命中群白名单。卡片按钮点击者也必须通过白名单（`allowedUserOpenIds` 命中，或开启单聊全放时的原消息发送者本人），且确认 token **服务端内存暂存、一次性消费、10 分钟过期**，卡片 `value` 里只放随机 token/requestId 绝不塞完整 `RouteDecision`，防群成员伪造/重放按钮扩权。
  - **防自循环**：`sender_type != "user"`（机器人/app 自发消息）一律忽略；非 `text`/`post` 文本消息回提示卡。群文本先剥离 `@_user_\w+` 与 `@_all` 提及占位符，避免被当成 `@项目`。
  - **离线与 B5 边界**：App 完全退出后飞书暂停响应（无后台 daemon 承诺）；正常断开时记录 `last_offline_ts` 到私有 `state.json`，下次建连成功向存在绑定关系的会话补发一次「分流已重新上线，离线期间消息不会自动补执行，请按需重发」提示。入站消息 `create_time` 早于本次建连成功时间超过 **60 秒** 视为离线积压：跳过自动执行并回复说明卡（计数 `skippedOffline`）。

- **消息路由、绑定、归属与执行桥（FR-30/33/37）**：
  - `message_id` 幂等去重：内存 LRU（2000 条）+ 私有落盘 `dedup.json`（最近 1000 个 `{id, ts}` 原子写，重启后也不会因重推重复执行）。每收到一条先按 key 幂等后**立即 ACK**，处理全部在后台任务。
  - **归属标记与指令**：交给 Dispatcher 或目标会话的 prompt 前统一加 `[from: <ou_+前6位>]\n` 归属前缀（纯函数保证不重复加）。支持机器人文字指令：`/help`（用法卡）、`/bind <任务名或ID关键词>`（绑定当前单聊 `chat_id` / 群话题 `thread_id` / 无话题群 `chat_id+sender open_id` 到指定真实任务；无参数时尝试绑定本会话最近一次路由目标任务）、`/unbind`（解绑当前 key）、`/status`（连接与绑定状态）。
  - **会话绑定优先级**：纯函数 `binding_key_for_message`（单聊 `p2p:<chat_id>`；群有话题 `thread:<thread_id>`（无 `thread_id` 回退 `root_id`）；无话题群 `gs:<chat_id>:<sender_open_id>` 按发送者隔离）。有绑定且任务仍存在且未删除 → **直接构造目标 `RouteDecision`**（按任务当前状态走 `continue_active` 或 `resume_inactive`，`autoExecute` 仍受 `input_required` 安全门约束；任务若正 `input_required` 则不粘贴输入，回卡片提示去桌面处理权限/提问确认）；绑定目标已不存在则自动清 stale 绑定并回退 Dispatcher。无绑定才调后端 `crate::dispatcher::dispatcher_decide(app, DispatchRequest{...})`（**复用同一后端决策函数，Adapter 不重写路由逻辑**）。
  - **远程执行是否需确认**：直接尊重 `RouteDecision.auto_execute` 与 `action`（不另设阈值）：`autoExecute && action != "clarify"` → 直接下发执行；否则回 **G3 确认卡**（显示动作、目标、理由、模型档位友好名、置信度 %、blockReason 中文说明），有明确可执行动作（`continue_active/resume_inactive/create_new/fork` 且有目标/项目）时提供「确认执行」「忽略」按钮（确认时服务端把 action 置可执行或按用户确认放行，经前端同一执行门）；`clarify` 仅回候选/澄清说明卡 + 「不是这个」反馈按钮，避免盲跑错会话。每次回执卡均带 **「不是这个/纠正」** 按钮（`behaviors` value `{"action":"wrong_route","requestId":...}`）→ 点击后调 `dispatcher_feedback(requestId, "reassign")`（写 `routing.feedback` 并标 recent 纠正）并 toast 确认。
  - **前端执行通道（单一 `DispatchExecutor` 单例，不新开第二套任务队列锁）**：后端下发事件 `dispatcher:execute`（payload `{ deliveryId, requestId, decision, originChannel: "feishu" }`）→ 前端 `useDispatcher` 新增的 `executeRemoteDecision` 调同一个 `DispatchExecutor` 新增公开方法 `executePrecomputedDecision(d, prompt, "feishu")`（复用同一实例的 per-task 串行链、FIFO 排队、排空 latch、权限确认防回车门与 `safeRecord`）。对 `channel !== "desktop"` 统一走 `patchChannel`/`notifyChannel` 守卫：**不改桌面弹窗 phase/banner/lastMessage、不弹 toast 打扰桌面、`restoreView`/`navigateToTask` 均不调用（绝不跳屏）、不 `markTaskRead`（保留未读）**；排队项记录 `channel` 使稍后队列排空也不清未读/不弹桌面 toast。桌面 `channel==="desktop"` 原路径行为逐字节不变（现有 Dispatcher 测试全绿）。
  - **两段式飞书回执卡**：① 后端决策/入队确认后立即回「路由与执行受理卡」（项目/目标会话、动作、模型档位「高级/复杂」或「基础/快速」、置信度、是否自动执行或已转排队第几位）；② 前端每次执行回报仍走 `dispatcher_record_execution` 写统一 telemetry，同时在 `useDispatcher` 的 `recordExecution` 里附带 fire-and-forget 调 `feishu_report_execution`（后端仅当 `requestId` 在飞书在途 `pending` 表内才处理，桌面请求直接忽略！）：`result=="queued"` 回进度卡并保留 pending 等待最终排空回报；其余终态（`sent/created/resumed_with_prompt/blocked_input_required/failed/...`）回「最终结果回执卡」（含目标会话、结果中文说明、耗时、去桌面 Nezha 查看提示与「不是这个」按钮）并移除 pending（或转入短 TTL 仅接受反馈按钮的保留窗以支持「不是这个」）。权限/AskUserQuestion 审批**仍必须回桌面 Nezha 处理**（飞书不代按权限允许、不扩大权限），卡片文案明示。

- **设置与入口 UI**：
  - 入口放在应用设置（`AppSettingsDialog`）新增导航项 `feishu`（`MessageSquare` 图标，`labelKey` `appSettings.feishu`）：`FeishuSettingsPanel.tsx`（≤380 行，复用 `au-*` 样式类，chip 选择域无需 Select Portal；App Secret 密码输入框留空表示保留原值；白名单 textarea 每行一个 open_id/chat_id；「测试凭证与连通性」按钮只拉 token 与 WS endpoint 校验不建常驻连接；「保存并连接 / 断开连接」按钮；实时状态卡显示连接状态/最近消息/计数与 B5「App 退出后暂停响应」提示；底部「会话绑定」列表支持单个解绑 + 「最近收发动态」列表方便联调验收）。`src/i18n.tsx` 补 `appSettings.feishu`。
  - 命令（全部注册 `lib.rs`）：`feishu_get_config`、`feishu_save_config`、`feishu_connect`、`feishu_disconnect`、`feishu_test_connection`、`feishu_report_execution`、`feishu_list_bindings`、`feishu_unbind`、`feishu_list_activity`。启动时 `lib.rs::setup` 调 `feishu::init(app.handle().clone())`（`enabled && app_id 非空 && app_secret 非空` 才后台自动连，未配置绝不联网）；退出 `RunEvent::Exit` 调 `feishu::shutdown()` 关闭长连接。

- 每个聊天/话题可绑定一个默认任务；有绑定时直接走绑定；无绑定才走 Dispatcher。
- 入站消息加 `[from: sender]`（OpenLobby 做法），并做用户/群白名单。
- 回复卡片展示：目标项目/任务、动作、理由、模型档位、是否需要确认。
- 审批卡片：允许/拒绝、AskUserQuestion 选项，走现有任务权限链路。
- 同一 `message_id` 幂等；重复推送不重复 dispatch。
- 流式/分段回复可选；首版先回“已接收 + 进度 + 最终结果”。

---

## 10. 分阶段实施（已并入统一 Step 计划）

> 实际执行顺序以 `docs/execution-plan.md` §7（Step 1–14）与每步用户确认后的 Review 单为准。原 PRD Phase 对应关系如下：

| 原 Phase | 并入 Step | 内容 |
|---|---|---|
| **Phase 1：MVP** | **Step 3（前置模型最小路由）→ Step 4（后端纯决策）→ Step 5（前端执行 + 总台 UI + 自动跳转）** | 总台输入框 + 显式 `@项目/#会话` 与 `/new` `/fast` `/deep` `@model` 短路 + 5 分钟 sticky；SessionCard 索引（真实 `status` + `processAlive`）+ 关键词/最近活跃召回 + `extract_task_facts`；单 Router LLM（fast 档、`--json-schema`、20s 超时）+ 置信门控（含 FR-11b 目录信任边界）；`continue_active` / `resume_inactive`（`initialPrompt`）/ `create_new` / `clarify`；**按 taskId FIFO（`idle` 或 `awaiting_review` 排空）与 `input_required` 禁代发**；`routing.*` 事件 + `recent.json`；左侧可见、**自动跳转 + 返回撤销**（§5.8）。 |
| **Phase 2：模型路由** | **Step 9（S4a 难度自动选模型）**；Planner/Reviewer 工作流拆到 **Step 13** | Step 9：难度评估 + `ModelPolicy.thresholds` 自动档位、`/fast` `/deep` `@model` 显式优先、原因展示；Step 13 才做 Planner/Reviewer 串行工作流与 carry_over（FR-29）。 |
| **Phase 3：多模型协同** | **Step 13（S5）+ 2026-12-25 全自动修订** | `delegate` + 预算/深度（≤1）/子任务（≤4）上限；独立 Reviewer 上下文（交叉模型）；默认开启 + 自然语言模型/协同意图优先 + 预算内免确认；并行 worktree 系统判定（默认开），跑完自动原子合入主工作区（不 commit），用户说「提交」自动 commit 并清理 worktree；子任务均为真实 Nezha 任务。 |
| **Phase 4：飞书与远程** | **Step 14（S6）** | Feishu WebSocket 长连接 Adapter（无需公网回调）；聊天/话题绑定 + 用户/群白名单 + `message_id` 幂等 + 卡片回执/进度；远程执行经 `dispatcher:execute` → 前端 webview `useDispatcher`（保证 PTY Channel 与前端任务状态一致），窗口隐藏时不跳屏只置未读；**Nezha App 完全退出后不接收飞书（B5 边界）**。 |

---

## 11. 验收与评测

### MVP 验收

1. 活跃会话匹配时直接转入，不新建重复任务。
2. 休眠会话匹配时能 resume 并发送，左侧回到活跃组。
3. 无匹配时自动命名并在解析到的项目下创建任务，左侧立即可见、可继续对话。
4. 两个候选相近时返回确认列表，不自动误发。
5. 同一任务并发派发按 FIFO 发送，不并发写坏 PTY。
6. 路由模型超时/异常时不自动发送。
7. 所有派发记录可查：目标、动作、置信度、原因、结果。

### 评测指标（借鉴 pi/Native）

- 路由完全正确率（项目 + 会话/新建）
- False Auto（错误自动派发率，目标 0）
- Clarify 打扰率
- Resume 成功率
- P50/P95 路由延迟
- 每次派发成本
- 用户 `--fix` 修正率

建议用 50–100 条真实需求做冻结盲测集，调阈值只用训练集。

---

## 12. 待定问题与决策状态（2026-12-24 更新）

已拍板 / 已定方案（不再待定）：

- **模型档位具体映射**：已定，采用 CC Switch 聚合按模型名路由 + `ModelProfile` / `ModelPolicy`（唯一定义在 `docs/model-routing.md` §3），`--model` + `model_cli_arg`（`oneM` 加 `[1m]`）每任务传参，子代理用进程 env `CLAUDE_CODE_SUBAGENT_MODEL` 覆盖（均已实测）。不接独立 Codex/Kimi agent 链路。
- **自动新建无项目锚点时的归属**：已定（FR-17）——**不自动新建目录、不猜项目**；优先用用户配置的默认项目（若设置了默认项目则 `clarify` 展示默认选项一键确认，或按设置直接确认新建到默认项目），未配置默认项目则 `clarify` 让用户选已有项目。内置 `Inbox` 目录首版不做（避免产生用户没要求的仓库目录）。
- **是否允许自动 fork 作为默认**：首版 `fork` 保留在显式指令 `/fork` 和 Step 13 后的安全中间档；**默认不自动 fork 替代 `continue_active`/`clarify`**（避免用户莫名其妙看到分叉会话），低置信时进 `clarify` 让用户可选「分叉到该会话」。

仍需在对应阶段 Review 单里确认的局部细节（不影响 Step 2–5 主干开工，届时给默认值建议）：

- **子任务在左侧如何展示**（Step 13 前定）：建议子任务带 `parentTaskId`（需先按 AGENTS 规则在 `types.ts`/`storage.rs` 同步字段）并在现有 `TaskListItem` 上做轻量子项缩进/徽标，或在父任务组下折叠展示；单文件保持 ≤400 行。
- **难度 4/5 的成本上限与预授权**（Step 9 / Step 13 前定）：建议 Step 9 只改模型档位不做预算扣费，难度 ≥4 默认可直接选 `deep`（档位只影响模型选择），但进入 Step 13 Plan-Execute-Review 多代理工作流前**默认弹一次预算确认**（预估子任务数与 token 上限），`maxTaskCostUsd` 默认不设死值而设「单次协同最多 N 轮子任务/分钟数」兜底。
- **Step 13 有界多模型协同的落地方案（2026-12-25 定稿并实装，替代此处未决项）**：
  - **入口与预授权（2026-12-25 全自动修订：默认开、自然语言优先、预算内免确认自动跑）**：
    - 多模型协同**默认开启**，入口为统一入口派发层 `DispatchExecutor`（右侧统一会话面板/统一入口 `autoCollab` 直接 `startFromConfirm` 启动；左侧 `TaskPanel` 底部无输入框，`CollabConfirmDialog` 不在 `App` 挂载、不弹预算确认卡阻塞）。兼容旧 `/collab`、`--workflow` 命令并剥离，但**完全靠自然语言即可驱动**。
    - 纯函数模块 `src/utils/nlIntent.ts` 统一解析自然语言意图：
      - `parseModelIntent(text, policy)`：识别 `Kimi`（→ deep 档对应模型）、`DeepSeek / 深度求索`（→ fast 档模型）、`高级/复杂/深度/更强的模型`（→ deep）、`快速/基础/轻量/便宜模型`（→ fast），输出 `modelIdOverride` 与 `explicitModel`；兼容 `@model:<id>`。
      - `parseCollabIntent(text)`：`noCollab`（`不用协同/不需要协同/不要协同/直接改/直接做/不用规划/单模型/不用 review/不用审查` 等）优先；`forceCollab`（`协同/多模型/先规划再改/先出方案再改/交叉审查/交叉 review/找人审查/找人 review/让另一个模型` 等）。
      - 工作流决策 `decideWorkflowMode`：① `noCollab` → 单模型；② `forceCollab` → 协同；③ `explicitModel`（自然语言指定模型或显式模型指令）且未明确要求协同 → 单模型（**用户说了用什么模型就优先听用户的**）；④ 其余系统按难度/风险自动判定：新建需求难度 ≥4 或 `risk == "high"` → 协同，难度 ≤3 简单需求 → 单模型（默认 fast/deep 按阈值选模型，避免小需求白跑多轮模型）。
    - 接入点 `DispatchExecutor`：显式模型覆盖优先于 Router 解析出的 `modelId` 作用于 `create_new` 与 `resume_inactive`（若用户指定模型但 Router 判为 `continue_active` 活跃会话粘贴，则改为用指定模型新建任务，不在运行中的 PTY 硬换模型）；判定为协同且目标项目明确时调用注入的 `deps.autoCollab` 直接启动 `CollabRunner`（默认上限：子任务 ≤4、修复轮 1、**总时长不限（由 15 分钟无实质进展看门狗防卡死）**、150 万 token / 估算 $5，权限模式 `full_access` 以便自动改代码），不再弹确认窗。协同修复轮 `resumeTaskWithPrompt` 以 `allowHiddenWindow=true` 恢复，窗口最小化/后台也能自动完成修复闭环。
  - **A1 架构边界（Executor 必须是真实 Nezha 任务）**：
    - `Executor`（以及可选并行 `Worker`）由**前端 hook `useCollabWorkflow` 调 `App.tsx` 既有编排函数 `handleSubmitTask` / `resumeDispatchTask` 创建与续跑**（真实 PTY、`Channel` 输出、`task-status` hook 状态机、左侧任务列表可见；续跑修复轮复用 `--resume <sessionId>` + `initial_prompt` 通道，不新造粘贴输入逻辑）。`modelId` 用难度解析出的 `deep` 档模型（用户在确认卡也可改选基础/高级档）。
    - `Planner` 与 `Reviewer` 由后端 `src-tauri/src/collab/` 调 `agent_assist::run_headless_assist`（内部固定 `--permission-mode plan --tools "" --no-session-persistence --output-format json --json-schema --max-budget-usd`）——**天然只读无工具、独立短暂上下文、不落会话文件、绝不触碰 PTY**。Planner 模型取 `roles.planner`（默认 `deep`/Kimi），单次预算上限 `$1.5`、单次响应超时 **300s**（`HEADLESS_PLAN_REVIEW_TIMEOUT_SECS`）；因 headless 固定 `--tools ""` 无文件工具，宿主在 prompt 中附带只读采集的「项目简要画像」（顶层目录清单、`package.json` name 与 scripts 键、README 前 1500 字符，总长 ≤4000 字符）供 Planner 贴合真实仓库规划；Reviewer 单次预算上限 `$1.5`、单次响应超时 **300s**。因 Planner/Reviewer 走 `--output-format json` 非流式一次性吐结果（运行中无增量 stdout 可观测），保留 **300s 单请求防挂死响应超时**（只防模型 API 死等挂起，不是协同总时长限制；超时即转 `paused_budget` 给出「重试/跳过 Planner」按钮，绝不无限卡死）。
  - **Reviewer 上下文与交叉模型硬约束**：只给 Reviewer 五类输入：① 原始需求原文（非 Executor 自述）② 验收标准数组 ③ 计划标题/步骤摘要 ④ 代码 diff（按 `task.baseBranch` 作为 `baseRef` 计算 `git merge-base HEAD <baseRef>` 得起点 sha 后 `git diff <sha>`（找不到 merge-base 回退 `HEAD`），因此分支上已 commit 的改动同样可见；外加 `git ls-files --others --exclude-standard` 未跟踪非二进制文本前 80 行，总截断 80,000 字符；并行 Worker 各 worktree 分段标注）⑤ 测试/命令事实（`session::validate_session_path` 校验 JSONL 归属后 `extract_task_facts` 提取的 `commands` 最近 30 条、工具 `is_error` 的 `error_excerpt` 摘录与错误计数，**绝不传 `final_assistant_text` 或会话思维链**；以及用户在确认卡显式勾选才运行的验证命令输出——后端用 `tokio::process::Command` **直接 exec 不经 shell**（首 token 为程序名，拒绝含重定向/管道/命令替换字符参数），`env` 仅取登录环境白名单与 PATH/HOME，`process_group(0)` 超时 60s 进程组 SIGKILL，stdout+stderr 合并截断 12k 字符）。模型经 `resolve_profile_for_role(&policy, "reviewer", &profiles, Some(executor_base_model_id))` 解析；若 `reviewCrossModel=true` 且池内无第二个支持工具的不同模型导致 Reviewer 与 Executor 同模型，报告如实标 `crossModelApplied=false` 并在 UI 注明。Reviewer 只输出 findings；Rust 复核 `effectivePass = review.verdict=="pass" && 无 high/medium findings`（模型嘴上说 pass 但留了高危问题不算过），Executor 才负责改代码。
  - **有界 delegate 与预算硬上限**：
    - 深度 `min(policy.maxDelegationDepth, 1)` 恒 ≤1（子任务不再派生子代理）；`maxSubtasks = min(4, policy.maxSubtasks)` 默认 4、上限 4；修复轮次 `maxFixRounds` 默认 1（clamp 0..2）。
    - **并行 worktree 自动判定（2026-12-25 修订：默认允许、系统判断、跑完自动合回主工作区但不自动 commit）**：`parallelWorkers` 配置默认 `true`，`resolve_parallel_allowed` / `resolveParallelAllowedJs` 改为系统规则（`requested` 且难度未知或 `>=3`）；`ensureExecutorsLaunched` 去掉难度 5 硬限，仅在 Planner `suggestedSubtasks`（Planner prompt 本就只收「相互独立、适合并行」的子任务）≥2 时自动创建 ≤`maxSubtasks`（≤4）个 worktree Worker（串行逐个创建防同毫秒 taskId 撞车与 git 锁竞争），不足 2 个自动退回单 Executor 本地执行。Worker 可在自己 worktree 分支内 commit（便于 Reviewer diff 完整），但不得 push 或合并其他分支。
    - **跑完自动工作区合并（不动主分支 HEAD、不产生 commit）**：当协同进入 `done`（审查通过或达到最大修复轮收尾）或用户点「保留现场并结束」时，自动调用后端 `worktree_merge_to_workspace` 把各 worktree 改动合入主项目工作区：
      - 在主仓当前 `HEAD`（记为 `main_head`）下，对每个 worktree 先执行 `git add -N -- .`（intent-to-add 让未跟踪新文件进入 diff，**不创建任何 commit**），再取 `git diff --binary --full-index <merge-base HEAD main_head>`（回退 `main_head`）——同时覆盖分支上已 commit 的改动与未 commit 改动；
      - 主仓用 `git apply --check` 预检通过后才 `git apply`（**不传 `--reject` / `--index` / `--3way`**，git 默认全有或全无原子写入工作区，不动暂存区、不动 `HEAD`、不 commit）；冲突补丁原子失败、主工作区零残留，对应 worktree 原样保留并在 `statusNote` 汇总里列明；
      - 已合入 patch 的 sha256 记入私有状态文件 `~/.nezha/worktree-sync/merged-<projectId>.json`（0600），重复触发幂等跳过不重复 apply；
      - `CollabRunner` 把合并摘要追加到 `statusNote` 展示在底部 `CollabStatusBanner`（明示「已自动合入工作区（未 commit），说『提交』我再提交」；并行分支提示统一为「并行 worktree 跑完会自动原子合入主工作区（不 commit），说『提交』才 git commit」，禁止旧「不会自动 merge」误导文案）。
    - **用户说「提交」才自动 commit + 合并收尾（`worktree_commit_and_merge` + `parseCommitIntent`）**：
      - `parseCommitIntent(text)` 仅匹配**整句短指令**（去标点空白后 ≤16 字且匹配 `^(帮我|帮忙|麻烦|请|现在|直接|可以)?(提交|commit)(一下|代码|改动|所有改动|并合并|合并|到本地)?(吧|啊|呀)?$` 等），明确排除含「不要/别/先不」或长句含「提交按钮报错」之类的正常需求，绝不劫持对话；
      - 命中后在 `useDispatcher.submit` 前拦截（不发给任何 Claude PTY），调后端 `worktree_commit_and_merge`：先合并尚未合入的 worktree 补丁到主工作区 → `git add -A` → 用 fast 档 `run_headless_assist`（25s、max_budget $0.2、`--output-format text`）根据 `git diff --cached --stat` 生成单行 ≤72 字 commit message（失败回落确定性中文 message）→ 写临时 message 文件用 `git commit -F <file>` 提交；
      - 提交成功后，**仅对**满足「工作树相对新 HEAD 无差异（`git diff --quiet <newHead>`）且无未跟踪非忽略文件（`git ls-files --others --exclude-standard` 为空）」的 worktree 执行 `git worktree remove --force` 与 `git branch -D`（确保零代码丢失），前端据此标记对应任务 `worktreeDiscarded`；用户说「提交并合并」同样走此闭环。
    - **总时长放开 + 实质进展看门狗（2026-12-25 晚用户拍板「时间也不要限制，但是需要有变化，不能卡死」）**：取消协同总时长预算限制——`maxDurationMinutes` 字段仅为兼容旧 `CollabRunRecord` JSON 与 TS DTO 保留（新默认 `DEFAULT_MAX_DURATION_MIN = 0`），前后端 `check_budget_window` / `checkBudgetWindowJs` **不再检查总时长**（任何时长都不会触发时间预算暂停）；`extend_limits_for_resume` 也不再累加时长。Token 总预算 `maxTotalTokens`（默认 1,500,000，clamp 20万..1000万，取自 `analytics::parse_session_metrics_cached(session_path).total_tokens` 真实会话 usage 汇总）与估算成本软上限 `maxEstimatedCostUsd`（默认 $5，clamp 0.5..50）保留，预算耗尽时进入 **`paused_budget`** 暂停问用户（不静默继续），提供「追加预算继续」。防卡死改由**实质进展看门狗 + 实时可见心跳**负责（`waitForTasksTurn` 每 1.5s 轮询）：
      - 新增只读 Tauri 命令 `collab_task_progress_signals(taskIds)`（后端按 taskId 查 `tasks.json` 定位 `claude_session_path`，不信任前端任意路径，最多 8 个任务），返回各任务会话 JSONL 的 `sessionBytes`（文件字节数）与 `sessionMtimeMs`（修改时间）；看门狗同时比对 `totalTokens`、任务 `status`/`updatedAt` 组合键（纯函数 `isProgressChanged`）。**不拿原始 PTY 字节或 spinner 转动当实质进展**（模型 API 挂死时 Claude TUI spinner 仍会高频重绘造成假活跃）。
      - 任一信号变化即刷新 `lastMeaningfulProgressAt = now`；**连续 15 分钟（`STALL_NO_PROGRESS_MS = 15 * 60_000`）完全无实质变化** → 返回 `{ kind: "stalled" }` 并 `pauseRun` 进入 `paused_budget`（**绝不杀 Executor 进程**，文案明确「非时间限制，连续 15 分钟未检测到新进展，进程仍在运行，可点继续观察或追加要求接管」）。
      - 卡片 `statusNote` 在 `executing` 期间每 1.5s 通过**仅内存更新**（`patchLive` 不触发 `saveRun` 落盘，零磁盘抖动）刷新为「本轮已运行 X 分 Y 秒 · 最近实质变化于 Z 秒前（总时长不限，持续观察）」，让用户直观看到任务在动、没有卡死。
      - 手动接管：`CollabRunner.pauseForUser(runId)` 在活跃阶段立即停掉自动编排循环并把 run 置为 `paused_budget`（不终止 Executor 模型输出），立即可在「追加要求」框输入补充；若此时模型仍 `running`/`pending` 在生成中，`submitUserFollowUp` 拒绝写入并提示等本轮停下或按 ESC 打断后再发（绝不重启活 PTY 丢字）。**暂停操作与预算口径如实展示**：暂停卡提供「追加预算继续」（token +100万 / 成本 +$5 / 修复轮 +1，时间不再追加）/「继续观察」/「保留现场结束」（收尾 `done` 保留所有成果与 findings）/「取消协同」（调 `cancel_task` 停止仍在跑的协同任务）；`active` 推进中同时提供「暂停编排接管」（`pauseForUser`，只停自动编排循环不杀模型进程，立即可用追加框）与「保留现场结束编排」（收尾 `done`）。`usedTotalTokens` 只汇总 Executor/Worker 真实会话 `usage.total_tokens`（`refreshTokens`），不含 Planner/Reviewer 的 headless 调用（后两者各自有单次 headless `--max-budget-usd $1.5` 与 **300s** 单次防挂死响应超时约束）；`paused_budget` 阶段同时承载**非预算暂停**（Planner/Reviewer 超时或报错、修复轮下发失败、重启恢复中断），前端统一用纯函数 `isBudgetPauseReason` 区分，非预算暂停显示「非预算暂停」标签、明确暂停原因，并把主按钮文案改为「重试 Planner 规划」/「重试 Reviewer 审查」/「重试下发修复」/「继续协同」，绝不误导用户以为 Token/预算耗尽。
  - **Executor 完成判定（适配 `docs/状态机.md` 与 spawn 即 idle）**：纯函数 `evaluateExecutorTurn` 要求先观察到 `running`/`pending`（或超过 45s 宽限且已有会话 JSONL 非空）后，再连续观察到非运行态（`idle`/`awaiting_review`/`done`）持续 ≥4s 才判本轮结束；`failed` 且从未跑起来则判失败停止并保留现场。每轮判定参数注入时钟可单测。
  - **父子任务分组可见与不改 `Task` DTO**：不改 `storage::Task` 字段（保护 `dto_fields_match_frontend_task`），`CollabRunRecord`（含 `parentTaskId`/`executorTaskId`/`workerTaskIds` 与阶段、预算、计划、各轮 review 摘要）落 `~/.nezha/collab/runs/<runId>.json`（0600 原子写），协同进度入口唯一为**内嵌在右侧统一会话面板 `.us-bottom-dock` 内、输入框正上方的流式布局 `CollabStatusBanner`**（由 `App.tsx` 按 `projectId` 经 `ProjectPage` 传 `collabDock` 插槽进 `UnifiedSessionPanel`；`position` 非 fixed、无悬浮层级遮挡，卡片限高内部滚动、Reviewer findings 默认折叠，`TaskPanel` 底部与全窗口均不再有任何悬浮遮挡输入框的协同卡；`CollabConfirmDialog` 未挂载），展示阶段、状态说明、预算与心跳用量、分组任务 chips、Planner 计划与 Reviewer findings，点任一子任务/主任务 chip 即跳转对应真实会话终端；App 启动 `hydrate` 从 `collab_list_runs` 恢复历史记录（重启后处于运行阶段的旧协同由 `recoverInterruptedRun` 标为 `paused_budget` 附原因，不盲目重复启动 PTY），展开态纯由内存 `collapsedRunIds`（按 runId 记录用户手动收起）控制：默认不折叠，故重启后活跃/暂停协同自动内嵌展开显示（修复旧版重启后横幅消失断点）；点 X 收起时不藏进悬浮胶囊，而是在 `us-bottom-dock` 原位置缩成一行**内嵌**紧凑条 `.cl-dock-collapsed-bar`（显示当前阶段，点击原地展开），同样绝不遮挡输入框。各项目只显示 `pickCollabRunForProject(runs, projectId)`（按 `projectId` 过滤后优先挑活跃/`paused_budget`/`failed` 最新一条，其次最新一条）对应的协同卡。
     - **一轮结束/暂停/失败后的用户继续交互（2026-12-25 拍板实装）**：在非自动推进阶段（非 `isCollabActiveStage`，即 `paused_budget`/`failed`/`done`/`cancelled`），若存在单 Executor 目标（`run.executorTaskId` 或唯一 `workerTaskIds[0]`），`CollabStatusBanner` 显示「追加要求」输入框（Enter 发送、Shift+Enter 换行，带中文输入法 `isComposing`/`keyCode=229` 保护），调 `CollabRunner.submitUserFollowUp(runId, instruction)`：
       - 将补充指令包装为 `buildUserFollowUpPrompt`（优先响应本次新指示 + 原始目标背景 + 保留无冲突成果 + 不 commit/push 要求）交给执行器；活会话且状态为 `idle`/`awaiting_review`（且 `get_active_task_ids` 确认子进程在本进程存活）时用 `send_input` bracketed paste + 200ms 后 CAS 复核（若已转 `input_required` 则不代按回车）再发 `\r`，不重启 PTY 不丢上下文；进程已退出则走 `resumeTaskWithPrompt`（`--resume <sessionId>` + `initialPrompt` 唤醒）；目标处于 `input_required` 时拒绝下发并提示先去窗口处理权限；并行多 worker（`parallelWorkers` 且 `workerTaskIds.length > 1`）不在横幅提供单点写入，提示点对应子任务芯片进各自会话窗口续聊，避免一条指令同时改多个 worktree。
       - 下发成功后重置新一轮时间窗（`budgetWindowStartedAt = now`、`stageStartedAt/executorStartedAt = now`），若 token/成本窗口已满按 `extendLimitsForResumeJs` 追加预算；若执行器仍 `running`/`pending` 在生成中则拒绝下发并提示等本轮停下或 ESC 打断后再发（不重启活 PTY）；阶段切回 `executing` 由 `waitForTasksTurn` 观察新轮完成（复用 45s 启动宽限 + 4s 非运行静置），完成后照常进入 Reviewer 独立审查并回到 `done`（可随时用「保留现场结束编排」中断自动审查循环改为手动聊）。任务级挂载的能力在 Executor/Worker 真实任务启动时照常生效（复用 `App.tsx` 同一 `invokeRunTask`/`invokeResumeTask` 链路）。
  - **命令与打点（注册 `lib.rs`）**：`collab_get_config()`、`collab_run_planner(runId, objective, projectRoot, maxSubtasks)`、`collab_run_reviewer(runId, executorModelId, input)`、`collab_get_session_usage(sessionPath, projectPath)`、`collab_save_run(run)`、`collab_list_runs(limit?)`、`collab_check_budget(limits, windowStartedAt, usedTotalTokens, forResume?)`。模型选择发 `model.routed`（`reason:"job"`、`role:"planner"|"reviewer"`、`modelId`、`modelTier`）；不新增未登记的 telemetry kind。
- **飞书单聊/群聊的默认绑定策略**（Step 14 前定）：建议单聊按「聊天 `chat_id` → 默认任务绑定」、群聊按「话题 `thread_id`（若有）绑定，无话题时按发送者 `open_id` 隔离上下文」；无绑定时走 Dispatcher。

---

## 13. 建议的第一刀（已随 S0/S1/S2 对齐）

先把「模型可控 + 找对会话 + 安全自动执行 + 自动跳转」跑通（对应 **Step 2 → Step 3 → Step 4 → Step 5**）：

```text
Step 2  日志与事实底座（telemetry + extract_task_facts）
Step 3  手动/默认选模型（--model 与模型面板，先能按任务选 Kimi/Ollama）
Step 4  后端 dispatcher_decide（显式 @/# 短路 + sticky + SessionCard 召回 + LLM 门控 → RouteDecision）
Step 5  前端 useDispatcher 执行（活跃 bracketed paste / 休眠 initialPrompt 唤醒 / 自动新建，FIFO + 状态护栏）
  → telemetry routing.* + recent.json → 左侧可见 → 自动跳转 navigateToTask（可返回撤销）
```

难度自动选模型在 **Step 9**，记忆规则闭环在 **Step 6–8**（也可按用户单步 Review 意见微调顺序），Planner/Reviewer 多模型协同在 **Step 13**。先把「找对会话、自动新建/唤醒、并发与状态安全、自动跳转」跑稳，再叠加多代理协同，否则模型再聪明也会把请求送错地方。
