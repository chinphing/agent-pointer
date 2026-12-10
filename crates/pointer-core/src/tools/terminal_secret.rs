//! 终端口令投递：把「ssh 要的口令」变成子进程能拿到的形式。
//!
//! 两种通道，差别只在口令**怎么到 helper 手里**：
//!
//! - [`FileSecretDelivery`]：口令预写进一个 0600 文件，helper 脚本 `cat` 出来。
//!   任何能写 scratch 目录的档位都可用（local / 容器），也不要求 UI 在场。
//! - [`SocketSecretDelivery`]：helper 脚本回连宿主 Unix socket，口令由 UI 输入后
//!   一次性送进去。只有 local 档位能用——socket 建在宿主上，容器里没有这个 inode。
//!
//! 档位选择：local 走 socket（口令不落盘，用户弹框后一次性送进去）；容器走 file
//! （容器里连不回宿主 socket），并且是在 PTY 打不开、只能退回管道时的兜底。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Result};
use log::{info, warn};

use crate::env::{EnvKind, Environment, ExecOptions};

/// file 版 helper 从哪个环境变量拿口令文件路径。
pub const SECRET_ENV_KEY: &str = "POINTER_ASKPASS_SECRET";

/// file 版 helper：等口令文件出现，再把内容原样吐到 stdout。
///
/// 不依赖 python——容器镜像里 python3 不一定有。等待是必要的：容器兜底路径里
/// 弹框可能在 `spawn` 之后才拿到口令，文件会比 helper 晚落地；上限 120 秒
/// （`sleep 1` 轮询，busybox 不一定支持小数秒），超时退出 1 让 ssh 自己报错。
const FILE_ASKPASS_HELPER: &str = "#!/bin/sh\n\
# 口令文件可能晚于本脚本出现，等它非空再输出（最多 120 秒）。\n\
i=0\n\
while [ ! -s \"$POINTER_ASKPASS_SECRET\" ]; do\n\
  i=$((i+1))\n\
  if [ \"$i\" -ge 120 ]; then exit 1; fi\n\
  sleep 1\n\
done\n\
exec cat \"$POINTER_ASKPASS_SECRET\"\n";

/// 口令投递：在某个执行环境里把口令变成子进程能拿到的形式。
pub trait SecretDelivery: Send + Sync {
    /// 落地 helper（file 版还包括口令文件），返回随作用域回收的守卫。
    ///
    /// `secret` 只有 file 版用到：socket 版的口令是建桥之后由 UI 经 socket 送进去的，
    /// 参数保留是为了两种实现共用同一套调用契约。
    fn prepare(&self, env: Arc<dyn Environment>, secret: &str) -> Result<SecretGuard>;
}

/// `prepare` 的产物：注入子进程的环境变量 + 需要回收的文件。
///
/// 回收挂在 `Drop` 上：终端工具在子进程退出后直接丢守卫，不用自己记着删了什么，
/// 也不会因为某条错误分支提前返回就把口令文件留在盘上。
pub struct SecretGuard {
    env: Arc<dyn Environment>,
    env_pairs: Vec<(String, String)>,
    paths: Vec<PathBuf>,
    /// socket 版：监听线程与接收端，随守卫一起释放。
    #[cfg(unix)]
    bridge: Option<super::terminal_askpass::AskpassBridge>,
}

impl SecretGuard {
    fn new(
        env: Arc<dyn Environment>,
        env_pairs: Vec<(String, String)>,
        paths: Vec<PathBuf>,
    ) -> Self {
        Self {
            env,
            env_pairs,
            paths,
            #[cfg(unix)]
            bridge: None,
        }
    }

    /// 要注入子进程的环境变量（`SSH_ASKPASS` / `SSH_ASKPASS_REQUIRE` / 口令位置 / `DISPLAY`）。
    pub fn env_pairs(&self) -> &[(String, String)] {
        &self.env_pairs
    }

    /// 守卫负责回收的文件（helper、口令文件）。主要给测试与排查用。
    ///
    /// socket 不在里面：它由 [`super::terminal_askpass::AskpassBridge`] 自己在析构时删
    /// （可能落在宿主临时目录，路径表管不到）。
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// socket 版的实际 socket 路径（测试与排查用）；file 版为 `None`。
    #[cfg(unix)]
    pub fn askpass_socket_path(&self) -> Option<&Path> {
        self.bridge.as_ref().map(|bridge| bridge.socket_path())
    }

    /// socket 版：helper 回连时取一次连接（非阻塞）。
    ///
    /// 终端循环靠它发现「ssh 现在要口令了」，再弹框把口令经
    /// [`super::terminal_askpass::deliver_askpass_password`] 送进这条连接。
    /// file 版没有回连通道，恒为 `None`。
    #[cfg(unix)]
    pub fn try_accept_askpass_connection(&self) -> Option<std::os::unix::net::UnixStream> {
        self.bridge.as_ref()?.try_accept_connection()
    }
}

impl Drop for SecretGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            // 删不掉只告警：守卫正在析构，报错没人接；留着一条日志好查「谁没清干净」。
            if let Err(err) = self.env.remove_file(path) {
                warn!(
                    "terminal secret: cleanup failed path={} err={err}",
                    path.display()
                );
            }
        }
        // 监听线程随桥释放（socket 文件上面已经删掉，之后连不上）。
        #[cfg(unix)]
        {
            self.bridge.take();
        }
        info!("terminal secret: cleaned files={}", self.paths.len());
    }
}

/// 口令预写文件：helper 读一个 0600 文件。
pub struct FileSecretDelivery;

impl SecretDelivery for FileSecretDelivery {
    fn prepare(&self, env: Arc<dyn Environment>, secret: &str) -> Result<SecretGuard> {
        let dir = env.scratch_dir();
        env.create_dir_all(&dir)?;
        let tag = uuid::Uuid::new_v4();
        let helper_path = dir.join(format!("pointer-askpass-{tag}.sh"));
        let secret_path = dir.join(format!("pointer-secret-{tag}"));

        // 中途失败要把已经落地的删掉：口令文件留在盘上比「这次没投递成功」严重得多。
        if let Err(err) = write_file_delivery(&env, &helper_path, &secret_path, secret) {
            for path in [&helper_path, &secret_path] {
                let _ = env.remove_file(path);
            }
            return Err(err);
        }

        let env_pairs = vec![
            ("SSH_ASKPASS".to_string(), helper_path.display().to_string()),
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            (SECRET_ENV_KEY.to_string(), secret_path.display().to_string()),
            // OpenSSH 某些构建即使有 ASKPASS_REQUIRE=force 也会看 DISPLAY。
            ("DISPLAY".to_string(), ":0".to_string()),
        ];
        info!("terminal secret: prepared file delivery dir={}", dir.display());
        Ok(SecretGuard::new(
            env,
            env_pairs,
            vec![helper_path, secret_path],
        ))
    }
}

fn write_file_delivery(
    env: &Arc<dyn Environment>,
    helper_path: &Path,
    secret_path: &Path,
    secret: &str,
) -> Result<()> {
    env.write_file(helper_path, FILE_ASKPASS_HELPER.as_bytes())?;
    env.set_executable(helper_path)?;
    env.write_file(secret_path, secret.as_bytes())?;
    tighten_secret_permissions(env, secret_path);
    Ok(())
}

/// 把口令文件收紧到 0600。
///
/// `write_file` 只给 umask 默认位（通常 0644），同机其它用户能读。`Environment` 没有
/// 权限位 API，所以两端都用 `chmod` 兜底；失败只告警——文件已经在盘上了，这里报错
/// 只会让调用方拿不到守卫，等于没人删它。
#[cfg(unix)]
fn tighten_secret_permissions(env: &Arc<dyn Environment>, secret_path: &Path) {
    let argv = vec![
        "chmod".to_string(),
        "600".to_string(),
        secret_path.display().to_string(),
    ];
    match env.exec(&argv, ExecOptions::default()) {
        Ok(out) if out.status == 0 => {}
        Ok(out) => warn!(
            "terminal secret: chmod failed status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(err) => warn!("terminal secret: chmod failed err={err}"),
    }
}

#[cfg(not(unix))]
fn tighten_secret_permissions(_env: &Arc<dyn Environment>, _secret_path: &Path) {}

/// socket 版的口令通道：helper 回连宿主 socket，口令在 UI 里输入后一次性送进去。
pub struct SocketSecretDelivery;

/// socket 桥能不能建在这个档位上。
///
/// 只有 local：socket 是宿主文件系统里的 inode，容器 / 远端档位的 helper 连不回来。
fn require_local_socket_env(kind: EnvKind) -> Result<()> {
    if kind == EnvKind::Local {
        return Ok(());
    }
    bail!(
        "socket 口令投递只支持 local 档位（当前 {}），容器请用 FileSecretDelivery",
        kind.as_str()
    )
}

impl SecretDelivery for SocketSecretDelivery {
    fn prepare(&self, env: Arc<dyn Environment>, _secret: &str) -> Result<SecretGuard> {
        require_local_socket_env(env.kind())?;

        #[cfg(unix)]
        {
            let helper_path = super::terminal_askpass::write_helper_script(&env)?;
            let bridge = match super::terminal_askpass::AskpassBridge::start_with_env(env.clone()) {
                Ok(bridge) => bridge,
                Err(err) => {
                    // 桥没建起来，helper 也不能留在盘上。
                    let _ = env.remove_file(&helper_path);
                    return Err(err);
                }
            };
            let env_pairs = bridge.env_pairs(&helper_path);
            // socket 由桥自己回收：它可能落在宿主临时目录（SUN_LEN 兜底），
            // 那个位置不在会话路径表里，`env.remove_file` 会被拒。
            let mut guard = SecretGuard::new(env, env_pairs, vec![helper_path]);
            guard.bridge = Some(bridge);
            info!("terminal secret: prepared socket delivery");
            Ok(guard)
        }

        #[cfg(not(unix))]
        {
            let _ = env;
            bail!("socket 口令投递仅支持 unix 宿主")
        }
    }
}

#[cfg(test)]
// 测试代码直接建宿主临时目录（clippy.toml 规定的例外写法）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
mod tests {
    use super::*;
    use crate::env::LocalEnv;

    /// 用户会话形态的 local 环境：home / data / workspace 三棵真目录。
    fn user_env(tmp: &Path) -> Arc<dyn Environment> {
        let home = tmp.join("home");
        let data = tmp.join("data");
        let workspace = tmp.join("workspace");
        for dir in [&home, &data, &workspace] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        Arc::new(LocalEnv::for_user(&home, &data, &workspace))
    }

    /// 权限位只在 unix 上有意义（Windows 的 `set_executable` 是 no-op）。
    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    fn env_pair<'a>(guard: &'a SecretGuard, key: &str) -> &'a str {
        guard
            .env_pairs()
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .unwrap_or_else(|| panic!("缺环境变量 {key}"))
    }

    /// 用户会话的 scratch 必须在可写挂载内：宿主临时目录不在路径表里，写进去会被拒。
    #[test]
    fn scratch_dir_sits_under_the_writable_data_root() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = user_env(tmp.path());

        let scratch = env.scratch_dir();
        assert_eq!(scratch, env.data_root().join("tmp"));
        assert!(
            scratch.starts_with(env.data_root()),
            "scratch 必须落在 data 根下：{}",
            scratch.display()
        );
        // 能被同一个环境写：越界的话这里会直接报错。
        env.write_file(&scratch.join("probe.txt"), b"ok")
            .expect("scratch writable");
        env.remove_file(&scratch.join("probe.txt")).expect("cleanup");
    }

    /// 整机直通（没有 data 根）退到系统临时目录。
    #[test]
    fn scratch_dir_falls_back_to_the_host_temp_dir_without_a_data_root() {
        let tmp = tempfile::tempdir().expect("tmp");
        let env = LocalEnv::new(tmp.path());
        assert_eq!(env.scratch_dir(), std::env::temp_dir());
    }

    /// file 版：helper 可执行、口令文件 0600、四项环境变量齐全。
    #[test]
    fn file_delivery_writes_helper_and_secret() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = user_env(tmp.path());

        let guard = FileSecretDelivery
            .prepare(env.clone(), "s3cr3t-pass")
            .expect("prepare");

        let helper = PathBuf::from(env_pair(&guard, "SSH_ASKPASS"));
        let secret_file = PathBuf::from(env_pair(&guard, SECRET_ENV_KEY));
        assert!(env.exists(&helper), "helper 必须落地");
        assert!(env.exists(&secret_file), "口令文件必须落地");
        assert_eq!(guard.paths(), &[helper.clone(), secret_file.clone()]);

        let helper_text = env.read_to_string(&helper).expect("read helper");
        assert!(helper_text.starts_with("#!/bin/sh"), "helper 要有 shebang");
        assert!(
            helper_text.contains(SECRET_ENV_KEY),
            "helper 要按环境变量取口令文件"
        );
        // 权限位只在 unix 上成立（Windows 的 set_executable 是 no-op）。
        #[cfg(unix)]
        {
            assert_eq!(mode_of(&helper) & 0o100, 0o100, "helper 必须可执行");
            assert_eq!(mode_of(&secret_file), 0o600, "口令文件必须是 0600");
        }

        assert_eq!(env.read_to_string(&secret_file).expect("read secret"), "s3cr3t-pass");


        assert_eq!(env_pair(&guard, "SSH_ASKPASS_REQUIRE"), "force");
        assert_eq!(env_pair(&guard, "DISPLAY"), ":0");
        assert_eq!(guard.env_pairs().len(), 4, "注入的变量就这四项");
    }

    /// 守卫析构要把 helper 和口令文件都删掉。
    #[test]
    fn file_delivery_removes_both_files_on_drop() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = user_env(tmp.path());

        let (helper, secret_file) = {
            let guard = FileSecretDelivery
                .prepare(env.clone(), "drop-me")
                .expect("prepare");
            let helper = PathBuf::from(env_pair(&guard, "SSH_ASKPASS"));
            let secret_file = PathBuf::from(env_pair(&guard, SECRET_ENV_KEY));
            assert!(env.exists(&helper) && env.exists(&secret_file));
            (helper, secret_file)
        };

        assert!(!env.exists(&helper), "helper 必须回收");
        assert!(!env.exists(&secret_file), "口令文件必须回收");
    }

    /// 每次投递用新文件名：并发两个终端不会互相踩到对方的口令文件。
    #[test]
    fn file_delivery_uses_a_fresh_path_per_prepare() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = user_env(tmp.path());

        let first = FileSecretDelivery.prepare(env.clone(), "a").expect("prepare");
        let second = FileSecretDelivery.prepare(env.clone(), "b").expect("prepare");
        assert_ne!(
            PathBuf::from(env_pair(&first, SECRET_ENV_KEY)),
            PathBuf::from(env_pair(&second, SECRET_ENV_KEY)),
            "两次投递不能共用口令文件"
        );
        assert_eq!(env.read_to_string(&PathBuf::from(env_pair(&first, SECRET_ENV_KEY))).expect("a"), "a");
        assert_eq!(env.read_to_string(&PathBuf::from(env_pair(&second, SECRET_ENV_KEY))).expect("b"), "b");
    }

    /// socket 版要能真跑通：helper 回连 → 守卫取到连接 → 口令写进去 → 读回来。
    #[cfg(unix)]
    #[test]
    fn socket_delivery_round_trips_the_password() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = user_env(tmp.path());

        let guard = SocketSecretDelivery.prepare(env.clone(), "").expect("prepare");
        let helper = PathBuf::from(env_pair(&guard, "SSH_ASKPASS"));
        assert!(env.exists(&helper), "helper 必须落地");
        let helper_text = env.read_to_string(&helper).expect("read helper");
        assert!(
            helper_text.contains("POINTER_ASKPASS_SOCKET"),
            "socket 版 helper 要按环境变量回连"
        );
        // paths 只登记 helper；socket 由桥自己删。
        let socket_path = guard
            .askpass_socket_path()
            .expect("socket 版守卫要能报出 socket 路径")
            .to_path_buf();

        let mut client = UnixStream::connect(&socket_path).expect("connect");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut accepted = None;
        while Instant::now() < deadline {
            if let Some(stream) = guard.try_accept_askpass_connection() {
                accepted = Some(stream);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let server = accepted.expect("守卫应取到 helper 的回连");

        super::super::terminal_askpass::deliver_askpass_password(server, "s3cr3t-pass")
            .expect("deliver");
        let mut got = String::new();
        client.read_to_string(&mut got).expect("read");
        assert_eq!(got, "s3cr3t-pass");
        let _ = client.flush();
    }

    /// helper 要等口令文件出现：容器兜底路径里口令可能晚于 spawn 到达。
    #[test]
    fn file_delivery_helper_waits_for_the_secret_file() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = user_env(tmp.path());

        let guard = FileSecretDelivery.prepare(env.clone(), "x").expect("prepare");
        let helper_text = env
            .read_to_string(&PathBuf::from(env_pair(&guard, "SSH_ASKPASS")))
            .expect("read helper");
        assert!(
            helper_text.contains("while [ ! -s"),
            "helper 必须轮询等待口令文件：{helper_text}"
        );
        assert!(helper_text.contains("sleep"), "轮询要有间隔，别忙等");
        assert!(helper_text.contains("exec cat"), "等到之后直接 cat 输出");
        // file 版没有回连通道。
        #[cfg(unix)]
        assert!(guard.try_accept_askpass_connection().is_none());
    }

    /// socket 版只认 local 档位：容器 / 桌面档位必须当场拒绝，而不是建个连不回去的桥。
    #[test]
    fn socket_delivery_only_accepts_the_local_tier() {
        assert!(require_local_socket_env(EnvKind::Local).is_ok());
        for kind in [EnvKind::Headless, EnvKind::Desktop] {
            let err = require_local_socket_env(kind).expect_err("非 local 档位必须拒绝");
            assert!(
                err.to_string().contains("local"),
                "错误信息要指出只支持 local：{err}"
            );
        }
    }
}
