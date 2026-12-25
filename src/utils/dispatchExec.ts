import type {
  ModelPolicy,
  ModelTier,
  Task,
} from "../types";

/** bracketed paste 提交回车延时（ms）。S0 G0.9 实测延时后单独 `\r` 能作为单条消息完整提交。 */
export const PASTE_ENTER_DELAY_MS = 200;
/** FIFO 队列项最长等待时间（10 分钟），超时转失败提示，不无限积压。 */
export const QUEUE_MAX_AGE_MS = 10 * 60 * 1000;
/** 排空后的状态翻转闩锁：直到观察到 running/pending/input_required 或超时（5s）才允许排下一条。 */
export const DRAIN_LATCH_TIMEOUT_MS = 5000;

export const PASTE_START = "\x1b[200~";
export const PASTE_END = "\x1b[201~";

/**
 * 把要发给交互式 Claude TUI 的文本包成 bracketed paste。
 * 安全细节：剥掉内嵌 ESC 字符防用户文本伪造 `\x1b[201~` 提前结束粘贴模式；
 * `\r`/`\r\n` 归一为 `\n`，去掉首尾空白，保证真正的提交回车只有末尾那一次。
 */
export function buildBracketedPaste(text: string): string {
  const normalized = Array.from(
    text.replace(/\r\n/g, "\n").replace(/\r/g, "\n").trim(),
  )
    .filter((ch) => ch !== "\x1b" && ch !== "\u0000")
    .join("");
  return `${PASTE_START}${normalized}${PASTE_END}`;
}

export type ImmediateTargetKind =
  | "send"
  | "queue"
  | "input_required"
  | "need_reconnect"
  | "resume"
  | "unavailable";

/** 执行瞬间按真实 status + processAlive 分类（A2 状态映射 + FR-15b CAS 复核）。 */
export function classifyTargetForContinue(
  task: Pick<Task, "status" | "deleted" | "processAlive"> | undefined | null,
): ImmediateTargetKind {
  if (!task || task.deleted || task.status === "cancelled") return "unavailable";
  switch (task.status) {
    case "idle":
    case "awaiting_review":
      // 进程已退出（如空闲自动 /exit 休眠）时走 resume_task 唤醒，绝不往死 PTY 贴文本
      return task.processAlive === false ? "resume" : "send";
    case "running":
    case "pending":
      return "queue";
    case "input_required":
      return "input_required";
    case "interrupted":
      return task.processAlive ? "need_reconnect" : "resume";
    case "done":
    case "failed":
      return "resume";
    default:
      return "unavailable";
  }
}

/** `modelId` 优先；只有显式档位（如 `/deep`）时从 `ModelPolicy.tiers` 解析具体基础模型 id。 */
export function resolveModelIdForDispatch(
  model: { modelId?: string | null; modelTier?: string | null },
  policy: ModelPolicy | null | undefined,
): string | undefined {
  const direct = model.modelId?.trim();
  if (direct) return direct;
  const tier = model.modelTier?.trim();
  if (policy && (tier === "fast" || tier === "standard" || tier === "deep")) {
    const hit = policy.tiers[tier]?.trim();
    if (hit) return hit;
    if (tier === "standard") {
      const fast = policy.tiers.fast?.trim();
      if (fast) return fast;
    }
  }
  return undefined;
}

export type AutoJumpBlockedReason = "user_navigated" | "window_hidden" | "auto_jump_disabled";

/** 自动跳转守卫：远程入口（feishu）/开关关闭/用户手动切走过/窗口不可见 → 不抢屏幕。 */
export function evaluateAutoJump(opts: {
  enabled: boolean;
  startUserEpoch: number;
  currentUserEpoch: number;
  windowVisible: boolean;
  channel?: string;
}): { jump: boolean; blockedReason?: AutoJumpBlockedReason } {
  if (opts.channel && opts.channel !== "desktop") {
    return { jump: false, blockedReason: "auto_jump_disabled" };
  }
  if (!opts.enabled) return { jump: false, blockedReason: "auto_jump_disabled" };
  if (opts.currentUserEpoch !== opts.startUserEpoch) {
    return { jump: false, blockedReason: "user_navigated" };
  }
  if (!opts.windowVisible) {
    return { jump: false, blockedReason: "window_hidden" };
  }
  return { jump: true };
}

export function actionLabelZh(action: string): string {
  switch (action) {
    case "continue_active":
      return "转入会话";
    case "resume_inactive":
      return "唤醒会话";
    case "create_new":
      return "新建会话";
    case "fork":
      return "分叉会话";
    case "clarify":
      return "待确认";
    default:
      return action || "未知动作";
  }
}

/** 后端 `blockReason` → 人话解释（总台确认卡展示）。 */
export function describeBlockReason(reason: string | undefined): string {
  switch (reason) {
    case "target_input_required":
      return "目标会话正在等你确认权限或回答问题，不会代发消息。你可以先跳转过去处理。";
    case "untrusted_dir":
      return "目标目录尚未通过 Claude Code 信任确认，不会自动发送。请先在界面里确认该目录信任。";
    case "low_confidence":
      return "把握不够高，为避免发错会话，请确认下面的候选目标。";
    case "target_missing":
      return "没有找到对应的目标会话，请另选一个会话或新建。";
    case "target_cancelled":
      return "目标会话已被取消，请另选一个会话或新建。";
    case "process_alive":
      return "目标进程还在运行但连接已断开，请先在会话界面点「重连」，不会重复拉起新进程。";
    case "project_unresolved":
      return "还没确定要在哪个项目新建，请选择一个项目。";
    case "casual_greeting":
      return "你好！直接说要做什么就行，寒暄不会新建任务。";
    case "fork_confirm":
      return "将从所选会话分叉出一个新会话（不影响原会话），请确认。";
    case "router_error":
      return "路由判断暂时不可用或超时，你可以手动选目标会话或选择新建，不会盲目乱发。";
    case "empty_prompt":
      return "请先输入你的需求。";
    default:
      return reason ? `未自动执行（${reason}），请确认目标后继续。` : "请确认路由目标后继续。";
  }
}

export type RecentTone = "ok" | "warn" | "fail" | "muted";

export function describeRecentStatus(status: string, autoExecute?: boolean): { label: string; tone: RecentTone } {
  switch (status) {
    case "executed_ok":
      return { label: "已送达", tone: "ok" };
    case "queued":
      return { label: "排队中", tone: "warn" };
    case "needs_attention":
      return { label: "需处理", tone: "warn" };
    case "executed_failed":
      return { label: "失败", tone: "fail" };
    case "rejected":
      return { label: "已否决", tone: "muted" };
    case "superseded":
      return { label: "已被新消息取代", tone: "muted" };
    case "expired":
      return { label: "已过期未执行", tone: "muted" };
    case "decided":
      // auto_execute=false 的 confirm/clarify 项停在该状态是「还在等用户确认」，用 warn 与真已送达区分开
      return autoExecute === false
        ? { label: "待确认", tone: "warn" }
        : { label: "已决策", tone: "muted" };
    default:
      return { label: "已决策", tone: "muted" };
  }
}

export function isValidModelTier(v: string | undefined): v is ModelTier {
  return v === "fast" || v === "standard" || v === "deep";
}
