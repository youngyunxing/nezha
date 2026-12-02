import type { Task, TaskStatus } from "./types";

/**
 * 状态变化是否算一次「新活动」。
 *
 * 启动自动恢复会按顺序把中断任务重新拉起，后端每起一个就发一条 idle。那只是恢复
 * 过程，不是用户产生的新活动；若给它盖 now，后恢复的任务时间更大，任务列表和项目栏
 * 都会把它顶到最上面，恢复顺序当场反过来。
 */
export function nextTaskUpdatedAt(
  task: Task,
  now: number,
  preserveActivityTime: boolean,
): number | undefined {
  return preserveActivityTime ? task.updatedAt : now;
}

export interface TaskStatusChange {
  now: number;
  /** hook / CLI 显式给的注意力时间；缺省按 now。 */
  attentionRequestedAt?: number;
  failureReason?: string;
  /** 启动恢复阶段：只改状态，不把这次生命周期变化算成新活动。 */
  preserveActivityTime?: boolean;
}

/**
 * 计算一次任务状态变更。无实际变化时返回原对象，调用方可据此跳过写盘。
 *
 * 规则与 App 原内联实现一致：input_required / awaiting_review 记注意力时间，
 * 其余状态清掉；failed 附带原因。
 */
export function applyTaskStatusChange(
  task: Task,
  status: TaskStatus,
  change: TaskStatusChange,
): Task {
  const attentionRequestedAt =
    status === "input_required" || status === "awaiting_review"
      ? (change.attentionRequestedAt ?? change.now)
      : undefined;

  if (task.status === status && task.attentionRequestedAt === attentionRequestedAt) {
    return task;
  }

  const updated: Task = {
    ...task,
    status,
    attentionRequestedAt,
    updatedAt: nextTaskUpdatedAt(task, change.now, change.preserveActivityTime ?? false),
  };
  if (status === "failed" && change.failureReason) {
    updated.failureReason = change.failureReason;
  }
  return updated;
}
