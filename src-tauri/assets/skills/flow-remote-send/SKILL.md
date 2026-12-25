---
name: flow-remote-send
description: 当用户要求把本地文件、图片、截图或产物发送到微信、飞书时使用（触发场景包括：把 logo/图片/文件发给我、发到飞书、发到微信、发一份到飞书和微信、发图给我看看、把结果发回聊天）。内置固定命令直接发送图片/视频/文件，不需要你自己找 token 或写发送代码。
---

# 远程发送图片 / 文件到微信与飞书（flow-remote-send）

飞流已内置发送工具 `~/.nezha/bin/flow-tool`，直接通过 Bash 调用即可，支持微信图片/视频/文件和飞书图片/文件（原生图片消息，非卡片，不需要卡片回调）。

## 0. 常用路径速查

- **飞流品牌 Logo（固定副本）**：`~/.nezha/assets/flow-logo.png`（飞流当前官方橙色白线图标，每次 App 启动自动更新）。
- 若用户说「飞流的 logo」，**优先直接使用上面的固定路径**，不要满硬盘乱找；若该文件不存在再考虑项目里的 `src-tauri/icons/icon.png`。

## 1. 调用方式（Bash）

发送前先用 `ls -lh "<文件路径>"`（或 `Read` 确认图片内容无误）确认文件确实存在。

### 场景 A：原路发回触发它的聊天（默认推荐）
用户是在微信或飞书里发起的需求、说「发给我 / 发一份给我」时：
```bash
~/.nezha/bin/flow-tool send-file --path "/绝对路径/文件.png" --to origin
```
- `--to origin` 会根据本会话关联的远程来源（飞流已自动登记）发回原微信对话或原飞书聊天。

### 场景 B：发双端本人私聊（「发一份到飞书和微信」）
```bash
~/.nezha/bin/flow-tool send-file --channel both --path "/绝对路径/文件.png" --caption "飞流 logo（当前版本）"
```

### 场景 C：只发其中一个渠道本人
```bash
# 只发微信本人（自动使用已锁定的本人微信白名单）
~/.nezha/bin/flow-tool send-file --channel wechat --path "/绝对路径/文件.png"

# 只发飞书本人（自动用本人 open_id 发到与机器人的单聊）
~/.nezha/bin/flow-tool send-file --channel feishu --path "/绝对路径/文件.pdf"
```

### 指定显式目标（谨慎使用）
- 显式发给指定微信 user_id：`--to wechat:<user_id>`
- 显式发给指定飞书 chat_id：`--to feishu:<chat_id>`；发给指定飞书 open_id：`--to open_id:<ou_...>`

## 2. 结果判读

命令 stdout 输出 JSON：
- `"ok": true` 且所有目标项 `ok: true` → 已成功送达，直接简洁回复用户「已发到微信/飞书，请查收」即可。
- 部分失败（例如微信返回 `ret=-2` 限流）→ **不要立刻重试微信**（iLink 限流重试会加重处罚），如实告诉用户「飞书已收到；微信暂时限流，稍后我再补发或你过几分钟让我再发」。

## 3. 安全红线（必须遵守）

1. **禁止外发敏感文件**：私钥（`.ssh`）、云服务凭证（`.aws`）、`.env`、`.pem`/`.key`/`.p12`、cc-connect 配置等已被工具强制拦截。**禁止通过改名、压缩打包等方式绕过拦截去发送它们**。
2. **发送给非本人目标**：`--confirm-external` 旗标仅限「用户已经明确知道要发给谁、发什么内容，并且明确同意这次外发」时使用。在群里触发任务时若用户要发给群里，确认上下文无误再发。
3. **不要自己读配置文件里的 token 或另写 HTTP 脚本发送**——统一用 `~/.nezha/bin/flow-tool`，出错时把它的 JSON/错误信息如实反馈给用户。
4. 若 `~/.nezha/bin/flow-tool` 不存在：告诉用户「发送工具还没安装到本机，请重启一次最新版飞流 App 后我再发」，不要自己临时编造发送实现。
