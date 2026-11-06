import type { TaskStatus } from "./types";

export function shouldFinishTaskOnEscape(data: string, status: TaskStatus): boolean {
  return data === "\x1b" && status === "running";
}
