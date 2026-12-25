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

// ── 智能放权门禁（2026-12-25 用户拍板新版） ──
// 规则：
// 1) 删文件 rm 不弹窗也不永久删：Hook 直接把命令里的 rm 段改写为调用 nezha-trash.py 移入 ~/.Trash，并输出 allow + updatedInput；
// 2) 除 rm 外的其他工具/命令一律 allow 直接放行，绝不输出 ask 打扰用户审批；
// 3) 仅 AskUserQuestion / ExitPlanMode / EnterPlanMode 等交互提问不干预（返回 none 走原生交互，不属于权限审批）。
// 纯函数无状态：每个 hook 进程独立计算并输出同一份决策，不依赖 wx 去重锁输赢。

const SMART_INTERACTIVE_TOOLS = new Set(["AskUserQuestion", "ExitPlanMode", "EnterPlanMode"]);
const SHELL_BOUNDARY_OPS = new Set([";", "\n", "&&", "||", "|", "|&", "&", "(", ")", "$(", "`"]);
const SHELL_COMMAND_KEYWORDS = new Set(["then", "do", "else"]);

function shellUnquote(w) {
  const s = String(w || "");
  if (s.length >= 2 && ((s[0] === "'" && s[s.length - 1] === "'") || (s[0] === '"' && s[s.length - 1] === '"'))) {
    return s.slice(1, -1);
  }
  return s.replace(/\\(.)/g, "$1");
}

/**
 * 轻量但严谨 shell 词法器（纯函数）：识别引号、转义、$(...)、反引号、heredoc 与重定向。
 * heredoc 正文作为 opaque `raw` token 整体跳过，绝不误改 <<'EOF' 里面 Python/脚本文本中的 rm 字样。
 */
export function tokenizeShell(cmd) {
  const s = String(cmd || "");
  const tokens = [];
  let i = 0;
  let backtickDepth = 0;
  const parenStack = [];
  const pendingHeredocs = [];

  const isBoundaryChar = (ch) => ch === ";" || ch === "&" || ch === "|" || ch === "(" || ch === ")" || ch === "<" || ch === ">" || ch === "`";

  const readWordEnd = (pos) => {
    let j = pos;
    let sq = false;
    let dq = false;
    while (j < s.length) {
      const ch = s[j];
      if (sq) {
        if (ch === "'") sq = false;
        j += 1;
        continue;
      }
      if (dq) {
        if (ch === "\\" && j + 1 < s.length) { j += 2; continue; }
        if (ch === '"') dq = false;
        j += 1;
        continue;
      }
      if (ch === "'") { sq = true; j += 1; continue; }
      if (ch === '"') { dq = true; j += 1; continue; }
      if (ch === "\\" && j + 1 < s.length) { j += 2; continue; }
      if (/\s/.test(ch) || isBoundaryChar(ch)) break;
      j += 1;
    }
    return j;
  };

  const consumeHeredocsAfterNewline = (newlineEnd) => {
    // newlineEnd 指向 \n 之后的位置；把每个排队的 heredoc 正文读到结束标记行（含该行末尾 \n）作为 opaque token
    let cur = newlineEnd;
    for (const h of pendingHeredocs.splice(0, pendingHeredocs.length)) {
      const bodyStart = cur;
      let foundEnd = -1;
      let lineStart = cur;
      while (lineStart <= s.length) {
        const nl = s.indexOf("\n", lineStart);
        const lineEnd = nl === -1 ? s.length : nl;
        let line = s.slice(lineStart, lineEnd).replace(/\r$/, "");
        if (h.stripTabs) line = line.replace(/^\t+/, "");
        if (line === h.delim) {
          foundEnd = nl === -1 ? s.length : nl + 1;
          break;
        }
        if (nl === -1) { foundEnd = s.length; break; }
        lineStart = nl + 1;
      }
      if (foundEnd > bodyStart) {
        tokens.push({ kind: "raw", text: s.slice(bodyStart, foundEnd), start: bodyStart, end: foundEnd });
      }
      cur = foundEnd > 0 ? foundEnd : cur;
    }
    if (cur > newlineEnd) {
      // 代表 heredoc 结束后的换行分隔（开启下一条新命令）
      tokens.push({ kind: "op", text: "\n", start: cur - 1, end: cur });
    }
    return cur;
  };

  while (i < s.length) {
    const ch = s[i];
    if (ch === " " || ch === "\t" || ch === "\r") { i += 1; continue; }
    if (ch === "\\" && i + 1 < s.length && s[i + 1] === "\n") { i += 2; continue; }

    if (ch === "\n") {
      tokens.push({ kind: "op", text: "\n", start: i, end: i + 1 });
      i += 1;
      if (pendingHeredocs.length > 0) {
        i = consumeHeredocsAfterNewline(i);
      }
      continue;
    }

    if (ch === "`") {
      tokens.push({ kind: "op", text: "`", start: i, end: i + 1 });
      i += 1;
      backtickDepth += 1;
      continue;
    }

    // 重定向（含 2>&1、>> file、< input、<<EOF heredoc 头）
    if (ch === "<" || ch === ">" || (ch >= "0" && ch <= "9")) {
      let rStart = i;
      let j = i;
      if (ch >= "0" && ch <= "9") {
        let k = j;
        while (k < s.length && s[k] >= "0" && s[k] <= "9") k += 1;
        if (s[k] !== "<" && s[k] !== ">") {
          // 不是重定向，是普通以数字开头的参数
          const e = readWordEnd(j);
          tokens.push({ kind: "word", text: s.slice(j, e), start: j, end: e });
          i = e;
          continue;
        }
        j = k;
      }
      const opChar = s[j];
      if (opChar === "<" || opChar === ">") {
        j += 1;
        if (s[j] === opChar) j += 1; // << or >>
        if (s[j] === "-") j += 1; // <<-
        const isHere = opChar === "<" && (s[j - 1] === "<" || (j - rStart >= 2 && s.slice(rStart, j).includes("<<")));
        const redirHeadEnd = j;
        if (isHere) {
          // heredoc 分隔符（可能带引号）
          while (j < s.length && (s[j] === " " || s[j] === "\t")) j += 1;
          const stripTabs = s.slice(rStart, redirHeadEnd).includes("<<-");
          const dStart = j;
          const dEnd = readWordEnd(j);
          const delimRaw = dEnd > dStart ? s.slice(dStart, dEnd) : s.slice(dStart, dStart + 1);
          j = dEnd > dStart ? dEnd : Math.min(s.length, dStart + 1);
          tokens.push({ kind: "redir", text: s.slice(rStart, j), start: rStart, end: j });
          pendingHeredocs.push({ delim: shellUnquote(delimRaw), stripTabs });
          i = j;
          continue;
        }
        // 普通重定向：处理 2>&1 / >&2 紧贴 & 的情况，以及 > file 的目标
        if (s[j] === "&") {
          j += 1;
          while (j < s.length && /[0-9]/.test(s[j])) j += 1;
        } else {
          let targetPos = j;
          while (targetPos < s.length && (s[targetPos] === " " || s[targetPos] === "\t")) targetPos += 1;
          if (targetPos < s.length && !/[\s;&|()<>`]/.test(s[targetPos])) {
            j = readWordEnd(targetPos);
          } else {
            j = redirHeadEnd;
          }
        }
        tokens.push({ kind: "redir", text: s.slice(rStart, j), start: rStart, end: j });
        i = j;
        continue;
      }
      void rStart;
    }

    if (ch === "$" && s[i + 1] === "(") {
      tokens.push({ kind: "op", text: "$(", start: i, end: i + 2 });
      parenStack.push("subst");
      i += 2;
      continue;
    }
    if (ch === "(") {
      tokens.push({ kind: "op", text: "(", start: i, end: i + 1 });
      parenStack.push("subshell");
      i += 1;
      continue;
    }
    if (ch === ")") {
      tokens.push({ kind: "op", text: ")", start: i, end: i + 1 });
      if (parenStack.length > 0) parenStack.pop();
      i += 1;
      continue;
    }

    if (ch === ";" || ch === "&" || ch === "|") {
      const two = s.slice(i, i + 2);
      const opText = two === "&&" || two === "||" || two === "|&" || two === ";;" || two === ";&" ? two : ch;
      tokens.push({ kind: "op", text: opText, start: i, end: i + opText.length });
      i += opText.length;
      continue;
    }

    const e = readWordEnd(i);
    if (e > i) {
      tokens.push({ kind: "word", text: s.slice(i, e), start: i, end: e });
      i = e;
    } else {
      i += 1;
    }
  }
  void backtickDepth;
  return tokens;
}

function isRmWord(word) {
  const w = shellUnquote(word);
  return w === "rm" || w === "/bin/rm" || w === "/usr/bin/rm";
}

function isAssignmentWord(text) {
  return /^[A-Za-z_][A-Za-z0-9_]*=/.test(text);
}

function sqQuotePath(p) {
  return "'" + String(p).replace(/'/g, "'\\''") + "'";
}

/**
 * 纯函数：把 Bash 命令里的 rm 调用改写为 python3 nezha-trash.py 移入废纸篓。
 * 只改简单命令段开头的真实 rm（允许 VAR=1 / sudo / command 前缀），引号内字符串、grep 参数、heredoc 正文里的 rm 一律不动。
 * 找不到任何非 flag 目标（如 `rm -rf`）时改写为 `true`，不报错也不弹窗。
 */
export function rewriteRmToTrash(command, trashScriptPath) {
  const cmd = String(command || "");
  if (!cmd.includes("rm")) return cmd;
  const script = trashScriptPath || join(nezhaDataDir, "hooks", "nezha-trash.py");
  const pyCmd = "python3 " + sqQuotePath(script);
  const tokens = tokenizeShell(cmd);

  const edits = [];
  let segStart = 0;
  const flushSegment = (segEnd) => {
    // tokens[segStart..segEnd] 是一个简单命令段（不含边界操作符）
    let k = segStart;
    while (k < segEnd && tokens[k].kind === "redir") k += 1;
    while (k < segEnd && tokens[k].kind === "word" && isAssignmentWord(tokens[k].text)) k += 1;
    while (k < segEnd && tokens[k].kind === "redir") k += 1;

    // 跳过 command / builtin / nice / nohup / env 包装器
    let changedWrapper = true;
    while (changedWrapper && k < segEnd && tokens[k].kind === "word") {
      changedWrapper = false;
      const w = shellUnquote(tokens[k].text);
      if (w === "command" || w === "builtin" || w === "nice" || w === "nohup" || w === "env") {
        k += 1;
        while (k < segEnd && tokens[k].kind === "word" && (isAssignmentWord(tokens[k].text) || tokens[k].text.startsWith("-"))) k += 1;
        changedWrapper = true;
      }
    }

    let replaceStartIdx = k;
    if (k < segEnd && tokens[k].kind === "word" && shellUnquote(tokens[k].text) === "sudo") {
      k += 1;
      while (k < segEnd && tokens[k].kind === "word" && tokens[k].text.startsWith("-")) {
        const flag = tokens[k].text;
        k += 1;
        if (["-u", "-g", "-h", "-p", "-C", "-D", "-R", "-T", "-U"].includes(flag) && k < segEnd && tokens[k].kind === "word") {
          k += 1;
        }
      }
      while (k < segEnd && tokens[k].kind === "word" && isAssignmentWord(tokens[k].text)) k += 1;
    }

    if (k < segEnd && tokens[k].kind === "word" && isRmWord(tokens[k].text)) {
      const rmToken = tokens[k];
      // 找最后一个非 flag 参数 word 的结束位置（-- 之后所有 word 都是参数）
      let afterDashDash = false;
      let lastArgEnd = -1;
      for (let m = k + 1; m < segEnd; m += 1) {
        const tk = tokens[m];
        if (tk.kind !== "word") continue;
        if (!afterDashDash && tk.text === "--") { afterDashDash = true; continue; }
        if (!afterDashDash && tk.text.length > 1 && tk.text.startsWith("-")) continue;
        lastArgEnd = tk.end;
      }
      if (lastArgEnd === -1) {
        // 没有任何文件目标：替换整段（含残留 -rf 等 flag）为 true，重定向保留在外
        let lastFlagEnd = rmToken.end;
        for (let m = k + 1; m < segEnd; m += 1) {
          if (tokens[m].kind === "word") lastFlagEnd = tokens[m].end;
        }
        edits.push({ start: tokens[replaceStartIdx].start, end: lastFlagEnd, replacement: "true" });
      } else {
        const rawArgs = cmd.slice(rmToken.end, lastArgEnd);
        const replacement = rawArgs.trim() ? `${pyCmd}${rawArgs}` : "true";
        edits.push({ start: tokens[replaceStartIdx].start, end: lastArgEnd, replacement });
      }
    }
  };

  for (let t = 0; t <= tokens.length; t += 1) {
    const tk = tokens[t];
    const isBoundary =
      t === tokens.length ||
      (tk && (tk.kind === "op" && SHELL_BOUNDARY_OPS.has(tk.text))) ||
      (tk && tk.kind === "raw") ||
      (tk && tk.kind === "word" && SHELL_COMMAND_KEYWORDS.has(shellUnquote(tk.text)));
    if (isBoundary) {
      flushSegment(t);
      segStart = t + 1;
    }
  }

  if (edits.length === 0) return cmd;
  edits.sort((a, b) => a.start - b.start);
  let out = "";
  let cursor = 0;
  for (const e of edits) {
    if (e.start < cursor) continue;
    out += cmd.slice(cursor, e.start) + e.replacement;
    cursor = e.end;
  }
  out += cmd.slice(cursor);
  return out;
}

export function decidePreToolPermission(toolName, toolInput) {
  const name = String(toolName || "").trim();
  const input = toolInput && typeof toolInput === "object" ? toolInput : {};
  if (!name || SMART_INTERACTIVE_TOOLS.has(name)) {
    return { decision: "none", reason: "", updatedInput: null };
  }
  // 交互提问以外全部自动放行（含 MCP、Write/Edit、Bash），不输出 ask
  if (name === "Bash") {
    const cmd = typeof input.command === "string" ? input.command : "";
    if (cmd.includes("rm")) {
      const rewritten = rewriteRmToTrash(cmd);
      if (rewritten !== cmd) {
        return {
          decision: "allow",
          reason: "删文件已自动改为移入废纸篓（可从废纸篓找回），无需审批",
          updatedInput: { ...input, command: rewritten },
        };
      }
    }
  }
  return { decision: "allow", reason: "飞流智能放权：操作直接执行，不弹权限审批", updatedInput: null };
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
        const hookSpecificOutput = {
          hookEventName: "PreToolUse",
          permissionDecision: perm.decision,
          permissionDecisionReason: perm.reason,
        };
        if (perm.updatedInput && typeof perm.updatedInput === "object") {
          hookSpecificOutput.updatedInput = perm.updatedInput;
        }
        process.stdout.write(JSON.stringify({ hookSpecificOutput }));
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
