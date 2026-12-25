import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Check, Loader2 } from "lucide-react";
import { DEFAULT_APP_SETTINGS, type AppSettings } from "./types";

interface SwitchRowProps {
  label: string;
  desc: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (next: boolean) => void;
}

function SwitchRow({ label, desc, checked, disabled, onChange }: SwitchRowProps) {
  return (
    <div className="au-set-row">
      <div className="au-set-info">
        <span className="au-set-name">{label}</span>
        <span className="au-set-desc">{desc}</span>
      </div>
      <button
        type="button"
        role="switch"
        aria-label={label}
        aria-checked={checked}
        disabled={disabled}
        className="au-switch"
        data-checked={checked ? "true" : "false"}
        onClick={() => onChange(!checked)}
      />
    </div>
  );
}

export function AutonomySettingsPanel() {
  const [settings, setSettings] = useState<AppSettings>(DEFAULT_APP_SETTINGS);
  const [savingKey, setSavingKey] = useState<string | null>(null);
  const [savedKey, setSavedKey] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [idleInput, setIdleInput] = useState("600");
  const [budgetInput, setBudgetInput] = useState("0.5");
  const [retentionInput, setRetentionInput] = useState("180");

  useEffect(() => {
    invoke<AppSettings>("load_app_settings")
      .then((s) => {
        const merged = { ...DEFAULT_APP_SETTINGS, ...s };
        setSettings(merged);
        setIdleInput(String(merged.autonomy_worklog_idle_seconds));
        setBudgetInput(String(merged.autonomy_worklog_max_budget_usd));
        setRetentionInput(String(merged.telemetry_retention_days));
      })
      .catch((e) => setError(String(e)));
  }, []);

  const applyPatch = useCallback(async (key: string, patch: Record<string, unknown>) => {
    setSavingKey(key);
    setError("");
    try {
      const next = await invoke<AppSettings>("save_autonomy_settings", { patch });
      if (next) {
        setSettings((prev) => ({ ...prev, ...next }));
      }
      window.dispatchEvent(new CustomEvent("nezha:app-settings-changed"));
      setSavedKey(key);
      window.setTimeout(() => setSavedKey((cur) => (cur === key ? null : cur)), 1600);
    } catch (e) {
      setError(`保存失败：${String(e)}`);
    } finally {
      setSavingKey(null);
    }
  }, []);

  const applyNumeric = (key: string, raw: string, field: string) => {
    const n = Number(raw);
    if (!Number.isFinite(n)) {
      setError("请输入有效数字");
      return;
    }
    void applyPatch(key, { [field]: n });
  };

  const sw = (
    key: string,
    snakeKey: keyof AppSettings,
    camelKey: string,
    label: string,
    desc: string,
  ) => (
    <SwitchRow
      label={label}
      desc={desc}
      checked={Boolean(settings[snakeKey])}
      disabled={savingKey === key}
      onChange={(v) => void applyPatch(key, { [camelKey]: v })}
    />
  );

  return (
    <div className="au-set-wrap" data-testid="autonomy-settings-panel">
      <div className="au-toolbar">
        <div className="au-set-info">
          <span className="au-title">自主与记忆</span>
          <span className="au-set-desc">每个子系统独立开关，关掉立即生效且不影响手动会话</span>
        </div>
        <div className="au-chips">
          {savedKey && (
            <span className="au-pill" data-tone="ok" role="status">
              <Check size={11} /> 已保存
            </span>
          )}
          {savingKey && <Loader2 size={14} className="au-spin" />}
        </div>
      </div>

      {error && (
        <div className="au-notice" data-tone="error" role="alert">
          {error}
        </div>
      )}

      <div className="au-set-group">
        <div className="au-set-group-title">自我记忆与规则闭环</div>
        {sw("worklog", "autonomy_worklog_enabled", "autonomyWorklogEnabled", "自动生成工作记录（worklog）", "任务退出/会话结束/空闲后后台增量生成；关闭后仅手动按钮可触发一次")}
        {sw("capture", "autonomy_rule_capture_enabled", "autonomyRuleCaptureEnabled", "自动提炼规则候选", "关闭后 worklog 照常写、错误指纹照常记，但不再自动入库新规则")}
        {sw("inject", "autonomy_rule_inject_enabled", "autonomyRuleInjectEnabled", "每轮按需动态注入规则", "每次输入时按关键词匹配注入未常驻的规则（变更才注入，不重复刷 token）；关闭立即写空索引")}
        {sw("nativeSync", "autonomy_rule_native_sync", "autonomyRuleNativeSync", "同步到项目 CLAUDE.md 托管区块", "纯 @AGENTS.md 指针文件永不写入；手改区块不会被覆盖；关闭后自动移除托管区块改走纯动态注入")}
        {sw("docSync", "autonomy_doc_sync_enabled", "autonomyDocSyncEnabled", "活文档自动定向更新", "仅更新白名单且勾选 autoUpdate 的说明文档（README/指定 docs/*.md）；禁改 AGENTS/CLAUDE/状态机等权威文件，唯一匹配+备份+不 commit")}
      </div>

      <div className="au-set-group">
        <div className="au-set-group-title">worklog 参数</div>
        <div className="au-set-row">
          <div className="au-set-info">
            <span className="au-set-name">Stop 后空闲触发秒数</span>
            <span className="au-set-desc">60–3600 秒，默认 600 秒；期间有新对话会自动重新计时</span>
          </div>
          <div className="au-chips">
            <input
              className="au-input au-input-sm"
              aria-label="空闲触发秒数"
              value={idleInput}
              onChange={(e) => setIdleInput(e.target.value)}
            />
            <button type="button" className="au-btn" disabled={savingKey === "idle"} onClick={() => applyNumeric("idle", idleInput, "autonomyWorklogIdleSeconds")}>
              保存
            </button>
          </div>
        </div>
        <div className="au-set-row">
          <div className="au-set-info">
            <span className="au-set-name">单次 worklog 模型预算上限（USD）</span>
            <span className="au-set-desc">默认 0.5，客户端列表价估算口径；0.05–10</span>
          </div>
          <div className="au-chips">
            <input
              className="au-input au-input-sm"
              aria-label="worklog 预算上限"
              value={budgetInput}
              onChange={(e) => setBudgetInput(e.target.value)}
            />
            <button type="button" className="au-btn" disabled={savingKey === "budget"} onClick={() => applyNumeric("budget", budgetInput, "autonomyWorklogMaxBudgetUsd")}>
              保存
            </button>
          </div>
        </div>
      </div>

      <div className="au-set-group">
        <div className="au-set-group-title">Hook 通道与统一入口</div>
        {sw("globalHooks", "claude_global_hooks", "claudeGlobalHooks", "注入全局 Claude Hook（~/.claude/settings.json）", "开启后手动在终端起的 Claude 也支持 cwd 规则匹配注入；关闭则清理全局 marker，仅保留 Nezha 任务 --settings 注入")}
        {sw("autoJump", "dispatcher_auto_jump", "dispatcherAutoJump", "路由后自动跳转", "统一入口派发成功后自动跳到目标会话（5 秒「返回」可撤销）")}
      </div>

      <div className="au-set-group">
        <div className="au-set-group-title">能力安全审计</div>
        {sw("autoAudit", "autonomy_auto_audit_enabled", "autonomyAutoAuditEnabled", "能力审计默认包含 G1 智能体复审", "G0 静态扫描永远执行；开启时默认附带独立 Reviewer 模型语义审计（G0 硬拒绝时自动短路不调模型）")}
        {sw("extAudit", "autonomy_external_audit_tool", "autonomyExternalAuditTool", "外部 aig-mcp-scan 审计工具接口", "可选实验接口（默认关闭；未安装或未配置 Key 时自动跳过，不影响 G0/G1）")}
      </div>

      <div className="au-set-group">
        <div className="au-set-group-title">能力获取与按需挂载</div>
        {sw("capAutoMount", "capability_auto_mount", "capabilityAutoMount", "任务级按需挂载能力", "启动/恢复 Claude 任务时按需求关键词从已装受管能力中选 Top 3，通过 --mcp-config 与任务级 --plugin-dir 挂载（不写项目 .mcp.json）")}
        {sw("capStrictMcp", "capability_strict_mcp", "capabilityStrictMcp", "纯净 MCP 模式（--strict-mcp-config）", "默认关闭（保留你项目原有的 MCP）；开启后仅在本任务确实挂载了 MCP 时追加 --strict-mcp-config")}
        {sw("autoInstallL1", "autonomy_auto_install_l1", "autonomyAutoInstallL1", "L1 官方可信 Skill 审计通过后免确认安装", "仅限官方 T1 Skill 且审计结论为干净 pass、不缺环境变量；MCP 与第三方 L2/T3 仍需确认")}
        {sw("autoInstallL2", "autonomy_auto_install_l2", "autonomyAutoInstallL2", "L2 社区市场 Skill 自动安装", "默认关闭；开启后仅放行社区市场 T2 且结论 pass 的 Skill（MCP 与 GitHub T3/T4 低信任来源仍强制确认）")}
        {sw("autoGenSkill", "autonomy_auto_generate_skill", "autonomyAutoGenerateSkill", "允许 AI 生成 Skill 补能力缺口", "生成后先过 G0 审计与沙箱自测（仅白名单测试命令），再经你确认安装为 experimental Skill")}
        {sw("silentUpgrade", "autonomy_silent_upgrade_when_audited", "autonomySilentUpgradeWhenAudited", "审计通过且不扩权时静默升级", "仅限审计通过、权限未扩大、非跨 major、无需补新密钥；跨大版本或扩权一律弹卡确认（旧版本保留可回滚）")}
        {sw("webSearch", "capability_web_search_enabled", "capabilityWebSearchEnabled", "网页 HTML 搜索源", "默认关闭；开启也只展示搜索到的仓库链接供人工查看，网页来源永不自动安装")}
      </div>

      <div className="au-set-group">
        <div className="au-set-group-title">日志与隐私（Telemetry）</div>
        {sw("telemetry", "telemetry_enabled", "telemetryEnabled", "结构化事件日志总开关", "关闭后零事件写入磁盘，历史日志文件保留（可在审计页查看或清理）")}
        {sw("telemetryContent", "telemetry_content_enabled", "telemetryContentEnabled", "记录文本摘要字段", "关闭后不写 prompt 摘要、报错原文等文本内容字段，只保留元数据与计数")}
        {sw("weeklyReview", "telemetry_weekly_review", "telemetryWeeklyReview", "每周自动生成洞察复盘候选", "仅把聚合数字摘要喂给快速档模型产出候选提案（落本地 proposals），采纳仍需人工点击，绝不自动改代码")}
        <div className="au-set-row">
          <div className="au-set-info">
            <span className="au-set-name">原始事件保留天数</span>
            <span className="au-set-desc">默认 180 天（日聚合 rollups 永久保留，不随此清理）</span>
          </div>
          <div className="au-chips">
            <input
              className="au-input au-input-sm"
              aria-label="日志保留天数"
              value={retentionInput}
              onChange={(e) => setRetentionInput(e.target.value)}
            />
            <button type="button" className="au-btn" disabled={savingKey === "retention"} onClick={() => applyNumeric("retention", retentionInput, "telemetryRetentionDays")}>
              保存
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
