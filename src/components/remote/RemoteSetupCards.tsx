import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Loader2 } from "lucide-react";

/**
 * 首次配置卡：只在对应通道「尚未配置凭证」时挂载显示；配置好并 0600 写入 ~/.nezha 后自动隐藏。
 * 所有密钥输入框使用 type="password"，不回显后端 token/secret（后端本来也不下发 secret）。
 */

interface SetupCardProps {
  bindExpiresAt?: number | null;
  onDone: () => Promise<void> | void;
}

function bindWindowHint(exp?: number | null): string | null {
  if (!exp || exp <= Date.now()) return null;
  const mins = Math.max(1, Math.round((exp - Date.now()) / 60_000));
  return `本人锁定窗口已开启（约剩余 ${mins} 分钟）：请现在去给机器人发一条消息，系统会自动把你设为唯一授权用户。`;
}

export function WeChatSetupCard({ bindExpiresAt, onDone }: SetupCardProps) {
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  const saveToken = async () => {
    if (!token.trim()) {
      setError("请填写微信 iLink token（或点上方从 cc-connect 导入）。");
      return;
    }
    setBusy(true);
    setError("");
    setMessage("");
    try {
      await invoke("wechat_save_config", { input: { token: token.trim() } });
      setToken("");
      setMessage("已保存到本机私有目录 ~/.nezha/channels/wechat/（0600）并启动长轮询。10 分钟内给机器人发一条微信即可自动锁定你为唯一授权用户。");
      await onDone();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const importCc = async () => {
    setBusy(true);
    setError("");
    setMessage("");
    try {
      const r = await invoke<{ warning: string }>("wechat_import_from_cc_connect");
      setMessage(r.warning);
      await onDone();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const hint = bindWindowHint(bindExpiresAt);

  return (
    <div className="rb-card" data-testid="wechat-setup-card">
      <div className="rb-card-title">首次接入微信（粘贴 Token 或从 cc-connect 导入）</div>
      <div className="rb-help">
        凭证只保存在你电脑的 <code>~/.nezha/channels/wechat/</code>（0600），不会写入源码仓库或上传别处。
      </div>
      <div className="rb-form-actions">
        <button
          type="button"
          className="rb-btn"
          data-testid="wechat-import-cc-btn"
          disabled={busy}
          onClick={() => void importCc()}
        >
          {busy ? <Loader2 size={12} className="rb-spin" /> : null}
          从本机 cc-connect 导入
        </button>
      </div>
      <div className="rb-divider" />
      <label className="rb-label">
        iLink bot token
        <input
          className="rb-input"
          type="password"
          autoComplete="off"
          data-testid="wechat-token-input"
          placeholder="粘贴已有 iLink token"
          value={token}
          onChange={(e) => setToken(e.target.value)}
        />
      </label>
      <div className="rb-form-actions">
        <button
          type="button"
          className="rb-btn rb-btn-primary"
          data-testid="wechat-save-btn"
          disabled={busy}
          onClick={() => void saveToken()}
        >
          保存并连接微信
        </button>
      </div>
      <div className="rb-help">
        留空白名单时开启 10 分钟「本人锁定」：窗口内第一个给机器人发消息的人会被自动设为唯一授权用户；若你自己用过 cc-connect 微信桥，直接点「从本机 cc-connect 导入」最省事。
      </div>
      {hint && <div className="rb-notice" data-testid="wechat-bind-hint">{hint}</div>}
      {message && <div className="rb-help" data-testid="wechat-setup-message">{message}</div>}
      {error && <div className="rb-error-text" role="alert">{error}</div>}
    </div>
  );
}

export function FeishuSetupCard({ bindExpiresAt, onDone }: SetupCardProps) {
  const [appId, setAppId] = useState("");
  const [appSecret, setAppSecret] = useState("");
  const [openIds, setOpenIds] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  const saveFeishu = async () => {
    if (!appId.trim() || !appSecret.trim()) {
      setError("请填写 App ID 和 App Secret。");
      return;
    }
    setBusy(true);
    setError("");
    setMessage("");
    const ids = openIds
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    try {
      await invoke("feishu_save_config", {
        input: {
          appId: appId.trim(),
          appSecret: appSecret.trim(),
          domain: "https://open.feishu.cn",
          enabled: true,
          allowAllUsersInDm: false,
          allowedUserOpenIds: ids,
          allowedChatIds: [],
          unifiedHubMode: true,
        },
      });
      setAppSecret("");
      setMessage(
        ids.length > 0
          ? "已保存并启动飞书长连接（统一入口纯文本模式），用户白名单已按你填写锁定。"
          : "已保存并启动飞书长连接（统一入口纯文本模式）。请在 10 分钟内给机器人发一条飞书私信完成本人锁定。",
      );
      await onDone();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const hint = bindWindowHint(bindExpiresAt);

  return (
    <div className="rb-card" data-testid="feishu-setup-card">
      <div className="rb-card-title">首次接入飞书（自建应用机器人）</div>
      <div className="rb-help">
        去飞书开放平台创建企业自建应用并启用机器人：事件订阅 <code>im.message.receive_v1</code> 选「使用长连接接收消息」（无需卡片回调）；开通 <code>im:message</code>、<code>im:message:send_as_bot</code>、<code>im:resource</code> 权限并发布版本。
      </div>
      <label className="rb-label">
        App ID
        <input
          className="rb-input"
          type="text"
          autoComplete="off"
          data-testid="feishu-app-id-input"
          placeholder="cli_xxxxxxxxxxxxxxxx"
          value={appId}
          onChange={(e) => setAppId(e.target.value)}
        />
      </label>
      <label className="rb-label">
        App Secret
        <input
          className="rb-input"
          type="password"
          autoComplete="off"
          data-testid="feishu-app-secret-input"
          placeholder="粘贴 App Secret"
          value={appSecret}
          onChange={(e) => setAppSecret(e.target.value)}
        />
      </label>
      <label className="rb-label">
        用户 open_id 白名单（可选，逗号分隔；留空则首条私信自动锁定本人）
        <input
          className="rb-input"
          type="text"
          autoComplete="off"
          data-testid="feishu-open-ids-input"
          placeholder="ou_xxxxxxxx（留空自动锁定本人）"
          value={openIds}
          onChange={(e) => setOpenIds(e.target.value)}
        />
      </label>
      <div className="rb-form-actions">
        <button
          type="button"
          className="rb-btn rb-btn-primary"
          data-testid="feishu-save-btn"
          disabled={busy}
          onClick={() => void saveFeishu()}
        >
          保存并连接飞书
        </button>
      </div>
      <div className="rb-help">Secret 只落本机私有文件（0600），界面与日志都不回显。纯文本收发与文字审批，不需要配置卡片回调。</div>
      {hint && <div className="rb-notice" data-testid="feishu-bind-hint">{hint}</div>}
      {message && <div className="rb-help" data-testid="feishu-setup-message">{message}</div>}
      {error && <div className="rb-error-text" role="alert">{error}</div>}
    </div>
  );
}
