//! Environment snippets: **calendar date only** in trailing `[Environment]` `system` text;
//! **full date+time** in Computer `[CUR_SCREEN]` inject.
//! Both include brief **OS** and **Time baseline** usage lines for every agent.
//!
//! 是否沙箱看 **`Environment::kind()`**，不看宿主 OS 与执行环境 OS 是否相同：
//! local 档位命令直跑宿主（沿用原来的文案，最常见路径零变化）；沙箱档位
//! （Docker / envd 远端）命令跑在 guest 里——guest 与宿主 OS 不同时分工写清楚，
//! **相同**（Linux 宿主 + Linux 容器）也必须说明命令不在宿主跑。

use chrono::Local;
use std::env;

use crate::env::{EnvKind, Environment};

/// Full local wall-clock string (date + time + zone label). Used in Computer screen inject.
pub fn format_local_wall_clock_full() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S %Z").to_string()
}

/// Calendar local date `YYYY-MM-DD` for the trailing `[Environment]` system slice.
pub fn format_local_date_calendar() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

fn os_label() -> &'static str {
    crate::env::host_os_label()
}

/// 执行环境的 OS 标签：有 guest 就报 guest，否则与宿主同 OS。
pub fn execution_os_label(env: Option<&dyn Environment>) -> String {
    match env.and_then(|env| env.guest_os()) {
        Some(guest) => guest.to_string(),
        None => os_label().to_string(),
    }
}

fn locale_hint() -> String {
    env::var("LANG")
        .ok()
        .and_then(|lang| {
            let lang = lang.split('.').next().unwrap_or(&lang);
            if lang.starts_with("zh") {
                Some("Chinese".into())
            } else if lang.starts_with("en") {
                Some("English".into())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown".into())
}

fn os_usage(os: &str) -> String {
    format!(
        "- OS usage: **{os}** above is the user's host platform for this session. Platform-typical \
paths, shell syntax, keyboard shortcuts, and native tooling apply to {os} unless the user \
targets another OS."
    )
}

/// 宿主与执行环境不同 OS：界面也跟执行环境，且宿主屏幕在本会话不可访问
/// （沙箱桌面只能驱动容器自己的桌面，宿主桌面一律拒绝）。
fn split_os_usage(host: &str, exec: &str) -> String {
    format!(
        "- OS usage: Paths, shell syntax, package managers, on-screen windows, keyboard \
shortcuts, and native apps all follow the **command environment** ({exec}): write commands and \
paths for {exec}, and never paste {host} shell syntax into a command. The host's screen is not \
accessible from this session — screenshots and UI actions target the sandbox desktop only."
    )
}

/// 沙箱与宿主同 OS：OS 名一样，但命令**不在宿主上跑**，`~` 是沙箱自己的 home。
fn same_os_sandbox_usage() -> String {
    "- OS usage: Paths, shell syntax, and package managers follow the **command environment**. \
`~` is the sandbox home (not the user's home), and host files are not present in the sandbox."
        .to_string()
}

fn time_baseline_usage(reference_label: &str) -> String {
    format!(
        "- Time baseline: Treat **{reference_label}** above as this session's authoritative clock \
unless the user states another date or time. When timing is unspecified, prefer information \
current relative to {reference_label}—not stale training defaults or guessed years."
    )
}

/// OS + locale + **calendar date only** — last slice of `system_prompts` for `stream_chat`.
///
/// `env` 是**本会话的执行环境**：`None` / `EnvKind::Local` = 宿主直跑，文案一字不改；
/// 其余档位一律按沙箱处理——即便 guest 与宿主同 OS（Linux 宿主 + Linux 容器），
/// 也要说清命令不在宿主跑。
pub fn build_environment_system_prompt_slice(env: Option<&dyn Environment>) -> String {
    let host = os_label();
    let exec = execution_os_label(env);
    // 判据是环境类型，不是 OS 是否相同：同 OS 的容器照样不是宿主。
    let sandbox = env.map(|env| env.kind() != EnvKind::Local).unwrap_or(false);
    environment_slice_for(&host, &exec, sandbox)
}

/// 纯函数形态：测试要能同时覆盖「宿主直跑」「沙箱 + 异 OS」「沙箱 + 同 OS」三形态，
/// 不受宿主平台影响。
fn environment_slice_for(host: &str, exec: &str, sandbox: bool) -> String {
    let (os_lines, usage) = if !sandbox {
        // local 档位：命令就在宿主上跑，原文案一字不改。
        (format!("- OS: {host}"), os_usage(host))
    } else if host == exec {
        // 沙箱 + 同 OS：OS 名一样不等于直跑宿主，必须点明。
        (
            format!(
                "- OS: {exec}\n- Command environment: session sandbox — same OS as the host, but \
commands do not run on the host"
            ),
            same_os_sandbox_usage(),
        )
    } else {
        (
            format!("- Host OS: {host}\n- Command environment: {exec} (session sandbox)"),
            split_os_usage(host, exec),
        )
    };
    format!(
        "Environment:\n{os_lines}\n{usage}\n- Locale hint: {}\n- Local date: {}\n{}",
        locale_hint(),
        format_local_date_calendar(),
        time_baseline_usage("Local date")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_slice_includes_time_baseline_for_local_date() {
        let slice = build_environment_system_prompt_slice(None);
        assert!(slice.contains("Local date:"));
        assert!(slice.contains("OS usage:"));
        assert!(slice.contains("host platform"));
        assert!(slice.contains("Time baseline:"));
        assert!(slice.contains("**Local date**"));
        assert!(slice.contains("authoritative clock"));
    }

    #[test]
    fn same_os_keeps_the_original_wording() {
        // local 档位是最常见的路径：文案不能因为这次改动有任何变化。
        let slice = environment_slice_for("macOS", "macOS", false);
        assert!(slice.contains("- OS: macOS\n"), "{slice}");
        assert!(!slice.contains("Host OS:"), "{slice}");
        assert!(!slice.contains("Command environment:"), "{slice}");
        assert!(
            slice.contains("**macOS** above is the user's host platform"),
            "{slice}"
        );
    }

    #[test]
    fn different_execution_os_splits_host_and_commands() {
        let slice = environment_slice_for("macOS", "Linux", true);
        assert!(slice.contains("- Host OS: macOS"), "{slice}");
        assert!(
            slice.contains("- Command environment: Linux (session sandbox)"),
            "{slice}"
        );
        // 路径 / shell / 包管理器、窗口 / 快捷键 / 原生应用都跟执行环境；
        // 宿主屏幕不可访问，截图与 UI 操作只针对沙箱桌面。
        assert!(
            slice.contains("all follow the **command environment** (Linux)"),
            "{slice}"
        );
        assert!(
            slice.contains("never paste macOS shell syntax into a command"),
            "{slice}"
        );
        assert!(
            slice.contains("The host's screen is not accessible from this session"),
            "{slice}"
        );
        assert!(slice.contains("sandbox desktop only"), "{slice}");
        // 旧文案里「界面跟宿主」的说法不能留下。
        assert!(!slice.contains("follow the **host**"), "{slice}");
        // 旧文案里「一切都按宿主」的说法不能留下。
        assert!(!slice.contains("above is the user's host platform"), "{slice}");
    }

    #[test]
    fn same_os_sandbox_says_commands_do_not_run_on_host() {
        // Linux 宿主 + Linux 容器：OS 相同，但命令不在宿主跑。
        let slice = environment_slice_for("Linux", "Linux", true);
        assert!(slice.contains("session sandbox"), "{slice}");
        assert!(slice.contains("do not run on the host"), "{slice}");
        assert!(slice.contains("sandbox home"), "{slice}");
        // 不能再说「一切都按宿主」。
        assert!(!slice.contains("above is the user's host platform"), "{slice}");
        assert!(!slice.contains("Host OS:"), "{slice}");
    }

    #[test]
    fn sandbox_env_without_guest_os_uses_the_same_os_sandbox_wording() {
        // 沙箱档位但 guest_os 缺省（探测失败 / 未起好）：exec 与宿主同 OS，
        // 仍必须按沙箱文案走，不能退回宿主文案。
        let env = crate::env::test_denied_env();
        assert_ne!(env.kind(), EnvKind::Local);
        let slice = build_environment_system_prompt_slice(Some(env.as_ref()));
        assert!(slice.contains("session sandbox"), "{slice}");
        assert!(slice.contains("do not run on the host"), "{slice}");
        assert!(slice.contains("sandbox home"), "{slice}");
        assert!(!slice.contains("above is the user's host platform"), "{slice}");
    }

    #[test]
    fn local_env_reports_no_guest_os() {
        // local 档位绑的是 LocalEnv：guest_os 缺省 None → 与宿主同 OS。
        let dir = tempfile::tempdir().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("t", dir.path(), dir.path(), dir.path())
                .expect("session");
        let env = session.environment();
        assert_eq!(execution_os_label(Some(env.as_ref())), os_label());
    }
}
