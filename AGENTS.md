# Nezha — AGENTS.md

## 文档入口

| 读者 / 场景 | 首先读 | 说明 |
|---|---|---|
| 产品介绍、安装、功能 | `README.md` / `README_EN.md` | 对外文档 |
| WorkBuddy / 通用 agent | `AGENTS.md` | 当前工程规范与架构的唯一入口；WorkBuddy 会自动注入 |
| Claude Code | `CLAUDE.md` | 只有一行 `@AGENTS.md`，避免两套规范漂移 |
| 任务状态与列表分组 | `docs/状态机.md` | 状态语义、触发条件和流转 |
| Hook 链路开发 / 排查 | `knowledge/references/agent-hooks-support.md` | 事件、payload、版本门槛与映射 |
| 本机构建、签名、发版、未完成事项 | `README.md` 的「开发与构建」 | 人类入口，含构建与发布说明 |

规则只写在对应文档里，不在多处复制；改架构或行为时先更新权威文档，再改代码。

## 项目概述

**飞流（FlowRouter）**（原名 Nezha / 哪吒的个人 fork，主显示名 `FlowRouter`，中文品牌名「飞流」）是一款面向 AI 编程智能体（Claude Code）的桌面工作台与统一入口：所有需求从统一入口（`⌘K`）进来，**按事分流到会话**（新建 / 唤醒 / 续聊 / 分叉），**按难度分流到模型**（默认两档：基础/快速 DeepSeek 与高级/复杂 Kimi），并在会话之上提供自我记忆（worklog、错误指纹、规则沉淀与 Hook 按需注入、`CLAUDE.md` 托管区块）、能力自给（本机/外部 Skill 与 MCP 发现、G0/G1/G2 安全审计、安装回滚、task 级按需挂载与 AI 生成 Skill）、活文档与 Insights 复盘、多模型协同（Plan → Execute → 交叉 Review，预算不限自动持续执行，总入口在主区域「会话」视图展示与交互）与微信/飞书统一远程入口（含无按钮上一条关联追问自动判断；两端原生直连唯一汇合点 `remote_hub` → 统一入口 Dispatcher，纯文字远程权限审批免卡片回调配置，「设置 → 远程入口」配置与查看状态，见 `docs/dispatcher-prd.md` §9.0）。

**品牌护栏（红线，不可因改名破坏）**：
- 主显示名（Dock、菜单栏左上角、窗口标题、`CFBundleName`、`CFBundleDisplayName`、`productName`）= 中文 **`飞流`**；英文品牌名统一为无空格 **`FlowRouter`**（`APP_BRAND_EN = "FlowRouter"`、`brand.nameEn = "FlowRouter"`）；UI 左上角项目栏品牌头为主标「飞流」+ 右侧副标「FlowRouter」并排；界面、洞察导出报告、能力面板、Hook/预设说明内不再出现 `Nezha`/`NeZha` 旧品牌字样（报告标题统一为「飞流（FlowRouter）聚合导出报告」）；
- **不改的内部兼容标识**：数据目录 `~/.nezha`、bundle identifier `com.hanshutx.nezha`（保护 TCC 授权与钥匙串身份）、crate/库名 `nezha` 与 `nezha_lib`、主二进制 `CFBundleExecutable = nezha`、内部标识 `_nezha_managed` 与 `managedByNezha` JSON 字段名、hook 事件名；安装路径使用 **`/Applications/飞流.app`**（2026-12-26 实测：非本地化 bundle 若磁盘文件名叫 `NeZha.app`，macOS Finder `displayed name` 与 Dock 会显示 `NeZha` 而不是中文；因此 `.app` 目录名本身也必须是 `飞流.app`，且 `/Applications` 下不保留旧 `NeZha.app` 避免重复）。bundle id `com.hanshutx.nezha`、`CFBundleExecutable = nezha`、`~/.nezha` 不变保护 TCC 权限。方式 A 替换后执行 `touch` + `lsregister -f` 刷新 LaunchServices 并用 `osascript` 验证 Finder `displayed name = 飞流`；若用户 Dock 固定的是旧 `NeZha.app` 路径，重开后提示用户把「飞流」重新拖进 Dock（或拖走变问号的旧图标），不擅自重写用户 Dock plist。
- **应用图标与品牌 Logo 配色（2026-12-25 用户拍板纯色橙底 + 内部全白统一）**：方向 A「汇流分岔」形状不变，**背景为纯色鲜亮橙 `#FF6A00`（不用渐变，避免 8-bit 渐变色带 banding 产生横向条纹，用户反馈渐变有很多行很奇怪后改纯色）**；**内部汇流主干、汇流圆点与三条分支流线及端点全部统一纯白 `#FFFFFF`**。SVG 母版内**禁止放 `<linearGradient>`**（前端与 Rust 品牌测试均断言纯色且无 `<linearGradient>`）。母版 `docs/design/brand-concepts/concept-a.svg` 与 `public/fenliu-logo.svg`、`src/assets/fenliu-logo.svg` 三份 SVG 内容保持一致；`src-tauri/icons/` 下 PNG（32、128、256、512）与 `icon.icns`、`docs/images/logo.png` 均由该母版重新渲染生成，禁止回退旧蓝底。

**开源与密钥护栏（公开仓库红线）**：
- 所有运行时私有配置与凭证一律落用户主目录 **`~/.nezha/`**（0600/0700），绝不写进仓库目录；项目根 `.env` 不被应用用于读取模型/微信/飞书凭证，禁止文档误导用户往 `.env` 塞密钥。
- 本地代码签名配置放已被 `.gitignore` 忽略的 `FORK-tools/tauri.signing.json`（`*tauri.signing.json`、`*.p12` 等已全局忽略）；公开模板一律放 `docs/examples/`（只含占位符）。任何真实 token / `app_secret` / `sk-` 密钥绝不提交，连 git 历史也不能引入。
- **GitHub 公开发版去签名红线（用户拍板）**：本机自用的 `Apple Development` 个人证书签名包含开发者实名与 Team ID，只准留在本机保 TCC 权限，**严禁上传到 GitHub Release**。GitHub 公开安装包必须**不带任何个人签名信息**（应用内全部 Mach-O 为纯 `ad-hoc` 签名 `codesign -s -`、`Authority` 不存在、`TeamIdentifier=not set`，DMG 镜像本身不签名）。发公开包统一用仓库脚本 `FORBIDDEN_SIGNER_BYTES="你的姓名,TeamID" bash scripts/build-adhoc-dmg.sh <target-triple> <outdir> [--with-sidecar]` 产出并上传；上传后必须 `gh release download` 下载远端真实附件复核无 `Authority`、DMG 无 codesign 签名。任何情况下不得把 `FORK-tools/tauri.signing.json` 产出的签名包传上 GitHub。
- 面向公众的运行与配置说明唯一权威文档是 **`docs/使用与配置指南.md`**（README 链接到它；`docs/统一验收与问题清单.md` 为个人本地验收流水不作开源用户文档入口）；许可证固定 **GPL-3.0**（上游 `hanshuaikang/nezha` 版权与修改归属见 `NOTICE` 与 `LICENSE`）。
- 本 fork 仅支持 macOS：CI `checks.yml` 前端跑 Ubuntu、Rust 测试必须在 `macos-15-intel`（Intel 宿主机；本账号 `macos-14` 会解析到不可用的 arm64 池报 `macos-14-arm64-us-default is not supported`）跑（含 node 环境供 Hook 子进程测试）；`release-desktop.yml` 只构建 macOS DMG，2026-12-26 起改为**仅 `workflow_dispatch` 手动触发**（`on: push: tags` 已移除，防止推 tag 自动触发 CI 与本地上传竞态覆盖远端 Release 资产）；统一在 `macos-15-intel` 宿主机调用 `scripts/build-adhoc-dmg.sh <target> release-out --with-sidecar` 交叉构建（带 `externalBin`、清走旧 bundle、`lipo` 架构与 sidecar 存在硬校验、纯 ad-hoc 重签与逐 Mach-O 无 `Authority` 检查、ASCII 文件名 `FlowRouter_<版本>_aarch64.dmg` / `FlowRouter_<版本>_x64.dmg`）；tag `vX.Y.Z` 必须与四处版本号（`package.json`、`tauri.conf.json`、`Cargo.toml`、`Cargo.lock` 的 `nezha` 项）一致，`verify-version` 会强校验。公开 Release 标题格式为 `飞流（FlowRouter）<版本> — …`（英文品牌无空格）。

**技术栈：** React 19 + TypeScript + Vite（前端） · Tauri 2 + Rust（桌面壳） · xterm.js（终端） · Shiki（语法高亮）

---

## 开发命令

```bash
pnpm dev            # 启动 Vite 开发服务器（端口 1420）
pnpm build          # tsc 类型检查 + Vite 打包
pnpm lint           # 运行 ESLint
pnpm test           # 运行 Vitest
pnpm tauri dev      # 启动完整桌面应用（自动启动开发服务器）
pnpm tauri build    # 构建生产环境桌面二进制包
```

Rust 后端位于 `src-tauri/`，修改后需重启 `tauri dev`。

### 本地带证书签名打包红线（2026-12-26 踩坑实证，必须照做）

- **`flow-tool` sidecar 必须用 `externalBin` 显式打进包 + 打包前清走旧 bundle 目录**：`src-tauri/tauri.conf.json` 的 `bundle` 默认**没有** `externalBin`。若构建时不传 `externalBin`，又复用 `src-tauri/target/release/bundle/macos/飞流.app` 旧目录，tauri-bundler 会把旧目录里残留的 `Contents/MacOS/flow-tool` 重新 codesign 塞进新包——表面时间戳和 `cmp`（安装后 vs 新包）都对得上，实际装进去的是**旧源码编出来的旧 `flow-tool`**！`install_runtime_assets` 在 App 启动时还会把这个 sidecar 原子覆盖到 `~/.nezha/bin/flow-tool`。
- **正确完整流程（每步不可省）**：
  1. `pnpm exec vite build --outDir /tmp/nezha-signed-dist --emptyOutDir`（前端产物输出到 `/tmp` 避开 `dist` 清理保护）；
  2. `TRIPLE="$(rustc -vV | awk '/^host:/{print $2}')"`，`cargo build --release --manifest-path src-tauri/Cargo.toml --bin flow-tool`，拷到 `src-tauri/binaries/flow-tool-$TRIPLE`（该目录已 gitignore）；
  3. 生成 `/tmp/feiliu-extbin.json`（只含非密配置，不含 `signingIdentity`）：`{"build":{"beforeBuildCommand":"","frontendDist":"/tmp/nezha-signed-dist"},"bundle":{"externalBin":["binaries/flow-tool"]}}`；
  4. **把旧的 `src-tauri/target/release/bundle/macos/飞流.app` 先 `mv` 到 `/tmp` 备份目录**（不用 `rm -rf`），确保 bundler 从零生成干净 `.app`；
  5. `pnpm tauri build --bundles app --config FORK-tools/tauri.signing.json --config /tmp/feiliu-extbin.json`（`--config` 按序深度合并，签名身份与 `externalBin` 同时生效）；
  6. 验签与安装前核验：对**全新签名包**跑 `codesign --verify --deep --strict`，直接运行新包内 `<bundle>/Contents/MacOS/flow-tool audit-skill --dir "$HOME/.claude/skills/flow-skill-forge"` 必须退出码 0 且 JSON `ok:true`（确认 sidecar 真实可用且为新版）；
  7. 方式 A 安装到 **`/Applications/飞流.app`**（`mv` 旧 `/Applications/飞流.app` 到 `/tmp` 独立备份 → `ditto` 新包到 `/Applications/飞流.app` → `touch` + `lsregister -f`），再次 `codesign --verify --deep --strict`、`cmp` 安装后与 bundler 签名产物的 `nezha` 和 `flow-tool`、核对 `Authority`/`TeamIdentifier`/`Identifier` 哈希与安装前一致、Finder `displayed name = 飞流`。绝不强杀运行中的进程。
- **每日 21:30 WorkBuddy 自动巡检（`飞流每日使用巡检（bug 自修 + 优化建议推微信）`）**：2026-12-26 起 prompt 已包含本节干净构建流程与「Skill 机会挖掘 → 直接做成并自测装到 `~/.claude/skills/`」专节（上限每次 1～2 个、先去重已有 100+ Skill、登记在 `~/.nezha/daily-patrol-skills.json`、必过 `flow-tool audit-skill` G0，未过审移 `/tmp` 隔离）。若改构建/品牌路径契约，同步检查该 automation prompt 是否一致。

---

## 架构设计

### 前端（`src/`）

| 文件 | 职责 |
|------|------|
| `App.tsx` | 根组件；持有所有状态（projects、tasks、buffers）及 Tauri 事件监听器 |
| `types.ts` | TypeScript 接口的权威定义——修改数据结构时优先编辑此文件 |
| `styles/index.ts` + `styles/*` | 模块化 CSS-in-JS 样式入口；按 layout / panels / task / terminal / dialogs / common 拆分（新增 CSS 文件如 `dispatcher.css` / `autonomy.css` / `collab.css` 在 `App.css` 顶部 `@import`，组件禁 inline `style={{}}`） |
| `constants/brand.ts` | 品牌显示名常量（`APP_BRAND_NAME = "飞流"`、`APP_BRAND_EN = "FlowRouter"`、`APP_BRAND_ZH = "飞流"`）；项目栏顶部品牌头 `.rail-brand-header`（`ProjectDrawer.tsx` 内，收起态仅显示方向 A 图标 `/fenliu-logo.svg`） |
| `App.css` | 仅用于暗色/亮色主题的 CSS 自定义属性 |
| `utils.ts` | UI 工具函数：路径缩短、localStorage 辅助方法 |
| `projectAvatar.ts` | 项目头像外观解析：16 色预设色板 key、自动缩写 / 配色的同屏去重、用户自定义（颜色 / emoji / 缩写）归一化；`hooks/useProjectAppearance.tsx` 在 App 根部按全量 projects 解析一次供各处 `ProjectAvatar` 读取 |
| `utils/dispatchExec.ts` + `hooks/useDispatcher.ts` | 统一入口 Dispatcher **前端执行层**（后端 `dispatcher/` 只产 `RouteDecision`）：按 `taskId` FIFO 排队与状态排空（`idle`/`awaiting_review` 可排空，`input_required` 禁写 PTY，`interrupted`+`processAlive` 禁重复 spawn，CAS 复核）、bracketed paste 发送、`resume_task` 独立 `initialPrompt` 唤醒、复用 `App.tsx` `handleSubmitTask`/`invokeResumeTask` 写 `tasks.json` 与拉起 PTY；`navigateToTask` + `userNavEpoch` 防抢焦点（手动切走/窗口隐藏/开关关闭不自动跳）、5s「返回」撤销；通过 `dispatcher_record_execution` / `dispatcher_feedback` 回报事件；Step 14 监听后端 `dispatcher:execute`（飞书预决策）调 `executor.executePrecomputedDecision`（复用同一实例队列/状态门，`channel!=="desktop"` 走 `patchChannel`/`notifyChannel` 不改桌面弹窗状态/不跳屏/不清未读），旧飞书直连 `dispatcher:execute` 仍兼容 `executePrecomputedDecision`；微信/飞书统一远程通道监听 `remote-hub:execute` 调 `executeRemotePrecomputedDecision`（透传 `ctx.remote`，`QueuedDispatchItem.remote` 保证排队项真正下发/唤醒成功才回报 `status=sent` 登记期望回复，排队/取消/无目标/分叉失败均回报 `queued`/`immediate` 不静默丢消息；`reportRemoteResult` 调 `remote_hub_execution_result`）。**挂在 `App` 根层不随项目切换卸载，草稿保留**；统一入口在右侧 `UnifiedSessionPanel`（`⌘K` 派发 `nezha:open-unified-session` 展开右栏面板并聚焦输入框，不弹模态窗；自动跳转恒开无开关；样式 `styles/unified-session.css` `us-` 前缀）；统一会话记录与空闲自动 exit 休眠见后端 `unified_session.rs` 与 `session_idle.rs` |

**组件树（简化版）：**
```
ErrorBoundary  (全局兜底)
└── App  (+ Toast 全局提示层)
    ├── CollabStatusBanner / DispatcherBanner — 协同进度与跳转撤销浮条（挂在 App 根层，不弹模态窗）
    └── ProjectPage              — 每个项目一个实例，切项目只切可见性
        ├── ProjectDrawer        — 左侧抽屉（项目切换、重命名、外观、应用设置入口）
        │   └── AppSettingsDialog — 仅保留常规/字体/快捷键/Hooks/模型路由/Claude 配置（自治开关组与手填飞书表单已从设置隐藏）
        ├── TaskPanel            — 任务列表侧边栏（纯会话列表，底部无输入框）
        ├── UnifiedSessionPanel  — `components/unified/UnifiedSessionPanel.tsx`（右侧 `unified` 面板，右栏第一个聊天 `MessageSquare` 图标「统一会话」在文件浏览器上面；输入框固定在面板底部、固定 **Enter 直接发送**（`shouldSubmitUnifiedSessionKey`，Shift+Enter 换行，不随全局 `send_shortcut` 改变；`isComposing` / `keyCode===229` 中文输入法组合态与长按 `repeat` 绝不发送）并自动聚焦（启动默认展开右栏该面板；仅当前可见项目自动聚焦），`⌘K` 展开并聚焦；上方正序记录流显示「引用原话+回复」与实时排队位置并自动滚底；`.us-quote-text`/`.us-reply-text` 支持 `user-select:text` 自由拖选，存在非空文本选区时点击卡片**不跳转**；卡片头部复制按钮优先复制选区文字、未选中则复制本条完整「问答」，普通点击卡片仍跳左侧/主区会话窗口）
        │   ├── BranchBar        — Git 分支切换 / 创建
        │   └── TaskList → TaskListItem
        ├── NewTaskView          — 任务创建视图
        │   ├── PromptEditor
        │   ├── MentionPopover
        │   ├── ImageAttachments / TextAttachments
        │   └── ComposeToolbar   — 智能体选择、图片、发送
        ├── MainTabBar           — 主区域顶部标签条（会话 / 打开的文件 / diff；见 components/main-tabs/）
        ├── RunningView          — 运行中任务头部（恢复、取消、worktree 信息）
        │   └── TerminalView     — xterm.js 封装组件
        ├── SessionView          — 会话消息查看器（JSONL 回放；正文含用户气泡与 AI `.session-prose` 全部 `user-select:text`；用户气泡与 AI 消息均有复制按钮，容器内已选中文字时只复制选中部分、否则复制该条全文，AI 侧另提供「复制本轮问答」（`formatTurnPairText` 拼接紧邻的前一条用户提问与这条回复）；右上角 `SessionManageMenu` 的「复制」子菜单支持「复制当前选中的文字」（打开时快照选区）、整段、仅我的发言/仅 AI 回复（`sessionMessagesToText` `roleFilter`）与最近 N 条）
        ├── FileViewer           — 主区域的文件内容（每个标签一个；顶部标签条由 MainTabBar 渲染）
        │   └── ImagePreviewPane — 图片/二进制预览
        ├── ShellTerminalPanel   — 嵌入式交互 Shell 终端
        ├── RightToolbar         — 右栏 5 个面板开关图标：聊天 `MessageSquare`「统一会话」（第一位，文件浏览器上面、大脑上面）、`Folder` 文件、`GitBranch` 变更、`History` 历史、`Brain` 自主与记忆（无远程入口图标；`RightPanel` 联合类型不含 `"remote"`）
        ├── RemoteBridgePanel    — `components/remote/RemoteBridgePanel.tsx`（挂载在 `AppSettingsDialog`「设置 → 远程入口」Tab 的 `.rb-settings-embed` 容器内，不在右栏）：轮询 `remote_hub_get_status` 展示微信 iLink 与飞书 WS 直连统一入口状态、白名单人数与队列统计；已配置无开关无输入框，仅在对应通道未配置时挂载 `RemoteSetupCards.tsx`（`WeChatSetupCard` / `FeishuSetupCard`）首次配置表单；不调用 `cc_bridge_*`
        └── 右侧面板（同时只有一个处于激活状态，默认展开文件浏览器）：
            ├── FileExplorer     — 文件树（点文件 = 在主区域新开一个标签；切到「文件」面板自动定位关联度最高目录并给其他关联目录打彩色数量角标，不自动打开文件顶掉会话）
            │   └── FileSearch   — 文件列表上方的「文件名 + 文件类型(多选)」两行搜索
            ├── GitChanges → GitDiffViewer     — 暂存/未暂存变更
            ├── GitHistory → GitDiffViewer     — 提交日志、提交差异查看器
            ├── CollabStatusBanner（协同总入口会话界面：**2026-12-26 12:14 起默认以 `sessionView` 模式放在主区域「会话」标签（`.projectMainStage` 内的 `.collab-session-stage`）里展示与交互**；不塞进左侧 `TaskList` 窄列表、也不放进右侧 `UnifiedSessionPanel`；铺满会话区高度（`.cl-banner-session`），上方阶段徽标 + 目标/状态 + 子 Agent 芯片（点击芯片跳该子 Agent 终端），中间 `cl-steer-thread` 对话流弹性滚动（**`sessionView` 无对话时不渲染空灰框与「先做图文」教学占位**，底部输入框 `margin-top: auto` 贴底，placeholder 精简为「对协同总入口说…」），底部固定唯一输入框 `collab-steer-input`；**`sessionView` 严禁渲染「切换协同」下拉（用户在左侧主项切换）和「手动接管」三按钮/折叠入口（`!sessionView` 硬门控）**；对话持久化在 `run.steerMessages`；`onSteer` 存在时 `steerFromUser` 驱动总控裁决下发；由 `hooks/useCollabWorkflow.ts` + `utils/collabRunner.ts` 驱动；Executor/Worker 走 `App.tsx` 既有 `handleSubmitTask`/`resumeDispatchTask` 与活 PTY `send_input` 粘贴，新建时带 `Task.collabRunId`/`collabRole`（Rust `storage::Task` 已同步字段，受 `dto_fields_match_frontend_task` 约束）；并行 worktree 跑完自动原子合入主工作区不 commit）
            └── AutonomyPanel（`components/autonomy/`）— 当前含「规则 / 记录 / 能力 / 洞察 / 审计」Tab（记录 Tab 内含活文档白名单/还原/漂移体检，洞察 Tab 展示确定性聚合指标、复盘提案采纳/忽略与脱敏导出）；能力 Tab（`CapabilityTab.tsx`）默认 G0 确定性审计（无 G1 勾选开关），本机能力显示三层归属徽标与分类标签并支持纯 chips 分类筛选；样式在 `styles/autonomy.css`（`au-*` 前缀类，无 inline `style={{}}`）；Markdown 预览统一走 `utils/markdownSafe.ts`（Marked + DOMPurify）+ `MarkdownPreviewContent`
```

> **参考资料**：`knowledge/references/agent-hooks-support.md` 记录了 Claude Code 的 hook 事件、payload 字段与配置方式，改 hook 链路前先读它。分支、签名打包与发版约定见 `README.md` 的「开发与构建」。
>
> **复用小组件**（被多处引用）：`StatusIcon` / `IconButton` / `ProjectAvatar`。
>
> **已拆出的子目录**（`src/components/<dir>/`）：`app-settings/` · `task-panel/` · `new-task/` · `file-explorer/` · `file-viewer/` · `git-diff/` · `git-view/` · `project-rail/`——这些目录里是已经从主组件拆出来的子部件，新增功能优先继续往这些子目录加，不要回灌到根目录大文件里。
>
> **顺序铁律**（都别改回「渲染期排序」）：
> - **项目栏**顺序只有一个来源 = `projects` 数组。活跃项目上浮是**事件**：出现新活跃项目或活跃时间变新时，`App` 里的 effect 调 `moveActiveProjectsToTop` 把它搬到最前并落盘；单纯结束/删除导致活跃集合缩小或时间回落不重排。用户拖拽也直接改这个数组。谁后发生谁生效，所以拖出来的顺位不会被下一帧盖回去。
> - **任务列表**里活跃档（running / idle / pending）由最近活动时间决定，`order` 在那儿不生效 —— 因此那一档不给拖（`taskDrag.canDragTaskRow`）。拖了会写盘却不生效，比不给拖更糟。活跃任务统一进「活跃」组，**不能**按 `updatedAt` 落进「今天 / 较早」；否则恢复出来的旧会话会被整组压在今天的已完成任务下面。已完成才按日期分组沉底。
> - **启动自动恢复不算新活动**：串行恢复时后端每起来一个就发 idle，若顺手把 `updatedAt` 盖成 now，后恢复的会依次顶到最前，列表和项目栏顺序都会反过来。恢复阶段用 `applyTaskStatusChange(..., { preserveActivityTime: true })` 只改状态、不碰活跃时间；用户真正输入 / 手动恢复 / 重开后释放。回归见 `test/task-status.test.ts`。
>
> **终端尺寸不能「量一次就发」**：容器布局会闪出一个窄宽度再弹回（实测切任务 156→151→156，两次 apply 只隔 76ms；过渡可持续约 200ms），每抖一次就是一次 SIGINT→SIGWINCH，Claude Code 收到就整屏重画，旧帧留在回滚区 → 同一段回复显示两三遍。所有非启动路径（含切任务、字体变化、后台挂载）的 fit 必须走 `createFitStabilizer`，确认窗口 1000ms；确认前只能用 `proposeSafeFit` 测量，不能先 `fit` 改网格；两次测量不一致要以最新尺寸继续确认，不能直接放弃。后台 `visibility:hidden` 的 RunningView 仍有 rect，禁止给它发 resize；只有前台挂载 / 字体就绪可直接发启动尺寸。回归见 `test/terminal-resize-stabilizer.test.ts`。
>
> **真正写 PTY 前还有后端统一闸门**：前端路径再多（挂载 / 字体 / 首帧直发都曾绕过前端闸门，实测 44~57ms 内 156→151→156 连续 applied），最终都必须经过 Rust `resize_pty` 的 300ms 合并——窗口内新请求替换旧请求，只有最后一个尺寸落地，落地前再与 PTY 当前尺寸去重；快速来回抖动因此一次 SIGWINCH 都不发。**与当前尺寸相同的新请求也必须取消此前排队的旧尺寸**，否则旧尺寸会在去重返回后落地；前端因此不能自行吞掉同尺寸纠正请求。任务销毁时取消未落地的尺寸（`cancel_pending_pty_resize`）。诊断日志 `~/.nezha/diagnostics/pty/<taskId>.events.log` 记录 `phase`（request / coalesced / applied / skip-same-size）与 `source`（mount / mount-raf / font / observer / reapply），回归见 `pty_resize_gate_tests`。
>
> **WebGL atlas 必须两阶段刷新**：`@xterm/addon-webgl 0.19` 的多终端共享字形图，先清完全部 atlas/model，再统一整屏重画；禁止逐个「清一个、画一个」，也不能只 clear sibling。`onChangeTextureAtlas` 与 context-loss 后的重画必须保留，否则 Claude Code 长输出会缺笔画 / 错位。整窗 rAF 合并，回归见 `test/terminal-webgl-atlas.test.ts`。

状态从 `App.tsx` 通过 props 向下传递；异步更新通过 Tauri 通道/事件向上传递：
- **agent 任务输出** — 通过 `tauri::ipc::Channel<String>`（前端 `new Channel<string>()`）由 `run_task` / `resume_task` 的 `onOutput` 参数传入，绕过事件总线的全局广播，直投 `useTerminalManager` 的批量写入流程
- `task-status` — `{ task_id, status }` 任务生命周期状态变更
- `task-session` — `{ task_id, session_id, session_path }` 会话发现
- `shell-output` — `{ shell_id, data }` 嵌入式 Shell 的 PTY 字节流（仍走 emit 事件）

### 后端（`src-tauri/src/`）

`lib.rs` 是精简的入口点，负责注册所有模块和 Tauri 命令处理列表。业务逻辑拆分到各专职模块（下表命令仅为**代表入口**，完整清单以 `lib.rs::invoke_handler!` 为准）：

| 模块 | 职责 |
|--------|---------------|
| `pty.rs` | 任务 / Shell 的 PTY 创建/读写、生命周期（`run_task` / `resume_task` / `cancel_task` / `complete_task` / `send_input` / `resize_pty` / `open_shell` / `kill_shell` / `reset_task_process` / `get_active_task_ids`）；可选 `model_id`（基础 `ModelProfile.id`）经 `model_provider` 解析后传 `--model`（含 `oneM` 的 `[1m]`）与策略子代理 `CLAUDE_CODE_SUBAGENT_MODEL` 进程 env；`resume_task` 独立可选 `initial_prompt` 作为位置 prompt 追加到 `--resume` 后（旧 `_prompt` 参数不使用、不动，手动恢复行为不变）；Claude 任务启动/恢复前经 `capability::bindings` 按需追加可选参数 `--mcp-config`（默认不加 `--strict-mcp-config`）、task 级 `--plugin-dir`（父目录布局）与含工具子集 `permissions.deny` 的 per-task `--settings`（仅追加可选 CLI 参数，不改输出/尺寸/退出逻辑） |
| `session.rs` | Claude 的会话文件监听；终端输出兜底提取；`read_session_messages` / `export_session_markdown`；`extract_task_facts`（流式抽取任务事实供 telemetry / worklog / SessionCard） |
| `storage.rs` | 基于文件的持久化（`load_projects` / `save_projects` / `load_project_tasks` / `save_project_tasks`） |
| `fs.rs` | 文件系统命令（`read_dir_entries` / `read_file_content` / `read_image_preview` / `write_file_content` / `create_file` / `create_directory` / `delete_path` / `list_project_files` / `search_project_files` / `open_in_system_file_manager`），gitignore 标灰走进程内 `ignore` crate 匹配 |
| `fs_watcher.rs` | 文件树的 fs 事件监听（`watch_dir` / `unwatch_dir`）：按「项目根 + 可见展开目录」挂**非递归** watch，防抖合并后按目录 emit `fs-changed`；watcher 不可用时前端回退固定间隔轮询。**禁止改成对项目根递归 watch**——Linux inotify 会给 node_modules 数万子目录各挂一个 watch 撞 `max_user_watches` 上限 |
| `git.rs` | Git 集成：状态 / 分支 / 日志 / 差异 / 暂存 / 单文件回滚 / 推送 / 拉取，以及 worktree 系列（`create_task_worktree` / `merge_task_worktree` / `remove_task_worktree` / `worktree_diff_stats`）。**没有提交与「回滚全部变更」命令**——UI 侧已移除 |
| `analytics.rs` | 解析会话 JSONL 获取 token / 工具调用指标（`read_session_metrics`，供 RunningView 轮询） |
| `config.rs` | 智能体本地配置文件读写（`read_agent_config_file` / `write_agent_config_file` / `get_agent_config_file_path`），供应用设置里的「智能体配置」用。**项目级 `.nezha/config.toml` 已废弃** |
| `app_settings.rs` | 应用级智能体路径、版本、UI 偏好与遥测开关（`load_app_settings` / `save_agent_paths` / `save_send_shortcut` / `save_shift_enter_newline` / `save_claude_force_default_tui` / `save_terminal_scrollback` / `save_terminal_copy_on_select` / `save_autonomy_settings`（白名单 patch 读改写保存） / `detect_agent_paths` / `detect_agent_versions_for_settings` / `get_system_fonts`） |
| `hooks.rs` + `nezha-hook.mjs` | Claude Code 的 hook 集成（能力探测、`--settings` 注入、`claude_global_hooks` 开关控制全局 `_nezha_managed` 注入/卸载、`regenerate_claude_settings`；订阅 8 事件含 `PreToolUse`/`SessionEnd`）。全局注入/卸载清理时除 `_nezha_managed` 外一并剔除「无 marker、键仅 `hooks`/可选空或 `*` `matcher`、`hooks` 内单个 `command` 且命令精确为当前或 `.nezha/hooks/nezha-hook.mjs` 的 `node "<script>"`」的旧版无标记重复组（自定义超时/自定义 matcher/其它工具脚本一律不动；关闭全局注入 `uninject` 时按 `.nezha/hooks/nezha-hook.mjs` 后缀匹配清理）；`ensure_installed` 后台顺带调用 `storage::cleanup_stale_atomic_tmp_files` 回收 `~/.nezha/hooks` 与 `~/.nezha/autonomy/inject-index` 中超过 24h 的 `.原子文件名.<pid>-<nanos>.tmp` 崩溃孤儿（严格文件名格式 + 普通文件 + 超龄三重过滤，绝不碰正在写的临时文件）。mjs 非 `PreToolUse` 事件先抢 `wx` 独占锁去重双通道（`EEXIST` 静默退出，其他锁 IO 错误降级只写事件不输出 stdout），`PreToolUse` 在 `NEZHA_SMART_PERM=1` 且 `NEZHA_TASK_ID`/`NEZHA_EVENT_DIR` 齐时独立输出 `permissionDecision`（`allow`/`ask`/`none` 纯函数 `decidePreToolPermission`，不受 `wx` 锁输赢影响，仅事件落盘按 `tool_use_id` 去重），`UserPromptSubmit` 按 `cwd` 最长前缀匹配项目索引打分 + `inject-state.json` 最近 20 hash 去重后输出单行 `additionalContext` 并写 `inject-log.jsonl`；`NEZHA_DATA_DIR` 仅供测试隔离数据根 |
| `event_watcher.rs` | 监听 `~/.nezha/events/<taskId>/`，对 `events.jsonl` 与 `inject-log.jsonl` **各自独立 byte offset** 增量消费（目录无 `events.jsonl` 也不跳过）：前者驱动 `task-status`/会话/遥测，后者转写 `rule.injected` 并累加规则 `stats.hits`；`SessionEnd` 旁路入队 worklog 不改状态映射 |
| `dispatcher/` | 统一入口 Dispatcher **纯决策层**（`types` / `explicit` 显式指令 / `sticky` 5 分钟短跟进 / `index` SessionCard 与召回 / `router` LLM 路由 + `--json-schema` / `policy` 置信门控与状态映射 / `audit` `recent.json` 与 `routing.*` 事件）。**只产出 `RouteDecision` 绝不执行 PTY 动作、绝不写 `tasks.json`**；执行由前端 `useDispatcher` 复用手动路径（见 `docs/dispatcher-prd.md` §8）。**默认新建规则（2026-12-25 用户拍板「路由不到合适会话就默认新建」，覆盖旧「低置信弹确认」）**：`policy::apply_default_new_fallback` 把 `low_confidence`（含 LLM `clarify`）、`router_error`（路由超时/异常）、`target_missing` 统一转为 `create_new` 且 `auto_execute=true`；`gate_new` 不再因 `confidence < 0.85` 拦截新建（新建不污染旧会话）。新建项目顺序：`explicit @项目` > LLM 明确已知项目（fallback 转换时仅采纳已信任项）> `context_project_id`（入口 hint）> `default_project_id`（`mod.rs` 预计算：已信任优先、`last_opened_at` 降序、`id` 字典序确定性兜底），仅已知项目为空才 `project_unresolved`。**保留不自动执行硬门**：`empty_prompt`、`target_input_required`、`process_alive`、`fork_confirm`、`untrusted_dir`（及空列表时的 `project_unresolved`），这些仍 `auto_execute=false`（`clarify` 动作恒 false）。命令 `dispatcher_decide` / `dispatcher_recent` / `dispatcher_feedback` / `dispatcher_record_execution` |
| `unified_session.rs` + `session_idle.rs` | **统一会话记录与空闲自动休眠**（详见 `docs/dispatcher-prd.md` FR-3b / FR-16 后条款、`docs/状态机.md`）：`unified_session.rs` 把统一入口派发活动（queued/delivered/waiting_reply/auto_collab，按 `requestId` 幂等）写入 `~/.nezha/unified-session/records.json`（0600、上限 200 条），并在 `event_watcher` 的 `Stop` 输出安静落 `awaiting_review` 后用 `extract_task_facts` 把「原始用户话 + 最终回复」回填给最早匹配待回复记录（FIFO 严格配对；**只展示统一入口产生的对话**——用户直接在左侧/终端输入的轮次不再新建 `source=terminal` 记录，`prune_terminal_records` 在读取时过滤并在写盘时清理旧存量；历史占位标题 `会话 <纯数字ID>` 在读取/写盘时按任务名/需求摘要 + 项目名自愈回填并落盘；统一入口远程 `remote-hub` 执行同样经 `DispatchExecutor` 写 `source="unified"` 记录故正常保留），变更广播 `unified-session:changed`；命令 `unified_session_list_records` / `unified_session_record_activity`。`session_idle.rs` 默认 15s 扫描：仅 `claude` 未删任务连续 `idle`/`awaiting_review` 满 30 分钟（忙碌/`input_required` 重置计时、写前二次核对状态、5min 冷却）→ 向 PTY 写 `/exit`+`\r` 优雅退出，由既有 `finalize_task_exit` 置 `done`，后续 Dispatcher 自动 `resume_task` 恢复（`done` 有 session id 时队列项也不丢弃，自动唤醒续发队首） |
| `remote_hub.rs`（微信/飞书唯一汇合点） | 微信与飞书统一远程入口中枢（详见 `docs/dispatcher-prd.md` §9.0）：`handle_incoming` 先判严格纯文字审批意图（仅对当前聊天 `permPushes` 绑定且屏幕尾帧确有权限框的 `permission_prompt` 写 PTY，否则回执明确「未写入任何终端」；提问绝不写菜单），再处理 `/help`/`/status`/`/project`（默认项目）与按 `(channel, chatKey)` 隔离的 `pending_clarifies`（10 分钟 TTL，携带暂存 `imagePaths` 防丢图），其余经 `dispatcher_decide`（携带 `channel` 进遥测）后 emit `remote-hub:execute` 给前端 `DispatchExecutor`；`remote_hub_execution_result` 仅在 `sent`（真正下发/唤醒成功）时登记 `PendingReply`（`queued` 只发位置回执不登记），`on_task_turn_completed` 在 `Stop` 优先用 Hook `transcript_path` 提取 `final_assistant_text` 按 taskId FIFO 发回原渠道；超时治理按 `last_activity_at.unwrap_or(created_at)` 算无活动时长 `idle_age`（`UserPromptSubmit`/`PostToolUse` 60s 节流刷新，预检零写盘）：对仍活跃（`running`/`pending`/`input_required`/`awaiting_review`）任务 `idle_age` 满 15min 不删期望（`running` 只提醒一次，回复在途/等审批安静保留；启动 60s 宽限期内不做孤儿清理）；`idle_age` 超 2h 或距 `created_at` 绝对时长超 6h 任一命中一律清理。`on_task_input_required` 向近 30min 活跃 peers 推送提示（10min 去重；`permission_prompt` 标为敏感权限审批指引，`elicitation_dialog` 推桌面选择提示不附审批词）。全部状态 0600 落 `~/.nezha/remote-hub/`，命令 `remote_hub_get_status` / `remote_hub_execution_result` |
| `flow_tool.rs` + `src/bin/flow_tool.rs`（内置工具 CLI 与会话内自造 Skill 底座） | 独立可执行二进制 `flow-tool`（Cargo bin 名 `flow-tool`，已在 `Cargo.toml` 显式声明两个 `[[bin]]` 且设 `default-run = "nezha"` 防 sidecar 抢占主程序（Rust 品牌护栏测试已锁），thin main 调 `nezha_lib::flow_tool::run_from_env()`，库模块 `pub mod flow_tool` 内部直调各 `pub(crate)` 发送与 G0 扫描函数，进程内自建 current_thread Tokio runtime，**不依赖 Tauri AppHandle、可直接独立运行**）。子命令：① `send-file --path ... [--channel wechat|feishu|both] [--to auto|origin|self|wechat:<id>|feishu:<chatId>|open_id:<ou>]`（发本人/原路默认：利用 `remote_hub` 登记的 `task-origins.json` 按 `NEZHA_TASK_ID` 查来源聊天原路回传；非本人 `External` 目标未加 `--confirm-external` 退出码 2 拒绝；**敏感文件拦截 `sensitive_send_reason`** 在 canonicalize 解析软链接后拒发 `.ssh`/`.aws`/`.kube`/`.env*`/`*.pem`/`*.key`/`*.p12`/`~/.nezha/channels`/Claude settings 等；逐渠道顺序发防限流并写 `~/.nezha/flow-tool-audit.jsonl` 审计）；② `audit-skill --dir ...`（检查 `SKILL.md` 并跑 `capability::audit::scan_dir_g0`，`hardReject` 返回 `verdict=reject` 退出码 1）。`install_runtime_assets`（App setup 内 `std::thread::spawn` 纯同步文件操作，无 Tokio panic 风险）把 sidecar `Contents/MacOS/flow-tool` 原子拷到 `~/.nezha/bin/flow-tool`（先写 tmp 再 rename 保留签名与旧进程 inode），写内置 Logo 固定副本 `~/.nezha/assets/flow-logo.png`（`include_bytes!("../icons/icon.png")` 随版本自动更新），并把两个内置 Skill 同步到 `~/.claude/skills/flow-remote-send` 与 `~/.claude/skills/flow-skill-forge`（**只在目录不存在或含 `.flow-router-managed` marker 时写入，绝不覆盖用户同名目录**）。P1 会话内自造 Skill 依托 **Claude Code 原生个人 Skills 目录 `~/.claude/skills/` 自动发现与 description 触发**：`flow-skill-forge` 教 Claude 写标准 `SKILL.md`+`scripts/` → 临时目录自测 → `flow-tool audit-skill` G0 自检 → 本轮当场用脚本办完真实任务；后续跨会话复用由原生 Skills 机制加载。打包 sidecar 需构建前 `cargo build --release --bin flow-tool` 拷为 `src-tauri/binaries/flow-tool-<host-triple>`（目录已 gitignore），并在 merge config 里传 `"bundle":{"externalBin":["binaries/flow-tool"]}`；未带 externalBin 的构建启动时自动跳过释放不报错 |
| `wechat/`（微信原生 iLink 直连） | `src-tauri/src/wechat/`（`mod.rs` + `crypto.rs`）：原生 iLink 长轮询 `getupdates`（Bearer token 仅发官方 `*.weixin.qq.com` 且 `redirect::none`，游标 `syncBuf`/`contextTokens`/去重 0600 落 `~/.nezha/channels/wechat/state.json`）+ `sendmessage` 按 ≤2800 字分片回发；图片 CDN 下载后纯 Rust AES-128-ECB PKCS#7 解密（FIPS-197 向量单测，零新增 Cargo 依赖）落盘交 `remote_hub`；`allowedUserIds` 非空 fail-closed 过滤发送者；连续 4 次非超时失败才标 error。`media.rs` 负责**媒体出站**（图片 `image_item`/视频 `video_item`/文件 `file_item`：`ilink/bot/getuploadurl` 预签名 → AES-128-ECB+PKCS#7 加密（`crypto.rs` 双向加解密）→ 密文 POST 微信官方 CDN（仅允许 `https://*.weixin.qq.com` / `.wechat.com` 且禁重定向）→ 响应头 `x-encrypted-param` 回填 `media{encrypt_query_param, aes_key: base64(hex), encrypt_type:1}`；纯 Rust MD5 填 `rawfilemd5`；**`sendmessage` 绝不自动重试，`ret=-2` 限流直接报错**）；`init_wechat` 启动时按 `config.json`（camelCase）自启，`RunEvent::Exit` `stop_wechat_loop`；首次配置命令 `wechat_save_config`（校验官方域名、0600 写盘并热重启轮询，白名单为空时开启 10min TOFU 窗口：首条消息自动把发送者写入 `allowedUserIds` 并消费一次窗口）与 `wechat_import_from_cc_connect`（只读解析 `~/.cc-connect/config.toml` 第一个 weixin token + 游标/context_tokens 导入，优先用已知 contextTokens keys 预填白名单，**绝不修改 cc-connect 文件**，返回防双跑 warning，错误不回显 TOML 原文） |
| `cc_bridge.rs`（历史方案代码保留，界面不再调用） | 原「本地 `cc-connect` 桥 → 飞书」方案代码与三个命令仍保留在 `lib.rs` 兼容注册，但设置内 `RemoteBridgePanel` 已完全不调用它，默认不再使用；本机 `cc-connect` 的 `claude-weixin` 项目已迁移移除，cc-connect 仅保留其余 6 个飞书 bot 与 `claude-cron` 定时任务（详见 `docs/dispatcher-prd.md` §9.0A）。 |
| `feishu/`（原生 WS 复用，`unifiedHubMode` 接 `remote_hub`） | 飞书 WebSocket 长连接 Adapter（Step 14 起）：官方 `pbbp2` protobuf wire、endpoint 握手、单写者/立即 ACK/ping-pong/分片合并/断线退避重连、`message_id` 持久去重与离线 60s 跳过。`FeishuConfig` 为 serde **camelCase**（`appId`/`appSecret`/`domain`/`enabled`/`allowAllUsersInDm`/`allowedUserOpenIds`/`allowedChatIds`/`unifiedHubMode`），0600 存 `~/.nezha/channels/feishu/config.json`。当 `unifiedHubMode=true` 时入站直接转 `remote_hub::handle_feishu_inbound`（含 `image_key` 资源下载），回发走纯文本 `send_text_message`（**不弹按钮卡、不需要 `card.action.trigger` 回调订阅**）；为 false 时保留旧 `/bind` 与卡片逻辑兼容旧测试。媒体出站由 `media.rs` 负责：`/im/v1/images`（multipart 手写构建免额外依赖，`image_type=message`）+ `msg_type="image"`，文件走 `/im/v1/files` + `msg_type="file"`，纯 JSON/原生媒体消息**无需卡片回调**，支持 `chat_id`/`open_id` 接收类型、token 失效自动刷新，权限不足给中文补 scope 指引（实测当前应用上传图片权限已具备）；`feishu_save_config` 入参支持可选 `unifiedHubMode`（`None` 沿用原值），`allowedUserOpenIds` 为空时开启 10min TOFU 本人绑定窗口：窗口内首条 `p2p` 单聊在 `check_sender_allowed` 前原子消费窗口并把 `sender_open_id` 写入白名单 0600 保存并更新 `rt.config_cache`，之后 fail-closed 只认本人（全程不持 `rt` 锁调 remote_hub，杜绝锁顺序交叉）。`init` 在 `enabled=true` 时自动连接，`RunEvent::Exit` 调 `shutdown()` 并更新离线时间戳；**启动后台 supervisor 必须用 `tauri::async_runtime::spawn`（`spawn_supervisor`），绝不能在 `start_connection_inner` 里裸 `tokio::spawn`**——`feishu::init` 由 Tauri `setup` 同步主线程（无 Tokio context）调用，裸 `tokio::spawn` 会 panic `there is no reactor running` 导致 App 启动即 SIGABRT（2026-12-25 事故教训，已加无 runtime 上下文测试锁定）；**App `⌘Q` 完全退出期间不响应、重开自动恢复**。 |
| `collab/` + `worktree_sync.rs` | 多模型协同后端（**预算不限**：`check_budget_window` 恒返回 `None` 不再因时间/token/成本预算暂停，`maxDurationMinutes` 仅兼容旧 JSON 默认 0），防卡死用 `collab_task_progress_signals` 返回会话 JSONL 字节/mtime 供前端看门狗判断实质变化（连续 15 分钟零变化**先自动轻推自愈最多 2 次、累计约 45 分钟仍零进展才进 `需要确认` 暂停并推送**，不杀进程；前端另看 token/状态变化并每 1.5s 仅内存刷新心跳）；Planner/Reviewer 单次 `$1.5` + 300s 防挂死响应超时（`HEADLESS_PLAN_REVIEW_TIMEOUT_SECS`）；Planner→Executor→交叉 Reviewer，**默认开启 + 自然语言意图优先**：前端 `utils/nlIntent.ts` 解析模型指定/协同意图/「提交」短指令，`DispatchExecutor` 优先按指定模型执行或自动调 `autoCollab` 直接 `startFromConfirm` 启动 runner 不弹确认卡；自然语言「提交」由 `useDispatcher` 拦截走 `worktree_commit_and_merge`）：`planner`/`reviewer` 经 `run_headless_assist` 只读无工具 headless 执行（Reviewer 只收原文/验收标准/计划/git diff/命令与错误事实，交叉模型 `resolve_profile_for_role`）；`policy` 并行规则改为难度未知或 ≥3 且 Planner 独立子任务 ≥2 系统判定；`worktree_sync.rs` 用 `git add -N` + `git diff --binary` + `git apply --check`/`git apply`（全有或全无、不动 HEAD 不 commit、reverse check 幂等）自动合入工作区，用户说「提交」才 `git add -A` + AI message `git commit -F` 并只清理与新 HEAD 内容完全一致的 worktree。Executor 真实任务由前端 `useCollabWorkflow` 执行，不在后端建 PTY |
| `model_provider.rs` | 按任务选模型与 CC Switch 对接（`ModelProfile`/`ModelPolicy` 存 `~/.nezha/models.json`；`model_cli_arg` 按 `oneM` 拼 `[1m]` 后缀；手动 + `settings.json` env 白名单 + `live-state.json` `stack.keys` 与 `sqlite3 -readonly -json`（SQL `json_extract` 只取 `stackModels`/`apiFormat`，不拉整段 meta）导入聚合候选；本地代理 TCP 健康探测；命令 `models_get_state` / `models_save` / `models_add_manual` / `models_remove_manual` / `models_probe_model`）。绝不读 token/`settings_config`，绝不改 `~/.claude/settings.json` |
| `agent_assist.rs` | 智能体辅助调用：headless 命令生成任务名、commit message、会话压缩；通用 `run_headless_assist`（可选 `--model`、`--json-schema` → `structured_output` 解析降级、`--max-budget-usd`），命名/压缩默认取 `fast` 档 |
| `autonomy/` | 自主能力与自我迭代后端（详见 `docs/autonomy-architecture.md`）：`store`（0700/0600 权限、原子 JSON/文本写、sha256/hash16、截断、id 校验）；`jobs`（只对 `pending`/`running` 在途去重 + `rerunRequested` 补跑、退避重试、重启恢复、单消费者线程 + handler 注册表）；`worklog`（游标 dirty 判定、极简短路不调模型、`errorIndex` 防幻觉 schema + 降级解析、`history` 备份与 `index.jsonl` upsert、退出/Stop 空闲防抖/`SessionEnd` 触发）；`error_sig`（`es_<sha256:16>` 错误指纹 + 已知踩坑摘要）；`categories`（13 个标准分类 slug 校验、中英关键词归类、项目技术栈探测与能力分类推断）；`rules`（三层作用域 `global` / `project` / `category`——分类规则平铺存 `rules/category-<slug>.json` 与 `project_id=None`，自动归类与自动激活，≥2 项目复现带修复错误指纹自动升级为分类踩坑，注入话术过滤、Jaccard 合并、30 天抑制、版本历史/回滚）；`claude_md_sync`（纯 `@指针` 跳过与手改 hash 冲突两条护栏 + 以磁盘实际区块 ruleId 判定 `nativeSynced` 严格互斥；常驻区块只写 project scope）；`inject`（≤20KB 项目/全局/`cat-<slug>.json` 分类索引构建与紧凑原子写，`nativeSynced` 排除，hook 合并当轮命中分类索引按 id 去重，权重 `project 1.1 > 当轮命中 category 1.0 > global 0.8`）；`docs`（活文档白名单硬禁改校验、路径/脚本/显式指令确定性触发、模型 `oldString` 唯一匹配与非重叠批量校验、改前备份与一键还原、drift 体检与 `doc_update` 作业） |
| `telemetry/` | 全系统结构化事件日志与需求挖掘底座（`emit` 仅读内存开关 + `try_send` 零磁盘 I/O，后台 mpsc 写线程做日切 / 20MB 轮转 / 保留期清理与 flush；脱敏、单事件 ≤8KB 截断、幂等日聚合 `rollups`；`insights`（Step 12 流式原始事件确定性聚合 `telemetry_get_insights`、只喂聚合摘要的 `telemetry_run_review` 复盘候选、提案采纳/忽略状态与 `action-backlog`、JSONL/MD 导出、每周复盘节流）；规范见 `docs/observability-log.md`） |
| `capability/` | 能力与 Skill/MCP 自给闭环（与 `src-tauri/capabilities/` Tauri ACL 目录无关；详见 `docs/autonomy-architecture.md` §6）：`catalog` 本机 Skill/MCP/插件扫描（只读 env 键名、不落 token 值，URL 去 query/userinfo）与注册表；`g0_rules` + `audit` G0 静态规则（脚本/Markdown B4 降权与安全警示语境识别、凭据+外发组合等硬拒绝、package.json 生命周期钩子、二进制/零宽字符检测）与 G1 headless Reviewer（`reviewer` 档 `--json-schema`，G0 `reject` 短路不调，失败 `unreviewed` 外部来源最高 `needs-confirmation`）；`discover` 免费外部源（GitHub/MCP Registry/npm/marketplace）检索缓存；`sandbox` G2 临时 HOME/环境白名单隔离试跑（非内核隔离）；`install` 包落盘/回滚/卸载/升级（不跑 install/postinstall 脚本；npm stdio MCP 先拉精确 tarball 审真实源码，运行与 G2 用锁定精确版本 `pkg@ver` 防漂移，G2 区分冷下载超时（降 G3 确认）与协议损坏（reject））；`generate` AI 生成 Skill（**免确认自动安装加载**：默认 G0 审计 + 含脚本强制白名单 testCommand 沙箱自测通过/纯文档审计干净后，直接内部调 `commit_pending_install` 落盘为 `available` 受管包参与自动挂载，返回带 `installedEntry` 的卡不弹确认框；门禁不过自动清暂存报错）；`bindings` 任务级按需挂载（`--mcp-config` 默认不加 `--strict-mcp-config` 且后随 `--settings` 截止可变参数、父目录布局 task 级 `--plugin-dir`、task 专属 `--settings`）。落盘统一在 `~/.nezha/capability/` |
| `platform/` | 平台相关辅助（macOS 全屏退出、Windows hook 兼容等） |

核心结构体：`TaskManager` 由 Tauri 托管状态持有，内部使用 `parking_lot::Mutex` 管理 PTY 主端、写入器、子进程句柄、会话映射及已认领的会话路径。

**权限模式 → CLI 标志映射：**

| 模式 | Claude Code (`build_claude_cmd`) |
|------|----------------------------------|
| `ask` | `--permission-mode default`（`NEZHA_SMART_PERM=0`，每次询问全走原生权限弹窗） |
| `auto_edit` | `--permission-mode acceptEdits`（`NEZHA_SMART_PERM=0`） |
| `full_access`（界面标签「完全授权」） | **`--permission-mode bypassPermissions` + `NEZHA_SMART_PERM=1`**（原生完全授权零弹窗，同时 PreToolUse Hook 仍生效把 `rm` 改去废纸篓；已实测 bypassPermissions 下 hook `updatedInput` 正常执行；不传 `--dangerously-skip-permissions` 旗标） |

**完全授权门禁（2026-12-25 二次拍板：Claude Code 启动用完全授权无需确认模式，删文件自动入废纸篓不批，其他所有操作全部直接执行不弹窗）**：
- 由 默认权限档位 `full_access`（界面标签「完全授权」，UI 新建/协同/统一入口默认均为 `full_access`）启动与 `--resume` 都带 `--permission-mode bypassPermissions`。`PreToolUse` Hook（`nezha-hook.mjs` `decidePreToolPermission`）在 `NEZHA_SMART_PERM === "1"` 时做**纯函数权限决策**并写 `stdout` `hookSpecificOutput`（**绝不输出 `ask`**，bypassPermissions 下 Hook 仍执行并应用 `updatedInput`）：
  - **`rm` 删文件自动去废纸篓（`allow` + `updatedInput`）**：用带引号/heredoc/重定向/`$( )`/反引号感知的 shell 词法器 `rewriteRmToTrash` 把简单命令段开头的真实 `rm`（含 `sudo rm`、`/bin/rm`；支持 `-rf` 等 flag 与 `--`）改写为 `python3 ~/.nezha/hooks/nezha-trash.py <原参数>`；`nezha-trash.py`（由 `hooks.rs` 随 `nezha-hook.mjs` 一并写入并 0755）把目标原子移入 **`~/.Trash`**（macOS 废纸篓可找回；同名加时间戳序号绝不覆盖；不存在按 `rm -f` 语义跳过成功；拒绝 `/`、`$HOME`、`/System` 等保护根目录且绝不回退 rm；软链接只移链接本身；写 `~/.nezha/trash-audit.jsonl` 0600 审计）。引号字符串、`grep "rm -rf"`、heredoc 正文里的 `rm` 文本一律不改。
  - **其他一切非交互工具自动 `allow`（零弹窗）**：Bash 非 rm 命令、`Write`/`Edit`、MCP `mcp__*` 及未来工具全部直接 `allow`。
  - **不干预（`none`）**：仅交互提问 `AskUserQuestion`、计划确认 `ExitPlanMode`/`EnterPlanMode`（保留原生交互，非权限审批），以及 `NEZHA_SMART_PERM != "1"` 或非 `NEZHA_TASK_ID`/`NEZHA_EVENT_DIR` 的非飞流进程。
  - **并发一致性**：PreToolUse 决策为无状态纯函数，**不依赖 `wx` 去重锁输赢**——每个 hook 进程独立输出相同决策（仅 `events.jsonl` 落盘按 `tool_use_id` 去重）。
- 远程 `remote_hub` 防御性审批护栏（主要兜底非智能放权会话或特殊原生规则触发的弹窗）：`attention_kind` 持久化到 `state.json` 的 `attentionKinds`，**查不到记录返回 `"unknown"` fail-closed 绝不写审批键**（提问菜单重启后也不会被当成权限框）；远程「允许/全部允许/拒绝」关键词收紧为明确审批动词（`允许`/`全部允许`/`批准`/`拒绝` 等，不含裸「好/是/可以/n/no/取消」），只对**当前 `(channel, chatKey)` 收到过 `permPushes` 推送、且后端 PTY 32KB 尾帧（`pty.rs` `recent_pty_tail_text` 去 ANSI 压缩）确认权限弹窗仍在屏幕上**的任务写键（`Deny` 写 ESC 兼容多项菜单并回执如实说明取消操作，4 秒后触发快速对账）；无已验证弹窗时明确回复「未写入任何终端」不静默吞消息。每 20 秒 `reconcile_stale_input_required_pass` 对账清理由 ESC 中断（不发 Stop Hook）产生的僵尸 `input_required`（复位 `awaiting_review` 或死进程的 `interrupted` 以便 `--resume` 唤醒），并同步结算孤儿 `pendingReplies`、关闭统一会话未完成卡片（超时/失败路径同样关闭卡片）。

---

## 数据模型

```typescript
// 任务状态（TaskStatus）：
//   pending | idle | running | input_required | awaiting_review
//   | interrupted | done | failed | cancelled
// 典型生命周期：pending → idle → running ↔ input_required
//   running → awaiting_review → idle；进程退出 → done | failed | cancelled
// 中断统一为 interrupted，processAlive 区分「重连」与「恢复」。详见 docs/状态机.md。

interface Task {
  id: string;
  projectId: string;
  name?: string;
  prompt: string;
  agent: "claude" | "shell";
  permissionMode: "ask" | "auto_edit" | "full_access";
  status: TaskStatus;
  createdAt: number;
  updatedAt?: number;        // 状态最近变更时间戳；任务列表按此排序，缺省回落 createdAt
  attentionRequestedAt?: number;
  starred?: boolean;
  failureReason?: string;
  processAlive?: boolean;    // interrupted 时区分重连（true）与恢复（false）
  claudeSessionId?: string;
  claudeSessionPath?: string;

  // Worktree 集成（一任务一分支一 worktree）
  worktreePath?: string;
  worktreeBranch?: string;
  baseBranch?: string;
  worktreeDiscarded?: boolean;
  // Diff 统计（worktree 相对 baseBranch）
  additions?: number;
  deletions?: number;
}
```

**持久化存储（基于文件，非 localStorage）：**
- `~/.nezha/projects.json` — Project[]
- `~/.nezha/projects/<projectId>/tasks.json` — Task[]（每个项目独立一个文件）
- 主题及 UI 偏好存储于 localStorage

> 修改 Task 数据结构时，**必须同步更新 `types.ts`（TypeScript）和 `storage.rs` 中的 `Task` 结构体（Rust）**——否则新字段在序列化时会被静默丢弃。

---

## 项目配置

**项目级 `.nezha/config.toml` 已移除**：默认智能体、默认权限模式、提示词前缀、提交信息提示词与超时这些字段的消费方都已随对应 UI 一起删掉，`init_project_config` / `read_project_config` / `write_project_config` 三个命令也不复存在。旧项目里遗留的 config.toml 不再被读取，可以直接删。

智能体版本号与路径统一由应用级 `app_settings`（`~/.nezha/settings.json` + 带缓存的全局探测）管理；hook 能力判断（`hooks::usable_for`）一律走全局探测。

附加到任务的图片会保存至 `.nezha/attachments/<taskId>/`，其路径会被追加到提示词末尾，以便智能体通过文件工具读取。任务完成后附件会被自动清理。

---

## 开发规范

### 样式

- 所有样式统一放在 `src/styles/` 目录下，并通过 `src/styles/index.ts` 聚合导出。新样式优先按已有模块（`layout` / `panels` / `task` / `terminal` / `dialogs` / `common` / `git-diff` / `skill-hub` / `timeline` / `font` / `rail-drag`）归档，不要创建独立的业务 `.css` 文件。
- **新增 / 修改组件时禁止使用 `style={{}}` 行内样式**。动态条件（disabled / hover / active）用 `className` + `data-*` 属性 + CSS 选择器表达，不要 fallback 成 inline。存量 inline style（如 `GitChanges.tsx`、`FileExplorer.tsx`）属于已知技术债，**修该文件时也要一并迁出**，不要复制现有 inline 风格。
- 主题变量（颜色、间距）是 `App.css` / `themes.css` 中的 CSS 自定义属性，在 `styles/*` 中通过 `var(--name)` 引用，不要 hardcode 颜色值。

### 状态管理

- 不引入外部状态库。跨项目/跨面板的核心状态主要存活在 `App.tsx` 中并通过 props 向下传递；组件内部的短生命周期 UI 状态保留在各自组件内。
- Tauri 事件（`listen()`）驱动异步状态更新——后端的状态变更通过此机制到达前端。
- 任何数据变更后，立即通过 Tauri 的 `save_projects` / `save_project_tasks` 命令持久化到磁盘。

### Rust

- Tauri 命令按模块文件组织（`pty.rs`、`git.rs` 等）。新增命令须在 `lib.rs` 的 `invoke_handler!` 列表中注册。
- `TaskManager` 由 Tauri 托管，内部主要使用 `parking_lot::Mutex`——保持锁的作用域尽可能短，避免阻塞异步运行时。
- 优先使用 `tauri::Emitter` 向前端推送事件，而非从命令中返回大体积数据。
- 所有重型/阻塞操作必须使用 `tokio::task::spawn_blocking` 或 `tokio::spawn`——绝不阻塞 Tauri 主线程。

---

## 已知技术债务与防劣化规则

> 以下规则来源于 2026-04 全项目审计中发现的已有问题，新增代码**必须遵守**，存量代码逐步修复。

### 前端性能

- **组件必须控制渲染范围**——列表行组件已经开始使用 memo 化（如 `TaskListItem`），但 `ProjectPage` 等接收大量 props 且可能不可见的组件仍应继续收敛渲染范围。
- **高频事件回调中避免 `setState`**——`useTerminalManager` 已使用 buffer/ref + RAF 批量写入降低 PTY 输出带来的重渲染；agent 输出走 `tauri::ipc::Channel`（绕开事件总线全局广播）直投 hook 内的批量管道。新增类似通路时继续沿用 Channel + RAF 批量的策略，不要在每条输出回调中直接触发全局状态更新。
- **`persistProjectTasks` 必须防抖**——当前每次状态变更都立即调用 `invoke("save_project_tasks")`，高频场景下造成冗余磁盘 I/O。应对同一 projectId 的连续写入做 300-500ms 防抖。
- **长列表必须虚拟化**——SessionView（会话消息）、GitChanges（文件列表）在数据量大时（5000+ 消息、1000+ 文件变更）会因 DOM 节点过多导致滚动卡顿。新增类似列表时必须考虑虚拟滚动。
- **`marked()` 禁止同步调用大文本**——SessionView 中 `marked(text, { async: false })` 会阻塞主线程。对单条消息超过 10KB 的文本应使用异步渲染或 memoize 结果。
- **@提及搜索必须防抖**——NewTaskView 中的文件搜索（`mentionItems` useMemo）在万级文件项目中每次按键都全量过滤，应加 200ms 防抖或使用 `startTransition`。
- **CodeMirror / Shiki 语言包必须保持按需加载**——语言包与重型视图已改为动态 `import()`，新增语言或视图时不得回退成全量静态导入。

### 文本选中与复制约定

- `body` 全局 `user-select:none` 保留（防拖 UI 按钮误选标签），但**消息正文必须显式 `user-select:text`**（`.session-scroll-pane`/`.session-selectable`/`.user-message-bubble` 见 `styles/session-copy.css`，统一会话 `.us-quote-text`/`.us-reply-text` 见 `styles/unified-session.css`）。
- 全局右键不再一刀切只禁菜单：`main.tsx` 调 `installSelectionContextMenu()`（`src/selectionContextMenu.ts`），默认仍 `preventDefault` 屏蔽 WebKit 原生 AutoFill/Services 杂项菜单；输入框/`textarea`/`contenteditable`/`.xterm` 内右键与键盘复制保持原样不接管；**非输入/非终端区域只要存在非空选区，右键弹自定义「复制所选文本」菜单（菜单项 `mousedown` `preventDefault` 防选区塌陷 + 打开即快照字符串双保险），非输入区 `⌘C`/`Ctrl+C` 捕获兜底 `writeClipboardText`**。
- 所有「点按钮复制选中/本条」的按钮一律在 `onMouseDown` 调 `preventDefault()` 阻止浏览器取消文档选区；复制写入统一走 `components/file-explorer/clipboard.ts` 的 `writeClipboardText`（带 `execCommand` 回退）。可点击卡片若有文本选择需求，点击处理器先判 `hasNonEmptySelection()` 直接早退防误跳转；新增按钮样式写 `styles/session-copy.css` 等 CSS 文件，不写新内联 `style={{}}`。

### 协同总入口与左侧收纳约定

- **左侧收纳**：协同产生的 Worker/Executor 虽仍是普通 `Task`（`handleSubmitTask` 创建），但 `Task` 携带 `collabRunId`/`collabRole` 持久化标记；`TaskList` 在非搜索状态下用 `collabRuns`（`executorTaskId`/`workerTaskIds` 集合兼容无字段旧任务）+ `t.collabRunId` 把协同子任务从普通状态分组剔除，在列表顶部每条协同**只渲染 1 条 `collab` 协同主项**（左侧 Chevron 折叠箭头，`aria-expanded={row.expanded}`），**严禁再渲染单独的 `collabGroup`「子任务 (N)」分组行**；`expandedCollabGroups` 默认 `{}` 即**子卡片默认全部收拢**；点击协同主项在同一次 `onClick` 里同时更新子卡片展开态并调 `onOpenCollabHub(runId)` 在主区域「会话」打开总入口——**展开规则（2026-12-26 拍板）：若被点 run 不是当前主区正在展示的协同（`runId !== activeCollabSessionRunId`），一律置 `expanded = true` 默认展开子卡片（原本已展开也不能翻转成收拢）；只有重复点击同一个当前协同主项（`runId === activeCollabSessionRunId`）才按 `!prev[runId]` 翻转折叠/展开**（展开时子任务行以 `collabChild: true` 渲染带 `.tl-collab-child-wrap` 左侧连接线）。搜索（`query` 非空）时不隐藏协同子任务保证全局可搜。
- **协同总入口在主区域「会话」里展示与交互（2026-12-26 12:14 用户拍板）**：
  - **右侧纯聊天时间线**：`UnifiedSessionPanel` **禁止再接 `collabDock` 或渲染 `CollabStatusBanner`**（App/ProjectPage 也不传 `collabDock`），右侧只显示「引用原话+回复」记录流与统一输入框。
  - **左侧列表只留干净入口**：`TaskList` **禁止内嵌 `collabHubCard` 大卡片**（只在列表顶部渲染协同主项行 + 默认收起的 `xxx · 子任务 (N)` 分组行；协同主项用 `activeCollabSessionRunId` 判定 `data-active` 高亮，底色与普通选中任务一致 `var(--bg-selected)`）。
  - **主区域「会话」视图承载协同会话**：`App` 用 `selectedCollabSessionByProject: Record<string, string | null>` 存每项目当前在会话区打开的协同 runId（默认 `null` 不抢占主区，用户点协同主项 `openCollabSessionInMain` 才打开并 `updateProjectView` 清 `localSession`/`isNewTask` + 切 `selectedTaskId` 到主执行任务 + `collabHubFocusNonce` 聚焦会话内输入框）。`ProjectPage` 计算 `activeCollabSessionRun`（排除 `localSession`/`isNewTask`/已取消），`useEffect` 自动 `showSessionView()`，主舞台在 `mainView === "session"` 且无 diff/文件/本地会话时渲染 `.collab-session-stage`（`data-testid="collab-session-main-stage"`）内的 `renderCollabSessionMain(run)`（`<CollabStatusBanner sessionView />`），并给底层 `RunningView` 的 `isVisible` 加 `!showingCollabSession`（保留后台终端挂载不杀进程）。会话标签标题显示 `协同：${collabShortTitle(obj,16)}`，此时不显示无关任务 `recordTabOpen` 与任务右键菜单。点左侧普通任务或本地会话（`onSelectTask`/`onSelectLocalSession`）或协同会话右上角 `×` 调 `clearCollabSessionSelection` 切回普通会话；点子 Agent 芯片先 `clearCollabSessionSelection` 再 `navigateToDispatchTask` 跳进子任务终端。用户可在文件标签与「会话」标签间来回切（`showSessionView` 回到协同会话）。
  - **会话里问、会话里答**：在主区域协同会话视图里发送直接调 `steerFromUser`，用户话与总控回复写入该 run 的 `steerMessages` 并就地显示在会话视图的 `cl-steer-thread` 里，**不往右侧统一会话时间线写记录、不派发 `nezha:open-unified-session`、不抢右侧焦点**。
  - **直接在对话里说话操控整组协同（`steerFromUser` → `tryHandleSessionControlIntent`）**：`doSteerFromUser` 在 `appendSteerMessage("user")` 之后、调 LLM `steerDecide` 之前先匹配纯函数 `parseCollabSessionControlIntent`（**全句锚定短指令**，绝不吞「把视频那块先停停」等单任务纠偏）：`pause`（「暂停」/「暂停协同」/「暂停编排」，仅 active 时调 `pauseForUser`）/ `finish_now`（「保留现场结束编排」「就到这里结束」「结束协同」等，调 `finishRunNow` 照常合并 worktree）/ `request_cancel`（「取消协同」「终止协同」等，只把 `pendingCancelConfirm` 设 1min 过期并回确认提示，**不立即取消**）/ `confirm_cancel`（「确认取消」且 `clock.now() <= exp` 才 `await cancelRun`）。收到非控制指令或执行 pause/finish 都会自动清除 `pendingCancelConfirm`；所有回执写入 `steerMessages`，主区会话视图、右侧锁定协同追问、微信/飞书 `给协同说` 全部共享生效。
- **右侧统一输入框问协同 → 转给总控并在右侧时间线回复（`handleUnifiedCollabSteerFromRight`）**：`UnifiedSessionPanel.handleSend` 先 `await onCollabSteerSubmit(text)`（期间 `collabSteerBusy` 防重复发送），返回 `true` 清空草稿结束；返回 `false` 才调原 `submit()` 走统一路由。分拣规则：① 显式前缀 `给协同说…/对协同说…/给总控说…` 或 `给协同：…/给总控：…`（`parseUnifiedCollabExplicitPrefix`；**不抢 `/collab`**，桌面 `/collab` 保留「新建协同」语义）本地直达 `steerFromUser`，目标 run 取当前展开卡优先其次 `pickCollabRunForRemoteSteer`；② 非显式且当前项目存在非取消 run 时调后端 `collab_classify_input`（`router` 档模型即 DeepSeek、20s 超时、`$0.2` 上限、JSON schema `{route, runId}`、`parse_and_sanitize_classify` 白名单校验 `runId` 幻觉即回落 `normal`，模型异常安全返回 `normal`）判 `steer` 才转协同，否则走原派发。转协同时用 `unified_session_record_activity` 的新 kind **`collab_steer_turn`** 先写 `waiting_reply`（`replyText=null`）记录、拿到 `steerFromUser` 回复后按同一 `requestId` 原地回填 `completed` + `replyText`（`task_id=None` 防止被 PTY `record_turn_reply_in` 抢走，`collab_run_id` 落盘）；该卡徽标显示「协同总控回复 / 协同回复中…」就地展示在右侧时间线，不跳屏不抢焦点。
- **统一会话记录「回复继续处理」与连续追问（2026-12-26 拍板，`replyTarget` 优先级最高）**：`UnifiedSessionPanel` 每张非排队卡底部有 `us-reply-btn`（`回复继续处理`）。点击设 `replyTarget`（`kind: "task"` 锁定 `row.taskId` 原会话；`kind: "collab"` 锁定 `row.collabRunId` 协同总控），输入框上方出现引用条 `us-reply-target-bar`（显示目标标签、原话摘要与「连续追问都会发给它」，右上角 `×` `us-cancel-reply-target` 退出恢复普通路由）。**`handleSend` 必须先判 `replyTarget` 分支，再判 `onCollabSteerSubmit` 分拣，最后才是普通 `submit()`**；`replyTarget` 分支发送后**绝不清除 `replyTarget`**（支持连续追问一直发同一目标），立即清空草稿并在完成后 `taRef.current?.focus()` 保持连打焦点。
  - **普通任务追问**：走 `dispatcher.submitTargetedFollowUp` → `DispatchExecutor.followUpOnTask`（复用 `runOnTaskChain` + `execTarget` 的 `send` 粘贴 / `queue` FIFO 排队（忙碌时连发自动按序排空）/ `resume` 唤醒，**绝不调 `dispatcher_decide` 重猜路由、绝不 `create_new`**）。使用 `RouteCtx.quiet`：不跳屏、不弹 goTo/jumped 浮条、不弹 confirm 面板、不弹 toast，且每次调用独立 `errorOut` 容器传递竞态失败原因。预写 `kind: "queued"` 记录带 `replyToRecordId`（经 `replyToByRequestId` map 挂到后续 `emitActivity` 上，map 上限 300 FIFO 淘汰），使后续 `delivered`/`waiting_reply` 按同一 `requestId` 原地更新并保留 `reply_to_record_id`，最终由后端 `record_turn_reply_in` 自动回填回复；发送失败且未写卡（`recorded=false`）时前端退回草稿并显示 `replyNotice`，已写卡失败（`recorded=true`）用 `close_reply_record` 原地关闭写明原因。`input_required`/`need_reconnect` 预检直接拒绝且绝不写 PTY。
  - **协同追问**：走 prop `onCollabSteerToRun` → `App.sendUnifiedCollabSteerToRun`（`steerPendingWriteChainsRef` 按 run 串行「写 pending 卡」保证连发卡片 `createdAt` 严格按发送顺序，各自独立 `requestId`；`steerFromUser` 自带 `steerChains` 串行裁决；回复以 `collab_steer_turn` 回填右侧时间线并带 `replyToRecordId`）。
  - **引用脉络持久化**：`UnifiedSessionRecord` / `UnifiedActivityInput` 含 `replyToRecordId`（Rust `reply_to_record_id`），`apply_activity_in` 在 `queued`/`delivered`/`waiting_reply`/`collab_steer_turn` 写入或补齐且永不因 `None` 清空；卡片上方显示 `↩ 回复：…`（`us-reply-to-line`）。
- **微信/飞书无按钮「关联追问 vs 新需求」自动判断（2026-12-26 用户拍板）**：纯文字端没有「回复继续处理」按钮，规则为「跟上一条有关联 → 续上一条接着聊；无关联 → 当新消息走正常路由」。实现严格**按 `(channel, chat_key)` 聊天隔离**，绝不跨微信聊天/飞书群/桌面操作串上下文：
  - **上下文落盘**：`RemoteHubState.last_turns`（`BTreeMap<String, RemoteLastTurn>`，`#[serde(default)]`）存 `{ prompt, taskId, collabRunId, ts }`，`prune_last_turns` 24h TTL + 上限 500 聊天（LRU 淘汰）。任务侧在 `apply_report_to_state` 当 `status == "sent" || "queued"` 且有 `target_task_id` 时调 `record_task_turn_in`（`create_new` 新建任务的 `sent` 回报带真实新 `taskId` 也会记进来）；协同显式 `给协同说` emit 前记 `record_collab_turn_in`（`taskId=None` 标记协同上下文），`remote_hub_collab_steer_reply`（可选参数 `runId`/`instruction`）回执时回填 `collabRunId`（仅匹配原 prompt 或 10min 内协同轮次），前端 `dispatchRemoteCollabSteer` 的 `sendReply` 第 4 参传 `{ runId, instruction }`。
  - **普通会话追问（`dispatcher_decide`）**：`remote_hub` 构造 `DispatchRequest.followup_context`（`DispatchFollowupContext { lastPrompt, lastTaskId, lastTaskTitle, elapsedMs }`，窗口 `sticky::FOLLOWUP_CONTEXT_WINDOW_MS = 15min`）传入；显式 `/new`、`force_fork`、`#会话`（`session_hint`）存在时 `followup` 强制为 `None`（用户显式意图优先）。`last_task_id` 须在 `light_cards` 有效且强插 `scored` 首位防短代词召不回。0ms 快路径 `followup_sticky` 仅匹配 `sticky::is_explicit_continue_prompt`（「继续/接着做/按你说的做/再来一次」等纯继续词，**刻意排除裸「好/OK/可以」**）且目标非 `input_required`；其余交给 LLM router（`build_router_prompt` 第 5 参 `followup` 输出「上一条原话 + 目标 taskId + 关联高置信续用 / 无关联 create_new 或选其他目标」规则），`input_required` 等硬门禁仍由 gate fail-closed。
  - **协同总控上下文追问**：本聊天上一条 `taskId=None` 且距今 ≤10min 时，`handle_incoming` 在普通路由前先调 `crate::collab::collab_classify_input`（外层 `tokio::time::timeout` 22s），判 `steer` 且选中 `runId` 则 emit `remote-hub:collab-steer`（带 `targetRunId`）直接续协同总控并 `return`（不额外发提示刷屏，总控回复自动发回原聊天）；判 `normal`/超时/出错不拦截，照常走下方普通路由「没关联当新处理」。前端 `dispatchRemoteCollabSteer` 必须**优先使用 `payload.targetRunId`**（未取消才用），再回退 `pickCollabRunForRemoteSteer`（防用户问「小红书那个」被默认活跃的另一条协同抢走）。
- **协同短标题与统一会话记录绑定（2026-12-26 修「两个协同看着都像机器学习」）**：所有入口的协同短名统一用 `collabShortTitle(objective, maxLen)`（剥「我有个需求/就是/帮我/之前应该是做了」等口语前缀后取首个分句），左侧主项用 `maxLen=18`、分组头用 `` `${collabShortTitle(obj,12)} · 子任务 (N)` ``（**禁止多个协同分组头都叫 `协同子任务 (N)`**）。统一会话 `status === "collab"` 的旧记录（`taskTitle` 全是「多模型协同」、`taskId=None`）用 `matchCollabRunForUnifiedRecord`（显式 `collabRunId` 优先，否则同项目 `|startedAt - record.createdAt|` 最近且 ≤60s）绑定真实 run：标题显示 `collabShortTitle`、徽标/回复显示该 run 实时 `collabStageLabel`/`statusNote`；点击带 `collabRunId` 的 `UnifiedSessionOpenTarget` 在 `App.handleOpenUnifiedSessionTarget` 走专属分支：`setActiveProject` + `updateProjectView(selectedTaskId = run.executorTaskId)` + `openCollabHubInlineAndFocus`（**在左侧会话列表内嵌展开这条协同的指挥卡并切主区对应任务，不强制切右栏 dock**）。
- **总控对话调度（`collabRunner.steerFromUser`）**：同 run 串行链 `steerChains` 防并发交叉；无子任务/规划前直接把指令并入 `objective` 重启 Planner；有子任务时调后端 `collab_steer_decide`（headless `planner` 模型 + `steer_schema` + `parse_and_sanitize_steer` 白名单过滤幻觉 taskId、`"all"` 展开、`urgency` 只认 `"now"`/`"checkpoint"`、默认 `"checkpoint"` 温和；**Planner/总控只输出分派计划，绝不直接碰 PTY**）。纯问答（`actions` 空）只回执不写子 Agent；模型异常时不盲发任何指令如实报错。有动作则入 `pendingSteers` 并 `steerEpoch + 1`，单飞链 `pumpPendingSteers` 立即尝试下发能发的，其余由 `waitForTasksTurn`（每 2 tick 泵一次）+ `scheduleSteerSweep`（有上限补扫）继续送；后台自动补发成功写 `✅ 已在目标子 Agent 当前轮结束后自动下发…` 回执进 `steerMessages`。
- **安全下发硬门**：`urgency === "checkpoint"` 时目标 `running`/`pending` 留在队列等当前轮自然说完；`urgency === "now"` 对 `running`/`pending` 先 `interruptTask`（`send_input` ESC）并等其停下，仍 running 不重复开进程继续等；**`input_required`（权限/提问菜单）一律不 ESC 也不写，留队列并如实提示**。送达用 `buildSteerPromptForWorker` 包装后走 `sendFollowUpToExecutor`（活空闲 PTY 原进程 bracketed paste，保留上下文）或 `resumeTaskWithPrompt`（休眠/退出 `--resume`），连续 5 次未送达放弃该项并写失败回执。
- **主协同总入口对项目负责：主动汇报链 + 审查实时心跳（2026-12-26 拍板）**：
- **输入框发送即清空红线（2026-12-26 用户拍板）**：`CollabStatusBanner` 的 `sendSteer`/`sendFollowup` 与 `UnifiedSessionPanel` 的 `onCollabSteerSubmit` 分支都必须在**发起 `await` 之前同步清空草稿**（`setDraft("")`）——总控 LLM 裁决 `steerFromUser`/`collab_steer_decide` 耗时 5~60s，若等 resolve 后才清草稿，用户看到原话一直留在框里以为没发出去。清空后用户你的话随即进入对话流并显示「总控分析中」；若 `!res.ok`/抛错且用户当前未输入新草稿（`prev.trim() ? prev : text`）才退回原文并显示错误提示；右侧 `onCollabSteerSubmit` 返回 `false` 时改调 `submit(text)` 显式传入捕获的原文派发（不依赖已清空的 `draft` state），`submit(text)` 内 `setDraft("")` 幂等安全。协同总入口像对整个项目负总责的项目经理，**子 Agent 完成与卡点必须在主入口对话流（`steerMessages`）主动反馈**，不能只靠顶部 `statusNote` 一行字：
  - **全周期汇报链（全部写入 `run.steerMessages` 并持久化）**：① `startRun` 开场 hub 消息「我是这条协同的总入口负责人…」（说明自动做规划→执行→审查→修复→合并、平时不用盯）→ ② Planner 成功派工汇报（步骤数 + 子任务清单）→ ③ **子 Agent 动态汇报**（`reportSubagentTransitions` 挂在 `waitForTasksTurn` 现有 1.5s 轮询里，`seenFeedStatus` 按状态迁移去重、**首轮只建基线不播历史**、完成仅认 `running/pending` → `awaiting_review/done/idle` 防 `awaiting_review→idle` 抖动重复播，附 `getLatestReplyExcerpt` 前 300 字成果摘要；进入 `input_required` 立即播 `🙋 子 Agent「…」遇到卡点需要你拍板`；`failed` 播自动恢复中；**不额外调 `clock.sleep` 以免扰乱时钟/测试**）→ ④ **`pauseForHumanConfirm` 首次暂停必写 `🔔 需要你拍板/确认：…` 到 `steerMessages`**（与 `humanNotifiedKeys` 同一去重块防重复写；UI 中 `data-tone="attention"` 浅高亮气泡醒目展示），用户在下方直接回话或点恢复按钮 → ⑤ 审查开始与审查结论汇报（未通过写 `🔍 第 N 轮独立审查结果：暂未通过` 附前 3 条 findings `issue`+`file` 与「已自动下发修复无需你操作」；通过写 `🎉 任务完成了！…独立审查已通过` + Reviewer 总结 + 合入说明）→ ⑥ `triggerAutoMerge` 合并结果写 `📦 代码合并结果汇报`。对话流展示最近 `slice(-60)` 条，`.cl-steer-text` 保留 `white-space: pre-wrap`。
  - **`Reviewer 独立审查中` 实时计时心跳（`runWithLiveHeartbeat`）**：`reviewing` 与 `planning` 的 headless LLM 调用最长可达 300s（`HEADLESS_PLAN_REVIEW_TIMEOUT_SECS`），旧代码只进阶段 patch 一次固定文案后干等，界面看着几分钟毫无变化像卡死。现在用 `runWithLiveHeartbeat` 在 `runFn` 运行期间每 1.5s 用 **`patchLive`（只刷内存界面、不落盘、不改 `updatedAt`）** 刷新 `statusNote` 为带已审查时长的动态文案（`Reviewer 独立审查中（第 N 轮）· 已审查 X 分 Y 秒 · 正在核对代码 diff 与验收标准，审完自动汇报`），`finally { stopped = true }` 结束立即停心跳且每轮检查 `isCurrent(runId, ctrl)` 与 `cur.stage === expectedStage` 双保险，绝不覆盖下一阶段的文案。
- **Review 闭环与竞态护栏**：`waitForTasksTurn` 跟踪 `steerEpoch` 与 `turnStartedAt`——发现 epoch 变化或有未排空 `pendingSteers` 时重置完成判定基线并继续等，**绝不因干预排队未送完或新指令刚下发就提前切 `reviewing`**；所有干预轮次跑完后照常进入 Reviewer。若用户在 `reviewing`/`fixing` 阶段发起干预，则换新 `ctrl` 重启 `executing`（`hasAnyLaunched` 保护不重复拉起已有子任务）并 `mergeTriggeredRuns.delete` 使新改动可再次合入。
- **微信/飞书协同总入口**：`remote_hub` 第 2 步命令区识别显式前缀（纯函数 `parse_collab_steer_input`：`给协同说…` / `/collab …` / `/c …`，`/clear` 与普通句子不误匹配），emit `remote-hub:collab-steer` `{requestId, instruction, channel, chatKey}`；`useCollabWorkflow` 监听后调 `dispatchRemoteCollabSteer`（`pickCollabRunForRemoteSteer` 优先最近活跃未取消 run，无活跃回落最近 done，全取消/无 run 回执提示），结果经 `remote_hub_collab_steer_reply` Tauri command（限长、非空校验、走 `send_remote_text` 校验 channel）发回原聊天。普通无前缀消息仍走原统一会话路由，不被协同抢占。

### 「文件」面板自动定位当前会话（2026-12-26 用户拍板，含多目录关联定位与色标）

- **用户诉求**：①「每一个会话会修改一些文件之类的。我想的是，如果我切到文件夹，能不能让你自动定位到对应的文件夹？而不是我去找。」②「我觉得有可能涉及多个文件夹。首先，如果是首次显示，就自动定位到关联度最高的文件夹。其他如果也有关联的话，可以加个标。比如说给个颜色呀，或者加个什么标识之类的，都可以。」
- **多目录关联度规则（`locateUtils.ts` `computeLocatePlan` 纯函数）**：按会话写/改成功文件的**直接父目录**聚合计数——**关联度 = 该目录被改文件数降序，并列时取最近修改的文件所在目录（首次出现下标更小者）**。产出 `primaryDir`（关联度最高文件夹，可为 `browseRoot` 自身）、`relatedDirs`（按关联度排序的全部关联目录）、`relatedDirCounts`（目录绝对路径 → 改动文件数）。
- **首次定位行为（只定位、不顶走主区会话）**：
  - **浏览根 `browseRoot`**：worktree 会话默认 `workDir`（若会话有改动文件但全在 `workDir` 外且落在 `project.path` 内，`chooseBrowseRootAfterFiles` 改用项目根；`workDir` 目录已删除导致读根失败也回退项目根），否则项目根。所有文件 IPC 的 `projectPath` 校验根必须传 **`browseRoot`**。
  - **展开与高亮（落在目录而非单文件）**：`expandDirs` = **主目录连同祖先一起展开到自身**（让主目录这一行可见并露出里面改过的文件）+ **前 6 个关联目录的祖先链（`includeSelf=false`，不展开它们的子内容以防几十目录撑爆树，但保证关联目录行连同色标直接可见）**。`selectedPath = primaryDir`（当 `primaryDir !== browseRoot` 时选中高亮该文件夹行并树内滚动到它，`pendingScrollPath` effect 必须在 `flat` 声明之后）。**绝不自动调用 `onFileSelect`**。
  - **目录色标（`TreeItem.tsx` + `file-explorer.css`）**：凡 `relatedDirCounts` 中非 0 的目录行右侧显示 `.file-tree-dir-badge` 胶囊角标——**主目录为实心 `主 N`（`data-primary="true"`）**，其他关联目录为浅色数量胶囊 **`N`**（`data-primary="false"`，title 说明「本会话在此文件夹修改了 N 个文件」）；`primaryDir === browseRoot`（根目录本身改动最多）时根不在树行里，其关联数显示在顶部「根目录」芯片。
  - **顶部定位卡片双芯片行**：第一行最多 5 个**关联目录芯片**（按关联度排序、带 `Folder` 小图标与计数，`data-primary` 区分主目录）——点击只调 `handleRelatedDirChipClick` 展开到该目录自身、选中并滚到它，**绝不调 `onFileSelect`**；第二行最多 5 个**改动文件芯片**（超出 `+N`）——只有用户主动点文件芯片或树文件行才调 `onFileSelect` 在主区打开文件。切回项目根按钮保留关联目录色标（显示芯片按 `isPathWithinRoot(browseRoot, d)` 过滤当前浏览根内目录）。
  - **只在面板挂载（首次显示）或 `sessionContext`（`taskId`/`sessionPath`/`workDir`）变化时定位一次**；同一会话内用户手动展开/折叠/切根目录不被打断；`ProjectPage` 的 `sessionLocateContext` 用 `useMemo`（原始字符串依赖）保证引用稳定。无写工具记录兜底 `git_status`；`locateSeqRef` 与 `refreshIdRef` 防切会话/手动操作被迟到响应覆盖。
- **测试环境坑（jsdom 虚拟列表）**：`FileExplorer` 虚拟列表 `endIdx` 依赖 `viewportHeight`（来自 `scrollRef.current.clientHeight`），jsdom 默认 `clientHeight=0` 会让 `endIdx = OVERSCAN(5)` 只渲染前 6 行，深一点的目标行其实已展开却不进 DOM！测试文件需在 `beforeAll` 里给 `HTMLElement.prototype.clientHeight` 定义 getter 返回如 `600`，或断言时确认目标索引在可视窗口内（不要在生产代码为测试乱改虚拟窗口）。
- **后端 `session_modified_files`（`session.rs`）与样式红线**：`async` 命令在 `tauri::async_runtime::spawn_blocking` 里跑独立流式解析器 `extract_session_modified_paths_from_reader`（不能用 `extract_task_facts` 的 500 条上限/300 字截断；只收 `Write`/`Edit`/`MultiEdit`/`NotebookEdit`、绝对路径、`tool_result` `is_error=true` 剔除、倒序去重最多 60 个；先 `validate_session_path` 归属校验 `session_cwd`/`project_path`）。`TreeItem` 角标与顶部定位卡片全部使用 `file-explorer.css` 的 CSS 类与 `data-*` 属性，不新增 inline style。
### 协同总入口「会话」渲染与界面规范（2026-12-26 用户拍板重做美化）

- **用户反馈**：「协同总入口那个会话的渲染总感觉怪怪的，是不是没有渲染正确，是 Markdown 还是什么？协同总入口这个会话界面整体美化一下，让它看起来更舒服、操作更流畅。」
- **根因（已实证）**：旧 `CollabStatusBanner` 把总控消息直接 `<div className="cl-steer-text">{m.text}</div>` 纯文本输出（`white-space: pre-wrap`），根本没走 Markdown 解析，模型返回的 `**粗体**`、`` `代码` ``、标题、列表符号全部裸露；且 `sessionView` 与普通卡共享扁平 flex 子项，造成「面板里套带边框灰底盒子、输入框再叠一条顶边线」的多层嵌套；旧 `useEffect` 无条件 `scrollTop = scrollHeight` 强拽底部；textarea 在 `followupBusy` 时直接 `disabled`，总控分析 30~60s 期间用户连下一句都不能先打。
- **Markdown 渲染规范（硬性）**：
  - **总控/助手消息（`role === "hub"`）必须走 Markdown 渲染**：统一用 `<CollabMarkdown>`（`src/components/collab/CollabMarkdown.tsx`，`React.memo` + `useMemo` 按 `text` 缓存，**防止输入框打字等无关重渲染重复 parse 60 条消息**）→ `renderChatMarkdownHtml`（`src/utils/markdownSafe.ts`，`new Marked({ gfm: true, breaks: true })` + `DOMPurify.sanitize`）。**必须 `breaks: true`** 保留聊天单换行（否则「摘要：\n具体内容」会被并成一段）；外层必须保持 `.cl-md { white-space: normal }`（`.cl-md .md-preview` 也 `normal`）**覆盖 `.cl-steer-text` 继承下来的 `pre-wrap`**，否则 HTML 标签之间的换行会被渲染成多余空行！
  - 链接点击复用现成的 `MarkdownPreviewContent`（`src/components/file-viewer/MarkdownPreviewContent.tsx`）：`http(s)` 链接经 `classifyMarkdownHref`/`normalizeExternalHttpUrl` 校验后调 `@tauri-apps/plugin-opener` 的 `openUrl` 用系统浏览器打开，危险协议（`javascript:` 等）一律拦截不跳转 WebView；气泡内 `#锚点` 由 `handleJumpHeading` 在对话流内滚动定位。
  - **用户自己的发言（`role === "user"`）保持纯文本** `<div className="cl-steer-text cl-user-plain">`（`white-space: pre-wrap`），不解析 Markdown，避免用户打的 `**` 或 `#` 被误转格式。
  - 保留气泡外层 testid（`collab-steer-msg-user`/`collab-steer-msg-hub`）、`.cl-steer-text` 内层类（选中自动复制测试与 DOM 选区依赖）与 `🔔` 开头的 `data-tone="attention"` 高亮标识；`steerMessages` 原始字符串数据不改写。
- **`sessionView` 专属布局与交互契约**：
  - `CollabStatusBanner` 用独立 `if (sessionView) return (...)` 分支（放在原非 sessionView `return` 之前；**所有 Hooks 必须在 `if (!visible || !run) return null` 与任何分支返回之前**无条件执行），非 `sessionView` 普通卡/compact 分支完全不动。
  - **测试硬契约保持**：根节点 `data-testid="collab-status-banner"`、`data-stage`、`data-session-view="true"`；品牌标签文字含「协同总入口」；对话流气泡 role 标签文字含「协同总控」（`thread.textContent` 断言依赖）；输入框 `data-testid="collab-steer-input"`、`placeholder` 精确为 **`对协同总入口说…`**、按 `runIdKey` 切换与 `focusNonce`/`nezha:focus-collab-hub` 自动聚焦；发送按钮 `data-testid="collab-steer-send"`；错误提示 `data-testid="collab-steer-error"`（`role="alert"`）；无对话且非 busy 时**不渲染 `collab-steer-thread` 与 `collab-steer-empty`**；绝不渲染 `collab-run-switcher`、`collab-manual-toggle`、`collab-manual-controls`、`collab-budget-line`、`collab-followup-input`（testid）或「保留现场结束编排」按钮；需要恢复时保留 `collab-banner-actions` / `collab-resume-btn`；提问等待保留 `collab-question-wait-hint`。
  - **顶部信息区**（`.cl-session-header` 固定不滚动）：品牌胶囊 + 短标题 + 阶段胶囊 + `×` 返回普通会话按钮；完整目标最多两行 line-clamp（`title` 全文，不再硬 `slice(0,72)`）；实时状态行（`data-testid="collab-status-note"`，呼吸状态点，error/warn 变色，单行 ellipsis）；子 Agent 胶囊条（`data-testid="collab-linked-tasks"`，带状态色点 + 角色/名字 + 中文状态，点它 `onJumpTask` 直达对应子 Agent 会话，`input_required` 橙色警示样式）。
  - **中部消息区**：外层 `max-width: 920px` 居中专栏，用户气泡靠右浅主题色、总控气泡靠左卡片底色圆角小尾巴 + 右上角 `HH:MM` 小时间；thinking 气泡用纯 CSS `.cl-typing-dots` 三点动画 + 保留「总控正在理解并安排子 Agent…」文本。
  - **智能钉底滚动**：`stickToBottomRef` + `handleThreadScroll`（距底部 `<56px` 视为在底部）；切换 `runIdKey` 强制回底；新消息/`followupBusy` 变化时仅当 `stickToBottomRef.current` 为 true 才滚到底，用户往上翻历史时不拽动并浮出「回到底部」按钮（`collab-jump-bottom-btn`），点击回底并恢复跟随。
  - **输入更流畅**：`sendSteer` 按下即清空草稿、失败且用户未输入新内容才退回原文（已有契约保留）；**textarea 在 `followupBusy` 时不设 `disabled`**，总控思考期间用户可以先把下一句打好（runner 的 `steerFromUser` 本身用 `steerChains` 按 run 串行执行），思考结束不抹掉已打的新草稿；发送按钮 busy 时禁用并显示「分析中…」。
  - 新样式全部写在 `src/styles/collab.css` 的 `.cl-session-*` / `.cl-composer-*` / `.cl-md` 等 CSS 类（只用 `var(--*)` 主题变量），新 JSX 零 inline style。

### 会话内选中文字自动复制（2026-12-26 用户拍板，全类型会话统一）

- **用户原话**：「我选中之后需要自动复制到粘贴板。那就是会话里面的文本，无论是哪个会话。」
- **覆盖范围（所有会话文本界面）**：
  - 终端会话（`TerminalView`）：沿用 `attachCopyOnSelect` + `smartCopy`（xterm 自有选区，不走 DOM `window.getSelection`）。
  - **会话记录** `SessionView`（任务「记录」标签，**`LocalSessionView` 本地会话回放也复用同一个 `SessionView` 自动覆盖**）、**右侧统一会话** `UnifiedSessionPanel`、**协同总入口** `CollabStatusBanner`（含 `sessionView` 主区会话、普通卡与 compact 对话流）：统一接 `useAutoCopyOnSelect<T extends HTMLElement>(active)`（`src/hooks/useAutoCopyOnSelect.ts`，返回 ref 挂在内容根容器上）→ `attachDomCopyOnSelect`（`src/utils/autoCopySelection.ts`）。
- **统一开关**：与终端共用 `app_settings.terminal_copy_on_select`（默认 `true`，`load_app_settings` + `APP_SETTINGS_CHANGED_EVENT` 实时同步），通过 `terminalCopyHelper.ts` 导出的 `isCopyOnSelectEnabled()` 读取；设置面板文案统一为「选中自动复制」（`appSettings.copyOnSelect*`）。设置关闭时终端与所有会话文本都不自动复制。
- **复制状态机与红线（复用 `createSelectionCopyController`）**：
  - **按住鼠标左键拖选期间绝不写剪贴板**（`pointerActive` 期间只清 timer 不写），松开左键（含拖到容器外松开，`document` 监听 `pointerup`）停顿约 `180ms` 才写一次；双击选词、键盘 Shift 选中停顿约 `180ms` 也自动复制。
  - **写之前必须二次读取当前最新选区**（`readAutoCopySelection`），若等待期间选区收起/移出容器/变纯空白 → 立即作废不写，绝不写过期文本或整条消息兜底文本（自动复制只写精确选中片段，整条兜底只留给手动复制按钮）。
  - **绝不清空用户的选区高亮**（不调用 `removeAllRanges()`）；同一选区去重不反复覆盖剪贴板；写剪贴板用 `writeClipboardPreservingFocus`（`navigator.clipboard.writeText` 失败回退隐藏 `textarea` + `execCommand("copy")` 并把焦点还给原 `document.activeElement`）。
- **排除与卡片交互护栏（极易踩坑，改动时必守）**：
  - `EXCLUDED_SELECTOR` 只排除真实元素选择器：`input, textarea, select, button, .xterm, [contenteditable=...]`。**严禁把 `[role='button']` 放进排除选择器**——`UnifiedSessionPanel` 的时间线卡片 `.us-card` 本身带 `role="button"`，用 `[role='button']` 会把整个卡片正文里的文字选中全部误排除（`onPointerDown` 里同理只匹配 `button, a, input, textarea, select` 标签选择器）。`UnifiedSessionPanel` 卡片 `onClick` 已有 `selectionIntersectsElement` 守卫，拖选文字松手不会触发卡片跳转。
  - 鼠标左键 `pointerdown` 起点落在 `button`/`a`/输入框上时调用 `controller.cancel()` 取消跟踪，防止用户点「复制 / 回复继续处理 / 收起」按钮后，按钮文字或手动按钮复制结果在 180ms 后被旧选区覆盖；`contextmenu`（右键菜单）与 `window blur`、`pointercancel` 也取消待发自动复制。
  - Hook 必须在组件任何 `return null` 提前返回之前无条件调用（`CollabStatusBanner` 在 `visible` false 时返回 `null`，把 `visible && Boolean(run)` 传给 hook 作 `active`，重新可见时 effect 重跑自动拿到 ref 绑定）。

### 全自动最高总纲（2026-12-26 用户拍板的最高设计准则，凌驾于一切局部实现细节）

- **用户原话**：「我主要负责说需求，后面都是自动的；只有需要我审批的时候，告诉我就行了。最终的目标就是后面全是自动，什么都是自动，自动迭代自动完成。」
- **适用边界**：所有执行、协同、自动修复、合并、异常恢复、远程入口都服从这条总纲——**执行层的超时/异常中断/终端休眠/非人为失败属于系统自己该消化的，必须自动重试与自愈，绝不打断用户或静默停机；只有真正需要本人审批（权限/审批确认）、本人做选择题或拍板方向时才停下，且停下必须主动推送告知（微信/飞书），禁止静默 `failed` 让人事后才发现**。
- **自动迭代直到验收通过（禁止轮次到顶交差）**：`decideAfterReview` **只看 `effectivePass`**——只要 Reviewer 未通过就返回 `fixing` 持续迭代，**严禁再因 `fixRoundsCompleted >= maxFixRounds` 标 `done` 写「已达最大修复轮次请人工看 findings」**（`maxFixRounds` 仅作兼容字段保留在 JSON/类型中，`CollabConfirmDialog` UI 已隐藏该选项；`resolveResumeStage` 对 `fixing` 断点不再按 `maxFixRounds` 卡上限）。UI 预算行只写「已自动迭代修复 N 轮（验收通过前不停止）」，禁止出现「最多 N 轮」暗示会停。
- **原地打转防死循环升级（唯一因质量问题找人的合理时机）**：`reviewFindingsFingerprint`（`severity|file|issue 前 60 字去空白` 排序拼接）连续 **3 次非通过审查指纹完全相同**（即已自动修 2 轮 findings 纹丝不动）时，说明模型方法原地打转，进 `pauseForHumanConfirm("reviewing", "…连续 3 次审查完全未改善…")` 推送微信/飞书找人给新思路或点「确认后继续尝试」。只要问题在减少/变化就继续自动迭代不找人。
- **执行器瞬态 `failed` 先自愈最多 5 次**：`executing` 收到 `outcome.kind === "failed"` 时先检查 `input_required`（有则走提问/审批 `buildQuestionWaitReason` 通知），再看 `interrupted`（延迟 5s 重试唤醒），其余 `failed` 用 `autoFailCounts`（键 `${runId}:executing-failed`）每 15s 自动用 `buildAutoContinuePrompt` 唤醒非运行中目标最多 **5 次**，然后 `stepRun` 继续观察；单轮正常完成进入 `reviewing` 时 `delete` 该计数（跑稳一轮重置预算）；第 6 次仍失败才 `pauseForHumanConfirm` 推送。`resumeRun` 手动恢复时清空该 run 的所有 `autoFailCounts` 与 `humanNotifiedKeys`，重新给满自愈预算与通知能力。
- **禁止静默 `failRun`**：`failRun` 内部统一转为 `pauseForHumanConfirm`（`需要确认：` 前缀 + `notifyHumanNeeded` 推送 + 「确认后继续尝试」恢复按钮）并额外 `patch` 保留 `error: reason` 供卡片显示详情；保留 `ctrl` staleness 检查，过期旧循环的迟到异常绝不覆盖新运行状态。

### 协同全自动执行与预算不限红线（2026-12-26 用户拍板）

- **预算不限（红线，禁止加回预算暂停）**：`policy::check_budget_window` 与前端 `checkBudgetWindowJs` **恒返回 `None`/`null`**（时间、`maxTotalTokens`、按 $5/1M 折算的 `maxEstimatedCostUsd` 全部不再触发暂停）；UI 与 Banner **禁止出现「追加预算并继续」按钮或「Token/预算耗尽」确认卡**。`max_fix_rounds` / `maxFixRounds` 仅作兼容配置字段保留（默认 10，`resumeRun` 归一 `Math.max(cur, 10)`），**不再作为自动迭代停机上限**（验收通过前持续修复，见上方「全自动最高总纲」）。
- **自动一直做，不等人点「继续协同/继续推进」**：
  - Planner / Reviewer 单次失败或超时 → 同一 `ctrl` 内 `sleep(15_000)` 自动退避重试（最多 5 次；保留 `isCurrent` 检查用户取消/暂停即停），Reviewer **绝不因失败自动放行**、不塞假 review；成功后清零 `autoFailCounts`。
  - 15 分钟零实质进展看门狗（`STALL_NO_PROGRESS_MS`）不立即 `pauseRun`：先检查是否 `input_required`（是则直接走需人确认例外），否则进入自愈（`stallNudgeCounts` 以固定 `runId` 计数，非 running/pending/input_required 目标发 `buildAutoContinuePrompt` 轻推，running 的只重新观察不重复开进程；每次进入 `reviewing` 清零计数），最多自愈 2 次、累计约 45 分钟仍零变化才停。
  - `hydrate` 自动恢复：`recoverInterruptedRun` 返回后立即由后台延迟 300ms 对原 active 及**非手动暂停**的旧 `paused_budget`（含历史「预算耗尽」暂停）调 `resumeRun(id, { auto: true })`；**`isUserManualPause`（含「用户手动暂停」）的绝不自动拉起**。`resumeRun` 对已有 ctrl 的 active run 幂等返回 true 防双循环；`opts.auto` 重置 `stageStartedAt` 重算 45s 宽限。
  - `executing` 进入 `waitForTasksTurn` 前自动唤醒所有 `status === "interrupted"`（如重启被杀）的子 Agent：发幂等 `buildAutoContinuePrompt`（做完就验证汇报、没做完接着干，不重复做功）并更新 `executorStartedAt`/`stageStartedAt`；`outcome.kind === "failed"` 若因仍有 `interrupted` 任务也先延迟重试自愈而非直接 `failRun`。
- **「需要确认」唯一人工暂停例外（且必须主动推送通知）**：`pauseForHumanConfirm` 将 `stage` 置 `paused_budget`、`budgetPauseReason` 以 **`需要确认：` 开头**，并通过 `callbacks.notifyHumanNeeded` → `invoke("remote_hub_notify_peers")`（向近 24h 活跃本人 peers 推送 `【协同需要你确认】` 文本）+ `humanNotifiedKeys`（`runId:stage` 单次暂停去重只通知一次；**`resumeRun` 拉起时必须清掉该 run 的 `humanNotifiedKeys` 键**，防同一 run 第二次遇卡点被去重键吞掉推送）。进入场景：① Planner/Reviewer 连续 6 次失败（自动重试 5 次用尽）② 自动轻推自愈 2 次后仍累计约 45 分钟零实质进展 ③ 子 Agent 连续 `INPUT_REQUIRED_GRACE_MS`（60s）处于 `input_required`（`waitForTasksTurn` 提前返回 `kind: "needs_input"`，不再死等 15 分钟看门狗；瞬时 <60s 自行恢复不打扰）④ `fixing` 下发修复意见连续 5 次失败（`fixing` 优先 `sendFollowUpToExecutor` 活空闲 PTY 粘贴，失败每 10s 自动重试最多 5 次，不再单次失败就 `pauseRun`）。`failed` 不自动重启。
- **提问卡点「答完自动继续」闭环**：`isQuestionWaitPauseReason`（`需要确认：子 Agent 在等你回答提问` 前缀）型暂停触发 `watchQuestionWaitResolve`（有界最多 600×2s、单 run 单飞 `humanWatchActive`），一旦目标子 Agent 全部脱离 `input_required`（用户已去窗口回答），自动写 hub 回执并 `resumeRun(runId, { auto: true })`——**用户只需回答问题本身，不需要点任何「继续」按钮**。其他非提问类 `需要确认`（模型源故障/45min 零进展/下发 5 连败）不自动秒恢复，等人点按钮确认。
- **后台唤醒 rAF 死等红线**：`TerminalView` 挂载序列的 `completeRestore`（触发 `onReady` → `pendingResumeStartsRef` → `resume_task`）必须 **rAF + 50ms `setTimeout` 双调度单次幂等兜底**（卸载清理 timer/rAF 且检查 `disposed`）。macOS WebKit 在窗口隐藏到 Dock/被遮挡时不派发 rAF（`waitForMeasuredSize` 同理），单靠 rAF 会让后台协同唤醒卡满 `resumeDispatchTask` 的 15s 超时并误报「终端未就绪」。
- **Banner 按钮规则（2026-12-26 智能自治拍板）**：默认面向「不用用户参与」——`暂停编排接管` / `保留现场结束编排` / `取消协同` **三个手动干预按钮默认一律收起**，藏在 `collab-manual-toggle`（「手动接管选项（一般不用点）▸」）内，禁止平铺在活跃卡片上误导用户去接管。平时改方向引导用户直接对协同总入口说人话。`showResumeBtn` 对非提问等待类的 `paused || failed` 显示（`manualPaused`→「继续协同」、`needsHumanConfirm`→「确认后继续尝试」、`failed`→「立即恢复」、其余 `paused`→「立即继续」），提问等待类只显示 `collab-question-wait-hint`（提示去回答提问、答完自动继续）；token 行显示「预算不限 · 自动持续执行」。

### 会话持久化与归档约定

- **背景**：Claude Code 的 `cleanupPeriodDays` 默认 **30 天**自动清理 `~/.claude/projects` 下旧 JSONL（schema 最小 1、禁止 0，官方建议长期保留设大数如 `3650`）。飞流回放/搜索原先只读原 `claudeSessionPath`，原文件被扫掉后历史回放报错、全文搜索中断、`--resume` 只能开空白新会话。
- **按需智能归档（`session_archive.rs`，用户拍板「按价值归档，不建 LLM 定时打分任务」）**：`~/.nezha/session-archive/`（0700 目录 / 0600 文件）只存**值得留的**飞流任务会话**完整原始 `.jsonl` 副本**；琐碎一次性查看/删文件/随口问答不归档进永久库（原始 JSONL 在 Claude 30 天窗口内仍保留可反悔）。
  - **纯本地价值分（0 token、不另建定时 LLM 任务）**：`session.rs::session_stats_for_archive` 直接调 `parse_claude_session`（排除 `tool_result`/`isMeta`/`<command-name>`/`<local-command-stdout>` 包装）统计真实提问轮次、正文字数、最长回复、Write/Edit 次数、研究/策略关键词命中；`score_session_value`（阈值 25）：多轮/长文/研究词/长回复/文件产出加分，纯消费琐事（≤2 轮、无写文件成果、无研究词、正文 <2500 字）一票跳过；`starred`/`pinned` 强制归档。
  - **冷却与升级机制**：源文件安静满 30 分钟（`cooldown_ms`）才首次评分（防误杀正在成长的研究）；`skipped` 后续文件增长且再次冷却后可自动重评升级 `archived`；`archived`/`pinned` 一旦入库**粘性保留不自动降级**。决策与原因落 `~/.nezha/session-archive/index.json`（0600，`ArchiveIndexEntry.decision ∈ archived|skipped|pinned|pending`）。
  - **安全清理红线**：判 `skipped` 清理归档区冗余副本时**删前再次确认源文件健在且非空**（绝不删 Claude 原文件）；**源文件已被 Claude 删掉的归档副本永久保留绝不删**。
  - **手动按需入口**：`SessionManageMenu`（会话管理主菜单）有「归档此会话（永久保留）/取消手动归档钉住」（testid `session-archive-pin-btn`），调 `session_archive_set_pin`（立即同步拷贝或立即重评）与 `session_archive_get_info` 查询当前状态。
  - `archive_basename_for` 只取 basename 限安全字符 `*.jsonl` 防路径穿越；后台纯 OS 线程（不依赖 Tokio reactor，`catch_unwind` 保护）启动 5s 首扫 + 每 30s 本地扫描。
- **回放三级兜底**：`session.rs::read_session_replay_sync` 按 `live`（原文件存在）→ `archive`（飞流归档副本）→ `screen`（本地 `~/.nezha/projects/<pid>/screens/<tid>.txt` 清洗还原，经 `screen_snapshot_to_messages` 去 ANSI/转圈 spinner/Tip/状态栏行、相邻重行去重、`❯` 识别 user 段落）依次回落；`read_session_messages` 保持原签名不变供内部调用，新增 `read_session_replay` 返回 `{ messages, source }`；`SessionView.tsx` 调 `read_session_replay` 并按 `source` 显示 `session-source-banner` 来源提示条（screen 明确标注快照还原可能不完整）。
- **搜索兜底**：`is_allowed_session_search_path` 白名单根加入 `~/.nezha/session-archive`；`resolve_search_source_path_in` 在原路径 `canonicalize` 失败时解析归档同名副本并校验白名单；`search_session_texts` 对单条原/归档都缺失的路径用 `continue` 跳过而不再 `?` 中断整批；命中仍 push 原输入 `path` 保证前端映射不变。
- **`--resume` 恢复自动还原**：`pty.rs` `transcript_bytes` 在读取目标 transcript 字节数前，若目标文件不存在则调 `session_archive::restore_archive_to_path`——先拷到目标同目录临时文件再用 `fs::hard_link` 原子创建（目标已存在返回 AlreadyExists 不覆盖），还原成功后自然走原生 `--resume` 恢复完整上下文接着聊。
- **Claude 原生保留期（本机配置，非代码强写）**：用户拍板本机 `~/.claude/settings.json` 已设 `"cleanupPeriodDays": 3650`（10 年双保险，覆盖飞流外手动跑的 Claude 会话与 `history.jsonl`），修改前已 0600 备份原文件并保留全部 hooks/顶层键。开源代码不擅自强改用户全局 `settings.json`，仅在文档给出推荐设置说明。

### 后端性能

- **Tauri async 命令内禁止直接调用阻塞操作**——当前 `git.rs` 中所有命令（`git_status`、`git_log`、`git_push` 等）和 `fs.rs` 中的 `read_dir_entries`、`list_project_files` 虽标记为 `async fn`，但内部直接调用 `std::process::Command::output()` 等同步阻塞操作而未使用 `spawn_blocking`，会阻塞 Tokio 异步运行时。**新增 Tauri 命令凡涉及文件 I/O、进程启动、网络请求，必须包裹 `tokio::task::spawn_blocking`。**
- **持锁期间禁止执行 I/O**——`send_input`（pty.rs）在持有 `pty_writers` 锁期间执行 `write_all` + `flush`；`resize_pty` 在持有 `pty_masters` 锁期间执行 ioctl。应先 clone/取出资源再释放锁，或缩短临界区。
- **`read_session_messages` 必须保持流式逐行读取**——当前已在 `spawn_blocking` 中通过 `BufReader` 处理 JSONL，禁止回退为 `fs::read_to_string` 全量加载。
- **`list_project_files` 应合并 git 命令**——当前执行两次 `git ls-files`（tracked + untracked），可合并为 `git ls-files -c -o --exclude-standard` 一次完成。

### 安全

- **所有接受路径参数的 Tauri 命令必须验证路径合法性**——当前 `fs.rs` 已校验目标路径必须位于项目目录内，`git.rs` 已校验 `project_path` 为合法绝对路径；新增命令继续保持同等级别的路径约束，避免目录遍历。
- **Mutex 获取禁止裸 `.unwrap()`**——`TaskManager` 主体已迁移到 `parking_lot::Mutex`，但 `pty.rs` 中子进程句柄仍使用 `std::sync::Mutex` 并存在 `lock().unwrap()`；后续应继续收敛这类中毒风险点。

### 组件规模

- **单个组件文件不应超过 400 行**——新增功能优先往已有子目录（`app-settings/` / `project-rail/` / `new-task/` / `file-explorer/` / `file-viewer/` / `git-diff/` / `git-view/`）下沉，不要继续往已经偏大的根文件里塞。

---

## 终端性能红线（最高优先级，禁止破坏）

> 终端选区 / 输入 / 写入卡顿是 2026-03 ~ 2026-05 间反复调研、`sample` 实证、A/B 验证后才稳定下来的。下列配置全部是**已经付出过代价**的真因防线，任何改动**必须先验证不破坏它们**，否则会复发数月调研。

### 写入链路（前端 `useTerminalManager.ts` + 后端 `pty.rs`）

- **PTY 输出必须走 `tauri::ipc::Channel<String>`**——`run_task` / `resume_task` 的 `onOutput` 通过 Channel 直投 hook 的批量管道。**绝不**回退到 `emit("agent-output", ...)` 全局事件广播（会触发所有 `listen` 监听，导致每条输出 N 次 setState 重渲染）。
- **`useTerminalManager` 内的 buffer/ref + RAF 批量写入是关键**——onOutput 回调必须只 push 进 ref buffer，不能在回调里 setState。
- **`term.write()` 单次切片上限 64KB**——历史上删除过该切片改"一次性 flush"，结果切换任务 / handleTerminalReady flush 时 `term.write(N_MB)` 触发明显卡顿（[[terminal_raf_optimization]]）。保留 chunk 循环。
- **PTY 读取缓冲区 32-64KB**——`spawn_pty_reader` 缓冲区不要再小（4KB 会让 npm install 这种产生 25000+ 次事件发送）。

### IME / 选区路径（前端 `TerminalView.tsx` + `terminalShared.ts`）

> 锚点 commit：**`66f2bd0` (#195 "clean up terminal selection code")** —— 该 PR 已经做了 449 删 / 237 增（净删 212 行）的死代码清理，**整段 `attachMacWebKitTerminalGuard` 的当前形态不允许回退**。代码注释里已写完整演进史（inert → blur → disabled 的删改原因），改动前先读。

- **textarea 必须保留全套抑制属性**：`spellcheck=off / autocomplete=off / autocorrect=off / autocapitalize=off / inputmode="none"`。这套组合是 2026-05 sample 实证把 IME 主线程占用从 99.7% 压到 <5% 的**真因**（[[lag_investigation_2026_05_root_cause]]、[[lag_ime_2026_05_28_acceptable_baseline]]）。`inputmode="none"` 不可省——它截的是 `EditorState::stringForCandidateRequest` → `wordRangeFromPosition` → ICU 簇分析路径，是 spellcheck 三件套覆盖不到的独立入口。
- **拖选期 `textarea.disabled = true` 必须保留**，且**只在 `pointerSelecting=true` 期间**激活——扩大到 hover / 选区残留会破坏 IME 第一字符 / focus race。
- **禁止把 `disabled` 回退成 `textarea.blur()`**——blur 后 textarea 仍 focusable，RAF / xterm 内部回调会把焦点夺回，IME 又能查；`disabled` 才是硬性禁用。社区先例：xterm.js Discussion #5227。
- **WebGL renderer 加载必须保留 dev console log**——`loadAddon(webglAddon)` silent catch 曾把"WebGL 是否启用"变成黑箱，导致 V1/V2 IME 修复整段成为死代码。任何关键依赖的 silent catch 都必须配 dev-only log。
- **document 级 pointer/key handler 调用 `term.textarea.focus()` 前必须有 `pointerSelecting` / `terminalHasSelection` 守卫**（[[feedback_terminal_refocus_must_guard]]）——否则会从分支栏 popover、新任务输入框抢走焦点。

### 容器尺寸防御（前端 `terminalShared.ts::safeFit` + 后端 `pty.rs::resize_pty`）

- **`safeFit(fitAddon, term, container)` 的三道防御不可省**：
  1. `container.getBoundingClientRect()` 宽高任一为 0 → 跳过（容器在 `display:none` 子树里，多项目挂载日常状态）
  2. `fitAddon.proposeDimensions()` 返回非有限值 → 跳过
  3. `cols < 2 || rows < 2` → 跳过
- **Why**：`FitAddon` 在 0 尺寸容器上**不返回 NaN**，而是退化到 `Math.max(MINIMUM_COLS=2, Math.floor(0/cell)) = 2`。放过 → `resize_pty` → `SIGWINCH` → Claude Code 等全屏 TUI 按 `cols=2` 重排，buffer **永久打散成一字一行不可恢复**。
- **后端 `resize_pty` 必须保留畸形尺寸兜底**——前端三层防御漏掉的话也得在这里挡住，防御纵深不允许只剩前端一层。
- **窗口缩放保持原版的单链路实现**——ResizeObserver 50ms 防抖后执行 `safeFit` + `notifyResize`，不再叠加输出等待、方向相关顺序或只缩 xterm 的实验逻辑；同尺寸请求由后端 `pty_sizes` 去重。隐藏终端仍不得决定 PTY 尺寸。

### 禁止方向 / 禁止复活的死代码

- **不要 native swizzle** WKWebView 的 `NSTextInputClient` 协议方法（`characterIndexForPoint:` / `firstRectForCharacterRange:` 等）——用户已实测过、明确拒绝（[[feedback_no_native_ime_swizzle]]）。
- **不要 reintroduce 以下已在 `66f2bd0` 删除的死防线**（sample 实证全部无效）：
  - `inert` 终端外 sibling 子树（`macWebKitInertCounts` / `acquireInert` / `inertTerminalBranchSiblings`）——inert 只改交互语义，不改 RenderText 在 layout tree 的存在，hit-test 照样遍历
  - `.xterm-macos-ime-guard` class + `.xterm-rows { pointer-events: none }` CSS——WebGL 模式下 `.xterm-rows` 根本不存在
  - `MutationObserver` 拦截 `.xterm-rows` 子树
  - `TERMINAL_SELECTION_ACTIVE_EVENT` 广播 + `useTerminalSelectionActive` hook + `terminalSelection.ts`——`disabled` 升级后旁支防御不再需要，删了别加回
  - `user-select: none` 抑制 + `window.getSelection().removeAllRanges()` 联动
- **不要因"对症洁癖"剥离用户已实测有效的 mitigation**（[[feedback_respect_user_tested_mitigations]]）——CSS hint / HTML attribute / DOM flag 等 cheap defense-in-depth 即便理论上不命中当前瓶颈，已有实证就保留。

### 终端相关改动的验证流程（必须遵守顺序）

1. **30 秒 A/B 砍假设空间**：能否让用户切输入法 / 切显示器 / 切某个 toggle 来二分锁定路径？能做就先做。
2. **`sample <WebContent-pid> 8 -file /tmp/x.sample` 抓现场栈**——卡顿时现场抓，不要事后追忆。
3. **才轮到读源码推理 / 写理论调用链**。
4. 任何"理论上拦截了 X 路径"的修复，**必须有修复前后的 sample 数据对照**才算证实；只看"体感好了"会被同 commit 里别的真生效改动抢功。

> 跳过前两步直接进第三步，历史上已经导致 2 个月跑偏（[[feedback_diagnose_lag_priority]]）。

---

## 提交与 PR 规范

### 提交前流程（issue-first，硬性要求）

**在动手写代码 / 开 PR 之前，先在 GitHub 开 issue 作为提案，等 maintainer 明确批复（label `accepted` 或评论确认）后再开 PR。** 这是 nezha 的硬性流程，不是建议——绕过流程直接开 PR 的会被关掉，无论代码质量如何。

提案 issue 必须写清楚（请用 issue 模板）：

- **What — 你的想法**：要改成什么样。涉及 UI / 交互的，附草图、低保真 mockup、或对当前界面的标注截图。
- **Why — 动机和原因**：为什么要这样改、痛点是什么、触发场景。**涉及前端 / 产品交互的改动这一条尤其严格**——不能只写"我觉得 X 更好看 / 更好用"，要写清「当前体验在哪个场景下有什么问题」「期望的行为是怎样」「为什么这个改法优于其他备选」。
- **Scope — 影响面**：会动到哪些模块 / 文件，会不会破坏现有功能，是否触及[终端性能红线](#终端性能红线最高优先级禁止破坏)。

> 提案目的是让 maintainer 在你写代码前确认「这事值得做 + 这个改法是对的」，避免 PR 写完才发现方向不对、被整段推翻。也防止多人撞车做同一件事。

**可跳过 issue 直接 PR 的例外**（仅限以下）：
- typo / 文档错别字 / 注释纠正
- 1–2 行的明显小 bug 修复（PR 描述里说明清楚为什么不需要 issue）
- maintainer 本人的 PR

### PR 截图 / 录屏要求（前端 / 产品改动必须）

任何涉及 UI、视觉、交互变化的 PR，**正文必须附前端截图**，缺图的 PR 不予 review。要求：

- **改前 vs 改后对照**：上下或并排放置，标注差异。
- **多状态覆盖**：默认 / hover / focus / 选中 / 禁用 / 加载中 / 空态 / 错误态——凡是改动会影响到的状态都要给一张。
- **暗色 + 亮色主题各一张**（nezha 支持 `dark` / `midnight` / `light` / `eyecare` 四种主题，至少覆盖暗色和亮色各一）。
- **动效 / 交互**：用 GIF 或短屏幕录制（≤10s），静态截图无法表达过渡 / hover / 拖拽行为。
- **响应式**：如果改动涉及面板可缩放区域，附窄 / 宽两种尺寸的截图。
- **截图里如出现私有项目名、token、邮箱等敏感信息，请打码再贴**。

纯后端 / 纯重构 / 纯测试 / 纯文档改动可跳过截图，但 PR 描述里说明「无 UI 改动」一句话。

### 提交信息

遵循 [Conventional Commits](https://www.conventionalcommits.org/)：`<type>(<scope>): <subject>`

- 常用 type：`feat` / `fix` / `chore` / `style` / `refactor` / `docs` / `perf`
- 常用 scope（参考历史 commit）：`agent` / `git` / `terminal` / `settings` / `notification` / `rail` / `hooks` / `window` / `theme` / `shortcuts` / `markdown` / `project`
- subject 用祈使句、小写开头、不加句号

示例（来自历史）：`fix(git): unstage before first commit and auto-collapse dirs once`、`feat(notification): poll for new notifications every 6h`、`fix(terminal): allow native selection while agent runs`。

### 一个 PR 只解决一件事（单一职责）

- **不要在一个 PR 里同时混杂**：bug 修复 + 新功能 + 重构 + 样式调整。各自开 PR。
- 顺手发现的小问题**开新 PR**，不要塞进当前分支——除非该修复是当前 PR 的必要前置，且需在描述里说明。
- 改动跨子系统（前端 + 后端 + hook）时，看一下能否按"feature vertical slice"拆分：能拆就拆。
- 例外：纯机械的命名 / 移动 / 类型整理可以合并进相关功能 PR，但要在 body 里指出。

### PR 标题与正文

- 标题与 commit message 同风格（一行 Conventional Commits，<70 字符）。
- 正文写**为什么**（动机 / 取舍 / 上下文），不写**做了什么**——diff 已经说明。
- 涉及终端 / IME / 选区 / 性能时，正文必须给出验证证据（A/B 结果、sample 截取、profiler 数据），不能只写"测试通过"。

---

## 开发流程 Checklist（写代码前过一遍）

**写前端组件前：**
- [ ] 不写 `style={{}}`，样式进 `src/styles/` 模块
- [ ] UI 原语用 Radix / `lucide-react`，不用原生 `<select>` / `<dialog>` / 自实现
- [ ] 高频回调（PTY 输出、滚动）不直接 setState，用 ref + RAF 批量
- [ ] 长列表（>1000 条）考虑虚拟滚动
- [ ] 改动涉及 `TerminalView.tsx` / `terminalShared.ts` / `useTerminalManager.ts` → **先过终端性能红线章节**

**写 Tauri 命令前：**
- [ ] 路径参数 → canonicalize + starts_with 校验
- [ ] 文件 I/O / 进程 / 网络 → `tokio::task::spawn_blocking` + `kill_on_drop(true)` + `timeout`
- [ ] 读大文件 → 流式，禁止 `fs::read_to_string` 全量加载；`read_file_content` 硬限 2 MB
- [ ] 持锁期间不做 I/O，先 clone / drop guard
- [ ] Mutex 用 `parking_lot::Mutex`，不裸 `.unwrap()`
- [ ] 新命令在 `lib.rs::invoke_handler!` 注册；用 `invoke<ReturnType>()` 类型化

**改数据 schema 前：**
- [ ] `types.ts` 和 `storage.rs` Task 结构体同步更新，否则新字段静默丢失
- [ ] 字段重命名写迁移——`~/.nezha/` 是用户数据，不能静默损坏

---

## 会话自动发现

后端监听智能体创建的新会话文件：
- **Claude Code**：`~/.claude/projects/<encoded-path>/*.jsonl`

会话通过项目路径、提示词文本和创建时间戳与任务进行匹配。兜底方案是从智能体退出时打印的终端输出中提取会话 ID。这是 UI 在无需直接 API 集成的情况下，将已启动进程与其会话日志关联起来的实现方式。
