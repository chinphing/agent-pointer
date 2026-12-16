//! 结构性守卫：桌面事实（几块屏 / 光标在哪 / 剪贴板）必须按会话从 `Control` 取。
//!
//! 为什么要有这条守卫：容器档位反复出现「宿主与容器执行混乱」——每轮把 Mac 的
//! 显示器编号写进 `[CUR_SCREEN]`、按宿主光标位置在容器截图上画十字、剪贴板写到
//! 用户机器上。逐条修症状治不住，因为下一个新调用点还是会顺手 `use` 宿主那套。
//!
//! 所以规则变成可执行的：扫描 `src/agents/computer/` 的源码，凡出现
//! `crate::platform::` / `xcap` / `enigo` / `run_synthetic_input` /
//! `process::Command` 的地方，都必须在 [`ALLOWED`] 里，并且每条写清为什么。
//!
//! 白名单是**双向**的：
//! - 出现未登记的宿主耦合 → 失败（新代码不能偷偷问宿主）；
//! - 登记了但已经没人命中 → 也失败（白名单不许腐烂成许可证）。
//!
//! `control/`（后端实现本体）与 `vision/screen.rs`（宿主 OS 截图层）不参与扫描：
//! 它们就是「宿主」这一侧的实现。容器路径不许走到 `vision/screen.rs` 这件事，
//! 由 `state` 里的 `container_session_never_touches_host_capture` 用例钉住。

use std::path::{Path, PathBuf};

/// 源码里的宿主耦合特征。
///
/// 一条命中即「这里在问宿主」。`Command::new` 与 `process::Command` 都算：宿主
/// 侧用 `osascript` / `screencapture` 这类子进程时两条都会出现。
const HOST_PATTERNS: &[&str] = &[
    "crate::platform::",
    "xcap",
    "enigo",
    "run_synthetic_input",
    "process::Command",
    "Command::new",
    // 宿主截图层本身（xcap / CGEvent / osascript）。容器会话的帧来自执行环境，
    // 任何一次走到这里都是把 Mac 当成容器桌面 —— 这正是本守卫要防的原始故障。
    "screen::list_monitors",
    "screen::host_display_available",
    "screen::current_pointer",
    "screen::primary_monitor_id",
    "screen::screenshot_for_selection",
    "screen::screenshot_current_monitor",
    "screen::screenshot_monitor_by_id",
    "screen::monitor_id_at_global_point",
];

/// 允许存在的宿主耦合：`(文件, 特征, 理由)`。
///
/// 粒度是「文件 + 特征」而不是行号：行号天天漂，白名单就会变成维护负担，最后
/// 被整体放宽。文件 + 特征仍然能挡住「新文件/新用途开始问宿主」。
struct Allowance {
    file: &'static str,
    pattern: &'static str,
    reason: &'static str,
}

const ALLOWED: &[Allowance] = &[
    Allowance {
        file: "input/enigo.rs",
        pattern: "enigo",
        reason: "宿主输入后端本体：这个文件就是 enigo 的实现，容器键鼠走 SandboxControl 的 xdotool",
    },
    Allowance {
        file: "input/enigo.rs",
        pattern: "crate::platform::",
        reason: "宿主粘贴路径（NSPasteboard 替换 + 主线程跳转）；容器粘贴走 SandboxControl 的 xclip",
    },
    Allowance {
        file: "input/enigo.rs",
        pattern: "run_synthetic_input",
        reason: "Carbon Text Input Source 要求 AppKit 主线程；容器档位由 desktop_tool_needs_main_thread_hop 挡住不跳",
    },
    Allowance {
        file: "input/mod.rs",
        pattern: "enigo",
        reason: "只有 `pub mod enigo;` 的模块声明，没有调用",
    },
    Allowance {
        file: "mod.rs",
        pattern: "enigo",
        reason: "只有 `pub use input::enigo as action_enigo;` 的路径别名（feature 门控），没有调用",
    },
    Allowance {
        file: "state/mod.rs",
        pattern: "enigo",
        reason: "宿主 fallback executor 用 EnigoBackend 构造；容器会话在 capture_screen / 工具入口前已分流到 SandboxControl",
    },
    Allowance {
        file: "tools/mod.rs",
        pattern: "crate::platform::",
        reason: "run_desktop_tool 的主线程跳转入口（只有宿主桌面需要这一跳）",
    },
    Allowance {
        file: "tools/mod.rs",
        pattern: "run_synthetic_input",
        reason: "同上；desktop_tool_needs_main_thread_hop 判定容器档位不跳（跳了就卡死整个回合）",
    },
    Allowance {
        file: "tools/tool_app_access.rs",
        pattern: "crate::platform::",
        reason: "host_monitor_for_* 只在 !desktop_from_env 时调用；容器档位有 app_access_container 分支",
    },
    Allowance {
        file: "tools/app_access_container.rs",
        pattern: "crate::platform::",
        reason: "只导入 platform::app_access 的数据类型（AppOpenOptions / AppOpenResult），不调用宿主 API",
    },
    Allowance {
        file: "state/mod.rs",
        pattern: "screen::screenshot_for_selection",
        reason: "capture_screen 的宿主分支：容器会话在这之前就已 return，宿主分支由 ensure_host_execution_allowed 把关",
    },
];

/// 平台层守卫：主线程跳转的入口只允许这两处。
///
/// `run_synthetic_input` 是给**真正合成输入**用的（enigo 键鼠）。别的代码借它跳
/// 主线程，就会在服务端进程里撞上「主队列永远不 drain」——`app_access` 当初就是这么
/// 把 `list_apps` 卡死的：主线程跳转只该出现在键鼠这一条路径上，读 AppKit 状态要用
/// `run_on_main_thread`（同样带超时，但语义是「读状态」而不是「合成输入」）。
const SYNTHETIC_INPUT_ALLOWED: &[&str] = &[
    "agents/computer/input/enigo.rs",
    "agents/computer/tools/mod.rs",
];

/// 跳转实现本体与规则本身：它们写着这些符号是应该的。
///
/// `platform/mod.rs` 定义 `run_synthetic_input`；本文件的白名单与规则里是字面量。
/// `platform/macos.rs` **不**跳过：阻塞版就是从那里删掉的，谁把它加回去都该红。
const MAIN_THREAD_HOP_DEFINITIONS: &[&str] =
    &["platform/mod.rs", "agents/computer/host_coupling_guard.rs"];

/// 平台层要扫的两个符号。
///
/// `run_on_main_thread_sync` 是**阻塞版**跳转（`exec_sync`，没有超时），它已经被
/// 删掉了：主线程不 drain 时它就是永久挂死。这里要求它在 `src/` 里**零出现**，
/// 谁把它加回来都会红。
const MAIN_THREAD_HOP_PATTERNS: &[&str] = &["run_synthetic_input", "run_on_main_thread_sync"];

/// 一条命中：哪个文件的哪一行、命中了什么特征。
#[derive(Debug, Clone, PartialEq, Eq)]
struct HostTouch {
    file: String,
    line: usize,
    pattern: &'static str,
    snippet: String,
}

impl HostTouch {
    fn describe(&self) -> String {
        format!(
            "{}:{} — 命中 `{}`：{}",
            self.file,
            self.line,
            self.pattern,
            self.snippet
        )
    }
}

/// 扫描根：`src/agents/computer`（编译期确定，不依赖运行目录）。
fn source_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/agents/computer")
}

/// 不参与扫描的路径：它们本身就是宿主侧的实现。
///
/// `host_coupling_guard.rs` 也在其中：它必须写下这些特征名（白名单本身就是
/// `crate::platform::` / `xcap` 这些字面量），扫自己没有意义。
fn is_excluded(rel: &str) -> bool {
    rel.starts_with("control/")
        || rel == "vision/screen.rs"
        || rel == "vision/screen_headless.rs"
        || rel == "host_coupling_guard.rs"
}

/// 去掉行尾 `//` 注释（字符串字面量里的 `//` 保留）。
///
/// 注释里提到 `xcap` / `enigo` 是正常的说明文字，不该算宿主耦合；但字符串里的
/// `http://…` 不能被截断，否则会漏掉同一行的真实调用。
fn strip_line_comment(line: &str) -> &str {
    let mut in_string = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_string = !in_string,
            b'\\' if in_string => i += 1,
            b'/' if !in_string && i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                return &line[..i];
            }
            _ => {}
        }
        i += 1;
    }
    line
}

/// 砍掉文件里的 `#[cfg(test)] mod … {` 及其之后的内容。
///
/// 用例会构造假环境、跑 `docker rm`，它们不是产品路径。只看 `mod … {` 形态的
/// 声明：`tools/mod.rs` 顶部的 `#[cfg(test)] pub(crate) mod test_env;` 是模块
/// 声明（以 `;` 结尾），不能因此把整个文件截掉。
fn strip_test_modules(src: &str) -> String {
    let lines: Vec<&str> = src.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        if line.trim() != "#[cfg(test)]" {
            continue;
        }
        let mut j = idx + 1;
        while j < lines.len() && lines[j].trim().is_empty() {
            j += 1;
        }
        let Some(next) = lines.get(j) else { continue };
        let next = next.trim();
        if next.contains("mod ") && next.ends_with('{') {
            return lines[..idx].join("\n");
        }
    }
    src.to_string()
}

/// 扫一段源码，返回它命中的宿主耦合（行号 1-based，注释与测试模块已剔除）。
fn scan_source(rel: &str, src: &str) -> Vec<HostTouch> {
    scan_source_with(rel, src, HOST_PATTERNS)
}

/// 用给定特征扫一段源码：平台层守卫复用同一套剔除规则（注释 / 测试模块）。
fn scan_source_with(rel: &str, src: &str, patterns: &[&'static str]) -> Vec<HostTouch> {
    let body = strip_test_modules(src);
    let mut out = Vec::new();
    for (idx, raw) in body.lines().enumerate() {
        let code = strip_line_comment(raw);
        if code.trim().is_empty() {
            continue;
        }
        for pattern in patterns {
            if code.contains(pattern) {
                out.push(HostTouch {
                    file: rel.to_string(),
                    line: idx + 1,
                    pattern,
                    snippet: code.trim().chars().take(120).collect(),
                });
            }
        }
    }
    out
}

fn collect_rs_files(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_rs_files(&path, root, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

/// 扫整个 `src/agents/computer`（排除宿主实现层）。
fn scan_computer_sources() -> Vec<HostTouch> {
    let root = source_root();
    let mut files = Vec::new();
    collect_rs_files(&root, &root, &mut files);
    let mut out = Vec::new();
    for (rel, path) in files {
        if is_excluded(&rel) {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        out.extend(scan_source(&rel, &src));
    }
    out
}

/// 扫整个 `src/`（跳过跳转实现本体），找主线程跳转的借用点。
fn scan_main_thread_hops() -> Vec<HostTouch> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&root, &root, &mut files);
    let mut out = Vec::new();
    for (rel, path) in files {
        if MAIN_THREAD_HOP_DEFINITIONS.contains(&rel.as_str()) {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        out.extend(scan_source_with(&rel, &src, MAIN_THREAD_HOP_PATTERNS));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 主守卫：产品代码里每一处宿主耦合都必须在白名单里，且带理由。
    #[test]
    fn every_host_touch_outside_the_control_layer_is_whitelisted() {
        let touches = scan_computer_sources();
        assert!(
            !touches.is_empty(),
            "扫描没读到任何源码（{}）—— 守卫等于没跑",
            source_root().display()
        );
        let mut unlisted: Vec<String> = touches
            .iter()
            .filter(|t| {
                !ALLOWED
                    .iter()
                    .any(|a| a.file == t.file && a.pattern == t.pattern)
            })
            .map(HostTouch::describe)
            .collect();
        unlisted.sort();
        assert!(
            unlisted.is_empty(),
            "这些调用点直接问宿主了。桌面事实要按会话从 `Control` 取\
             （`desktop_monitors_for_conversation` / `desktop_pointer_for_conversation` / \
             `control_for_conversation`），确实必须留在宿主侧的，去 host_coupling_guard.rs 的 \
             ALLOWED 里登记并写清理由：\n{}",
            unlisted.join("\n")
        );
    }

    /// 反向守卫：白名单里已经没人命中的条目要删掉，否则它迟早变成「随便加一行」的许可证。
    #[test]
    fn whitelist_has_no_stale_entries() {
        let touches = scan_computer_sources();
        let mut stale: Vec<String> = ALLOWED
            .iter()
            .filter(|a| {
                !touches
                    .iter()
                    .any(|t| t.file == a.file && t.pattern == a.pattern)
            })
            .map(|a| format!("{} — 命中 `{}`（{}）", a.file, a.pattern, a.reason))
            .collect();
        stale.sort();
        assert!(
            stale.is_empty(),
            "白名单里这些条目已经不再命中，删掉它们：\n{}",
            stale.join("\n")
        );
    }

    /// 每条白名单都要写理由 —— 空理由等于没登记。
    #[test]
    fn every_allowance_states_a_reason() {
        for a in ALLOWED {
            assert!(
                a.reason.trim().len() >= 8,
                "{} / `{}` 没写清理由",
                a.file,
                a.pattern
            );
        }
    }

    /// 扫描器本身要能抓到新调用点（否则守卫是绿的也可能什么都没看）。
    #[test]
    fn scanner_flags_a_new_host_touch() {
        let src = r#"
fn capture() -> anyhow::Result<()> {
    let monitors = crate::agents::computer::vision::screen::list_monitors()?;
    let _ = xcap::Monitor::all();
    let _ = enigo::Enigo::new(&Default::default());
    crate::platform::run_synthetic_input(|| Ok(()))?;
    let _ = std::process::Command::new("screencapture");
    Ok(())
}
"#;
        let touches = scan_source("some/new_file.rs", src);
        let patterns: Vec<&str> = touches.iter().map(|t| t.pattern).collect();
        for expected in [
            "crate::platform::",
            "xcap",
            "enigo",
            "run_synthetic_input",
            "process::Command",
        ] {
            assert!(
                patterns.contains(&expected),
                "扫描器漏了 `{expected}`：{patterns:?}"
            );
        }
        assert!(touches.iter().all(|t| t.file == "some/new_file.rs"));
    }

    /// 注释里的提及不算耦合：说明文字不该逼着人往白名单里加条目。
    #[test]
    fn scanner_ignores_comments() {
        let src = r#"// 这里以前用 xcap 枚举宿主显示器，现在按会话取。
/// enigo 的 Text Input Source 只能在主线程跑。
fn f() {
    let url = "http://example.com/a//b"; // 字符串里的 // 不能被当成注释开头
    let _ = xcap::Monitor::all();
}
"#;
        let touches = scan_source("doc_only.rs", src);
        assert_eq!(touches.len(), 1, "只该命中真正的那一行：{touches:?}");
        assert_eq!(touches[0].line, 5, "行号要指向代码行：{touches:?}");
        assert!(
            touches[0].snippet.contains("Monitor::all"),
            "命中的必须是调用：{touches:?}"
        );
    }

    /// 用例里构造宿主调用（假环境、docker 清理）不该算进产品路径。
    #[test]
    fn scanner_ignores_test_modules() {
        let src = r#"
fn product() -> usize { 1 }

#[cfg(test)]
mod tests {
    fn helper() {
        let _ = crate::platform::clipboard::read_text();
    }
}
"#;
        assert!(scan_source("has_tests.rs", src).is_empty());
    }

    /// 模块声明形态的 `#[cfg(test)] mod test_env;` 不能把整个文件截掉。
    #[test]
    fn scanner_keeps_product_code_after_a_cfg_test_mod_declaration() {
        let src = r#"
#[cfg(test)]
pub(crate) mod test_env;

fn product() {
    let _ = crate::platform::clipboard::read_text();
}

#[cfg(test)]
mod tests {
    fn helper() {
        let _ = crate::platform::app_access::list_apps(Default::default());
    }
}
"#;
        let touches = scan_source("decl_then_tests.rs", src);
        assert_eq!(touches.len(), 1, "{touches:?}");
        assert_eq!(touches[0].line, 6);
    }

    /// 平台层守卫：主线程跳转只允许从键鼠路径发起，阻塞版跳转一处都不许有。
    ///
    /// 这是 `list_apps` 永久卡死的回归守卫：`app_access` 当初借用
    /// `run_synthetic_input`（当时的阻塞版 `exec_sync`）跳主线程，服务端进程没有
    /// AppKit 主循环，主队列永远不 drain。
    #[test]
    fn main_thread_hops_are_only_borrowed_where_they_belong() {
        let touches = scan_main_thread_hops();
        let mut offenders: Vec<String> = touches
            .iter()
            .filter(|t| match t.pattern {
                "run_synthetic_input" => !SYNTHETIC_INPUT_ALLOWED.contains(&t.file.as_str()),
                // 阻塞版已删除：任何出现（含重新加回定义）都要人工过一遍。
                _ => true,
            })
            .map(HostTouch::describe)
            .collect();
        offenders.sort();
        assert!(
            offenders.is_empty(),
            "主线程跳转用错地方了。合成输入只允许 enigo 键鼠那条路径\
             （`run_synthetic_input`）；读 AppKit 状态用 `run_on_main_thread`（带超时）；\
             阻塞版 `run_on_main_thread_sync` 已删除，不许再加回来：\n{}",
            offenders.join("\n")
        );
    }

    /// 扫描器本身要能抓到「借用跳转」与「阻塞版跳转」——否则守卫绿了也可能什么都没看。
    #[test]
    fn platform_scanner_flags_a_borrowed_hop() {
        let src = r#"
fn list_apps() -> Option<String> {
    let name = crate::platform::run_synthetic_input(|| String::new());
    let other = macos::run_on_main_thread_sync(|| ());
    let _ = other;
    name
}
"#;
        let touches =
            scan_source_with("platform/app_access/macos.rs", src, MAIN_THREAD_HOP_PATTERNS);
        let patterns: Vec<&str> = touches.iter().map(|t| t.pattern).collect();
        assert!(patterns.contains(&"run_synthetic_input"), "{patterns:?}");
        assert!(
            patterns.contains(&"run_on_main_thread_sync"),
            "{patterns:?}"
        );
    }

    /// 反向：扫描器必须真的读到那两个允许的调用点，否则「没有越界」是空话。
    #[test]
    fn platform_scanner_sees_the_allowed_call_sites() {
        let touches = scan_main_thread_hops();
        let files: Vec<&str> = touches.iter().map(|t| t.file.as_str()).collect();
        for allowed in SYNTHETIC_INPUT_ALLOWED {
            assert!(
                files.contains(allowed),
                "扫描没读到 {allowed}（合成输入入口）：{files:?}"
            );
        }
    }
}
