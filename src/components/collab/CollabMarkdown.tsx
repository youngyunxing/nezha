import { memo, useMemo } from "react";
import { MarkdownPreviewContent } from "../file-viewer/MarkdownPreviewContent";
import { renderChatMarkdownHtml } from "../../utils/markdownSafe";

/**
 * 协同总控气泡正文（memo 化：输入框打字等无关重渲染不重复解析 Markdown）。
 * 链接点击复用 MarkdownPreviewContent：http(s) 走系统浏览器 openUrl，#锚点走回调，危险协议拦截。
 */
export const CollabMarkdown = memo(function CollabMarkdown({
  text,
  onJumpHeading,
}: {
  text: string;
  onJumpHeading?: (id: string) => void;
}) {
  const html = useMemo(() => renderChatMarkdownHtml(text), [text]);
  return <MarkdownPreviewContent html={html} onJump={(id) => onJumpHeading?.(id)} />;
});
