import { describe, expect, it } from "vitest";
import { Terminal } from "@xterm/xterm";
import { CLAUDE_SLASH_COMMANDS, slashCommandsFor, type SlashCommand } from "../slashCommands";
import {
  MAX_SLASH_SUGGESTIONS,
  SLASH_HINT_FALLBACK_BOTTOM,
  detectSlashHint,
  hintBottomOffset,
  matchSlashHint,
  readLineBeforeCursor,
  slashHintKey,
} from "../slashHint";

/** 拿真实表来测 —— 判据是「表里有什么」，用假表测不出误报 */
const claude = CLAUDE_SLASH_COMMANDS;

describe("matchSlashHint", () => {
  it("认出 Claude Code 真实的输入行（❯ + 不换行空格）", () => {
    // 这行的形状是从 app 存的终端快照里扒出来的真东西，别改
    const m = matchSlashHint("\u276f\u00a0/comp", claude);
    expect(m?.token).toBe("/comp");
    expect(m?.exact).toBeNull();
    expect(m?.suggestions.map((c) => c.name)).toContain("compact");
  });

  it("输入框被换了一套装饰也认得出（老版本 / 别的 TUI）", () => {
    for (const line of ["│ > /comp", "> /comp", "❯ /comp", "  /comp", "› /comp"]) {
      expect(matchSlashHint(line, claude)?.token, line).toBe("/comp");
    }
  });

  it("认出 Claude Code 输入框里的命令（带边框和提示符）", () => {
    const m = matchSlashHint("│ > /comp", claude);
    expect(m?.token).toBe("/comp");
    expect(m?.exact).toBeNull();
    expect(m?.suggestions.map((c) => c.name)).toContain("compact");
  });

  it("命令名敲全了就切成「用法 + 说明」", () => {
    const m = matchSlashHint("│ > /compact", claude);
    expect(m?.exact?.name).toBe("compact");
    expect(m?.exact?.usage).toBe("<可选的摘要指令>");
    expect(m?.suggestions).toEqual([]);
  });

  it("接着敲参数时提示不消失（还要看用法）", () => {
    const m = matchSlashHint("│ > /compact 我自己的摘要要求", claude);
    expect(m?.exact?.name).toBe("compact");
    expect(m?.token).toBe("/compact");
  });

  it("别名按本名解析", () => {
    expect(matchSlashHint("/quit", claude)?.exact?.name).toBe("exit");
    expect(matchSlashHint("/new", claude)?.exact?.name).toBe("clear");
  });

  it("别名的前缀也算候选", () => {
    expect(matchSlashHint("/qui", claude)?.suggestions.map((c) => c.name)).toContain("exit");
  });

  it("斜杠后面还是空的就不显示", () => {
    expect(matchSlashHint("│ > /", claude)).toBeNull();
    expect(matchSlashHint("│ > / ", claude)).toBeNull();
  });

  it("不在行首的斜杠不算", () => {
    expect(matchSlashHint("│ > 看看 /help 说什么", claude)).toBeNull();
  });

  it("输出里的路径不会误报", () => {
    expect(matchSlashHint("/usr/local/bin/node", claude)).toBeNull();
    expect(matchSlashHint("│ > /tmp/a/b.log", claude)).toBeNull();
  });

  it("表里没有的命令名不显示", () => {
    expect(matchSlashHint("/zzznotacommand", claude)).toBeNull();
  });

  it("超长的垃圾不当命令", () => {
    expect(matchSlashHint(`/${"a".repeat(60)}`, claude)).toBeNull();
  });

  it("名字命中的排在别名命中的前面", () => {
    // `/c` 也会匹配 resume（别名 continue），但它不该挤掉 context
    const names = matchSlashHint("/c", claude)?.suggestions.map((c) => c.name) ?? [];
    expect(names).toEqual(["clear", "compact", "context", "copy"]);
  });

  it("只有别名命中时照样给出来", () => {
    const names = matchSlashHint("/conti", claude)?.suggestions.map((c) => c.name) ?? [];
    expect(names).toEqual(["resume"]);
  });

  it("候选数量封顶", () => {
    const m = matchSlashHint("/c", claude);
    expect(m?.suggestions.length).toBe(MAX_SLASH_SUGGESTIONS);
  });

  it("空表直接不显示", () => {
    expect(matchSlashHint("/help", [] as readonly SlashCommand[])).toBeNull();
  });
});

describe("slashHintKey", () => {
  it("内容一样就是同一个 key（避免每条输出都 setState）", () => {
    expect(slashHintKey(matchSlashHint("/help", claude))).toBe(
      slashHintKey(matchSlashHint("│ > /help", claude)),
    );
  });

  it("换了命令就换 key", () => {
    expect(slashHintKey(matchSlashHint("/help", claude))).not.toBe(
      slashHintKey(matchSlashHint("/clear", claude)),
    );
    expect(slashHintKey(matchSlashHint("/com", claude))).not.toBe(
      slashHintKey(matchSlashHint("/cop", claude)),
    );
  });

  it("没命中就是空 key", () => {
    expect(slashHintKey(null)).toBe("");
  });
});

describe("命令表", () => {
  it("claude 有表，其它 agent 暂时没有", () => {
    expect(slashCommandsFor("claude")).toBe(claude);
    expect(slashCommandsFor("codex")).toEqual([]);
    expect(slashCommandsFor("codex")).toEqual([]);
    expect(slashCommandsFor("shell")).toEqual([]);
  });

  it("每条都有中文说明，命令名不重复", () => {
    const names = claude.map((c) => c.name);
    expect(new Set(names).size).toBe(names.length);
    for (const c of claude) expect(c.zh.length).toBeGreaterThan(0);
  });

  it("不含 skill 注册表混进来的假命令", () => {
    // 这些曾经被扫进来过，敲下去报 Unknown command：`jo({name:...})` 是 skill
    // 注册表，不是斜杠命令；另外几条是按套餐/平台开关、本地菜单里根本没有的。
    const bad = [
      "explain-usage", "doctor", "run", "setup-claude", "batch", "debug",
      "design-sync", "claude-api", "claude-in-chrome", "update-config",
      "voice", "teleport", "install", "version", "upgrade", "artifacts",
    ];
    for (const name of bad) {
      expect(claude.some((c) => c.name === name), `${name} 不该在表里`).toBe(false);
    }
  });

  it("常用命令排在前面，前缀候选优先给它们", () => {
    expect(claude[0].name).toBe("help");
    expect(matchSlashHint("/co", claude)?.suggestions[0].name).toBe("compact");
  });
});

describe("从真实 xterm buffer 里读光标行", () => {
  /** Claude Code 的输入框长这样：┌ 边框，里面一行 `> 输入内容` */
  const BOX = "╭────────────────╮\r\n│ > /comp\r\n╰────────────────╯";

  function makeTerm(cols = 40, rows = 8) {
    const term = new Terminal({ cols, rows, scrollback: 100 });
    const write = (data: string) => new Promise<void>((r) => term.write(data, r));
    return { term, write };
  }

  it("光标停在输入行中间时读到的是「光标之前的那段」", async () => {
    const { term, write } = makeTerm();
    // CUP 的列号从 1 起算：第 10 列 = 光标停在 `p` 后面（0 基 cursorX = 9）
    await write(`${BOX}\x1b[2;10H`);
    expect(readLineBeforeCursor(term)).toBe("│ > /comp");
    expect(detectSlashHint(term, claude)?.suggestions.map((c) => c.name)).toContain("compact");
  });

  it("光标跑到行尾空白处也只读到空白，不会误伤正文", async () => {
    const { term, write } = makeTerm();
    await write(`${BOX}\x1b[2;17H`);
    expect(readLineBeforeCursor(term)).toBe(`│ > /comp${" ".repeat(7)}`);
    // 光标之后的内容不算数，所以还是认得出 /comp
    expect(detectSlashHint(term, claude)?.exact).toBeNull();
  });

  it("真实输入行的形状（分隔线 + ❯）也认得出", async () => {
    const { term, write } = makeTerm(40, 8);
    // 不写行尾回车：光标自然停在 `/co` 后面，不用去猜提示符占几列
    await write("─".repeat(30) + "\r\n\u276f\u00a0/co");
    expect(readLineBeforeCursor(term)).toBe("\u276f\u00a0/co");
    expect(detectSlashHint(term, claude)?.suggestions.map((c) => c.name)).toContain("compact");
  });

  it("画面滚上去以后光标行照样读得对（baseY + cursorY）", async () => {
    const { term, write } = makeTerm(40, 8);
    await write("填充行\r\n".repeat(20));
    // 输入行是 buffer 里倒数第二行 → 滚上去以后落在视口第 7 行
    await write(`${BOX}\x1b[7;10H`);
    expect(term.buffer.active.baseY).toBeGreaterThan(0);
    expect(readLineBeforeCursor(term)).toBe("│ > /comp");
    expect(detectSlashHint(term, claude)?.suggestions.map((c) => c.name)).toContain("compact");
  });

  it("输入行被清空后提示就没了", async () => {
    const { term, write } = makeTerm();
    await write(`${BOX}\x1b[2;11H`);
    expect(detectSlashHint(term, claude)).not.toBeNull();
    await write("\x1b[2;5H\x1b[K"); // 回到行首、擦掉这一行
    expect(detectSlashHint(term, claude)).toBeNull();
  });

  it("上滚读历史时不弹（viewportY < baseY：光标行已经不是输入框了）", async () => {
    const { term, write } = makeTerm(40, 8);
    await write("填充行\r\n".repeat(20));
    await write(`${BOX}\x1b[7;10H`);
    expect(detectSlashHint(term, claude)).not.toBeNull();
    term.scrollLines(-3); // 用户上滚读历史
    expect(term.buffer.active.viewportY).toBeLessThan(term.buffer.active.baseY);
    expect(detectSlashHint(term, claude)).toBeNull();
  });
});

describe("hintBottomOffset：提示条浮在光标行的上一行", () => {
  /** 真 CLI 抓下来的那屏：30 行、光标在第 26 行（0 基），输入行是倒数第 4 行 */
  const REAL = { containerHeight: 30 * 17, screenTop: 0, screenHeight: 30 * 17, rows: 30 };

  it("光标在第 26 行时，返回的距离正好是那一行的上边缘", () => {
    expect(hintBottomOffset({ ...REAL, cursorRow: 26 })).toBe(68); // 4 行 × 17px
  });

  it("光标行越往下，提示条越低（跟着走）", () => {
    const high = hintBottomOffset({ ...REAL, cursorRow: 20 });
    const low = hintBottomOffset({ ...REAL, cursorRow: 29 });
    expect(high).toBeGreaterThan(low);
    expect(low).toBe(17);
  });

  it("屏幕不在容器顶上（比如上面还有一条头部）也要对得上", () => {
    // 屏幕顶边下移 34px，光标行上边缘跟着下移，bottom 相应减少
    expect(hintBottomOffset({ ...REAL, screenTop: 34, cursorRow: 26 })).toBe(34);
  });

  it("光标贴顶时别把提示条顶出容器", () => {
    expect(hintBottomOffset({ ...REAL, cursorRow: 0 })).toBe(30 * 17 - 32);
  });

  it("量不出来就退回兜底位置", () => {
    const bad = { ...REAL, cursorRow: 26, screenHeight: 0 };
    expect(hintBottomOffset(bad)).toBe(SLASH_HINT_FALLBACK_BOTTOM);
    expect(hintBottomOffset({ ...REAL, cursorRow: 26, rows: 0 })).toBe(SLASH_HINT_FALLBACK_BOTTOM);
    expect(hintBottomOffset({ ...REAL, cursorRow: 26, containerHeight: 0 })).toBe(
      SLASH_HINT_FALLBACK_BOTTOM,
    );
  });
});
