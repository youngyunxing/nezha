import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type { Terminal } from "@xterm/xterm";

interface TerminalFocusTarget {
  focus: Terminal["focus"];
  textarea?: Pick<HTMLTextAreaElement, "blur"> | null;
}

export async function focusTerminalFromPointer(term: TerminalFocusTarget): Promise<void> {
  await getCurrentWindow().setFocus();
  await getCurrentWebview().setFocus();
  term.textarea?.blur();
  term.focus();
}
