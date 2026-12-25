import { invoke } from "@tauri-apps/api/core";
import type { TaskCapabilityLaunch } from "../types";

export const EMPTY_TASK_CAPABILITY_LAUNCH: TaskCapabilityLaunch = {
  mcpConfigPath: null,
  pluginDir: null,
  taskSettingsPath: null,
  strictMcp: false,
  mounted: [],
  skipped: [],
};

/**
 * 在 `run_task` / `resume_task` 前向后端申请本任务的按需能力挂载参数（B3）。
 * 失败 fail-open：返回空参数，绝不因为能力匹配异常阻塞任务启动。
 * 非 Claude 任务（如纯终端 shell）直接返回空参数。
 */
export async function prepareTaskCapabilityLaunch(
  taskId: string,
  prompt: string,
  projectId: string | null | undefined,
  agent: string,
): Promise<TaskCapabilityLaunch> {
  if (agent !== "claude" || !taskId) return EMPTY_TASK_CAPABILITY_LAUNCH;
  try {
    const res = await invoke<TaskCapabilityLaunch | null>("capability_prepare_task_launch", {
      taskId,
      prompt: prompt ?? "",
      projectId: projectId ?? null,
    });
    if (!res || typeof res !== "object") return EMPTY_TASK_CAPABILITY_LAUNCH;
    return {
      mcpConfigPath: res.mcpConfigPath ?? null,
      pluginDir: res.pluginDir ?? null,
      taskSettingsPath: res.taskSettingsPath ?? null,
      strictMcp: Boolean(res.strictMcp),
      mounted: Array.isArray(res.mounted) ? res.mounted : [],
      skipped: Array.isArray(res.skipped) ? res.skipped : [],
    };
  } catch {
    return EMPTY_TASK_CAPABILITY_LAUNCH;
  }
}

/** 转成 Tauri `run_task` / `resume_task` 的参数（snake_case 由 Tauri 自动映射）。 */
export function capabilityLaunchInvokeArgs(launch: TaskCapabilityLaunch) {
  return {
    mcpConfigPath: launch.mcpConfigPath ?? null,
    pluginDir: launch.pluginDir ?? null,
    taskSettingsPath: launch.taskSettingsPath ?? null,
    strictMcp: launch.strictMcp,
  };
}

/** 仅在确有挂载能力时返回一句轻提示文案（供新建任务或带新需求的派发恢复 toast 使用）。 */
export function formatMountedCapabilitiesToast(launch: TaskCapabilityLaunch): string | null {
  if (!launch.mounted.length) return null;
  const names = launch.mounted.map((m) => m.name).slice(0, 5).join("、");
  return `本次已按需挂载能力：${names}`;
}
