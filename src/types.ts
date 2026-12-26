export interface Project {
  id: string;
  name: string;
  path: string;
  branch?: string;
  lastOpenedAt: number;
  /** 为 true 时不在左侧常驻竖条显示，仅可从首页或「展开全部」抽屉访问。缺省=常驻。 */
  hiddenFromRail?: boolean;
  /** 用户自定义的头像外观；缺省 / 各字段缺省时走自动缩写 + 自动配色。
   * 与 storage.rs 的 ProjectAvatar 同步，新增字段两边都要改。 */
  avatar?: ProjectAvatarStyle;
}

/** 项目头像的自定义项，三项全部可选、可组合。 */
export interface ProjectAvatarStyle {
  /** 自定义图片（data URL）。存 data URL 而不是路径：用户把原图挪走/删掉，
   *  头像不会变成破图；代价是 projects.json 里会多几百 KB。 */
  image?: string;
  /** 预设色板 key；缺省自动分配 */
  color?: ProjectAvatarColor;
  /** 单个 emoji / 符号（一个 grapheme），有则替代缩写显示 */
  emoji?: string;
  /** 1–3 个字符的自定义缩写；缺省自动生成 */
  label?: string;
}

/** 项目头像预设色板 key。颜色值定义在 styles/project-rail.css（--avatar-<key>-from/to），
 * 顺序 / 自动分配逻辑在 projectAvatar.ts；存 key 而不存 hex，便于按主题微调。 */
export type ProjectAvatarColor =
  | "red"
  | "orange"
  | "amber"
  | "lime"
  | "green"
  | "teal"
  | "cyan"
  | "sky"
  | "blue"
  | "violet"
  | "purple"
  | "fuchsia"
  | "pink"
  | "wine"
  | "brown"
  | "slate";

/** 单个 git 工作目录。
 * - 单仓库项目：根目录自身即 git，roots = [{ path: project.path, name: ".", isRoot: true }]
 * - 多仓库工作区（如根目录非 git，但下面有多个子 git 目录）：roots = 每个子目录一项
 * - 完全不是 git：roots = []
 */
export interface GitRoot {
  path: string;
  name: string;
  isRoot: boolean;
}

/** "shell" = 纯终端会话（不起 agent，直接开登录 shell）。 */
export type AgentType = "claude" | "shell";
export type ThemeMode = "system" | "dark" | "light" | "eyecare" | "midnight";
export type ThemeVariant = "dark" | "light" | "eyecare" | "midnight";
export type PermissionMode = "ask" | "auto_edit" | "full_access";
export type TaskDisplayWindow = 3 | 7 | 15 | 30 | "all";

export const TASK_DISPLAY_WINDOW_VALUES = [3, 7, 15, 30, "all"] as const;
export const DEFAULT_TASK_DISPLAY_WINDOW: TaskDisplayWindow = 3;

export function normalizeTaskDisplayWindow(value: unknown): TaskDisplayWindow {
  if (value === "all") return "all";
  const parsed = typeof value === "number" ? value : Number(value);
  return TASK_DISPLAY_WINDOW_VALUES.includes(parsed as TaskDisplayWindow)
    ? (parsed as TaskDisplayWindow)
    : DEFAULT_TASK_DISPLAY_WINDOW;
}

export type TerminalFontSize = number;

export const TERMINAL_FONT_SIZE_MIN = 10;
export const TERMINAL_FONT_SIZE_MAX = 20;
export const TERMINAL_FONT_SIZE_STEP = 1;
export const DEFAULT_TERMINAL_FONT_SIZE: TerminalFontSize = 12;

export function clampTerminalFontSize(value: number): TerminalFontSize {
  if (!Number.isFinite(value)) return DEFAULT_TERMINAL_FONT_SIZE;
  const snapped = Math.round(value / TERMINAL_FONT_SIZE_STEP) * TERMINAL_FONT_SIZE_STEP;
  return Math.min(TERMINAL_FONT_SIZE_MAX, Math.max(TERMINAL_FONT_SIZE_MIN, snapped));
}

export type TerminalScrollback = number;

export const TERMINAL_SCROLLBACK_MIN = 500;
export const TERMINAL_SCROLLBACK_MAX = 5000;
export const TERMINAL_SCROLLBACK_STEP = 500;
export const DEFAULT_TERMINAL_SCROLLBACK: TerminalScrollback = 1000;

/**
 * agent 终端的回滚下限。
 *
 * 用户的设置上限只有 5000，而一段长会话的终端输出动辄上万行 —— 往上滚只能看到最后
 * 一小截（用户原话：「拉到最顶部只有一部分」）。xterm **只能往后追加、不能往前插**，
 * 所以「滑到顶部再补一段」做不到；唯一能保证的是**别丢**。
 *
 * 为什么不是把设置上限调大：那个设置对纯终端（shell）任务也生效，而长驻 shell 的
 * 回滚大没有收益（见 i18n 里 3000 行以上的告警）。代价又是按**实际内容**付的 ——
 * 短会话的终端一个字节都不多占，所以给 agent 任务一条下限是安全的一侧。
 * 真把 2 万行填满的终端 ≈ 几十 MB，属于可接受（同任务的应用层缓冲本来就允许 10MB）。
 */
// 2026-10-13 的 A/B 已经排除了这个下限：关成 1000 后「同一段显示多遍」照样复现
// （见 3ec6b04 与 FORK.md 第 30 条），所以恢复成 20000。
export const AGENT_TERMINAL_SCROLLBACK_FLOOR = 20_000;

/** 某个 agent 的终端该用多大的回滚：agent 任务有下限，纯终端听用户的。 */
export function effectiveTerminalScrollback(
  agent: AgentType,
  userValue: TerminalScrollback,
): number {
  return agent === "shell" ? userValue : Math.max(userValue, AGENT_TERMINAL_SCROLLBACK_FLOOR);
}

export function clampTerminalScrollback(value: unknown): TerminalScrollback {
  const num = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(num)) return DEFAULT_TERMINAL_SCROLLBACK;
  const snapped = Math.round(num / TERMINAL_SCROLLBACK_STEP) * TERMINAL_SCROLLBACK_STEP;
  return Math.min(TERMINAL_SCROLLBACK_MAX, Math.max(TERMINAL_SCROLLBACK_MIN, snapped));
}

export type FontFamily = string;
export const DEFAULT_UI_FONT: FontFamily =
  '"SF Pro Display", "IBM Plex Sans", "PingFang SC", "Noto Sans SC", sans-serif';

const MONO_FONT_WINDOWS: FontFamily = "Consolas";
const MONO_FONT_WINDOWS_STACK: FontFamily =
  'Consolas, "Cascadia Mono", "JetBrains Mono", "Fira Code", monospace';
const MONO_FONT_MAC: FontFamily =
  '"JetBrains Mono", "Fira Code", "SF Mono", Menlo, ui-monospace, monospace';
const MONO_FONT_LINUX: FontFamily =
  '"JetBrains Mono", "Fira Code", "DejaVu Sans Mono", "Liberation Mono", ui-monospace, monospace';
const MONO_FONT_FALLBACK: FontFamily = '"JetBrains Mono", "Fira Code", ui-monospace, monospace';
const MONO_FONT_PR326_INITIAL_FALLBACK: FontFamily =
  '"JetBrains Mono", "Fira Code", "Cascadia Mono", Consolas, "SF Mono", Menlo, ui-monospace, monospace';

export function getDefaultMonoFont(): FontFamily {
  return MONO_FONT_MAC;
}

// 老版本 App.tsx 的 useEffect 无差别把当时的默认 mono 字体也写进 localStorage,
// 导致后续改默认对老用户失效。所有"曾经作为自动默认值出现过"的字符串都视为
// "用户未自定义",在 getInitialFontFamily 里清掉后回退到当前平台默认。
const LEGACY_AUTO_MONO_FONTS: ReadonlySet<string> = new Set([
  MONO_FONT_FALLBACK,
  MONO_FONT_WINDOWS,
  MONO_FONT_WINDOWS_STACK,
  MONO_FONT_MAC,
  MONO_FONT_LINUX,
  MONO_FONT_PR326_INITIAL_FALLBACK,
]);

export function isAutoDefaultMonoFont(value: string): boolean {
  return LEGACY_AUTO_MONO_FONTS.has(value.trim());
}

export type TaskStatus =
  | "pending"
  /** 进程起来了、会话就绪，但大模型没在干活（刚恢复、或刚答完在等你）。 */
  | "idle"
  | "running"
  | "input_required"
  | "awaiting_review"
  | "interrupted"
  | "done"
  | "failed"
  | "cancelled";

export interface Task {
  id: string;
  projectId: string;
  name?: string;
  prompt: string;
  agent: AgentType;
  permissionMode: PermissionMode;
  status: TaskStatus;
  createdAt: number;
  /** 任务状态最近一次变更的时间戳；左侧任务列表按此字段排序与分组。缺省时回落到 createdAt。 */
  updatedAt?: number;
  attentionRequestedAt?: number;
  starred?: boolean;
  /** 手动排序位次（拖动排序写入，0 在最上面）。只在自己那一档里生效，不跨状态档。
   *  普通活跃任务优先按最近状态变更排序；其余档保留手排优先级。没有这个字段的（新任务）
   *  排在已排过的上面。 */
  order?: number;
  /** 已删除：从列表里拿掉，但**记录留在磁盘上**（名字、状态、会话 id 都还在，可恢复）。
   *  删除只真丢两样东西：worktree 任务的工作树与分支（删前会确认）、以及正在跑的进程。 */
  deleted?: boolean;
  failureReason?: string;
  claudeSessionId?: string;
  claudeSessionPath?: string;
  /** 重启归一化时的判定：进程还活着=true（点重连即可），进程没了=false（需要恢复）。
   *  两者都是 interrupted 状态，只有按钮和文案不同。 */
  processAlive?: boolean;
  /** 纯终端任务：启动时要执行的命令（留空 = 交互式登录 shell）。来自快捷创建按钮。 */
  command?: string;
  /** fork 出来的任务记下源会话 id：fork 完没说过话时，源会话的 transcript 才是唯一能恢复的记录 */
  forkedFromSessionId?: string;
  worktreePath?: string;
  worktreeBranch?: string;
  baseBranch?: string;
  /** worktree 所属的 sub-repo 路径（多仓库工作区中追踪 worktree 归属于哪个 git 根）。
   *  缺省视为与项目根相同，向后兼容旧 worktree。 */
  worktreeRepo?: string;
  /** worktree 已被合并或丢弃后置 true：保留分支/路径用于审计，但禁用 resume / 合并 / 丢弃 */
  worktreeDiscarded?: boolean;
  /** 任务完成时计算的相对 baseBranch merge-base 的累计新增行数（仅 worktree 任务） */
  additions?: number;
  /** 任务完成时计算的相对 baseBranch merge-base 的累计删除行数（仅 worktree 任务） */
  deletions?: number;
  /** 指定的基础模型 id（ModelProfile.id，不含 [1m] 后缀）；缺省/空表示自动（不传 --model） */
  modelId?: string;
  /** 所属模型档位（fast/standard/deep），具体选模型时可不填 */
  modelTier?: ModelTier;
  collabRunId?: string;
  collabRole?: "executor" | "worker";

}

export type ModelTier = "fast" | "standard" | "deep";

/** 与 src-tauri/src/model_provider.rs 对齐（Rust 端 serde camelCase）。 */
export interface ModelProfile {
  /** 基础模型 id（不含 [1m]），如 "ccs-claude-kimi--k3.2-flash" */
  id: string;
  label: string;
  provider: string;
  /** 是否 1M 上下文模型（传参时由后端 model_cli_arg 拼 [1m]） */
  oneM?: boolean;
  contextWindow?: number;
  supportsTools?: boolean;
  supportsVision?: boolean;
  costTier?: "low" | "mid" | "high";
  source: string;
  verifiedAt?: number;
  lastProbeError?: string;
}

export interface ModelPolicy {
  tiers: { fast: string; standard: string; deep: string };
  roles: {
    router?: string;
    planner?: string;
    reviewer?: string;
    subagent?: string;
  };
  fallbacks?: Record<string, string>;
  thresholds: { fastUpToDifficulty: number; deepAtDifficulty: number };
  reviewCrossModel: boolean;
  dailyDeepLimit?: number;
  maxDelegationDepth: number;
  maxSubtasks: number;
  maxTaskCostUsd?: number;
}

export interface ModelsState {
  profiles: ModelProfile[];
  policy: ModelPolicy;
  proxyHealthy: boolean;
  stackModeActive: boolean;
  baseUrl: string;
  ccSwitchAutoImportError: string | null;
}

export interface ModelProbeResult {
  modelId: string;
  ok: boolean;
  latencyMs: number;
  error: string | null;
}

/** Dispatcher 路由请求（与 src-tauri/src/dispatcher/types.rs 对齐，camelCase）。 */
export interface DispatchRequest {
  requestId?: string;
  prompt: string;
  /** 入口所在项目上下文提示（可选） */
  projectIdHint?: string;
  channel?: string;
  /** 本聊天上一条交互上下文（远程按聊天隔离传入，供路由模型判断追问关联还是新话题） */
  followupContext?: {
    lastPrompt?: string;
    lastTaskId?: string | null;
    lastTaskTitle?: string;
    elapsedMs?: number;
  };
}

export interface RouteCandidate {
  taskId?: string;
  projectId?: string;
  score: number;
  reason?: string;
}

/** 路由动作：continue_active（转入活会话）/ resume_inactive（唤醒休眠）/ fork / create_new / clarify。 */
export type RouteAction =
  | "continue_active"
  | "resume_inactive"
  | "fork"
  | "create_new"
  | "clarify";

export interface RouteDecision {
  requestId: string;
  action: RouteAction;
  taskId?: string;
  projectId?: string;
  confidence: number;
  reason: string;
  candidates: RouteCandidate[];
  taskName?: string;
  modelTier?: ModelTier;
  /** 基础 ModelProfile.id（不含 [1m]），仅来自显式指令或策略 */
  modelId?: string;
  difficulty?: number;
  risk?: string;
  /** true = 前端可直接执行；false = 前端必须展示确认/候选卡（clarify 恒 false） */
  autoExecute: boolean;
  blockReason?: string;
  /** 剥离 `/new`、`/fast`、`@项目`、`#会话` 等路由指令后的干净需求文本 */
  cleanPrompt?: string;
}

/** `dispatcher_recent` 返回的最近派发记录（对应后端 audit.rs `RecentDispatch`） */
export interface RecentDispatch {
  requestId: string;
  ts: number;
  promptExcerpt: string;
  action: string;
  targetTaskId?: string;
  targetProjectId?: string;
  status: string;
  reason: string;
  blockReason?: string;
  autoExecute?: boolean;
  channel?: string;
}

/** `unified_session_list_records` 返回的统一会话问答记录（`unified_session.rs`，camelCase） */
export interface UnifiedSessionRecord {
  id: string;
  requestId?: string | null;
  taskId?: string | null;
  projectId?: string | null;
  taskTitle: string;
  userText: string;
  replyText?: string | null;
  sessionId?: string | null;
  sessionPath?: string | null;
  status: string;
  source: string;
  createdAt: number;
  updatedAt: number;
  finishedAt?: number | null;
  collabRunId?: string | null;
  replyToRecordId?: string | null;
}

/** `wechat::WeChatStatusView` 微信通道状态视图（不含 token） */
export interface WeChatStatusView {
  enabled: boolean;
  hasToken: boolean;
  connected: boolean;
  state: string;
  detail: string;
  lastInboundAt?: number | null;
  lastError?: string | null;
}

/** 本地 `cc-connect` 桥绑定进度快照（`cc_bridge.rs`，camelCase） */
export interface CcBindSnapshot {
  inProgress: boolean;
  status: string;
  message: string;
  qrUrl?: string | null;
}

/** `cc_bridge_get_status` 返回（绝不含 management token / app_secret） */
export interface CcBridgeStatus {
  configFound: boolean;
  managementEnabled: boolean;
  managementReachable: boolean;
  version: string;
  targetProjectName?: string | null;
  weixinPlatformPresent: boolean;
  feishuConfigured: boolean;
  feishuRunning: boolean;
  agentMode: string;
  remoteApprovalSupported: boolean;
  bind: CcBindSnapshot;
}

/** `worktree_merge_to_workspace` 返回（对应后端 `worktree_sync::WorkspaceMergeReport`） */
export interface WorkspaceMergeReport {
  applied: string[];
  skippedAlready: string[];
  skippedEmpty: string[];
  conflicted: Array<{ taskId: string; branch: string; reason: string }>;
  summary: string;
}

/** `worktree_commit_and_merge` 返回（对应后端 `worktree_sync::CommitMergeReport`） */
export interface CommitMergeReport {
  committed: boolean;
  commitHash?: string | null;
  message: string;
  mergedSummary: string;
  removedTaskIds: string[];
  summary: string;
}

/** `dispatcher_record_execution` 输入（对应后端 `RecordExecutionInput`） */
export interface RecordExecutionInput {
  requestId: string;
  action: RouteAction;
  result: string;
  targetTaskId?: string | null;
  targetProjectId?: string | null;
  durationMs?: number | null;
  queuePosition?: number | null;
  error?: string | null;
  navigated?: boolean | null;
  blockedReason?: string | null;
  elapsedMs?: number | null;
}

// ── 自主与记忆（Step 6–8，camelCase 与 src-tauri/src/autonomy/ 对齐） ──────────

export type RuleStatus = "proposed" | "active" | "superseded" | "deprecated" | "archived" | "rejected";
export type RuleKind = "preference" | "pitfall" | "fact" | "decision" | "process" | "safety";
export type RuleScope = "task" | "project" | "global" | "category";

export interface RuleTrigger {
  kind: "keyword" | "path" | "command" | "error_signature";
  value: string;
}

export interface RuleEvidence {
  worklogIds: string[];
  errorSignatures?: string[] | null;
  sessionIds?: string[] | null;
  userQuote?: string | null;
  commit?: string | null;
}

export interface RuleStats {
  hits: number;
  goodHits: number;
  violations: number;
  lastHitAt?: number | null;
}

export interface Rule {
  id: string;
  title: string;
  statement: string;
  kind: RuleKind;
  triggers: RuleTrigger[];
  scope: RuleScope;
  projectId?: string | null;
  category?: string | null;
  rationale: string;
  evidence: RuleEvidence;
  version: number;
  status: RuleStatus;
  origin: "auto" | "manual" | "imported" | string;
  confidence: number;
  stats: RuleStats;
  createdAt: number;
  updatedAt: number;
  activatedAt?: number | null;
  activatedBy?: string | null;
  risk?: string | null;
  conflictsWith?: string[];
}

export interface RuleCandidateInput {
  title?: string | null;
  statement: string;
  kind: string;
  triggers: RuleTrigger[];
  scope?: string | null;
  projectId?: string | null;
  category?: string | null;
  rationale: string;
  risk?: string | null;
  evidence?: RuleEvidence | null;
  confidence?: number | null;
  conflictsWith?: string[] | null;
}

export interface AutonomyOverview {
  projectId: string;
  activeRules: number;
  proposedRules: number;
  totalRules: number;
  globalActiveRules: number;
  worklogCount: number;
  errorCount: number;
  conflict: boolean;
}

export interface WorklogIndexRow {
  taskId: string;
  projectId: string;
  title: string;
  status: string;
  version: number;
  startedAt: number;
  endedAt: number;
  updatedAt: number;
  fileCount: number;
  errorCount: number;
  openItemsCount: number;
  model?: string | null;
  modelUsed: boolean;
}

export interface WorklogDetail {
  taskId: string;
  projectId: string;
  markdown: string;
}

export interface ErrorSignatureRecord {
  signature: string;
  pattern: string;
  sample: string;
  count: number;
  firstSeenAt: number;
  lastSeenAt: number;
  rootCause?: string | null;
  fix?: string | null;
  ruleId?: string | null;
  worklogIds: string[];
  status: string;
}

export interface PitfallSummary {
  sig: string;
  pattern: string;
  fix?: string | null;
  count: number;
  keys: string[];
}

export interface ErrorLibraryView {
  records: ErrorSignatureRecord[];
  pitfalls: PitfallSummary[];
}

export interface AutonomyJob {
  id: string;
  kind: string;
  projectId: string;
  taskId?: string | null;
  payload: Record<string, unknown>;
  state: string;
  attempts: number;
  error?: string | null;
  createdAt: number;
  updatedAt: number;
}

// ── 能力目录与安全审计（Step 10–11，camelCase 与 src-tauri/src/capability/ 对齐） ──

export interface LocalCapabilityItem {
  key: string;
  kind: string;
  name: string;
  description: string;
  version?: string | null;
  scope: string;
  projectId?: string | null;
  source: string;
  path?: string | null;
  transport?: string | null;
  program?: string | null;
  argCount: number;
  envKeys: string[];
  urlHost?: string | null;
  needsAuth: boolean;
  state: string;
  managedByNezha: boolean;
  contextChars: number;
  categories?: string[];
}

export interface LocalCatalogSummary {
  total: number;
  skills: number;
  mcp: number;
  plugins: number;
  needsAuth: number;
  managed: number;
}

export interface LocalCatalogView {
  items: LocalCapabilityItem[];
  summary: LocalCatalogSummary;
}

export interface AuditFinding {
  ruleId: string;
  severity: string;
  category: string;
  file: string;
  line?: number | null;
  snippet?: string | null;
  rationale: string;
}

export interface AuditRestrictions {
  toolsAllow?: string[] | null;
  network?: boolean | null;
  shell?: boolean | null;
}

export interface AuditGates {
  g0: string;
  g1: string;
  g2: string;
}

export interface AuditReport {
  candidateKey: string;
  contentHash: string;
  verdict: string;
  gates: AuditGates;
  findings: AuditFinding[];
  restrictions?: AuditRestrictions | null;
  reviewedAt: number;
  reviewerModel?: string | null;
  unreviewed: boolean;
  kind: string;
  name: string;
  version: string;
  fileCount: number;
  binaryFileCount: number;
  contextChars: number;
  hardReject: boolean;
}

// ── Step 11：外部发现 / 安装评估卡 / 受管包 / task 级按需挂载 ──

export interface CapabilityCandidate {
  source: string;
  sourceUrl: string;
  name: string;
  sourceRef: string;
  version?: string | null;
  branch?: string | null;
  commit?: string | null;
  description: string;
  trustTier: number;
  license?: string | null;
  stars?: number | null;
  updatedAt?: number | null;
  kindHint: string;
  installable: boolean;
  packageSpec?: string | null;
  repository?: string | null;
  localPath?: string | null;
  mcpCommand?: string | null;
  mcpArgs: string[];
  mcpUrl?: string | null;
  mcpTransport?: string | null;
  mcpEnvVars: string[];
  mcpRequiredEnvVars: string[];
  mcpHeaderNames: string[];
  preferredSubdir?: string | null;
}

export interface DiscoverOutcome {
  candidates: CapabilityCandidate[];
  warnings: string[];
  fromCache: boolean;
}

export interface CapabilityPermissions {
  fsRead: string[];
  fsWrite: string[];
  network: string[];
  env: string[];
  shell: boolean;
}

export interface McpManifestSpec {
  command?: string | null;
  args: string[];
  envVars: string[];
  requiredEnvVars: string[];
  transport?: string | null;
  url?: string | null;
  entryScriptRel?: string | null;
}

export interface CapabilityManifest {
  name: string;
  kind: string;
  version: string;
  source: string;
  description: string;
  sourceKind: string;
  sourceRef?: string | null;
  branch?: string | null;
  commit?: string | null;
  contentHash: string;
  permissions: CapabilityPermissions;
  tools: string[];
  entrypoint?: string | null;
  testCommand?: string | null;
  healthcheck?: string | null;
  contextChars: number;
  toolsSchemaChars: number;
  mcp?: McpManifestSpec | null;
  tags: string[];
}

export interface CapabilityEntry {
  key: string;
  kind: string;
  name: string;
  version: string;
  installedPath: string;
  manifest: CapabilityManifest;
  state: string;
  scope: string;
  projectId?: string | null;
  auditKey: string;
  installedAt: number;
  healthCheckedAt?: number | null;
  historyVersions: string[];
  source: string;
  trustTier: number;
}

export interface CapabilityInstallCard {
  stagedToken: string;
  candidate: CapabilityCandidate;
  kind: string;
  manifest: CapabilityManifest;
  audit: AuditReport;
  auditKey: string;
  canAutoInstall: boolean;
  canInstall: boolean;
  requiresConfirmation: boolean;
  reasonNotes: string[];
  filesPreview: string[];
  installedEntry?: CapabilityEntry | null;
}

export interface UpgradeCheckResult {
  upgraded: boolean;
  needsConfirmation: boolean;
  reason: string;
  card?: CapabilityInstallCard | null;
  entry?: CapabilityEntry | null;
}

export interface MountedCapabilityInfo {
  key: string;
  kind: string;
  name: string;
  version: string;
  toolsCount: number;
}

export interface TaskCapabilityLaunch {
  mcpConfigPath?: string | null;
  pluginDir?: string | null;
  taskSettingsPath?: string | null;
  strictMcp: boolean;
  mounted: MountedCapabilityInfo[];
  skipped: string[];
}


// ── Step 12：活文档与 Insights ──

export interface DocTargetView {
  path: string;
  role: string;
  autoUpdate: boolean;
  configured: boolean;
  exists: boolean;
  allowed: boolean;
}

export interface DocBackupFileEntry {
  path: string;
  bytes: number;
  mode: number;
}

export interface DocBackupBatch {
  backupId: string;
  createdAt: number;
  projectId: string;
  projectRoot: string;
  reason: string;
  files: DocBackupFileEntry[];
}

export interface DriftIssue {
  file: string;
  issue: string;
  detail: string;
}

export interface ModelPerf {
  modelId: string;
  routed: number;
  done: number;
  failed: number;
}

export interface InsightErrorCount {
  signature: string;
  count: number;
}

export interface DailyPoint {
  date: string;
  created: number;
  done: number;
  failed: number;
}

export interface InsightsSummary {
  days: number;
  projectId?: string | null;
  dateFrom: string;
  dateTo: string;
  eventsScanned: number;
  tasksCreated: number;
  tasksDone: number;
  tasksFailed: number;
  tasksCancelled: number;
  completionRate: number;
  avgDurationMs: number;
  avgTurns: number;
  promptSubmissions: number;
  corrections: number;
  reasks: number;
  thumbsUp: number;
  thumbsDown: number;
  routeDecisions: number;
  routeAuto: number;
  routeConfirm: number;
  routeCorrections: number;
  routeAccuracyRate: number;
  models: ModelPerf[];
  byTierRouted: Record<string, number>;
  rulesProposed: number;
  rulesActivated: number;
  rulesInjected: number;
  rulesDeprecated: number;
  rulesRolledBack: number;
  capGaps: number;
  capSearched: number;
  capAudited: number;
  capRejected: number;
  capInstalled: number;
  capGenerated: number;
  docsUpdatedFiles: number;
  docSuggestions: number;
  driftFound: number;
  topErrors: InsightErrorCount[];
  daily: DailyPoint[];
}

export interface InsightProposal {
  id: string;
  createdAt: number;
  updatedAt: number;
  projectId?: string | null;
  days: number;
  title: string;
  evidence: string;
  hypothesis: string;
  actionType: string;
  priority: string;
  effort: string;
  suggestion: string;
  status: string;
  statusNote: string;
}

// ── Step 14：飞书远程入口（与 Rust `feishu/model.rs` 对齐） ──

export interface FeishuStatusView {
  state: string;
  detail: string;
  connectedAt?: number | null;
  lastInboundAt?: number | null;
  lastError?: string | null;
  receivedCount: number;
  sentCount: number;
  dedupedCount: number;
  skippedOfflineCount: number;
  reconnectCount: number;
  inflightCount: number;
}

export interface FeishuConfigView {
  appId: string;
  hasAppSecret: boolean;
  appSecretMasked: string;
  domain: string;
  enabled: boolean;
  allowAllUsersInDm: boolean;
  allowedUserOpenIds: string[];
  allowedChatIds: string[];
  status: FeishuStatusView;
}

export interface FeishuSaveInputPayload {
  appId: string;
  appSecret?: string | null;
  clearAppSecret?: boolean | null;
  domain?: string | null;
  enabled: boolean;
  allowAllUsersInDm: boolean;
  allowedUserOpenIds: string[];
  allowedChatIds: string[];
}

export interface FeishuBindingRecord {
  bindingKey: string;
  taskId: string;
  projectId: string;
  label: string;
  chatId: string;
  updatedAt: number;
}

export interface FeishuActivityItem {
  ts: number;
  kind: string;
  summary: string;
}

// ── Step 13：有界多模型协同（与 Rust `src-tauri/src/collab/mod.rs` camelCase 对齐） ──

export interface CollabPlanItem {
  title: string;
  detail: string;
  filesHint: string;
}

export interface CollabSubtaskPlan {
  title: string;
  prompt: string;
  filesHint: string;
}

export interface CollabPlan {
  goal: string;
  acceptanceCriteria: string[];
  steps: CollabPlanItem[];
  suggestedSubtasks: CollabSubtaskPlan[];
  risks: string[];
  modelLabel?: string | null;
}

export interface CollabReviewFinding {
  severity: string;
  file?: string | null;
  issue: string;
  suggestion?: string | null;
}

export interface CollabCriterionCheck {
  criterion: string;
  passed: boolean;
}

export interface CollabReview {
  verdict: string;
  effectivePass: boolean;
  summary: string;
  findings: CollabReviewFinding[];
  checkedCriteria: CollabCriterionCheck[];
  modelLabel?: string | null;
  reviewerModelId?: string | null;
  crossModelApplied?: boolean | null;
  verifyOutput?: string | null;
  round: number;
  durationMs: number;
}

export interface CollabRunLimits {
  maxSubtasks: number;
  maxFixRounds: number;
  maxDurationMinutes: number;
  maxTotalTokens: number;
  maxEstimatedCostUsd: number;
}

export type CollabStage =
  | "planning"
  | "executing"
  | "fixing"
  | "reviewing"
  | "paused_budget"
  | "done"
  | "cancelled"
  | "failed";

export type CollabActiveStage = "planning" | "executing" | "fixing" | "reviewing";

export interface CollabRunRecord {
  runId: string;
  projectId: string;
  objective: string;
  originalPrompt: string;
  difficulty?: number | null;
  stage: string;
  statusNote: string;
  limits: CollabRunLimits;
  parallelWorkers: boolean;
  verifyCommand?: string | null;
  allowVerify: boolean;
  permissionMode: string;
  modelId?: string | null;
  plan?: CollabPlan | null;
  executorTaskId?: string | null;
  workerTaskIds: string[];
  fixRoundsCompleted: number;
  reviews: CollabReview[];
  startedAt: number;
  updatedAt: number;
  stageStartedAt: number;
  executorStartedAt: number;
  budgetWindowStartedAt: number;
  budgetPauseReason?: string | null;
  pausedFromStage?: string | null;
  error?: string | null;
  usedTotalTokens: number;
  /** 用户给协同总入口下发干预的代次（每次新下发递增，供轮询循环识别新轮次） */
  steerEpoch?: number;
  /** 协同总入口对话记录（用户指令 + 总控回执），落盘持久化 */
  steerMessages?: CollabSteerMessage[];
  /** 待下发给子 Agent 的干预队列（温和纠偏时等待目标当前轮停下后自动发出） */
  pendingSteers?: CollabPendingSteer[];
}

export interface CollabSteerMessage {
  id: string;
  role: "user" | "hub";
  text: string;
  createdAt: number;
}

export interface CollabPendingSteer {
  taskId: string;
  instruction: string;
  urgency: "checkpoint" | "now";
  createdAt: number;
}

export interface CollabConfigView {
  maxSubtasks: number;
  maxDepth: number;
  defaultMaxFixRounds: number;
  defaultMaxDurationMinutes: number;
  defaultMaxTotalTokens: number;
  defaultMaxEstimatedCostUsd: number;
}

export interface SessionUsage {
  totalTokens: number;
  contextTokens: number;
  durationSecs: number;
}

const PERM_LABELS: Record<PermissionMode, string> = {
  ask: "每次询问",
  auto_edit: "自动编辑",
  full_access: "完全授权",
};

export function permissionModeLabel(mode: PermissionMode, _agent?: AgentType): string {
  return PERM_LABELS[mode];
}

/** 本机 Claude Code 直接在该目录产生的会话（不属于 Nezha 的任何任务）。 */
export interface LocalClaudeSession {
  sessionId: string;
  sessionPath: string;
  /** 首条用户消息，列表里当识别文本用。 */
  preview: string;
  updatedAt: number;
  sizeBytes: number;
}

/** 不填名字时的占位名：按 agent 前缀 + 任务 id（claude-xxx / terminal-xxx）。
 *  这个格式也是自动起名的判据（见 App 里 /^claude-\d+$/），所以快捷按钮
 *  建出来的任务也能在跑完第一轮后自动拿到标题。 */
export function defaultTaskName(agent: AgentType, id: string): string {
  const prefix = agent === "claude" ? "claude" : "terminal";
  return `${prefix}-${id}`;
}

/** agent 的显示名。流转 / 复制会话时要写进提示词，说清楚这段上下文是谁给的。 */
export function agentLabel(agent: AgentType): string {
  if (agent === "shell") return "终端";
  return "Claude Code";
}

/** 能分叉会话的 agent：只有 claude（--fork-session）。 */
export function canForkAgent(agent: AgentType): boolean {
  return agent === "claude";
}

/** 任务的会话 id（Claude 存一套；纯终端任务里手敲的 claude 也读这个字段）。 */
export function taskSessionId(task: Task): string | undefined {
  return task.claudeSessionId;
}

/** 任务的会话文件路径（同上）。 */
export function taskSessionPath(task: Task): string | undefined {
  return task.claudeSessionPath;
}

export function isActiveTaskStatus(status: TaskStatus): boolean {
  return (
    status === "pending" ||
    status === "idle" ||
    status === "running" ||
    status === "input_required" ||
    status === "awaiting_review"
  );
}
