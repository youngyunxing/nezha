import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Loader2, MessageSquare, RefreshCw, Send, ShieldCheck } from "lucide-react";
import type { WeChatStatusView } from "../../types";
import { FeishuSetupCard, WeChatSetupCard } from "./RemoteSetupCards";

interface FeishuHubStatus {
  enabled: boolean;
  state: string;
  connected: boolean;
  detail: string;
  lastInboundAt?: number | null;
}

interface RemoteSetupStatus {
  defaultProjectId?: string | null;
  wechatAllowedUsersCount?: number;
  feishuHasAppId?: boolean;
  feishuAllowedUsersCount?: number;
  wechatBindExpiresAt?: number | null;
  feishuBindExpiresAt?: number | null;
}

interface RemoteHubStatus {
  mode: string;
  wechat: WeChatStatusView;
  feishu: FeishuHubStatus;
  setup?: RemoteSetupStatus;
  pendingReplies: number;
  inputRequiredCount: number;
  activePeers30m: number;
}

function formatTime(ts?: number | null): string {
  if (!ts || !Number.isFinite(ts)) return "暂无";
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}:${String(d.getSeconds()).padStart(2, "0")}`;
}

/**
 * 远程入口面板：微信和飞书都原生直连 Flow Router 统一入口（只对接 remote_hub 一个地方）。
 * 已配置时只展示实时连接状态（无开关、无输入框）；仅在对应通道未配置时显示首次配置表单。
 */
export function RemoteBridgePanel() {
  const [status, setStatus] = useState<RemoteHubStatus | null>(null);
  const [projects, setProjects] = useState<Array<{ id: string; name: string; path: string }>>([]);
  const [savingDefault, setSavingDefault] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const aliveRef = useRef(true);

  const refresh = useCallback(async () => {
    setLoading(true);
    setError("");
    try {
      const s = await invoke<RemoteHubStatus>("remote_hub_get_status");
      if (aliveRef.current) setStatus(s);
    } catch (e) {
      if (aliveRef.current) setError(String(e));
    } finally {
      if (aliveRef.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    aliveRef.current = true;
    invoke<Array<{ id: string; name: string; path: string }>>("load_projects")
      .then((list) => {
        if (aliveRef.current && Array.isArray(list)) setProjects(list);
      })
      .catch(() => {});
    void refresh();
    const timer = window.setInterval(() => {
      void invoke<RemoteHubStatus>("remote_hub_get_status")
        .then((s) => {
          if (aliveRef.current) setStatus(s);
        })
        .catch(() => {});
    }, 8000);
    return () => {
      aliveRef.current = false;
      window.clearInterval(timer);
    };
  }, [refresh]);

  return (
    <div className="rb-panel" data-testid="remote-bridge-panel">
      <div className="rb-header">
        <div>
          <div className="rb-title">远程入口（微信 + 飞书 → 统一入口）</div>
          <div className="rb-subtitle">
            微信和飞书都直接连到统一入口（共用同一个入口决策与会话体系），不经过 cc-connect 的独立会话，回复不带模型 token 尾注。
          </div>
        </div>
        <button type="button" className="rb-btn" aria-label="刷新远程状态" data-testid="rb-refresh-btn" disabled={loading} onClick={() => void refresh()}>
          {loading ? <Loader2 size={13} className="rb-spin" /> : <RefreshCw size={13} />}
        </button>
      </div>

      {error && (
        <div className="rb-card" role="alert" data-testid="rb-action-error">
          <div className="rb-message">{error}</div>
        </div>
      )}

      {status && (
        <>
          <div className="rb-card" data-testid="rb-wechat-card">
            <div className="rb-card-title">微信通道（原生 iLink 长轮询）</div>
            <div className="rb-badges">
              <span className="rb-pill" data-tone={status.wechat.connected ? "ok" : "warn"} data-testid="rb-wechat-pill">
                {status.wechat.connected ? "已连接（直连统一入口）" : status.wechat.state}
              </span>
              {status.wechat.hasToken && <span className="rb-pill">token 已就位</span>}
            </div>
            <div className="rb-help">{status.wechat.detail}</div>
            {status.wechat.lastError && <div className="rb-help">最近错误：{status.wechat.lastError}</div>}
            <div className="rb-help">
              发送者白名单：{(status.setup?.wechatAllowedUsersCount ?? 0) > 0 ? `已锁定 ${status.setup?.wechatAllowedUsersCount} 个用户` : "未限定（建议锁定本人）"}
            </div>
            <div className="rb-help">最近收到消息：{formatTime(status.wechat.lastInboundAt)}</div>
          </div>

          {(!status.wechat.hasToken || status.wechat.state === "disabled") && (
            <WeChatSetupCard bindExpiresAt={status.setup?.wechatBindExpiresAt} onDone={refresh} />
          )}

          <div className="rb-card" data-testid="rb-feishu-card">
            <div className="rb-card-title">飞书通道（机器人 WebSocket 长连接）</div>
            <div className="rb-badges">
              <span className="rb-pill" data-tone={status.feishu.connected ? "ok" : "warn"} data-testid="rb-feishu-pill">
                {status.feishu.connected ? "已连接（直连统一入口）" : status.feishu.state}
              </span>
              <span className="rb-pill">纯文本收发 · 免卡片回调配置</span>
            </div>
            <div className="rb-help">{status.feishu.detail}</div>
            <div className="rb-help">
              发送者白名单：{(status.setup?.feishuAllowedUsersCount ?? 0) > 0 ? `已锁定 ${status.setup?.feishuAllowedUsersCount} 个用户` : "未配置"}
            </div>
            <div className="rb-help">最近收到消息：{formatTime(status.feishu.lastInboundAt)}</div>
          </div>

          {!(status.setup?.feishuHasAppId ?? status.feishu.enabled) && (
            <FeishuSetupCard bindExpiresAt={status.setup?.feishuBindExpiresAt} onDone={refresh} />
          )}

          <div className="rb-card" data-testid="rb-default-project-card">
            <div className="rb-card-title">默认新建落点项目（远程路由找不到合适会话要新建时）</div>
            <div className="rb-help">未固定时优先按需求上下文推断，无上下文才落最近活跃项目；固定后不再乱跑目录。也可以直接在微信/飞书发「默认项目 项目名」设置。</div>
            <div className="rb-row">
              <select
                className="rb-input"
                data-testid="rb-default-project-select"
                aria-label="默认新建落点项目"
                value={status.setup?.defaultProjectId ?? ""}
                disabled={savingDefault}
                onChange={(e) => {
                  const val = e.target.value || null;
                  setSavingDefault(true);
                  void invoke("remote_hub_set_default_project", { projectId: val })
                    .then(() => refresh())
                    .catch(() => {})
                    .finally(() => {
                      if (aliveRef.current) setSavingDefault(false);
                    });
                }}
              >
                <option value="">自动选择（上下文推断优先）</option>
                {projects.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}（{p.path}）
                  </option>
                ))}
              </select>
            </div>
          </div>

          <div className="rb-card" data-testid="rb-hub-stats">
            <div className="rb-row">
              <span>等待回传的回复</span>
              <strong data-testid="rb-pending-count">{status.pendingReplies}</strong>
            </div>
            <div className="rb-row">
              <span>正等你批权限的会话</span>
              <strong data-testid="rb-input-required-count">{status.inputRequiredCount}</strong>
            </div>
            <div className="rb-row">
              <span>近 30 分钟活跃的远程会话</span>
              <strong>{status.activePeers30m}</strong>
            </div>
          </div>

          <div className="rb-card rb-help">
            <div className="rb-card-title">怎么用 & 远程权限审批</div>
            <ul>
              <li>在飞书给你的机器人发消息、或在微信给机器人发消息（文字、图片、图文都行），都会进入<strong>同一个统一入口</strong>路由分流。</li>
              <li>会先收到一条简洁的「已转给哪个会话」受理回执；该会话回复结束后，答案自动发回原聊天（没有模型 token 尾注）。</li>
              <li><strong>完全授权模式（无需确认）</strong>：Claude 启动即完全授权、所有操作零弹窗直接执行；删文件（<code>rm</code>）由 Hook 自动改为<strong>移入废纸篓</strong>（可从废纸篓找回）。</li>
              <li>说「用 Kimi / 用 DeepSeek」指定模型、「提交」自动提交代码，规则和统一入口桌面输入框完全一致。</li>
              <li>原生微信/飞书连接随本 App 运行：关窗最小化持续在线，`⌘Q` 完全退出期间暂停、重开自动恢复；不要与 cc-connect 用同一 token / 同一飞书应用同时收消息。</li>
            </ul>
          </div>
          <div className="rb-actions">
            <span className="rb-pill" data-tone="ok">
              <ShieldCheck size={12} /> 安全：白名单校验 · 仅敏感权限可批
            </span>
            <span className="rb-pill">
              <MessageSquare size={12} /> 单入口
            </span>
            <span className="rb-pill">
              <Send size={12} /> 原路回传
            </span>
          </div>
        </>
      )}
    </div>
  );
}
