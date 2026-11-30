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

export type ProjectActivityStamp = readonly [projectId: string, activeAt: number];

/** 各活跃项目及其最近活跃时间，按时间倒序。 */
export function activeProjectActivity(projects: Project[], tasks: Task[]): ProjectActivityStamp[] {
  const lastActiveAtByProjectId = new Map<string, number>();
  for (const task of tasks) {
    if (!isVisibleTask(task) || !isActiveTaskStatus(task.status)) continue;
    const activeAt = task.updatedAt ?? task.createdAt;
    lastActiveAtByProjectId.set(
      task.projectId,
      Math.max(activeAt, lastActiveAtByProjectId.get(task.projectId) ?? 0),
    );
  }

  return projects
    .filter((project) => lastActiveAtByProjectId.has(project.id))
    .sort((a, b) => (lastActiveAtByProjectId.get(b.id) ?? 0) - (lastActiveAtByProjectId.get(a.id) ?? 0))
    .map((project) => [project.id, lastActiveAtByProjectId.get(project.id) ?? 0] as const);
}

/** 有活跃任务的项目，按最近活跃时间倒序的 id 列表（没有活跃任务的项目不在里面）。 */
export function activeProjectOrder(projects: Project[], tasks: Task[]): string[] {
  return activeProjectActivity(projects, tasks).map(([projectId]) => projectId);
}

/** 是否出现了值得上浮的新活动。
 *
 *  只看 id 次序会漏掉「最活跃项目又运行了一轮」：次序没变，但用户若刚拖过项目栏，
 *  这次新活动仍应把它重新顶上去。反过来，任务结束 / 删除导致活跃时间不变或倒退时
 *  不算新活动，不能借此让另一个较旧的项目反超。 */
export function hasNewProjectActivity(
  previous: ReadonlyMap<string, number> | null,
  current: ProjectActivityStamp[],
): boolean {
  return current.some(
    ([projectId, activeAt]) => activeAt > (previous?.get(projectId) ?? Number.NEGATIVE_INFINITY),
  );
}

/** 把活跃项目搬到最前面（活跃度降序），其余项目保持当前相对顺序。
 *
 *  上浮和拖拽都是**事件**：活跃集合一变就调它一次并写盘，用户拖拽也直接写盘 ——
 *  谁后发生谁生效。不做成渲染期排序，否则拖出来的顺序会在下一帧被活跃度盖回去。
 *  已结束的活跃项目不会被主动下沉：留在上浮到的位置，自然形成「最近活跃优先」。 */
export function moveActiveProjectsToTop(projects: Project[], tasks: Task[]): Project[] {
  const activeIds = activeProjectOrder(projects, tasks);
  if (activeIds.length === 0) return projects;

  const projectById = new Map(projects.map((project) => [project.id, project] as const));
  const activeSet = new Set(activeIds);
  const next = [
    ...activeIds.map((id) => projectById.get(id)).filter((p): p is Project => !!p),
    ...projects.filter((project) => !activeSet.has(project.id)),
  ];

  // 顺序没变就返回原数组，调用方据此跳过写盘
  if (next.every((project, index) => project === projects[index])) return projects;
  return next;
}
