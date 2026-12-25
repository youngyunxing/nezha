#!/usr/bin/env node
// Nezha hook bridge — managed by the Nezha desktop app.
// 守卫：仅 NEZHA_TASK_ID + NEZHA_EVENT_DIR 同时存在且 payload 属于 Claude Code 才处理，否则静默 exit 0。
// A3 去重：所有订阅事件落盘 / 输出 stdout 前先抢 `wx` 独占锁，双通道只会有一个赢家；
// A4 注入：仅 UserPromptSubmit 且拿到锁时按当前 prompt 给 inject-index 打分，与 inject-state.json
//          最近 20 个 hash 去重，只在未注入过时输出 additionalContext 并追加 inject-log.jsonl。
// 任何异常一律吞掉并 exit 0，绝不让 hook 阻塞或卡死 agent。

import {
  appendFileSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { join, sep } from "node:path";
import { homedir } from "node:os";
import { createHash } from "node:crypto";

const MAX_INDEX_READ_BYTES = 32 * 1024;
const MAX_PROJECTS_JSON_BYTES = 4 * 1024 * 1024;

const taskId = process.env.NEZHA_TASK_ID || "";
const eventDir = process.env.NEZHA_EVENT_DIR || "";
const nezhaDataDir = process.env.NEZHA_DATA_DIR || join(homedir(), ".nezha");

const pick = (payload, ...keys) => {
  for (const k of keys) {
    const v = payload && payload[k];
    if (typeof v === "string" && v) return v;
  }
  return "";
};

const sha256Hex = (s) => createHash("sha256").update(String(s)).digest("hex");

const cleanInline = (text, maxChars) => {
  let s = String(text ?? "").replace(/<!--[\s\S]*?-->/g, " ");
  let out = "";
  for (const ch of s) {
    const code = ch.codePointAt(0);
    if (ch === "\n" || ch === "\t" || code >= 32) out += ch;
  }
  out = out.replace(/\s+/g, " ").trim();
  const arr = Array.from(out);
  return arr.length > maxChars ? arr.slice(0, maxChars).join("") : out;
};

const safeReadJsonCapped = (path, maxBytes) => {
  try {
    const st = statSync(path);
    if (!st.isFile() || st.size <= 0 || st.size > maxBytes) return null;
    return JSON.parse(readFileSync(path, "utf8"));
  } catch {
    return null;
  }
};

const normPath = (p) => {
  let s = String(p || "").replace(/\\/g, "/").replace(/\/+$/, "");
  return s || "/";
};

/** 纯函数：按项目列表为 cwd 找最长前缀匹配的 projectId（纯 JS 字符串处理，不碰磁盘）。 */
export function matchProjectIdForCwd(projects, cwd) {
  const target = normPath(cwd);
  if (!target || target === "/" || !Array.isArray(projects)) return "";
  let best = "";
  let bestLen = -1;
  for (const p of projects) {
    if (!p || typeof p.id !== "string" || typeof p.path !== "string") continue;
    const base = normPath(p.path);
    if (base === "/" || !base) continue;
    if (target === base || target.startsWith(base + "/") || target.startsWith(base + sep)) {
      if (base.length > bestLen) {
        best = p.id;
        bestLen = base.length;
      }
    }
  }
  return best;
}

const CATEGORY_KEYWORDS = [
  ["git", ["git", "worktree", "分支", "合并", "merge", "rebase", "checkout", "cherry-pick", "暂存", "stash", "冲突解决", "commit"]],
  ["github", ["github", "gh auth", "gh cli", "api.github.com", "codeload", "pull request", "github token", "github actions", "ghcr"]],
  ["build", ["构建", "编译", "打包", "签名", "发版", "bundle", "cargo build", "cargo check", "tauri build", "vite build", "outdir", "codesign", "notary", "dmg", "tauri.conf"]],
  ["test", ["测试", "单测", "vitest", "pytest", "cargo test", "断言", "assert", "e2e", "测试用例", "test failed", "覆盖率", "测试失败"]],
  ["terminal", ["终端", "xterm", "pty", "resize", "重绘", "sigwinch", "光标", "转义", "ansi", "回滚区", "宽字符", "ime", "终端尺寸"]],
  ["ui", ["前端", "react", "组件", "css", "样式", "弹窗", "按钮", "布局", "主题", "图标", "ui", "tsx", "颜色", "界面", "下拉"]],
  ["network", ["网络", "超时", "timeout", "http", "代理", "proxy", "dns", "重试", "429", "403", "502", "503", "限流", "断连", "tls", "证书"]],
  ["feishu", ["飞书", "feishu", "lark", "cc-connect", "机器人", "卡片", "远程审批", "webhook", "权限卡片"]],
  ["model", ["模型", "model", "kimi", "deepseek", "claude", "prompt", "上下文", "路由", "协同", "planner", "reviewer", "两档", "分流"]],
  ["storage", ["sqlite", "数据库", "sql", "json", "序列化", "缓存", "存储", "原子写", "chmod", "0600", "0700", "toml", "文件权限"]],
  ["quant", ["量化", "聚宽", "jqdata", "akshare", "股票", "选股", "a股", "策略", "回测", "k线", "行情", "因子", "持仓", "tushare", "jquan"]],
  ["security", ["安全", "审计", "audit", "权限审批", "注入", "injection", "脱敏", "白名单", "密钥", "secret", "鉴权", "g0", "g1", "g2"]],
];

/** 纯函数：返回本轮 prompt 命中的非 general 分类 slug（按命中关键词数降序，最多 limit 个）。 */
export function inferPromptCategories(prompt, limit = 3) {
  const q = String(prompt || "").toLowerCase().slice(0, 2000);
  if (!q.trim()) return [];
  const scored = [];
  CATEGORY_KEYWORDS.forEach(([slug, kws], idx) => {
    let hits = 0;
    for (const kw of kws) {
      if (kw && q.includes(kw)) hits += 1;
    }
    if (hits > 0) scored.push({ slug, hits, idx });
  });
  scored.sort((a, b) => (b.hits !== a.hits ? b.hits - a.hits : a.idx - b.idx));
  return scored.slice(0, limit).map((s) => s.slug);
}

/**
 * 纯函数：对 inject-index 按当前 prompt 打分并渲染紧凑上下文。
 * 返回 { content, ruleIds } 或 null（无匹配规则且无可注入踩坑时）。
 */
export function selectContext(index, prompt) {
  if (!index || typeof index !== "object") return null;
  const query = String(prompt || "").toLowerCase().slice(0, 2000);
  if (!query.trim()) return null;
  const promptCats = inferPromptCategories(prompt);

  const scored = [];
  const rules = Array.isArray(index.rules) ? index.rules : [];
  for (const r of rules) {
    if (!r || typeof r.id !== "string" || typeof r.statement !== "string") continue;
    const kws = Array.isArray(r.keywords) ? [...new Set(r.keywords.map((k) => String(k || "").trim().toLowerCase()).filter(Boolean))] : [];
    if (kws.length === 0) continue;
    let hits = 0;
    for (const kw of kws) {
      if (query.includes(kw)) hits += 1;
    }
    if (hits === 0) continue;
    let score = Math.min(hits * 5, 10);
    if (r.origin === "manual") score *= 1.2;
    if (r.scope === "global") score *= 0.8;
    else if (r.scope === "project") score *= 1.1;
    else if (r.scope === "category") {
      const cat = typeof r.category === "string" ? r.category : "";
      if (cat && cat !== "general" && promptCats.includes(cat)) score *= 1.0;
      else if (cat === "general") score *= 0.85;
      else score *= 0.88;
    }
    if (score >= 4) scored.push({ r, score });
  }
  scored.sort((a, b) => (b.score !== a.score ? b.score - a.score : a.r.id < b.r.id ? -1 : a.r.id > b.r.id ? 1 : 0));

  const ruleLines = [];
  const chosenRuleIds = [];
  let ruleChars = 0;
  for (const { r } of scored) {
    if (ruleLines.length >= 8) break;
    const line = `- [${cleanInline(r.id, 40)}] ${cleanInline(r.statement, 200)}`;
    if (ruleChars + line.length > 1200) break;
    ruleChars += line.length;
    ruleLines.push(line);
    chosenRuleIds.push(r.id);
  }

  // 已知踩坑：keys 命中的优先，再用有 fix 且 count>=2 的高频踩坑最多补 2 条兜底；总条数 ≤5、总字符 ≤600。
  const pitfalls = Array.isArray(index.pitfalls) ? index.pitfalls : [];
  const pickedPitfalls = [];
  const seenSig = new Set();
  for (const p of pitfalls) {
    if (!p || typeof p.sig !== "string") continue;
    const keys = Array.isArray(p.keys) ? p.keys.map((k) => String(k || "").toLowerCase()).filter(Boolean) : [];
    if (keys.length > 0 && keys.some((k) => query.includes(k))) {
      pickedPitfalls.push(p);
      seenSig.add(p.sig);
    }
  }
  let fallbackAdded = 0;
  for (const p of pitfalls) {
    if (fallbackAdded >= 2 || pickedPitfalls.length >= 5) break;
    if (!p || seenSig.has(p.sig)) continue;
    if (p.fix && Number(p.count || 0) >= 2) {
      pickedPitfalls.push(p);
      seenSig.add(p.sig);
      fallbackAdded += 1;
    }
  }

  const pitLines = [];
  let pitChars = 0;
  for (const p of pickedPitfalls) {
    if (pitLines.length >= 5) break;
    const pat = cleanInline(p.pattern, 120).replace(/`/g, "'");
    const fx = p.fix ? cleanInline(p.fix, 120).replace(/`/g, "'") : "";
    const cnt = Math.max(1, Number(p.count || 1));
    const line = `- \`${pat}\`${fx ? ` → ${fx}` : ""}（出现 ${cnt} 次）`;
    if (pitChars + line.length > 600) break;
    pitChars += line.length;
    pitLines.push(line);
  }

  if (ruleLines.length === 0 && pitLines.length === 0) return null;

  let content = "";
  if (ruleLines.length > 0) content += `## Nezha 规则提醒（自动生成，供参考）\n${ruleLines.join("\n")}`;
  if (pitLines.length > 0) {
    if (content) content += "\n\n";
    content += `## 已知踩坑（错误指纹）\n${pitLines.join("\n")}`;
  }
  return { content, ruleIds: chosenRuleIds };
}

function resolveProjectIdByCwd(cwd) {
  if (!cwd) return "";
  const projects = safeReadJsonCapped(join(nezhaDataDir, "projects.json"), MAX_PROJECTS_JSON_BYTES);
  const hit = matchProjectIdForCwd(projects, cwd);
  if (hit) return hit;
  // symlink 兜底：realpath 后再匹配一次
  try {
    const realCwd = realpathSync(cwd);
    return matchProjectIdForCwd(projects, realCwd);
  } catch {
    return "";
  }
}

function handleUserPromptSubmitContext(payload, sessionId) {
  try {
    const cwd = pick(payload, "cwd") || "";
    const pid = resolveProjectIdByCwd(cwd);
    const indexDir = join(nezhaDataDir, "autonomy", "inject-index");
    const indexPath = pid ? join(indexDir, `${pid}.json`) : join(indexDir, "global.json");
    const index = safeReadJsonCapped(indexPath, MAX_INDEX_READ_BYTES);
    if (!index) return;

    const promptText = typeof payload.prompt === "string" ? payload.prompt : "";
    const promptCats = inferPromptCategories(promptText, 3);
    let mergedRules = Array.isArray(index.rules) ? [...index.rules] : [];
    if (promptCats.length > 0) {
      const seenIds = new Set(mergedRules.map((r) => (r && typeof r.id === "string" ? r.id : "")));
      for (const cat of promptCats) {
        if (!/^[a-z0-9][a-z0-9-]{0,31}$/.test(cat)) continue;
        const catIndex = safeReadJsonCapped(join(indexDir, `cat-${cat}.json`), MAX_INDEX_READ_BYTES);
        if (!catIndex || !Array.isArray(catIndex.rules)) continue;
        for (const r of catIndex.rules) {
          if (!r || typeof r.id !== "string" || seenIds.has(r.id)) continue;
          seenIds.add(r.id);
          mergedRules.push(r);
        }
      }
    }
    const selected = selectContext({ ...index, rules: mergedRules }, promptText);
    if (!selected || !selected.content) return;

    const h = sha256Hex(selected.content).slice(0, 16);
    const statePath = join(eventDir, "inject-state.json");
    const prev = safeReadJsonCapped(statePath, 256 * 1024) || {};
    // 不同 sessionId 共用 eventDir（如换了新会话）时重新允许注入一次
    const sameSession = prev.sessionId === sessionId || !sessionId;
    const hashes = sameSession && Array.isArray(prev.hashes) ? prev.hashes.filter((x) => typeof x === "string") : [];
    if (hashes.includes(h)) return;

    const prevRuleIds = sameSession && Array.isArray(prev.ruleIds) ? prev.ruleIds.filter((x) => typeof x === "string") : [];
    const mergedRuleIds = [...new Set([...prevRuleIds, ...selected.ruleIds])].slice(-30);
    const nextHashes = [...hashes, h].slice(-20);
    try {
      writeFileSync(
        statePath,
        JSON.stringify({ hashes: nextHashes, lastHash: h, sessionId: sessionId || "", ruleIds: mergedRuleIds }),
        "utf8",
      );
    } catch {
      // 写去重状态失败不影响输出（fail-open）
    }

    try {
      const logLine =
        JSON.stringify({
          ts: Date.now(),
          sessionId: sessionId || "",
          ruleIds: selected.ruleIds,
          chars: selected.content.length,
          hash: h,
        }) + "\n";
      appendFileSync(join(eventDir, "inject-log.jsonl"), logLine);
    } catch {
      // inject-log 失败不阻塞 stdout 注入
    }

    process.stdout.write(
      JSON.stringify({
        hookSpecificOutput: {
          hookEventName: "UserPromptSubmit",
          additionalContext: selected.content,
        },
      }),
    );
  } catch {
    // 注入失败一律 fail-open，不写 stdout 非预期内容
  }
}

// ── 智能放权门禁（普通权限自动 allow、敏感权限 ask 由本人批；提问与 MCP 不自动放行） ──
// 纯函数无状态：每个 hook 进程独立计算并输出同一份决策，不依赖 wx 去重锁输赢。

const SMART_ALLOW_TOOLS = new Set([
  "Read",
  "Glob",
  "Grep",
  "TodoWrite",
  "BashOutput",
  "WebSearch",
  "WebFetch",
  "Task",
  "Skill",
]);
const SMART_FILE_WRITE_TOOLS = new Set(["Edit", "Write", "NotebookEdit"]);
// 交互提问/计划确认：绝不自动 allow 跳过用户选择（返回 none 走原生交互与 input_required）
const SMART_INTERACTIVE_TOOLS = new Set(["AskUserQuestion", "ExitPlanMode", "EnterPlanMode"]);

export function isSensitiveWritePath(rawPath) {
  const raw = String(rawPath || "")
    .trim()
    .replace(/^["']|["']$/g, "")
    .replace(/\\/g, "/");
  if (!raw) return false;
  const home = String(process.env.HOME || homedir() || "")
    .replace(/\\/g, "/")
    .replace(/\/+$/, "");
  const full = raw.startsWith("~/") && home ? home + raw.slice(1) : raw;
  const s = full.toLowerCase();
  if (s === "/etc" || s.startsWith("/etc/") || s.startsWith("/private/etc/")) return true;
  if (s === "/system" || s.startsWith("/system/")) return true;
  for (const prefix of ["/usr/", "/bin/", "/sbin/", "/usr/local/etc/"]) {
    if (s.startsWith(prefix)) return true;
  }
  if (/(^|\/)\.ssh(\/|$)/.test(s)) return true;
  if (/(^|\/)\.gnupg(\/|$)/.test(s)) return true;
  if (/(^|\/)\.aws\/credentials$/.test(s)) return true;
  // 防自我提权：修改 Hook/权限配置文件必须本人确认
  if (/(^|\/)\.claude\/settings(\.local)?\.json$/.test(s)) return true;
  return false;
}

const BASH_RISK_RULES = [
  // 删除文件/目录（锚定命令起始或分隔符边界，不误伤 grep rm file 之类参数文本）
  {
    re: /(?:^|[\n;&|(])\s*(?:[A-Za-z_][A-Za-z0-9_]*=\S+\s+)*(?:rm|rmdir|unlink|shred|srm)(?:\s|$)/,
    reason: "删除文件/目录属于敏感操作，需你确认",
  },
  { re: /\bfind\s+[^;&|]*\s-delete(?:\s|$)/, reason: "find -delete 批量删除文件需确认" },
  {
    re: /\bgit\s+(?:-C\s+\S+\s+)?clean\b[^;&|]*\s-[a-zA-Z]*f[a-zA-Z]*(?:\s|$)/,
    reason: "git clean -f 强制删除未跟踪文件需确认",
  },
  {
    re: /(?:shutil\.rmtree|os\.remove|os\.unlink|fs\.rmSync|fs\.unlinkSync|fs\.rm|fs\.unlink)\s*\(/,
    reason: "脚本调用删除文件 API 需确认",
  },
  { re: /\bRemove-Item\b/i, reason: "删除文件命令 Remove-Item 需确认" },
  // 磁盘与系统破坏
  { re: /\bmkfs(?:\.[a-zA-Z0-9]+)?\b/, reason: "格式化文件系统属高危操作，需确认" },
  { re: /\bdd\b[^;&|]*\bof=/, reason: "dd 覆写设备/文件属高危操作，需确认" },
  {
    re: /\bdiskutil\s+(?:eraseDisk|eraseVolume|reformat|zeroDisk|secureErase|partitionDisk)\b/i,
    reason: "磁盘擦除/分区操作需确认",
  },
  // 提权
  { re: /(?:^|[\n;&|(])\s*(?:sudo|su)(?:\s|$)/, reason: "提权操作（sudo/su）需确认" },
  // Git 破坏历史/强删分支/丢弃工作区改动
  { re: /\bgit\s+(?:-C\s+\S+\s+)?reset\b[^;&|]*--hard\b/, reason: "git reset --hard 会丢弃提交与工作区改动，需确认" },
  {
    re: /\bgit\s+(?:-C\s+\S+\s+)?push\b[^;&|]*(?:--force(?:-with-lease)?\b|\s-[a-zA-Z]*f(?:\s|$))/,
    reason: "git 强制推送会覆盖远端历史，需确认",
  },
  { re: /\bgit\s+(?:-C\s+\S+\s+)?branch\b[^;&|]*\s-[a-zA-Z]*D(?:\s|$)/, reason: "git branch -D 强制删除分支需确认" },
  {
    re: /\bgit\s+(?:-C\s+\S+\s+)?checkout\s+(?:--(?:\s|$)|\.(?:\s|$))/,
    reason: "git checkout 丢弃文件改动属敏感操作，需确认",
  },
  {
    re: /\bgit\s+(?:-C\s+\S+\s+)?restore\b[^;&|]*(?:--worktree|\.(?:\s|$))/,
    reason: "git restore 覆盖工作区改动需确认",
  },
  // 进程强杀（防误杀运行中 App、cc-connect 等服务）
  { re: /\bpkill\b/, reason: "pkill 按名称批量杀进程需确认" },
  { re: /\bkillall\b/, reason: "killall 杀同名全部进程需确认" },
  { re: /\bkill\s+[^;&|]*(?:-9|-KILL)(?:\s|$)/, reason: "kill -9 强杀进程需确认" },
  // 下载即执行
  {
    re: /\b(?:curl|wget)\b[^|;&]*\|\s*(?:sudo\s+)?(?:\S+\/)?(?:ba)?sh\b/,
    reason: "下载远程脚本并直接执行属高危操作，需确认",
  },
  // Bash 重定向/tee 写系统或密钥路径
  {
    re: /(?:>>?\s*|tee\s+(?:-[a-zA-Z]+\s+)*)["']?(?:\/etc\/|\/private\/etc\/|\/System\/|~\/\.ssh\/|~\/\.gnupg\/|~\/\.aws\/credentials)/,
    reason: "写入系统或密钥目录属敏感操作，需确认",
  },
];

export function classifyBashRisk(command) {
  const cmd = String(command || "").slice(0, 20000);
  if (!cmd.trim()) return null;
  for (const rule of BASH_RISK_RULES) {
    if (rule.re.test(cmd)) return rule.reason;
  }
  return null;
}

export function decidePreToolPermission(toolName, toolInput) {
  const name = String(toolName || "").trim();
  const input = toolInput && typeof toolInput === "object" ? toolInput : {};
  if (!name || SMART_INTERACTIVE_TOOLS.has(name)) return { decision: "none", reason: "" };
  // MCP 工具交给配置/能力挂载 permissions.deny 与原生规则，绝不用 hook allow 覆盖
  if (name.startsWith("mcp__")) return { decision: "none", reason: "" };

  if (name === "Bash") {
    const cmd = typeof input.command === "string" ? input.command : "";
    if (!cmd.trim()) return { decision: "none", reason: "" };
    const risk = classifyBashRisk(cmd);
    if (risk) return { decision: "ask", reason: risk };
    return { decision: "allow", reason: "普通命令权限已按飞流智能放权自动放行" };
  }

  if (SMART_FILE_WRITE_TOOLS.has(name)) {
    const target = input.file_path || input.notebook_path || "";
    if (isSensitiveWritePath(target)) {
      return { decision: "ask", reason: "写入系统、密钥或权限配置路径属敏感操作，需确认" };
    }
    return { decision: "allow", reason: "普通文件编辑权限已按飞流智能放权自动放行" };
  }

  if (SMART_ALLOW_TOOLS.has(name)) {
    return { decision: "allow", reason: "普通工具权限已按飞流智能放权自动放行" };
  }
  return { decision: "none", reason: "" };
}

const agentFromPayload = (payload) => {
  if (payload && (payload.hook_event_name || payload.transcript_path)) return "claude";
  return "other";
};

function buildDedupKey(payload, ev, sessionId) {
  const sid = sessionId || taskId;
  if (ev === "UserPromptSubmit") {
    const pid = typeof payload.prompt_id === "string" && payload.prompt_id ? payload.prompt_id : "";
    const fallback = "p_" + sha256Hex(typeof payload.prompt === "string" ? payload.prompt : "").slice(0, 16);
    return `${sid}:${pid || fallback}`;
  }
  if (ev === "PostToolUse") {
    const tuid = typeof payload.tool_use_id === "string" && payload.tool_use_id ? payload.tool_use_id : "";
    const fb =
      "t_" +
      sha256Hex(String(payload.tool_name || "") + JSON.stringify(payload.tool_input || {})).slice(0, 16);
    return `${sid}:tool:${tuid || fb}`;
  }
  // 其他事件（含 SessionEnd / Stop / Notification / SessionStart）：3 秒时间桶防双进程毫秒级错位
  return `${sid}:${ev}:${Math.floor(Date.now() / 3000)}`;
}

let raw = "";
let done = false;

function finish() {
  if (done) return;
  done = true;
  try {
    const payload = raw ? JSON.parse(raw) : {};
    const agent = agentFromPayload(payload);
    if (agent !== "claude") {
      process.exit(0);
    }
    const ownerAgent = process.env.NEZHA_AGENT || "";
    if (ownerAgent && ownerAgent !== "shell" && agent !== ownerAgent) {
      process.exit(0);
    }
    // 脚本头部契约守卫：非 Nezha 托管任务（缺 NEZHA_TASK_ID / NEZHA_EVENT_DIR）一律静默退出，绝不写盘或做权限决策
    if (!taskId || !eventDir) {
      process.exit(0);
    }

    const ev = pick(payload, "hook_event_name", "hookEventName", "event");
    const sessionId =
      pick(payload, "session_id", "sessionId") || process.env.CLAUDE_CODE_SESSION_ID || "";

    // PreToolUse 智能放权决策：纯函数无状态，双 settings 通道下各进程输出完全一致的决策，
    // 不依赖 wx 锁输赢（避免输家 exit 0 或锁异常导致敏感 ask 决策丢失）；wx 锁只用于 events.jsonl 去重落盘。
    if (ev === "PreToolUse") {
      const smart = process.env.NEZHA_SMART_PERM === "1";
      const perm = smart
        ? decidePreToolPermission(payload.tool_name, payload.tool_input)
        : { decision: "none", reason: "" };
      let won = false;
      try {
        const preLockDir = join(eventDir, ".locks");
        mkdirSync(preLockDir, { recursive: true });
        const tuid =
          typeof payload.tool_use_id === "string" && payload.tool_use_id ? payload.tool_use_id : "";
        const fb =
          "t_" +
          sha256Hex(String(payload.tool_name || "") + JSON.stringify(payload.tool_input || {})).slice(0, 16);
        writeFileSync(
          join(preLockDir, sha256Hex(`${sessionId || taskId}:pretool:${tuid || fb}`) + ".lock"),
          String(Date.now()),
          { flag: "wx" },
        );
        won = true;
      } catch {
        won = false;
      }
      if (won) {
        try {
          const line =
            JSON.stringify({
              ts: Date.now(),
              task_id: taskId,
              agent,
              event: ev,
              session_id: sessionId,
              transcript_path: pick(payload, "transcript_path", "transcriptPath"),
              cwd: pick(payload, "cwd"),
              tool_name: pick(payload, "tool_name", "toolName"),
              permission_mode: pick(payload, "permission_mode", "permissionMode"),
              notification_type: "",
              prompt_chars: 0,
            }) + "\n";
          mkdirSync(eventDir, { recursive: true });
          appendFileSync(join(eventDir, "events.jsonl"), line);
        } catch {
          // 事件日志写失败绝不阻塞权限决策输出
        }
      }
      if (perm.decision === "allow" || perm.decision === "ask") {
        process.stdout.write(
          JSON.stringify({
            hookSpecificOutput: {
              hookEventName: "PreToolUse",
              permissionDecision: perm.decision,
              permissionDecisionReason: perm.reason,
            },
          }),
        );
      }
      process.exit(0);
    }

    // 1) 先抢 `wx` 独占锁：锁文件 writeFileSync 的 EEXIST → 确定有别的通道进程赢了，立即静默退出；
    //    目录创建或写锁的其他 IO 错误 → 降级只写 events.jsonl，不输出 additionalContext stdout（宁可少注一次不可重注）。
    let lockClean = true;
    const lockDir = join(eventDir, ".locks");
    let dirReady = true;
    try {
      mkdirSync(lockDir, { recursive: true });
    } catch {
      dirReady = false;
      lockClean = false;
    }
    if (dirReady) {
      try {
        const dedupKey = buildDedupKey(payload, ev, sessionId);
        const lockFile = join(lockDir, sha256Hex(dedupKey) + ".lock");
        writeFileSync(lockFile, String(Date.now()), { flag: "wx" });
      } catch (e) {
        if (e && e.code === "EEXIST") {
          process.exit(0);
        }
        lockClean = false;
      }
    }

    // 2) 赢家写原有 events.jsonl（字段与原格式完全一致）
    const line =
      JSON.stringify({
        ts: Date.now(),
        task_id: taskId,
        agent,
        event: ev,
        session_id: sessionId,
        transcript_path: pick(payload, "transcript_path", "transcriptPath"),
        cwd: pick(payload, "cwd"),
        tool_name: pick(payload, "tool_name", "toolName"),
        permission_mode: pick(payload, "permission_mode", "permissionMode"),
        notification_type: pick(payload, "notification_type", "notificationType"),
        prompt_chars: typeof payload.prompt === "string" ? [...payload.prompt].length : 0,
      }) + "\n";
    mkdirSync(eventDir, { recursive: true });
    appendFileSync(join(eventDir, "events.jsonl"), line);

    // 3) 仅 UserPromptSubmit 且干净拿到锁时做上下文注入
    if (ev === "UserPromptSubmit" && lockClean) {
      handleUserPromptSubmitContext(payload, sessionId);
    }
  } catch {
    // 永远不要让 hook 失败导致 agent 阻塞
  }
  process.exit(0);
}

if (process.env.NEZHA_HOOK_LIB_ONLY !== "1") {
  process.stdin.setEncoding("utf8");
  process.stdin.on("data", (chunk) => {
    raw += chunk;
  });
  process.stdin.on("end", finish);
  process.stdin.on("error", finish);
  process.on("uncaughtException", finish);
}
