import { Marked } from "marked";
import DOMPurify from "dompurify";

/** 将 Markdown 渲染为经 DOMPurify 消毒的安全 HTML（供 worklog / Insights 候选预览复用）。 */
export function renderSafeMarkdownHtml(markdown: string): string {
  const instance = new Marked({ gfm: true, breaks: false });
  const html = instance.parse(markdown || "", { async: false }) as string;
  return DOMPurify.sanitize(html);
}
