//! 容器桌面的剪贴板读写：走容器内的 `xclip`，不碰 RFB 剪贴板协议。
//!
//! noVNC 的 `clipboardPasteFrom` 只有在客户机声明了「扩展剪贴板（UTF-8）」时才发
//! UTF-8，否则退回 Latin-1，并把 >0xff 的字符一律换成 `?`（`@novnc/novnc/lib/rfb.js`）。
//! 镜像里的 x11vnc 0.9.16 不支持那个扩展，所以中文经 RFB 过去必然变成 `????`。
//!
//! 绕开办法：由服务端在容器里直接读写 X 剪贴板（`DISPLAY` 由环境提供），UTF-8 原样。
//! 文本一律走 **stdin**，绝不拼进命令行——内容来自网页，不可信。

use std::time::Duration;

use anyhow::{bail, Result};

use super::{Environment, ExecOptions};

/// 写剪贴板的固定脚本（无插值）。
///
/// `xclip -i` 读完 stdin 后 **fork 一个常驻进程**当 selection owner（父进程 2ms 就退出），
/// 守护进程继承了本进程的 stdout/stderr；exec 要等这两条管道 EOF 才返回。真镜像实测：
/// `docker exec` 被拖到 ~2s（containerd 侧有兜底），envd 数据面没有那层兜底，一直等到
/// 389s（6 分半）才返回。把守护进程的 stdout/stderr 指到 `/dev/null` 后是 60–90ms。
/// stdin 不动——文本就从那里进来。
///
/// 不用 `-loops 1`：它让 xclip 服务完**第一次粘贴**就退出，剪贴板立刻变空
/// （实测第二次 `xclip -o` 报 `target STRING not available`）。重定向就够，
/// 守护进程照样常驻，可以反复粘贴。
const WRITE_SCRIPT: &str = "exec xclip -selection clipboard -i >/dev/null 2>&1";

/// 剪贴板读写的兜底超时。
///
/// 正常一次写/读是 60–90ms；这道闸门只在「工具永不返回」的异常路径上触发
/// （守护进程握着管道、X 卡死）。超时按错误上报，绝不静默当成功。
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(60);

/// 写入容器剪贴板。文本走 stdin。
pub fn write_clipboard(env: &dyn Environment, text: &str) -> Result<()> {
    write_clipboard_within(env, text, CLIPBOARD_TIMEOUT)
}

fn write_clipboard_within(env: &dyn Environment, text: &str, timeout: Duration) -> Result<()> {
    let argv = vec!["sh".to_string(), "-c".to_string(), WRITE_SCRIPT.to_string()];
    let out = env.exec(
        &argv,
        ExecOptions::new()
            .with_stdin(text.as_bytes().to_vec())
            .with_timeout(timeout),
    )?;
    if out.timed_out {
        bail!(
            "sandbox clipboard write timed out after {timeout:?}（xclip 没返回：\
             守护进程握着管道或 X 无响应）"
        );
    }
    if !out.success() {
        // stderr 被重定向掉了（见 WRITE_SCRIPT），只能报退出码；127 = 镜像里没有 xclip。
        bail!("sandbox clipboard write failed (xclip exit {})", out.status);
    }
    Ok(())
}

/// 读容器剪贴板；没有 selection owner 时返回 `None`。
///
/// 空剪贴板 / 容器里没人复制过东西时 `xclip -o` 退出码非 0——「读不到」不是错误，
/// 调用方据此保留自己手上那份文本（前端保留 RFB 事件文本，agent 端按空串回）。
pub fn read_clipboard_optional(env: &dyn Environment) -> Result<Option<String>> {
    read_clipboard_within(env, CLIPBOARD_TIMEOUT)
}

fn read_clipboard_within(env: &dyn Environment, timeout: Duration) -> Result<Option<String>> {
    let argv = vec![
        "xclip".to_string(),
        "-o".to_string(),
        "-selection".to_string(),
        "clipboard".to_string(),
    ];
    let out = env.exec(&argv, ExecOptions::new().with_timeout(timeout))?;
    if out.timed_out {
        bail!("sandbox clipboard read timed out after {timeout:?}（xclip 没返回）");
    }
    if !out.success() {
        return Ok(None);
    }
    Ok(Some(out.stdout_str()))
}

/// 读容器剪贴板，读不到时按空串处理。
pub fn read_clipboard(env: &dyn Environment) -> Result<String> {
    Ok(read_clipboard_optional(env)?.unwrap_or_default())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::env::LocalEnv;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// 装一个假的 `xclip`：把 stdin 原样落到 `stdin.txt`，把 argv 落到 `argv.txt`。
    ///
    /// 用它验证两件事，且都不需要 docker：文本确实从 stdin 进，命令行里没有文本；
    /// 写失败（退出码非 0）能报出来。
    fn fake_xclip(dir: &Path, exit_code: i32) -> std::path::PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = bin.join("xclip");
        let mut file = std::fs::File::create(&script).unwrap();
        writeln!(
            file,
            "#!/bin/sh\ncat > \"{stdin}\"\nprintf '%s\\n' \"$@\" > \"{argv}\"\nexit {exit_code}",
            stdin = dir.join("stdin.txt").display(),
            argv = dir.join("argv.txt").display(),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    /// `PATH` 换成只有假 xclip 的目录（加回系统目录，`sh` 还要用）。
    fn with_fake_path<T>(bin: &Path, f: impl FnOnce() -> T) -> T {
        let _lock = crate::test_support::path_env_lock();
        let original = std::env::var("PATH").unwrap_or_default();
        std::env::set_var(
            "PATH",
            format!("{}:/bin:/usr/bin:/usr/local/bin", bin.display()),
        );
        let result = f();
        std::env::set_var("PATH", original);
        result
    }

    /// 文本里有 shell 元字符也必须原样进剪贴板：它走 stdin，不参与命令行解析。
    #[test]
    fn write_sends_text_through_stdin_not_argv() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_xclip(dir.path(), 0);
        let env = LocalEnv::new(dir.path());
        let text = "协和医院报销; rm -rf /tmp/pointer-should-not-exist\n$(whoami) `id`";

        with_fake_path(&bin, || write_clipboard(&env, text)).expect("写入应成功");

        let written = std::fs::read_to_string(dir.path().join("stdin.txt")).unwrap();
        assert_eq!(written, text, "stdin 必须原样收到文本（含中文与 shell 元字符）");

        let argv = std::fs::read_to_string(dir.path().join("argv.txt")).unwrap();
        assert_eq!(argv.trim(), "-selection\nclipboard\n-i", "参数里只该有固定选项");
        assert!(!argv.contains("协和"), "文本不能进命令行: {argv}");
        assert!(!argv.contains("rm -rf"), "文本不能进命令行: {argv}");
    }

    /// xclip 失败（镜像里没有 / X 不通）必须报错，不能静默当成写成功。
    #[test]
    fn write_reports_xclip_failure() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_xclip(dir.path(), 3);
        let env = LocalEnv::new(dir.path());

        let err = with_fake_path(&bin, || write_clipboard(&env, "中文"))
            .expect_err("xclip 退出码非 0 必须报错");
        assert!(err.to_string().contains("exit 3"), "{err}");
    }

    /// 空剪贴板（没有 selection owner）返回空串，不是错误。
    #[test]
    fn read_returns_empty_string_without_selection_owner() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_xclip(dir.path(), 1);
        let env = LocalEnv::new(dir.path());

        let text = with_fake_path(&bin, || read_clipboard(&env)).expect("空剪贴板不是错误");
        assert_eq!(text, "");
    }

    /// 装一个**会 fork 守护进程**的假 `xclip`：复刻真 xclip 0.13 的行为——
    /// 读完 stdin 立刻 fork 一个常驻进程（selection owner），父进程马上退出，
    /// 而那个守护进程继承着 stdout/stderr。
    ///
    /// 这就是卡死的根因：exec 要等管道 EOF，守护进程不退出就永远等不到。
    fn fake_xclip_with_daemon(dir: &Path) -> std::path::PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = bin.join("xclip");
        let mut file = std::fs::File::create(&script).unwrap();
        writeln!(
            file,
            "#!/bin/sh\ncat > \"{stdin}\"\nprintf '%s\\n' \"$@\" > \"{argv}\"\n\
             # 常驻守护进程：持有继承来的 stdout/stderr，20 秒后才退\n(sleep 20) &\nexit 0",
            stdin = dir.join("stdin.txt").display(),
            argv = dir.join("argv.txt").display(),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    /// 写剪贴板必须**立刻**返回，不能等 xclip 守护进程退出。
    ///
    /// 回归用例：旧写法直接 exec `xclip -i`，守护进程握着管道，exec 一直等 EOF
    /// （真机 389s）。这里 10s 内没回来就算失败——用线程 + `recv_timeout`，
    /// 卡死时测试会失败而不是把测试进程挂住。
    #[test]
    fn write_returns_without_waiting_for_the_selection_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_xclip_with_daemon(dir.path());
        let env = LocalEnv::new(dir.path());
        let text = "协和医院报销（守护进程不该拖住 exec）";

        let result = with_fake_path(&bin, move || {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(write_clipboard(&env, text));
            });
            rx.recv_timeout(Duration::from_secs(10))
        });
        let out = result.expect("写剪贴板必须立即返回，不能等 xclip 守护进程的管道 EOF");
        out.expect("写入应成功");

        let written = std::fs::read_to_string(dir.path().join("stdin.txt")).unwrap();
        assert_eq!(written, text, "重定向不能影响 stdin：文本必须原样到 xclip");
    }

    /// 真卡住时（xclip 在前台不返回）必须按超时报错，不能静默、不能等到底。
    ///
    /// 用 300ms 的超时入口跑同一条代码路径，验证错误信息里明确写着 timed out。
    #[test]
    fn write_reports_timeout_instead_of_waiting_forever() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = bin.join("xclip");
        // 写脚本的句柄必须在 exec 之前关掉：Linux 上 exec 一个「仍被本进程以写方式
        // 打开」的文件会返回 ETXTBSY，`sh` 于是报 exit 126，用例还没走到超时闸门就
        // 先失败。macOS 不校验这个，本地看不出来——所以用一个块把句柄的生命周期钉死，
        // 别让它活到下面 exec 的时候。
        {
            let mut file = std::fs::File::create(&script).unwrap();
            // 前台不返回：exec 只能靠超时闸门收场。
            writeln!(file, "#!/bin/sh\nsleep 30").unwrap();
        }
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = LocalEnv::new(dir.path());
        let err = with_fake_path(&bin, || {
            write_clipboard_within(&env, "中文", Duration::from_millis(300))
        })
        .expect_err("xclip 不返回时必须报超时");
        let msg = format!("{err:#}");
        assert!(msg.contains("timed out"), "错误信息要写明超时: {msg}");
    }
}
