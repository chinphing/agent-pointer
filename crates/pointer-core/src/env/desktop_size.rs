//! 容器桌面分辨率：由服务端在容器里跑 `xrandr --fb WxH`。
//!
//! 为什么不是客户端发 SetDesktopSize：Xvfb 只注册了一个 1920×1080 模式，x11vnc 收到
//! 客户端的改尺寸请求会直接回 `Sending rfbEncodingExtDesktopSize for size (1920x1080)
//! resize prohibited`，noVNC 之后就不再发请求了（实测）。服务端直接改 framebuffer 则
//! 没有这个限制：`xrandr --fb 1200x700` 之后 x11vnc 日志出现
//! `check_xrandr_event: current WxH: 1200x700`，并把新尺寸广播给所有客户端。
//!
//! `DISPLAY` 由 [`Environment::exec`] 的默认环境注入（desktop 档位是 `:99`），这里不手写。

use anyhow::{bail, Result};

use super::{Environment, ExecOptions};

/// Xvfb 启动分辨率，同时也是**上限**：`docker/entrypoint-container.sh` 里
/// `Xvfb :99 -screen 0 ${WIDTH}x${HEIGHT}x24`，`WIDTH`/`HEIGHT` 默认 1920/1080
/// （代码里没有任何地方覆盖 `SCREEN_WIDTH`/`SCREEN_HEIGHT`）。`xrandr --fb` 超过
/// 这个尺寸会失败（`screen cannot be larger than 1920x1080`）。
pub const MAX_WIDTH: u32 = 1920;
pub const MAX_HEIGHT: u32 = 1080;

/// 默认分辨率：面板卸载/断开时恢复成它，免得 agent 之后 `computer` 截图拿到一个小桌面。
pub const DEFAULT_WIDTH: u32 = MAX_WIDTH;
pub const DEFAULT_HEIGHT: u32 = MAX_HEIGHT;

/// 下限：再小就放不下一个窗口；面板塌陷（标签页切走 / 折叠）时会读到 0×0。
pub const MIN_WIDTH: u32 = 320;
pub const MIN_HEIGHT: u32 = 240;

/// 把请求尺寸夹进可用范围。
///
/// `None` = 尺寸本身不合法（非正数），调用方应当回 400 而不是替用户猜一个值。
/// 超出上限是**正常请求**（面板比 Xvfb 上限大），夹到上限即可。
pub fn clamp_size(width: i64, height: i64) -> Option<(u32, u32)> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let width = (width as u64).clamp(MIN_WIDTH as u64, MAX_WIDTH as u64) as u32;
    let height = (height as u64).clamp(MIN_HEIGHT as u64, MAX_HEIGHT as u64) as u32;
    Some((width, height))
}

/// 解析 `xrandr --current` 的首行：
/// `Screen 0: minimum 1 x 1, current 1200 x 700, maximum 1920 x 1080`。
///
/// 只认 `current` 后面那对数字，其它字段（minimum / maximum）不参与判断。
pub fn parse_current_size(text: &str) -> Option<(u32, u32)> {
    let line = text.lines().next()?;
    let rest = line.split("current ").nth(1)?;
    let mut parts = rest.split_whitespace();
    let width = parts.next()?.parse().ok()?;
    if parts.next()? != "x" {
        return None;
    }
    let height = parts.next()?.trim_end_matches(',').parse().ok()?;
    Some((width, height))
}

/// 读当前 framebuffer 尺寸。读不到（镜像没有 xrandr / X 没起来 / 输出格式不认识）返回
/// `None`——调用方当作「不知道当前尺寸」，照常下发，不因此拒绝请求。
pub fn current_size(env: &dyn Environment) -> Option<(u32, u32)> {
    let argv = vec!["xrandr".to_string(), "--current".to_string()];
    let out = env.exec(&argv, ExecOptions::new()).ok()?;
    if !out.success() {
        return None;
    }
    parse_current_size(&out.stdout_str())
}

/// 直接改 framebuffer 尺寸（不查当前值）。失败带上 xrandr 自己的 stderr——
/// 「容器没起 / X 不通 / 超过上限」要能从错误里读出来。
pub fn set_size(env: &dyn Environment, width: u32, height: u32) -> Result<()> {
    let argv = vec![
        "xrandr".to_string(),
        "--fb".to_string(),
        format!("{width}x{height}"),
    ];
    let out = env.exec(&argv, ExecOptions::new())?;
    if !out.success() {
        let stderr = out.stderr_str();
        let stderr = stderr.trim();
        bail!(
            "sandbox desktop resize to {width}x{height} failed (xrandr exit {}): {}",
            out.status,
            if stderr.is_empty() { "-" } else { stderr }
        );
    }
    Ok(())
}

/// 幂等改尺寸：已经是目标尺寸就什么都不做。
///
/// 面板会防抖，但接口自己也要幂等——每次 `xrandr --fb` 都会让 x11vnc 给所有客户端
/// 重发一遍桌面尺寸，画面闪一下，没必要为了同一个尺寸闪。
///
/// 返回值：`true` = 真的执行了 `xrandr --fb`，`false` = 本来就是这个尺寸。
pub fn resize(env: &dyn Environment, width: u32, height: u32) -> Result<bool> {
    if current_size(env) == Some((width, height)) {
        return Ok(false);
    }
    set_size(env, width, height)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xrandr_current_first_line() {
        // 真容器里的输出（`xrandr --current`，Xvfb 1920x1080 上改到 1200x700 后）
        let text = "Screen 0: minimum 1 x 1, current 1200 x 700, maximum 1920 x 1080\nscreen connected\n   1920x1080      0.00  \n";
        assert_eq!(parse_current_size(text), Some((1200, 700)));
        assert_eq!(
            parse_current_size("Screen 0: minimum 1 x 1, current 1920 x 1080, maximum 1920 x 1080"),
            Some((1920, 1080))
        );
        // 认不出来就是 None（调用方照常下发），不能瞎猜一个尺寸
        assert_eq!(parse_current_size(""), None);
        assert_eq!(parse_current_size("no screen here"), None);
    }

    #[test]
    fn clamps_into_xvfb_range() {
        // 正常尺寸原样通过
        assert_eq!(clamp_size(1200, 700), Some((1200, 700)));
        // 面板比 Xvfb 上限大：夹到上限（xrandr --fb 超上限会直接失败）
        assert_eq!(clamp_size(2560, 1440), Some((MAX_WIDTH, MAX_HEIGHT)));
        // 太小：夹到下限（再小就放不下窗口了）
        assert_eq!(clamp_size(100, 100), Some((MIN_WIDTH, MIN_HEIGHT)));
        // 非正数是非法请求，不替用户猜
        assert_eq!(clamp_size(0, 700), None);
        assert_eq!(clamp_size(1200, 0), None);
        assert_eq!(clamp_size(-5, 700), None);
    }

    #[cfg(unix)]
    mod with_fake_xrandr {
        use super::*;
        use crate::env::LocalEnv;
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;

        /// 装一个假的 `xrandr`：`--fb` 时把新尺寸记进 state 文件，`--current` 时按
        /// 真 xrandr 的格式回报；所有调用参数落到 `argv.txt`。不需要 docker。
        fn fake_xrandr(dir: &Path) -> std::path::PathBuf {
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let script = bin.join("xrandr");
            let state = dir.join("current.txt");
            let argv = dir.join("argv.txt");
            let mut file = std::fs::File::create(&script).unwrap();
            writeln!(
                file,
                r#"#!/bin/sh
printf '%s\n' "$*" >> "{argv}"
if [ "$1" = "--current" ]; then
  if [ -f "{state}" ]; then cat "{state}"; else echo "Screen 0: minimum 1 x 1, current 1920 x 1080, maximum 1920 x 1080"; fi
  exit 0
fi
if [ "$1" = "--fb" ]; then
  w="${{2%x*}}"; h="${{2#*x}}"
  if [ "$w" -gt 1920 ] || [ "$h" -gt 1080 ]; then
    echo "xrandr: screen cannot be larger than 1920x1080 (desired size ${{2}})" >&2
    exit 1
  fi
  echo "Screen 0: minimum 1 x 1, current $w x $h, maximum 1920 x 1080" > "{state}"
  exit 0
fi
exit 0
"#,
                argv = argv.display(),
                state = state.display(),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            bin
        }

        fn with_fake_path<T>(bin: &Path, f: impl FnOnce() -> T) -> T {
            let _lock = crate::test_support::path_env_lock();
            let original = std::env::var("PATH").unwrap_or_default();
            std::env::set_var("PATH", format!("{}:/bin:/usr/bin", bin.display()));
            let result = f();
            std::env::set_var("PATH", original);
            result
        }

        fn fb_calls(dir: &Path) -> usize {
            std::fs::read_to_string(dir.join("argv.txt"))
                .unwrap_or_default()
                .lines()
                .filter(|line| line.starts_with("--fb "))
                .count()
        }

        /// 改尺寸要真的落到 `xrandr --fb WxH`，且尺寸是单独一个参数（不拼 shell）。
        #[test]
        fn resize_runs_xrandr_fb() {
            let dir = tempfile::tempdir().unwrap();
            let bin = fake_xrandr(dir.path());
            let env = LocalEnv::new(dir.path());

            let applied = with_fake_path(&bin, || resize(&env, 1200, 700)).expect("改尺寸应成功");
            assert!(applied, "尺寸不同时必须执行 xrandr --fb");
            let argv = std::fs::read_to_string(dir.path().join("argv.txt")).unwrap();
            assert!(argv.contains("--fb 1200x700"), "{argv}");
        }

        /// 同一尺寸重复请求不重复执行——否则每次都会让所有客户端重绘一遍。
        #[test]
        fn resize_is_idempotent() {
            let dir = tempfile::tempdir().unwrap();
            let bin = fake_xrandr(dir.path());
            let env = LocalEnv::new(dir.path());

            assert!(with_fake_path(&bin, || resize(&env, 1200, 700)).unwrap());
            assert!(
                !with_fake_path(&bin, || resize(&env, 1200, 700)).unwrap(),
                "已是目标尺寸，不该再执行"
            );
            assert_eq!(fb_calls(dir.path()), 1);
        }

        /// 容器里 xrandr 失败必须报错，并把 xrandr 自己的话带出来（不吞成成功）。
        #[test]
        fn resize_reports_xrandr_failure() {
            let dir = tempfile::tempdir().unwrap();
            let bin = fake_xrandr(dir.path());
            let env = LocalEnv::new(dir.path());

            let err = with_fake_path(&bin, || set_size(&env, 2000, 1200)).expect_err("超上限必须报错");
            let msg = format!("{err:#}");
            assert!(msg.contains("2000x1200"), "{msg}");
            assert!(msg.contains("cannot be larger"), "要带上 xrandr 的原文: {msg}");
        }
    }
}
