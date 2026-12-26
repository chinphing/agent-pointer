# local 档位去沙箱与技能目录统一

> 状态：方案，待评审
> 关联：[environment-sandbox.md](environment-sandbox.md)（§3.4 账号与执行环境）、[user-directory-isolation-plan.md](user-directory-isolation-plan.md)
> 范围：`crates/pointer-core/src/env/`（local 与挂载表）、`skills/`（发现与桶形态）、提示词资产
> 不在范围：容器镜像、envd 协议、企业技能下发协议、设置页外观

## 1. 结论

两件事一起做：

1. **local 档位不再施加进程级沙箱**（去掉 bwrap / `sandbox-exec`），exec 直接跑在宿主上，权限等同桌面端。
2. **技能目录三端同构**：`{home}/.pointer/skills/{user,system,org}`，`system` / `org` 是指向共享缓存的**整目录软链**；容器侧由 overlay 挂载覆盖同一路径。

改完后，提示词与技能里只需写一个字符串：

```
~/.pointer/skills/user/<技能名>/
~/.pointer/skills/system/<技能名>/
~/.pointer/skills/org/<技能名>/
```

三端各自解析到自己的 `{home}`，**字符串相同，内容各自正确**。

## 2. 为什么 local 去沙箱

### 2.1 现状

| 档位 | 进程隔离 | 文件工具可见范围 |
|---|---|---|
| 桌面 App | 无 | 恒等映射（整机） |
| web local | bwrap / `sandbox-exec` | 用户树 home + data + workspace |
| 容器 | 容器 | 挂载表 |

local 的沙箱是为多用户隔离加的，但带来一串只在 local 才有的复杂度：

- 两套平台实现（`confine_argv` 的 bwrap 分支、`macos_profile` 的 SBPL）
- 共享技能根要单独绑定，且与「桶是软链还是空目录」耦合
- 挂载点形态下终端看不到共享技能内容，而文件工具通过 PathMap 能看到——同一路径两个工具结果不同

### 2.2 决策

`environment-sandbox.md` §3.4 的原始设计就是「admin 解析为 local，该会话绑 `LocalEnv`，权限等同桌面端」；同节末尾也写明「在 local 档位下不施加宿主侧拒绝，是设计选择而非遗漏」。本次改动是回到这个设计。

**前提条件（写进部署文档）**：local 档位只服务可信用户（当前 `admin_tier = local`，普通员工走容器）。一旦把 local 开放给普通用户，下表列出的隔离能力全部失效。

### 2.3 代价

| 失去的能力 | 影响 |
|---|---|
| 终端文件系统隔离 | local 会话的终端可读写整机 |
| 非 admin 对 system / org 的只读 | 失效（本就只有沙箱在拦） |
| macOS Seatbelt 策略（网络等） | 失效 |

这些代价由「谁能用 local」这一层承担。

## 3. 桶形态：整目录软链

### 3.1 为什么软链是安全的

`{home}/.pointer/skills/system -> {app_data}/skills` 这种整目录软链，在两个方向上都不会出问题：

**桌面（真实家目录）**：容器挂的是 `{app_data}/users/<user_key>/home`，与真实家目录是两棵树，桌面软链永远进不了容器。

**同一棵用户树从 local 切到容器**：切换时 `ensure_real_skill_mount_point` 会把软链换成实体目录：

```rust
if meta.file_type().is_symlink() {
    log::info!("user layout: replace skills symlink {} with real dir (docker mount point)");
    std::fs::remove_file(bucket)?;
}
std::fs::create_dir_all(bucket)?;
```

所以不存在「在软链上 bind mount」的未定义行为，这条路径已经在代码里处理好了。

### 3.2 形态按用户档位判定，不按部署

现在的判定是部署全局的：

```rust
pub fn host_view_skill_bucket_mode() -> SkillBucketMode {
    if server_config::sandbox_tier_configured() { MountPoint } else { Symlink }
}
```

配了沙箱档位的部署里，admin 走 local，但桶仍被建成实体空目录 → 去掉沙箱后，终端看不到 system / org 的内容（文件工具靠 PathMap overlay 看得到）。**这是当前不一致的真源头。**

改为按该用户**实际档位**判定：

| 该用户档位 | 桶形态 | 结果 |
|---|---|---|
| local | 软链 | 终端与文件工具都直接可解析 |
| 容器 | 实体目录（overlay 填充） | 容器内可见；宿主侧为空目录但无人在宿主读它 |

档位来源用 `ProviderConfig::resolve(session_user_id)`（已存在，返回该用户实际生效的档位）。

### 3.3 三端对照

| | 桌面 App | web local | 容器 |
|---|---|---|---|
| `{home}` | 真实家目录 | `{app_data}/users/<user_key>/home` | `/home/pointer` |
| 桶路径 | `~/.pointer/skills/` | 同 | `/home/pointer/.pointer/skills/` |
| `user/` | 实体目录 | 实体目录 | home 挂载带入 |
| `system/`、`org/` | 软链 → 共享缓存 | 软链 → 共享缓存 | overlay 挂载覆盖 |
| 进程隔离 | 无 | **无**（本次改动） | 容器 |
| 文件工具可见范围 | 整机 | 用户树 | 挂载表 |

## 4. 代码改动

### 4.1 删除

| 位置 | 内容 |
|---|---|
| `env/local.rs` | `confine_argv` 的 bwrap 分支、`macos_profile` / `macos_profile_with_roots`、`push_shared_skill_binds` 及其用例 |
| `env/local.rs` | `shared_skill_roots_writable` 字段（只服务沙箱的读写段判定） |
| `env/mounts.rs` | `skill_overlays_writable_for`（同上；容器侧的 `overlays_writable` 参数保留） |

`Mount::read_only` 保留：容器仍用它生成 `-v ...:ro`。

### 4.2 保留

| 位置 | 为什么 |
|---|---|
| `allow_shared_skill_roots` | 软链解析后落到 `{app_data}/skills`，不在 home 下；PathMap 需要把它加进可见根，否则 `file_*` 拒绝 |
| `PathMap` 白名单 | 文件工具仍限制在 home / data / workspace；终端不再受限是接受的结果 |
| `org_sync` 物化 | 容器档位与 web 仍需把企业包物化到用户树 |
| `ensure_real_skill_mount_point` | 档位切换时把软链换成实体目录 |

### 4.3 新增 / 修改

| 位置 | 内容 |
|---|---|
| `env/mod.rs` 或 `user_data_paths.rs` | `skill_bucket_mode_for_user(session_user_id)`：按 `ProviderConfig::resolve(uid)` 判 local / 容器，替换 `host_view_skill_bucket_mode()` 的全部调用点 |
| `skills/external.rs` | `skills_dir` 去掉 `is_host_passthrough` 分支，统一返回 `{home}/.pointer/skills/user`；`skill_roots` 去掉「桶都不存在才认扁平」的回落 |
| 客户端启动 | 对真实家目录建三桶（`user/` 实体，`system` / `org` 软链到共享缓存），复用 `skills::shared_link` |
| 提示词 | 约 10 处 `~/.pointer/skills/` → `~/.pointer/skills/user/` |

### 4.4 `host_view_skill_bucket_mode` 的去向

改为 `skill_bucket_mode_for_user(uid)` 后，全局版本没有调用点即可删除。调用点全部有 `session_user_id` 在手（`SessionEnv::open_local`、`settings_user_env`、`UserTree::open`），不需要新参数穿透。

## 5. 平台差异

方案依赖「整目录软链」，这是唯一有平台差异的机制。

| 维度 | Linux | macOS | Windows |
|---|---|---|---|
| 目录软链权限 | 无限制 | 无限制 | **需开发者模式或管理员**（`symlink_dir`） |
| 建链失败的兜底 | — | — | 复制（`ensure_user_layout` 已有）/ junction |
| 文件名大小写 | 敏感 | 默认不敏感（APFS） | 不敏感 |
| 路径长度 | 无限制 | 1024 | 260（除非启用长路径） |
| 容器档位 | 原生 docker | Docker Desktop | WSL2 |
| 去沙箱的影响 | 删 bwrap 分支 | 删 `sandbox-exec` | 本来就没有，无变化 |

### 5.1 逐项处理

**① Windows 建链失败**

`ensure_shared_bucket_symlink` 返回 Err 后，`ensure_user_layout` 已有兜底：`system` 走复制，`org` 落空目录并依赖 PathMap overlay。

| 桶 | 兜底结果 | 终端可见 | 文件工具可见 |
|---|---|---|---|
| `system` | 复制真实文件 | ✅ | ✅ |
| `org` | 空目录 | ❌ | ✅ |

**结论**：Windows 上 `org` 桶在终端里不可见。桌面场景没有企业技能，不受影响；Windows 服务端部署需在文档里写明。

不建议改用 junction：`symlink_metadata().file_type().is_symlink()` 对 junction 返回 false，会让 `ensure_shared_bucket_symlink` 把它当成普通目录走「替换」分支，反而更脆弱。

**② `ensure_real_skill_mount_point` 删软链用错了 API**

```rust
std::fs::remove_file(bucket)   // Windows 上删目录软链会失败，要用 remove_dir
```

档位从 local 切到容器时这条路径会走。Linux/macOS 无碍，Windows 需要按平台分支。这是既有代码的潜在问题，本次一并修。

**③ 大小写不敏感**

两个只差大小写的技能名在 macOS / Windows 上会撞成同一个目录。导入时应拒绝或改名，不能依赖文件系统报错。

**④ `compact_skill_location` 的 `\\?\` 前缀**

Windows 的 `canonicalize` 返回 `\\?\C:\...`，与 `home_root()` 的前缀比对可能失败，导致提示词里出现完整宿主路径而不是 `~/...`。属既有问题，不在本次范围，但要记一笔。

**⑤ 终端语法差异**

文档和提示词里用 `ls` 举例，在 Windows 上终端是 PowerShell（`ls` 是 `Get-ChildItem` 的别名，可用）。涉及技能脚本时按平台判断，不要假设 POSIX shell。

**⑥ Docker Desktop 留下的 `deny delete` ACL**

树曾被当作容器挂载点后，Docker Desktop 会给 `skills/system`、`skills/org` 加上 `user:<uid> deny delete` ACL。此时 `rename` / `remove_dir_all` 都会失败（`os error 13`），`ensure_shared_bucket_symlink` 退回「复制」兜底，桶保持实体目录——功能不受影响，只是没变成软链。

实测（本机）：切换档位后日志出现

```
skills link: replace directory … with symlink to …
user layout: system skills symlink failed (… Permission denied (os error 13)); falling back to copy when possible
```

清理方式：`chmod -N <桶路径>` 后再触发一次重载即可转成软链。是否要在切换前自动清 ACL 待定——属于 Docker Desktop 特有行为，Linux 原生 docker 不复现。

## 6. 风险

| # | 风险 | 处理 |
|---|---|---|
| 1 | **Windows 建不了目录软链**（`symlink_dir` 需开发者模式或管理员） | 已有复制兜底：`system` 复制、`org` 空目录；失败打 warn，技能仍可发现。不用 junction（见 §5.1①） |
| 2 | 共享缓存变更后软链未刷新 | 建桶与技能重载同一时刻；用例覆盖新增 / 删除 |
| 3 | 软链目标被 PathMap 拒绝 | 保留 `allow_shared_skill_roots`；用例断言 `file_read` 能读到 `system/<名>/SKILL.md` |
| 4 | local 无隔离被误用于普通用户 | 部署文档写明前提；`admin_tier` 默认 local，普通用户必须走容器。平台模式下连接器目录加 `.local-owner` 占用标记，第二个账号访问会被拒绝并提示改档位 |
| 5 | 客户端与 web 共用真实家目录（桌面多账号） | 接受：客户端定位为单用户私人环境，不做账号隔离 |
| 6 | 存量扁平技能不再被发现 | 不写迁移代码，提供一次性命令，见 §7 |
| 7 | 按用户判定档位依赖配置解析，配错时可能落错形态 | `ProviderConfig::resolve` 已有启动校验（`validate_deployment`），形态判定只读结果 |
| 8 | Windows 上 `remove_file` 删目录软链失败 | 按平台分支改用 `remove_dir`，见 §5.1② |
| 9 | macOS / Windows 大小写不敏感导致技能名撞车 | 导入时拒绝只差大小写的重名，见 §5.1③ |

## 7. 存量数据处理

不做自动迁移。客户端首次启动建桶后，桶根的扁平技能不再进入发现链。需要时手工执行：

```bash
mkdir -p ~/.pointer/skills/user
for d in ~/.pointer/skills/*/; do
  n=$(basename "$d")
  case "$n" in user|org|system) continue;; esac
  mv "$d" ~/.pointer/skills/user/
done
```

执行前 `ls ~/.pointer/skills` 确认；执行后技能列表应恢复。

## 8. 验证

| 项 | 方法 |
|---|---|
| 三端路径字符串一致 | 桌面、web local、容器各跑 `ls -l ~/.pointer/skills`，结构相同 |
| 技能可读 | `skill_read` 各读一个 `system` 技能和一个 `user` 技能，三端各一次 |
| 文件工具与终端一致 | 同一路径分别用 `file_list` 和 `ls` 查 `~/.pointer/skills/system`，条目相同 |
| local 无沙箱 | `terminal` 里 `cat /etc/hostname` 成功（证明无 confine） |
| 档位切换安全 | local 用户树切成容器档位，桶被替换为实体目录且容器内可见系统技能 |
| 单测 | `cargo test -p pointer-core --lib`，基线不倒退 |

## 9. 不做的事

- 不统一绝对路径（macOS / Windows 无 mount namespace，做不到）
- 不改容器镜像与 envd 协议
- 不为桌面做多账号隔离
- 不重命名 `SKILL_DIR`（当前指 org 桶）——留给后续单独决策
- 不引入「条目软链」式的软链农场：整目录软链足够，且档位切换已有兜底
