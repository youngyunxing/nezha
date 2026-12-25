import type { LucideIcon } from "lucide-react";
import {
  DEFAULT_SEND_SHORTCUT,
  DEFAULT_SHIFT_ENTER_NEWLINE,
  type SendShortcut,
} from "../../shortcuts";
import { DEFAULT_TERMINAL_SCROLLBACK } from "../../types";

export type NavKey = "general" | "theme" | "fonts" | "shortcuts" | "hooks" | "model-routing" | "remote" | "autonomy" | "feishu" | "claude";

export interface HookInstallStatus {
  node_path: string;
  script_path: string;
  claude_installed: boolean;
  error?: string;
}

export type HookReadinessReason = "ok" | "no_node" | "not_installed" | "version_too_low";

export interface HookAgentReadiness {
  agent: "claude";
  usable: boolean;
  reason: HookReadinessReason;
  detectedVersion: string;
  minVersion: string;
}

export interface AppSettings {
  claude_path: string;
  send_shortcut: SendShortcut;
  terminal_shift_enter_newline: boolean;
  claude_force_default_tui: boolean;
  terminal_scrollback: number;
  /** 终端选中并停顿后自动把选区复制到剪贴板（copy-on-select） */
  terminal_copy_on_select: boolean;
  /** 结构化事件日志总开关（关闭后零事件写入） */
  telemetry_enabled: boolean;
  /** 日志内容字段开关（关闭后不写 prompt 摘要、报错原文等内容字段） */
  telemetry_content_enabled: boolean;
  /** 原始事件日志保留天数（日聚合永久保留） */
  telemetry_retention_days: number;
  /** Dispatcher 路由完成后是否自动跳转到目标会话 */
  dispatcher_auto_jump: boolean;
  /** 自主 worklog 自动生成开关 */
  autonomy_worklog_enabled: boolean;
  /** Stop 后空闲多少秒触发 worklog（60–3600） */
  autonomy_worklog_idle_seconds: number;
  /** worklog headless 模型预算上限（USD，客户端估算口径） */
  autonomy_worklog_max_budget_usd: number;
  /** 是否往全局 ~/.claude/settings.json 注入 _nezha_managed hooks（false 只走 --settings） */
  claude_global_hooks: boolean;
  /** 是否自动从 worklog/错误指纹提炼新规则候选 */
  autonomy_rule_capture_enabled: boolean;
  /** UserPromptSubmit 是否按当前输入动态注入匹配规则（关闭即写空索引，hook 不输出） */
  autonomy_rule_inject_enabled: boolean;
  /** 是否把 active 项目规则同步进 CLAUDE.md 托管区块（纯指针/手改护栏保护） */
  autonomy_rule_native_sync: boolean;
  /** 能力安装/手动审计是否默认跑 G1 智能体审计（G0 静态必跑） */
  autonomy_auto_audit_enabled: boolean;
  /** 外部 aig-mcp-scan 审计工具接口开关（默认关闭，不依赖外部 Key） */
  autonomy_external_audit_tool: boolean;
  /** L1 官方可信 Skill 审计通过时免弹窗自动安装 */
  autonomy_auto_install_l1: boolean;
  /** L2 第三方能力也自动安装（默认 false 必须确认；硬拒绝永远不可自动装） */
  autonomy_auto_install_l2: boolean;
  /** 允许自动生成本地 Skill（仍需 G0 与本地测试通过并标 experimental） */
  autonomy_auto_generate_skill: boolean;
  /** 审计通过且不扩权、非跨 major 时允许静默升级 */
  autonomy_silent_upgrade_when_audited: boolean;
  /** 外部网页 HTML 搜索源独立开关（默认关） */
  capability_web_search_enabled: boolean;
  /** task 级能力按需挂载总开关 */
  capability_auto_mount: boolean;
  /** 纯净 MCP 模式（仅在有挂载 MCP 时加 --strict-mcp-config） */
  capability_strict_mcp: boolean;
  autonomy_doc_sync_enabled: boolean;
  telemetry_weekly_review: boolean;
}

/**
 * 后端加载完成前的占位默认值,与 app_settings.rs 各 default_* 保持一致。
 * 各面板统一引用此常量,新增字段只改这一处(组件内不要再写字面量)。
 */
export const DEFAULT_APP_SETTINGS: AppSettings = {
  claude_path: "",
  send_shortcut: DEFAULT_SEND_SHORTCUT,
  terminal_shift_enter_newline: DEFAULT_SHIFT_ENTER_NEWLINE,
  claude_force_default_tui: true,
  terminal_scrollback: DEFAULT_TERMINAL_SCROLLBACK,
  terminal_copy_on_select: true,
  telemetry_enabled: true,
  telemetry_content_enabled: true,
  telemetry_retention_days: 180,
  dispatcher_auto_jump: true,
  autonomy_worklog_enabled: true,
  autonomy_worklog_idle_seconds: 600,
  autonomy_worklog_max_budget_usd: 0.5,
  claude_global_hooks: true,
  autonomy_rule_capture_enabled: true,
  autonomy_rule_inject_enabled: true,
  autonomy_rule_native_sync: true,
  autonomy_auto_audit_enabled: true,
  autonomy_external_audit_tool: false,
  autonomy_auto_install_l1: true,
  autonomy_auto_install_l2: false,
  autonomy_auto_generate_skill: true,
  autonomy_silent_upgrade_when_audited: true,
  capability_web_search_enabled: false,
  capability_auto_mount: true,
  capability_strict_mcp: false,
  autonomy_doc_sync_enabled: true,
  telemetry_weekly_review: true,
};

export interface AgentVersions {
  claude_version: string;
}

export type AgentKey = "claude";

export type NavSection = "application" | "agents";

export interface AppSettingsNavItem {
  key: NavKey;
  labelKey: string;
  section: NavSection;
  icon?: LucideIcon;
  /** 覆盖图标描边颜色（默认 var(--text-secondary)） */
  iconColor?: string;
  /** 图标填充色（默认 "none"，传入颜色即为实心图标） */
  iconFill?: string;
  logo?: string;
  filePath?: string;
  lang?: string;
  /** 设置后点击该项不切换面板，而是用浏览器打开此外链 */
  url?: string;
}

export const APP_SETTINGS_CHANGED_EVENT = "nezha:app-settings-changed";
