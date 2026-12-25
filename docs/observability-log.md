# Nezha 日志、可观测与需求挖掘方案（Telemetry & Insights）

> 状态：已按 S0 预检与 Review 修订（2026-12-24）；**所有结构化事件日志的唯一权威文档**  
> 日期：2026-12-24  
> 相关：`docs/capability-loop-requirements.md` §4.10（FR-L）、`docs/autonomy-architecture.md` §11、`docs/model-routing.md`、`docs/dispatcher-prd.md`、`docs/execution-plan.md`  
> 目标：系统把「发生过什么」完整、结构化、可脱敏地记下来；后续能按项目 / 任务 / 模型 / 规则 / 能力维度聚合，挖掘需求、定位问题、驱动迭代。**全部本地存储，默认不上传。**

---

## 1. 设计原则

1. **结构化事件是主数据**，自由文本日志只用于排错；事件用固定 `kind` + 字段 schema，便于聚合与回溯。
2. **只记事实与结果**：哪个项目、任务、模型档位、规则、能力，结果如何（成功/失败/被纠正/被放弃）、耗时多少。不记密钥、不记文件正文、不记环境变量。
3. **写入不阻塞主流程**：`mpsc` 后台写线程追加 JSONL；失败丢弃并计数（`telemetry.dropped`），绝不影响任务启动/执行/退出。
4. **按天轮转 + 保留期 + 可清空**；派生聚合（rollup）可从原始事件重建（幂等）。
5. **挖掘要的是信号**：用户 prompt 摘要、纠正、重试、放弃、能力缺口、规则无效、审计拒绝、模型 A/B、路由误判。
6. **可查看 / 可导出 / 可关闭**：默认开启（`telemetry_enabled = true`）；关闭后不写任何事件；内容字段可单独关闭（只留元数据）。

> 唯一存储约定（2026-12-24 定稿）：原方案中的 `~/.nezha/autonomy/events.jsonl`、`~/.nezha/capability/events.jsonl` 与 Dispatcher 的完整流水 `dispatch.jsonl` **全部废弃**，统一写本文的 `~/.nezha/telemetry/events/<domain>/<YYYY-MM-DD>.jsonl`。仅保留两类小体积派生快照供 UI 秒开：① 日聚合 `rollups/daily/<date>.json`；② Dispatcher 最近派发的环形快照 `~/.nezha/dispatch/recent.json`（最多 200 条，供总台「最近派发/纠错」展示，不是独立审计日志，审计以 `routing.*` 事件流为准）。

---

## 2. 存储与轮转

```text
~/.nezha/telemetry/
├── events/
│   ├── task/2026-12-24.jsonl        # 任务生命周期
│   ├── routing/2026-12-24.jsonl     # Dispatcher 路由决策/执行结果/跳转/纠错（完整审计轨迹唯一来源）
│   ├── model/2026-12-24.jsonl       # 模型选择/降级/探测
│   ├── autonomy/2026-12-24.jsonl    # 记录/规则/文档/作业/注入
│   ├── capability/2026-12-24.jsonl  # 能力发现/审计/安装/健康
│   ├── feedback/2026-12-24.jsonl    # 用户反馈与自动负向信号
│   └── system/2026-12-24.jsonl      # 内部错误/丢弃计数
├── rollups/daily/<YYYY-MM-DD>.json  # 日聚合（由 raw 事件重建，永久保留）
├── insights/
│   ├── proposals/<date>-<id>.md     # 需求/改进候选（人工确认后转行动）
│   └── reports/<ts>.md              # 复盘报告
└── exports/                         # 用户主动导出的文件

~/.nezha/dispatch/
└── recent.json                      # 派生环形快照（最近 ≤200 条派发摘要，原子写；仅供总台 UI 秒开，不作审计主数据）
```

- 轮转：按天 + 单文件软上限 20MB（超限换 `-2.jsonl` 后缀）；写入时若跨天自动切新文件。
- 保留：`telemetry_retention_days` 默认 180（可设 30 / 90 / 180 / 365 / 永久）；超期删 `events/` 原始文件，`rollups/` 很小永久保留。
- 权限：目录 `0700`、文件 `0600`（Unix）。
- 单事件大小上限 8KB，超长字符串字段截断并标 `truncated: true`。

---

## 3. 统一事件信封

```json
{
  "v": 1,
  "ts": 1766580000123,
  "id": "ev_1766580000123_00042",
  "kind": "task.finished",
  "domain": "task",
  "projectId": "p_xxx",
  "taskId": "t_xxx",
  "sessionId": "sess_xxx",
  "actor": "host",
  "data": { "status": "done", "durationMs": 184000, "turns": 7, "modelIds": ["ccs-claude-kimi--k3.1-pro-highspeed"] },
  "refs": { "worklogId": "t_xxx" }
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `v` | 是 | 信封版本（当前 1）；字段破坏性变更时递增 |
| `ts` | 是 | 毫秒时间戳 |
| `id` | 是 | 进程内单调唯一（ts + 序号） |
| `kind` | 是 | `<domain>.<event>`，必须在 catalog 中登记（§4） |
| `domain` | 是 | `task / routing / model / autonomy / capability / feedback / system`，决定存储子目录 |
| `projectId` / `taskId` / `sessionId` | 视事件 | 有就带，便于按项目/任务回溯 |
| `actor` | 是 | `user / agent / host / job / dispatcher` |
| `data` | 是 | 该 kind 的字段（catalog 定义），不放大段正文 |
| `refs` | 否 | 关联 id：`worklogId / ruleId / capabilityKey / parentEventId / commit / jobId` |

约定：
- 字段名一旦发布不改名（只增字段）；删除字段或改语义必须升 `v` 并在本文登记。
- 不写密钥、token、完整文件内容、附件内容、环境变量值；路径中的 home 目录替换为 `~`。
- 未知 `kind` 的消费方忽略而不是报错（向后兼容）。

---

## 4. 事件目录（kind catalog）

> 实施时同步落到 `src-tauri/src/telemetry/catalog.rs` 的常量表；新增 kind 先改本文表格再写代码。
>
> **`domain` 映射规则（重要）**：`domain` 由 catalog 显式指定，**不能只靠 `kind` 的前缀推导**——因为 `worklog.*` / `rule.*` / `doc.*` / `drift.*` / `job.failed` 的 `domain` 是 `autonomy`，而 `hook.error` / `telemetry.dropped` / `job.retry` 的 `domain` 是 `system`（其它 `task.*`/`routing.*`/`model.*`/`capability.*`/`feedback.*` 前缀与 domain 同名）。

### 4.1 `task` 任务生命周期（来源：`pty.rs` / `event_watcher.rs` / `storage.rs`）

| kind | 触发 | data 关键字段 |
|---|---|---|
| `task.created` | 新建任务（含 Dispatcher / 飞书创建） | 必填：`source`（`"manual"\|"dispatcher"\|"feishu"`）, `agent`, `permissionMode`；可选：`promptExcerpt`（≤1000，脱敏，内容开关关时不写）、`hasAttachments`、`hasWorktree`、`modelTier?`、`modelId?` |
| `task.resumed` | 恢复任务 | 必填：`source:"resume"`；可选：`fromSessionId`、`agent`、`permissionMode` |
| `task.forked` | fork 任务 | 必填：`source:"fork"`；可选：`sourceSessionId` |
| `task.status_changed` | 状态变更（去重后，`from != to` 才发） | 必填：`to`（目标状态字符串）, `source`（`"hook"\|"pty"\|"exit"`）；可选：`from`（状态表里有旧值时如实填，没有不伪造） |
| `task.prompt_submitted` | 用户在会话里再发 prompt（Hook `UserPromptSubmit`） | 必填：`chars`（字符数，来自 hook `prompt_chars`；不记正文） |
| `task.finished` | 终态 `done` / `failed`（cancelled 走 `task.cancelled`） | 必填：`status`（`"done"\|"failed"`）；可选：`durationMs`、`turns`、`toolStats`、`errorCount`、`tokens`、`modelIds`（原始含 `[1m]`）、`baseModelIds`（剥 `[1m]`）、`filesChangedCount`、`errorSignature?`、`failureReason`（内容开关关时不写 `failureReason`；取不到的维度不伪造，后续阶段补齐） |
| `task.cancelled` | 用户取消 | 必填：`stage`（`"running"\|"pending"\|"orphaned"`） |

> 不逐次记工具调用（量大且隐私敏感）：工具统计进 `task.finished.toolStats`，细节留在会话 JSONL 与 worklog。token 来源复用 `analytics.rs`。

### 4.2 `routing` 路由决策（来源：Dispatcher，Step 4–5 接入；唯一完整派发审计流，替代旧 `dispatch.jsonl`）

> 枚举一致性约定：`chosenAction` / `action` 一律用 `RouteDecision.action` 的真实枚举值：`"continue_active" | "resume_inactive" | "fork" | "create_new" | "clarify"`（旧草案里的 `"route"/"wake"/"create"` 字符串废弃不用）。`modelTier` 取 `"fast" | "standard" | "deep"`。

| kind | 触发 | data 关键字段 |
|---|---|---|
| `routing.decision` | 后端 `dispatcher_decide` 完成一次路由决策（含 clarify / 超时拒绝） | `requestId, channel:"desktop"\|"feishu", candidateCount, chosenAction:"continue_active"\|"resume_inactive"\|"fork"\|"create_new"\|"clarify", targetTaskId?, targetProjectId?, confidence, difficulty?, risk?, modelTier?, modelId?, routerModel?, latencyMs, explicitRule:"mention"\|"slash"\|"sticky"\|null, outcome:"auto"\|"confirm", blockReason?`（`blockReason` 如 `"router_timeout"\|"low_confidence"\|"untrusted_dir"\|"process_alive"`） |
| `routing.executed` | 前端 `useDispatcher` 执行完一个动作或入队/挂起 | `requestId, action, targetTaskId, targetProjectId, result:"sent"\|"resumed_with_prompt"\|"created"\|"queued"\|"blocked_input_required"\|"need_trust"\|"need_reconnect"\|"failed", queuePosition?, error?（脱敏截断）, durationMs` |
| `routing.sticky_followup` | 5 分钟跟进命中（后端在 `routing.decision` 里已带 `explicitRule:"sticky"`，本 kind 可不重复发或仅做便捷过滤） | `requestId, fromRequestId, action` |
| `routing.feedback` | 用户对路由结果改派 / 新建 / 纠正 / 撤销跳转 | `requestId, correction:"reassign"\|"new_session"\|"edit_prompt"\|"revert_jump"` |
| `routing.navigated` | 自动跳转结果（前端） | `requestId, action, targetProjectId?, targetTaskId?, elapsedMs, blockedReason?:"user_navigated"\|"window_hidden"\|"clarify"\|"auto_jump_disabled"` |

> 与 `~/.nezha/dispatch/recent.json` 的分工：`recent.json` 是上述事件的**有损派生视图**（最多 200 条 `{requestId, ts, promptExcerpt, action, targetTaskId?, targetProjectId?, status, reason, blockReason?, autoExecute?, channel?}`，原子整体覆盖写，供总台「最近派发/纠错」秒读）；删除或损坏可由 `routing.*` 事件重放重建，丢了不影响审计完整性。**`status` 状态机（2026-12-25 收敛旧待确认项）**：`decided`（刚决策未执行，前端对 `autoExecute=false` 显示「待确认」，其余「已决策」）→ 执行回报后转 `executed_ok`（sent/created/resumed_with_prompt）/ `queued` / `needs_attention` / `executed_failed`；用户反馈「不是这个」转 `rejected`。为避免旧待确认项永久滞留误导总台：**同一规范 channel（缺失 channel 的旧记录归为 `desktop`）写入新决策时，其它仍是 `decided` 的旧记录落盘改为 `superseded`（前端显示「已被新消息取代」，muted）**；`recent_snapshot` 读取时把仍为 `decided` 且距 `ts` 超 30 分钟（`RECENT_DECIDED_TTL_MS`）的条目在视图中转为 `expired`（「已过期未执行」，muted，不在纯读取时强写磁盘）。`sticky` 短跟进只认 `executed_ok`，不受这些状态影响。

### 4.3 `model` 模型选择（来源：`model_provider.rs` / `pty.rs` / `agent_assist.rs`）

| kind | 触发 | data 关键字段 |
|---|---|---|
| `model.routed` | 给任务/作业选定模型 | `tier?:"fast"\|"standard"\|"deep"（Task.modelTier 同枚举）, role?:"router"\|"planner"\|"reviewer"\|"subagent"\|"assist", modelId（基础 id，不含 [1m]）, cliModelArg?（实际传 CLI/env 的串）, difficulty?, reason:"explicit"\|"difficulty"\|"default"\|"fallback"\|"job"\|"assist", jobKind?` |
| `model.actual_used` | 会话结束/收尾时从 JSONL 聚实际模型（含用户 `/model` 临时切） | `modelIds[]（message.model 原始值，可能含 [1m]）, baseModelIds[]（剥 [1m] 归一）, switchedInSession:boolean` |
| `model.fallback` | 跨档降级 / 重试 | `fromModel, toModel, reason:"timeout"\|"rate_limit"\|"server_error"\|"proxy_down"` |
| `model.proxy_unhealthy` | 本地代理探测失败 | `host, mode:"proxy"` |
| `model.probe` | 「检测可用模型」 | `modelId, ok, latencyMs` |

### 4.4 `autonomy` 记录 / 规则 / 文档 / 作业（来源：`autonomy/*`）

| kind | 触发 | data 关键字段 |
|---|---|---|
| `worklog.generated` | worklog 写入或更新 | `worklogId, trigger:"exit"\|"session_end"\|"idle"\|"manual", modelId?, durationMs, truncated, ruleCandidateCount, errorSignatureCount, filesChangedCount, isMinimal` |
| `rule.proposed` | 生成规则候选 | `ruleId, ruleKind, scope, risk, origin, confidence` |
| `rule.activated` | 规则生效 | `ruleId, mode:"auto"\|"confirm"` |
| `rule.updated` / `rule.deprecated` / `rule.rolled_back` | 变更/废弃/回滚 | `ruleId, version, reason?` |
| `rule.injected` | 注入上下文 | `taskId, ruleIds[], chars` |
| `rule.hit` / `rule.violated` | 命中 / 命中后仍被用户纠正 | `ruleId, taskId, evidence?` |
| `rule.rejected` | 用户否决 / 冲突挂起 | `ruleId, reason:"user"\|"conflict"\|"suppressed"` |
| `doc.updated` | 自动更新活文档 | `files[], addedLines, removedLines, modelId?, trigger` |
| `doc.suggestion` | 定向编辑未通过校验（仅建议） | `file, reason` |
| `drift.found` | 文档体检发现问题 | `file, issue:"missing_path"\|"stale_command"\|"contradiction"` |
| `job.failed` | 后台作业失败/放弃 | `jobKind, jobId, attempts, error` |

### 4.5 `capability` 能力闭环（来源：`capability/*`）

| kind | 触发 | data 关键字段 |
|---|---|---|
| `capability.gap` | 缺口识别 | `capabilities[], criticality` |
| `capability.searched` | 外部发现 | `query, sources[], resultCount, durationMs` |
| `capability.candidate_selected` | 选中候选 | `capabilityKey, source, trustTier, license?` |
| `capability.audited` | 审计完成 | `capabilityKey, contentHash, verdict, findingsByCategory:{}, criticalCount, highCount, gates:{g0,g1,g2}, durationMs, reviewerModel?` |
| `capability.install_requested` | 请求安装（L2 确认弹窗） | `capabilityKey, scope, level` |
| `capability.installed` / `capability.install_failed` / `capability.uninstalled` | 安装结果 | `capabilityKey, version, healthOk, toolsCount?` |
| `capability.health_checked` | 健康检查完成（不单独设 `audit_rejected` kind：审计拒绝由 `capability.audited` 的 `verdict="reject"` 表达） | `capabilityKey, ok:boolean, toolsCount?, reason?` |
| `capability.upgraded` / `capability.rolled_back` | 升级/回滚 | `capabilityKey, fromVersion, toVersion, mode:"silent"\|"confirmed"\|"manual"` |
| `capability.degraded` | 连续失败降级 | `capabilityKey, reason` |
| `capability.sandbox_denied` | 沙箱/策略拒绝 | `capabilityKey, action, path?` |
| `capability.generated` | 自动生成 Skill/MCP | `capabilityKey, kind, testsPassed, auditVerdict` |

### 4.6 `feedback` 反馈信号（来源：前端 / worklog 分析 / 用户操作）

| kind | 触发 | data 关键字段 |
|---|---|---|
| `feedback.ui` | 用户点「有用 / 没用」或填备注 | `target:"worklog"\|"rule"\|"doc"\|"install"\|"dispatch"\|"insight", targetId, rating:"up"\|"down", note?` |
| `feedback.correction` | worklog 识别到用户纠正 | `taskId, category:"preference"\|"wrong_result"\|"style"\|"other", textExcerpt?` |
| `feedback.reask` | 短期内出现相似任务（重复/改写提问） | `priorTaskId, similarity` |
| `feedback.auto_negative` | 自动改动的负向结果 | `kind:"doc_reverted"\|"rule_deleted"\|"rule_disabled"\|"install_rejected"\|"capability_uninstalled"\|"navigation_reverted", refId` |

### 4.7 `system` 内部健康（来源：各模块）

| kind | 触发 | data 关键字段 |
|---|---|---|
| `hook.error` | hook 脚本/事件解析异常 | `event?, message(脱敏截断)` |
| `telemetry.dropped` | 写入失败/队列满丢弃计数（定期汇总） | `count, reason` |
| `job.retry` | 作业重试 | `jobKind, jobId, attempt` |

---

## 5. 日聚合（rollups）

每天（应用启动时补算昨天 + 跨天时算今天增量；幂等、可全量重建）生成 `rollups/daily/<date>.json`，纯确定性计算，不调模型：

```json
{
  "date": "2026-12-24",
  "totals": {
    "tasks": {"created": 12, "done": 9, "failed": 2, "cancelled": 1, "avgDurationMs": 184000, "avgTurns": 6.2},
    "quality": {"corrections": 3, "reasks": 1, "thumbsUp": 4, "thumbsDown": 1, "docReverted": 0},
    "tokens": {"input": 0, "output": 0, "byModel": {"deepseek-v4.1-flash:1214[1m]": {"tasks": 8, "input": 0, "output": 0}}},
    "topErrors": [{"signature": "es_1a2b3c4d5e6f7a8b", "count": 2, "ruleId": "r_ab12cd34"}],
    "rules": {"proposed": 3, "activated": 2, "injected": 5, "violated": 1, "deprecated": 0},
    "capabilities": {"gaps": 2, "searched": 4, "audited": 2, "rejected": 1, "installed": 1},
    "routing": {"requests": 3, "corrected": 1, "confirm": 1}
  },
  "projects": {
    "p_xxx": {"tasks": {"created": 5, "done": 4}, "quality": {"corrections": 1}, "models": {}, "rules": {}, "capabilities": {}}
  }
}
```

- 字段可增不可改名；所有数字可追溯回原始事件（按 `date` + 过滤条件重算）。
- 供 `InsightsTab` 直接读取，避免每次界面刷新都扫全量 JSONL。

---

## 6. 需求挖掘（Insights）怎么用这些日志

### 6.1 指标 → 行动对照表（后续挖掘需求的主要入口）

| 观察到的信号 | 用到的日志 | 可能的迭代动作 |
|---|---|---|
| 某类错误/失败反复出现（`topErrors` 高） | `task.finished.errorSignature`、`worklog.generated`、`rule.violated` | 补防复发规则 / 修 Skill / 加默认提示 |
| 用户反复纠正同一类问题（`feedback.correction` 多） | `feedback.correction`、`rule.*` | 沉淀偏好规则 / 调整默认行为 |
| 短期重复提问（`feedback.reask` 高） | `task.created.promptExcerpt` + `feedback.reask` | 该需求做成 Skill / 规则 / 命令入口 |
| 能力缺口频繁且搜索无结果或审计全 reject | `capability.gap`、`capability.searched`、`capability.audited` | 排优先级自建/生成能力，或调整来源 |
| 规则注入后仍被纠正（violated 比例高） | `rule.injected` / `rule.violated` | 改写或废弃规则，改进注入排序 |
| 同类型任务不同模型表现差异 | `model.routed`、`model.actual_used`、`task.finished`、`tokens` | 调 `ModelPolicy` 档位/阈值（A/B 依据） |
| 用户改派/重建/编辑 prompt（路由被纠正） | `routing.decision`、`routing.feedback` | 调 Dispatcher 置信门槛/候选召回 |
| 自动文档更新被回退、规则被删/停用 | `feedback.auto_negative`、`doc.updated`、`rule.updated` | 收紧自动生效边界，改进文档定向编辑 |
| 审计拒绝原因分布 | `capability.audited.findingsByCategory` | 调整来源策略 / 审计规则阈值 |
| 任务取消/超时/长耗时 | `task.finished`、`task.cancelled` | 拆分任务、调模型档位或超时策略 |
| 文档 Drift 频发 | `drift.found` | 哪些文档需要重构/合并 |

### 6.2 两条消费路径

1. **本地确定性视图（无模型）**：`InsightsTab` 读 `rollups/daily/*.json` 与 `events/` 过滤查询，展示趋势、Top 错误、规则有效性、模型对比、能力漏斗、拒绝原因；支持按项目 / 时间范围切换。
2. **复盘作业（可选，headless fast 模型）**：`telemetry_run_review(projectId?, from, to)` 只把**聚合摘要 + 少量事件引用**（不塞原始会话全文）交给模型，产出 `insights/proposals/<date>-<id>.md`：
   ```markdown
   # 需求候选：构建失败缺少一键重试提示
   - 证据：近 14 天 errorSignature es_xxxx 出现 5 次；规则 r_xxxx 注入 4 次仍 violated 2 次
   - 假设：规则只写了「用临时 outDir」但没给命令模板
   - 建议动作：rule_update | capability_gap | doc_update | product_backlog
   - 优先级：P1 / 工作量：小
   ```
   用户在面板里「采纳 / 忽略 / 稍后」；采纳 → 转为规则提案、能力缺口条目、文档任务或需求 backlog（写 `insights/proposals` 状态），**不自动改代码、不自动提 PR**。
   - 周期：手动按钮 + 每周一次自动（可关）；频率与是否开启受设置控制。

### 6.3 导出

`telemetry_export(range, domains?, projectId?, format: "jsonl"|"md")` → 写 `~/.nezha/telemetry/exports/`；仅在用户显式操作时生成，默认不外传。

---

## 7. 隐私与安全

- **全部本地**：不发送任何遥测到远端；只有用户主动触发的 `telemetry_run_review` 会把**聚合摘要**发给已配置的模型（与 worklog 同一信任边界）。
- **两层开关**：`telemetry_enabled`（默认 true）关则完全不写；`telemetry_content_enabled`（默认 true）关则只写元数据（不写 `promptExcerpt`、错误原文、备注文本）。
- **脱敏在落盘前**：复用 worklog 的脱敏器（`sk-…`、`ghp_`、`AKIA…`、`xox…`、私钥块、`Authorization:`、`?token=`、长 hex/base64 → `[REDACTED]`）；路径 `$HOME` → `~`。
- **禁止写入**：环境变量、凭据、文件正文、图片/附件内容、剪贴板；`data` 里只放 id、计数、枚举、短摘要。
- **用户可控**：面板可查看聚合、按范围清空（`telemetry_clear`）、导出、关闭；清空同时清 rollups 与 insights。

---

## 8. 实现落点

| 位置 | 内容 |
|---|---|
| `src-tauri/src/telemetry/mod.rs` | `emit(EventDraft)` 对外入口、`Telemetry` 全局句柄（挂在 `lib.rs` setup 初始化；`RunEvent::Exit` 调 `flush` 并补写 `telemetry.dropped` 汇总）；未 init 时 `emit` 安全 no-op（便于单测不依赖 Tauri app） |
| `telemetry/catalog.rs` | 所有 `kind` 常量 + 每 kind 的必填字段/枚举校验（纯函数 `validate(kind, &data) -> Result<(), String>`）；单测保证与本文一致 |
| `telemetry/writer.rs` | `std::sync::mpsc::sync_channel` 有界队列（如 4096，满则 `try_send` 失败累计 dropped，业务线程永不阻塞）+ 后台写线程、日切/大小轮转、保留期清理、目录 0700/文件 0600；底层「给定 rootDir 的 writer 结构体」与全局句柄分离，方便用临时目录单测 |
| `telemetry/redact.rs`（或 `autonomy/store.rs` 统一实现后此处 re-export） | 脱敏与截断纯函数（telemetry 与 worklog 共用同一份代码，不维护两套正则） |
| `telemetry/rollup.rs` | 日聚合计算与补算（纯函数 `compute_rollup(date, events) -> DailyRollup` + 薄 IO；补算昨天在启动后台线程做，幂等） |
| `telemetry/insights.rs` | **Step 12 已建**：流式读原始事件做纯确定性聚合（不走模型、不落原始 prompt，保证面板数字与 hand-count 一致；`days` clamp 1..30，支持 `projectId` 过滤）、复盘 prompt 拼装（只喂聚合摘要 JSON，不喂原始事件全文）、proposal Markdown + JSON sidecar 读写、导出与每周复盘节流 |
| Tauri 命令（分步注册） | Step 2 落地：`telemetry_record_ui`、`telemetry_query`、`telemetry_rollup_daily`、`telemetry_clear`；Step 12 落地：`telemetry_get_insights(projectId?, days?)`、`telemetry_run_review(projectId?, days?)`、`telemetry_list_proposals(status?, limit?)`、`telemetry_set_proposal_status(proposalId, status)`、`telemetry_export(rangeDays?, domains?, projectId?, format?)`（均已在 `lib.rs` 注册）。其中：`telemetry_set_proposal_status` 仅接受 `pending\|adopted\|ignored\|later`，采纳写 `insights/action-backlog.json`（不自动改代码/提 PR；`actionType="rule_update"` 额外入库一条 `risk="medium"` 的 `proposed` 规则候选，仍需规则页确认），并发 `feedback.ui {target:"insight", targetId, rating}`；`telemetry_export` 支持 `format="jsonl"`（事件流逐行写）或 `"md"`（聚合摘要 Markdown），落 `~/.nezha/telemetry/exports/`（0600）返回 `{ path, count, bytes, format }`；`telemetry_clear` scope 为 `"all"` 时同步清理 `insights/` 目录（与 §7「清空同时清 rollups 与 insights」一致）。另 Dispatcher 的前端执行回报 `routing.executed`/`routing.navigated` 走 Dispatcher 模块的专用命令（`dispatcher_record_execution`）由后端写事件，**不**开放给 `telemetry_record_ui` 任意伪造 |
| `telemetry_record_ui` 白名单 | 仅允许前端上报 `feedback.ui`（以及必要的轻量 UI 反馈枚举）；其他所有 kind 只能由 Rust 后端代码内部 `emit` 产生，防任意写污染日志 |
| `rule.injected` 事件来源 | hook 在被真正注入时往 `eventDir/inject-log.jsonl` 追加一行（已持有 `wx` 锁单赢家）；`event_watcher` 在现有扫描循环里对每目录分别维护 `events.jsonl` 与 `inject-log.jsonl` 两个 offset（某文件不存在只跳过该文件，不因缺 `events.jsonl` 跳过整目录；目录递归 `notify` 已覆盖新文件），读出后转成 telemetry `rule.injected` 并更新规则 hits |
| 打点位置 | `pty.rs`（created / resumed / forked / finished / status_changed / cancelled，只读旁路打点不碰控制流）、`event_watcher.rs`（prompt_submitted / status / rule.injected / worklog 入队）、`agent_assist.rs`（模型、耗时、失败）、`autonomy/*`（§4.4）、`capability/*`（§4.5）、Dispatcher（§4.2）、前端（`feedback.ui`） |
| 前端 | `AutonomyPanel` 在 Step 12 新增第 5 个 Tab「洞察」`InsightsTab.tsx`（读 `telemetry_get_insights` 确定性聚合 + 7 天窗口手算对齐；SVG 柱状趋势不用 inline `style`；「生成复盘候选」调 `telemetry_run_review`；提案列表显示「采纳 / 忽略 / 稍后」，导出 JSONL / Markdown 按钮显示落盘路径；`WorklogTab` 底部新增活文档白名单与还原、漂移体检区，复用 `au-*` 样式模块，无 inline style） |
| 设置 | `telemetry_enabled`（默认 true）、`telemetry_content_enabled`（默认 true）、`telemetry_retention_days`（默认 180）；`telemetry_weekly_review`（默认 true）在 Step 12 引入 |

测试（每步 Review 单列具体用例表，统一遵守）：
- catalog：未登记 kind 拒绝写入；必填字段缺失/枚举非法拒绝并返回 Err（不 panic），按策略记一条 `telemetry.dropped`/错误计数。
- 脱敏：构造含 `sk-`/私钥/AK/`Authorization: Bearer`/URL query token/长 base64 与 `$HOME` 路径的字段，断言落盘字符串不含原文子串；单事件 >8KB 截断后仍 ≤8KB 且 `truncated=true`。
- 轮转/保留：跨天切换文件名、模拟超 20MB 切 `-2.jsonl`、超保留天数文件被清理而期内保留（纯路径/日期判断函数用注入的「当前时间」参数测，不 sleep 等真实时间）。
- rollup：同一批事件重算两次结果完全相等（幂等）；各 domain 计数与原始事件一致；空日生成零值骨架不报错。
- 队列行为：注入有界队列容量=1 且不消费，连续 `emit` 不阻塞、丢弃计数正确（用纯 `try_send` 逻辑抽函数测，不需要 sleep）。
- 所有文件 IO 测试在 `std::env::temp_dir()` + `Uuid::new_v4()` 独立子目录进行并用 Drop guard 清理；异步测试只用默认 `#[tokio::test]`（Cargo 未开 `rt-multi-thread`）。

---

## 9. 与需求 v2 验收的对应

- 任意一次任务结束后，可在日志里查到：任务来源、模型档位与模型、耗时、结果、token、错误指纹、是否被纠正。
- 任意一次规则生效/注入/违规、文档更新、能力审计/安装/回滚，都有对应事件可按 `ruleId` / `capabilityKey` / `taskId` 串起来。
- `rollups/daily` 可回答：过去 7/30 天各项目完成率、返工信号、Top 错误、模型 A/B、能力漏斗。
- 关闭 `telemetry_enabled` 后 0 写入；`telemetry_content_enabled=false` 时无 prompt/错误原文落盘；点「清空」后 raw + rollups 归零。
- 复盘作业产出的 proposal 不自动改任何代码或规则，必须用户采纳。
