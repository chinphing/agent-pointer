//! Environment snippets: **calendar date only** in trailing `[Environment]` `system` text;
//! **full date+time** in Computer `[CUR_SCREEN]` inject.
//! Both include brief **OS** and **Time baseline** usage lines for every agent.
//!
//! 宿主 OS 与执行环境 OS 是两件事：local 档位一致，沙箱档位（Docker / envd 远端）
//! 命令跑在 guest Linux 里。两者不同时 `[Environment]` 会分工写清楚，相同则沿用
//! 原来的文案（最常见路径零变化）。

use chrono::Local;
use std::env;

use crate::env::Environment;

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

/// 宿主与执行环境不同 OS：明确分工，禁止把宿主 shell 语法写进命令。
fn split_os_usage(host: &str, exec: &str) -> String {
    format!(
        "- OS usage: Paths and shell syntax follow the **command environment** ({exec}): write \
commands, paths, and package managers for {exec}, and never paste {host} shell syntax into a \
command. On-screen windows, keyboard shortcuts, and native apps follow the **host** ({host})."
    )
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
/// `env` 是**本会话的执行环境**：`None` / local 档位 = 宿主直跑，guest OS 与宿主
/// 相同时文案一字不改。
pub fn build_environment_system_prompt_slice(env: Option<&dyn Environment>) -> String {
    let host = os_label();
    let exec = execution_os_label(env);
    environment_slice_for(&host, &exec)
}

/// 纯函数形态：测试要能同时覆盖「同 OS」与「不同 OS」两形态，不受宿主平台影响。
fn environment_slice_for(host: &str, exec: &str) -> String {
    let (os_lines, usage) = if host == exec {
        (format!("- OS: {host}"), os_usage(host))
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
        let slice = environment_slice_for("macOS", "macOS");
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
        let slice = environment_slice_for("macOS", "Linux");
        assert!(slice.contains("- Host OS: macOS"), "{slice}");
        assert!(
            slice.contains("- Command environment: Linux (session sandbox)"),
            "{slice}"
        );
        // 路径与 shell 语法跟执行环境；窗口 / 快捷键 / 原生应用跟宿主。
        assert!(slice.contains("Paths and shell syntax follow"), "{slice}");
        assert!(
            slice.contains("never paste macOS shell syntax into a command"),
            "{slice}"
        );
        assert!(
            slice.contains("native apps follow the **host** (macOS)"),
            "{slice}"
        );
        // 旧文案里「一切都按宿主」的说法不能留下。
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
