import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ExternalLink, Loader2, RefreshCw, Smartphone } from "lucide-react";
import type { CcBridgeStatus } from "../../types";

/**
 * 远程入口面板（本地 cc-connect 微信同款桥 → 飞书）：
 * 无开关、无 App ID/Secret 输入框；只显示自动探测状态与「一键接入 / 打开官方授权页 / 刷新状态」动作按钮。
 */
export function RemoteBridgePanel() {
  const [status, setStatus] = useState<CcBridgeStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [actionError, setActionError] = useState("");
  const aliveRef = useRef(true);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const s = await invoke<CcBridgeStatus>("cc_bridge_get_status");
      if (aliveRef.current) setStatus(s);
    } catch (e) {
      if (aliveRef.current) setActionError(String(e));
    } finally {
      if (aliveRef.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    aliveRef.current = true;
    void refresh();

    let disposed = false;
    let unlisten: (() => void) | null = null;
    try {
      const p = listen<CcBridgeStatus["bind"]>("cc-bridge:bind-progress", (ev) => {
        if (disposed || !aliveRef.current) return;
        const bind = ev.payload;
        if (bind) {
          setStatus((prev) => (prev ? { ...prev, bind } : prev));
          if (!bind.inProgress || bind.status === "connected") {
            void refresh();
          }
        }
      });
      void Promise.resolve(p)
        .then((fn) => {
          if (disposed) fn();
          else unlisten = fn;
        })
        .catch(() => {});
    } catch {
      // 测试环境无事件桥时仅依赖轮询
    }

    return () => {
      aliveRef.current = false;
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [refresh]);

  const inProgress = Boolean(status?.bind.inProgress);

  // 绑定进行中兜底轮询状态（防止事件遗漏时卡片停在旧状态）
  useEffect(() => {
    if (!inProgress) return;
    const t = window.setInterval(() => {
      void invoke<CcBridgeStatus>("cc_bridge_get_status")
        .then((s) => {
          if (aliveRef.current) setStatus(s);
        })
        .catch(() => {});
    }, 3000);
    return () => window.clearInterval(t);
  }, [inProgress]);

  const startBind = async () => {
    setActionError("");
    try {
      await invoke("cc_bridge_start_feishu_bind");
      await refresh();
    } catch (e) {
      setActionError(String(e));
    }
  };

  const openAuthPage = async () => {
    setActionError("");
    try {
      await invoke("cc_bridge_open_auth_page");
    } catch (e) {
      setActionError(String(e));
    }
  };

  const bind = status?.bind;
  const showAuthLink = Boolean(bind?.qrUrl) && (inProgress || bind?.status === "qr_ready" || bind?.status === "polling");
  // 只要还没在运行实例里看到飞书平台，就提供接入入口（已配置未运行时后端会自动重启使其生效）
  const canOfferBind = status ? !status.feishuRunning : false;

  return (
    <div className="rb-panel" data-testid="remote-bridge-panel">
      <div className="rb-header">
        <div>
          <div className="rb-title">飞书远程入口（cc-connect 微信同款桥）</div>
          <div className="rb-subtitle">直接复用本机正在跑的 cc-connect 与「给微信用的那个项目」，不用配置 App ID / Secret，也没有任何开关。</div>
        </div>
        <button type="button" className="rb-btn" aria-label="刷新远程状态" data-testid="rb-refresh-btn" disabled={loading} onClick={() => void refresh()}>
          {loading ? <Loader2 size={13} className="rb-spin" /> : <RefreshCw size={13} />}
        </button>
      </div>

      {status && !status.configFound && (
        <div className="rb-card">
          <div className="rb-message">未找到本地 `~/.cc-connect/config.toml`。请确认本机已安装并启动过 cc-connect。</div>
        </div>
      )}

      {status && status.configFound && !status.managementEnabled && (
        <div className="rb-card">
          <div className="rb-message">本地 cc-connect 配置的 management API 未开启，无法自动接入。其余配置不会被改动。</div>
        </div>
      )}

      {status && (
        <div className="rb-card">
          <div className="rb-card-title">自动探测状态</div>
          <div className="rb-badges">
            <span className="rb-pill" data-tone={status.managementReachable ? "ok" : "warn"} data-testid="rb-mgmt-pill">
              {status.managementReachable ? `cc-connect 在线${status.version ? ` · ${status.version}` : ""}` : "cc-connect 管理端口未连接"}
            </span>
            {status.weixinPlatformPresent && <span className="rb-pill">原微信通道保留</span>}
            <span className="rb-pill" data-tone={status.feishuRunning ? "ok" : "warn"} data-testid="rb-feishu-pill">
              {status.feishuRunning ? "飞书已上线" : status.feishuConfigured ? "飞书已写入配置（待上线）" : "飞书未接入"}
            </span>
          </div>
          <div className="rb-row">
            <span>复用的微信桥项目</span>
            <strong data-testid="rb-target-project">{status.targetProjectName ?? "未找到"}</strong>
          </div>
          <div className="rb-row">
            <span>远程权限与提问审批</span>
            <span data-testid="rb-approval-mode">
              {status.agentMode === "default"
                ? status.feishuRunning
                  ? "已支持远程按钮审批"
                  : "支持（上线后生效，default 模式）"
                : `当前模式 ${status.agentMode || "未知"}（default 模式推送权限卡）`}
            </span>
          </div>
          {!status.managementReachable && (
            <div className="rb-help">请确认本机 cc-connect 进程正在运行（管理接口走 127.0.0.1 回环）。</div>
          )}
        </div>
      )}

      {actionError && (
        <div className="rb-card" role="alert" data-testid="rb-action-error">
          <div className="rb-message">{actionError}</div>
        </div>
      )}

      {bind && bind.status !== "idle" && (
        <div className="rb-card" data-testid="rb-bind-card">
          <div className="rb-card-title">接入进度</div>
          <div className="rb-message" data-testid="rb-bind-message">{bind.message}</div>
          {showAuthLink && bind?.qrUrl && (
            <>
              <button type="button" className="rb-btn rb-btn-primary" data-testid="rb-open-auth-btn" onClick={() => void openAuthPage()}>
                <ExternalLink size={13} />
                打开飞书官方授权页
              </button>
              <div className="rb-auth-url" data-testid="rb-auth-url" title={bind.qrUrl}>{bind.qrUrl}</div>
            </>
          )}
        </div>
      )}

      {canOfferBind && status?.configFound && (
        <div className="rb-actions">
          <button
            type="button"
            className="rb-btn rb-btn-primary"
            data-testid="rb-bind-btn"
            disabled={inProgress || !status.managementReachable}
            onClick={() => void startBind()}
          >
            {inProgress ? <Loader2 size={13} className="rb-spin" /> : <Smartphone size={13} />}
            {inProgress ? "接入进行中（等待授权/上线）…" : status.feishuConfigured ? "使已保存的飞书配置上线" : "一键接入飞书（复用微信同款桥）"}
          </button>
        </div>
      )}

      <div className="rb-card rb-help">
        <div className="rb-card-title">接入后怎么用 & 为什么安全</div>
        <ul>
          <li>只需飞书官方页确认一次：自动创建你专属的独立飞书机器人（不碰已有其他飞书机器人、不抢长连接）。</li>
          <li>飞书平台自动追加到「微信同款项目」（如 claude-weixin），原微信通道、工作目录和定时任务全部保留。</li>
          <li><strong>支持远程权限与问答审批</strong>：权限请求推成「允许 / 拒绝 / 全部允许」卡片按钮，提问推选项卡，在飞书点按钮即可批准/拒绝。</li>
          <li>机器人 `allow_from` 自动锁定为扫码者本人 `open_id`；管理 token 只留后端不上界面。绑定前自动备份原配置。</li>
          <li>跑在本地常驻 cc-connect 进程里：即使关掉飞流 App，飞书远程对话与权限审批照常在线。</li>
        </ul>
      </div>
    </div>
  );
}
