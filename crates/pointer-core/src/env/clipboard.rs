//! 容器桌面的剪贴板读写：走容器内的 `xclip`，不碰 RFB 剪贴板协议。
//!
//! noVNC 的 `clipboardPasteFrom` 只有在客户机声明了「扩展剪贴板（UTF-8）」时才发
//! UTF-8，否则退回 Latin-1，并把 >0xff 的字符一律换成 `?`（`@novnc/novnc/lib/rfb.js`）。
//! 镜像里的 x11vnc 0.9.16 不支持那个扩展，所以中文经 RFB 过去必然变成 `????`。
//!
//! 绕开办法：由服务端在容器里直接读写 X 剪贴板（`DISPLAY` 由环境提供），UTF-8 原样。
//! 文本一律走 **stdin**，绝不拼进命令行——内容来自网页，不可信。

use anyhow::{bail, Result};

use super::{Environment, ExecOptions};

/// 写剪贴板的固定脚本（无插值）。
///
/// `xclip -i` 读完 stdin 后会 fork 一个常驻进程当 selection owner，并继承本进程的
/// stdout/stderr；exec 要等这两条管道 EOF 才返回（实测 2 秒），重定向到 /dev/null
/// 后是毫秒级。stdin 不动——文本就从那里进来。
const WRITE_SCRIPT: &str = "exec xclip -selection clipboard -i >/dev/null 2>&1";

/// 写入容器剪贴板。文本走 stdin。
pub fn write_clipboard(env: &dyn Environment, text: &str) -> Result<()> {
    let argv = vec!["sh".to_string(), "-c".to_string(), WRITE_SCRIPT.to_string()];
    let out = env.exec(&argv, ExecOptions::new().with_stdin(text.as_bytes().to_vec()))?;
    if !out.success() {
        // stderr 被重定向掉了（见 WRITE_SCRIPT），只能报退出码；127 = 镜像里没有 xclip。
        bail!("sandbox clipboard write failed (xclip exit {})", out.status);
    }
    Ok(())
}

/// 读容器剪贴板。
///
/// 没有 selection owner（空剪贴板 / 容器里没人复制过东西）时 `xclip -o` 退出码非 0，
/// 这里按空串处理——「读不到」不是错误，前端据此保留 RFB 事件里那份文本。
pub fn read_clipboard(env: &dyn Environment) -> Result<String> {
    let argv = vec![
        "xclip".to_string(),
        "-o".to_string(),
        "-selection".to_string(),
        "clipboard".to_string(),
    ];
    let out = env.exec(&argv, ExecOptions::new())?;
    if !out.success() {
        return Ok(String::new());
    }
    Ok(out.stdout_str())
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
}
