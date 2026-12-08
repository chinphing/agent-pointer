//! 容器创建前的挂载属主修正：把**可写**挂载的宿主目录对齐到容器内用户。
//!
//! 事故现场（Linux 服务器）：服务端以 root 运行，`users/<uid>/{home,data}` 是
//! `root:root 755`；镜像声明 `USER=pointer`（uid 1000），容器里
//! `mkdir /home/pointer/.config` 直接 Permission denied，entrypoint 的 `set -e`
//! 让容器 exit 1，envd 起不来，每次 warm 都等满 30 秒。
//!
//! 这里只做一件事，且只在**容器创建前**跑：把可写挂载的属主/权限对齐到容器内用户。
//!
//! - **幂等且便宜**：先看元数据，已经能写就一个系统调用都不多做（只有 `stat`）；
//!   真正写盘的 `lchown` / `chmod` 只发生在确实写不了的 entry 上。
//! - **非 root 可降级**：`lchown` 报 EPERM 就退回 `chmod a+rwX`；连 chmod 都不行
//!   （不是自己的文件）就记日志跳过——绝不阻断容器创建。
//! - **只碰可写挂载**：`:ro` 的 skills / envd 二进制由调用方过滤（[`writable_mounts`]）。
//!
//! 平台：只有 Linux 宿主调用（见 `docker::ensure_writable_mounts`）。Docker Desktop
//! 的宿主 uid 与容器 uid 不是一一对应的，对它 `chmod a+rwX` 只会把用户自己的文件
//! 变成全局可写，所以非 Linux 一律跳过。

use std::collections::VecDeque;
use std::fs::Metadata;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::pathmap::Mount;

/// 一次修正最多扫多少个 entry。
///
/// 正常用户树远小于这个数。超限就只修扫到的部分并告警——容器创建不能因为一个
/// 巨大的 `node_modules` 无限期挂住；广度优先保证「浅层目录」（真正挡住容器的那些）
/// 先被扫到。
const MAX_ENTRIES: usize = 20_000;

/// 容器内运行用户（镜像 `USER` 解析出来的 uid/gid）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContainerUser {
    pub uid: u32,
    pub gid: u32,
}

/// `docker image inspect --format '{{.Config.User}}'` 的结果分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ImageUser {
    /// 容器以 root 运行：宿主 root 建的目录本来就能写，不用修。
    Root,
    /// `uid:gid` 都写死成数字，直接可用，不必进镜像查。
    Numeric { uid: u32, gid: u32 },
    /// 用户名（或只写了 uid）：得进镜像跑一次 `id` 才知道 gid。
    Lookup(String),
}

/// 解析镜像的 `USER` 字段。
///
/// 形态：`""`（默认 root）/ `root` / `0` / `0:0` / `1000` / `1000:1000` /
/// `pointer` / `pointer:pointer`。只有 `uid:gid` 全数字时能免掉一次 `docker run`。
pub(crate) fn parse_image_user(raw: &str) -> ImageUser {
    let raw = raw.trim();
    let (user, group) = match raw.split_once(':') {
        Some((user, group)) => (user.trim(), Some(group.trim())),
        None => (raw, None),
    };
    if user.is_empty() || user == "0" || user.eq_ignore_ascii_case("root") {
        return ImageUser::Root;
    }
    if let Ok(uid) = user.parse::<u32>() {
        if let Some(gid) = group.and_then(|group| group.parse::<u32>().ok()) {
            return ImageUser::Numeric { uid, gid };
        }
        // 只写了 uid：主组得进镜像问（不在 /etc/passwd 里时是 0）。
        return ImageUser::Lookup(user.to_string());
    }
    ImageUser::Lookup(user.to_string())
}

/// 解析 `id` 的输出：`uid=1000(pointer) gid=1000(pointer) groups=...`。
pub(crate) fn parse_id_output(raw: &str) -> Option<ContainerUser> {
    Some(ContainerUser {
        uid: id_field(raw, "uid=")?,
        gid: id_field(raw, "gid=")?,
    })
}

fn id_field(raw: &str, key: &str) -> Option<u32> {
    let rest = &raw[raw.find(key)? + key.len()..];
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// 一次修正的统计（也给日志用）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FixOutcome {
    /// 扫过的 entry 数（含根目录）。
    pub visited: usize,
    /// 改了属主的 entry 数。
    pub chowned: usize,
    /// 放宽了权限位的 entry 数。
    pub chmodded: usize,
    /// 读元数据 / 改权限失败的 entry 数。
    pub failed: usize,
    /// 是否因为 [`MAX_ENTRIES`] 提前收工。
    pub capped: bool,
}

impl FixOutcome {
    pub(crate) fn changed(&self) -> bool {
        self.chowned > 0 || self.chmodded > 0
    }
}

/// 需要修正属主的挂载：**只有可写挂载**。
///
/// `:ro`（`skills/system`、`skills/org`、envd 二进制）一律不碰——只读挂载的宿主目录
/// 归谁所有都不影响容器，改了反而会动到别人的技能树。
pub(crate) fn writable_mounts(mounts: &[Mount]) -> Vec<&Path> {
    mounts
        .iter()
        .filter(|mount| !mount.read_only)
        .map(|mount| mount.host.as_path())
        .collect()
}

/// 把 `root` 下所有对容器内用户不可写的 entry 修正为可写。
///
/// 幂等：已经是 `user` 可写的 entry 只读元数据，不做任何写操作。
/// 失败只进 [`FixOutcome::failed`]，由调用方决定怎么记日志——这里不阻断任何流程。
pub(crate) fn ensure_writable_tree(root: &Path, user: ContainerUser) -> FixOutcome {
    let mut outcome = FixOutcome::default();
    if user.uid == 0 {
        // root 容器：宿主 root 建的 755 目录它自己就能写。
        return outcome;
    }
    if let Err(err) = ensure_mount_root(root) {
        outcome.failed += 1;
        log::debug!("mount-perms: 挂载源 {} 不可用：{err}", root.display());
        return outcome;
    }

    // 先修根：`mounts.rs` 建的 home/data 就是服务端（root）建的，属主不对的第一现场。
    match std::fs::symlink_metadata(root) {
        Ok(meta) => {
            outcome.visited += 1;
            fix_one(root, &meta, user, &mut outcome);
        }
        Err(err) => {
            outcome.failed += 1;
            log::debug!("mount-perms: 读 {} 元数据失败：{err}", root.display());
        }
    }

    // 广度优先：浅层目录先扫到，命中上限时被截掉的是深层（多半是缓存）而不是
    // `~/.pointer/workspaces` 这种真正挡住容器的目录。
    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    queue.push_back(root.to_path_buf());
    'walk: while let Some(dir) = queue.pop_front() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                outcome.failed += 1;
                log::debug!("mount-perms: 遍历 {} 失败：{err}", dir.display());
                continue;
            }
        };
        for entry in entries {
            if outcome.visited >= MAX_ENTRIES {
                outcome.capped = true;
                break 'walk;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    outcome.failed += 1;
                    log::debug!("mount-perms: 读 {} 目录项失败：{err}", dir.display());
                    continue;
                }
            };
            outcome.visited += 1;
            let path = entry.path();
            // `DirEntry::metadata()` 不解符号链接（等价 lstat），正是我们要的：
            // 链接目标的权限归它自己的挂载点管，不在这里越界处理。
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(err) => {
                    outcome.failed += 1;
                    log::debug!("mount-perms: 读 {} 元数据失败：{err}", path.display());
                    continue;
                }
            };
            fix_one(&path, &meta, user, &mut outcome);
            if meta.is_dir() {
                queue.push_back(path);
            }
        }
    }

    if outcome.capped {
        log::warn!(
            "mount-perms: {} 超过 {MAX_ENTRIES} 个 entry，只修正了已扫到的部分",
            root.display()
        );
    }
    outcome
}

/// 容器内用户对这个 entry 是否已经能写（能写就什么都不做）。
///
/// `meta` 必须是 **lstat** 口径（`symlink_metadata` / `DirEntry::metadata`）：
/// 符号链接的权限位是内核固定的，跟着链接走会误判到树外。
pub(crate) fn container_user_can_write(meta: &Metadata, user: ContainerUser) -> bool {
    writable_by(
        meta.uid(),
        meta.gid(),
        meta.mode(),
        meta.file_type().is_dir(),
        user,
    )
}

/// 按「属主 → 属组 → 其他」的优先级判断写权限。
///
/// 只看写位（目录还要 x，进不去就建不了文件）。读权限不在修正范围内：容器要写
/// 的是自己的 home（数据根在其中的 `.pointer`）。
fn writable_by(uid: u32, gid: u32, mode: u32, is_dir: bool, user: ContainerUser) -> bool {
    if user.uid == 0 {
        return true;
    }
    let need = if is_dir { 0o300 } else { 0o200 };
    let mode = mode & 0o777;
    if uid == user.uid {
        mode & need == need
    } else if gid == user.gid {
        mode & (need >> 3) == (need >> 3)
    } else {
        mode & (need >> 6) == (need >> 6)
    }
}

fn fix_one(path: &Path, meta: &Metadata, user: ContainerUser, outcome: &mut FixOutcome) {
    if container_user_can_write(meta, user) {
        return;
    }
    match apply_fix(path, meta, user) {
        Ok(applied) => {
            outcome.chowned += usize::from(applied.chowned);
            outcome.chmodded += usize::from(applied.chmodded);
        }
        Err(err) => {
            outcome.failed += 1;
            log::debug!("mount-perms: 修正 {} 失败：{err}", path.display());
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Applied {
    chowned: bool,
    chmodded: bool,
}

/// 修一个 entry：先 `lchown`（最彻底），EPERM 就退回 `chmod a+rwX`。
///
/// 两步都按**结果**判断，不按「以为改了」判断：`lchown` 成功但权限位本来就没有
/// 写位（例如 0o500 的目录）时还要再 chmod 一次。
fn apply_fix(path: &Path, meta: &Metadata, user: ContainerUser) -> io::Result<Applied> {
    let mut applied = Applied::default();
    let mut uid = meta.uid();
    let mut gid = meta.gid();
    if uid != user.uid || gid != user.gid {
        match std::os::unix::fs::lchown(path, Some(user.uid), Some(user.gid)) {
            Ok(()) => {
                applied.chowned = true;
                uid = user.uid;
                gid = user.gid;
            }
            // 非 root：改不了属主，降级到权限位（下一步）。
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {}
            Err(err) => return Err(err),
        }
    }

    if meta.file_type().is_symlink() {
        // 符号链接的权限位由内核固定（Linux 恒为 777），而且 `chmod` 会跟到链接
        // 目标——可能出树。属主修过就够了。
        return Ok(applied);
    }

    if !writable_by(uid, gid, meta.mode(), meta.file_type().is_dir(), user) {
        let mut mode = meta.mode() & 0o777;
        mode |= 0o666; // a+rw
        if meta.file_type().is_dir() {
            mode |= 0o111; // a+x（目录没有 x 就进不去；普通文件不需要）
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
        applied.chmodded = true;
    }
    Ok(applied)
}

/// 挂载源不存在就先建出来。
///
/// 不建的话 `docker run` 会以 root 建一个 755 目录，正好是我们要避免的形态
/// （容器内用户写不了），所以这一步不能省。
fn ensure_mount_root(root: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(root) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(root)?;
            log::info!("mount-perms: 挂载源 {} 不存在，已创建", root.display());
            Ok(())
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner_of(path: &Path) -> ContainerUser {
        let meta = std::fs::symlink_metadata(path).unwrap();
        ContainerUser {
            uid: meta.uid(),
            gid: meta.gid(),
        }
    }

    fn mode_of(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn image_user_is_classified() {
        assert_eq!(parse_image_user(""), ImageUser::Root);
        assert_eq!(parse_image_user("  "), ImageUser::Root);
        assert_eq!(parse_image_user("root"), ImageUser::Root);
        assert_eq!(parse_image_user("0:0"), ImageUser::Root);
        assert_eq!(
            parse_image_user("1000:1000"),
            ImageUser::Numeric {
                uid: 1000,
                gid: 1000
            }
        );
        // 只写 uid / 写用户名：gid 得进镜像查。
        assert_eq!(parse_image_user("1000"), ImageUser::Lookup("1000".into()));
        assert_eq!(
            parse_image_user("pointer"),
            ImageUser::Lookup("pointer".into())
        );
        assert_eq!(
            parse_image_user("pointer:pointer"),
            ImageUser::Lookup("pointer".into())
        );
    }

    #[test]
    fn id_output_is_parsed() {
        assert_eq!(
            parse_id_output("uid=1000(pointer) gid=1000(pointer) groups=1000(pointer),27(sudo)"),
            Some(ContainerUser {
                uid: 1000,
                gid: 1000
            })
        );
        assert_eq!(
            parse_id_output("uid=0(root) gid=0(root) groups=0(root)\n"),
            Some(ContainerUser { uid: 0, gid: 0 })
        );
        assert_eq!(parse_id_output("id: 'pointer': no such user"), None);
        assert_eq!(parse_id_output(""), None);
    }

    #[test]
    fn write_check_follows_owner_then_group_then_other() {
        let user = ContainerUser {
            uid: 1000,
            gid: 1000,
        };
        // 属主对：rw + x（目录）
        assert!(writable_by(1000, 1000, 0o700, true, user));
        // 属主对但没有写位
        assert!(!writable_by(1000, 1000, 0o500, true, user));
        // 普通文件不需要 x
        assert!(writable_by(1000, 1000, 0o600, false, user));
        assert!(!writable_by(1000, 1000, 0o400, false, user));
        // root:root 755 —— 事故现场的形态，容器用户写不了
        assert!(!writable_by(0, 0, 0o755, true, user));
        // 其他位给了 rw + x
        assert!(writable_by(0, 0, 0o757, true, user));
        // 属组命中（组位 rw + x）
        assert!(writable_by(5, 1000, 0o770, true, user));
        assert!(!writable_by(5, 1000, 0o700, true, user));
        // 谁都不命中
        assert!(!writable_by(5, 5, 0o770, true, user));
        // root 容器：怎么写都行
        assert!(writable_by(
            0,
            0,
            0o500,
            true,
            ContainerUser { uid: 0, gid: 0 }
        ));
    }

    #[test]
    fn read_only_mounts_are_never_touched() {
        let mounts = vec![
            Mount::new("/host/home", "/home/pointer", false),
            Mount::new("/host/data", "/home/pointer/.pointer", false),
            Mount::new("/host/skills", "/home/pointer/.pointer/skills/system", true),
            Mount::new("/host/envd", "/usr/local/bin/pointer-envd", true),
        ];
        let writable: Vec<_> = writable_mounts(&mounts)
            .into_iter()
            .map(Path::to_path_buf)
            .collect();
        assert_eq!(
            writable,
            vec![PathBuf::from("/host/home"), PathBuf::from("/host/data")]
        );
    }

    /// 幂等：已经能写的树一个 chown/chmod 都不做，只读元数据。
    #[test]
    fn already_writable_tree_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("c.txt"), "x").unwrap();
        let user = owner_of(dir.path());
        let before = mode_of(&nested);

        let outcome = ensure_writable_tree(dir.path(), user);
        assert_eq!(outcome.chowned, 0, "{outcome:?}");
        assert_eq!(outcome.chmodded, 0, "{outcome:?}");
        assert_eq!(outcome.failed, 0, "{outcome:?}");
        assert!(outcome.visited >= 4, "应该扫到根 + a + b + c: {outcome:?}");
        assert_eq!(mode_of(&nested), before);
    }

    /// 属主对、但权限位没写位（0o500）：只放宽权限位。
    #[test]
    fn owner_without_write_bit_gets_mode_fix() {
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let user = owner_of(dir.path());

        let outcome = ensure_writable_tree(dir.path(), user);
        assert_eq!(outcome.failed, 0, "{outcome:?}");
        assert!(outcome.chmodded >= 1, "{outcome:?}");
        assert!(container_user_can_write(
            &std::fs::symlink_metadata(&locked).unwrap(),
            user
        ));
        assert_eq!(mode_of(&locked), 0o777);
    }

    /// 属主不是我们（且多半不是 root）：chown 会 EPERM，必须降级成 chmod 而不是失败。
    /// 以 root 跑测试时 chown 成功也算通过——判定标准是「修完能写」。
    #[test]
    fn foreign_owner_falls_back_to_mode_fix() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("foreign");
        std::fs::create_dir(&target).unwrap();
        let user = ContainerUser {
            uid: 4242,
            gid: 4242,
        };

        let outcome = ensure_writable_tree(dir.path(), user);
        assert_eq!(outcome.failed, 0, "{outcome:?}");
        assert!(outcome.changed(), "{outcome:?}");
        assert!(
            container_user_can_write(&std::fs::symlink_metadata(&target).unwrap(), user),
            "修完必须对容器用户可写: mode={:o}",
            mode_of(&target)
        );
    }

    /// 深层目录也要修到（`~/.pointer/workspaces/default` 这类漂移）。
    #[test]
    fn nested_locked_dirs_are_fixed() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("workspaces/default/project");
        std::fs::create_dir_all(&deep).unwrap();
        for path in [
            dir.path().join("workspaces"),
            dir.path().join("workspaces/default"),
        ] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
        let user = owner_of(dir.path());

        let outcome = ensure_writable_tree(dir.path(), user);
        assert_eq!(outcome.failed, 0, "{outcome:?}");
        assert!(outcome.chmodded >= 2, "{outcome:?}");
        for path in [
            dir.path().join("workspaces"),
            dir.path().join("workspaces/default"),
            deep,
        ] {
            assert!(
                container_user_can_write(&std::fs::symlink_metadata(&path).unwrap(), user),
                "{} 仍不可写",
                path.display()
            );
        }
    }

    /// 挂载源不存在：先建出来，别留给 `docker run` 以 root 建。
    #[test]
    fn missing_mount_root_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("users/u1/data");
        let user = owner_of(dir.path());

        let outcome = ensure_writable_tree(&missing, user);
        assert_eq!(outcome.failed, 0, "{outcome:?}");
        assert!(missing.is_dir(), "挂载源应该被创建");
        assert!(container_user_can_write(
            &std::fs::symlink_metadata(&missing).unwrap(),
            user
        ));
    }

    /// root 容器什么都不用修。
    #[test]
    fn root_container_needs_no_fix() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = ensure_writable_tree(dir.path(), ContainerUser { uid: 0, gid: 0 });
        assert_eq!(outcome, FixOutcome::default());
    }
}
