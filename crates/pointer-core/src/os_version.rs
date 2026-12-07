//! 运行时操作系统版本判定。
//!
//! 只有 Windows 7 需要特殊处理（内嵌 WebView2 登录窗口）。判定必须走**运行时**
//! 版本号，不能看构建目标名——同一个二进制也可能装在 Win10 上。
//!
//! 版本号取自 `ntdll!RtlGetVersion`：`GetVersionEx` 在 Win8.1+ 会按 manifest
//! 撒谎（无 manifest 时报 6.2），`RtlGetVersion` 不受 manifest 影响。

/// Windows 7 的 NT 版本判定。
///
/// 只在 Windows 构建与单测里编译：其他平台没有「版本号 → 是否 Win7」这一步，
/// 常驻会在非 Windows 构建上留下 dead_code 告警。
#[cfg(any(target_os = "windows", test))]
mod windows_7 {
    /// Windows 7 的 NT 主版本号。
    const MAJOR: u32 = 6;
    /// Windows 7 的 NT 次版本号（NT 6.1 = Windows 7 / Server 2008 R2）。
    const MINOR: u32 = 1;

    /// NT 6.1 即 Windows 7 / Server 2008 R2。
    ///
    /// Win8 = 6.2、Win8.1 = 6.3、Win10/11 = 10.0 都不算。
    pub(super) fn matches(major: u32, minor: u32) -> bool {
        major == MAJOR && minor == MINOR
    }
}

/// 当前进程是否运行在 Windows 7 上。非 Windows 平台恒为 `false`。
pub fn is_windows_7() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows_nt_version().is_some_and(|(major, minor)| windows_7::matches(major, minor))
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// `(major, minor)`，查询失败返回 `None`（调用方按「不是 Win7」处理）。
#[cfg(target_os = "windows")]
fn windows_nt_version() -> Option<(u32, u32)> {
    /// `OSVERSIONINFOW`（winternl.h）：5 个 `u32` + `WCHAR szCSDVersion[128]`。
    #[repr(C)]
    struct OsVersionInfoW {
        os_version_info_size: u32,
        major_version: u32,
        minor_version: u32,
        build_number: u32,
        platform_id: u32,
        csd_version: [u16; 128],
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(version_info: *mut OsVersionInfoW) -> i32;
    }

    let mut info = OsVersionInfoW {
        os_version_info_size: std::mem::size_of::<OsVersionInfoW>() as u32,
        major_version: 0,
        minor_version: 0,
        build_number: 0,
        platform_id: 0,
        csd_version: [0; 128],
    };
    // SAFETY: `info` 是完整且已填 `os_version_info_size` 的 OSVERSIONINFOW，
    // `RtlGetVersion` 只往这块内存写入并返回 NTSTATUS（0 = 成功）。
    let status = unsafe { RtlGetVersion(&mut info) };
    (status == 0).then_some((info.major_version, info.minor_version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nt_6_1_is_windows_7() {
        assert!(windows_7::matches(6, 1));
    }

    #[test]
    fn later_windows_is_not_windows_7() {
        for (major, minor) in [(6, 2), (6, 3), (10, 0), (5, 1)] {
            assert!(
                !windows_7::matches(major, minor),
                "{major}.{minor} must not be treated as Windows 7"
            );
        }
    }

    /// 非 Windows 宿主上恒为 `false`；Windows 宿主上只断言不 panic（真实值取决于机器）。
    #[test]
    fn is_windows_7_never_panics() {
        let detected = is_windows_7();
        #[cfg(not(target_os = "windows"))]
        assert!(!detected, "non-Windows hosts are never Windows 7");
        #[cfg(target_os = "windows")]
        let _ = detected;
    }
}
