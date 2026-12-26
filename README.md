<p align="center">
  <img src="docs/images/logo.png" alt="FlowRouter Logo" width="128" />
</p>

<h1 align="center">飞流（FlowRouter）：一个入口进来，按事分流到会话，按难度分流到模型</h1>

<p align="center">
  面向 Claude Code 的 AI 编程工作台 · 统一入口 · 两档模型智能分流 · 自我记忆与能力闭环
</p>

## 关于这个项目

「飞流」（英文 `FlowRouter`，取“飞流汇聚、百川分流”之意）是基于 [hanshuaikang/nezha](https://github.com/hanshuaikang/nezha)（哪吒）扩展的开源 fork，继续以 **GPL-3.0** 分发。它在原生 Claude Code 终端之上提供多项目任务管理，并围绕一个理念扩展：**把需求从统一入口放进来，由系统决定交给哪个会话、用哪档模型、挂载哪些能力与规则，并把每次踩坑沉淀成下次可复用的记忆。**

- 品牌名仅改变对外显示名；数据目录仍是 `~/.nezha`，bundle identifier 仍是 `com.hanshutx.nezha`，原有项目、任务、规则与日志完整兼容。
- 专注 macOS 桌面端（在 Apple Silicon 上开发与验证）；运行前需安装好 Claude Code（≥2.1.110）。

[**使用与配置指南（新手必看）**](./docs/使用与配置指南.md) · [**English README**](./README_EN.md) · [工程规范 `AGENTS.md`](./AGENTS.md) · [状态机定义](./docs/状态机.md) · [许可证](./LICENSE)

## 核心能力

### 1. 统一入口（`⌘K`）：说一句话，找到对的会话
- **右侧「统一会话」面板**：右侧竖排工具栏第一个聊天图标（文件浏览器上面、大脑上方）即「统一会话」，输入框固定在面板底部（按 `⌘K` 随时展开并聚焦输入框，**Enter 直接发送、Shift+Enter 换行**，不受全局快捷键设置影响）；输入需求自动匹配：转入活跃会话、唤醒休眠会话（含空闲自动休眠的会话）、新建会话或 Fork 分叉。
- **统一会话记录（引用你的原话 + 回复）**：时间线只沉淀**从统一入口（右侧统一输入框 / 统一远程入口）产生的对话**——每一轮的「你当时说的原话（引用）+ 会话回复」，**直接在终端里手动聊的轮次不会混进来**；点某条记录主区域立即打开对应会话窗口。同一目标会话连发多件事：严格按顺序 FIFO 排队（显示排队位置、可取消），上一件回复完自动发下一件；卡权限确认时队列挂起不乱按；目标空闲已退出时自动唤醒接着发。
- **「回复继续处理」与连续追问**：每张记录卡右下角都有「**回复继续处理**」——点一下输入框上方出现引用条并锁定这件事（普通会话或协同总控），接下来**连续发多少句追问都直接发给这同一个会话/协同**，不重新猜路由、不乱开新会话、不跳屏也不打断打字；追问和回复依次显示在时间线里并带 `↩ 回复：…` 脉络。点引用条右上角 `×` 退出后恢复普通智能路由。右侧输入框里问到协同内容（可写 `给协同说 …`，或直接提协同进展由智能分拣识别）也会转给协同总控，并把回复作为「协同总控回复」卡显示在右侧时间线。
- **会话空闲自动休眠退出**：Claude 会话结束后连续空闲满 30 分钟自动 `/exit` 停掉进程省内存（权限待批、正在生成、shell 终端绝不停）；下次派活命中它自动 `--resume` 恢复上下文继续聊（原会话文件被 Claude 30 天清理过也没关系，飞流按需归档可从副本完整还原再续聊）。
- 支持显式指令优先：`/new`、`@项目名`、`#会话关键词`、`/fork`、`/fast`（基础/快速）、`/deep`（高级/复杂）、`@model:模型ID`。路由指令在执行前会被剥离，不会误入 Claude TUI 的斜杠命令。
- 跟进与路由上下文：保留 5 分钟短跟进 sticky；已选中具体会话但置信偏低时优先续用该会话保留上下文，不盲目新建。
- 自动跳转保护：普通智能派发自动跳转默认开启（无开关），同时遵循防抢焦点规则（你手动切走、窗口隐藏时不抢屏），跳转后提供 5 秒「返回」撤销；「回复继续处理」锁定追问模式下不跳屏，方便你在时间线里连续追问。

### 2. 两档模型与按难度自动选模型
- 两档模型分工（可在「设置 → 模型路由」调整模型与阈值）：
  - **基础 / 快速档**（默认 DeepSeek，经 CC Switch 聚合模型）：日常问答、小修小改、路由、命名、worklog 与复盘。
  - **高级 / 复杂档**（默认 Kimi）：复杂重构、跨模块改造、Planner / Reviewer 角色。
- 新建任务按难度 1–5 自动选档（默认阈值 ≤3 走基础/快速，≥4 走高级/复杂），路由异常保守回落标准档（基础模型），显式 `/fast`、`/deep` 永远优先；`resume` 沿用原会话模型不硬切。
- 手动新建会话也可直接选「自动 / 基础快速 / 高级复杂」并查看「为什么选这档」。

### 3. 多项目工作台与打磨过的终端体验
- 左侧项目栏支持收起为 48px 图标栏（顶部常驻品牌图标，展开时显示「飞流 FlowRouter」品牌字标）、项目自定义头像/颜色/缩写、活跃项目事件上浮与用户拖拽排序；未读与 Dock 角标提醒。
- 任务列表分组清晰（活跃统一进「活跃」档不按日期乱沉底，已完成按日期分组）；支持 Git Worktree 隔离开发、快捷指令预设与流转（回放、导出 Markdown、Fork、转交）。
- 原生 xterm.js 终端：IME 中文输入、屏幕回放、字体调节、白天/黑夜/护眼主题；针对 Claude Code TUI 做了**三层防重复渲染治理**（前端 `createFitStabilizer` 尺寸稳定确认 + Rust PTY 300ms resize 合并闸门 + WebGL atlas 两阶段刷新），切任务/缩放窗口不再整屏重画叠帧。
- `Cmd + ↑/↓` 与按钮快速跳到底部/顶部；文件浏览器（切到「文件」面板自动定位当前会话**关联度最高**的目录——按各目录改动文件数排序、并列看最近修改；其他本会话改过的目录自动带**彩色数量角标**并在树里打展开到可见位置，顶部关联目录芯片只跳树、文件芯片一键打开，一键切回项目根目录，自动定位不抢主区会话）、只读代码/Markdown 查看、图片预览。
- **所有会话选中文字自动复制**：在终端会话、任务「记录」回放、本地会话回放、协同总入口会话或右侧统一会话里用鼠标选中文字，松手即自动复制到剪贴板（拖选中途不写、输入框与按钮不抢、保留选区高亮），共用设置里的「选中自动复制」开关。

<p align="center">
  <img src="docs/images/workspace.png" alt="多项目工作区" width="48%" />
  <img src="docs/images/switch-project.png" alt="切换项目" width="48%" />
</p>

<p align="center">
  <img src="docs/images/dark.png" alt="暗色主题" width="30%" />
  <img src="docs/images/light.png" alt="浅色主题" width="30%" />
  <img src="docs/images/eyecare.png" alt="护眼主题" width="30%" />
</p>

### 4. Git 与会话回放
- 分支切换/创建、暂存/未暂存变更 diff、提交历史与单提交 diff、单文件回滚、推送/拉取；AI 生成 commit message 与任务名（走快速档模型）。
- 会话结束后可视化回放 JSONL 消息、导出 Markdown、从任意任务 Fork 新会话、在应用内恢复历史会话。

<p align="center">
  <img src="docs/images/task.png" alt="任务视图" width="90%" />
</p>

<p align="center">
  <img src="docs/images/git.png" alt="Git 变更面板" width="48%" />
  <img src="docs/images/code.png" alt="代码浏览" width="48%" />
</p>

### 5. 自我记忆与规则闭环（右侧工具栏 Brain 图标「自主与记忆」）
- **Worklog 工作记录**：任务退出、会话结束或 Stop 空闲防抖（新事件自动取消计时）后增量生成结构化总结（Markdown 落盘 `~/.nezha/autonomy/worklog/`，保留历史版本）；极简无改动任务本地短路不调模型。
- **三层记忆体系（全局 / 项目 / 分类，零开关自动跑）**：
  - **全局级**（`rules/global.json`）：跨所有项目生效的通用偏好与底线；**项目级**（`rules/<projectId>.json`）：本项目专属约定与踩坑；**分类级**（`rules/category-<slug>.json`）：跨同技术领域共享的经验（13 个标准分类：Git / GitHub / 构建 / 测试 / 终端 / 界面 / 网络 / 飞书 / 模型 / 存储 / 量化 / 安全 / 通用）。
  - **自动沉淀与加载**：worklog 可产出分类级候选；同一错误指纹在 **≥2 个不同项目**复现且有验证修复时自动升级为分类踩坑规则。项目核心规则写 `CLAUDE.md` 托管区块常驻（不动纯指针文件），其余走 Hook 每轮按需检索——按「项目级 (1.1) > 当轮命中分类 (1.0) > 全局 (0.8)」加权，项目索引 + 本轮命中分类索引（`cat-<slug>.json`）合并按 id 去重、按内容 hash 防重复注入。
- **错误指纹与规则沉淀**：报错归一化为指纹防重复计数；重复 ≥2 次的踩坑与用户纠正自动提炼为规则候选，支持合并、30 天抑制、版本快照与一键回滚；`manual` 手工规则不会被自动候选篡改。
- **安全注入**：
  - 支持写入项目 `CLAUDE.md` 的托管区块（纯 `@AGENTS.md` 指针文件 0 字节跳过、手改 hash 冲突停写并可一键选择「以磁盘为准 / 以规则库为准」），与 Hook 动态注入严格互斥不重复。
  - `UserPromptSubmit` Hook 按当轮输入关键词打分动态检索注入未常驻规则，按内容 hash 去重，相同内容不重复刷 token；7 个 Hook 事件先抢 `wx` 独占锁防止双通道重复触发。
  - 内置提示注入话术过滤与规则「待确认 / 生效 / 拒绝」生命周期，默认只放行低风险项目规则自动生效。

### 6. 能力自给：发现、审计、安装回滚与按需挂载（「自主与记忆 → 能力」Tab）
- **本机能力目录**：只读扫描本机 Skill、MCP（全局 + 项目 `.mcp.json`，只读 env 键名绝不落 token 值）与已装插件，查看详情与上下文成本。
- **外部免费源发现**：并发检索官方 MCP Registry、npm registry、GitHub 公开仓库（自动读取本机 `gh auth token` 或 `GITHUB_TOKEN`/`GH_TOKEN` 提速防限流，无需手动配置）与本地 marketplace 缓存（24h 缓存、单源失败不影响其他源）；网页 HTML 搜索源独立开关默认关且永不自动安装。
- **四道安全闸门**：
  - **G0 静态审计**：脚本与 Markdown 区分权重、安全警示语境降权；凭据读取+外发组合、删根/家目录脚本、`curl | bash` 等命中硬红线直接 `reject`，**UI 不提供强制安装按钮**。
  - **G1 独立 Reviewer 模型语义审计**：`reviewer` 角色 `--json-schema` 输出（G0 硬拒绝短路不调模型省钱；失败降级标 `unreviewed` 外部包最高只能到「需人工确认」）。
  - **G2 沙箱试跑**：只有 G0/G1 干净通过才执行代码探针；`env_clear` 白名单环境变量（占位假密钥，绝不传真实 token）+ 独立 HOME/TMPDIR + 15–20s 超时 + 进程组强杀；stdio MCP 驱动 JSON-RPC `initialize` → `tools/list` 统计工具数。冷下载超时不误杀好包，降为人工确认。
  - **G3 安装评估卡**：展示来源/信任级/权限/文件预览/findings 后确认。npm MCP 先拉精确版本 tarball 审真实源码，运行与探针均锁定精确版本 `pkg@x.y.z` 防版本漂移；不执行 `npm install` / `postinstall`。
- **版本安全与回滚**：包存 `~/.nezha/capability/packages/`（TOCTOU 哈希复核，审什么装什么）；保留最近 3 个历史版本目录一键回滚；卸载整体移入 `~/.nezha/trash/` 可恢复；只动 `links.json` 记录的托管软链，绝不覆盖或删除你自己的目录。
- **AI 生成 Skill 补缺口（免确认自动安装加载）**：输入目标让模型生成 SKILL.md 与脚本 → G0 安全审计 → 白名单测试命令沙箱自测（30s 超时）→ 通过后**直接自动安装**（`state=available`、标 `experimental`）并在后续相关任务里**自动挂载加载**，全程无需确认；含脚本未过自测或审计有风险则自动拦截清理。
- **Skill / MCP 三层归属**：项目层（项目 `.claude/skills` / `.mcp.json` / 绑定项目的受管包）只在对应项目生效；分类层（受管池中带分类标签的包）按任务分类与关键词自动挂载；全局层（用户原生全局 `~/.claude` 配置保持原生常驻不重复注入，受管通用包按需挂载）。能力目录展示层级徽标与分类标签，支持分类 chips 筛选。
- **Task 级按需挂载**：启动 Claude 任务时按需求关键词与分类亲和（分类命中 +4、项目绑定 +2，仍须总分 ≥6 门槛）从已装受管能力中选 Top 3（低分不挂），Skill 走任务级 `--plugin-dir`（父目录子插件布局），MCP 写任务专属 `mcp.json`（0600、仅声明过的 env 键、缺必需变量跳过并提示），工具子集限制写任务专属 `settings.json` `permissions.deny`。默认**不加** `--strict-mcp-config`（不屏蔽你项目原有 MCP），也绝不写项目 `.mcp.json` 或污染共享 settings；也可手动「固定到项目 `.claude/skills`」。

### 7. 活文档与 Insights 洞察看板
- **活文档（默认自动更新，无开关）**：自动维护白名单说明类文档（`README.md` / `README_EN.md` / `CHANGELOG.md` 及 `docs/**/*.md(x)`），仅在文档引用代码路径变更、脚本变更或你明确要求时定向修改，改前自动备份可一键还原、不 commit；硬性禁改 `AGENTS.md`、`CLAUDE.md`、`docs/状态机.md` 等规则/状态权威文件。
- 只有命中确定性信号（文档引用的代码路径变了、`package.json` 脚本变了、用户明确要求更新文档）才触发；模型给出 `oldString`/`newString` 定向编辑，Rust 校验唯一精确匹配、长度与注入字符，改前备份、保留文件权限、**不自动 commit**，支持一键还原与文档漂移体检（失效路径/过期脚本检测）。
- **洞察 Tab**：纯本地确定性聚合事件日志展示任务完成率、平均耗时、路由准确率、模型 A/B 成功率、规则命中与能力漏斗、Top 错误指纹与每日趋势（数字与原始事件手算一致）；「生成复盘候选」只把聚合数字摘要发给快速档模型产出建议卡，你点「采纳」也只写入待办/待确认规则候选，绝不自动改代码。支持导出脱敏 JSONL / Markdown 报告。

### 8. 多模型协同（Plan → Execute → 交叉 Review，预算不限、默认自动一直做）
- **默认开启、纯自然语言、不用命令**：直接用大白话提需求即可——复杂需求（难度 ≥4 / 高风险）自动进入 Planner → Executor → 交叉 Reviewer，不弹确认框连续自动执行。旧 `/collab` / `--workflow` 仍兼容但完全不需要。
- **自然语言指定模型 / 方式优先**：说「用 Kimi」「用 DeepSeek」「用高级/快速模型」「直接改 / 不用协同」时优先按你说的模型或单模型方式执行；说「先规划再改 / 找人审查 / 多模型协同」则强制走协同。
- Planner（只读无工具 headless，带项目画像）产结构化计划与验收标准 → Executor（**真实执行任务**）执行 → Reviewer（交叉模型、独立新上下文，只看原文/验收标准/计划/git diff/客观测试证据，不看 Executor 思维链）审查 → 有问题时 Executor 按 findings **持续自动迭代修复，直到 Reviewer 审查通过才收尾**（不按修复轮次封顶）。
- **预算不限，自动迭代直到完成（不需要你点「继续」）**：时间、总 token、估算成本预算**全部不再触发暂停**，界面不会出现「追加预算并继续」，也不按修复轮数到顶交差。Planner/Reviewer 偶发超时自动退避重试；执行器异常中断自动恢复续跑（单窗口最多 5 次，跑稳后重置）；子 Agent 中断自动唤醒续做；15 分钟无实质进展先自动轻推自愈（最多 2 次）；重启飞流后非手动暂停的协同自动断点恢复。**只有连续 3 次审查问题完全未改善（原地打转修不动）或连续自愈仍失败等确实需要人拍板的情况才停下，且一定主动推送通知你，绝不静默失败。** 会话界面不放手动干预按钮，想暂停/结束/取消直接在输入框说话即可（「取消协同」需回「确认取消」一句防误停）。
- **协同总入口对项目负责，主动汇报 + 审查实时可见**：总入口像项目负责人一样在对话流里汇报全周期进展——子 Agent 谁完成了、交付成果摘要是什么会自动播报；谁卡住需要你拍板会发高亮提示消息；Reviewer 独立审查（交叉模型不看自我总结只看 diff 与验收证据的独立关卡）审完直接在这里汇报结论和自动修复安排，且审查/规划过程中状态栏带每 1.5 秒刷新的实时计时心跳，不再像卡死一样静止几分钟没动静。
- **只有真需要你拍板时才主动找你，答完自动继续**：仅在 ① Planner/Reviewer 连续 6 次失败 ② 自愈后仍累计约 45 分钟零实质进展 ③ 子 Agent 连续 60 秒停在提问/权限菜单（`input_required`）④ 修复意见连续 5 次下发失败 ⑤ 你手动暂停 时才停下，并主动推「协同需要你确认」消息到你微信/飞书。**卡点若是子 Agent 提问，你只需去窗口回答它的问题，答完协同自动接着跑，不用点任何继续按钮。**
- **协同总入口在「会话」窗口里展示与交互**：左侧列表只放干净的**协同主项**（短标题 + 阶段 + 子 Agent 数）和默认折叠的子任务分组。**点左侧协同主项 → 中间主区域的「会话」标签页里打开这条协同的专属会话界面（总控回复按 Markdown 渲染排版、🔔拍板高亮、往上翻历史不强拽底部，输入框在总控思考时也能继续打字），并默认展开其子卡片（只有重复点击当前同一个协同主项才折叠/展开翻转）**（对话流 + 底部固定输入框 + 顶部阶段与子 Agent 芯片，无多余下拉和按钮，切换协同直接点左侧主项），在里面跟协同总控对话调子 Agent（支持「先别做视频」温和纠偏、「立刻停改白底」急话打断、问进度；完成后照常交叉审查）。**在这个会话窗口里问的，回复就只显示在这个会话窗口的对话流里，不去右边聊天框。** 手机微信/飞书发 `给协同说 …` 也可随时指挥，刚跟总控说完话后 10 分钟内不带前缀追问也会自动识别转给协同。
- **全自动并行与合并（提交听你的）**：Planner 给出 ≥2 个相互独立子任务时系统自动并行到隔离 worktree（不再限难度 5、不用手动勾选）。协同跑完后自动把工作区改动**原子合回主项目工作区但不 commit、不动 HEAD**（冲突项保留原 worktree 并在会话界面列明）；你在统一入口说一句「提交」，就自动 `git add` + 生成 commit message + `commit` 提交主工作区并清理已合入的 worktree（内容一致才清理，零代码丢失）。

### 9. 微信与飞书远程入口（都直连统一入口 · 只对接一个地方 · 「设置 → 远程入口」配置与查看状态）
- **两端共用同一个远程入口中枢**：不再经 cc-connect 另跑独立 Claude 会话（回复不再带 `*model tokens ctx%` 尾注）。微信和飞书的消息汇入同一个统一入口决策与执行器（共享同一套路由、唤醒、模型档位、记忆规则与能力挂载），远端会话回复完成后自动按序发回原聊天。
- **微信原生 iLink 直连（支持文字、引用、语音转文字与图片）**：原生 Rust 长轮询，游标与去重 0600 私有落盘；图片自动下载解密并交给会话 `Read` 工具查看。支持一键从本机 cc-connect 导入或手填 token，以及 `allowedUserIds` 发送者白名单与 10 分钟首条消息自动锁定本人。
- **飞书原生 WebSocket 直连**：直接纯文本收发（支持图片），**不弹按钮确认卡、完全不需要配置 `card.action.trigger` 卡片回调**。白名单 fail-closed（`allowedUserOpenIds` 锁定本人本应用 `open_id`），首次保存后 10 分钟内发一条飞书私信即可自动锁定本人。
- **零打扰智能放权与删文件入废纸篓**：Claude 以完全授权模式（`--permission-mode bypassPermissions`）启动/唤醒，日常所有操作 Hook 自动放行不弹窗；删文件 `rm` 由 Hook 自动改写为移入 macOS 废纸篓（`~/.Trash`，可找回、不覆盖同名），也不弹窗。非放权会话若有个别权限弹窗，可在收到提醒的聊天回「**允许**」「**拒绝**」（屏幕仍有权限框才写按键；提问选项绝不误按）。
- **无按钮端「连续追问自动判断」（关联续上一条，无关联当新处理）**：微信/飞书没有按钮，直接发下一句就行——同一聊天里 **15 分钟内**紧接着追问（如「那二级呢？」「改成 5%」「为什么」），系统会结合**本聊天上一条原话和目标会话**（严格按聊天隔离，不与其他聊天或桌面串上下文）判断是否承接：有关联就自动续回刚才那个会话接着聊，没关联（新话题/新需求）就按正常路由选别的会话或新建处理；发 `/new 需求` 任何时候都强制新建。刚跟协同总控说完话的 **10 分钟内**，不带 `给协同说` 前缀继续追问也会自动识别转给对应协同总控。
- **远程发送工具与 AI 自造 Skill（内置）**：App 启动时自动安装内置命令 `flow-tool` 到 `~/.nezha/bin/flow-tool` 并向 `~/.claude/skills/` 写入 `flow-remote-send`（发图片/文件到微信/飞书）与 `flow-skill-forge`（会话内自造 Skill）两个标准 Skill，由 Claude Code 原生按场景智能触发；缺工具时可让 Claude 在会话里直接写脚本、自测、G0 自检后当轮就用。
- **同会话多消息严格排队配对**：目标忙时按 FIFO 排队，轮到真正下发才登记回复期望；空闲自动 `/exit` 休眠的会话自动 `--resume` 唤醒续发。
- **运行边界与首次配置体验**：原生适配器跑在 App 进程内（关窗最小化不断线，`⌘Q` 完全退出期间暂停、重开自动恢复）。「设置 → 远程入口」面板在**已配置时只显示状态（无开关无输入框），仅在未配置时显示首次接入表单**；请确保微信 token / 飞书 `app_id` 不与 cc-connect 等其他客户端重复占用收消息。

---

## 安装与使用（新手快速开始）

详细配置说明（模型 Key、微信/飞书首次接入、白名单本人锁定、文件存放位置、备份卸载）请直接阅读 [**《使用与配置指南》**](./docs/使用与配置指南.md)。最简上手路径：

1. **先装好 Claude Code（≥2.1.110）并确保终端里 `claude` 能正常对话**（官方订阅、`~/.claude/settings.json` 配 `ANTHROPIC_BASE_URL`/`ANTHROPIC_AUTH_TOKEN`、或 CC Switch 三选一均可）。飞流**本身不保存模型 API Key**。
2. **获取 App**：从 GitHub Release 下载 DMG（CI 默认未做 Apple 公证，首次打开如提示「已损坏」，执行 `xattr -rd com.apple.quarantine /Applications/飞流.app`），或本地运行：
   ```bash
   pnpm install
   pnpm build && pnpm tauri build --bundles app
   # 产物在 src-tauri/target/release/bundle/macos/飞流.app
   ```
3. **配置是外置私有的**：所有运行时配置、任务和凭证都在 **`~/.nezha/`**（0600/0700，不在仓库目录里，天然不会被 git 提交）。飞流也不读根目录 `.env` 配模型或远程凭证。
4. **远程微信/飞书（可选）**：「设置 → 远程入口」面板在**未配置时**会显示简洁的首次配置卡片（已配置后只显示状态、无输入框）：
   - 微信：支持一键从本机 `cc-connect` 只读导入，或手填已有 iLink token；保存后 10 分钟内给机器人发首条消息自动锁定你为唯一授权用户。
   - 飞书：填自建应用 `App ID` / `App Secret` 保存后 10 分钟内给机器人发一条飞书私信，自动锁定你的 `open_id` 白名单。纯文本收发，**无需配置卡片回调**。
   - 注意：微信 token 或飞书 `app_id` 不要同时交给 cc-connect 和飞流两边收消息（会互抢/分流导致消息丢失）。
5. **权限默认零打扰智能放权**：日常操作与代码修改自动执行不打扰你；删文件 `rm` 自动移入 macOS 废纸篓（可找回、不弹窗），其余操作不再找你批权限。
6. 安装路径为 `/Applications/飞流.app`（磁盘文件名就叫「飞流.app」，保证 Dock/Finder 按文件名显示中文「飞流」；macOS 对非本地化 bundle 在文件名叫 `NeZha.app` 时 Finder 会显示 `NeZha`）；bundle id 仍为 `com.hanshutx.nezha`、数据目录仍为 `~/.nezha`、主二进制仍为 `nezha`，保护 TCC 权限与既有数据。英文品牌名统一无空格 `FlowRouter`。

## 开发与构建

本仓库是 macOS（Apple Silicon）优先的个人 fork，上游以 GPL-3.0 分发。Windows、Linux 和移动端支持已移除。`main` 是主线，版本分支按版本号命名，完成后合回 `main`。

工程规范与架构入口见 [`AGENTS.md`](./AGENTS.md)，任务状态见 [`docs/状态机.md`](./docs/状态机.md)，Hook 细节见 [`knowledge/references/agent-hooks-support.md`](./knowledge/references/agent-hooks-support.md)。

### 常用命令

```bash
pnpm install          # 安装依赖
pnpm dev              # Vite 开发服务器（端口 1420）
pnpm build            # tsc + Vite 构建
pnpm lint             # ESLint（0 warning）
pnpm test             # Vitest 前端测试
RUSTFLAGS="-D warnings" cargo test --manifest-path src-tauri/Cargo.toml --all-targets
pnpm tauri dev        # 完整桌面开发模式
```

### 版本与发布约定

- 版本号同步修改四处：`package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`。
- 显示名（`productName`）为 `"飞流"`（Dock/菜单栏显示中文「飞流」，英文品牌名为无空格 `FlowRouter`）；bundle identifier（`com.hanshutx.nezha`）与数据目录 `~/.nezha` 不改。
- 发版流程（2026-12-26 改造后）：
  1. **同步四处版本号**并跑全量测试（前端 `tsc` / `pnpm lint` / `pnpm test` 与 Rust `RUSTFLAGS="-D warnings" cargo test --all-targets`）；
  2. **本地审计脚本构建双架构公开包**（推荐快路径，包名统一 `FlowRouter_<版本>_aarch64.dmg` 与 `FlowRouter_<版本>_x64.dmg`，带 `--with-sidecar` 保证 `flow-tool` 随包分发）；
  3. 创建并推送 annotated tag `v<version>`，用 `gh release create v<version> --title "飞流（FlowRouter）<版本> — …" --notes-file <说明.md> <两个dmg路径>` 发布（标题统一 `飞流（FlowRouter）`、英文品牌无空格）；
  4. 发布后执行 `gh release download v<version>` **把远端真实附件拉回来复核** SHA-256 与 ad-hoc 签名。
  - 仓库的 `.github/workflows/release-desktop.yml` 已改为**仅 `workflow_dispatch` 手动触发**（推 tag 不会自动触发 CI，避免 CI 与本地上传竞态覆盖远端 Release 资产），需要走 CI 时用 `gh workflow run release-desktop.yml -f tag=v<version>`；CI 同样调用 `scripts/build-adhoc-dmg.sh` 并校验四处版本（含 `Cargo.lock`）一致。**切勿把证书文件或 `FORK-tools/tauri.signing.json` 等含个人证书签名的配置提交进仓库**。
- **公开 Release 严禁带个人签名信息（红线）**：用本机 `Apple Development` 个人证书签名的安装包包含开发者实名和 Team ID，**只能留在本机自用**（保持完全磁盘访问等 TCC 授权稳定），**绝不传 GitHub**。公开发布包一律为无个人身份的 `ad-hoc` 应用签名 + **未签名的 DMG 镜像**，推荐直接用仓库脚本产出并自检：
  ```bash
  FORBIDDEN_SIGNER_BYTES="你的姓名,你的TeamID" \
    bash scripts/build-adhoc-dmg.sh aarch64-apple-darwin /tmp/release-unsigned --with-sidecar
  FORBIDDEN_SIGNER_BYTES="你的姓名,你的TeamID" \
    bash scripts/build-adhoc-dmg.sh x86_64-apple-darwin /tmp/release-unsigned --with-sidecar
  ```
  脚本会强制剥离证书签名并做纯 `ad-hoc` 重签、逐个 Mach-O 校验无 `Authority` 且 `TeamIdentifier=not set`、扫描指定身份字节、校验 `CFBundleExecutable=nezha`，再用 `hdiutil create` 生成不签名的 DMG。上传后建议 `gh release download` 拉回远端文件复核。
- 持续集成：`checks.yml` 在每次 push / PR 跑前端 ESLint + Vitest + `tsc` 构建、macOS 上的 `cargo test --all-targets`（`-D warnings`）与非阻断的 `cargo audit`。

### 签名打包（本机证书不入库）

本地私有签名配置放 `FORK-tools/tauri.signing.json`（`FORK-tools/` 已被 `.gitignore` 忽略，绝不会提交）。**第一次使用请从模板复制并填入你自己的证书身份**：

```bash
security find-identity -v -p codesigning   # 查看你的 Apple Development 证书全名
mkdir -p FORK-tools
cp docs/examples/tauri.signing.example.json FORK-tools/tauri.signing.json
# 编辑 FORK-tools/tauri.signing.json 把 signingIdentity 改成你自己的 "Apple Development: Your Name (TEAM_ID)"
```

直接运行裸 `pnpm tauri build` 会产出 ad-hoc 签名包（本地试用可以），cdhash 每次变化会导致完全磁盘访问、屏幕录制等 TCC 授权反复失效；长期本机使用建议带签名配置构建。**注意：本节产出的带证书签名包只供你自己本机使用，请勿上传 GitHub Release（公开分发请用上一节的无个人签名 `scripts/build-adhoc-dmg.sh`）。**

`dist/assets` 文件多，标准 `beforeBuildCommand` 清空目录可能触发批量删除保护。将前端产物构建到临时目录，同时**必须重新编译 `flow-tool` sidecar 并在合并配置里传 `externalBin`**，且打包前把旧 bundle 目录 `mv` 走避免复用残留（加 `--bundles app` 只打 `.app` 更快、也避免 DMG 挂载残留）：

```bash
pnpm exec tsc
pnpm exec vite build --outDir /tmp/nezha-signed-dist --emptyOutDir
TRIPLE="$(rustc -vV | awk '/^host:/{print $2}')"
cargo build --release --manifest-path src-tauri/Cargo.toml --bin flow-tool
mkdir -p src-tauri/binaries
cp "src-tauri/target/release/flow-tool" "src-tauri/binaries/flow-tool-$TRIPLE"
echo '{"build":{"beforeBuildCommand":"","frontendDist":"/tmp/nezha-signed-dist"},"bundle":{"externalBin":["binaries/flow-tool"]}}' > /tmp/feiliu-extbin.json
# 防止 bundler 复用旧 bundle 目录里残留的 flow-tool：先 mv 走旧产物目录（勿 rm -rf）
if [ -d "src-tauri/target/release/bundle/macos/飞流.app" ]; then
  mkdir -p /tmp/feiliu-old-bundle && mv "src-tauri/target/release/bundle/macos/飞流.app" "/tmp/feiliu-old-bundle/飞流-$(date +%s).app"
fi
pnpm tauri build --bundles app \
  --config FORK-tools/tauri.signing.json \
  --config /tmp/feiliu-extbin.json
```

> **为什么必须带 `externalBin` 并清走旧 bundle 目录**：`tauri.conf.json` 默认没有 `externalBin`；如果只在旧 bundle 目录上跑不带 `externalBin` 的 `tauri build`，bundler 会把旧目录里残留的 `Contents/MacOS/flow-tool` 重新签名塞进新包，导致装的是旧版 `flow-tool`（而 App 启动后又会把它释放到 `~/.nezha/bin/flow-tool`）。
>
> `tauri-bundler` 输出的 `.app` 目录名随 `productName` 变化（当前为 `飞流.app`）；构建后用 `ls -d src-tauri/target/release/bundle/macos/*.app` 确认实际产物路径，核对 `Contents/Info.plist` 中的 `CFBundleExecutable` 与 `Contents/MacOS/` 内可执行文件名一致，并跑一次 `<bundle>/Contents/MacOS/flow-tool audit-skill --dir "$HOME/.claude/skills/flow-skill-forge"` 确认返回 `ok: true`。
>
> 签名配置只保存在本地忽略文件中，不要提交到公开的 `tauri.conf.json`。Tauri 不读取 `.env` 里的 `APPLE_SIGNING_IDENTITY`，显式 `--config` 才是可靠方式。更换签名证书后需重新授权一次 TCC。

验证签名：

```bash
app=$(ls -dt src-tauri/target/release/bundle/macos/*.app | head -n 1)
codesign --verify --deep --strict "$app"
codesign -dv --verbose=4 "$app" 2>&1 | grep -E 'Identifier=|Authority=|TeamIdentifier=|flags='
codesign -d -r- "$app" 2>&1
```

期望看到 `Apple Development` 证书、对应 Team ID、`flags=0x10000(runtime)`，并且 designated requirement 基于 bundle id + 证书，而不是 cdhash。

替换已安装应用：

- **常规方式（推荐先正常退出）**：设 `app="src-tauri/target/release/bundle/macos/飞流.app"`。在 App 内 `⌘Q` 退出后把旧 App（`NeZha.app` 或旧 `飞流.app`）移到 `/tmp` 备份，再 `ditto "$app" /Applications/飞流.app`，执行 `touch /Applications/飞流.app` 与 `lsregister -f /Applications/飞流.app`，用 `codesign --verify --deep --strict /Applications/飞流.app` 验签并核对 `CFBundleDisplayName = 飞流`、`cmp` 二进制一致。若 `/Applications` 曾同时存在旧 `NeZha.app`，替换完务必让目录里只保留 `飞流.app` 一个（否则 Spotlight 会出现两个）。
- **不中断运行中会话的原子替换（方式 A）**：设 `app="src-tauri/target/release/bundle/macos/飞流.app"`。当旧 App 仍在跑且不想打断子会话时，先 `mktemp -d /tmp/feiliu-prev-XXXXXX`，把当前运行的旧包（`/Applications/NeZha.app` 或旧的 `/Applications/飞流.app`）`mv` 到 `<备份目录>/`（同卷原子移动保留 inode，运行中进程继续使用旧二进制句柄），再 `ditto "$app" /Applications/飞流.app` 并执行 `touch` + `lsregister -f` 刷新 LaunchServices、`cmp` 主程序与 `flow-tool` sidecar、`codesign --verify --deep --strict` 验签、核对 `Authority` 证书链一致。**不要强杀旧进程**；用户 `⌘Q` 退出后从 Dock/应用程序里的「飞流」重开即生效。**注意**：若 Dock 上固定的是旧的 `/Applications/NeZha.app` 图标，因路径改名旧固定项可能失效（显示问号），直接从应用程序文件夹把「飞流」拖进 Dock 固定即可。

### 常见构建问题

- **不要使用现成的 `.icns` 放进 `tauri.conf.json`**：项目位于 `~/Downloads` 时，`tauri-bundler` 复制 `.icns` 可能返回 `EPERM`。`tauri.conf.json` 的 `bundle.icon` 保持使用 `icons/icon.png` 等 PNG 列表；更新图标用 `pnpm tauri icon <1024.png> --output <临时目录>` 后把所需尺寸 PNG 拷入 `src-tauri/icons/`。
- **esbuild 构建脚本未批准**：`pnpm-workspace.yaml` 被有意忽略。新环境需要确认 `allowBuilds.esbuild: true`，否则 `pnpm tauri build` 会在 Rust 编译前退出。
- **DMG 挂载残留**：`bundle_dmg.sh` 失败会留下挂载的临时镜像。用 `ls /Volumes/ | grep -i dmg` 查找并 `hdiutil detach` 卸载残留镜像（只打 `--bundles app` 可避免）。

### 已知边界与未完成事项

- 外部能力的**后台静默「缺口识别 → 无人值守下载安装」**未默认串成自动流水线：外部发现、G0–G2 审计、安装/回滚与任务按需挂载均已实现，默认由你在评估卡确认安装（L1 自动安装策略函数已具备，MCP 一律需确认）。
- AI 自动生成 **MCP**（区别于已实现的 Skill 生成）属于 P2 非目标，未开放。
- 微信原生直连需已有 iLink bot token（支持面板一键从 cc-connect 导入或手填，App 内扫码申请新 bot 暂未内置）；飞书原生直连需自建应用开通机器人、`im.message.receive_v1` 长连接事件与消息/资源权限（纯文本收发与文字审批无需卡片回调订阅）。
- 默认「智能放权」模式下所有非交互工具自动执行、`rm` 自动移入废纸篓找回；少数非放权会话的权限弹窗支持桌面确认或本人微信/飞书回「允许/拒绝」显式指令（屏幕仍有权限框才写入，绝不误批提问菜单）；多代理不做自由聊天式无界编排。
- 历史小项：公共右键菜单组件抽取（#234）、带校验的主题导入（#175）、项目栏自定义动画可配置。

## 许可证与鸣谢

本项目基于上游 [hanshuaikang/nezha](https://github.com/hanshuaikang/nezha)，以 [GPL-3.0](./LICENSE) 开源分发。「飞流 / FlowRouter」品牌名与方向 A「汇流分岔」图标设计为本个人 fork 迭代。

感谢上游与以下开源项目：
- [hanshuaikang/nezha](https://github.com/hanshuaikang/nezha) — 原始「哪吒」项目
- [Tauri](https://github.com/tauri-apps/tauri) — 构建更小、更快、更安全的桌面应用
- [React](https://github.com/facebook/react) — 用户界面构建库
- [xterm.js](https://github.com/xtermjs/xterm.js) — Web 终端组件
- [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme) — 文件图标
