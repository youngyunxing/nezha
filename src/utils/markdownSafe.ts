import { Marked } from "marked";
import DOMPurify from "dompurify";

/** 将 Markdown 渲染为经 DOMPurify 消毒的安全 HTML（供 worklog / Insights 候选预览复用）。 */
export function renderSafeMarkdownHtml(markdown: string): string {
  const instance = new Marked({ gfm: true, breaks: false });
  const html = instance.parse(markdown || "", { async: false }) as string;
  return DOMPurify.sanitize(html);
}

/**
 * 聊天消息专用 Markdown 渲染：开启 gfm + breaks:true（保留聊天里的单个换行，否则「汇报摘要：\n具体内容」会被并成一行），
 * 并经 DOMPurify 消毒（剥 script/onerror 等）。渲染方须配合 `white-space: normal` 容器避免 pre-wrap 把标签间换行变成空行。
 */
export function renderChatMarkdownHtml(markdown: string): string {
  const instance = new Marked({ gfm: true, breaks: true });
  const html = instance.parse(markdown || "", { async: false }) as string;
  return DOMPurify.sanitize(html);
}
