<p align="center">
  <img src="docs/images/logo.png" alt="Nezha Logo" width="150" />
</p>

<h1 align="center">哪吒(Nezha): 三头六臂，并发编程</h1>

## 关于这个 fork

本仓库是 [hanshuaikang/nezha](https://github.com/hanshuaikang/nezha) 的 fork，同样以 GPL-3.0 分发。

### 新增与改动

| 改动 | 说明 |
| --- | --- |
| Kimi 支持 | 启动、会话绑定、恢复、会话回放 + Tokens |
| 终端缩放 | 保持原版的 xterm + PTY 同步缩放，移除会触发额外重画的定制逻辑 |
| 终端跳转 | `Cmd + ↑↓` 与右上角按钮跳到顶 / 底 |
| 会话流转 | 回放、导出 Markdown、Fork、流转给另一个 agent |
| 任务状态 | 状态语义重新定义，列表按「等你 / 待恢复」分组 |
| 快捷指令 | 按类型与范围管理预设，可自动回车 |
| 项目栏 | 可收起；未读徽章 + Dock 徽章 |
| 用量统计 | TPS / token 全部自算，不依赖外部程序 |

<p align="center">
  专为 AI 编程量身打造的轻量级跨平台IDE 
</p>

<p align="center">
  多项目工作区, 快速切换多个项目下的 AI 会话 · 实时终端 · 会话自动发现 · 原生 Git 集成 · Git Worktree 支持 · 轻量级代码编辑器 · Skill 管理 
</p>
<p align="center">
  <a href="https://github.com/hanshuaikang/nezha/actions/workflows/checks.yml"><img alt="Checks" src="https://img.shields.io/github/actions/workflow/status/hanshuaikang/nezha/checks.yml?label=checks"></a>
  <a href="https://github.com/hanshuaikang/nezha/releases"><img alt="Release" src="https://img.shields.io/github/v/release/hanshuaikang/nezha"></a>
  <a href="https://github.com/hanshuaikang/nezha/stargazers"><img alt="Stars" src="https://img.shields.io/github/stars/hanshuaikang/nezha"></a>
</p>

<div align="center">
  <table>
    <tr>
      <td align="center">
        <a href="https://www.producthunt.com/products/nezha-2?embed=true&utm_source=badge-featured&utm_medium=badge&utm_campaign=badge-nezha" target="_blank" rel="noopener noreferrer">
          <img alt="NeZha - Run multiple AI coding agents across projects | Product Hunt" src="https://api.producthunt.com/widgets/embed-image/v1/featured.svg?post_id=1120473&theme=light&t=1775898930608" width="150" height="48" />
        </a>
      </td>
      <td align="center">
        <a href="https://hellogithub.com/repository/hanshuaikang/nezha" target="_blank" rel="noopener noreferrer">
          <img src="https://abroad.hellogithub.com/v1/widgets/recommend.svg?rid=4dd4bd67871b461fa8bd3641d803db05&claim_uid=uT2Sc8Xli4PUA76&theme=neutral" alt="Featured｜HelloGitHub" width="155" height="48" />
        </a>
      </td>
    </tr>
  </table>
</div>

<p align="center">
  <img src="docs/images/index.gif" alt="Nezha 产品图" width="80%" />
</p>

Nezha 是一款专为 AI 编程打造的跨平台轻量级 IDE。它把多项目管理、任务生命周期追踪、原生终端体验、Skill 管理、Git Worktree、会话回放、代码浏览和完整 Git 工作流整合到同一个界面里，让你不必在终端、编辑器、Git 工具和会话记录之间来回切换。只需要通过鼠标点击，就可以瞬间切换到不同的项目或任务。安装包只有 7M 大小。


[**English Documentation**](./README_EN.md)

## 为什么是 Nezha

传统的 IDE 和 VS Code 这样的编辑器本质上是以开发者为核心设计的，在古法编程时代，插件系统，重构，变量联想等诸多功能都是为了提升效率而设计的。而现在人写的代码越来越少, AI 写的代码越来越多，写代码本身开始变成一件可以并行的事情，这在以前是不敢想象的事情，但是人的注意力是有限的，如何快速跟踪多个项目的任务，就是哪吒想要解决的事情。

哪吒以 Agent 优先设计，内置终端直接集成原生 Claude Code 和 Codex。并在此之上集成 任务系统，Git, Git Worktree, 终端和代码编辑器。使得对于轻度需求无需打开笨重的 IDE 即可完成任务下发，代码 Review，代码提交等操作的闭环，而且不会打断你在其他项目进行中的工作。


## 安装 Nezha
在使用哪吒之前你需要先安装好 Claude Code / Codex, 初次安装会遇到"“NeZha”已损坏，无法打开。 你应该将它移到废纸篓。"。这是由于安装包未签名导致的，执行以下语句即可:

``` bash
xattr -rd com.apple.quarantine /Applications/nezha.app
```

## 核心功能
- 在单个应用内同时管理多个项目下多个 Claude Code 和 Codex 会话, 提升你的 5 倍编程效率，释放你的注意力。
- 自带通知提醒，当 Claude Code 和 Codex 需要人工介入时, 会自动弹出消息和应用角标提醒。
- 可视化会话，你可以直接在页面上可视化查看你和 Claude Code / Codex 每一次的会话详情，并随时 Resume 任务。
- 精选打磨的 UI 风格，内置白天, 黑夜 和 护眼模式。
- 原生集成 Git, 支持 AI 生成 Git Message, 同时底层支持 Git Worktree 的开发方式。
- 原生集成轻量级代码编辑器和 Markdown编辑器，支持所有常见编程语言代码高亮。
- 支持 Skill 管理, 你可以通过软链的方式集中管理你的所有本地 Skill


## 🌟 功能概览

### 🗂️ 多项目工作区

> **多项目工作区, 右侧侧边栏可以快速在多个项目间切换**

通过左侧的项目侧边栏,  你可以快速在多个工作区之间切换。

<p align="center">
  <img src="docs/images/workspace.png" alt="工作区" width="48%" />
  <img src="docs/images/switch-project.png" alt="切换项目" width="48%" />
</p>

### 📊 会话管理
在之前终端的会话一旦结束就只能 resume 才能看到，而在 Nezha 中, 会话结束之后会自动可视化会话内容, 方便你回顾，你还可以置顶重要的会话

<p align="center">
  <img src="docs/images/task.png" alt="任务视图" width="90%" />
</p>


### 📝 内置代码编辑器与MarkDown编辑器

内置代码编辑器, 支持所有常见编程语言的语法高亮，Markdown 也支持预览。

<p align="center">
  <img src="docs/images/code.png" alt="代码浏览" width="48%" />
  <img src="docs/images/markdown.png" alt="Markdown 编辑器" width="48%" />
</p>

### 🌳 Git 集成

支持一键创建分支，AI 生成 Git Message, 支持 CodeReview 视图, 应用内直接集成 Git Worktree 的开发方式


<p align="center">
  <img src="docs/images/git.png" alt="Git 集成" width="90%" />
</p>

### 🎨 精心打磨的 UI 风格，支持白天和黑夜模式和护眼模式

<p align="center">
  <img src="docs/images/dark.png" alt="Dark Theme" width="30%" />
  <img src="docs/images/light.png" alt="Light Theme" width="30%" />
  <img src="docs/images/eyecare.png" alt="Eye Care" width="30%" />
</p>

## 开发与构建

本仓库是 macOS（Apple Silicon）优先的个人 fork，上游以 GPL-3.0 分发。Windows、Linux 和移动端支持已移除。`main` 是主线，版本分支按版本号命名，完成后合回 `main`。

当前工程规范见 [`AGENTS.md`](./AGENTS.md)，任务状态见 [`docs/状态机.md`](./docs/状态机.md)，Hook 细节见 [`knowledge/references/agent-hooks-support.md`](./knowledge/references/agent-hooks-support.md)。

### 分支与发版

- 版本号需要同步修改四处：`package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`。
- 发版流程：推送版本分支 → 快进合并 `main` → 创建 annotated tag → 用签名 DMG 执行 `gh release create <tag>`。
- 发布说明沿用 `v1.1.0` / `v1.2.0` 的格式，不添加“已知限制”段落。

### 签名打包

必须带 `FORK-tools/tauri.signing.json` 构建。直接运行 `pnpm tauri build` 会产出 ad-hoc 签名包，cdhash 每次变化，导致完全磁盘访问、屏幕录制等 TCC 授权失效。

`dist/assets` 有 1500+ 个文件，标准 `beforeBuildCommand` 可能被批量删除保护拦住。将前端产物构建到临时目录，并合并两个 Tauri 配置：

```bash
pnpm exec tsc
pnpm exec vite build --outDir /tmp/nezha-signed-dist --emptyOutDir
pnpm tauri build \
  --config FORK-tools/tauri.signing.json \
  --config '{"build":{"beforeBuildCommand":"","frontendDist":"/tmp/nezha-signed-dist"}}'
```

签名配置只保存在本地忽略文件中，不要提交到公开的 `tauri.conf.json`。Tauri 不读取 `.env` 里的 `APPLE_SIGNING_IDENTITY`，显式 `--config` 才是可靠方式。更换签名证书后需要重新授权一次。

验证签名：

```bash
app=src-tauri/target/release/bundle/macos/NeZha.app
codesign --verify --deep --strict "$app"
codesign -dv --verbose=4 "$app" 2>&1 | grep -E 'Identifier=|Authority=|TeamIdentifier=|flags='
codesign -d -r- "$app" 2>&1
codesign --verify --verbose=2 src-tauri/target/release/bundle/dmg/NeZha_*.dmg
```

期望看到 `Apple Development` 证书、对应 Team ID、`flags=0x10000(runtime)`，并且 designated requirement 基于 bundle id + 证书，而不是 cdhash。

替换已安装应用前先退出进程，不要直接 `rm -rf`：

```bash
osascript -e 'tell application id "com.hanshutx.nezha" to quit'
pgrep -fl '^/Applications/NeZha.app/Contents/MacOS/nezha'   # 必须为空
mv /Applications/NeZha.app /tmp/NeZha-prev.app
ditto src-tauri/target/release/bundle/macos/NeZha.app /Applications/NeZha.app
codesign --verify --deep --strict /Applications/NeZha.app
cmp src-tauri/target/release/bundle/macos/NeZha.app/Contents/MacOS/nezha \
    /Applications/NeZha.app/Contents/MacOS/nezha
open -a /Applications/NeZha.app
```

启动确认正常后，用 `/usr/bin/trash /tmp/NeZha-prev.app` 清理临时副本。

### 常见构建问题

- **esbuild 构建脚本未批准**：`pnpm-workspace.yaml` 被有意忽略。新环境需要确认 `allowBuilds.esbuild: true`，否则 `pnpm tauri build` 会在 Rust 编译前退出。
- **不要使用现成的 `.icns`**：项目位于 `~/Downloads` 时，tauri-bundler 复制 `.icns` 会返回 `EPERM`。`tauri.conf.json` 使用 `icons/icon.png`，保持从 PNG 打包。
- **DMG 挂载残留**：`bundle_dmg.sh` 失败会留下挂载的临时镜像，后续构建只报无细节的错误。用 `ls /Volumes/ | grep -i dmg` 查找，再 `hdiutil detach` 卸载。

### Kimi 约束

Kimi 的启动、恢复、会话绑定、回放和 token 统计均已支持，但有几条硬约束：

- 启动使用 `kimi --auto`，恢复使用 `kimi --session <id> --auto`，并且必须在原工作目录执行。
- Kimi 会话 id 恒为 `session_<uuid>`（会话目录名），不是 Claude 的裸 UUID；起进程前要校验格式和目录是否存在。
- 优先使用 Kimi hook（`SessionStart` 携带 `session_id`），不要依赖会被裁剪的 `session_index.jsonl`；`wire.jsonl` 通过会话目录反查，而不是索引。
- 注入 `~/.kimi-code/config.toml` 后必须保证 TOML 合法；不要添加 `matcher`，Kimi 会把它当作正则。
- 回放从 `turn.prompt` 取用户消息，从 `context.append_loop_event` 累积内容直到 `step.end`；Ctrl-C 可能没有 `step.end`，EOF 时要 flush 尾部。
- 统计 token 时跳过 `usageScope == "session"` 的累计值；TPS 直接读 `step.end` 的 `llmFirstTokenLatencyMs` 与 `llmStreamDurationMs`。
- 跨 agent 的 hook 事件不能覆盖父任务的 Kimi 会话，必须先按 payload 识别 agent。
- 暂不支持 Kimi 作为 fork 来源/目标、流转目标或上下文压缩。

### 未完成事项

- **公共右键菜单组件（#234）**：任务列表菜单已存在，但增加第三个入口前应先抽出公共组件。
- **主题导入（#175）**：基于现有 CSS 变量和四套内置主题，支持带校验的 JSON / CSS 主题导入。
- **Pi 接入**：覆盖启动、权限、会话绑定、恢复、回放、token、图标和各处入口。
- **自定义动画**：将项目栏写死的挥手 GIF 换成可配置的图片 / 精灵表动画。
- **模块化**：将 Kimi、快捷指令、流转、屏幕历史等做成设置中可开关、按需加载的模块。

## 🙏 鸣谢

Nezha 的诞生离不开以下优秀的开源项目，向它们致敬：

- [Tauri](https://github.com/tauri-apps/tauri) - 构建更小、更快、更安全的桌面应用
- [React](https://github.com/facebook/react) - 构建用户界面的 JavaScript 库
- [xterm.js](https://github.com/xtermjs/xterm.js) - 强大的 Web 终端组件
- [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme) - 文件浏览器使用的文件与文件夹图标

感谢以下自媒体对本项目的关注和转发(以下排名不分先后), 大家感兴趣的话可以关注下他们 ～

| 平台 | 账号 |
| --- | --- |
| 推特 | [@aigclink](https://x.com/aigclink)、[@QingQ77](https://x.com/QingQ77)、[@ilovek8s](https://x.com/ilovek8s) |
| 公众号 | 码问 |


### 👬 友情链接
<a href="https://linux.do">Linux.do</a>
