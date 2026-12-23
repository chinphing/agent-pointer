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
/// 容器按用户固定（`pointer-sbx-u-{user_key}`）、挂载只有该用户的 `/home` + `~/.pointer`，
/// 不依赖会话——所以不需要伪造会话 id。
///
/// 失败只记日志、**不缓存失败**：下次 [`get_or_create`] 会重新尝试（懒创建）。
pub fn warm(user_id: &str) {
    warm_then(user_id, || {});
}

/// 预热 + **预热成功后**在同一线程执行 `after`。
///
/// 登录出口装配已启用插件走这条：容器档位下预热是真的 `docker run`，而装配
/// （`AppState::apply_plugins_for_user`）要先拿到该用户的执行环境——分开跑（预热
/// 异步、装配同步）时装配会先到，只能报「还没有已创建的沙箱」。
///
/// 预热失败**不执行** `after`：回调是照「环境已就绪」写的，再跑一次同样的解析只会
/// 再报一次同样的错。失败仍只记 warn（原因随错误带出）、不缓存失败，下次
/// [`get_or_create`] 重新懒创建。
pub fn warm_then<F>(user_id: &str, after: F)
where
    F: FnOnce(),
{
    warm_then_with(user_id, crate::env::session_env::ensure_user_env_for_warm, after);
}

/// [`warm_then`] 的本体：建环境可注入（单测用它模拟容器档位成功 / 失败）。
fn warm_then_with<C, F>(user_id: &str, create: C, after: F)
where
    C: FnOnce(&str) -> Result<Arc<dyn Environment>>,
    F: FnOnce(),
{
    match get_or_create_with(user_id, create) {
        Ok(_) => after(),
        Err(error) => {
            log::warn!("user ctx: warm failed user={user_id}: {error:#}（退回首次使用时懒创建）");
        }
    }
}

/// 登录成功后的异步预热：**不阻塞登录**，失败只记日志。
///
/// 容器档位下这一步会真的把该用户的沙箱容器建出来（`docker run`，几秒），所以必须
/// 离开登录请求线程：有 tokio runtime 用 `spawn_blocking`（容器创建是同步子进程调用，
/// 直接扔进 async 任务会堵住工作线程）；没有 runtime（CLI / 单测）就起一条普通线程，
/// 同样不阻塞调用方。
pub fn warm_async(user_id: &str) {
    warm_async_then(user_id, || {});
}

/// 异步预热，**预热成功后**在同一个后台任务里执行 `after`。
///
/// 登录出口用它把「建沙箱」和「装配插件」串成一个后台任务：装配必须等沙箱就绪，
/// 但两者都不能堵住登录请求线程。失败语义同 [`warm_then`]：预热失败时 `after` 被
/// 跳过，只留一条 warn（不静默）。
pub fn warm_async_then<F>(user_id: &str, after: F)
where
    F: FnOnce() + Send + 'static,
{
    warm_async_then_with(
        user_id,
        crate::env::session_env::ensure_user_env_for_warm,
        after,
    );
}

fn warm_async_then_with<C, F>(user_id: &str, create: C, after: F)
where
    C: FnOnce(&str) -> Result<Arc<dyn Environment>> + Send + 'static,
    F: FnOnce() + Send + 'static,
{
    let uid = user_id.trim().to_string();
    if uid.is_empty() {
        log::warn!("user ctx: warm skipped（空用户 id），预热后的回调不执行");
        return;
    }
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(move || warm_then_with(&uid, create, after));
        }
        Err(_) => {
            std::thread::spawn(move || warm_then_with(&uid, create, after));
        }
    }
}

/// 登出清理：摘掉该用户的上下文缓存与环境索引。
///
/// 不销毁容器——沙箱归会话生命周期（`session_env::release` / 空闲淘汰）管，登出时
/// 可能还有会话在跑；这里只保证「下一个请求不会拿到上一个登录态留下的 ctx」。
/// 测试用：清空所有用户环境缓存（`isolate_app_data_dir` 切换数据目录后调用，
/// 避免固定测试用户复用上一个临时目录的环境）。
#[cfg(test)]
pub(crate) fn clear_cache_for_tests() {
    let keys: Vec<String> = ctx_cache()
        .lock()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    for key in keys {
        crate::env::session_env::forget_user_env(&key);
    }
    if let Ok(mut map) = ctx_cache().lock() {
        map.clear();
    }
    if let Ok(mut map) = creation_locks().lock() {
        map.clear();
    }
}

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
///
/// **local 档位只返回一个身份**：这些账号共用同一套宿主目录（没有 per-user 树），
/// 列举出多个只会让后台循环对同一批目录重复跑。优先保留当前操作者。
pub fn known_users_including_bound() -> Vec<String> {
    let mut ids = match crate::user_data_paths::known_users() {
        Ok(users) => users,
        Err(error) => {
            log::warn!("user ctx: 列举已知用户失败: {error:#}");
            Vec::new()
        }
    };
    let bound_key = crate::env::current_session()
        .and_then(|session| session.scope().id.strip_prefix("u:").map(str::to_string));
    if let Some(key) = &bound_key {
        if !ids.iter().any(|id| id == key) {
            ids.push(key.clone());
        }
    }
    // local 档位（单机单用户）：这些账号**共用同一套宿主目录**，没有 per-user 树。
    // 后台循环对同一批目录跑 N 遍纯属重复劳动，所以只保留一个身份——优先当前
    // 操作者（绑定的用户），否则按列举顺序取第一个。
    let mut kept_local: Option<String> = bound_key
        .filter(|key| crate::env::user_tier_is_local(key));
    ids.retain(|id| {
        if !crate::env::user_tier_is_local(id) {
            return true;
        }
        match &kept_local {
            Some(kept) => kept == id,
            None => {
                kept_local = Some(id.clone());
                true
            }
        }
    });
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
        // 多棵 per-user 树是**容器档位**的形状：local 档位共用宿主目录，列举会按
        // 守卫去重成 1 个（见 `local_tier_lists_one_identity_for_shared_dirs`）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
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

        // 磁盘上的树照旧枚举（容器档位的用户 + 历史 local 树）。
        assert!(on_disk.contains(&"alice".to_string()));
        assert!(on_disk.contains(&"bob".to_string()));
        assert!(
            !on_disk.iter().any(|uid| uid == "anon" || uid.starts_with('.')),
            "匿名桶与隐藏目录不算用户: {on_disk:?}"
        );
        // local 档位不建树，操作者必须由配置补进来，否则后台循环遍历不到任何人。
        assert!(
            on_disk.contains(&crate::platform_auth::LOCAL_USER_ID.to_string()),
            "local 档位的操作者必须在已知用户里: {on_disk:?}"
        );
        assert_eq!(
            bound_existing, on_disk,
            "绑定磁盘上已有的用户：不重复算一次"
        );
        assert!(bound_new.contains(&"carol".to_string()));
        assert_eq!(
            bound_new.iter().filter(|id| *id == "alice").count(),
            1,
            "磁盘已列出的用户不应重复"
        );
    }

    /// 守卫：local 档位下多个账号**共用同一套宿主目录**，后台循环只该跑 1 遍。
    ///
    /// 重复遍历同一批目录 = MCP watchdog 的插件段与技能 curator 对同一批目录重复
    /// 维护。保留当前操作者优先，否则后台这一轮会改用别人的身份跑。
    #[test]
    fn local_tier_lists_one_identity_for_shared_dirs() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let data = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(data.path().to_path_buf());
        let _home =
            crate::storage::TestPointerHome::set(data.path().join("host-home").join(".pointer"));
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Local);

        // 历史遗留的 per-user 树（local 档位不再建，旧机器上可能还在）。
        let users = data.path().join("users");
        for name in ["alice", "bob"] {
            std::fs::create_dir_all(users.join(name)).unwrap();
        }

        let unbound = known_users_including_bound();
        assert_eq!(
            unbound.len(),
            1,
            "local 档位共用宿主目录，只该跑一遍: {unbound:?}"
        );

        // 当前操作者优先。
        let home = tempfile::tempdir().unwrap();
        let (env, user) = crate::test_support::bind_user_home("bob", home.path());
        let bound = known_users_including_bound();
        drop((env, user));
        crate::storage::clear_test_app_data_dir();

        assert_eq!(
            bound,
            vec!["bob".to_string()],
            "绑定操作者之后只保留它: {bound:?}"
        );
    }

    /// 容器档位：预热（`docker run`）成功之后才装配——回调里环境必须已经就绪。
    #[test]
    fn warm_then_assembles_only_after_the_environment_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let uid = "user-ctx-warm-then-ok";
        evict(uid);
        let key = crate::user_key::user_key(uid);
        let path = dir.path().to_path_buf();
        let assembled = Arc::new(AtomicUsize::new(0));
        let flag = assembled.clone();
        warm_then_with(
            uid,
            move |uid| {
                // 容器档位下这一格就是 `docker run`：建完才登记环境。
                Ok(remember_user_env_for_test(uid, &path, &path, &path).environment())
            },
            move || {
                assert!(cached(&key).is_some(), "装配必须排在预热之后（环境已就绪）");
                flag.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert_eq!(
            assembled.load(Ordering::SeqCst),
            1,
            "预热成功后必须装配一次"
        );
        evict(uid);
    }

    /// 容器档位预热失败（沙箱建不出来）：**不装配**，但留一条带原因的 warn。
    #[test]
    fn warm_then_skips_assembly_and_warns_when_warm_fails() {
        let uid = "user-ctx-warm-then-fail";
        evict(uid);
        log_capture::install();
        let assembled = Arc::new(AtomicUsize::new(0));
        let flag = assembled.clone();
        warm_then_with(
            uid,
            |_| Err(anyhow::anyhow!("docker 档位下该用户还没有已创建的沙箱")),
            move || {
                flag.fetch_add(1, Ordering::SeqCst);
            },
        );
        let warns = log_capture::warn_lines_containing(uid);
        assert_eq!(assembled.load(Ordering::SeqCst), 0, "预热失败时不许装配");
        assert!(
            cached(&crate::user_key::user_key(uid)).is_none(),
            "失败不能留下缓存"
        );
        assert!(!warns.is_empty(), "预热失败必须留 warn（不静默）");
        assert!(
            warns.iter().any(|line| line.contains("还没有已创建的沙箱")),
            "warn 要带原因: {warns:?}"
        );
    }

    /// 登录出口用的异步入口：回调在后台阻塞任务里、预热之后执行（`spawn_blocking` 分支）。
    #[tokio::test]
    async fn warm_async_then_assembles_after_warm_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let uid = "user-ctx-warm-async-then";
        evict(uid);
        let key = crate::user_key::user_key(uid);
        let path = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        warm_async_then_with(
            uid,
            move |uid| Ok(remember_user_env_for_test(uid, &path, &path, &path).environment()),
            move || {
                assert!(cached(&key).is_some(), "后台装配也要等预热完成");
                let _ = tx.send(());
            },
        );
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("预热成功后后台任务必须装配");
        evict(uid);
    }

    /// 登录预热走**真实**的建环境入口（不注入）：local 档位不建 `users/<uid>` 树，
    /// 但 `after`（插件装配）照常执行——两件事不能因为换了目录而丢一件。
    #[tokio::test]
    async fn warm_async_in_local_tier_runs_after_without_building_a_user_tree() {
        let _app = crate::test_support::isolate_app_data_dir();
        let home_root = _app.dir().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home_root.join(".pointer"));
        let uid = crate::test_support::unique_test_user_id("warm-async-local");
        let key = crate::user_key::user_key(&uid);
        evict(&uid);

        let (tx, rx) = std::sync::mpsc::channel();
        warm_async_then(&uid, move || {
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(30))
            .expect("local 档位预热成功后 after 必须执行");

        let users = crate::user_data_paths::users_root().expect("users root");
        assert!(!users.join(&key).exists(), "local 档位预热不该建 users/<uid>");
        let ctx = cached(&key).expect("预热要留下用户上下文");
        assert_eq!(
            ctx.home_root(),
            home_root.canonicalize().expect("host home exists"),
            "local 档位的 home 必须是真实家目录"
        );
        evict(&uid);
    }

    /// 断言「失败路径留下 warn」用的日志捕获。
    ///
    /// 全局 logger 只能装一次，且各测试并行写同一条缓冲，所以断言一律按**本次测试
    /// 独有的 user id** 过滤，互不干扰。
    mod log_capture {
        use std::sync::{Mutex, OnceLock};

        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static INSTALL: OnceLock<()> = OnceLock::new();

        struct Capture;

        impl log::Log for Capture {
            fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
                true
            }

            fn log(&self, record: &log::Record<'_>) {
                if let Ok(mut lines) = LINES.lock() {
                    if lines.len() >= 4096 {
                        lines.remove(0);
                    }
                    lines.push(format!("{} {}", record.level(), record.args()));
                }
            }

            fn flush(&self) {}
        }

        pub(super) fn install() {
            INSTALL.get_or_init(|| {
                // 已有别的 logger 就沿用它：断言会直接失败，而不是假装通过。
                let _ = log::set_boxed_logger(Box::new(Capture));
                log::set_max_level(log::LevelFilter::Trace);
            });
        }

        pub(super) fn warn_lines_containing(needle: &str) -> Vec<String> {
            LINES
                .lock()
                .map(|lines| {
                    lines
                        .iter()
                        .filter(|line| line.starts_with("WARN") && line.contains(needle))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        }
    }
}
