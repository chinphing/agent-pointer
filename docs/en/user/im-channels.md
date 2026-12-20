# IM channels

English | [简体中文](../../zh-CN/user/im-channels.md)

Connect Feishu, DingTalk, WeCom and WeChat under **Settings → IM channels** to talk to Pointer inside IM.

## Per-user isolation and switch

> This section applies to multi-user Web / standalone deployments. The desktop client is a single-user local admin and does not show the **Allow ordinary users to use IM** switch; it also has no inbound Webhook route, so **Advanced (Webhook fallback)** and **Public base URL** are hidden there.

- Each Pointer user sees and manages only their own IM channel configuration, credentials, pairing approvals and delivery targets; administrators cannot see other users' channel configurations either.
- Ordinary users cannot see IM channel settings by default. An administrator can enable **Allow ordinary users to use IM** (tick **Allow ordinary users**) under **Settings → IM channels → Shared settings**; once enabled, ordinary users can configure their own channels. When disabled, ordinary users' channel API calls are rejected.
- **Public base URL** is a deployment-wide setting visible only to admins; ordinary users do not see the input.
- Colleagues in the same enterprise keep using the same bot: direct messages isolate conversations by sender, and whether group chats share a conversation is controlled by `dynamicAgents.groupEnabled`.

## Recommended: long connections

| Platform | Mode | Description |
|------|------|------|
| Feishu | WSS long connection | Supports **one-click creation by QR scan** of an app |
| DingTalk | Stream long connection | Supports **one-click creation by QR scan** of a bot |
| WeCom | Bot WSS | Must be configured in the enterprise admin console |
| WeChat | iLink long polling | Configure per the platform's guide |

After enabling a channel, the long connection is established only when you click **Connect** (or automatically when the QR flow finishes); **a public IP is usually not required**.

The configuration is not reconnected automatically after saving; after changing credentials or the enabled state you must click Connect again.

## Webhook mode (fallback)

If a platform requires an HTTP callback:

1. A publicly reachable `pointer-server`, or in development expose the port with ngrok
2. Fill in **publicBaseUrl** in settings
3. Put the generated Webhook URL into the platform's admin console

## Pairing and security

- **dmPolicy**: controls who may send direct messages to the bot (`pairing` / `open` / `allowlist` / `disabled`)
- **pairing** (default): while a channel is inactive, the first direct-message sender receives a pairing code and an approval prompt appears for that channel's owner; once the owner approves the code in settings, the whole channel becomes active and colleagues can use direct messages/groups without pairing
- **allowlist**: only IDs in `allowFrom` are allowed; channel activation does not bypass `allowFrom`
- **open** allows all; **disabled** rejects all
- Group messages never trigger pairing before activation and are dropped
- Only the channel owner can approve; administrators do not approve or view other users' channels
- The prompt appears only while a pairing request is pending; with nothing pending it does not keep polling the API

For per-platform step-by-step configuration, event subscription order, log keywords and troubleshooting see the full guide **[`../../developer/channel-integration.md`](../developer/channel-integration.md)**.
