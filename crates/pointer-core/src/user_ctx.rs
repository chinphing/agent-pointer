//! 用户级执行上下文（`UserCtx`）：一个用户的执行环境，**显式持有**。
//!
//! 设计来源：`docs/zh-CN/design/session-environment-context.md` §4.2 / §3A。
//!
//! 三层上下文是**嵌套委托**，不是三个平行类型：
//!
//! - [`crate::host::ProcessCtx`]：进程启动时构造一次，无身份，只给宿主专属资源
//!   （app data / 日志 / 配置 / server 插件）。
//! - `UserCtx`（本模块）：某个用户的执行环境。容器档位是那个用户的容器，local 档位
//!   就是该用户的 home / data 树。
//! - [`crate::session_ctx::SessionCtx`]：每回合 / 每请求构造，持有 `Arc<UserCtx>`
//!   再加会话信息（`conversation_id` / 工作区）。**不重复持 `user_id`**——从用户层取。
//!
//! 规则只有一条：**从内层往外层找，能用内层就不用外层**。会话的文件与命令走
//! `user.env`，用户级的 `home_root()` / `data_root()` 也走 `user.env`，只有宿主
//! 专属资源才回到 `ProcessCtx`。
//!
//! 拿不到环境就**报错**，不按部署档位回落宿主：回落会让「用户 A 的资源」读到
//! 「用户 B 或宿主」的目录，是数据泄露级的错误。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;

use crate::env::{Capabilities, Environment, EnvKind, ReadScope, WriteScope};
use crate::host::ProcessCtx;

/// 用户级上下文：某个用户的执行环境。
///
/// `process` 是 `Option`：`ProcessCtx` 只在 bootstrap 构造（设计稿 4.3 不变量 2），
/// 而 [`crate::session_ctx::SessionCtx::new`] 在单元测试里先于 bootstrap 调用，
/// 不能有失败路径。生产入口 [`get_or_create`] 同样允许进程上下文缺席——用户环境
/// 本身不依赖宿主环境；只有真要读宿主专属资源时，[`UserCtx::process`] 才报错。
pub struct UserCtx {
    process: Option<Arc<ProcessCtx>>,
    user_id: String,
    env: Arc<dyn Environment>,
}

impl std::fmt::Debug for UserCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserCtx")
            .field("user_id", &self.user_id)
            .field("env_kind", &self.env.kind())
            .field("home_root", &self.env.home_root())
            .finish()
    }
}

impl UserCtx {
    /// 用已经确定的环境构造。
    ///
    /// 调用方必须**自己保证**这个环境属于 `user_id`：这里不做归属核对（没有会话
    /// 上下文可核对），只搬运。按用户查/建环境的入口是 [`get_or_create`]。
    pub fn new(env: Arc<dyn Environment>, user_id: impl Into<String>) -> Self {
        Self {
            process: crate::host::process_ctx().ok(),
            user_id: user_id.into(),
            env,
        }
    }

    /// 文件与命令操作的唯一入口。
    pub fn io(&self) -> &dyn Environment {
        self.env.as_ref()
    }

    /// 需要持有环境句柄（跨 `await` / 放进 `spawn_blocking`）时用。
    pub fn io_arc(&self) -> Arc<dyn Environment> {
        self.env.clone()
    }

    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    /// 该用户树里的 home 根（用户技能 / 用户插件 / 用户 MCP 都在它下面）。
    pub fn home_root(&self) -> &Path {
        self.env.home_root()
    }

    pub fn data_root(&self) -> &Path {
        self.env.data_root()
    }

    pub fn kind(&self) -> EnvKind {
        self.env.kind()
    }

    pub fn capabilities(&self) -> Capabilities {
        self.env.capabilities()
    }

    pub fn read_scope(&self) -> ReadScope {
        self.env.capabilities().read_scope
    }

    pub fn write_scope(&self) -> WriteScope {
        self.env.capabilities().write_scope
    }

    /// 宿主专属资源（app data / 日志 / 配置 / 安装目录 / server 插件）走这里。
    ///
    /// 未初始化直接报错，不在这里补造一个进程上下文。
    pub fn process(&self) -> Result<&ProcessCtx> {
        self.process.as_deref().ok_or_else(|| {
            anyhow::anyhow!("进程上下文未初始化：宿主资源需要 bootstrap 先调用 host::init_process_ctx()")
        })
    }
}

// ---------------------------------------------------------------------------
// 按用户缓存（设计稿 3A.3 / 3A.4）
// ---------------------------------------------------------------------------

fn ctx_cache() -> &'static Mutex<HashMap<String, Arc<UserCtx>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<UserCtx>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached(key: &str) -> Option<Arc<UserCtx>> {
    ctx_cache()
        .lock()
        .ok()
        .and_then(|map| map.get(key).cloned())
}

/// 同一用户只允许一个线程建环境：登录预热与首个请求几乎同时到达时，两个线程都
/// miss 会各建一份（容器档位就是两个容器），后续拿到的环境互相看不见对方写的文件。
fn creation_locks() -> &'static Mutex<HashMap<String, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn creation_lock(key: &str) -> Arc<Mutex<()>> {
    let mut guard = creation_locks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry(key.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn forget_creation_lock(key: &str) {
    if let Ok(mut map) = creation_locks().lock() {
        map.remove(key);
    }
}

/// 取某个用户的执行上下文；没有就建（并缓存）。
///
/// 环境来源只有两个：已缓存的环境（容器档位按用户查沙箱、local 档位查用户树），
/// 或按档位新建。**拿不到就报错**，不回落宿主。
pub fn get_or_create(user_id: &str) -> Result<Arc<UserCtx>> {
    get_or_create_with(user_id, crate::env::session_env::ensure_user_env)
}

/// 同 [`get_or_create`]，但环境构造可注入（测试用它验证并发 / 建失败路径）。
fn get_or_create_with<F>(user_id: &str, create: F) -> Result<Arc<UserCtx>>
where
    F: FnOnce(&str) -> Result<Arc<dyn Environment>>,
{
    let uid = user_id.trim();
    if uid.is_empty() {
        anyhow::bail!("无法确定用户（空用户 id）的执行环境");
    }
    let key = crate::user_key::user_key(uid);
    if let Some(hit) = cached(&key) {
        return Ok(hit);
    }
    let lock = creation_lock(&key);
    let _creating = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(hit) = cached(&key) {
        return Ok(hit);
    }
    let env = create(uid)
        .map_err(|error| anyhow::anyhow!("无法确定用户 {uid} 的执行环境：{error:#}"))?;
    let ctx = Arc::new(UserCtx::new(env, uid));
    if let Ok(mut map) = ctx_cache().lock() {
        map.insert(key, ctx.clone());
    }
    log::info!(
        "user ctx: created user={uid} kind={:?} home={}",
        ctx.kind(),
        ctx.home_root().display()
    );
    Ok(ctx)
}

/// 登录预热：先把用户环境建出来，首个请求不必等。
///
/// 与普通 [`get_or_create`] 的差别只有一处：**容器档位下真的把该用户的沙箱容器建出来**
/// （[`crate::env::session_env::ensure_user_env_for_warm`]），首个回合不必等 `docker run`。
/// 容器按用户固定（`pointer-sbx-u-{user_key}`）、挂载只有该用户的 `/home` + `/data`，
/// 不依赖会话——所以不需要伪造会话 id。
///
/// 失败只记日志、**不缓存失败**：下次 [`get_or_create`] 会重新尝试（懒创建）。
pub fn warm(user_id: &str) {
    if let Err(error) =
        get_or_create_with(user_id, crate::env::session_env::ensure_user_env_for_warm)
    {
        log::warn!("user ctx: warm failed user={user_id}: {error:#}（退回首次使用时懒创建）");
    }
}

/// 登录成功后的异步预热：**不阻塞登录**，失败只记日志。
///
/// 容器档位下这一步会真的把该用户的沙箱容器建出来（`docker run`，几秒），所以必须
/// 离开登录请求线程：有 tokio runtime 用 `spawn_blocking`（容器创建是同步子进程调用，
/// 直接扔进 async 任务会堵住工作线程）；没有 runtime（CLI / 单测）就起一条普通线程，
/// 同样不阻塞调用方。
pub fn warm_async(user_id: &str) {
    let uid = user_id.trim().to_string();
    if uid.is_empty() {
        return;
    }
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(move || warm(&uid));
        }
        Err(_) => {
            std::thread::spawn(move || warm(&uid));
        }
    }
}

/// 登出清理：摘掉该用户的上下文缓存与环境索引。
///
/// 不销毁容器——沙箱归会话生命周期（`session_env::release` / 空闲淘汰）管，登出时
/// 可能还有会话在跑；这里只保证「下一个请求不会拿到上一个登录态留下的 ctx」。
pub fn evict(user_id: &str) {
    let uid = user_id.trim();
    if uid.is_empty() {
        return;
    }
    let key = crate::user_key::user_key(uid);
    let removed = ctx_cache()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(&key))
        .is_some();
    crate::env::session_env::forget_user_env(&key);
    forget_creation_lock(&key);
    if removed {
        log::info!("user ctx: evicted user={uid}");
    }
}

/// 后台循环要遍历的用户：磁盘上的已知用户树 + 当前线程已绑定的用户。
///
/// 后台循环（MCP watchdog 的插件段 / 技能库 curator）没有绑定，只能看磁盘
/// （[`crate::user_data_paths::known_users`]）；直接驱动一轮的调用方（e2e / 运维
/// 脚本）可能已经绑定了某个用户，这一轮就一并算上，避免「有绑定反而漏掉」。
///
/// 两者都是 `user_key` 形态，交给 [`get_or_create`] 会解析回同一棵树。只读列举，
/// 不是用户注册表。
pub fn known_users_including_bound() -> Vec<String> {
    let mut ids = match crate::user_data_paths::known_users() {
        Ok(users) => users,
        Err(error) => {
            log::warn!("user ctx: 列举已知用户失败: {error:#}");
            Vec::new()
        }
    };
    if let Some(session) = crate::env::current_session() {
        if let Some(key) = session.scope().id.strip_prefix("u:") {
            if !ids.iter().any(|id| id == key) {
                ids.push(key.to_string());
            }
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::session_env::remember_user_env_for_test;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn seed(user_id: &str, dir: &Path) -> Arc<dyn Environment> {
        remember_user_env_for_test(user_id, dir, dir, dir).environment()
    }

    #[test]
    fn ctx_exposes_environment_and_identity() {
        let dir = tempfile::tempdir().unwrap();
        let env = seed("user-ctx-basic", dir.path());
        let ctx = UserCtx::new(env.clone(), "user-ctx-basic");
        assert_eq!(ctx.user_id(), "user-ctx-basic");
        assert_eq!(ctx.kind(), EnvKind::Local);
        assert_eq!(ctx.read_scope(), ReadScope::User);
        assert_eq!(ctx.write_scope(), WriteScope::User);
        assert_eq!(ctx.home_root(), env.home_root());
        assert_eq!(ctx.data_root(), env.data_root());
        // `io()` 与 `io_arc()` 指向同一个环境实例。
        assert!(Arc::ptr_eq(&ctx.io_arc(), &env));
        assert_eq!(ctx.io().kind(), ctx.kind());
    }

    #[test]
    fn get_or_create_hits_the_cache_after_the_first_call() {
        let dir = tempfile::tempdir().unwrap();
        let uid = "user-ctx-cache";
        let env = seed(uid, dir.path());
        let first = get_or_create(uid).expect("cached environment");
        assert!(Arc::ptr_eq(&first.io_arc(), &env), "应命中已登记的用户环境");
        let second = get_or_create(uid).expect("cached ctx");
        assert!(Arc::ptr_eq(&first, &second), "同一用户必须复用同一个 ctx");
        assert_eq!(second.user_id(), uid);
        evict(uid);
    }

    #[test]
    fn get_or_create_reports_missing_environment_instead_of_falling_back() {
        let uid = "user-ctx-missing-env";
        evict(uid);
        let error = get_or_create_with(uid, |_| {
            Err(anyhow::anyhow!("容器档位下还没有沙箱"))
        })
        .expect_err("拿不到环境必须报错");
        let text = format!("{error:#}");
        assert!(
            text.contains(&format!("无法确定用户 {uid} 的执行环境")),
            "错误文案要指出是哪个用户: {text}"
        );
        assert!(cached(&crate::user_key::user_key(uid)).is_none(), "失败不能留下缓存");
    }

    #[test]
    fn concurrent_get_or_create_builds_the_environment_once() {
        let dir = tempfile::tempdir().unwrap();
        let uid = "user-ctx-concurrent";
        evict(uid);
        let built = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let uid = uid.to_string();
            let path = dir.path().to_path_buf();
            let built = built.clone();
            handles.push(std::thread::spawn(move || {
                let env = remember_user_env_for_test(&uid, &path, &path, &path).environment();
                get_or_create_with(&uid, move |_| {
                    built.fetch_add(1, Ordering::SeqCst);
                    Ok(env)
                })
                .expect("ctx")
            }));
        }
        let ctxs: Vec<Arc<UserCtx>> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(built.load(Ordering::SeqCst), 1, "并发下只允许建一次环境");
        for ctx in &ctxs[1..] {
            assert!(Arc::ptr_eq(&ctxs[0], ctx), "并发调用必须拿到同一个 ctx");
        }
        evict(uid);
    }

    #[test]
    fn evict_drops_the_cache_and_allows_a_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let uid = "user-ctx-evict";
        let env = seed(uid, dir.path());
        let first = get_or_create(uid).expect("first ctx");
        assert!(Arc::ptr_eq(&first.io_arc(), &env));
        evict(uid);
        assert!(cached(&crate::user_key::user_key(uid)).is_none());
        // 登出后环境索引也清掉了：不会再命中旧环境。
        assert!(crate::env::session_env::env_for_user(&crate::user_key::user_key(uid)).is_none());
        let rebuilt = get_or_create_with(uid, |_| Ok(env.clone())).expect("rebuilt ctx");
        assert!(!Arc::ptr_eq(&first, &rebuilt), "evict 之后必须是新的 ctx");
        evict(uid);
    }

    /// 后台循环要遍历的用户 = 磁盘已知用户 + 当前绑定的用户（去重）。
    ///
    /// 只读列举：`anon` / 隐藏目录不算用户，绑定的人也不重复算两次。
    #[test]
    fn known_users_including_bound_reads_disk_and_bound_identity() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let data = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(data.path().to_path_buf());
        let users = data.path().join("users");
        for name in ["alice", "bob", "anon", ".hidden"] {
            std::fs::create_dir_all(users.join(name)).unwrap();
        }
        let on_disk = known_users_including_bound();

        // 绑定磁盘上已有的用户：不重复算一次。
        let home = tempfile::tempdir().unwrap();
        let (env, user) = crate::test_support::bind_user_home("alice", home.path());
        let bound_existing = known_users_including_bound();
        drop((env, user));

        // 绑定磁盘上还没有的用户：也要算上（直接驱动一轮的调用方）。
        let home2 = tempfile::tempdir().unwrap();
        let (env2, user2) = crate::test_support::bind_user_home("carol", home2.path());
        let bound_new = known_users_including_bound();
        drop((env2, user2));
        crate::storage::clear_test_app_data_dir();

        assert_eq!(on_disk, vec!["alice".to_string(), "bob".to_string()]);
        assert_eq!(bound_existing, vec!["alice".to_string(), "bob".to_string()]);
        assert!(bound_new.contains(&"carol".to_string()));
        assert_eq!(
            bound_new.iter().filter(|id| *id == "alice").count(),
            1,
            "磁盘已列出的用户不应重复"
        );
    }
}
