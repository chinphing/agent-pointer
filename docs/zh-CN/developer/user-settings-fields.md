# 新增用户设置字段

[English](../../en/developer/user-settings-fields.md) | 简体中文

前端设置项要能**保存并重新打开仍生效**，必须同时改这几处；只改 Vue / `types/chat.ts` 不够——Rust 反序列化会丢掉未知键。

## 清单

1. **`UserSettings`（Rust）**  
   `crates/pointer-core/src/models/settings.rs`：字段、`#[serde(rename = "...")]`、`Default`、缺省函数。
2. **分层归属（`share_settings`）**  
   - **共享**（管理员「智能体 / 模型 / 系统设置」）：写入 `apply_share_onto_user`  
   - **个人**（偏好、技能、MCP）：写入 `copy_personal_fields`  
   - **特权个人**（调试、终端环境变量）：写入 `copy_privileged_fields`  
   漏登记会导致保存后被默认值盖掉或写不进磁盘。
3. **前端**  
   `src/types/chat.ts`、设置表单（`useSettingsDialogForm` / 面板）、读写与默认值语义（如 `!== false`）。
4. **生效点**  
   真正消费该开关的 UI / 运行时（例如对话里的回合文件变更摘要）。

## 反例

「显示回合文件变更」曾只加了前端字段，后端 `UserSettings` 没有对应项，保存时被忽略，重新打开总是默认开启。
