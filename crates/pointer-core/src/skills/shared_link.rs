//! Shared system/org skill buckets as directory links.
//!
//! Docker overlays `{app_data}/skills` and `{app_data}/org-skills` into the
//! sandbox. Local (and host-side settings under Docker) use the same shared
//! trees via links under each user's `home/.pointer/skills/{system,org}`
//! so every user sees identical content without per-user copies.
//!
//! Windows 上优先建**目录联接（junction）**：建目录符号链接要
//! `SeCreateSymbolicLinkPrivilege`，普通账号拿不到（`os error 1314`，
//! 「A required privilege is not held by the client」），而 junction 由内核按
//! 挂载点解析，不需要任何特权。junction 建不出来（跨卷、目标不是本地绝对路径）
//! 时退回符号链接，两者都失败才由调用方拷贝回退。

use anyhow::{bail, Context, Result};
use std::path::Path;

/// 共享桶链接的种类。
///
/// 日志要能看出实际用了哪种链接：Windows 普通账号下 junction 是常态；出现
/// `symlink` 说明 junction 没建成（跨卷等），`copy` 说明两者都失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// POSIX 符号链接，或 Windows 上 junction 不可用时的退路。
    Symlink,
    /// Windows 目录联接（NTFS 挂载点 reparse point），普通账号也能建。
    Junction,
}

impl LinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Symlink => "symlink",
            Self::Junction => "junction",
        }
    }
}

/// Ensure `link` is a directory link (junction on Windows, symlink elsewhere) to `target`.
///
/// Returns `true` when a new link was created or refreshed.
/// Falls back is the caller's job (e.g. copy) when this returns `Err`.
///
/// 链接本身没有 `Environment` API（`metadata` / `canonicalize` 会跟出链接），
/// 所以 `symlink_metadata` 与建链接仍走宿主；其余建目录 / 改名 / 删除走 `process_io()`。
pub fn ensure_shared_bucket_link(link: &Path, target: &Path) -> Result<bool> {
    Ok(ensure_bucket_link(link, target)?.is_some())
}

/// 同 [`ensure_shared_bucket_link`]，但**已有可用的链接就保持不动**。
///
/// 「可用」= 链接本身存在、且目标目录还在。app data 搬家会让旧链接变成断链，
/// 那时才重指；目标还活着就不动。
///
/// 用于「目标不归调用方管」的场景：local 档位的 `{home}/.pointer/skills/{system,org}`
/// 由桌面壳启动建/修（[`crate::skills::external::ensure_host_skill_buckets`]），
/// 企业包物化只该**复用**它——否则一个临时 app data（单测 / 集成测试 / 换卷）就会
/// 把真实家目录的技能桶指到别处。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub fn ensure_shared_bucket_link_keep_valid(link: &Path, target: &Path) -> Result<bool> {
    if let Ok(meta) = std::fs::symlink_metadata(link) {
        if link_kind(link, meta.file_type().is_symlink()).is_some() {
            // 目标还在（`Environment::metadata` 会跟出链接）= 这条链接可用，保持不动。
            if crate::env::process_io().metadata(link).is_ok() {
                return Ok(false);
            }
        }
    }
    ensure_shared_bucket_link(link, target)
}

/// 同 [`ensure_shared_bucket_link`]，但把这次用的链接种类交回调用方（`None` = 已就位）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn ensure_bucket_link(link: &Path, target: &Path) -> Result<Option<LinkKind>> {
    let io = crate::env::process_io();
    io.create_dir_all(target)
        .with_context(|| format!("create shared skill root {}", target.display()))?;
    let target_canon = io
        .canonicalize(target)
        .with_context(|| format!("canonicalize shared skill root {}", target.display()))?;

    if let Some(parent) = link.parent() {
        io.create_dir_all(parent)
            .with_context(|| format!("create {}", parent.display()))?;
    }

    // 链接探测必须用 `symlink_metadata`：`Environment::metadata` 会 canonicalize，
    // 链接会被解析成目标，`is_symlink` 永远是 false。
    if let Ok(meta) = std::fs::symlink_metadata(link) {
        if let Some(kind) = link_kind(link, meta.file_type().is_symlink()) {
            let resolved_canon = io.canonicalize(link).unwrap_or_else(|_| link.to_path_buf());
            if resolved_canon == target_canon {
                log::debug!(
                    "skills link: {} already {} -> {}",
                    link.display(),
                    kind.as_str(),
                    target_canon.display()
                );
                return Ok(None);
            }
            log::info!(
                "skills link: retarget {} ({}) -> {} (was {})",
                link.display(),
                kind.as_str(),
                target_canon.display(),
                resolved_canon.display()
            );
            remove_bucket_link(link)
                .with_context(|| format!("remove stale skill link {}", link.display()))?;
        } else if meta.is_dir() {
            // 只用链接自身（不跟随）的元数据判定「真实目录」：reparse point 一旦
            // 被当成目录走这条路，`remove_dir_all` 会顺着它删掉共享树的真实内容。
            // Migrate former per-user copies to the shared link.
            // Prefer rename-away: Docker Desktop often puts `deny delete` ACLs on
            // overlay mount points while a sandbox is up — remove_dir_all fails,
            // but renaming the top-level dir can also fail for the same reason.
            log::info!(
                "skills link: replace directory {} with link to {}",
                link.display(),
                target_canon.display()
            );
            let backup = link.with_file_name(format!(
                "{}.pre-shared-{}",
                link.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("skills-bucket"),
                std::process::id()
            ));
            match io.rename(link, &backup) {
                Ok(()) => {
                    if let Err(err) = io.remove_dir_all(&backup) {
                        log::warn!(
                            "skills link: left backup {} after rename ({err})",
                            backup.display()
                        );
                    }
                }
                Err(rename_err) => {
                    io.remove_dir_all(link).with_context(|| {
                        format!(
                            "remove skill bucket {} (rename failed: {rename_err})",
                            link.display()
                        )
                    })?;
                }
            }
        } else {
            bail!(
                "skills link path exists and is not a directory/link: {}",
                link.display()
            );
        }
    }

    let kind = create_bucket_link(&target_canon, link)
        .with_context(|| format!("link {} -> {}", link.display(), target_canon.display()))?;
    log::info!(
        "skills link: {} -> {} ({})",
        link.display(),
        target_canon.display(),
        kind.as_str()
    );
    Ok(Some(kind))
}

/// 链接种类：`is_symlink` 来自宿主的 `symlink_metadata`。
///
/// `None` = 不是链接（真实目录 / 文件 / 不存在），调用方**不能**把它当链接处理。
fn link_kind(path: &Path, is_symlink: bool) -> Option<LinkKind> {
    #[cfg(windows)]
    {
        let _ = is_symlink;
        // Windows 的 `FileType::is_symlink()` 按 name-surrogate 位判定，junction 也算
        // 「符号链接」；但两者的摘除方式不同，所以按 reparse tag 区分。
        win_link::kind(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        is_symlink.then_some(LinkKind::Symlink)
    }
}

#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn bucket_link_kind(path: &Path) -> Option<LinkKind> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    link_kind(path, meta.file_type().is_symlink())
}

/// True when `path` is a bucket link (symlink, or a Windows junction / directory symlink).
pub fn is_bucket_link(path: &Path) -> bool {
    bucket_link_kind(path).is_some()
}

/// 摘掉共享桶链接，**不碰目标树**。
///
/// Windows 上 junction 与目录符号链接只能用 `RemoveDirectoryW` 摘：`DeleteFileW`
/// 对目录 reparse point 报 `ERROR_ACCESS_DENIED`；而 `remove_dir_all` 会顺着链接
/// 递归进共享树，把真实技能内容删掉。Unix 上 `remove_dir` 对符号链接无效，仍用
/// `remove_file`。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub fn remove_bucket_link(link: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        std::fs::remove_dir(link).with_context(|| format!("remove skills link {}", link.display()))
    }
    #[cfg(not(windows))]
    {
        crate::env::process_io()
            .remove_file(link)
            .with_context(|| format!("remove skills symlink {}", link.display()))
    }
}

/// 建链接：Windows 先试 junction（不需要特权），失败再试符号链接。
fn create_bucket_link(target: &Path, link: &Path) -> Result<LinkKind> {
    #[cfg(windows)]
    {
        match win_link::create_junction(link, target) {
            Ok(()) => return Ok(LinkKind::Junction),
            Err(err) => {
                log::warn!("skills link: junction failed ({err:#}); falling back to symlink")
            }
        }
        symlink_dir(target, link)?;
        Ok(LinkKind::Symlink)
    }
    #[cfg(not(windows))]
    {
        symlink_dir(target, link)?;
        Ok(LinkKind::Symlink)
    }
}

fn symlink_dir(target: &Path, link: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link)?;
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        bail!("directory symlinks are not supported on this platform");
    }
}

/// 目录联接（junction）：建 / 识别。
///
/// 只碰链接自身的 reparse point，不读写目标内容，所以不走 `Environment`。
#[cfg(windows)]
mod win_link {
    use anyhow::{anyhow, bail, Result};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_TAG_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    use super::LinkKind;

    /// `IO_REPARSE_TAG_MOUNT_POINT`：目录联接（junction）。
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    /// `IO_REPARSE_TAG_SYMLINK`：符号链接（目录或文件）。
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    /// `CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 41, METHOD_BUFFERED, FILE_ANY_ACCESS)`。
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    /// `GENERIC_WRITE`：`FSCTL_SET_REPARSE_POINT` 要求句柄可写。
    const GENERIC_WRITE: u32 = 0x4000_0000;
    /// `REPARSE_DATA_BUFFER` 的名字区偏移字段都是 u16，目标路径不能太长。
    const MAX_TARGET_UNITS: usize = 8000;

    struct HandleGuard(HANDLE);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// 链接种类：`None` = 不是链接（真实目录 / 文件 / 不存在）。
    pub(super) fn kind(path: &Path) -> Option<LinkKind> {
        match reparse_tag(path)? {
            IO_REPARSE_TAG_MOUNT_POINT => Some(LinkKind::Junction),
            IO_REPARSE_TAG_SYMLINK => Some(LinkKind::Symlink),
            _ => None,
        }
    }

    /// 把 `link`（必须是空目录）变成指向 `target` 的 junction。
    pub(super) fn create_junction(link: &Path, target: &Path) -> Result<()> {
        // 现场排查用：Win7 上这一段曾经把进程 AV 掉，日志要能停在具体一步。
        log::info!(
            "skills link: create junction {} -> {}",
            link.display(),
            target.display()
        );
        let target_units = local_absolute(target)?;
        log::info!(
            "skills link: junction target resolved for {}",
            link.display()
        );
        crate::env::process_io()
            .create_dir_all(link)
            .map_err(|err| anyhow!("create junction mount point {}: {err:#}", link.display()))?;
        if let Err(err) = set_mount_point(link, &target_units) {
            // 失败时把刚建的空目录清掉，让调用方还能继续试符号链接。
            log::warn!(
                "skills link: junction mount point failed on {} ({err:#})",
                link.display()
            );
            let _ = super::remove_bucket_link(link);
            return Err(err);
        }
        log::info!("skills link: junction created {}", link.display());
        Ok(())
    }

    fn set_mount_point(link: &Path, target_units: &[u16]) -> Result<()> {
        let buffer = mount_point_buffer(target_units);
        let link_wide = wide_z(link);
        log::info!("skills link: CreateFileW(begin) {}", link.display());
        let handle = unsafe {
            CreateFileW(
                PCWSTR(link_wide.as_ptr()),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map_err(|err| anyhow!("open {} for junction: {err}", link.display()))?;
        log::info!("skills link: CreateFileW(ok) {}", link.display());
        let _guard = HandleGuard(handle);
        log::info!(
            "skills link: DeviceIoControl(FSCTL_SET_REPARSE_POINT, begin) {}",
            link.display()
        );
        // `lpBytesReturned` 必须给真指针，不能传 NULL。
        //
        // Win7 上 `DeviceIoControl(FSCTL_SET_REPARSE_POINT, ...)` 在操作**成功之后**
        // 仍会往 `lpBytesReturned` 写返回字节数；传 NULL 就是「往地址 0 写」，
        // 直接 ACCESS_VIOLATION（崩溃转储实证：`ExceptionInformation = [1, 0]`，
        // 1 = 写，0 = 目标地址，故障点 KERNELBASE+0xc4d2）。
        //
        // 后果极具迷惑性：reparse point 已经写进 NTFS 了，所以链接是**建成功**的，
        // 只是进程随后死掉——下次启动看到链接已存在就跳过，于是「重试几次就好了」。
        // `mklink` 不崩，因为它传的是 `&bytes_returned`。
        let mut bytes_returned: u32 = 0;
        unsafe {
            DeviceIoControl(
                handle,
                FSCTL_SET_REPARSE_POINT,
                Some(buffer.as_ptr() as *const core::ffi::c_void),
                buffer.len() as u32,
                None,
                0,
                Some(&mut bytes_returned),
                None,
            )
        }
        .map_err(|err| anyhow!("set junction reparse point on {}: {err}", link.display()))?;
        log::info!(
            "skills link: DeviceIoControl(FSCTL_SET_REPARSE_POINT, ok) {}",
            link.display()
        );
        Ok(())
    }

    fn reparse_tag(path: &Path) -> Option<u32> {
        let wide = wide_z(path);
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .ok()?;
        let _guard = HandleGuard(handle);
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileAttributeTagInfo,
                &mut info as *mut FILE_ATTRIBUTE_TAG_INFO as *mut core::ffi::c_void,
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        }
        .ok()?;
        Some(info.ReparseTag)
    }

    /// junction 的 substitute name 必须是 `\??\` + 本地绝对路径。
    ///
    /// `std::fs::canonicalize` 在 Windows 上返回 verbatim 路径（`\\?\C:\...`），
    /// 不能再叠一个命名空间前缀；UNC / 卷挂载点目标不是「本地盘符 + 路径」，
    /// junction 建不出来，返回错误让调用方退回符号链接。
    fn local_absolute(target: &Path) -> Result<Vec<u16>> {
        let raw: Vec<u16> = target.as_os_str().encode_wide().collect();
        // `\\?\`（4 个 UTF-16 单元）
        const VERBATIM_PREFIX: [u16; 4] = [92, 92, 63, 92];
        let rest = raw.strip_prefix(&VERBATIM_PREFIX).unwrap_or(&raw);
        let drive_letter = rest.len() >= 3
            && matches!(rest[0], 0x41..=0x5A | 0x61..=0x7A) // ASCII 字母盘符
            && rest[1] == u16::from(b':')
            && rest[2] == u16::from(b'\\');
        if !drive_letter {
            bail!(
                "junction target must be a local absolute path (got {})",
                target.display()
            );
        }
        if rest.len() > MAX_TARGET_UNITS {
            bail!(
                "junction target path is too long for a reparse point ({} units)",
                rest.len()
            );
        }
        Ok(rest.to_vec())
    }

    /// 组装 `REPARSE_DATA_BUFFER`（mount point 形态）。
    ///
    /// 8 字节头（Tag / DataLength / Reserved）+ 4 个 u16（名字偏移与长度）+
    /// PathBuffer（`SubstituteName\0PrintName\0`）；偏移相对 PathBuffer 起点，
    /// 长度字段不含 NUL。
    fn mount_point_buffer(target_units: &[u16]) -> Vec<u8> {
        let mut substitute: Vec<u16> = r"\??\".encode_utf16().collect();
        substitute.extend_from_slice(target_units);

        let substitute_bytes = substitute.len() * 2;
        let print_bytes = target_units.len() * 2;
        let data_length = 8 + substitute_bytes + 2 + print_bytes + 2;

        let mut buffer = Vec::with_capacity(8 + data_length);
        buffer.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buffer.extend_from_slice(&(data_length as u16).to_le_bytes());
        buffer.extend_from_slice(&0u16.to_le_bytes()); // Reserved
        buffer.extend_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
        buffer.extend_from_slice(&(substitute_bytes as u16).to_le_bytes());
        buffer.extend_from_slice(&((substitute_bytes + 2) as u16).to_le_bytes()); // PrintNameOffset
        buffer.extend_from_slice(&(print_bytes as u16).to_le_bytes());
        for unit in &substitute {
            buffer.extend_from_slice(&unit.to_le_bytes());
        }
        buffer.extend_from_slice(&0u16.to_le_bytes());
        for unit in target_units {
            buffer.extend_from_slice(&unit.to_le_bytes());
        }
        buffer.extend_from_slice(&0u16.to_le_bytes());
        buffer
    }

    fn wide_z(path: &Path) -> Vec<u16> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        wide
    }
}

// 宿主访问例外：链接探测仍走宿主（`Environment` 没有 symlink / read_link /
// symlink_metadata API，`metadata` / `canonicalize` 会跟出链接，`is_symlink` 恒 false）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// True when `path` is a link (symlink / junction) whose ultimate target is `expected` (or under it).
pub fn is_symlink_to(path: &Path, expected: &Path) -> bool {
    // `Environment::metadata` 会 canonicalize 掉链接，只能问宿主 `symlink_metadata`。
    if bucket_link_kind(path).is_none() {
        return false;
    }
    let io = crate::env::process_io();
    let Ok(expected_canon) = io.canonicalize(expected) else {
        return false;
    };
    let Ok(resolved) = io.canonicalize(path) else {
        return false;
    };
    resolved == expected_canon || resolved.starts_with(&expected_canon)
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use std::fs;

    #[test]
    fn creates_and_reuses_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        let home_bucket = tmp.path().join("home").join("org");
        fs::create_dir_all(shared.join("demo")).unwrap();
        fs::write(shared.join("demo").join("SKILL.md"), "x").unwrap();

        assert!(ensure_shared_bucket_link(&home_bucket, &shared).unwrap());
        assert!(is_symlink_to(&home_bucket, &shared));
        assert!(home_bucket.join("demo").join("SKILL.md").is_file());

        assert!(!ensure_shared_bucket_link(&home_bucket, &shared).unwrap());
        assert!(is_symlink_to(&home_bucket, &shared));
    }

    #[test]
    fn replaces_real_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        let home_bucket = tmp.path().join("home").join("system");
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(home_bucket.join("old-copy")).unwrap();
        assert!(ensure_shared_bucket_link(&home_bucket, &shared).unwrap());
        assert!(is_symlink_to(&home_bucket, &shared));
        assert!(!home_bucket.join("old-copy").exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_bucket_is_a_junction() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        let home_bucket = tmp.path().join("home").join("system");
        fs::create_dir_all(shared.join("demo")).unwrap();
        fs::write(shared.join("demo").join("SKILL.md"), "x").unwrap();

        assert_eq!(
            ensure_bucket_link(&home_bucket, &shared).unwrap(),
            Some(LinkKind::Junction),
            "普通账号建不了符号链接，共享桶必须走 junction"
        );
        assert!(is_bucket_link(&home_bucket));
        assert!(is_symlink_to(&home_bucket, &shared));
        assert!(home_bucket.join("demo").join("SKILL.md").is_file());

        // 已指向目标时什么都不做，并且仍认得出是 junction。
        assert_eq!(ensure_bucket_link(&home_bucket, &shared).unwrap(), None);
        assert_eq!(bucket_link_kind(&home_bucket), Some(LinkKind::Junction));
    }

    /// 回归：换目标时只能摘链接，不能顺着 junction 把共享树真实内容删掉。
    #[cfg(windows)]
    #[test]
    fn retargeting_junction_keeps_shared_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("shared-a");
        let second = tmp.path().join("shared-b");
        let home_bucket = tmp.path().join("home").join("system");
        for root in [&first, &second] {
            fs::create_dir_all(root.join("demo")).unwrap();
            fs::write(
                root.join("demo").join("SKILL.md"),
                root.file_name().unwrap().to_str().unwrap(),
            )
            .unwrap();
        }

        assert!(ensure_shared_bucket_link(&home_bucket, &first).unwrap());
        assert!(ensure_shared_bucket_link(&home_bucket, &second).unwrap());

        assert!(
            first.join("demo").join("SKILL.md").is_file(),
            "retarget 不能删掉旧目标里的真实内容"
        );
        assert!(second.join("demo").join("SKILL.md").is_file());
        assert!(home_bucket.join("demo").join("SKILL.md").is_file());
        assert!(is_symlink_to(&home_bucket, &second));
    }

    /// 回归：摘链接只摘链接本身，共享树保持完整。
    #[cfg(windows)]
    #[test]
    fn removing_junction_keeps_target_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        let home_bucket = tmp.path().join("home").join("system");
        fs::create_dir_all(shared.join("demo")).unwrap();
        fs::write(shared.join("demo").join("SKILL.md"), "x").unwrap();

        assert!(ensure_shared_bucket_link(&home_bucket, &shared).unwrap());
        remove_bucket_link(&home_bucket).unwrap();

        assert!(!home_bucket.exists());
        assert!(shared.join("demo").join("SKILL.md").is_file());
    }
}
