import type {
  CollabActiveStage,
  CollabPlan,
  CollabReview,
  CollabRunLimits,
  CollabRunRecord,
  Project,
  Task,
} from "../types";

/** 剥离统一入口协同控制标记：`/collab` 前缀与独立 `--workflow` token，绝不让它们进入模型需求文本。 */
export function stripCollabFlags(raw: string): { cleanPrompt: string; hasFlag: boolean } {
  const hasSlash = /^\s*\/collab(?=\s|$)/i.test(raw);
  const hasWorkflow = /(^|\s)--workflow(?=\s|$)/.test(raw);
  let text = raw.replace(/^\s*\/collab(?=\s|$)/i, "");
  text = text.replace(/(^|\s)--workflow(?=\s|$)/g, "$1");
  text = text
    .split("\n")
    .map((line) => line.replace(/[ \t]{2,}/g, " ").trimEnd())
    .join("\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  return { cleanPrompt: text, hasFlag: hasSlash || hasWorkflow };
}

/** 解析文本中 `@项目名` 指定的项目（大小写不敏感全名匹配），找不到返回 null。 */
export function matchProjectMention(text: string, projects: Project[]): Project | null {
  for (const m of text.matchAll(/@([^\s@#]+)/g)) {
    const name = m[1]?.toLowerCase();
    if (!name) continue;
    const hit = projects.find((p) => p.name.toLowerCase() === name);
    if (hit) return hit;
  }
  return null;
}

export function sanitizeRunLimitsJs(input: Partial<CollabRunLimits>): CollabRunLimits {
  const clamp = (v: unknown, min: number, max: number, fallback: number) => {
    const n = typeof v === "number" && Number.isFinite(v) ? v : fallback;
    return Math.min(max, Math.max(min, Math.round(n)));
  };
  return {
    maxSubtasks: clamp(input.maxSubtasks, 1, 4, 4),
    maxFixRounds: clamp(input.maxFixRounds, 0, 50, 10),
    // maxDurationMinutes 仅为兼容旧记录 JSON 保留，默认 0，预算检查不再读取（总时长不限）
    maxDurationMinutes: clamp(input.maxDurationMinutes, 0, 120, 0),
    maxTotalTokens: clamp(input.maxTotalTokens, 200_000, 10_000_000, 1_500_000),
    maxEstimatedCostUsd: clamp(input.maxEstimatedCostUsd, 0.5, 50, 5),
  };
}

export function estimateCostUsd(tokens: number): number {
  return Math.round((tokens / 1_000_000) * 5 * 100) / 100;
}

/** 预算检查（2026-12-26 用户拍板：预算不限，Token/成本/时间都不再触发暂停，自动一直做下去）。 */
export function checkBudgetWindowJs(
  _limits: CollabRunLimits,
  _windowStartedAtMs: number,
  _nowMs: number,
  _usedTotalTokens: number,
): string | null {
  return null;
}

export function extendLimitsForResumeJs(limits: CollabRunLimits): CollabRunLimits {
  return sanitizeRunLimitsJs({
    ...limits,
    maxFixRounds: Math.min(50, Math.max(10, limits.maxFixRounds + 5)),
  });
}

export interface TurnEvalState {
  sawRunning: boolean;
  nonRunningSinceMs: number | null;
}

export interface TurnEvalResult extends TurnEvalState {
  finished: boolean;
  failed: boolean;
  reason?: string;
}

/**
 * 纯函数：评估单个 Executor/Worker 当前轮是否已跑完。
 * - 先观察到 running/pending（或距阶段开始超过 45s 宽限，兼容极快完成轮）后，连续非运行 ≥4s 才判完成；
 * - 刚启动 PTY 时 `run_task` 会先广播一次初始 `idle`，因此未到宽限/未见过 running 绝不误判完成；
 * - failed / 外部取消直接判失败。
 */
export function evaluateExecutorTurn(
  status: string | undefined,
  prev: TurnEvalState,
  stageStartedAt: number,
  nowMs: number,
  opts?: { idleSettleMs?: number; spawnGraceMs?: number },
): TurnEvalResult {
  const idleSettleMs = opts?.idleSettleMs ?? 4_000;
  const spawnGraceMs = opts?.spawnGraceMs ?? 45_000;

  if (status === "running" || status === "pending") {
    return { sawRunning: true, nonRunningSinceMs: null, finished: false, failed: false };
  }
  if (status === "failed") {
    return { sawRunning: prev.sawRunning, nonRunningSinceMs: null, finished: false, failed: true, reason: "执行器任务失败（failed）" };
  }
  if (status === "interrupted") {
    return { sawRunning: prev.sawRunning, nonRunningSinceMs: null, finished: false, failed: true, reason: "执行器进程中断（interrupted）" };
  }
  if (status === "idle" || status === "awaiting_review" || status === "done") {
    const pastGrace = nowMs - stageStartedAt >= spawnGraceMs;
    if (!prev.sawRunning && !pastGrace) {
      return { sawRunning: false, nonRunningSinceMs: null, finished: false, failed: false };
    }
    const since = prev.nonRunningSinceMs ?? nowMs;
    if (nowMs - since >= idleSettleMs) {
      return { sawRunning: prev.sawRunning, nonRunningSinceMs: since, finished: true, failed: false };
    }
    return { sawRunning: prev.sawRunning, nonRunningSinceMs: since, finished: false, failed: false };
  }
  // input_required（权限审批等）：任务还在等用户输入，继续等待不判完成
  return { sawRunning: prev.sawRunning, nonRunningSinceMs: null, finished: false, failed: false };
}

/** Reviewer 有效性硬复核（前端二次核对，与后端 `compute_effective_pass` 一致）。 */
export function computeEffectivePassJs(review: Pick<CollabReview, "verdict" | "findings">): boolean {
  return review.verdict === "pass" && review.findings.every((f) => f.severity === "low");
}

export function buildExecutorPrompt(objective: string, plan: CollabPlan): string {
  const criteria = plan.acceptanceCriteria.map((c, i) => `${i + 1}. ${c}`).join("\n");
  const steps = plan.steps
    .map((s, i) => `${i + 1}. ${s.title}${s.detail ? `：${s.detail}` : ""}${s.filesHint ? `（参考：${s.filesHint}）` : ""}`)
    .join("\n");
  return (
    `请按以下经过 Planner 规划的方案实施并验证。\n\n【原始需求】\n${objective}\n\n【目标】${plan.goal}\n\n` +
    `【实施步骤】\n${steps || "按验收标准直接实现"}\n\n【验收标准】\n${criteria}\n\n` +
    `要求：直接修改代码并运行相关测试验证；改动保留在工作区供独立 Reviewer 审查，**不要执行 git commit 或 git push**；完成后简要列出修改文件与测试命令及结果。`
  );
}

export function buildWorkerPrompt(
  sub: { title: string; prompt: string; filesHint?: string },
  objective: string,
): string {
  return (
    `你是并行 Worker 之一，当前位于独立 git worktree（你的任务工作目录）。\n【总体背景】\n${objective}\n\n` +
    `【分配给你的子任务：${sub.title}】\n${sub.prompt}\n${sub.filesHint ? `参考范围：${sub.filesHint}\n` : ""}\n` +
    `要求：只完成本子任务范围并运行相关验证；可在当前 worktree 分支本地 git commit 以便独立 Reviewer 审查（不要 push、不要合并其他分支）；主工作区合并由系统自动处理，是否提交主分支由用户决定。`
  );
}

export function buildFixPrompt(objective: string, review: CollabReview): string {
  const list = review.findings
    .map((f, i) => `${i + 1}. [${f.severity.toUpperCase()}] ${f.file ? `${f.file} — ` : ""}${f.issue}${f.suggestion ? `（建议：${f.suggestion}）` : ""}`)
    .join("\n");
  return (
    `独立 Reviewer 审查了你上一轮的代码改动，发现以下需要修改的问题（审查结论：${review.summary || review.verdict}）。\n\n` +
    `【原始需求】\n${objective}\n\n【Reviewer findings】\n${list || review.summary}\n\n` +
    `请逐条核实并修复真实存在的问题（若某条误报请在最终说明理由），完成后重新运行相关测试；改动保留在工作区，**不要执行 git commit / git push**。`
  );
}

export function collabStageLabel(run: Pick<CollabRunRecord, "stage" | "fixRoundsCompleted" | "parallelWorkers">): string {
  switch (run.stage) {
    case "planning":
      return "Planner 制定计划中";
    case "executing":
      return run.fixRoundsCompleted > 0
        ? `Executor 第 ${run.fixRoundsCompleted} 轮修复中`
        : run.parallelWorkers
          ? "并行 Worker 执行中"
          : "Executor 执行中";
    case "fixing":
      return "准备下发 Reviewer 修复意见";
    case "reviewing":
      return "Reviewer 独立审查中";
    case "paused_budget":
      return "已暂停（等待你决策）";
    case "done":
      return "协同已完成";
    case "cancelled":
      return "协同已取消";
    case "failed":
      return "协同失败";
    default:
      return run.stage;
  }
}

export function isCollabActiveStage(stage: string): stage is CollabActiveStage {
  return stage === "planning" || stage === "executing" || stage === "fixing" || stage === "reviewing";
}

export function isUserManualPause(reason: string | null | undefined): boolean {
  return (reason ?? "").includes("用户手动暂停");
}

/** 子 Agent 进入 input_required（提问/确认菜单）后先给 60 秒缓冲（防抖动/远程秒回），持续未处理才升级找人。 */
export const INPUT_REQUIRED_GRACE_MS = 60_000;

/** 「子 Agent 在等提问」暂停的内部原因（不含「需要确认：」前缀，由 pauseForHumanConfirm 统一加前缀）。 */
export function buildQuestionWaitReason(names: readonly string[]): string {
  const list = names.filter(Boolean).map((n) => n.slice(0, 16)).join("、") || "子 Agent";
  return `子 Agent 在等你回答提问（${list}）：点上方带「待输入」的芯片去窗口回答它的提问，你答完后协同会自动接着跑，不需要点任何继续按钮。`;
}

export type CollabSessionControlIntent = "pause" | "finish_now" | "request_cancel" | "confirm_cancel";

/**
 * 纯函数：识别「直接在协同总入口里用说话操控整个协同」的明确短指令（全句锚定，绝不误吞「把视频那块先停停」这种单任务纠偏）。
 * 返回 null 表示普通对话，走原总控意图裁决流程。
 */
export function parseCollabSessionControlIntent(text: string): CollabSessionControlIntent | null {
  const s = (text ?? "").trim();
  if (!s || s.length > 30) return null;
  if (/^(?:确认取消|确认取消协同|确定取消|确定取消协同)[。!！\s]*$/.test(s)) return "confirm_cancel";
  if (/^(?:取消协同|取消这次协同|取消本次协同|取消整个协同|终止协同|终止这次协同|终止整个协同)[。!！\s]*$/.test(s)) {
    return "request_cancel";
  }
  if (/^(?:结束编排|结束协同|结束本次协同|结束这次协同|就到这里结束|到这里结束|到这里收尾|现在收尾吧|保留现场结束编排)[。!！\s]*$/.test(s)) {
    return "finish_now";
  }
  if (/^(?:暂停协同|暂停自动编排|暂停编排|暂停编排接管|暂停一下编排|暂停一下协同|暂停|暂停吧)[。!！\s]*$/.test(s)) {
    return "pause";
  }
  return null;
}

/** 判断一条 paused_budget 的 budgetPauseReason 是否属于「回答完提问即可自动继续」的类型。 */
export function isQuestionWaitPauseReason(reason: string | null | undefined): boolean {
  return (reason ?? "").startsWith("需要确认：子 Agent 在等你回答提问");
}

const SHORT_TITLE_FILLER_PREFIXES = [
  "之前应该是做了",
  "之前应该是",
  "请帮我",
  "帮我",
  "请你",
  "我想要",
  "我想让",
  "我想",
  "我要",
  "就是",
  "你看一下",
  "你看下",
  "麻烦你",
  "我有个需求",
  "我的需求是",
  "我的需求",
  "我有一个",
  "我有个",
];

/**
 * 协同需求的简短可区分标题：剥掉「我有个需求/就是/帮我/之前应该是做了」等口语前缀，取首个分句（过长按 maxLen 截断）。
 * 用于左侧协同主项、分组头、切换下拉与统一会话协同记录标题，避免两条需求长开头相似或口语前缀占满前 20 字看不出差别。
 */
export function collabShortTitle(objective: string, maxLen = 18): string {
  let s = (objective ?? "").replace(/\s+/g, " ").trim();
  for (let pass = 0; pass < 8; pass++) {
    const hit = SHORT_TITLE_FILLER_PREFIXES.find((p) => s.startsWith(p));
    if (!hit) break;
    s = s.slice(hit.length).replace(/^[，,：:、\s]+/, "");
  }
  s = s.replace(/[，,。；;\s]+$/, "");
  if (!s) return "协同任务";
  const segment = s.split(/[\s，,。；;：:]/).filter(Boolean)[0] ?? "";
  if (segment.length >= 4 && segment.length <= maxLen) return segment;
  if (segment.length > maxLen) return `${segment.slice(0, maxLen)}…`;
  return s.length > maxLen ? `${s.slice(0, maxLen)}…` : s;
}

/**
 * 把统一会话里的协同记录绑定回具体的 CollabRunRecord：
 * 优先显式 collabRunId；历史 auto_collab 记录没存 runId/taskId，按同项目 startedAt 与记录 createdAt 最近匹配（60s 内，
 * 实测两条历史记录只差 11ms / 12ms，而不同协同相差数小时，绝不会串到另一条协同）。
 */
export function matchCollabRunForUnifiedRecord(
  rec: { status: string; projectId?: string | null; createdAt: number; collabRunId?: string | null },
  runs: readonly CollabRunRecord[],
): CollabRunRecord | null {
  if (rec.collabRunId) {
    const hit = runs.find((r) => r.runId === rec.collabRunId);
    if (hit) return hit;
  }
  if (rec.status !== "collab") return null;
  const pool = runs.filter((r) => !rec.projectId || r.projectId === rec.projectId);
  if (pool.length === 0) return null;
  let best: CollabRunRecord | null = null;
  let bestDelta = Number.POSITIVE_INFINITY;
  for (const r of pool) {
    const d = Math.abs((r.startedAt || 0) - rec.createdAt);
    if (d < bestDelta) {
      bestDelta = d;
      best = r;
    }
  }
  return bestDelta <= 60_000 ? best : null;
}

/** 区分「真预算耗尽暂停」与「Planner/Reviewer 超时、手动暂停、无进展保护等非预算暂停」（共用 paused_budget stage）。 */
export function isBudgetPauseReason(reason: string | null | undefined): boolean {
  const r = (reason ?? "").trim();
  if (!r) return false;
  return r.includes("Token 预算已耗尽") || r.includes("估算成本预算已达上限") || r.includes("时间预算已耗尽"); // 末项仅兼容旧历史文案
}

/** 用户在暂停/完成后追加的要求：包装为发给执行器的新一轮 prompt（不改原始 objective、不污染历史需求）。 */
export function buildUserFollowUpPrompt(objective: string, instruction: string): string {
  const ins = instruction.trim();
  return (
    `【用户追加要求（请优先响应本次新指示）】\n${ins}\n\n` +
    `（背景：这是协同目标「${objective.trim().slice(0, 300)}」的后续调整。请在当前已有工作区与已完成成果基础上继续修改，保留无冲突部分；` +
    `完成后运行相关测试/自测验证，改动保留在工作区供查看，**不要执行 git commit 或 git push**，最后用简洁中文说明本次改了什么与验证结果。）`
  );
}

/** 重启/中断自动恢复时的幂等续跑指令：做完了就汇报结果，没做完接着干，不重复做功。 */
export function buildAutoContinuePrompt(objective: string): string {
  return (
    `【协同自动续跑 · 无需等待确认】\n` +
    `此前自动编排因应用重启或连接中断暂停，现已自动恢复你的执行角色。请检查当前工作区进度：\n` +
    `- 如果当前阶段分配给你的工作已经完成，请直接运行必要的验证/测试并简要汇报结果与产物位置；\n` +
    `- 如果还没有完成，请接着未完成的进度继续实现并完成自测验证（背景目标：${objective.trim().slice(0, 200)}）。\n` +
    `所有改动保留在工作区，不要执行 git commit 或 git push。`
  );
}

/** 协同总控下发的单条干预指令包装：明确这是总入口用户的新要求，保留原有隔离/不 commit 约束。 */
export function buildSteerPromptForWorker(objective: string, instruction: string): string {
  const ins = instruction.trim();
  return (
    `【协同总入口 · 用户调整指令（请优先响应）】\n${ins}\n\n` +
    `（背景：你正在参与协同目标「${objective.trim().slice(0, 260)}」。以上是用户在协同总入口给你的最新要求，请在当前工作区已有进展基础上按此调整：` +
    `若要求你暂停/待命某个方向，请只做最小必要收尾后停下等待后续通知，不要自行扩大范围；若要求继续或修改实现，完成后运行相关自测/测试验证。` +
    `所有改动保留在当前工作区，不要执行 git commit 或 git push；最后用简洁中文说明你做了什么、当前状态如何。）`
  );
}

/** 纯函数：前端侧二次净化总控返回的动作（与后端白名单规则一致，防御模型幻觉 id 或跨 run 串台）。 */
export function sanitizeSteerActionsJs(
  actions: ReadonlyArray<{ targetTaskId: string; instruction: string; urgency: string }> | undefined,
  allowedTaskIds: readonly string[],
): Array<{ targetTaskId: string; instruction: string; urgency: "checkpoint" | "now" }> {
  const allowed = allowedTaskIds.filter((s) => typeof s === "string" && s.trim().length > 0);
  const out: Array<{ targetTaskId: string; instruction: string; urgency: "checkpoint" | "now" }> = [];
  for (const a of actions ?? []) {
    if (!a) continue;
    const rawId = String(a.targetTaskId ?? "").trim();
    const ins = String(a.instruction ?? "").trim();
    if (!rawId || !ins) continue;
    const urg: "checkpoint" | "now" = String(a.urgency).trim().toLowerCase() === "now" ? "now" : "checkpoint";
    const targets = rawId === "all" || rawId === "*" ? allowed : allowed.includes(rawId) ? [rawId] : [];
    for (const tid of targets) {
      const found = out.find((x) => x.targetTaskId === tid);
      if (found) {
        if (!found.instruction.includes(ins)) found.instruction = `${found.instruction}\n${ins}`.slice(0, 4000);
        if (urg === "now") found.urgency = "now";
      } else {
        out.push({ targetTaskId: tid, instruction: ins.slice(0, 4000), urgency: urg });
      }
    }
  }
  return out.slice(0, 8);
}

/**
 * 幂等迁移已有协同子任务归属（2026-12-26 用户拍板迁移已有协同会话）：
 * 按 `runs` 中 `executorTaskId`/`workerTaskIds` 权威清单，为非 cancelled run 的成员任务补齐 `collabRunId`/`collabRole`。
 * - 不碰 `deleted === true` 的软删除任务；普通非协同任务原引用保留；已是最新值的任务不新建对象（引用不变便于 React memo）；
 * - `collabRole` 与协同卡芯片口径一致：等于 `executorTaskId` 标 `"executor"`，其余并行成员标 `"worker"`。
 */
export function migrateCollabTaskOwnership(
  tasks: readonly Task[],
  runs: readonly CollabRunRecord[],
): { nextTasks: Task[]; changedIds: string[] } {
  const byTask = new Map<string, { runId: string; role: "executor" | "worker" }>();
  for (const r of runs) {
    if (r.stage === "cancelled") continue;
    const workerIds = (r.workerTaskIds ?? []).filter(Boolean);
    const execId = r.executorTaskId;
    const allIds = Array.from(new Set([...(execId ? [execId] : []), ...workerIds]));
    for (const id of allIds) {
      byTask.set(id, { runId: r.runId, role: id === execId ? "executor" : "worker" });
    }
  }
  if (byTask.size === 0) return { nextTasks: [...tasks], changedIds: [] };
  const changedIds: string[] = [];
  const nextTasks = tasks.map((t) => {
    if (t.deleted) return t;
    const target = byTask.get(t.id);
    if (!target) return t;
    if (t.collabRunId === target.runId && t.collabRole === target.role) return t;
    changedIds.push(t.id);
    return { ...t, collabRunId: target.runId, collabRole: target.role };
  });
  return { nextTasks, changedIds };
}

/** 右侧统一会话输入框里的显式协同前缀：「给协同说…」「对协同说…」「给总控说…」（注意不抢 `/collab`，桌面 `/collab` 保留给「新建协同」）。 */
export function parseUnifiedCollabExplicitPrefix(text: string): string | null {
  const raw = text ?? "";
  // 不带「说」字时必须紧跟冒号，避免误吞「给协同项目加一个按钮」这类正常需求
  const m = raw.match(/^\s*(?:给协同说|对协同说|给总控说)\s*[:：]?\s*([\s\S]+)$/) ?? raw.match(/^\s*(?:给协同|给总控)\s*[:：]\s*([\s\S]+)$/);
  if (!m) return null;
  const ins = m[1].trim();
  return ins || null;
}

/** 显式「给协同说」未点名具体哪条协同时的目标 run：当前展开的协同卡优先，其次最近活跃未取消的协同。 */
export function pickCollabTargetForExplicitSteer(
  runsForProject: readonly CollabRunRecord[],
  expandedRunId?: string | null,
): CollabRunRecord | null {
  if (expandedRunId) {
    const hit = runsForProject.find((r) => r.runId === expandedRunId && r.stage !== "cancelled");
    if (hit) return hit;
  }
  return pickCollabRunForRemoteSteer(runsForProject);
}

/** 远程（微信/飞书）「给协同说…」要对话的协同 run：优先最近活跃的（活跃/暂停/失败），没有活跃则取最近一条未取消记录（done 也可继续指挥）。 */
export function pickCollabRunForRemoteSteer(runs: readonly CollabRunRecord[]): CollabRunRecord | null {
  const candidates = runs.filter((r) => r.stage !== "cancelled");
  if (candidates.length === 0) return null;
  const activeLike = candidates.filter((r) => isCollabActiveStage(r.stage) || r.stage === "paused_budget" || r.stage === "failed");
  const pool = activeLike.length > 0 ? activeLike : candidates;
  return [...pool].sort((a, b) => b.updatedAt - a.updatedAt)[0];
}

/** 某项目内嵌进度区默认展示的协同 run：本项目未取消的 run 中优先挑活跃推进/暂停/失败最新一条，其次最新一条。 */
export function pickCollabRunForProject(runs: readonly CollabRunRecord[], projectId: string): CollabRunRecord | null {
  const own = runs
    .filter((r) => r.projectId === projectId && r.stage !== "cancelled")
    .sort((a, b) => b.updatedAt - a.updatedAt);
  if (own.length === 0) return null;
  const activeLike = own.find((r) => isCollabActiveStage(r.stage) || r.stage === "paused_budget" || r.stage === "failed");
  return activeLike ?? own[0] ?? null;
}

/** 某项目可切换的全部未取消协同 run（按最近更新倒序，供总入口卡片下拉切换）。 */
export function listCollabRunsForProject(runs: readonly CollabRunRecord[], projectId: string): CollabRunRecord[] {
  return runs.filter((r) => r.projectId === projectId && r.stage !== "cancelled").sort((a, b) => b.updatedAt - a.updatedAt);
}

/**
 * 实际展示给用户的协同 run：用户显式点选/下拉切到的 run 优先（绝不因有另一条 active/paused run 而忽略用户点击），
 * 未显式选择或该 run 已取消/删除时回退 pickCollabRunForProject。
 */
export function resolveCollabRunForProject(
  runs: readonly CollabRunRecord[],
  projectId: string,
  preferredRunId?: string | null,
): CollabRunRecord | null {
  if (preferredRunId) {
    const hit = runs.find((r) => r.runId === preferredRunId && r.projectId === projectId && r.stage !== "cancelled");
    if (hit) return hit;
  }
  return pickCollabRunForProject(runs, projectId);
}

/** 防卡死看门狗阈值：连续 15 分钟无「会话 JSONL 字节/mtime、token、任务状态/updatedAt」任一实质变化才暂停（总时长不限）。 */
export const STALL_NO_PROGRESS_MS = 15 * 60 * 1000;

export interface ProgressSnapshot {
  bytesSum: number;
  mtimeSum: number;
  totalTokens: number;
  stateKey: string;
}

/** 纯函数：判断本轮实质进展快照是否发生变化（首次快照也视为一次基线变化）。不用 PTY spinner 字节，防 API 挂死假活跃。 */
export function isProgressChanged(prev: ProgressSnapshot | null, next: ProgressSnapshot): boolean {
  if (!prev) return true;
  return (
    prev.bytesSum !== next.bytesSum ||
    prev.mtimeSum !== next.mtimeSum ||
    prev.totalTokens !== next.totalTokens ||
    prev.stateKey !== next.stateKey
  );
}

/** 纯函数：执行中实时可见心跳文案（让用户看到本轮已跑多久、距上次实质变化多久，证明界面与模型都在推进）。 */
export function formatLiveTurnStatusNote(turnElapsedMs: number, sinceProgressMs: number): string {
  const fmt = (ms: number) => {
    const totalS = Math.max(0, Math.floor(ms / 1000));
    const m = Math.floor(totalS / 60);
    const s = totalS % 60;
    return m > 0 ? `${m} 分 ${s} 秒` : `${s} 秒`;
  };
  return `执行中（总时长不限）· 本轮已运行 ${fmt(turnElapsedMs)} · 最近实质变化于 ${fmt(sinceProgressMs)}前`;
}

/** 页面重载/应用重启恢复时：把处于自动编排阶段的记录转为暂停待确认，绝不盲目重复拉起 PTY。 */
export function recoverInterruptedRun(run: CollabRunRecord, nowMs: number): CollabRunRecord {
  if (!isCollabActiveStage(run.stage)) return run;
  return {
    ...run,
    stage: "paused_budget",
    pausedFromStage: run.stage,
    budgetPauseReason: "自动断点恢复中（无需确认）",
    statusNote: "正在自动从断点恢复协同（不需要手动点「继续」）",
    updatedAt: nowMs,
  };
}

/** 给定断点 stage 与当前 run 上下文，计算恢复后下一步进入的合法阶段。 */
export function resolveResumeStage(run: CollabRunRecord): CollabActiveStage {
  const ps = run.pausedFromStage;
  if (ps === "planning" && !run.plan) return "planning";
  if (ps === "fixing") {
    return run.reviews.length > 0 ? "fixing" : "reviewing";
  }
  if (ps === "reviewing") {
    return run.executorTaskId || run.workerTaskIds.length > 0 ? "reviewing" : run.plan ? "executing" : "planning";
  }
  // executing 或无断点：已有执行器任务则回到 executing 继续观察，否则从头规划/执行
  if (run.executorTaskId || run.workerTaskIds.length > 0) return "executing";
  return run.plan ? "executing" : "planning";
}

export function resolveParallelAllowedJs(difficulty: number | null | undefined, requested: boolean): boolean {
  return requested && (difficulty == null || difficulty >= 3);
}

export function makeInitialRunRecord(
  input: {
    runId: string;
    projectId: string;
    objective: string;
    originalPrompt: string;
    difficulty?: number | null;
    limits: CollabRunLimits;
    parallelWorkers: boolean;
    verifyCommand?: string | null;
    allowVerify: boolean;
    modelId?: string | null;
    permissionMode: string;
  },
  nowMs: number,
): CollabRunRecord {
  const limits = sanitizeRunLimitsJs(input.limits);
  return {
    runId: input.runId,
    projectId: input.projectId,
    objective: input.objective,
    originalPrompt: input.originalPrompt,
    difficulty: input.difficulty ?? null,
    stage: "planning",
    statusNote: "Planner 准备中",
    limits,
    parallelWorkers: resolveParallelAllowedJs(input.difficulty, input.parallelWorkers),
    verifyCommand: input.verifyCommand ?? null,
    allowVerify: Boolean(input.allowVerify && input.verifyCommand && input.verifyCommand.trim().length > 0),
    permissionMode: input.permissionMode || "full_access",
    modelId: input.modelId ?? null,
    plan: null,
    executorTaskId: null,
    workerTaskIds: [],
    fixRoundsCompleted: 0,
    reviews: [],
    startedAt: nowMs,
    updatedAt: nowMs,
    stageStartedAt: nowMs,
    executorStartedAt: nowMs,
    budgetWindowStartedAt: nowMs,
    budgetPauseReason: null,
    pausedFromStage: null,
    error: null,
    usedTotalTokens: 0,
    steerEpoch: 0,
    steerMessages: [],
    pendingSteers: [],
  };
}

/** 纯函数：构造后端 `collab_run_reviewer` 所需的 camelCase input 载荷（严格五要素边界）。 */
export function buildReviewerInvokeInput(
  run: CollabRunRecord,
  project: Project,
  primaryTask: Task | undefined,
  workerTasks: Task[],
): Record<string, unknown> {
  const plan = run.plan ?? null;
  const isParallel = run.parallelWorkers && workerTasks.length > 0;
  const worktreeRoots: string[] = [];
  const pushWt = (w?: string | null) => {
    if (w && !worktreeRoots.includes(w)) worktreeRoots.push(w);
  };
  if (isParallel) {
    workerTasks.forEach((t) => pushWt(t.worktreePath));
  } else if (primaryTask) {
    pushWt(primaryTask.worktreePath);
  }

  const sessionCwd = primaryTask ? primaryTask.worktreePath ?? project.path : project.path;
  const projectRoot = isParallel ? project.path : primaryTask?.worktreePath ?? project.path;
  const verifyCwd = isParallel ? project.path : primaryTask?.worktreePath ?? project.path;

  return {
    objective: run.objective,
    acceptanceCriteria: plan?.acceptanceCriteria ?? [],
    planTitles: plan ? plan.steps.map((s) => s.title) : [],
    projectRoot,
    worktreeRoots,
    sessionPath: primaryTask?.claudeSessionPath ?? null,
    sessionCwd,
    verifyCommand: run.allowVerify ? run.verifyCommand ?? null : null,
    allowVerify: Boolean(run.allowVerify && run.verifyCommand),
    verifyCwd,
    baseRef: primaryTask?.baseBranch ?? null,
    round: run.reviews.length + 1,
  };
}

/** 纯函数：Reviewer 完成后的阶段去向——预算与修复轮次均不设停机上限，未通过一律继续自动迭代修复直到 effectivePass（原地打转由 Runner 防卡壳检测升级给人）。 */
export function decideAfterReview(
  run: Pick<CollabRunRecord, "reviews" | "fixRoundsCompleted"> & { limits: CollabRunLimits },
  review: CollabReview,
): { stage: "done" | "fixing"; note: string } {
  const effectivePass = computeEffectivePassJs(review);
  if (effectivePass) {
    const crossNote =
      review.crossModelApplied === false
        ? "（提示：Reviewer 与 Executor 当前使用了同一模型）"
        : review.crossModelApplied === true
          ? "（交叉模型独立审查）"
          : "";
    return { stage: "done", note: `Reviewer 审查通过${crossNote}（第 ${run.reviews.length} 次审查）` };
  }
  const mediumHigh = review.findings.filter((f) => f.severity === "high" || f.severity === "medium").length;
  return {
    stage: "fixing",
    note: `Reviewer 提出 ${mediumHigh} 条需处理意见（共 ${review.findings.length} 条 findings），自动继续第 ${run.fixRoundsCompleted + 1} 轮迭代修复（验收通过前不停止）`,
  };
}

/** 纯函数：findings 稳定指纹（用于检测连续多轮自动修复后问题完全原地未变的「卡壳打转」情况）。 */
export function reviewFindingsFingerprint(review: Pick<CollabReview, "findings">): string {
  return review.findings
    .map((f) => `${f.severity}|${f.file ?? ""}|${(f.issue ?? "").replace(/\s+/g, "").slice(0, 60)}`)
    .sort()
    .join(";");
}
