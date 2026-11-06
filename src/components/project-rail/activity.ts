import { isVisibleTask } from "../../taskDeletion";
import { isActiveTaskStatus, type Project, type Task } from "../../types";
import { isUnreadAttention, type AttentionSeenMap } from "../../attentionSeen";

export type ProjectStatus = "attention" | "running" | null;

export type ProjectActivity = {
  status: ProjectStatus;
  attentionCount: number;
};

export const EMPTY_PROJECT_ACTIVITY: ProjectActivity = { status: null, attentionCount: 0 };

export function getProjectActivity(
  activityByProjectId: Map<string, ProjectActivity>,
  projectId: string,
): ProjectActivity {
  return activityByProjectId.get(projectId) ?? EMPTY_PROJECT_ACTIVITY;
}

export function buildProjectActivityMap(
  tasks: Task[],
  seen: AttentionSeenMap = {},
): Map<string, ProjectActivity> {
  const activityByProjectId = new Map<string, ProjectActivity>();
  for (const task of tasks) {
    // 删掉的任务不该再让小标亮起来或计数
    if (!isVisibleTask(task)) continue;
    let activity = activityByProjectId.get(task.projectId);
    if (!activity) {
      activity = { status: null, attentionCount: 0 };
      activityByProjectId.set(task.projectId, activity);
    }

    if (task.status === "input_required" || task.status === "awaiting_review") {
      // 看过的等待不再亮标：小标只提示「有你还没看到的」
      if (isUnreadAttention(task, seen)) {
        activity.attentionCount += 1;
        activity.status = "attention";
      }
    } else if (task.status === "interrupted") {
      if (isUnreadAttention(task, seen)) activity.status = "attention";
    } else if (
      (task.status === "running" || task.status === "pending" || task.status === "idle") &&
      activity.status === null
    ) {
      activity.status = "running";
    }
  }
  return activityByProjectId;
}

export function sortProjectsByActivity(projects: Project[], tasks: Task[]): Project[] {
  const lastActiveAtByProjectId = new Map<string, number>();
  for (const task of tasks) {
    if (!isVisibleTask(task) || !isActiveTaskStatus(task.status)) continue;
    const activeAt = task.updatedAt ?? task.createdAt;
    lastActiveAtByProjectId.set(
      task.projectId,
      Math.max(activeAt, lastActiveAtByProjectId.get(task.projectId) ?? 0),
    );
  }

  return [...projects].sort((a, b) => {
    const aActiveAt = lastActiveAtByProjectId.get(a.id);
    const bActiveAt = lastActiveAtByProjectId.get(b.id);
    if (aActiveAt === undefined && bActiveAt === undefined) return 0;
    if (aActiveAt === undefined) return 1;
    if (bActiveAt === undefined) return -1;
    return bActiveAt - aActiveAt;
  });
}
