//! 容器档位的应用清单与启动。
//!
//! 宿主 `platform::app_access` 走 NSWorkspace / XDG，读的是**宿主**装了什么。
//! 容器会话落到那里就会打开 Mac 上的同名应用——窗口不在容器桌面里，用户和
//! agent 都看不见，还容易误判"启动失败"。所以容器档位单独读容器内的
//! `.desktop`，并就地启动。
//!
//! 只做两件事：列清单、按名字/标识启动。窗口激活、最近使用这类宿主语义
//! 在容器里没有对应物，不假装有。
//!
//! 清单分两段输出（见 [`ContainerAppList::render`]）：
//! - **Running**：窗口枚举出来的、正在跑的应用（pid / 窗口数 / 窗口类名）；
//! - **Launchable**：容器里装了的 `.desktop` 条目，`--` 后面就是 `launch_app` 的
//!   `app` 参数值。
//!
//! 分成两段是因为原来那套「进程名 ↔ Exec 二进制名」的猜测只能给出 `running` 标记，
//! 猜不中就什么也没有——模型分不清「没在跑」和「认不出来」。

use crate::env::{Environment, ExecOptions};
use crate::platform::app_access::{AppOpenOptions, AppOpenResult};
use anyhow::Result;
use std::sync::Arc;

/// 扫描顺序：镜像自带的在前，`/etc/pointer/desktop`（dock 用的那套）在后，
/// 用户自己装的排最后。同 id 只保留第一个。
///
/// 每行 `id<TAB>name<TAB>exec<TAB>StartupWMClass`（最后一列常常是空的）。
const LIST_SCRIPT: &str = r#"
for d in /usr/share/applications /etc/pointer/desktop "$HOME/.local/share/applications"; do
    [ -d "$d" ] || continue
    for f in "$d"/*.desktop; do
        [ -f "$f" ] || continue
        grep -qi '^NoDisplay=true' "$f" && continue
        name=$(sed -n 's/^Name=//p' "$f" | head -1)
        exec_line=$(sed -n 's/^Exec=//p' "$f" | head -1)
        wm_class=$(sed -n 's/^StartupWMClass=//p' "$f" | head -1)
        [ -n "$name" ] || continue
        [ -n "$exec_line" ] || continue
        printf '%s\t%s\t%s\t%s\n' "$(basename "$f" .desktop)" "$name" "$exec_line" "$wm_class"
    done
done
"#;

/// 枚举当前有窗口的应用。用 `xdotool` + `ps`，镜像里已经有，不必再加 `wmctrl`。
///
/// 每行 `pid<TAB>comm<TAB>class<TAB>active<TAB>title`。`class` 取 `WM_CLASS` 的
/// 第二项（窗口类名）：`xprop` 最准；镜像里没有 `xprop` 时退到 `xdotool
/// getwindowclassname`，再退到进程名——每一级都是「拿不到就下一级」，不猜。
const WINDOW_SCRIPT: &str = r#"
export DISPLAY="${DISPLAY:-:99}"
active=$(xdotool getactivewindow 2>/dev/null || true)
for wid in $(xdotool search --onlyvisible --name "." 2>/dev/null); do
    pid=$(xdotool getwindowpid "$wid" 2>/dev/null || true)
    [ -n "$pid" ] || continue
    comm=$(ps -o comm= -p "$pid" 2>/dev/null | head -1)
    [ -n "$comm" ] || continue
    class=""
    if command -v xprop >/dev/null 2>&1; then
        class=$(xprop -id "$wid" WM_CLASS 2>/dev/null | sed -n 's/.*= "\([^"]*\)", "\([^"]*\)".*/\2/p')
    fi
    [ -n "$class" ] || class=$(xdotool getwindowclassname "$wid" 2>/dev/null || true)
    [ -n "$class" ] || class="$comm"
    title=$(xdotool getwindowname "$wid" 2>/dev/null || true)
    act=0
    [ "$wid" = "$active" ] && act=1
    printf '%s\t%s\t%s\t%s\t%s\n' "$pid" "$comm" "$class" "$act" "$title"
done
"#;

/// 一个可见窗口：`pid<TAB>comm<TAB>class<TAB>active<TAB>title`。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Window {
    pid: u32,
    comm: String,
    /// `WM_CLASS` 的窗口类名（第二项）；取不到时回落 `comm`。
    class: String,
    active: bool,
    title: String,
}

fn parse_windows(text: &str) -> Vec<Window> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let pid: u32 = parts.next()?.trim().parse().ok()?;
            let comm = parts.next()?.trim().to_string();
            let class = parts.next().unwrap_or("").trim().to_string();
            let active = parts.next().unwrap_or("").trim() == "1";
            let title = parts.next().unwrap_or("").trim().to_string();
            if comm.is_empty() {
                return None;
            }
            let class = if class.is_empty() {
                comm.clone()
            } else {
                class
            };
            Some(Window {
                pid,
                comm,
                class,
                active,
                title,
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DesktopEntry {
    id: String,
    name: String,
    exec: String,
    /// `.desktop` 的 `StartupWMClass=`：条目自己声明的窗口类名。多数条目没有。
    startup_wm_class: Option<String>,
}

/// 解析 `LIST_SCRIPT` 的输出（`id<TAB>name<TAB>exec<TAB>wm_class`）。纯函数，便于单测。
fn parse_entries(text: &str) -> Vec<DesktopEntry> {
    let mut out: Vec<DesktopEntry> = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(id), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let exec = parts.next().unwrap_or("").trim();
        let wm_class = parts.next().unwrap_or("").trim();
        let id = id.trim();
        let name = name.trim();
        if id.is_empty() || name.is_empty() || exec.is_empty() {
            continue;
        }
        if out.iter().any(|e| e.id == id) {
            continue;
        }
        out.push(DesktopEntry {
            id: id.to_string(),
            name: name.to_string(),
            exec: exec.to_string(),
            startup_wm_class: (!wm_class.is_empty()).then(|| wm_class.to_string()),
        });
    }
    out
}

/// 去掉 `.desktop` 的 `Exec=` 里的字段码（`%U` `%f` `%i` …）。
///
/// 容器里没有桌面会话去填这些字段，原样传给程序会被当成字面量参数。
fn strip_field_codes(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|tok| !(tok.starts_with('%') && tok.len() == 2))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 从 `Exec=` 里取可执行文件名，用于"用户说的是 binary 名"的情况。
fn binary_of(exec: &str) -> String {
    strip_field_codes(exec)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// 按用户给的字符串挑应用：标识 > 全名 > 子串 > 可执行文件名。
fn pick<'a>(entries: &'a [DesktopEntry], query: &str) -> Option<&'a DesktopEntry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    entries
        .iter()
        .find(|e| e.id.to_lowercase() == q)
        .or_else(|| entries.iter().find(|e| e.name.to_lowercase() == q))
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.name.to_lowercase().contains(&q) || e.id.to_lowercase().contains(&q))
        })
        .or_else(|| {
            entries
                .iter()
                .find(|e| binary_of(&e.exec).to_lowercase() == q)
        })
}

fn run(env: &Arc<dyn Environment>, script: &str) -> Result<String> {
    let argv = vec!["sh".to_string(), "-lc".to_string(), script.to_string()];
    let out = env.exec(&argv, ExecOptions::default())?;
    if out.status != 0 {
        anyhow::bail!(
            "容器内命令失败（status={}）：{}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn entries(env: &Arc<dyn Environment>) -> Result<Vec<DesktopEntry>> {
    Ok(parse_entries(&run(env, LIST_SCRIPT)?))
}

/// 一个正在跑的应用：按 pid 聚合窗口。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RunningApp {
    pid: u32,
    /// 窗口类名（`WM_CLASS` 第二项；拿不到时是进程名）。
    class: String,
    /// 进程名（`ps -o comm`）。内核截到 15 字符，当标签用够。
    comm: String,
    windows: usize,
    frontmost: bool,
    title: Option<String>,
    /// 对上号的 `.desktop` 条目 id。对不上就是 `None`——不猜。
    app: Option<String>,
}

/// 容器档位的应用清单：正在跑的（窗口枚举）与能启动的（`.desktop` 条目）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerAppList {
    running: Vec<RunningApp>,
    launchable: Vec<DesktopEntry>,
}

/// 窗口类名对应哪个 `.desktop` 条目。
///
/// 只认**可解释的精确相等**，不做前缀/模糊匹配：
/// 1. 窗口类名 == 条目的 `StartupWMClass`：条目自己声明了这个类名，最权威；
/// 2. 条目没声明 `StartupWMClass` 时，窗口类名 == 条目 `Exec` 的二进制名。
///
/// 条目声明了 `StartupWMClass` 却不是这个窗口的类名时，**不再**拿 `Exec` 的
/// 二进制名去凑：镜像里的 `google-chrome.desktop` 声明 `StartupWMClass=google-chrome`
/// 而 `Exec` 指向 `/usr/bin/chromium`，拿二进制名去凑就会把 `chromium` 窗口说成
/// 「google-chrome 在跑」——猜错比不猜更糟。
///
/// 第 2 条已经覆盖「类名 == `comm` 且 `comm` == 二进制名」：三者相等时类名自然
/// 等于二进制名，不需要再单列一条。
fn match_entry<'a>(entries: &'a [DesktopEntry], window: &Window) -> Option<&'a DesktopEntry> {
    let class = window.class.trim().to_lowercase();
    if class.is_empty() {
        return None;
    }
    entries
        .iter()
        .find(|e| {
            e.startup_wm_class
                .as_deref()
                .map(|declared| declared.trim().to_lowercase() == class)
                .unwrap_or(false)
        })
        .or_else(|| {
            entries
                .iter()
                .filter(|e| e.startup_wm_class.is_none())
                .find(|e| binary_of(&e.exec).to_lowercase() == class)
        })
}

/// 把窗口与条目拼成清单。纯函数，便于单测。
fn build_report(entries: Vec<DesktopEntry>, windows: Vec<Window>) -> ContainerAppList {
    let mut running: Vec<RunningApp> = Vec::new();
    for w in &windows {
        if let Some(app) = running.iter_mut().find(|a| a.pid == w.pid) {
            app.windows += 1;
            // 前台标记与标题都跟着当前活动窗口走。
            if w.active {
                app.frontmost = true;
                app.title = (!w.title.is_empty()).then(|| w.title.clone());
            }
            continue;
        }
        running.push(RunningApp {
            pid: w.pid,
            class: w.class.clone(),
            comm: w.comm.clone(),
            windows: 1,
            frontmost: w.active,
            title: (!w.title.is_empty()).then(|| w.title.clone()),
            app: match_entry(&entries, w).map(|e| e.id.clone()),
        });
    }
    // 前台在前，然后按类名：模型通常先看「现在有什么」。
    running.sort_by(|a, b| {
        b.frontmost
            .cmp(&a.frontmost)
            .then_with(|| a.class.to_lowercase().cmp(&b.class.to_lowercase()))
    });
    ContainerAppList {
        running,
        launchable: entries,
    }
}

impl ContainerAppList {
    pub fn running_count(&self) -> usize {
        self.running.len()
    }

    pub fn launchable_count(&self) -> usize {
        self.launchable.len()
    }

    /// 渲染成两段：`Running`（窗口枚举）与 `Launchable`（`.desktop` 条目）。
    ///
    /// `Running` 段里带 `→ app="<id>"` 的行可以直接拿去 `launch_app`；
    /// `Launchable` 段 `--` 后面那串就是条目 id。对不上号的行不给 `app=`，
    /// 并在段尾说明「有应用在跑但我对不上清单」，免得模型以为清单是完整的。
    pub fn render(&self, goal: &str) -> String {
        let mut out = format!(
            "Goal: {goal}. Listed {} running app(s) and {} launchable app(s).",
            self.running.len(),
            self.launchable.len()
        );

        out.push_str("\n\n");
        if self.running.is_empty() {
            out.push_str("No windows are open.");
        } else {
            let window_count: usize = self.running.iter().map(|app| app.windows).sum();
            out.push_str(&format!("Running (from {window_count} windows):"));
            for app in &self.running {
                out.push_str(&format!(
                    "\n  {} — pid={}, windows={}, class={}",
                    app.comm, app.pid, app.windows, app.class
                ));
                if app.frontmost {
                    out.push_str(" [frontmost]");
                }
                if let Some(id) = &app.app {
                    out.push_str(&format!(" → app=\"{id}\""));
                }
            }
            let unmatched = self.unmatched_classes();
            if !unmatched.is_empty() {
                // 逐条带原因：笼统说「没有条目声明」会把「装了但声明对不上」
                // 误导成「清单里根本没有这个应用」。
                let details: Vec<String> = unmatched
                    .iter()
                    .map(|class| format!("{class} ({})", self.unmatched_reason(class).describe()))
                    .collect();
                out.push_str(&format!(
                    "\nUnmatched window classes: {}.",
                    details.join("; ")
                ));
            }
        }

        if !self.launchable.is_empty() {
            out.push_str("\n\nLaunchable (pass the value after `--` to launch_app's `app`):");
            for entry in &self.launchable {
                out.push_str(&format!("\n  {} -- {}", entry.name, entry.id));
            }
        }

        out.push_str(
            "\n\nAlready-running apps are open — do not launch them again; \
             click their window or take a screenshot to act on them.",
        );
        out.push_str("\nTo open an app that is not running: launch_app(app=\"<value after -->\").");
        out
    }

    /// 跑着但没对上任何条目的窗口类名（按首次出现顺序去重，保留原始大小写）。
    fn unmatched_classes(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for app in self.running.iter().filter(|a| a.app.is_none()) {
            if !out.iter().any(|c: &&str| c.eq_ignore_ascii_case(&app.class)) {
                out.push(app.class.as_str());
            }
        }
        out
    }

    /// 某个未匹配类名对不上清单的原因。
    ///
    /// 候选只按 `Exec` 的二进制名认：声明了 `StartupWMClass` 的条目不可能带着
    /// 同一个类名留到这里（那样 `match_entry` 早就对上了），所以凡是候选，
    /// 一定是「声明了别的类名」。镜像里的 `google-chrome.desktop`
    /// （`Exec=/usr/bin/chromium`、声明 `google-chrome`）配 `chromium` 窗口就是这种。
    fn unmatched_reason(&self, class: &str) -> UnmatchedReason {
        let class = class.trim().to_lowercase();
        self.launchable
            .iter()
            .find_map(|entry| match entry.startup_wm_class.as_deref() {
                Some(declared) if binary_of(&entry.exec).to_lowercase() == class => {
                    Some(UnmatchedReason::DeclaresOther {
                        entry: entry.name.clone(),
                        declared: declared.to_string(),
                    })
                }
                _ => None,
            })
            .unwrap_or(UnmatchedReason::NoReference)
    }
}

/// 未匹配窗口类名的原因，用来告诉模型「清单里没有这个应用」还是
/// 「有条目沾得上这个名字、但它的声明对不上」。
#[derive(Debug, Clone, PartialEq, Eq)]
enum UnmatchedReason {
    /// 没有任何条目的 `Exec` 二进制名是这个类名。
    NoReference,
    /// 有条目的 `Exec` 二进制名就是这个类名，但它声明的 `StartupWMClass` 是另一个。
    DeclaresOther { entry: String, declared: String },
}

impl UnmatchedReason {
    fn describe(&self) -> String {
        match self {
            Self::NoReference => "no installed entry references it".to_string(),
            Self::DeclaresOther { entry, declared } => format!("{entry} declares \"{declared}\""),
        }
    }
}

/// 容器里装了哪些图形应用、现在有哪些在跑。
///
/// `include_all` 在这里没有意义——容器里的 `.desktop` 本来就只有十几个，
/// 不存在宿主那种"只列最近用过的"取舍。
pub fn list_report(env: &Arc<dyn Environment>, _include_all: bool) -> Result<ContainerAppList> {
    let entries = entries(env)?;
    // 窗口枚举失败不该让整张清单失败：装了什么仍然有用。
    let windows = run(env, WINDOW_SCRIPT)
        .map(|text| parse_windows(&text))
        .unwrap_or_default();
    Ok(build_report(entries, windows))
}

/// 在容器桌面里启动应用。
///
/// 用 `setsid` 脱离当前 shell：`docker exec` 的管道一关就会给子进程发信号，
/// 不脱离的话浏览器刚起来就被带走。
pub fn launch(
    env: &Arc<dyn Environment>,
    app: &str,
    _options: AppOpenOptions,
) -> Result<AppOpenResult> {
    let all = entries(env)?;
    let Some(entry) = pick(&all, app) else {
        let names: Vec<&str> = all.iter().map(|e| e.name.as_str()).take(12).collect();
        return Ok(AppOpenResult {
            success: false,
            action: "not_found".to_string(),
            message: format!(
                "容器里没有名为 `{app}` 的应用。可用：{}",
                if names.is_empty() {
                    "（列表为空，镜像可能没装桌面应用）".to_string()
                } else {
                    names.join("、")
                }
            ),
            app_name: None,
        });
    };

    let cmd = strip_field_codes(&entry.exec);
    run(env, &format!("setsid {cmd} >/dev/null 2>&1 & sleep 0.3"))?;

    Ok(AppOpenResult {
        success: true,
        action: "launched".to_string(),
        message: format!("已在容器桌面启动 {}", entry.name),
        app_name: Some(entry.name.clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "chromium\tChromium\tchromium %U\t\n\
xterm\tXTerm\txterm\tXTerm\n\
plank\tPlank\tplank\t\n\
noexec\tBad\t\t\n\
chromium\tChromium 重复\tchromium\t\n";

    #[test]
    fn parses_tab_separated_listing_and_drops_bad_rows() {
        let entries = parse_entries(SAMPLE);
        // 没有 Exec 的行被丢掉；重复 id 只留第一条。
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, "chromium");
        assert_eq!(entries[0].name, "Chromium");
        assert_eq!(entries[0].startup_wm_class, None);
        assert_eq!(entries[1].startup_wm_class.as_deref(), Some("XTerm"));
    }

    #[test]
    fn strips_exec_field_codes() {
        assert_eq!(strip_field_codes("chromium %U"), "chromium");
        assert_eq!(
            strip_field_codes("pcmanfm %f --new-window %i"),
            "pcmanfm --new-window"
        );
    }

    /// 真容器跑一遍：列得出镜像里的应用，启动后进程在容器里。
    #[test]
    #[ignore = "需要本机 docker"]
    fn lists_and_launches_inside_a_real_container() {
        let cfg = crate::env::provider::ProviderConfig {
            tier: Some(crate::env::provider::Tier::Desktop),
            backend: Some(crate::env::provider::Backend::Docker),
            admin_tier: Default::default(),
            sandbox_url: None,
            volume_host_path: None,
            template: Some("pointer-sandbox-desktop:latest".to_string()),
            admins: Vec::new(),
            accounts: Default::default(),
            tier_backends: Default::default(),
            platform: true,
        };
        // 用户 id 每次唯一：容器名按用户派生（`pointer-sbx-u-{user_key}`），写死会让
        // 并行跑的用例共用同一个容器，互相踩。
        let user = crate::test_support::unique_test_user_id("app-access");
        // 容器工作区只接受容器内路径，宿主临时目录会被拒绝；应用清单与工作区无关。
        let env = crate::env::session_env::resolve_session_env(&cfg, "it-app-access", &user, None)
            .expect("resolve")
            .expect("容器环境");

        let report = list_report(&env, true).expect("list");
        assert!(
            report
                .launchable
                .iter()
                .any(|e| e.exec.contains("chromium") || e.id.contains("chromium")),
            "应列出浏览器条目：{:?}",
            report.launchable.iter().map(|e| &e.id).collect::<Vec<_>>()
        );

        // 浏览器（chromium）在跑：Running 段按 pid 聚合窗口，类名对不上任何
        // 条目时必须显式说明，不能静默给一张空清单。
        let launched = launch(&env, "browser", AppOpenOptions::default()).expect("launch browser");
        assert!(launched.success, "启动浏览器失败：{}", launched.message);
        std::thread::sleep(std::time::Duration::from_secs(8));
        let with_browser = list_report(&env, true).expect("list after browser");
        let text = with_browser.render("打开一个网页");
        println!("===== 真机 list_apps（Chrome 在跑）=====\n{text}\n===== end =====");
        let lower = text.to_lowercase();
        assert!(text.contains("Running (from "), "{text}");
        assert!(lower.contains("class=chromium"), "Running 段应有 chromium 窗口：{text}");
        assert!(
            lower.contains("unmatched window classes: chromium"),
            "对不上条目时要显式说明：{text}"
        );
        assert!(
            text.contains("Launchable (pass the value after `--` to launch_app's `app`)"),
            "{text}"
        );

        let res = launch(&env, "xterm", AppOpenOptions::default()).expect("launch");
        assert!(res.success, "启动失败：{}", res.message);

        // 启动后重新列：xterm 必须出现在 Running 段（窗口跟踪走 xdotool + ps），
        // 并且靠 `StartupWMClass=XTerm` 精确对上镜像里的 `debian-xterm` 条目。
        std::thread::sleep(std::time::Duration::from_secs(2));
        let after = list_report(&env, true).expect("list after launch");
        let xterm = after
            .running
            .iter()
            .find(|a| a.class.eq_ignore_ascii_case("xterm"))
            .unwrap_or_else(|| panic!("Running 段里应有 xterm：{}", after.render("x")));
        assert!(xterm.title.is_some(), "应带上窗口标题");
        assert_eq!(
            xterm.app.as_deref(),
            Some("debian-xterm"),
            "xterm 应精确对上 debian-xterm：{}",
            after.render("x")
        );

        std::thread::sleep(std::time::Duration::from_secs(3));
        let argv = vec![
            "sh".to_string(),
            "-lc".to_string(),
            "pgrep -x xterm | head -1".to_string(),
        ];
        let out = env.exec(&argv, ExecOptions::default()).expect("pgrep");
        assert!(
            !String::from_utf8_lossy(&out.stdout).trim().is_empty(),
            "容器里没有 xterm 进程"
        );

        // 清理本用例自己的容器：名字按用户派生，写死会漏删（真实名字是
        // `pointer-sbx-u-{user_key}`，不是会话名）。
        let container =
            crate::env::docker::DockerSpec::container_name_for_identity(&user, "it-app-access");
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", container.as_str()])
            .output();
    }

    #[test]
    fn parses_window_listing_with_class_and_falls_back_to_comm() {
        let windows = parse_windows(
            "75\tchromium\tchromium\t1\tabout:blank - Chromium\n36\tplank\t\t0\tplank\n",
        );
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].pid, 75);
        assert_eq!(windows[0].class, "chromium");
        assert!(windows[0].active);
        assert_eq!(windows[1].class, "plank", "没有 WM_CLASS 时回落进程名");
        assert_eq!(windows[1].title, "plank");
    }

    /// 镜像里的 Chrome 场景：窗口类名 `chromium`，条目 `google-chrome` 声明了
    /// `StartupWMClass=google-chrome`、`Exec` 指向 `/usr/bin/chromium`。
    /// 声明不一致就不拿二进制名去凑：猜错比不猜更糟，要明确告诉模型对不上。
    #[test]
    fn chrome_window_is_reported_as_unmatched_instead_of_guessed() {
        let entries = parse_entries(
            "google-chrome\tGoogle Chrome\t/usr/bin/chromium %U\tgoogle-chrome\n",
        );
        let windows = parse_windows("860\tchrome\tchromium\t1\tNew Tab - Chromium\n");
        let report = build_report(entries, windows);
        assert_eq!(report.running_count(), 1);
        assert_eq!(report.running[0].app, None, "不该把 chromium 窗口说成 google-chrome");
        let text = report.render("open a page");
        assert!(!text.contains("→ app="), "{text}");
        // 文案要说清「有条目沾得上这个类名，但它声明的对不上」，
        // 否则模型会以为清单里没有 Chrome。
        assert!(
            text.contains(
                "Unmatched window classes: chromium (Google Chrome declares \"google-chrome\")."
            ),
            "{text}"
        );
    }

    #[test]
    fn exact_class_match_annotates_the_launch_app_value() {
        let entries = parse_entries("plank\tPlank\tplank\t\n");
        let windows = parse_windows("30\tplank\tplank\t0\tplank\n");
        let report = build_report(entries, windows);
        assert_eq!(report.running[0].app.as_deref(), Some("plank"));
        let text = report.render("open settings");
        assert!(
            text.contains("  plank — pid=30, windows=1, class=plank → app=\"plank\""),
            "{text}"
        );
        assert!(!text.contains("Unmatched window classes"), "{text}");
    }

    #[test]
    fn declared_startup_wm_class_matches_even_when_exec_binary_differs() {
        let entries = parse_entries("debian-xterm\tXTerm\txterm\tXTerm\n");
        let windows = parse_windows("42\txterm\tXTerm\t1\tpointer:~\n");
        let report = build_report(entries, windows);
        assert_eq!(report.running[0].app.as_deref(), Some("debian-xterm"));
    }

    /// 精确相等，不做前缀匹配：`chromium` 不该对上 `chromium-browser`。
    #[test]
    fn class_matching_is_exact_not_prefix() {
        let prefixed = parse_entries("chromium-browser\tChromium\t/usr/bin/chromium-browser %U\t\n");
        let windows = parse_windows("7\tchromium\tchromium\t0\t\n");
        assert_eq!(build_report(prefixed, windows.clone()).running[0].app, None);

        let exact = parse_entries("chromium\tChromium\t/usr/bin/chromium %U\t\n");
        assert_eq!(
            build_report(exact, windows).running[0].app.as_deref(),
            Some("chromium")
        );
    }

    #[test]
    fn aggregates_windows_by_pid_and_marks_frontmost() {
        let windows = parse_windows(
            "9\tchromium\tchromium\t0\tTab A\n\
9\tchromium\tchromium\t1\tTab B\n\
12\tplank\tplank\t0\tplank\n",
        );
        let report = build_report(Vec::new(), windows);
        assert_eq!(report.running_count(), 2);
        let chrome = report.running.iter().find(|a| a.pid == 9).unwrap();
        assert_eq!(chrome.windows, 2);
        assert!(chrome.frontmost);
        assert_eq!(chrome.title.as_deref(), Some("Tab B"));
        // 前台在前：模型先看「现在有什么」。
        assert_eq!(report.running[0].pid, 9);
        // 一个条目都没有时，两段都不能出现 `[]` 这种歧义符号。
        let text = report.render("look around");
        assert!(!text.contains("[]"), "{text}");
        // 多个未匹配类名各自带原因，用 `;` 分隔。
        assert!(
            text.contains(
                "Unmatched window classes: chromium (no installed entry references it); \
                 plank (no installed entry references it)."
            ),
            "{text}"
        );
    }

    /// 多个未匹配类名混着两种原因：各自带自己的说明，用 `;` 分隔。
    #[test]
    fn unmatched_classes_carry_their_own_reason() {
        let entries = parse_entries(
            "google-chrome\tGoogle Chrome\t/usr/bin/chromium %U\tgoogle-chrome\n\
             plank\tPlank\tplank\t\n",
        );
        let windows = parse_windows(
            "860\tchrome\tchromium\t1\tNew Tab\n\
             36\tplank\tplank\t0\tplank\n\
             90\tmystery\tmystery\t0\tmystery\n",
        );
        let report = build_report(entries, windows);
        // 条目按 pid 聚合后按类名排序：chromium、mystery、plank；plank 对上了条目。
        let text = report.render("look around");
        assert!(
            text.contains(
                "Unmatched window classes: chromium (Google Chrome declares \"google-chrome\"); \
                 mystery (no installed entry references it)."
            ),
            "{text}"
        );
        assert!(!text.contains("plank ("), "plank 已对上条目，不该出现在未匹配里: {text}");
    }

    #[test]
    fn no_windows_says_so_and_never_renders_empty_brackets() {
        let entries = parse_entries("plank\tPlank\tplank\t\n");
        let report = build_report(entries, Vec::new());
        let text = report.render("open settings");
        assert!(
            text.contains("Listed 0 running app(s) and 1 launchable app(s)."),
            "{text}"
        );
        assert!(text.contains("No windows are open."), "{text}");
        assert!(!text.contains("[]"), "{text}");
        assert!(text.contains("  Plank -- plank"), "{text}");
    }

    #[test]
    fn header_points_at_the_value_to_pass_as_app() {
        let report = build_report(parse_entries("plank\tPlank\tplank\t\n"), Vec::new());
        let text = report.render("open settings");
        assert!(text.contains("Goal: open settings."), "{text}");
        assert!(
            text.contains("Launchable (pass the value after `--` to launch_app's `app`):"),
            "{text}"
        );
        assert!(
            text.contains("launch_app(app=\"<value after -->\")"),
            "{text}"
        );
    }

    #[test]
    fn picks_by_id_name_substring_or_binary() {
        let entries = parse_entries(SAMPLE);
        assert_eq!(pick(&entries, "xterm").unwrap().id, "xterm");
        assert_eq!(pick(&entries, "chromium").unwrap().id, "chromium");
        assert_eq!(pick(&entries, "XTerm").unwrap().id, "xterm");
        assert_eq!(pick(&entries, "chr").unwrap().id, "chromium");
        assert!(pick(&entries, "photoshop").is_none());
    }
}
