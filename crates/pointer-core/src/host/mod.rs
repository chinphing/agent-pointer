//! 宿主进程的具名资源入口（阶段 1：封宿主）。
//!
//! 设计稿：`docs/zh-CN/design/session-environment-context.md` 4.4。
//!
//! 这里**只**提供具名资源：每个函数回答「宿主上的这一类东西在哪」。
//! 刻意不提供 `read(path)` / `write(path, bytes)` 这类通用接口——一旦开放，
//! 所有代码都会走它，等同于没有收口。
//!
//! 边界：
//!
//! - 这些路径是**宿主**上的路径，只属于进程自身（日志、安装目录、缓存、
//!   进程级子系统），**不是**任何用户会话的文件视图。会话内的文件与命令一律走
//!   `Arc<dyn Environment>`（[`crate::env`]）。
//! - 路径推导复用既有实现（`storage` / `logging` / `user_data_paths` /
//!   `media::store` / `skills::external` / `plugins`），本模块不另写一套。
//! - 公开函数集合由 `host_api_surface_is_frozen` 测试冻结：新增资源必须显式改
//!   那份清单，评审时才看得见。

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};

use crate::env::Environment;

/// 应用数据根：`{app_data}`（`POINTER_APP_DATA_DIR` / `POINTER_APP_DATA_SUBDIR` 可覆盖）。
pub fn app_data() -> Result<PathBuf> {
    crate::storage::app_data_dir()
}

/// 运行日志目录：`{app_data}/logs`。
pub fn logs() -> PathBuf {
    crate::logging::desktop_log_dir()
}

/// 服务器配置文件：`POINTER_SERVER_CONFIG` → 可执行文件旁 → cwd，
/// 都没有时给默认位置 `{app_data}/pointer-server.toml`（不检查是否存在）。
pub fn config() -> Result<PathBuf> {
    crate::server_config::config_file_path()
}

/// 用户数据树根（宿主侧）：`{app_data}/users/{user_key}/home`。
///
/// 纯路径推导，不创建目录。匿名会话没有用户 id，需要会话 id，走
/// [`crate::user_data_paths::user_home_host_root`]。
pub fn user_home(user_id: &str) -> Result<PathBuf> {
    crate::user_data_paths::user_home_host_root(user_id, "")
}

/// 宿主缓存目录：`{app_data}/cache`（进程级缓存，不属于任何会话）。
pub fn cache() -> Result<PathBuf> {
    Ok(app_data()?.join("cache"))
}

/// 进程临时目录：操作系统给本进程的 temp 根。
///
/// 刻意不加子目录：调用方各自 `join` 自己的前缀，行为与今天的
/// `std::env::temp_dir().join("pointer-…")` 一致。
pub fn temp() -> PathBuf {
    std::env::temp_dir()
}

/// 安装目录：当前可执行文件所在目录（定位随包分发的资源用）。
pub fn install() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("无法定位当前可执行文件")?;
    exe.parent()
        .map(PathBuf::from)
        .context("当前可执行文件没有父目录")
}

/// 媒体库根：`{app_data}/conversation_media`（附件本体落盘处）。
pub fn media_store() -> Result<PathBuf> {
    crate::media::store::conversation_media_root()
}

/// 用户技能库（宿主侧）：`~/.pointer/skills/user`（`POINTER_SKILLS_DIR` 可覆盖）。
///
/// 语义是「给我一个可用的目录」，所以走 [`crate::skills::external::ensure_pointer_skills_dir`]：
/// 路径由 `pointer_skills_dir()` 算（桶根），目录用宿主 IO 建。这是宿主侧的个人技能库，
/// 与会话内的 `{home}/.pointer/skills/user` 是同一个桶，只是 `{home}` 不同。
pub fn skills_root() -> Result<PathBuf> {
    crate::skills::external::ensure_pointer_skills_dir(crate::env::process_io().as_ref())
}

/// 插件宿主根：`~/.pointer/plugins`（用户级三桶 `user` / `org` / `system` 的父目录）。
///
/// 服务端作用域插件在 `{app_data}/server-plugins`，不属于用户资源，
/// 走 [`crate::plugins::server_plugins_dir`]。
pub fn plugins_root() -> Result<PathBuf> {
    Ok(crate::plugins::pointer_home_dir()?.join(crate::plugins::USER_PLUGINS_DIR_NAME))
}

/// 进程级上下文：进程启动时构造一次，无身份。
///
/// 它存在的意义是给「活得比任何回合都久」的子系统一个显式环境来源
/// （设计稿 4.5：`MediaStore::new(env)` 这类构造注入）。回合内的文件与命令
/// 操作**不要**从这里取环境——那是会话环境（`SessionCtx`）的职责。
pub struct ProcessCtx {
    env: Arc<dyn Environment>,
}

impl ProcessCtx {
    /// 唯一构造函数。
    ///
    /// `pub(crate)` + [`init_process_ctx`] 是唯一调用点：进程级上下文只允许在
    /// bootstrap 出现一次。`ProcessCtx::new` 的调用点由
    /// `process_ctx_is_constructed_only_at_bootstrap` 测试冻结。
    pub(crate) fn new() -> Self {
        // 进程自身的数据整理按宿主口径，与部署档位无关（`env::host_env` 的契约）。
        Self {
            env: crate::env::host_env(),
        }
    }

    /// 宿主环境对象，供长生命周期子系统构造注入。
    pub fn env(&self) -> Arc<dyn Environment> {
        self.env.clone()
    }
}

static PROCESS_CTX: OnceLock<Arc<ProcessCtx>> = OnceLock::new();

/// 进程启动时安装进程上下文：服务端 `main` 与桌面 App `run` 各调用一次。
///
/// 幂等：重复调用保留第一次的结果（测试里也会重复进进程）。
pub fn init_process_ctx() {
    let _ = PROCESS_CTX.set(Arc::new(ProcessCtx::new()));
}

/// 已安装的进程上下文。
///
/// 未初始化直接报错，不在这里补造一个——启动顺序错了要显式暴露。
///
/// 返回 `Arc` 而不是 `&'static`：用户级上下文（[`crate::user_ctx::UserCtx`]）要**持有**
/// 进程上下文，句柄必须是可克隆的所有权值。这里仍只交出同一个实例，不新建。
pub fn process_ctx() -> Result<Arc<ProcessCtx>> {
    PROCESS_CTX.get().cloned().ok_or_else(|| {
        anyhow::anyhow!("进程上下文未初始化：bootstrap 需先调用 host::init_process_ctx()")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_resources_are_absolute_and_under_a_root() {
        // 这些资源都是宿主绝对路径，且不是空串。
        for dir in [
            app_data().expect("app_data"),
            logs(),
            config().expect("config"),
            cache().expect("cache"),
            temp(),
            install().expect("install"),
            media_store().expect("media_store"),
        ] {
            assert!(dir.is_absolute(), "资源必须是绝对路径: {}", dir.display());
            assert!(!dir.as_os_str().is_empty());
        }
    }

    #[test]
    fn user_home_requires_an_identity() {
        let _lock = crate::storage::test_app_data_dir_lock();
        // 「用户 home 是 `users/<uid>/home`」是容器档位的形状；
        // local 档位按单机单用户返回真实家目录（见 `user_data_paths` 的 local 断言）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        assert!(user_home("  ").is_err(), "空用户 id 不能解析用户树");
        let dir = user_home("user-1").expect("user_home");
        assert!(dir.ends_with("home"), "{}", dir.display());
    }

    /// local 档位：用户 home 就是**真实家目录**（单机单用户，不建 per-user 树）。
    #[test]
    fn user_home_is_the_host_home_in_local_tier() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().expect("temp");
        let _home = crate::storage::TestPointerHome::set(temp.path().join("host-home/.pointer"));
        assert!(user_home("  ").is_err(), "空用户 id 不能解析用户树");
        let dir = user_home("user-1").expect("user_home");
        assert_eq!(
            dir,
            crate::storage::host_home_dir().expect("host home"),
            "local 档位没有 per-user home 这一层"
        );
        assert_eq!(
            user_home("user-2").expect("user_home"),
            dir,
            "local 档位多个账号共用同一个 home"
        );
    }

    #[test]
    fn process_ctx_hands_out_a_host_environment() {
        init_process_ctx();
        let ctx = process_ctx().expect("process ctx installed");
        assert_eq!(ctx.env().kind(), crate::env::EnvKind::Local);
    }

    /// 设计稿 4.3 的不变量 2：`ProcessCtx` 只在 bootstrap 构造。
    ///
    /// `new` 是 `pub(crate)`，`init_process_ctx` 是它唯一的调用点；`init_process_ctx`
    /// 自己只被两处启动代码调用（`server/src/main.rs`、`src-tauri/src/lib.rs`）。
    /// 这里冻结前半段：全 `src/` 里 `ProcessCtx::new(` 只允许出现在本文件。
    #[test]
    fn process_ctx_is_constructed_only_at_bootstrap() {
        fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, root, out);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                if text.contains("ProcessCtx::new(") {
                    out.push(
                        path.strip_prefix(root)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }

        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut hits = Vec::new();
        walk(&src, &src, &mut hits);
        assert_eq!(
            hits,
            vec!["host/mod.rs".to_string()],
            "`ProcessCtx::new` 只允许出现在 host 模块里（由 init_process_ctx 调用）；\
             新增构造点等于给宿主访问开后门"
        );
    }

    /// 公开 API 面冻结：新增宿主资源必须显式改这份清单。
    ///
    /// 设计稿 4.3 的不变量 3：`ProcessCtx` 只暴露具名资源，不暴露通用读写。冻结函数名
    /// 集合（而不是逐个断言），`host::read(path)` / `ProcessCtx::write(path, bytes)`
    /// 这类后门一出现，这里就会失败，评审时看得见。
    #[test]
    fn host_api_surface_is_frozen() {
        const EXPECTED_FUNCTIONS: &[&str] = &[
            "app_data",
            "cache",
            "config",
            "init_process_ctx",
            "install",
            "logs",
            "media_store",
            "plugins_root",
            "process_ctx",
            "skills_root",
            "temp",
            "user_home",
        ];
        const EXPECTED_PROCESS_CTX_METHODS: &[&str] = &["env"];

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/host/mod.rs");
        let source = std::fs::read_to_string(&path).expect("读 host/mod.rs");
        // 只看非测试代码：测试里自己也会写 `fn`。
        let prod = match source.find("#[cfg(test)]") {
            Some(i) => &source[..i],
            None => &source[..],
        };

        let mut functions: Vec<String> = Vec::new();
        let mut ctx_methods: Vec<String> = Vec::new();
        let name_of = |rest: &str| -> String {
            rest.split(['(', '<'])
                .next()
                .unwrap_or("")
                .trim()
                .to_string()
        };
        for line in prod.lines() {
            if let Some(rest) = line.strip_prefix("pub fn ") {
                functions.push(name_of(rest));
            } else if let Some(rest) = line.strip_prefix("    pub fn ") {
                ctx_methods.push(name_of(rest));
            }
        }
        functions.sort();
        ctx_methods.sort();

        let mut expected = EXPECTED_FUNCTIONS.to_vec();
        expected.sort();
        assert_eq!(
            functions, expected,
            "host 模块的公开函数集合变了：新增宿主资源要显式改 EXPECTED_FUNCTIONS，\
             并说明它为什么是「具名资源」而不是通用读写接口"
        );

        let mut expected_methods = EXPECTED_PROCESS_CTX_METHODS.to_vec();
        expected_methods.sort();
        assert_eq!(
            ctx_methods, expected_methods,
            "ProcessCtx 的公开方法集合变了：它只能暴露具名资源，不能长成通用文件读写入口"
        );
    }
}
