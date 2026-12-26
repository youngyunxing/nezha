import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import s from "../styles";
import { invoke } from "@tauri-apps/api/core";
import { Check, ChevronDown, ChevronUp, Copy } from "lucide-react";
import { marked, type Token, type Tokens } from "marked";
import { useI18n } from "../i18n";
import type { ThemeVariant } from "../types";
import { highlightCode } from "../highlight";
import { scrollJumpForKey } from "../shortcuts";
import { writeClipboardText } from "./file-explorer/clipboard";
import { pickCopyTextForContainer } from "../utils/selectionCopy";
import { useAutoCopyOnSelect } from "../hooks/useAutoCopyOnSelect";
import { formatTurnPairText, precedingUserText } from "../sessionText";

interface SessionContent {
  type: "text" | "tool_use" | "thinking";
  text?: string;
  id?: string;
  name?: string;
  input?: string;
  thinking?: string;
}

interface SessionMessage {
  role: "user" | "assistant";
  content: SessionContent[];
}

function UserMessageBubble({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const boxRef = useRef<HTMLDivElement>(null);

  const handleCopy = () => {
    const { text: toCopy } = pickCopyTextForContainer(boxRef.current, text);
    void writeClipboardText(toCopy)
      .then(() => {
        setCopied(true);
        setTimeout(() => setCopied(false), 1500);
      })
      .catch(() => {});
  };

  return (
    <div style={{ marginBottom: 14, display: "flex", justifyContent: "flex-end" }}>
      <div className="user-message-bubble" ref={boxRef} style={{ maxWidth: "72%" }}>
        <div className="user-msg-text">{text}</div>
        <div className="msg-action-row msg-action-row-right">
          <button
            type="button"
            className="msg-copy-btn"
            data-testid="user-msg-copy-btn"
            title="复制选中的文字（未选中则复制本条）"
            aria-label="复制用户消息"
            onMouseDown={(e) => e.preventDefault()}
            onClick={handleCopy}
          >
            {copied ? <Check size={12} /> : <Copy size={12} />}
            <span>{copied ? "已复制" : "复制"}</span>
          </button>
        </div>
      </div>
    </div>
  );
}

type MarkdownBlock = { kind: "html"; html: string } | { kind: "code"; code: string; lang?: string };

/** 把 markdown 按「代码块 / 其余」切开：代码块要异步高亮，其余整段同步渲染。 */
function splitMarkdown(text: string): MarkdownBlock[] {
  const blocks: MarkdownBlock[] = [];
  let buffer: Token[] = [];

  const flush = () => {
    if (buffer.length === 0) return;
    blocks.push({ kind: "html", html: marked.parser(buffer, { async: false }) as string });
    buffer = [];
  };

  for (const token of marked.lexer(text)) {
    if (token.type === "code") {
      flush();
      const code = token as Tokens.Code;
      blocks.push({ kind: "code", code: code.text, lang: code.lang || undefined });
    } else {
      buffer.push(token);
    }
  }
  flush();
  return blocks;
}

function CodeBlock({
  code,
  lang,
  themeVariant,
}: {
  code: string;
  lang?: string;
  themeVariant: ThemeVariant;
}) {
  const [html, setHtml] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setHtml(null);
    highlightCode(code, lang, themeVariant)
      .then((result) => {
        if (!cancelled) setHtml(result);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [code, lang, themeVariant]);

  // 高亮未就绪（首次懒加载 shiki）或语言未知时，先按普通代码块呈现。
  if (!html) {
    return (
      <div className="session-prose">
        <pre>
          <code>{code}</code>
        </pre>
      </div>
    );
  }
  return <div className="session-prose session-code" dangerouslySetInnerHTML={{ __html: html }} />;
}

function MarkdownBody({ text, themeVariant }: { text: string; themeVariant: ThemeVariant }) {
  const blocks = useMemo(() => splitMarkdown(text), [text]);
  return (
    <>
      {blocks.map((block, i) =>
        block.kind === "html" ? (
          <div key={i} className="session-prose" dangerouslySetInnerHTML={{ __html: block.html }} />
        ) : (
          <CodeBlock key={i} code={block.code} lang={block.lang} themeVariant={themeVariant} />
        ),
      )}
    </>
  );
}

function AssistantMessageBlock({
  textParts,
  prevUserText,
  themeVariant,
}: {
  textParts: SessionContent[];
  prevUserText: string;
  themeVariant: ThemeVariant;
}) {
  const [copiedKind, setCopiedKind] = useState<"one" | "turn" | null>(null);
  const boxRef = useRef<HTMLDivElement>(null);
  const fullText = textParts.map((t) => (t.text ?? "").trim()).filter(Boolean).join("\n\n");

  const flash = (kind: "one" | "turn") => {
    setCopiedKind(kind);
    setTimeout(() => setCopiedKind((cur) => (cur === kind ? null : cur)), 1500);
  };

  const handleCopyOne = () => {
    const { text: toCopy } = pickCopyTextForContainer(boxRef.current, fullText);
    void writeClipboardText(toCopy).then(() => flash("one")).catch(() => {});
  };

  const handleCopyTurn = () => {
    const pair = formatTurnPairText(prevUserText, fullText, { userLabel: "你", assistantLabel: "Claude" });
    void writeClipboardText(pair).then(() => flash("turn")).catch(() => {});
  };

  return (
    <div className="assistant-message-block session-selectable" ref={boxRef} style={{ marginBottom: 18, maxWidth: "82%" }}>
      {textParts.map((t, i) => (
        <MarkdownBody key={i} text={t.text ?? ""} themeVariant={themeVariant} />
      ))}
      <div className="msg-action-row">
        <button
          type="button"
          className="msg-copy-btn"
          data-testid="assistant-msg-copy-btn"
          title="复制选中的文字（未选中则复制本条 AI 回复）"
          aria-label="复制 AI 回复"
          onMouseDown={(e) => e.preventDefault()}
          onClick={handleCopyOne}
        >
          {copiedKind === "one" ? <Check size={12} /> : <Copy size={12} />}
          <span>{copiedKind === "one" ? "已复制" : "复制本条"}</span>
        </button>
        {prevUserText && (
          <button
            type="button"
            className="msg-copy-btn"
            data-testid="assistant-msg-copy-turn-btn"
            title="复制本轮提问和回答"
            aria-label="复制本轮问答"
            onMouseDown={(e) => e.preventDefault()}
            onClick={handleCopyTurn}
          >
            {copiedKind === "turn" ? <Check size={12} /> : <Copy size={12} />}
            <span>{copiedKind === "turn" ? "已复制" : "复制本轮问答"}</span>
          </button>
        )}
      </div>
    </div>
  );
}

function MessageBlock({
  message,
  index,
  messages,
  themeVariant,
}: {
  message: SessionMessage;
  index: number;
  messages: SessionMessage[];
  themeVariant: ThemeVariant;
}) {
  const isUser = message.role === "user";

  if (isUser) {
    const text = message.content
      .filter((c) => c.type === "text")
      .map((c) => c.text ?? "")
      .join("\n");
    if (!text.trim()) return null;
    return <UserMessageBubble text={text} />;
  }

  // 只留「助手说过的话」：工具调用（bash / 读写文件…）与思考块一律不展示——回放的
  // 价值是双方对话本身，工具噪声会把对话冲散。
  const textParts = message.content.filter((c) => c.type === "text" && (c.text ?? "").trim());
  if (textParts.length === 0) return null;

  return (
    <AssistantMessageBlock
      textParts={textParts}
      prevUserText={precedingUserText(messages, index)}
      themeVariant={themeVariant}
    />
  );
}

export function SessionView({
  sessionPath,
  themeVariant,
  topRightSlot,
  active = true,
}: {
  sessionPath: string;
  themeVariant: ThemeVariant;
  /** 右上角那一排里、跳转按钮右边的插槽（RunningView 用来放「会话管理」） */
  topRightSlot?: ReactNode;
  /** 这个视图当前是否真的显示着。不可见的项目页 / 关掉的记录标签里实例还挂着，
   *  但它们不该响应快捷键（否则每个实例都白滚一遍，还会抢 preventDefault）。 */
  active?: boolean;
}) {
  const autoCopyRef = useAutoCopyOnSelect<HTMLDivElement>(active);
  const { t } = useI18n();
  const [messages, setMessages] = useState<SessionMessage[]>([]);
  const [source, setSource] = useState<string>("live");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  // 打开就停在最新一条。用户自己往上滚之后就不再自动贴底 —— 读历史时不该被拽回去。
  const pinnedRef = useRef(true);

  useEffect(() => {
    // 所有项目页和已结束任务都保持挂载；不可见实例不能一启动就把各自的
    // JSONL 全读一遍。等真正显示时再加载，也避免旧会话的慢响应覆盖新会话。
    if (!active) return;
    let cancelled = false;
    setLoading(true);
    setError(null);
    setSource("live");
    // 换会话重新钉回底部
    pinnedRef.current = true;
    invoke<{ messages?: SessionMessage[]; source?: string } | SessionMessage[]>("read_session_replay", { sessionPath })
      .then((res) => {
        if (cancelled) return;
        const list = Array.isArray(res) ? res : Array.isArray(res?.messages) ? res.messages : [];
        setMessages(list);
        setSource(!Array.isArray(res) && typeof res?.source === "string" ? res.source : "live");
        setLoading(false);
      })
      .catch((err) => {
        if (cancelled) return;
        setError(String(err));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [active, sessionPath]);

  const jumpToTop = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    pinnedRef.current = false; // 跳上去就别再被"贴底"拽回来
    el.scrollTop = 0;
  }, []);

  const jumpToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    pinnedRef.current = true;
    el.scrollTop = el.scrollHeight;
  }, []);

  const handleScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    // 贴底判据：离底部 8px 以内算还在底部（浮点误差 + 行高变化留点余量）
    pinnedRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 8;
  }, []);

  // 打开后跟着内容长高走到底：代码块是懒高亮的（shiki 异步），首屏渲染完还会继续变高，
  // 只滚一次会停在中间。
  useEffect(() => {
    const el = scrollRef.current;
    const content = contentRef.current;
    if (!el || !content || loading) return;
    const stick = () => {
      if (pinnedRef.current) el.scrollTop = el.scrollHeight;
    };
    stick();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(stick);
    observer.observe(content);
    return () => observer.disconnect();
  }, [loading, sessionPath]);

  // Cmd + ↑↓：和终端那套一致（Home / End 是滚动容器的原生行为，不用管）。
  // 两处守卫：
  // - 焦点在输入框里时不要抢 —— macOS 上 Cmd+↑↓ 是「光标到文档首/尾」，属于输入框自己；
  // - 视图不可见时（切到别的项目、记录标签关掉）不抢 —— 挂着的实例不该响应。
  useEffect(() => {
    if (!active) return;
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target instanceof HTMLElement ? event.target : null;
      if (target?.closest("input, textarea, select, [contenteditable='true']")) return;
      const jump = scrollJumpForKey(event);
      if (!jump) return;
      event.preventDefault();
      if (jump === "top") jumpToTop();
      else jumpToBottom();
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [active, jumpToBottom, jumpToTop]);

  return (
    <div ref={autoCopyRef} style={s.sessionScrollWrap}>
      <div
        ref={scrollRef}
        className="session-scroll-pane"
        style={s.sessionScrollPane}
        onScroll={handleScroll}
      >
        <div ref={contentRef}>
          {loading && <div style={s.sessionPaneHint}>{t("session.loading")}</div>}
          {error && (
            <div style={{ ...s.sessionPaneHint, color: "var(--text-muted)" }}>
              {t("session.unableToLoad", { error })}
            </div>
          )}
          {!loading && !error && source === "archive" && (
            <div className="session-source-banner" data-testid="session-source-archive">
              正在展示飞流归档保存的历史副本：原会话文件已不在原路径（或已被 Claude 清理），完整历史已在飞流归档中保留；点恢复仍可直接接着聊。
            </div>
          )}
          {!loading && !error && source === "screen" && (
            <div className="session-source-banner session-source-banner-warn" data-testid="session-source-screen">
              原会话记录已被 Claude 的 30 天保留期清理（不在飞流归档中）。以下内容由本地终端屏幕快照清洗还原，可能不含最早段落或带换行碎片。
            </div>
          )}
          {!loading && !error && messages.length === 0 && (
            <div style={s.sessionPaneHint}>{t("session.noMessages")}</div>
          )}
          {messages.map((msg, i) => (
            <MessageBlock key={i} message={msg} index={i} messages={messages} themeVariant={themeVariant} />
          ))}
        </div>
      </div>
      {/* 右上角一对跳转按钮：和终端那颗一致（那边是 Cmd + ↑↓）*/}
      <div style={s.sessionScrollJump}>
        <button
          type="button"
          style={s.sessionScrollJumpBtn}
          title={t("session.jumpTop")}
          aria-label={t("session.jumpTop")}
          onClick={jumpToTop}
        >
          <ChevronUp size={13} strokeWidth={2.2} />
        </button>
        <button
          type="button"
          style={s.sessionScrollJumpBtn}
          title={t("session.jumpBottom")}
          aria-label={t("session.jumpBottom")}
          onClick={jumpToBottom}
        >
          <ChevronDown size={13} strokeWidth={2.2} />
        </button>
        {topRightSlot}
      </div>
    </div>
  );
}
