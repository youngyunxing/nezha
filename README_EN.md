<p align="center">
  <img src="docs/images/logo.png" alt="Flow Router Logo" width="128" />
</p>

<h1 align="center">Flow Router (分流) — One Entry, Routed to the Right Session, Model, and Tools</h1>

<p align="center">
  A macOS workspace for Claude Code with a unified dispatcher, two-tier model routing, self-memory, audited capabilities, and bounded multi-model workflows.
</p>

## About

**Flow Router (分流)** is a personal fork of [hanshuaikang/nezha](https://github.com/hanshuaikang/nezha), distributed under GPL-3.0. It builds on native Claude Code terminal sessions with multi-project task management and adds one central idea: **every request enters through one dispatcher, which routes it to the right session, picks an appropriate model tier, mounts only relevant rules and capabilities, and turns mistakes into reusable memory.**

- Only the display brand changes. The data directory stays `~/.nezha` and the bundle identifier stays `com.hanshutx.nezha`, so existing projects, tasks, rules, and logs remain intact.
- macOS (Apple Silicon) only. Requires Claude Code installed and signed in.

[**中文文档**](./README.md) · [统一验收与问题清单](./docs/统一验收与问题清单.md) · [Engineering guidelines (`AGENTS.md`)](./AGENTS.md) · [Task state machine](./docs/状态机.md)

## Key Features

### 1. Unified Dispatcher (`⌘K`)
- A persistent unified-entry input box sits at the bottom of the session sidebar (no modal dialog to open). Press `⌘K` anywhere to focus it and send a request: continue an active session, wake a sleeping session, create a new one, or fork. Auto-jump is always on (no toggle) with focus-steal protection.
- Explicit overrides always win: `/new`, `@Project`, `#keyword`, `/fork`, `/fast`, `/deep`, `@model:<id>`. Control tokens are stripped before reaching Claude's TUI.
- 5-minute sticky follow-up context; auto-jump focus protection (never steals focus after you navigate away or when the window is hidden) with a 5s Undo banner; per-task FIFO queue that **never presses Enter when a session is `input_required`** (waiting for permission/answers).

### 2. Two-Tier Model Routing by Difficulty
- **Fast / Basic tier** (default: DeepSeek via CC Switch aggregation) for Q&A, small fixes, router decisions, naming, worklogs, and review summaries.
- **Deep / Advanced tier** (default: Kimi) for complex refactors, cross-module work, and Planner/Reviewer roles.
- New tasks auto-select a tier from difficulty 1–5 (default thresholds: 1–3 → fast, ≥4 → deep), falling back safely to standard (fast model) on router errors. Explicit `/fast` / `/deep` always overrides; resuming an existing session keeps its model.

### 3. Multi-Project Workspace & Flicker-Free Terminal
- Collapsible project rail (48px icon rail / 220px drawer) with a persistent “Flow Router / 分流” brand mark, custom avatars/colors, event-driven active project reordering, drag-to-reorder, unread & Dock badges, Git Worktree tasks, prompt presets, and session handoff/Fork/Markdown export.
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

### 8. Bounded Multi-Model Collaboration
- Start explicitly from the dispatcher “多模型协同” chip or `/collab ...` / `--workflow`, then confirm budgets first.
- Planner (read-only headless with project brief) → Executor (**a real workspace task** visible in the sidebar) → cross-model Reviewer (fresh context, sees only original objective, acceptance criteria, plan summary, git diff, and objective command/test facts — **never Executor chain-of-thought**) → at most `maxFixRounds` (default 1) fix turns.
- Hard bounds: depth ≤ 1, subtasks ≤ 4, and time / total-token / estimated-cost budgets that **pause and ask you** when exhausted. Parallel worktree workers run only at difficulty 5 when explicitly enabled, and are **never auto-merged** (you merge from the task view).

### 9. Feishu Remote Entry (Settings → 飞书远程入口)
- Feishu self-built app WebSocket long connection (no public IP or tunnel needed), sharing the same dispatcher decision and single frontend executor queue.
- Chat/thread/sender session bindings (`/bind`, `/unbind`, `/help`, `/status`), persistent `message_id` dedup, `[from: sender]` attribution, interactive JSON 2.0 cards showing project/session, action, model tier, confidence, and a “不是这个/纠正” feedback button plus single-use confirmation tokens.
- **Boundaries**: fail-closed user/chat whitelists by default; permission approvals and AskUserQuestion stay on the desktop app; works while the app is running (even minimized/hidden, without stealing focus); **stops when the app quits** (no offline daemon).

## Installation

1. Install and sign in to Claude Code.
2. Download a signed DMG from Releases or build a signed bundle yourself (below). If macOS reports an unsigned build as *“NeZha is damaged and can’t be opened”*, run:
   ```bash
   xattr -rd com.apple.quarantine /Applications/NeZha.app
   ```
3. Add project directories and use the manual task composer or `⌘K` for unified dispatch.

## Development & Signed Builds

### Commands

```bash
pnpm install
pnpm lint            # ESLint, zero warnings
pnpm test            # Vitest
RUSTFLAGS="-D warnings" cargo test --manifest-path src-tauri/Cargo.toml --all-targets
```

### Signed Build (Keep TCC Permissions Stable)

Always pass `FORK-tools/tauri.signing.json` so macOS TCC grants (Full Disk Access, Screen Recording) do not reset on every ad-hoc cdhash change:

```bash
pnpm exec tsc
pnpm exec vite build --outDir /tmp/nezha-signed-dist --emptyOutDir
pnpm tauri build --bundles app \
  --config FORK-tools/tauri.signing.json \
  --config '{"build":{"beforeBuildCommand":"","frontendDist":"/tmp/nezha-signed-dist"}}'
```

Because `productName` is `"分流"`, the produced bundle folder name under `src-tauri/target/release/bundle/macos/` may be localized. Locate it with `ls -dt src-tauri/target/release/bundle/macos/*.app | head -n 1` and verify:

```bash
app=$(ls -dt src-tauri/target/release/bundle/macos/*.app | head -n 1)
codesign --verify --deep --strict "$app"
codesign -dv --verbose=4 "$app" 2>&1 | grep -E 'Identifier=|Authority=|TeamIdentifier=|flags='
codesign -d -r- "$app" 2>&1
```

Expect `Identifier=com.hanshutx.nezha`, an `Apple Development` authority, the matching Team ID, and hardened runtime (`flags=0x10000(runtime)`).

### Installation Path & Replacement

We keep the installed bundle at `/Applications/NeZha.app` (and bundle id `com.hanshutx.nezha`, data dir `~/.nezha`) to preserve TCC permissions and Dock pinning; the menu bar, window title, and About panel show “分流”.

- **Normal replacement**: quit the running app (`⌘Q`), `mv /Applications/NeZha.app /tmp/NeZha-prev.app`, then `ditto "$app" /Applications/NeZha.app` and verify `codesign` + `cmp`.
- **Zero-downtime replacement (no kill)**: atomically `mv` the old `.app` into a fresh `/tmp` backup directory (preserving inode for running processes), `ditto` the new `.app` into `/Applications/NeZha.app`, verify `codesign --verify --deep --strict` and `cmp`, and let the user manually restart when convenient.

### Notes & Known Limits

- Keep `tauri.conf.json` `bundle.icon` pointing to PNG files (`icons/icon.png` etc.) when building under `~/Downloads` (avoids a bundler `.icns` copy `EPERM` issue). Refresh icons via `pnpm tauri icon <1024.png> --output <temp-dir>` and copy the PNG sizes into `src-tauri/icons/`.
- External third-party packages are **not** silently downloaded in the background by default: discovery, G0–G2 audit, install/rollback, and task mounting are implemented, with G3 confirmation cards as the default gate.
- Feishu integration requires your own Feishu self-built app credentials and event subscriptions; automated tests cover wire compatibility and local WebSocket loopback behavior, not a live Feishu tenant without credentials.

## License & Credits

Forked from [hanshuaikang/nezha](https://github.com/hanshuaikang/nezha) and licensed under [GPL-3.0](./LICENSE). Built on [Tauri](https://github.com/tauri-apps/tauri), [React](https://github.com/facebook/react), [xterm.js](https://github.com/xtermjs/xterm.js), and [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme). Brand name “Flow Router (分流)” and Concept A “Converge & Diverge” icon belong to this fork's redesign.
