import type { AgentType, TaskStatus } from "./types";

/** 单独一个 Esc 打断本轮生成时，把任务从 running 落到「有新回复」。
 *  纯终端任务不算：那里 Esc 是高频键（vim / less / TUI 菜单），跟 agent 的「中断」不是一件事。 */
export function shouldFinishTaskOnEscape(
  data: string,
  status: TaskStatus,
  agent: AgentType,
): boolean {
  return data === "\x1b" && status === "running" && agent !== "shell";
}
