import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Check, Loader2, Plug, PlugZap, RefreshCw, Trash2 } from "lucide-react";
import type { FeishuActivityItem, FeishuBindingRecord, FeishuConfigView, FeishuSaveInputPayload } from "../../types";

function idsToText(ids: string[]): string {
  return (ids ?? []).join("\n");
}

function textToIds(text: string): string[] {
  return Array.from(
    new Set(
      text
        .split(/[\s,，;；]+/)
        .map((s) => s.trim())
        .filter(Boolean),
    ),
  );
}

function stateTone(state: string): string {
  if (state === "connected") return "ok";
  if (state === "error") return "danger";
  if (state === "connecting") return "accent";
  return "warn";
}

export function FeishuSettingsPanel() {
  const [cfg, setCfg] = useState<FeishuConfigView | null>(null);
  const [appId, setAppId] = useState("");
  const [appSecretInput, setAppSecretInput] = useState("");
  const [clearSecret, setClearSecret] = useState(false);
  const [domain, setDomain] = useState("https://open.feishu.cn");
  const [enabled, setEnabled] = useState(false);
  const [allowAllUsersInDm, setAllowAllUsersInDm] = useState(false);
  const [userIdsText, setUserIdsText] = useState("");
  const [chatIdsText, setChatIdsText] = useState("");
  const [bindings, setBindings] = useState<FeishuBindingRecord[]>([]);
  const [activities, setActivities] = useState<FeishuActivityItem[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [testResult, setTestResult] = useState<{ ok: boolean; message?: string; error?: string; stage?: string; tips?: string } | null>(null);

  const applyView = useCallback((v: FeishuConfigView, syncForm: boolean) => {
    setCfg(v);
    if (syncForm) {
      setAppId(v.appId ?? "");
      setDomain(v.domain || "https://open.feishu.cn");
      setEnabled(Boolean(v.enabled));
      setAllowAllUsersInDm(Boolean(v.allowAllUsersInDm));
      setUserIdsText(idsToText(v.allowedUserOpenIds));
      setChatIdsText(idsToText(v.allowedChatIds));
      setAppSecretInput("");
      setClearSecret(false);
    }
  }, []);

  const refreshAux = useCallback(async () => {
    try {
      const [b, a] = await Promise.all([
        invoke<FeishuBindingRecord[]>("feishu_list_bindings"),
        invoke<FeishuActivityItem[]>("feishu_list_activity"),
      ]);
      setBindings(Array.isArray(b) ? b : []);
      setActivities(Array.isArray(a) ? a : []);
    } catch {
      /* 辅助列表失败不阻塞 */
    }
  }, []);

  const refreshStatusOnly = useCallback(async () => {
    try {
      const v = await invoke<FeishuConfigView>("feishu_get_config");
      setCfg(v);
    } catch {
      /* 忽略轮询失败 */
    }
  }, []);

  useEffect(() => {
    void (async () => {
      try {
        const v = await invoke<FeishuConfigView>("feishu_get_config");
        applyView(v, true);
      } catch (e) {
        setError(String(e));
      }
      await refreshAux();
    })();
    const timer = window.setInterval(() => {
      void refreshStatusOnly();
    }, 3000);
    return () => window.clearInterval(timer);
  }, [applyView, refreshAux, refreshStatusOnly]);

  const buildPayload = useCallback((): FeishuSaveInputPayload => {
    return {
      appId: appId.trim(),
      appSecret: appSecretInput.trim() || null,
      clearAppSecret: clearSecret,
      domain,
      enabled,
      allowAllUsersInDm,
      allowedUserOpenIds: textToIds(userIdsText),
      allowedChatIds: textToIds(chatIdsText),
    };
  }, [appId, appSecretInput, clearSecret, domain, enabled, allowAllUsersInDm, userIdsText, chatIdsText]);

  const save = async () => {
    setBusy("save");
    setError("");
    setNotice("");
    try {
      const v = await invoke<FeishuConfigView>("feishu_save_config", { input: buildPayload() });
      applyView(v, true);
      setNotice("配置已保存（密钥私有存储于 ~/.nezha/channels/feishu/config.json，权限 0600）。");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const saveAndConnect = async () => {
    setBusy("connect");
    setError("");
    setNotice("");
    try {
      await invoke("feishu_save_config", { input: { ...buildPayload(), enabled: true } });
      const v = await invoke<FeishuConfigView>("feishu_connect");
      applyView(v, true);
      setNotice("已保存并发起连接，正在后台建立长连接…");
      await refreshAux();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const disconnect = async () => {
    setBusy("disconnect");
    setError("");
    try {
      const v = await invoke<FeishuConfigView>("feishu_disconnect");
      applyView(v, true);
      setNotice("已断开长连接并关闭自动连接开关。分流 App 完全退出后飞书同样不会响应。");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const testConnection = async () => {
    setBusy("test");
    setError("");
    setTestResult(null);
    try {
      const res = await invoke<{ ok: boolean; message?: string; error?: string; stage?: string; tips?: string }>(
        "feishu_test_connection",
        {
          input: {
            ...buildPayload(),
            // 测试接口传 enabled 不影响测试本身
          },
        },
      );
      setTestResult(res);
    } catch (e) {
      setTestResult({ ok: false, error: String(e) });
    } finally {
      setBusy(null);
    }
  };

  const unbind = async (bindingKey: string) => {
    setBusy(`unbind:${bindingKey}`);
    try {
      const list = await invoke<FeishuBindingRecord[]>("feishu_unbind", { bindingKey });
      setBindings(Array.isArray(list) ? list : []);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const st = cfg?.status;

  return (
    <div className="au-set-wrap" data-testid="feishu-settings-panel">
      <div className="au-toolbar">
        <div className="au-set-info">
          <span className="au-title">飞书远程入口（WebSocket 长连接，无需公网 IP）</span>
          <span className="au-set-desc">与统一入口 ⌘K 同一套路由决策与前端执行队列；凭证仅存本机私有文件，不进日志</span>
        </div>
        {st && (
          <span className="au-pill" data-tone={stateTone(st.state)} data-testid="feishu-state-pill">
            {st.state === "connected" ? "已连接" : st.state === "connecting" ? "连接中" : st.state === "error" ? "异常" : st.state === "disabled" ? "已关闭" : "未连接"}
          </span>
        )}
      </div>

      <div className="au-notice" data-tone="info" data-testid="feishu-b5-notice">
        运行边界：仅在分流 App 运行期间响应（最小化/隐藏窗口也可接收执行，且不会抢占桌面屏幕、不清未读）；App 完全退出后暂停响应，不做离线守护。权限审批与提问确认始终回桌面处理。
      </div>

      {error && (
        <div className="au-notice" data-tone="error" role="alert">
          {error}
        </div>
      )}
      {notice && (
        <div className="au-notice" data-tone="info" role="status">
          <Check size={12} /> {notice}
        </div>
      )}

      <div className="au-set-group">
        <div className="au-set-group-title">自建应用凭证（仅支持企业自建应用）</div>
        <div className="au-set-row">
          <span className="au-set-name">开放平台域名</span>
          <div className="au-chips">
            <button type="button" className="au-chip" aria-pressed={domain === "https://open.feishu.cn"} onClick={() => setDomain("https://open.feishu.cn")}>
              飞书 open.feishu.cn
            </button>
            <button type="button" className="au-chip" aria-pressed={domain === "https://open.larksuite.com"} onClick={() => setDomain("https://open.larksuite.com")}>
              Lark open.larksuite.com
            </button>
          </div>
        </div>
        <div className="au-field">
          <label className="au-field-label" htmlFor="feishu-app-id">
            App ID
          </label>
          <input
            id="feishu-app-id"
            className="au-input"
            aria-label="飞书 App ID"
            placeholder="cli_xxxxxxxxxxxxxxxx"
            value={appId}
            onChange={(e) => setAppId(e.target.value)}
          />
        </div>
        <div className="au-field">
          <label className="au-field-label" htmlFor="feishu-app-secret">
            App Secret {cfg?.hasAppSecret ? `（已保存 ${cfg.appSecretMasked}，留空保持不变）` : ""}
          </label>
          <input
            id="feishu-app-secret"
            type="password"
            autoComplete="new-password"
            className="au-input"
            aria-label="飞书 App Secret"
            placeholder={cfg?.hasAppSecret ? `已保存 ${cfg.appSecretMasked}（输入新值可覆盖）` : "输入 App Secret"}
            value={appSecretInput}
            onChange={(e) => {
              setAppSecretInput(e.target.value);
              if (e.target.value) setClearSecret(false);
            }}
          />
          {cfg?.hasAppSecret && (
            <label className="au-muted">
              <input type="checkbox" checked={clearSecret} onChange={(e) => setClearSecret(e.target.checked)} /> 清空已保存的 App Secret
            </label>
          )}
        </div>

        <div className="au-set-row">
          <div className="au-set-info">
            <span className="au-set-name">开机随分流自动连接</span>
            <span className="au-set-desc">保存后 App 启动时若已启用且凭证齐全会自动建立长连接</span>
          </div>
          <button
            type="button"
            role="switch"
            aria-label="开机自动连接飞书"
            aria-checked={enabled}
            className="au-switch"
            data-checked={enabled ? "true" : "false"}
            onClick={() => setEnabled((v) => !v)}
          />
        </div>
      </div>

      <div className="au-set-group">
        <div className="au-set-group-title">安全白名单（默认 fail-closed：白名单为空时拒绝所有消息）</div>
        <div className="au-muted">
          不确定自己 open_id 时，开启连接后直接给机器人单聊发任意消息：白名单拦截回执里会显示你本人的完整 open_id，复制填到下面再保存即可。
        </div>
        <div className="au-field">
          <label className="au-field-label" htmlFor="feishu-user-ids">
            用户白名单（open_id，每行一个或用空格/逗号分隔）
          </label>
          <textarea
            id="feishu-user-ids"
            className="au-textarea"
            rows={3}
            aria-label="用户白名单 open_id"
            placeholder={"ou_xxxxxxxxxxxxxxxx\nou_yyyyyyyyyyyyyyyy"}
            value={userIdsText}
            onChange={(e) => setUserIdsText(e.target.value)}
          />
        </div>
        <div className="au-set-row">
          <div className="au-set-info">
            <span className="au-set-name">允许所有用户单聊机器人</span>
            <span className="au-set-desc">默认关闭；开启后单聊不查用户白名单，但群消息仍严格按用户白名单过滤</span>
          </div>
          <button
            type="button"
            role="switch"
            aria-label="允许所有用户单聊"
            aria-checked={allowAllUsersInDm}
            className="au-switch"
            data-checked={allowAllUsersInDm ? "true" : "false"}
            onClick={() => setAllowAllUsersInDm((v) => !v)}
          />
        </div>
        <div className="au-field">
          <label className="au-field-label" htmlFor="feishu-chat-ids">
            群白名单（chat_id，可选；非空时群消息还需命中群白名单）
          </label>
          <input
            id="feishu-chat-ids"
            className="au-input"
            aria-label="群白名单 chat_id"
            placeholder="oc_xxxxxxxx（留空表示不限制群号，仍要求发送者在用户白名单）"
            value={chatIdsText}
            onChange={(e) => setChatIdsText(e.target.value)}
          />
        </div>
      </div>

      <div className="au-chips">
        <button type="button" className="au-btn" disabled={busy !== null} onClick={() => void save()}>
          保存配置
        </button>
        <button type="button" className="au-btn au-btn-primary" disabled={busy !== null} onClick={() => void saveAndConnect()}>
          {busy === "connect" ? <Loader2 size={12} className="au-spin" /> : <PlugZap size={12} />}
          保存并连接
        </button>
        <button type="button" className="au-btn" disabled={busy !== null} onClick={() => void disconnect()}>
          <Plug size={12} />
          断开连接
        </button>
        <button type="button" className="au-btn" disabled={busy !== null} onClick={() => void testConnection()}>
          {busy === "test" ? <Loader2 size={12} className="au-spin" /> : null}
          测试凭证与连通性
        </button>
      </div>

      {testResult && (
        <div className="au-notice" data-tone={testResult.ok ? "info" : "error"} data-testid="feishu-test-result">
          <div>{testResult.ok ? testResult.message : testResult.error}</div>
          {testResult.tips && <div className="au-muted">{testResult.tips}</div>}
        </div>
      )}

      {st && (
        <div className="au-card" data-testid="feishu-status-card">
          <div className="au-card-title">
            连接状态详情
            <button type="button" className="au-icon-btn" aria-label="刷新飞书状态" onClick={() => void refreshStatusOnly()}>
              <RefreshCw size={12} />
            </button>
          </div>
          <div className="au-muted">
            {st.detail}
            {st.lastError ? ` · 最近错误：${st.lastError}` : ""}
          </div>
          <div className="au-muted">
            接收 {st.receivedCount} · 回执 {st.sentCount} · 幂等拦截 {st.dedupedCount} · 离线跳过 {st.skippedOfflineCount} · 重连 {st.reconnectCount} · 待回报 {st.inflightCount}
          </div>
        </div>
      )}

      <details className="au-details">
        <summary>飞书开发者后台首次配置清单（操作前必读）</summary>
        <div className="au-details-body">
          <ol className="au-muted">
            <li>登录飞书开放平台创建「企业自建应用」，在「应用能力」中添加「机器人」。</li>
            <li>在「权限管理」开通消息相关权限（获取与发送单聊/群组消息、接收消息相关权限，如 im:message 及机器人收发所需权限）。</li>
            <li>在「事件与回调 → 事件配置」添加事件「接收消息 im.message.receive_v1」。</li>
            <li>在「事件与回调 → 回调配置」添加「卡片回传交互 card.action.trigger」（新版回调；旧版卡片回传不支持长连接）。</li>
            <li>本机先点「保存并连接」让长连接上线 → 后台「订阅方式」选择「使用长连接接收事件」（官方要求长连接在线才能保存该模式）。</li>
            <li>「版本管理与发布」创建版本并提交发布（企业管理员审核通过后生效）。</li>
            <li>在飞书给机器人单聊发消息 → 复制白名单回执里的 open_id 填入上方白名单并保存。</li>
          </ol>
        </div>
      </details>

      <div className="au-set-group">
        <div className="au-set-group-title">
          会话绑定（单聊按 chat_id / 群按话题 thread_id / 无话题群按 chat+发送者隔离）
          <button type="button" className="au-icon-btn" aria-label="刷新飞书绑定与动态" onClick={() => void refreshAux()}>
            <RefreshCw size={12} />
          </button>
        </div>
        <div className="au-muted">机器人内指令：`/bind 关键词` 绑定、`/bind` 绑定最近目标、`/unbind` 解绑、`/help` 帮助、`/status` 状态。</div>
        {bindings.length === 0 ? (
          <div className="au-muted">暂无会话绑定。</div>
        ) : (
          bindings.map((b) => (
            <div key={b.bindingKey} className="au-list-row" data-testid={`feishu-binding-${b.bindingKey}`}>
              <div className="au-row-main">
                <div className="au-row-title">
                  {b.label}（任务 {b.taskId}）
                </div>
                <div className="au-row-sub">key: {b.bindingKey}</div>
              </div>
              <button type="button" className="au-btn au-btn-ghost" disabled={busy !== null} onClick={() => void unbind(b.bindingKey)}>
                <Trash2 size={11} />
                解绑
              </button>
            </div>
          ))
        )}
      </div>

      <div className="au-set-group">
        <div className="au-set-group-title">最近收发动态（本地内存，不落敏感内容）</div>
        {activities.length === 0 ? (
          <div className="au-muted">暂无动态。</div>
        ) : (
          activities.slice(0, 20).map((a, i) => (
            <div key={`${a.ts}-${i}`} className="au-list-row">
              <div className="au-row-main">
                <div className="au-row-sub">{a.summary}</div>
              </div>
              <span className="au-pill">{a.kind}</span>
            </div>
          ))
        )}
      </div>
    </div>
  );
}
