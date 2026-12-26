<p align="center">
  <img src="docs/images/logo.png" alt="FlowRouter Logo" width="128" />
</p>

<h1 align="center">FlowRouter (飞流) — One Entry, Routed to the Right Session, Model, and Tools</h1>

<p align="center">
  A macOS workspace for Claude Code with a unified dispatcher, two-tier model routing, self-memory, audited capabilities, and autonomous budget-unlimited multi-model workflows.
</p>

## About

**FlowRouter (飞流)** is an open-source fork of [hanshuaikang/nezha](https://github.com/hanshuaikang/nezha), distributed under GPL-3.0. It builds on native Claude Code terminal sessions with multi-project task management and adds one central idea: **every request enters through one dispatcher, which routes it to the right session, picks an appropriate model tier, mounts only relevant rules and capabilities, and turns mistakes into reusable memory.**

- Only the display brand changes. The data directory stays `~/.nezha` and the bundle identifier stays `com.hanshutx.nezha`, so existing projects, tasks, rules, and logs remain intact.
- Focused on macOS (developed and verified on Apple Silicon). Requires Claude Code CLI ≥ 2.1.110 (`node` on `PATH`).

[**中文使用与配置指南（Detailed Setup Guide）**](./docs/使用与配置指南.md) · [**中文文档**](./README.md) · [Engineering guidelines (`AGENTS.md`)](./AGENTS.md) · [Task state machine](./docs/状态机.md) · [LICENSE](./LICENSE)

## Key Features

### 1. Unified Dispatcher (`⌘K`)
- The unified-entry input box sits at the bottom of the right-hand **统一会话 (Unified Session)** panel (`⌘K` expands and focuses it; **Enter sends directly**, Shift+Enter inserts newline). It routes to continue an active session, wake a sleeping session, create a new one, or fork. Auto-jump is on for normal smart dispatch with focus-steal protection and a 5s Undo banner.
- The timeline records **only conversations originating from the unified entry** (question quote + reply), not turns you type directly into a terminal. Per-task FIFO queue with visible position and cancel that **never presses Enter when a session is `input_required`**.
- **"Reply continue" (回复继续处理) & multi-turn follow-up lock**: each card has a `回复继续处理` button. Clicking it shows a quote bar above the composer and locks subsequent follow-ups to that exact session or collab orchestrator (FIFO queued while busy, `--resume` wake when sleeping, **no LLM re-routing, no screen jumps, focus stays in the input**); follow-ups display `↩ 回复：…` lineage. Click `×` on the bar to return to normal smart routing. Asking about a collab in the unified input (e.g. `给协同说 …` or natural follow-ups) forwards to the collab orchestrator and posts its reply right in the right timeline.
- Explicit overrides always win: `/new`, `@Project`, `#keyword`, `/fork`, `/fast`, `/deep`, `@model:<id>`. Control tokens are stripped before reaching Claude's TUI. Low-confidence router picks that already point to a concrete session continue that session rather than spawning a new one.

### 2. Two-Tier Model Routing by Difficulty
- **Fast / Basic tier** (default: DeepSeek via CC Switch aggregation) for Q&A, small fixes, router decisions, naming, worklogs, and review summaries.
- **Deep / Advanced tier** (default: Kimi) for complex refactors, cross-module work, and Planner/Reviewer roles.
- New tasks auto-select a tier from difficulty 1–5 (default thresholds: 1–3 → fast, ≥4 → deep), falling back safely to standard (fast model) on router errors. Explicit `/fast` / `/deep` always overrides; resuming an existing session keeps its model.

### 3. Multi-Project Workspace & Flicker-Free Terminal
- Collapsible project rail (48px icon rail / 220px drawer) with a persistent “FlowRouter / 飞流” brand mark, custom avatars/colors, event-driven active project reordering, drag-to-reorder, unread & Dock badges, Git Worktree tasks, prompt presets, and session handoff/Fork/Markdown export.
- Tuned xterm.js integration with **three-layer protection against duplicate redraws**: frontend `createFitStabilizer` size confirmation + a 300ms Rust PTY resize coalescing gate + two-phase WebGL glyph atlas refresh. Switching tasks or resizing no longer floods scrollback with repeated Claude frames.

<p align="center">
  <img src="docs/images/workspace.png" alt="Workspace" width="48%" />
  <img src="docs/images/switch-project.png" alt="Switch Project" width="48%" />
</p>

### 4. Git, Code Viewing & Session Replay
- Branches, staged/unstaged diffs, commit history & commit diffs, single-file discard, push/pull, AI commit messages & task names.
- Visual session JSONL replay, Markdown export, Fork from any task, syntax-highlighted code and Markdown viewers, light/dark/eye-care themes.

<p align="center">
  <img src="docs/images/git.png" alt="Git Integration" width="48%" />
  <img src="docs/images/markdown.png" alt="Markdown Preview" width="48%" />
</p>

### 5. Self-Memory & Rule Loop (“自主与记忆” panel, Brain icon)
- **Worklogs**: incremental Markdown summaries generated on task exit, `SessionEnd`, or idle `Stop` debounce (new hook events cancel the timer), with versioned backups; trivial tasks short-circuit locally without model calls.
- **Error fingerprints & rules**: normalized error signatures deduplicated by version; recurring failures and user corrections become rule candidates with merge, 30-day suppression, version history/rollback, and manual-rule protection.
- **Safe injection**: `CLAUDE.md` managed block (skips pure `@AGENTS.md` pointer files with zero byte changes, halts on manual-edit hash conflicts with explicit resolution) kept mutually exclusive with dynamic `UserPromptSubmit` hook retrieval. Injected context is keyword-scored, content-hash deduplicated, and filtered for prompt-injection phrases; hooks acquire an atomic `wx` lock across all 7 events.

### 6. Audited Capability Loop (Discover → Audit → Install/Rollback → On-Demand Mount)
- **Local catalog**: read-only scan of local Skills, MCP servers (env **key names only**, never token values), and plugins.
- **Free external sources**: Official MCP Registry, npm, GitHub public repos (auto-uses local `gh auth token` or `GITHUB_TOKEN`/`GH_TOKEN` to avoid rate limits), and cached local marketplaces (24h cache, per-source failure isolation). Web HTML search is opt-in and never auto-installs.
- **Four gates**:
  - **G0 static scan**: script vs Markdown weighting and warning-context downgrading; hard red lines (credential exfiltration combo, `rm -rf ~` in scripts, `curl | bash`, zero-width injection) produce `reject` with **no force-install button**.
  - **G1 independent model reviewer** via `--json-schema` (skipped when G0 hard-rejects; `unreviewed` external packages cap at `needs-confirmation`).
  - **G2 sandbox probes** run code **only** on clean static verdicts: `env_clear` whitelisted env with placeholder secrets, isolated `HOME`/`TMPDIR`, timeouts, process-group SIGKILL, and real MCP `initialize` → `tools/list` handshake.
  - **G3 confirmation card** before installing non-auto-L1 items. npm MCP packages are downloaded by exact version tarball so G0/G1 inspect real source while runtime runs pinned `pkg@version` (no `npm install` / lifecycle scripts executed).
- **Safe lifecycle**: TOCTOU content-hash re-check on install, up to 3 retained history versions for instant rollback, uninstall moves packages to `~/.nezha/trash/`, only managed symlinks tracked in `links.json` are touched.
- **AI Skill generation**: generate a Skill from a goal → G0 audit → sandboxed whitelisted test command → install as `experimental` after your confirmation.
- **Task-level on-demand mounting**: up to 3 keyword-matched managed capabilities per task via `--plugin-dir` (parent plugin layout) and per-task `mcp.json` (0600, declared env vars only, missing required env skipped). Tool subsets go into per-task `--settings` `permissions.deny` — never polluting project `.mcp.json` or shared settings, and `--strict-mcp-config` is **off** by default.

### 7. Living Docs & Insights
- **Living docs** edit only whitelisted prose docs (`README.md`, `README_EN.md`, `CHANGELOG.md`, or user-added `docs/*.md` with `autoUpdate` opted in) — never `AGENTS.md`, `CLAUDE.md`, or `docs/状态机.md`. Edits require deterministic triggers, unique exact `oldString` matches, length/injection guards, backups preserving permissions, **no auto git commit**, one-click restore, and drift scanning.
- **Insights tab** computes deterministic aggregates straight from event logs (completion rate, routing accuracy, model A/B success rates, rule/capability funnels, top error fingerprints, daily trend) that match hand-counted events. Review proposals send **aggregates only** to the fast model and require explicit user adoption (writes to a backlog / proposed rules, never auto-editing code). Export redacted JSONL or Markdown reports.

### 8. Multi-Model Collaboration (Budget-Unlimited, On by Default, Hands-Off Autonomy)
- **On by default, natural language, no commands needed**: complex new requests (difficulty ≥ 4 / high risk) automatically enter Planner → Executor → cross-model Reviewer and run continuously without a confirmation modal; `/collab` / `--workflow` remain supported but optional. Explicit natural-language model or workflow choices always win.
- Planner (read-only headless with project brief) → Executor (real Claude task) → cross-model Reviewer (fresh context, never Executor chain-of-thought) → auto fix rounds (default 10, configurable 0–50).
- **No budget pauses, keep going without clicking "continue"**: time, token and cost budgets **never pause a run** (no "extend budget" prompts). Planner/Reviewer timeouts auto-retry with backoff; interrupted sub-agents auto-wake; 15-minute zero-progress watchdog self-nudges (up to 2 times) before escalating; non-manual pauses auto-resume after restart. Manual control buttons (pause orchestration / finish with state / cancel) are **collapsed by default** under a tiny manual-control toggle.
- **Only stops and notifies you when a human decision is genuinely needed** (repeated model-source failures, prolonged zero progress after self-healing, sub-agent `input_required` persisting 60s, or repeated delivery failure), pushing a reminder to WeChat/Feishu. **For a sub-agent question card, you just answer the question in the window and the run auto-continues — no resume button click needed.**
- **Collab hub lives in the main "会话" (Session) view**: the left list holds clean collab hub rows plus collapsed subtask groups. Clicking a collab hub row opens that collab's full-size chat session in the main **会话** tab (conversation thread + fixed bottom input, status, run switcher and sub-agent chips), with `steerFromUser` dispatching gentle or urgent instructions to sub-agents. **Asked inside this session view, replies stay right in this session's thread — never mirrored into the right unified chat panel.**
- **Automatic parallel worktrees and workspace merge (commits are yours to decide)**: independent subtasks run in isolated worktrees; on completion their changes are **atomically applied into the main working tree without committing or moving `HEAD`**. Saying “提交” in the input box triggers commit + safe worktree cleanup.

### 9. WeChat & Feishu Remote Entry (Both connect directly to the Unified Entry · Settings → 远程入口)
- **Single convergence point `remote_hub` — no separate cc-connect Claude sessions**: both WeChat (native Rust iLink long-poll) and Feishu (native WebSocket with `unifiedHubMode=true`) feed `remote_hub.rs` → `dispatcher_decide` → the desktop singleton `DispatchExecutor` (same FIFO queues, resume, model routing and capability mounting). Completed replies (`Stop`) are sent back to the originating chat by taskId FIFO, with no `*model tokens ctx%` footers.
- **Text, quoted text, voice-to-text and images on both channels**: images are downloaded (WeChat CDN AES-128-ECB decryption in pure Rust; Feishu message resource API), saved privately under `~/.nezha/remote-hub/attachments/` (0600) and passed to Claude Code's `Read` tool.
- **Full-access mode by default, `rm` auto-routed to Trash — zero prompts in daily use**: sessions start/resume with `--permission-mode bypassPermissions` and `NEZHA_SMART_PERM=1`; a PreToolUse hook allows all routine operations **and rewrites `rm` to move targets into macOS Trash (`~/.Trash`)** instead of deleting permanently. For non-full-access sessions only, plain-text replies `允许` / `拒绝` still work on verified live `permission_prompt` screens (never on question menus; `card.action.trigger` never needed).
- **No-button follow-up auto-detection on WeChat / Feishu**: pure-text chats have no reply button, so routing automatically decides **related to the previous turn vs. a new request**. Within **15 minutes** in the **same `(channel, chatKey)`** (strictly isolated from other chats or desktop activity), follow-ups like “那二级呢？” / “改成 5%” continue the previous session, while unrelated new requests start/route normally (`/new` always forces a new session). For **10 minutes** after a collab-orchestrator exchange, prefix-free follow-ups are auto-classified and routed back to the right collab orchestrator.
- **Fail-closed sender whitelists & strict queue pairing**: Feishu `allowedUserOpenIds` and WeChat `allowedUserIds` restrict access to your own accounts. Queued items only register reply expectations once actually delivered to the PTY (or resumed), preventing cross-paired replies.
- **Process boundary & first-run setup UX**: native WeChat/Feishu adapters live inside the FlowRouter process (online when minimized or window-closed to Dock; paused only while fully quit with `⌘Q`, auto-reconnecting on relaunch). The Remote panel under Settings (设置 → 远程入口) shows read-only status with no toggles once configured, and shows first-time setup forms only until credentials are saved. Never share one WeChat token or Feishu `app_id` between this app and another bot host (e.g. `cc-connect`).

## Installation & Quick Start

Full setup details (model credentials, WeChat/Feishu onboarding, whitelist auto-lock, backup & uninstall) are in the [**Setup & Configuration Guide (中文)**](./docs/使用与配置指南.md). Short version:

1. **Prerequisites**: macOS, Node 20+ & pnpm 9, Rust stable, and **Claude Code ≥ 2.1.110** working in your terminal (`claude`). Authentication uses whatever makes Claude Code itself work (Anthropic login, `ANTHROPIC_BASE_URL`/`ANTHROPIC_AUTH_TOKEN` in `~/.claude/settings.json`, or CC Switch). **FlowRouter never stores your model API keys** — it only passes `--model` and `CLAUDE_CODE_SUBAGENT_MODEL` to Claude Code.
2. **Build & run locally**:
   ```bash
   pnpm install
   pnpm tauri dev                     # dev mode
   # or build .app:
   pnpm build && pnpm tauri build --bundles app
   ```
   Bundles appear at `src-tauri/target/release/bundle/macos/FlowRouter.app` (ad-hoc signed unless you supply your own signing config below). If macOS blocks an unsigned DMG/bundle, run `xattr -rd com.apple.quarantine <path>`.
3. **Private config lives outside the repo**: all runtime settings and secrets are written under **`~/.nezha/`** (0700 dirs / 0600 files — model policy `models.json`, WeChat `channels/wechat/`, Feishu `channels/feishu/`, remote hub `remote-hub/`). Nothing is stored in the repository, and the app **does not read a project `.env`** for credentials. Reference templates (no real secrets) are in [`docs/examples/`](./docs/examples/). `.gitignore` already excludes `.env*`, `FORK-tools/`, `*.p12` and `*tauri.signing.json`.
4. **Optional remote entry (Settings → 远程入口)**: the panel only shows first-time forms when a channel is **not yet configured** (otherwise read-only status, zero toggles):
   - **WeChat**: native iLink long-poll (text, quoted text, voice-to-text, images with CDN AES decryption). Either click “从本机 cc-connect 导入” to copy token + cursor from `~/.cc-connect/config.toml` (read-only on cc-connect — you must then disable that `weixin` platform in cc-connect yourself to avoid two pollers competing), or paste an existing iLink token. With an empty allowlist, a 10-minute owner lock window opens: your first message to the bot automatically becomes the only allowed sender.
   - **Feishu**: native WebSocket (`unifiedHubMode=true`) for your own self-built app bot (`im.message.receive_v1` via long connection, `im:message` + `im:resource` scopes). Plain-text replies only — **no `card.action.trigger` card callback needed**. Within 10 minutes of saving, send the bot one DM and your app-scoped `open_id` is automatically locked in as the sole whitelist entry. Never attach the same `app_id` to two long-connection clients (Feishu load-balances events across connections and messages get split).

## Smart Permissions (On by Default)

- Default permission mode is **智能放权** (`full_access` label): routine file reads/edits, builds, tests and normal git commands are auto-allowed by a `PreToolUse` hook with no prompts. Only sensitive actions (deleting files with `rm`, `sudo`, `git reset --hard` / `push -f`, `pkill` / `kill -9`, `curl | sh`, writes to `/etc` or `~/.ssh`, etc.) trigger a permission prompt.
- Reply `允许` (allow), `全部允许` (allow all for session) or `拒绝` (deny) in WeChat/Feishu to approve sensitive prompts in plain text — only while the task is genuinely in `permission_prompt` state. Interactive AI questions (`AskUserQuestion`) are never auto-answered and never accept remote approval keystrokes.
- Choose `每次询问` (`ask`) in the task permission selector to be asked for everything.

## Development & Signed Builds

### Commands

```bash
pnpm install
pnpm lint            # ESLint, zero warnings
pnpm test            # Vitest
RUSTFLAGS="-D warnings" cargo test --manifest-path src-tauri/Cargo.toml --all-targets
```

### Signed Build (Keep TCC Permissions Stable)

Pass a **local, untracked** signing config so macOS TCC grants (Full Disk Access, Screen Recording) do not reset on every ad-hoc cdhash change. Copy `docs/examples/tauri.signing.example.json` to `FORK-tools/tauri.signing.json` (the whole `FORK-tools/` directory is git-ignored) and fill in **your own** identity from `security find-identity -v -p codesigning`:

```bash
pnpm exec tsc
pnpm exec vite build --outDir /tmp/nezha-signed-dist --emptyOutDir
pnpm tauri build --bundles app \
  --config FORK-tools/tauri.signing.json \
  --config '{"build":{"beforeBuildCommand":"","frontendDist":"/tmp/nezha-signed-dist"}}'
```

The produced bundle folder under `src-tauri/target/release/bundle/macos/` is named after `productName` (`FlowRouter.app`). Locate it with `ls -dt src-tauri/target/release/bundle/macos/*.app | head -n 1` and verify:

```bash
app=$(ls -dt src-tauri/target/release/bundle/macos/*.app | head -n 1)
codesign --verify --deep --strict "$app"
codesign -dv --verbose=4 "$app" 2>&1 | grep -E 'Identifier=|Authority=|TeamIdentifier=|flags='
codesign -d -r- "$app" 2>&1
```

Expect `Identifier=com.hanshutx.nezha`, an `Apple Development` authority, the matching Team ID, and hardened runtime (`flags=0x10000(runtime)`).

### Installation Path & Replacement

Install the bundle at `/Applications/飞流.app` (on-disk basename `飞流.app`, so Finder/Dock show the Chinese name “飞流”; macOS shows `NeZha` when the file itself is named `NeZha.app` for non-localized bundles). Keep bundle id `com.hanshutx.nezha`, data dir `~/.nezha`, and `CFBundleExecutable = nezha` unchanged to preserve TCC permissions and data. English brand name is **`FlowRouter`** (no space).

- **Normal replacement**: quit the running app (`⌘Q`), move any old `NeZha.app` / `飞流.app` in `/Applications` to a `/tmp` backup, set `app="src-tauri/target/release/bundle/macos/飞流.app"`, run `ditto "$app" /Applications/飞流.app`, then `touch` + `lsregister -f` and verify `codesign` + `cmp` and Finder `displayed name` = `飞流`.
- **Zero-downtime replacement (no kill)**: atomically `mv` the old `.app` into a fresh `/tmp` backup directory (preserving inode for running processes), `ditto` the new `飞流.app` into `/Applications/飞流.app`, run `touch` + `lsregister -f` and verify `codesign --verify --deep --strict`, `cmp` and Finder `displayed name` = `飞流`, and let the user manually restart when convenient (if an old Dock pin pointed to `/Applications/NeZha.app` shows a question mark, drag `飞流` from Applications back onto the Dock).

### Notes & Known Limits

- Keep `tauri.conf.json` `bundle.icon` pointing to PNG files (`icons/icon.png` etc.) when building under `~/Downloads` (avoids a bundler `.icns` copy `EPERM` issue). Refresh icons via `pnpm tauri icon <1024.png> --output <temp-dir>` and copy the PNG sizes into `src-tauri/icons/`.
- External third-party packages are **not** silently downloaded in the background by default: discovery, G0–G2 audit, install/rollback, and task mounting are implemented, with G3 confirmation cards as the default gate.
- WeChat requires an existing iLink bot token (in-app QR onboarding for a brand-new bot token is not built in yet; PRs welcome). Native adapters run inside the app process: closing the window keeps them online, quitting with `⌘Q` pauses them until relaunch, and backlog older than 60 seconds is skipped on reconnect to prevent replaying stale commands.

## License & Credits

Modified from [hanshuaikang/nezha](https://github.com/hanshuaikang/nezha) and distributed under [GPL-3.0](./LICENSE) (see also [`NOTICE`](./NOTICE) for copyright and modification attribution). Redistribution of modified versions must also be under GPL-3.0 with source code and upstream copyright notices preserved. Built on [Tauri](https://github.com/tauri-apps/tauri), [React](https://github.com/facebook/react), [xterm.js](https://github.com/xtermjs/xterm.js), and [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme). Brand name “FlowRouter (飞流)” and Concept A “Converge & Diverge” icon belong to this fork's redesign.
