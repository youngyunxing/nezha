import { isActiveTaskStatus, taskSessionId, type ProjectAvatarColor, type Task } from "../../types";
import { useI18n } from "../../i18n";
import { ContextMenu } from "../ContextMenu";
import { TabColorPicker } from "../main-tabs/TabColorPicker";

/** 右键点在哪条任务上（坐标 + 那条任务）。 */
export type TaskContextMenuState = { x: number; y: number; task: Task };

/** 任务列表的右键菜单：恢复会话（仅非活跃任务）/ 重命名 / 收藏 / 删除。
 *  行内那对「收藏、删除」小按钮已删掉 —— 悬停才出现的小图标既难点中也容易误触。
 *  菜单本体（遮罩、贴光标、夹进视口）走公共的 `ContextMenu`。 */
export function TaskContextMenu({
  ctxMenu,
  onClose,
  onRename,
  onToggleStar,
  onDelete,
  onRestore,
  onResume,
  colorPicker,
}: {
  ctxMenu: TaskContextMenuState;
  onClose: () => void;
  onRename: () => void;
  onToggleStar: () => void;
  onDelete: () => void;
  /** 「历史」组里的已删除任务：只给「恢复」（把 deleted 标记抹掉） */
  onRestore?: () => void;
  onResume: () => void;
  /** 会话标签右键时才给：改这个标签的颜色（任务列表里的右键不需要） */
  colorPicker?: { current: ProjectAvatarColor | null; onPick: (color: ProjectAvatarColor) => void };
}) {
  const { t } = useI18n();
  const task = ctxMenu.task;
  const canResume =
    (task.agent === "shell" || Boolean(taskSessionId(task))) &&
    (task.status === "interrupted" || !isActiveTaskStatus(task.status));

  return (
    <ContextMenu
      anchor={ctxMenu}
      onClose={onClose}
      narrow
      items={
        task.deleted
          ? [{ label: t("task.restore"), onSelect: () => onRestore?.() }]
          : [
              ...(canResume ? [{ label: t("localSession.resumeSession"), onSelect: onResume }] : []),
              { label: t("task.renameTask"), onSelect: onRename },
              {
                label: task.starred ? t("task.unstar") : t("task.star"),
                onSelect: onToggleStar,
              },
              { label: t("task.deleteTask"), onSelect: onDelete, destructive: true },
            ]
      }
      footer={colorPicker && <TabColorPicker current={colorPicker.current} onPick={colorPicker.onPick} />}
    />
  );
}
