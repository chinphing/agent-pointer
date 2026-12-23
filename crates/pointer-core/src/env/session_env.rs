//! 会话 ↔ 执行环境绑定（设计文档 §7.1 B3）。
//!
//! 职责：
//!
//! 1. 按 §3.4 的三层规则决定本会话用 `local` 还是 `headless`；
//! 2. `headless` 时创建 / 复用远端沙箱（按会话缓存），并把它绑到 thread-local `EnvironmentGuard`；
//! 3. 会话结束 / 空闲超时后回收沙箱。
//!
//! 约定：`resolve_session_env` 返回 `None` 表示"本会话走 local 档位"（宿主直跑）。
//!
//! **local 档位也要绑定**：绑定的是 `LocalEnv`（工作区 = 会话工作区，路径映射恒等）。
//! 沙箱档位的部署里，"admin 走宿主 + 普通用户走沙箱"要能并存；不绑的话工具线程
//! 查不到环境，`effective_env()` 会按**部署档位**返回 `DeniedEnv`，admin 的宿主
//! 工具全线报"工作区不存在"。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::mounts::{MountPlan, SkillRoot};
use super::provider::{Backend, ProviderConfig, ResolvedEnv, Tier};
use super::remote::{RemoteEnv, RemoteSpec};
use super::{current_session, Environment, EnvironmentGuard, SessionEnv};

/// 沙箱空闲多久后回收（下次同会话再来会重建）。
const IDLE_TTL: Duration = Duration::from_secs(30 * 60);

/// 沙箱默认资源配额：2 核 / 4 GB / 10 GB。
///
/// 不给配额时单个容器能吃满宿主——一个用户跑飞会拖垮同一台机器上的所有会话。
const DEFAULT_SANDBOX_CPUS: f32 = 2.0;
const DEFAULT_SANDBOX_MEMORY_MB: u32 = 4096;
const DEFAULT_SANDBOX_DISK_MB: u32 = 10240;

/// Cache id for a reusable Environment.
///
/// Authenticated users share one Environment across conversations. Anonymous
/// sessions keep a conversation-scoped Environment.
fn sandbox_cache_id(
    session_user_id: &str,
    conversation_id: &str,
    backend: crate::env::provider::Backend,
    tier: Tier,
    template: &str,
) -> String {
    let scope = if session_user_id.trim().is_empty() {
        format!("c:{}", conversation_id.trim())
    } else {
        format!("u:{}", crate::user_key::user_key(session_user_id))
    };
    format!(
        "{scope}:{}:{}:{}",
        backend.as_str(),
        tier.as_str(),
        template.trim()
    )
}

fn conversation_bindings() -> &'static Mutex<HashMap<String, String>> {
    static BINDINGS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    BINDINGS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_binding(conversation_id: &str, cache_id: &str) {
    if let Ok(mut map) = conversation_bindings().lock() {
        map.insert(conversation_id.to_string(), cache_id.to_string());
    }
    // 会话绑定与用户绑定同源：`cache_id` 只由 [`sandbox_cache_id`] 生成，登录用户的
    // 形状是 `u:<user_key>:...`（`user_key` 已归一成 `[a-z0-9_-]`，不含分隔符）。
    // 在这里顺手登记用户索引，避免在每个建/复用点各写一遍、也避免查询时扫全表猜归属。
    if let Some(key) = cache_id
        .strip_prefix("u:")
        .and_then(|rest| rest.split(':').next())
    {
        remember_user_binding(key, cache_id);
    }
}

fn binding_for(conversation_id: &str) -> Option<String> {
    conversation_bindings()
        .lock()
        .ok()
        .and_then(|map| map.get(conversation_id).cloned())
}

fn bindings_for_cache_id(cache_id: &str) -> usize {
    conversations_for_cache_id(cache_id).len()
}

/// 绑到这个 cache id 上的会话（清扫要按会话判「有没有回合 / 终端在跑」）。
fn conversations_for_cache_id(cache_id: &str) -> Vec<String> {
    conversation_bindings()
        .lock()
        .map(|map| {
            map.iter()
                .filter(|(_, id)| id.as_str() == cache_id)
                .map(|(conversation, _)| conversation.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// 「这次绑定重建了容器」的会话标记。
///
/// 只在**原本有容器、这次被销毁重建**时打标；首次创建不打——否则每个新会话的
/// 第一句话都会弹一次「环境已重建」。标记由回合开始处用
/// [`take_rebuilt_flag`] 取走（取用即清除，一个回合只提示一次）。
///
/// **自愈内部的重建先暂存**（见 [`with_deferred_rebuild`]）：是否提示由重放结果
/// 决定——重放把失败覆盖掉就不提示，否则用户这次操作确实失败了，得知道环境被
/// 重置过。只有「回合开始发现容器已死」这类可见异常才无条件提示。
fn rebuilt_sessions() -> &'static Mutex<HashSet<String>> {
    static REBUILT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    REBUILT.get_or_init(|| Mutex::new(HashSet::new()))
}

thread_local! {
    /// 当前线程正在做「自愈内部的重建」：期间不打重建标记，先暂存。
    static DEFERRED_REBUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// 自愈重建期间暂存的重建标记（会话 id），由重放结果决定丢弃还是落盘。
    static PENDING_REBUILT: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// 在「自愈内部重建」标记下执行 `f`：期间任何 `note_rebuilt` 都**只暂存**，
/// 由 [`discard_pending_rebuilds`] / [`surface_pending_rebuilds`] 定夺。
///
/// 自愈的恢复路径是「剔缓存 + 重新取环境」，重新取环境会走到
/// `create_reporting` → `CreateOutcome::Rebuilt` → 打标。那条提示说的是
/// 「你的运行环境被重建了」：如果这次失败随后被重放成功覆盖，用户不该感知；
/// 如果没重放（`retryable: false`）或重放仍失败，提示必须留下。
pub(crate) fn with_deferred_rebuild<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            DEFERRED_REBUILD.with(|flag| flag.set(self.0));
        }
    }
    let previous = DEFERRED_REBUILD.with(|flag| flag.replace(true));
    let _restore = Restore(previous);
    f()
}

fn deferring_rebuild() -> bool {
    DEFERRED_REBUILD.with(|flag| flag.get())
}

/// 丢掉暂存的重建标记：用户不会看到「运行环境已重建」。
///
/// 只在**这次失败已被重放成功覆盖**时调用。
pub(crate) fn discard_pending_rebuilds() {
    PENDING_REBUILT.with(|pending| pending.borrow_mut().clear());
}

/// 把暂存的重建标记落到真集合：下一回合用户会看到「运行环境已重建」。
///
/// 没重放（`retryable: false`）或重放仍失败时调用——用户这次操作确实失败了。
pub(crate) fn surface_pending_rebuilds() {
    let pending: Vec<String> =
        PENDING_REBUILT.with(|pending| std::mem::take(&mut *pending.borrow_mut()));
    for conversation in pending {
        insert_rebuilt(&conversation);
    }
}

fn note_rebuilt(conversation_id: &str) {
    let cid = conversation_id.trim();
    if cid.is_empty() {
        return;
    }
    if deferring_rebuild() {
        PENDING_REBUILT.with(|pending| pending.borrow_mut().push(cid.to_string()));
        log::info!("sandbox rebuilt deferred (self-heal) conversation={cid}");
        return;
    }
    insert_rebuilt(cid);
}

/// 真正打标（暂存路径与正常路径共用）。
fn insert_rebuilt(conversation_id: &str) {
    if let Ok(mut set) = rebuilt_sessions().lock() {
        set.insert(conversation_id.to_string());
    }
}

/// 测试用：模拟自愈重建内部的一次打标（真实路径由 `resolve_session_env` 触发）。
#[cfg(test)]
pub(crate) fn note_rebuilt_for_test(conversation_id: &str) {
    note_rebuilt(conversation_id);
}

/// 给绑在某个 cache id 上的**所有**会话打重建标记。
///
/// 容器按 cache id 共享（登录用户一台），底层剔除缓存时手里只有 cache id；
/// 它上面的每个会话下次起回合都会用这台新容器，所以都要提示。
fn note_rebuilt_for_cache(cache_id: &str) {
    for conversation in conversations_for_cache_id(cache_id) {
        note_rebuilt(&conversation);
    }
}

/// 本会话上次环境绑定是否发生过「重建」；取用即清除。
///
/// 调用点固定在 [`resolve_turn_session`] 之后、回合真正开跑之前
/// （`chat_service::session_inner`），由它决定要不要给用户一条提示。
pub fn take_rebuilt_flag(conversation_id: &str) -> bool {
    let cid = conversation_id.trim();
    if cid.is_empty() {
        return false;
    }
    rebuilt_sessions()
        .lock()
        .map(|mut set| set.remove(cid))
        .unwrap_or(false)
}

/// 生效的沙箱配额。
///
/// `POINTER_SERVER_ENVIRONMENT_{CPUS,MEMORY_MB,DISK_MB}` 覆盖默认值；
/// 显式设成 `0` 表示**不限制**（给需要跑重活的部署留后门）。
pub fn sandbox_resource_limits() -> (Option<f32>, Option<u32>, Option<u32>) {
    fn disabled(key: &str) -> bool {
        std::env::var(key).map(|v| v.trim() == "0").unwrap_or(false)
    }
    let cpus = if disabled("POINTER_SERVER_ENVIRONMENT_CPUS") {
        None
    } else {
        Some(crate::server_config::environment_cpus().unwrap_or(DEFAULT_SANDBOX_CPUS))
    };
    let memory_mb = if disabled("POINTER_SERVER_ENVIRONMENT_MEMORY_MB") {
        None
    } else {
        Some(crate::server_config::environment_memory_mb().unwrap_or(DEFAULT_SANDBOX_MEMORY_MB))
    };
    let disk_mb = if disabled("POINTER_SERVER_ENVIRONMENT_DISK_MB") {
        None
    } else {
        Some(crate::server_config::environment_disk_mb().unwrap_or(DEFAULT_SANDBOX_DISK_MB))
    };
    (cpus, memory_mb, disk_mb)
}

struct Cached {
    env: Arc<RemoteEnv>,
    last_used: Instant,
}

fn cache() -> &'static Mutex<HashMap<String, Cached>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Cached>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// local 档位的会话环境缓存。
///
/// 为什么需要：沙箱档位的部署里，工具线程（`spawn_blocking` / tokio 换线程）靠
/// [`env_for_conversation`] 按会话重放绑定。local 档位以前什么都不绑，重放时查不到
/// → `effective_env()` 按**部署档位**返回 `DeniedEnv`，admin 的宿主工具全线报
/// 「工作区目录无效或不存在」。这里按会话记一份 `LocalEnv`，让"admin 走宿主 +
/// 普通用户走沙箱"在同一个进程里并存。
///
/// 不需要空闲淘汰：`LocalEnv` 只有几个路径，没有可回收的资源；会话删除时由
/// [`release`] 摘掉。
fn local_cache() -> &'static Mutex<HashMap<String, SessionEnv>> {
    static CACHE: OnceLock<Mutex<HashMap<String, SessionEnv>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_local(conversation_id: &str, env: SessionEnv) {
    if let Ok(mut map) = local_cache().lock() {
        map.insert(conversation_id.to_string(), env);
    }
}

/// 测试用：等价于跑过一次 local 档位的 [`bind_and_resolve_workspace`]。
#[cfg(test)]
pub(crate) fn remember_local_for_test(conversation_id: &str, workspace: &Path) {
    let session = SessionEnv::open_roots(
        &format!("c:{conversation_id}"),
        workspace,
        workspace,
        workspace,
    )
    .expect("test session");
    remember_local(conversation_id, session);
}

/// 测试用：直接登记一个会话的执行环境（任意档位，不起沙箱）。
#[cfg(test)]
pub(crate) fn remember_env_for_test(conversation_id: &str, env: Arc<dyn Environment>) {
    if let Ok(mut map) = test_bound_cache().lock() {
        map.insert(conversation_id.to_string(), env);
    }
}

#[cfg(test)]
fn test_bound_cache() -> &'static Mutex<HashMap<String, Arc<dyn Environment>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<dyn Environment>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
fn test_bound_for(conversation_id: &str) -> Option<Arc<dyn Environment>> {
    test_bound_cache()
        .lock()
        .ok()
        .and_then(|map| map.get(conversation_id).cloned())
}

pub fn bound_session(conversation_id: &str) -> Option<SessionEnv> {
    cached_local(conversation_id)
}

fn cached_local(conversation_id: &str) -> Option<SessionEnv> {
    local_cache()
        .lock()
        .ok()
        .and_then(|map| map.get(conversation_id).cloned())
}

// ---------------------------------------------------------------------------
// 用户级：不经过会话，直接按用户查已建好的环境（设计稿 3A.1）。
// ---------------------------------------------------------------------------

/// `user_key` → 该用户沙箱的缓存键（`u:<key>:<backend>:<tier>:<template>`）。
///
/// 为什么不用「查缓存时扫键前缀」：那要靠字符串形状推断归属，键格式一变（或
/// `user_key` 里出现分隔符）就会把别人的环境认成自己的，而且每查一次要扫全表。
/// 这里改成显式映射：写入点只有一个（[`remember_binding`] 在真正建/复用沙箱时被
/// 调用，键由 [`sandbox_cache_id`] 生成），查询是纯查表 O(1)，归属由写入点决定。
/// 键本身仍然只有 [`sandbox_cache_id`] 一种（不另建 key）。
fn user_env_bindings() -> &'static Mutex<HashMap<String, String>> {
    static BINDINGS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    BINDINGS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_user_binding(user_key: &str, cache_id: &str) {
    let key = user_key.trim();
    if key.is_empty() {
        return;
    }
    if let Ok(mut map) = user_env_bindings().lock() {
        map.insert(key.to_string(), cache_id.to_string());
    }
}

fn user_binding_for(user_key: &str) -> Option<String> {
    user_env_bindings()
        .lock()
        .ok()
        .and_then(|map| map.get(user_key).cloned())
}

/// 用户级 local 档位环境：`home` / `data` 固定是该用户树，工作区是该用户 `data`
/// 下的默认工作区。
///
/// 与 [`local_cache`] 分开存：会话环境带的是**这个会话**选中的工作区，用户级取的
/// 是默认工作区——同一用户的两个会话可能选不同目录，用户级不能借用其中一个。
fn user_local_cache() -> &'static Mutex<HashMap<String, SessionEnv>> {
    static CACHE: OnceLock<Mutex<HashMap<String, SessionEnv>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_user_local(session_user_id: &str, session: SessionEnv) {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        return;
    }
    if let Ok(mut map) = user_local_cache().lock() {
        map.insert(crate::user_key::user_key(uid), session);
    }
}

/// 按用户查已建好的执行环境（**不依赖会话、不依赖线程局部**）。
///
/// 容器档位查沙箱缓存（缓存键在登录用户下与会话无关），local 档位查用户级
/// `LocalEnv`。都没有返回 `None`——调用方（[`crate::user_ctx::get_or_create`]）据此
/// 决定是否新建，**不允许**回落宿主。
///
/// 命中会刷新沙箱活跃时间（和 [`env_for_conversation`] 一致）：按用户查是一次真实
/// 访问，不是面板轮询。轮询场景要用只读版本时再单独加 `*_peek`。
pub fn env_for_user(user_key: &str) -> Option<Arc<dyn Environment>> {
    let key = user_key.trim();
    if key.is_empty() {
        return None;
    }
    if let Some(session) = user_local_cache()
        .lock()
        .ok()
        .and_then(|map| map.get(key).cloned())
    {
        return Some(session.environment());
    }
    let cache_id = user_binding_for(key)?;
    if let Ok(mut map) = cache().lock() {
        if let Some(hit) = map.get_mut(&cache_id) {
            hit.last_used = Instant::now();
            return Some(hit.env.clone() as Arc<dyn Environment>);
        }
    }
    cached_docker_hit(&cache_id).map(|hit| hit as Arc<dyn Environment>)
}

/// 工具层 / 预热路径的「便宜取用」：锁内做懒淘汰 + 存活校验，锁外做 `docker stop`。
///
/// 容器停了就返回 `None`（顺便剔除缓存条目），由调用方走 acquire 路径——那条路径
/// 会先尝试 `docker start` 恢复，恢复不了才重建。这里不建容器。
fn cached_docker_hit(cache_id: &str) -> Option<Arc<crate::env::docker::DockerEnv>> {
    let (hit, idle) = match docker_cache().lock() {
        Ok(mut map) => {
            let idle = evict_idle_docker(&mut map, Instant::now());
            let hit = cached_docker_alive(&mut map, cache_id);
            (hit, idle)
        }
        Err(_) => return None,
    };
    stop_idle_containers(idle, hit.as_ref().map(|env| env.container_name()));
    hit
}

/// 建/取某个用户的执行环境；拿不到就报错，**不回落宿主**。
///
/// local 档位直接建用户树的 `LocalEnv`（不碰网络）；容器档位只**复用**已存在的
/// 沙箱（登录预热建好的那份，或会话建好的那份），不在这里起容器——后台循环
/// （MCP watchdog / 技能 curator）会遍历磁盘上所有已知用户，在这里建容器等于
/// 给每个用户都拉一个沙箱。
///
/// 需要「真的把容器建出来」的只有登录预热，走 [`ensure_user_env_for_warm`]。
///
/// 远程 envd 档位仍然拿不到（沙箱地址按会话分配），保持报错、不擅自起沙箱。
pub(crate) fn ensure_user_env(user_id: &str) -> Result<Arc<dyn Environment>> {
    ensure_user_env_impl(user_id, false)
}

/// 登录预热用：容器档位下按用户把沙箱容器**建出来**（[`crate::user_ctx::warm`] 专用）。
///
/// 与 [`ensure_user_env`] 的唯一差别就是容器档位允许新建；拿到之后写进沙箱缓存与
/// 用户索引，首回合 [`acquire_docker`] 直接复用同一个容器。
pub(crate) fn ensure_user_env_for_warm(user_id: &str) -> Result<Arc<dyn Environment>> {
    ensure_user_env_impl(user_id, true)
}

/// 该用户数据卷的**宿主视图**：`home` / `data` 两棵树在宿主上的 `LocalEnv`。
///
/// 只给**只读**入口用（聊天附件预览 / 下载 / 流播）：会话没有沙箱时，文件本来就在
/// 该用户的卷里。docker / desktop 档位下 guest `/home/pointer` 就是 home 这棵宿主目录的
/// bind mount 源（[`MountPlan::for_session_with_options`]），数据根 `/home/pointer/.pointer`
/// 是它下面的 `.pointer`，所以宿主视图读到的是
/// **同一份字节**；远端 envd 档位没有这层同源关系，回落只会得到「文件不存在」——
/// 那也比拿宿主同名文件冒充、或者为一次 GET 去建沙箱要好。
///
/// 三条边界，缺一条就会变成另一个东西：
///
/// - **不建容器**：一次 GET 不该有 `docker run` 这种副作用。要建容器的只有登录预热
///   （[`ensure_user_env_for_warm`]）；[`ensure_user_env`] 在容器档位下会直接报
///   「还没有已创建的沙箱」，所以不能拿它当只读回落。
/// - **不是整机直通**：[`crate::env::LocalEnv::for_user`] 只挂该用户的 home / data
///   （外加该用户 `data/workspaces`），不是 [`crate::env::LocalEnv::new`] 的恒等映射。
/// - **不越权**：`home_root` / `data_root` 只指向这个 `user_id` 的树，不是别人的；
///   路径归属仍由原有两层判——rel 自带的会话段 / 显式 actor（`media_abs_path`），
///   以及入口层的 `require_media_rel_access`（跨用户 403）。这份视图不放大任何一层。
pub fn user_host_view_env(user_id: &str) -> Result<Arc<dyn Environment>> {
    user_host_view_env_for(user_id, "")
}

/// [`user_host_view_env`] 的**带会话**版本：匿名会话的用户树是
/// `users/anon/{conversation}`（[`crate::user_data_paths::user_tree_dir`]），没有
/// user id 可查，必须把会话 id 一起给。登录用户忽略 `conversation_id`——归属规则与
/// `user_data_paths` 同源，不在这里另起一套。
pub fn user_host_view_env_for(
    session_user_id: &str,
    conversation_id: &str,
) -> Result<Arc<dyn Environment>> {
    let uid = session_user_id.trim();
    let conv = conversation_id.trim();
    if uid.is_empty() && conv.is_empty() {
        anyhow::bail!("无法确定用户（空用户 id 且无会话 id）的数据卷宿主视图");
    }
    user_host_view_env_with(
        uid,
        conv,
        !uid.is_empty() && crate::env::user_tier_is_local(uid),
    )
}

/// [`user_host_view_env_for`] 的本体：档位判据可注入（单测不碰全局配置）。
///
/// `local_tier = true`：local 档位（单机单用户）的宿主视图——`home` 是真实家目录、
/// `data` 是宿主 `{app_data}`，**不建 `users/<uid>`**。匿名会话（空用户 id）没有
/// 「单用户」可言，仍走 `users/anon/{conversation}`，按会话隔离。
fn user_host_view_env_with(
    session_user_id: &str,
    conversation_id: &str,
    local_tier: bool,
) -> Result<Arc<dyn Environment>> {
    let uid = session_user_id.trim();
    let conv = conversation_id.trim();
    if local_tier {
        let layout = crate::user_data_paths::host_layout(uid)?;
        let workspace = layout.data.join("workspaces");
        std::fs::create_dir_all(&workspace)
            .with_context(|| format!("create workspace {}", workspace.display()))?;
        return Ok(Arc::new(crate::env::LocalEnv::for_user(
            layout.home,
            layout.data,
            workspace,
        )));
    }
    let buckets = crate::env::skill_bucket_mode_for_user(uid);
    // 显式 `users_root`：这个分支就是**容器档位**的 per-user 树，判据已由调用方给定
    // （`local_tier = false`），不能再让它读一遍全局配置。
    let layout = crate::user_data_paths::ensure_user_layout_at(
        &crate::user_data_paths::users_root()?,
        uid,
        conv,
        buckets,
    )?;
    let workspace = layout.data.join("workspaces");
    std::fs::create_dir_all(&workspace)
        .with_context(|| format!("create workspace {}", workspace.display()))?;
    Ok(Arc::new(
        crate::env::LocalEnv::for_user(layout.home, layout.data, workspace)
            .with_shared_skill_buckets_as_mount_points(buckets.is_mount_point()),
    ))
}

// ---------------------------------------------------------------------------
// 后台任务 / 建环境流程取环境的唯一入口（设计 §11.3 / §11.4）。
// ---------------------------------------------------------------------------

/// 取用户环境的**用途**。
///
/// 用途决定「拿哪个环境」，不是「怎么用」：同一个 `user_id` 在不同用途下可能是不同
/// 的实例（容器里的用户环境 vs 宿主上的用户两棵树），所以用途必须显式传，不能靠
/// 调用方猜档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvUse {
    /// 后台任务：碰用户卷，就必须在该用户的环境里碰。
    ///
    /// 容器 / 远端档位下**必须等已存在的环境**，没有就报错——后台循环（MCP watchdog
    /// / 技能 curator）会遍历磁盘上所有已知用户，在这里建容器等于给每个用户都拉一个
    /// 沙箱。登录预热要建容器，走 [`ensure_user_env_for_warm`]，不经过这里。
    Background,
    /// 建环境流程专用：给物化技能用，宿主视图。
    ///
    /// 技能物化发生在环境建好之前（先有鸡后有蛋），只能看宿主上的用户两棵树。
    /// 拿到的是 [`crate::env::LocalEnv::for_user`]：`uses_host_filesystem` 为 true，
    /// 但路径不跨出该用户的 `home` / `data`。
    Bootstrap,
    /// 必须在容器之前落盘的存储操作（上传附件、生成媒体、语音转写产物）。
    ///
    /// 与 `Bootstrap` 拿到的是同一个东西（[`user_host_view_env`]：宿主上的用户两棵树），
    /// 分开只因为**理由不同、调用点白名单不同**：这里不是「建环境期只能看宿主」，而是
    /// 「新会话第一条消息就带附件时容器还没建」。文件必须先写进用户卷——容器建好后
    /// `/home/pointer/.pointer` 就是这份卷的挂载源，写晚了就没地方落，写到别处则重建容器后读不到。
    Volume,
}

impl EnvUse {
    /// 错误文案里用来指明「是哪一种用途」。
    fn as_str(self) -> &'static str {
        match self {
            Self::Background => "后台任务（Background）",
            Self::Bootstrap => "建环境流程（Bootstrap）",
            Self::Volume => "容器之前的用户卷落盘（Volume）",
        }
    }
}

/// 后台任务 / 建环境流程 / 容器之前落盘取用户环境的唯一入口。
///
/// - `Background` 复用 [`ensure_user_env`]：local 档位直接建用户树的 `LocalEnv`，
///   容器 / 远端档位只**复用已存在**的环境，没有就报错（不抢建、不回落宿主）。
/// - `Bootstrap` / `Volume` 复用 [`user_host_view_env`]：宿主上的用户两棵树。
///   两者实现相同、理由不同（建环境期 vs 必须在容器之前落盘），调用点白名单分开。
///
/// 三种用途都**不回落**整机宿主视图；空用户 id 直接报错并说明用途。
/// 匿名会话（没有 user id，用户树由会话 id 定位）走 [`user_host_view_env_for`]，
/// 不在这个入口里——它需要 `conversation_id`。
pub fn user_env(user_id: &str, use_: EnvUse) -> Result<Arc<dyn Environment>> {
    user_env_with(user_id, use_, ensure_user_env, user_host_view_env)
}

/// [`user_env`] 的本体：两种用途都可注入（单测不碰真 docker / 真实用户树）。
fn user_env_with<B, S>(
    user_id: &str,
    use_: EnvUse,
    background: B,
    bootstrap: S,
) -> Result<Arc<dyn Environment>>
where
    B: FnOnce(&str) -> Result<Arc<dyn Environment>>,
    S: FnOnce(&str) -> Result<Arc<dyn Environment>>,
{
    let uid = user_id.trim();
    if uid.is_empty() {
        anyhow::bail!(
            "无法确定用户（空用户 id）的执行环境（用途：{}）",
            use_.as_str()
        );
    }
    match use_ {
        EnvUse::Background => background(uid).with_context(|| {
            format!(
                "取用户 {uid} 的执行环境失败（用途：{}）：容器 / 远端档位下必须已有该用户的环境，后台任务不抢建",
                use_.as_str()
            )
        }),
        // `Volume` 与 `Bootstrap` 取的是同一个宿主视图：实现相同，理由与调用点白名单分开。
        EnvUse::Bootstrap | EnvUse::Volume => bootstrap(uid).with_context(|| {
            format!("取用户 {uid} 的宿主视图失败（用途：{}）", use_.as_str())
        }),
    }
}

fn ensure_user_env_impl(
    user_id: &str,
    allow_container_create: bool,
) -> Result<Arc<dyn Environment>> {
    let uid = user_id.trim();
    if uid.is_empty() {
        anyhow::bail!("无法确定用户（空用户 id）的执行环境");
    }
    let key = crate::user_key::user_key(uid);
    if let Some(env) = env_for_user(&key) {
        return Ok(env);
    }
    let cfg = ProviderConfig::from_env().context("读取执行环境配置失败")?;
    ensure_user_env_with(
        &cfg,
        uid,
        allow_container_create,
        |cfg, uid| cfg.resolve(Some(uid)),
        ensure_user_docker_env,
    )
}

/// [`ensure_user_env`] 的本体：档位解析与建容器都可注入（单测不碰真 docker / 全局配置）。
fn ensure_user_env_with<R, C>(
    cfg: &ProviderConfig,
    user_id: &str,
    allow_container_create: bool,
    resolve: R,
    create_docker: C,
) -> Result<Arc<dyn Environment>>
where
    R: FnOnce(&ProviderConfig, &str) -> Result<ResolvedEnv>,
    C: FnOnce(&ProviderConfig, &str, Tier) -> Result<Arc<dyn Environment>>,
{
    let uid = user_id.trim();
    let desired =
        resolve(cfg, uid).with_context(|| format!("解析用户执行档位失败（user={uid}）"))?;
    match (desired.tier, desired.backend) {
        (Tier::Local, _) => {
            // local 档位（单机单用户）：**不建 per-user 树**，直接用宿主家目录那一套。
            // 档位已经解析完，这里不再读配置。
            let session = SessionEnv::open_host(uid, "")?;
            remember_user_local(uid, session.clone());
            Ok(session.environment())
        }
        (tier, Backend::Docker) if allow_container_create => create_docker(cfg, uid, tier),
        (tier, Backend::Docker) => anyhow::bail!(
            "无法确定用户 {uid} 的执行环境：{} 档位下该用户还没有已创建的沙箱",
            tier.as_str()
        ),
        (tier, _) => anyhow::bail!(
            "无法确定用户 {uid} 的执行环境：{} 档位下该用户还没有已创建的沙箱（按用户预建只支持 local / docker 后端）",
            tier.as_str()
        ),
    }
}

/// 按用户建/复用沙箱容器（**不需要会话 id**）。
///
/// 登录用户的容器名是 `pointer-sbx-u-{user_key}`、挂载只有该用户的 home、
/// 工作区是默认项目——三样都与会话无关（`user_data_paths` 对已登录用户忽略
/// `conversation_id`，见 [`crate::user_data_paths::user_home_host`]）。所以登录预热用
/// 「无会话」形态就能建出**会话真正会复用的那个容器**，不需要伪造一个假会话 id。
///
/// 会话首回合走 [`acquire_docker`]：缓存键同源（[`sandbox_cache_id`] 对登录用户忽略
/// 会话），命中这份环境；工作区不同只更新数据面 cwd，不重建容器。
fn ensure_user_docker_env(
    cfg: &ProviderConfig,
    user_id: &str,
    tier: Tier,
) -> Result<Arc<dyn Environment>> {
    ensure_user_docker_env_with(cfg, user_id, tier, |spec| {
        crate::env::docker::DockerEnv::create(spec).map(Arc::new)
    })
}

/// [`ensure_user_docker_env`] 的本体：建容器动作可注入（单测断言被调用，不真起容器）。
fn ensure_user_docker_env_with<F>(
    cfg: &ProviderConfig,
    user_id: &str,
    tier: Tier,
    create: F,
) -> Result<Arc<dyn Environment>>
where
    F: FnOnce(crate::env::docker::DockerSpec) -> Result<Arc<crate::env::docker::DockerEnv>>,
{
    let uid = user_id.trim();
    let key = crate::user_key::user_key(uid);
    if let Some(env) = env_for_user(&key) {
        return Ok(env);
    }
    let template = cfg
        .template
        .clone()
        .unwrap_or_else(|| crate::env::remote::DEFAULT_TEMPLATE.to_string());
    let cache_id = sandbox_cache_id(
        uid,
        "",
        crate::env::provider::Backend::Docker,
        tier,
        &template,
    );
    let creation_lock = conversation_creation_lock(&cache_id);
    let _creating = creation_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // 单飞后再查一次：另一个线程可能刚建好（登录预热与首回合撞车）。
    if let Some(env) = env_for_user(&key) {
        return Ok(env);
    }
    let spec = docker_spec_for(cfg, "", uid, None, tier)?;
    let env = create(spec)?;
    if let Ok(mut map) = docker_cache().lock() {
        map.insert(cache_id.clone(), (env.clone(), Instant::now()));
    }
    remember_user_binding(&key, &cache_id);
    log::info!(
        "sandbox warmed (docker) user={uid} cache_id={cache_id} container={}",
        env.container_name()
    );
    Ok(env)
}

/// 用户登出 / 用户树失效：摘掉用户级缓存条目。
///
/// 只清「按用户查」这条索引与用户级 `LocalEnv`；沙箱容器本身归会话生命周期管
/// （[`release`] / 空闲淘汰），这里不销毁——登出时可能还有会话在跑。
pub(crate) fn forget_user_env(user_key: &str) {
    let key = user_key.trim();
    if key.is_empty() {
        return;
    }
    if let Ok(mut map) = user_env_bindings().lock() {
        map.remove(key);
    }
    if let Ok(mut map) = user_local_cache().lock() {
        map.remove(key);
    }
}

/// 测试用：把一个 local 档位的用户环境登记进用户索引（不起沙箱、不碰真实用户树）。
#[cfg(test)]
pub(crate) fn remember_user_env_for_test(
    session_user_id: &str,
    home: &Path,
    data: &Path,
    workspace: &Path,
) -> SessionEnv {
    let scope = super::SessionScope::id_for(session_user_id, "").expect("test scope");
    let session = SessionEnv::open_roots(&scope, home, data, workspace).expect("test session");
    remember_user_local(session_user_id, session.clone());
    session
}

/// 解析本会话应使用的环境；`None` = **local 档位**（宿主直跑）。
///
/// 返回 `None` 不代表"什么都不用绑"：调用方（[`bind_and_resolve_workspace`] /
/// [`bind_if_absent`]）要绑一个工作区正确的 `LocalEnv`，工具线程才重放得到。
///
/// headless 档位会创建或复用沙箱（会发网络请求）。
pub fn resolve_session_env(
    cfg: &ProviderConfig,
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: Option<&Path>,
) -> Result<Option<Arc<dyn Environment>>> {
    let ResolvedEnv { tier, backend } = cfg.resolve(Some(session_user_id))?;
    match (tier, backend) {
        (Tier::Local, _) => Ok(None),
        (_, Backend::Envd) => {
            let env = acquire_remote(cfg, conversation_id, session_user_id, workspace_root, tier)?;
            Ok(Some(env as Arc<dyn Environment>))
        }
        (_, Backend::Docker) => {
            let env = acquire_docker(cfg, conversation_id, session_user_id, workspace_root, tier)?;
            Ok(Some(env as Arc<dyn Environment>))
        }
        (_, Backend::Host) => anyhow::bail!("environment: 非 local 档位不能用 host 后端"),
    }
}

/// 同 [`resolve_session_env`]，配置从 server config / 环境变量读取。
pub fn resolve_session_env_for_current(
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: Option<&Path>,
) -> Result<Option<Arc<dyn Environment>>> {
    let cfg = ProviderConfig::from_env()?;
    resolve_session_env(&cfg, conversation_id, session_user_id, workspace_root)
}

/// 工具分发 / 子智能体线程重放用：档位相符就沿用，不符就按当前用户重绑。
///
/// local 档位也算"要绑"：绑一个 `LocalEnv`（工作区取 `workspace_root`）。
pub fn bind_if_absent(
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: Option<&Path>,
) -> Result<Option<EnvironmentGuard>> {
    let fallback = workspace_root
        .map(|path| path.to_path_buf())
        .unwrap_or_default();
    let (guard, _) = bind_and_resolve_workspace(conversation_id, session_user_id, fallback)?;
    Ok(guard)
}

/// 按会话查已建好的环境（**不依赖线程局部**）。
///
/// tokio 任务在 await 点可能换线程，`spawn_blocking` 更是必然换线程，
/// thread-local 绑定在那些位置读不到——凡是"当前线程上有没有环境"都可能错的
/// 地方，改用这个按 conversation_id 查。
pub fn env_for_conversation(conversation_id: &str) -> Option<Arc<dyn Environment>> {
    #[cfg(test)]
    if let Some(env) = test_bound_for(conversation_id) {
        return Some(env);
    }
    // local 档位（admin / standalone）也要能按会话重放：工具线程上没有 thread-local，
    // 查不到就会退到 `DeniedEnv`，宿主工具全线失效。
    if let Some(local) = cached_local(conversation_id) {
        return Some(local.environment());
    }
    let cache_id = binding_for(conversation_id).unwrap_or_else(|| conversation_id.to_string());
    // 两条后端各有一份缓存；工具层不关心后端，这里统一查。
    if let Ok(mut map) = cache().lock() {
        if let Some(hit) = map.get_mut(&cache_id) {
            hit.last_used = Instant::now();
            return Some(hit.env.clone() as Arc<dyn Environment>);
        }
    }
    // 工具层是「便宜取用」：容器停了就返回 None（顺便剔除缓存），
    // 由调用方走 acquire 路径（先 `docker start` 恢复，恢复不了才重建）。
    cached_docker_hit(&cache_id).map(|hit| hit as Arc<dyn Environment>)
}

/// 按会话查已建好的 [`SessionEnv`]（不依赖线程局部）。
///
/// 给需要显式恢复会话作用域的入口用（IM 出站、cron 交付等）：
/// 这些入口跑在回合快照之外，但会话环境仍在缓存里。
pub fn session_env_for_conversation(conversation_id: &str) -> Option<SessionEnv> {
    if let Some(local) = cached_local(conversation_id) {
        return Some(local);
    }
    let env = env_for_conversation(conversation_id)?;
    SessionEnv::wrap("", conversation_id, env).ok()
}

/// 只查不碰：命中不刷新 `last_used`。
///
/// 给面板轮询用——面板每隔几秒问一次"有没有桌面"，如果按普通查询算活跃，
/// 30 分钟空闲回收就永远不会触发（只要面板开着容器就活着）。
pub fn env_for_conversation_peek(conversation_id: &str) -> Option<Arc<dyn Environment>> {
    // local 档位（admin / standalone）也要能查到：否则面板对「宿主环境」的会话
    // 永远答「没有环境」。local 缓存里没有活跃时间，天然满足「只读不刷」。
    if let Some(local) = cached_local(conversation_id) {
        return Some(local.environment());
    }
    let cache_id = binding_for(conversation_id).unwrap_or_else(|| conversation_id.to_string());
    if let Ok(map) = cache().lock() {
        if let Some(hit) = map.get(&cache_id) {
            return Some(hit.env.clone() as Arc<dyn Environment>);
        }
    }
    // 懒淘汰照旧跑（面板常开时它是唯一会让空闲容器退场的路径），只是现在改成
    // 「stop 保留」；`docker stop` 同样放在锁外。
    let (hit, idle) = match docker_cache().lock() {
        Ok(mut map) => {
            let idle = evict_idle_docker(&mut map, Instant::now());
            let hit = map.get(&cache_id).map(|(env, _)| env.clone());
            (hit, idle)
        }
        Err(_) => return None,
    };
    stop_idle_containers(idle, hit.as_ref().map(|env| env.container_name()));
    hit.map(|hit| hit as Arc<dyn Environment>)
}

/// 接管期间「别回收这个容器」的标记。
///
/// 与 `env_for_conversation_peek` 配套：面板轮询不再刷新活跃时间，改由接管页
/// 显式 pin，关掉接管页再 unpin。
///
/// pin **没有时间上限**：只有显式的 unpin 会解除它。浏览器异常退出（关标签页 /
/// 断网 / 合盖）那一次由桌面 WS 的断开路径补上（见 `server/src/sandbox_desktop.rs`），
/// 容器本身仍按原有规则回收（空闲 1 小时 + 无活跃回合 + 无活跃终端）。
fn pinned_set() -> &'static Mutex<std::collections::HashSet<String>> {
    static PINNED: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    PINNED.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// 接管页打开/关闭时调用。pin 住的会话不参与空闲淘汰。
pub fn set_pinned(conversation_id: &str, pinned: bool) {
    if let Ok(mut set) = pinned_set().lock() {
        if pinned {
            set.insert(conversation_id.to_string());
        } else {
            set.remove(conversation_id);
        }
    }
}

/// 这个会话是否被接管页 pin 住。
///
/// `set_pinned` 的读侧：服务端的桌面 WS 代理用它做「断开就清 pin」的断言，
/// 其它地方（空闲淘汰、容器清扫）都走这里。
pub fn is_pinned(conversation_id: &str) -> bool {
    pinned_set()
        .lock()
        .map(|set| set.contains(conversation_id))
        .unwrap_or(false)
}

/// 工具分派点用：按会话**缓存**重放环境绑定。
///
/// 与 [`bind_if_absent`] 的区别：这里不重新解析 provider（工具线程上没有
/// session_user 线程局部，重解析可能得到不同档位），只看该会话的环境缓存：
/// 沙箱（envd / docker）或 local 档位的 `LocalEnv` 都算。
/// 都没有（会话还没跑过对话）→ 返回 `None`。
pub fn bind_cached(conversation_id: &str) -> Option<EnvironmentGuard> {
    if current_session().is_some() {
        return None;
    }
    let session = cached_local(conversation_id)?;
    log::debug!(
        "bind_env: replay cached conversation={conversation_id} kind={:?} scope={}",
        session.kind(),
        session.scope().id
    );
    Some(EnvironmentGuard::enter(session))
}

/// 绑定本会话环境，并给出工具层应当使用的工作区根。
///
/// 沙箱档位返回 guest 路径（`/home/pointer/.pointer/workspaces/...` 或默认项目）；
/// local 档位绑 `LocalEnv` 并返回 `fallback`（宿主路径，路径映射恒等）。
/// 本线程已经绑着**同一档位、且该会话能重放**的环境时沿用它。
/// 线程上残留的是另一个用户的沙箱（或 `DeniedEnv`）时，按当前用户重新绑定，
/// 不把 admin 的本机执行留在上一个用户的环境里。
///
/// 返回 `String` 是为了对齐 `SessionWorkDirGuard` 的入参类型。
pub fn bind_and_resolve_workspace(
    conversation_id: &str,
    session_user_id: &str,
    fallback: impl Into<PathBuf>,
) -> Result<(Option<EnvironmentGuard>, String)> {
    let cfg = ProviderConfig::from_env().context("读取执行环境配置失败")?;
    bind_and_resolve_workspace_with(&cfg, conversation_id, session_user_id, fallback)
}

fn bind_and_resolve_workspace_with(
    cfg: &ProviderConfig,
    conversation_id: &str,
    session_user_id: &str,
    fallback: impl Into<PathBuf>,
) -> Result<(Option<EnvironmentGuard>, String)> {
    let fallback: PathBuf = fallback.into();
    let desired = cfg.resolve(Some(session_user_id)).with_context(|| {
        format!("解析会话执行档位失败（conversation={conversation_id} user={session_user_id}）")
    })?;
    let already = current_session();
    log::debug!(
        "bind_env: conversation={conversation_id} user={session_user_id} already_bound={:?} tier={} fallback={}",
        already.as_ref().map(|env| env.kind()),
        desired.tier.as_str(),
        fallback.display()
    );
    if let Some(session) = already.as_ref() {
        if thread_env_reusable(session, desired.tier, conversation_id) {
            let workspace = session.workspace_root().to_string_lossy().into_owned();
            remember_execution_context(
                conversation_id,
                session_user_id,
                &workspace,
                session.environment().as_ref(),
            );
            return Ok((None, workspace));
        }
        log::info!(
            "bind_env: conversation={conversation_id} user={session_user_id} thread-local kind={:?} scope={} does not match tier={}, rebinding",
            session.kind(),
            session.scope().id,
            desired.tier.as_str()
        );
    }
    let resolved = resolve_session_env(
        cfg,
        conversation_id,
        session_user_id,
        Some(fallback.as_path()),
    )?;
    log::debug!(
        "bind_env: conversation={conversation_id} resolved={:?}",
        resolved.as_ref().map(|env| env.kind())
    );
    bind_resolved_env(conversation_id, resolved, fallback, session_user_id)
}

/// 解析**本回合**的会话环境，返回 `(SessionEnv, 工具层工作区根)`。
///
/// 与 [`bind_and_resolve_workspace`] 的区别：**不写线程局部**。回合是跨数百个
/// `await` 的长 future，thread-local + RAII 在整回合持有会被并发回合覆盖
/// （见 `env::session_snapshot` 的模块注释）。这里只负责「解析 + 记缓存」，
/// 结果交给 `session_snapshot::install` 挂到 task 上。
///
/// 同档位且本会话已有可重放环境时直接复用缓存，避免重复创建沙箱。
pub fn resolve_turn_session(
    conversation_id: &str,
    session_user_id: &str,
    fallback: impl Into<PathBuf>,
) -> Result<(SessionEnv, String)> {
    let cfg = ProviderConfig::from_env().context("读取执行环境配置失败")?;
    let fallback: PathBuf = fallback.into();
    let desired = cfg.resolve(Some(session_user_id)).with_context(|| {
        format!("解析会话执行档位失败（conversation={conversation_id} user={session_user_id}）")
    })?;
    if let Some(session) = current_session() {
        if snapshot_reusable(&session, desired.tier, conversation_id) {
            let workspace = session.workspace_root().to_string_lossy().into_owned();
            remember_execution_context(
                conversation_id,
                session_user_id,
                &workspace,
                session.environment().as_ref(),
            );
            return Ok((session, workspace));
        }
    }
    let resolved = resolve_session_env(
        &cfg,
        conversation_id,
        session_user_id,
        Some(fallback.as_path()),
    )?;
    let session = materialize_env(
        conversation_id,
        session_user_id,
        resolved,
        fallback.as_path(),
    )?;
    let workspace = session.workspace_root().to_string_lossy().into_owned();
    remember_execution_context(
        conversation_id,
        session_user_id,
        &workspace,
        session.environment().as_ref(),
    );
    Ok((session, workspace))
}

/// 工具线程上的环境绑定。缓存命中就重放；没有缓存时按当前用户重新解析。
///
/// 阻塞线程没有上一段对话留下的 thread-local。只查缓存会在「本回合没把环境
/// 记进会话」时让 `require_session()` 失败。这里补上解析，admin 的本机环境也能建出来。
pub fn bind_cached_or_resolve(
    conversation_id: &str,
    session_user_id: &str,
    workspace: impl Into<PathBuf>,
) -> Result<Option<EnvironmentGuard>> {
    if let Some(guard) = bind_cached(conversation_id) {
        return Ok(Some(guard));
    }
    log::info!(
        "bind_env: conversation={conversation_id} user={session_user_id} cache miss, resolving"
    );
    let (guard, _) = bind_and_resolve_workspace(conversation_id, session_user_id, workspace)?;
    if guard.is_none() {
        log::warn!(
            "bind_env: conversation={conversation_id} user={session_user_id} resolved without a thread binding"
        );
    }
    Ok(guard)
}

/// 这份会话环境是否属于该用户。
///
/// uid 为空（匿名会话）时无法核对，按「调用方显式给出的会话」处理；
/// 非空时必须与 `SessionScope::id_for(uid)` 一致。**不读任何线程局部**：
/// 归属判断只能看显式传入的会话。
pub fn session_env_matches_user(session: &SessionEnv, session_user_id: &str) -> bool {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        return true;
    }
    match super::SessionScope::id_for(uid, "") {
        Ok(expected) => session.scope().id == expected,
        Err(_) => false,
    }
}

/// 这份环境是不是当前用户该用的档位。`DeniedEnv` 一律不算。
///
/// 身份为空时无法核对档位，只拒绝「未绑定」占位。配置读不出来或档位解析失败时
/// 也不把残留环境当成匹配。
pub fn env_matches_session_user(env: &dyn Environment, session_user_id: &str) -> bool {
    if env.path_map().is_host_passthrough() {
        return false;
    }
    let uid = session_user_id.trim();
    if uid.is_empty() {
        return false;
    }
    let Ok(expected) = super::SessionScope::id_for(uid, "") else {
        return false;
    };
    let Some(session) = current_session() else {
        return false;
    };
    if session.scope().id != expected || session.kind() != env.kind() {
        return false;
    }
    let cfg = match ProviderConfig::from_env() {
        Ok(cfg) => cfg,
        Err(error) => {
            log::warn!(
                "bind_env: cannot read environment config while checking user={uid}: {error:#}"
            );
            return false;
        }
    };
    match cfg.resolve(Some(uid)) {
        Ok(desired) => env_kind_matches_tier(env.kind(), desired.tier),
        Err(error) => {
            log::warn!("bind_env: tier resolve failed user={uid}: {error:#}");
            false
        }
    }
}

fn env_kind_matches_tier(kind: super::EnvKind, tier: Tier) -> bool {
    match tier {
        Tier::Local => kind == super::EnvKind::Local,
        Tier::Headless => kind == super::EnvKind::Headless,
        Tier::Desktop => kind == super::EnvKind::Desktop,
    }
}

/// 本线程上的环境能否直接给这个用户用。
///
/// 档位要对上，而且这个会话已经有一份可重放的环境。线程上残留的
/// 另一个档位的环境不能算。
fn thread_env_reusable(session: &SessionEnv, tier: Tier, conversation_id: &str) -> bool {
    if !env_kind_matches_tier(session.kind(), tier) {
        return false;
    }
    match cached_local(conversation_id) {
        Some(cached) => session.same_scope(&cached) && env_kind_matches_tier(cached.kind(), tier),
        None => false,
    }
}

/// 回合快照能否直接复用：档位 / 作用域相符，**并且后端资源还活着**。
///
/// 容器被 `docker stop` / OOM 杀掉后，快照里的实例仍然指向它。直接返回快照会让
/// 整回合都打在死容器上；这里拦下来，让调用方继续走 [`resolve_session_env`]
/// （docker 后端会剔除缓存并重建）。
fn snapshot_reusable(session: &SessionEnv, tier: Tier, conversation_id: &str) -> bool {
    thread_env_reusable(session, tier, conversation_id) && session.environment().is_alive_cheap()
}

/// 把解析结果绑到当前线程，并给出工具层该用的工作区根。
///
/// `None`（local 档位）**也要绑**：绑一个工作区为 `fallback` 的 `LocalEnv`，
/// 并记进 [`local_cache`]，这样工具线程（`bind_cached`）能重放。
fn bind_resolved_env(
    conversation_id: &str,
    resolved: Option<Arc<dyn Environment>>,
    fallback: PathBuf,
    session_user_id: &str,
) -> Result<(Option<EnvironmentGuard>, String)> {
    let session = materialize_env(
        conversation_id,
        session_user_id,
        resolved,
        fallback.as_path(),
    )?;
    let workspace = session.workspace_root().to_string_lossy().into_owned();
    let env = session.environment();
    let owner = if !session_user_id.trim().is_empty() {
        session_user_id.to_string()
    } else {
        crate::conversation_store::global_store()
            .ok()
            .and_then(|store| store.session_user_id(conversation_id).ok())
            .unwrap_or_default()
    };
    remember_execution_context(conversation_id, &owner, &workspace, env.as_ref());
    Ok((Some(EnvironmentGuard::enter(session)), workspace))
}

fn remember_execution_context(
    conversation_id: &str,
    session_user_id: &str,
    workspace: &str,
    env: &dyn Environment,
) {
    let owner = crate::user_key::user_key(session_user_id);
    let root = std::path::PathBuf::from(workspace);
    let reported = env.data_root();
    let data_root = if reported.as_os_str().is_empty() {
        if env.kind() == crate::env::EnvKind::Local {
            None
        } else {
            Some(std::path::PathBuf::from(
                crate::workspace_resolve::SANDBOX_DATA_ROOT,
            ))
        }
    } else {
        Some(reported.to_path_buf())
    };
    let worktree_root = if workspace.starts_with(&format!(
        "{}/worktrees/",
        crate::workspace_resolve::SANDBOX_DATA_ROOT
    )) {
        Some(root.clone())
    } else {
        None
    };
    crate::conversation_execution::remember(
        crate::conversation_execution::ConversationExecutionContext {
            conversation_id: conversation_id.to_string(),
            owner_user_key: owner.clone(),
            workspace: crate::workspace_resolve::ResolvedWorkspace {
                owner_user_key: owner,
                data_root,
                workspace_root: root.clone(),
                active_cwd: root,
            },
            worktree_root,
            started_at: std::time::Instant::now(),
        },
    );
}

/// 解析结果 → 真正要绑的环境。`None`（local 档位）绑一个工作区为 `fallback`
/// 的 `LocalEnv` 并记进 [`local_cache`]，这样工具线程（`bind_cached`）能重放。
fn materialize_org_packages_best_effort(session_user_id: &str) {
    // 物化发生在环境建好之前：用宿主上的用户两棵树（`EnvUse::Bootstrap`），
    // 显式交给物化链，不再让它自己取宿主视图。
    match user_env(session_user_id, EnvUse::Bootstrap) {
        Ok(env) => {
            crate::skills::org_sync::materialize_all_for_user(env.as_ref(), session_user_id)
        }
        Err(err) => log::warn!(
            "session env: bootstrap view for org materialize failed ({err:#}); skip materialize"
        ),
    }
}

fn materialize_env(
    conversation_id: &str,
    session_user_id: &str,
    resolved: Option<Arc<dyn Environment>>,
    fallback: &Path,
) -> Result<SessionEnv> {
    // Bring control-plane org cache into this user's home before tools scan skills/plugins.
    materialize_org_packages_best_effort(session_user_id);
    let session = match resolved {
        Some(env) => SessionEnv::wrap(session_user_id, conversation_id, env)?,
        None => {
            let buckets = crate::env::skill_bucket_mode_for_user(session_user_id);
            let layout = crate::user_data_paths::ensure_user_layout(
                session_user_id,
                conversation_id,
                buckets,
            )?;
            let workspace = local_workspace(&layout, fallback)?;
            SessionEnv::open_local_layout(
                session_user_id,
                conversation_id,
                &layout,
                &workspace,
                buckets,
            )?
        }
    };
    remember_local(conversation_id, session.clone());
    Ok(session)
}

/// 本地档位的会话。工作区落在该用户的 data 里，并记进会话缓存。
pub fn ensure_local_session(
    conversation_id: &str,
    session_user_id: &str,
    workspace: &Path,
) -> Result<Arc<dyn Environment>> {
    let id = conversation_id.trim();
    if id.is_empty() {
        anyhow::bail!("工作区请求缺少会话标识（conversationId），无法绑定用户环境");
    }
    Ok(materialize_env(id, session_user_id, None, workspace)?.environment())
}

/// 用户选中的目录怎么成为这次会话的工作区。
enum WorkspaceChoice {
    /// 没选，或仍是旧的 `session-sandboxes` 默认目录。
    Default,
    /// 容器里的路径，已经在 `/home/pointer`（含 `.pointer`）下。
    Guest(PathBuf),
    /// 宿主上用户明确选中的已有目录。
    SelectedHost(PathBuf),
}

/// 判定选中的目录属于哪一类。
///
/// 「是不是旧 `session-sandboxes` 目录」要查 app data；查不到时返回 `Err`，
/// 不能把「判断不出来」当成「不是旧沙箱目录」而照原样当项目目录用。
fn choose_workspace(requested: &Path) -> Result<WorkspaceChoice> {
    if requested.as_os_str().is_empty() {
        return Ok(WorkspaceChoice::Default);
    }
    let text = requested.to_string_lossy().replace('\\', "/");
    if text.split('/').any(|segment| segment == "..") {
        log::warn!(
            "bind_env: workspace contains .. path={}",
            requested.display()
        );
        return Ok(WorkspaceChoice::Default);
    }
    if crate::session_sandbox::SessionSandbox::is_sandbox(requested)? {
        return Ok(WorkspaceChoice::Default);
    }
    let guest = crate::workspace_resolve::looks_like_sandbox_guest_path(&text)
        || text == crate::env::mounts::GUEST_HOME
        || text.starts_with(&format!("{}/", crate::env::mounts::GUEST_HOME));
    if guest {
        log::info!(
            "bind_env: selected container workspace path={}",
            requested.display()
        );
        return Ok(WorkspaceChoice::Guest(PathBuf::from(text)));
    }
    if requested.is_dir() {
        log::info!("bind_env: selected workspace path={}", requested.display());
        return Ok(WorkspaceChoice::SelectedHost(requested.to_path_buf()));
    }
    log::warn!(
        "bind_env: selected workspace is not a directory path={}",
        requested.display()
    );
    Ok(WorkspaceChoice::Default)
}

fn remote_workspace_unchanged(env: &RemoteEnv, workdir: &Path) -> bool {
    env.workspace_root() == workdir
}

fn local_workspace(
    layout: &crate::user_data_paths::UserLayout,
    fallback: &Path,
) -> Result<PathBuf> {
    // 存储 / UI 契约形态是 `~/...`（默认项目就是 `~/.pointer/workspaces/default`）。
    // 先按该用户的 home 展开再做 is_dir 判断，否则 `~` 是字面量，永远被当成不存在。
    let expanded = crate::user_data_paths::expand_home(
        &fallback.to_string_lossy(),
        &layout.home,
    );
    Ok(match choose_workspace(&expanded)? {
        WorkspaceChoice::SelectedHost(path) => path,
        WorkspaceChoice::Guest(path) => {
            // guest 坐标：数据根是 `/home/pointer/.pointer`（= layout.data），
            // home 是 `/home/pointer`（= layout.home）。先试数据根，再试 home——
            // 数据根在 home 里，顺序反了会把 `.pointer/...` 拼到 home 上。
            let text = path.to_string_lossy();
            let data_root = crate::workspace_resolve::SANDBOX_DATA_ROOT;
            if let Some(rel) = strip_guest_prefix(&text, data_root) {
                if rel.is_empty() {
                    layout.data.clone()
                } else {
                    layout.data.join(rel)
                }
            } else if let Some(rel) = strip_guest_prefix(&text, crate::env::mounts::GUEST_HOME) {
                if rel.is_empty() {
                    layout.home.clone()
                } else {
                    layout.home.join(rel)
                }
            } else {
                crate::workspace_resolve::default_workspace_under_data(&layout.data)
            }
        }
        WorkspaceChoice::Default => {
            let path =
                crate::workspace_resolve::default_workspace_under_data(&layout.data);
            if let Err(err) = std::fs::create_dir_all(&path) {
                log::warn!(
                    "bind_env: create default workspace {}: {err}",
                    path.display()
                );
            }
            path
        }
    })
}

/// `text` 是否以 `prefix` 的**组件前缀**开头；是则返回去掉前缀后的相对段。
///
/// 组件级比较：`/home/pointer2` 不会被当成 `/home/pointer` 的子目录。
fn strip_guest_prefix(text: &str, prefix: &str) -> Option<String> {
    let text = text.trim_end_matches('/');
    if text == prefix {
        return Some(String::new());
    }
    text.strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(|rest| rest.to_string())
}

/// 容器工作区。只接受容器里的路径。宿主目录直接拒绝，不挂载。
///
/// 例外：宿主用户 home（`{users_root}/{user_key}/home/...`）是容器 home 的
/// 宿主侧对应物，默认项目的工作区就存这个宿主路径。这里按挂载表映射成
/// `/home/pointer/...`，否则「选默认项目」在沙箱档位会被当成宿主目录拒绝。
fn container_workspace(
    users_root: &Path,
    session_user_id: &str,
    conversation_id: &str,
    requested: Option<&Path>,
) -> Result<PathBuf> {
    let default = PathBuf::from(crate::env::mounts::GUEST_DEFAULT_WORKSPACE);
    let Some(requested) = requested.filter(|path| !path.as_os_str().is_empty()) else {
        return Ok(default);
    };
    if crate::session_sandbox::SessionSandbox::is_sandbox(requested)? {
        return Ok(default);
    }
    if let Some(guest) = host_data_path_to_guest(
        users_root,
        session_user_id,
        conversation_id,
        requested,
    ) {
        let text = guest.to_string_lossy();
        // Catalog root / home root / data root are not a project cwd — fall back
        // to the default project.
        if !is_project_cwd_guest(&text) {
            return Ok(default);
        }
        log::info!(
            "bind_env: mapped host user home workspace to guest path={text} host={}",
            requested.display()
        );
        return Ok(guest);
    }
    // 旧行存的宿主默认工作区可能挂在别的用户目录下（去哈希之前写的），
    // 按形状归到默认工作区，避免整轮对话被 `SelectedHost` 拒掉。
    if crate::workspace_resolve::is_default_workspace_path(&requested.to_string_lossy()) {
        return Ok(default);
    }
    match choose_workspace(requested)? {
        WorkspaceChoice::Guest(path) => {
            let text = path.to_string_lossy();
            // Catalog root / home root / data root are not a project cwd.
            if !is_project_cwd_guest(&text) {
                return Ok(default);
            }
            Ok(path)
        }
        WorkspaceChoice::Default => Ok(default),
        WorkspaceChoice::SelectedHost(path) => {
            log::warn!(
                "bind_env: container refused host workspace path={}",
                path.display()
            );
            anyhow::bail!("沙箱工作区只能选择 ~/.pointer/workspaces 下的目录")
        }
    }
}

/// guest 路径能不能当项目 cwd：工作区目录本身（catalog）与它下面、以及 worktrees
/// 下才算；home 根、数据根这类「容器坐标的顶层目录」都不是项目。
fn is_project_cwd_guest(text: &str) -> bool {
    let workspaces = crate::workspace_resolve::SANDBOX_WORKSPACES_ROOT;
    let worktrees = format!("{}/worktrees", crate::workspace_resolve::SANDBOX_DATA_ROOT);
    text == workspaces
        || text.starts_with(&format!("{workspaces}/"))
        || text.starts_with(&format!("{worktrees}/"))
}

/// 宿主用户 home → guest `/home/pointer/...`（数据根 `/home/pointer/.pointer` 在
/// home 里，所以一个映射同时覆盖两者）。`path` 不在该身份的 home 下时返回 `None`。
///
/// 同时试挂载表用的 `users_root`（可能是 `volume_host_path/users`）和应用数据目录，
/// 因为默认项目里存的是后者。
fn host_data_path_to_guest(
    users_root: &Path,
    session_user_id: &str,
    conversation_id: &str,
    path: &Path,
) -> Option<PathBuf> {
    let mut roots = vec![users_root.to_path_buf()];
    if let Ok(app_users) = crate::user_data_paths::users_root() {
        roots.push(app_users);
    }
    let guest_home = PathBuf::from(crate::env::mounts::GUEST_HOME);
    for root in roots {
        let Ok(home) = crate::user_data_paths::user_home_host(&root, session_user_id, conversation_id)
        else {
            continue;
        };
        let home_canon = home.canonicalize().unwrap_or_else(|_| home.clone());
        let path_canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let rel = path_canon
            .strip_prefix(&home_canon)
            .or_else(|_| path.strip_prefix(&home))
            .ok();
        let Some(rel) = rel else { continue };
        let mut guest = guest_home.clone();
        if !rel.as_os_str().is_empty() {
            guest.push(rel);
        }
        return Some(guest);
    }
    None
}

/// 工作区 / Git 面板这类 **UI 请求**的执行环境绑定。
///
/// 面板请求不是对话回合：没有 `SessionContext`，线程上也没有 thread-local 绑定，
/// 所以必须在入口**按会话 / 身份显式解析并绑定**。以前面板内部各自调
/// `effective_env()`，沙箱档位部署下取到的是 `DeniedEnv`，连解析成 `local` 档位的
/// admin 都会看到「执行环境未绑定」——面板全挂。
///
/// guard 跟着结构体走：`drop` 时恢复原来的线程绑定。
pub struct WorkspaceRequestEnv {
    env: SessionEnv,
    _guard: EnvironmentGuard,
}

impl WorkspaceRequestEnv {
    /// 直接用给定会话环境绑定。整机文件视图不能放进来。
    pub fn enter(env: SessionEnv) -> Self {
        let guard = EnvironmentGuard::enter(env.clone());
        Self { env, _guard: guard }
    }

    /// 面板函数一律用它，不再走 `effective_env()`。
    pub fn env(&self) -> &dyn Environment {
        &*self.env
    }

    /// 克隆会话环境（`spawn_blocking` 里再 `EnvironmentGuard::enter`）。
    pub fn session(&self) -> SessionEnv {
        self.env.clone()
    }

    /// 共享所有权（`spawn_blocking` 里继续用同一份环境）。
    pub fn env_arc(&self) -> Arc<dyn Environment> {
        self.env.environment()
    }
}

impl std::fmt::Debug for WorkspaceRequestEnv {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkspaceRequestEnv")
            .field("kind", &self.env.kind())
            .field("workspace_root", &self.env.workspace_root())
            .finish()
    }
}

/// 面板请求的执行环境：按 `conversation_id` 解析并绑定。
///
/// - 有 `conversation_id`：优先复用该会话已建好的环境（沙箱或 local），否则按
///   会话 + 身份 + 部署档位解析（`local` → `LocalEnv`，沙箱档位 → 该会话的沙箱）。
/// - 没有 `conversation_id`：只能按身份 + 部署档位解析。`local` 档位绑宿主
///   `LocalEnv`；沙箱档位**无法凭空定位沙箱**，显式报错（fail closed），
///   绝不静默回落宿主。
///
/// 解析失败时错误文案点名是哪一种（缺会话 / 缺身份 / 解析失败），不再笼统报
/// 「执行环境未绑定」。
pub fn bind_workspace_request(
    conversation_id: Option<&str>,
    session_user_id: Option<&str>,
    workspace_root: &Path,
) -> Result<WorkspaceRequestEnv> {
    let cfg = ProviderConfig::from_env().context("读取执行环境配置失败")?;
    bind_workspace_request_with(&cfg, conversation_id, session_user_id, workspace_root)
}

/// 同 [`bind_workspace_request`]，配置由调用方给出（测试 / 已读好配置的入口）。
pub fn bind_workspace_request_with(
    cfg: &ProviderConfig,
    conversation_id: Option<&str>,
    session_user_id: Option<&str>,
    workspace_root: &Path,
) -> Result<WorkspaceRequestEnv> {
    let acquire = |cfg: &ProviderConfig, conv: &str, user: &str, root: &Path| {
        resolve_session_env(cfg, conv, user, Some(root))
    };
    bind_workspace_request_inner(
        cfg,
        conversation_id,
        session_user_id,
        workspace_root,
        &acquire,
    )
}

/// 沙箱获取入口（测试里换成替身，避免真的起容器）。
type SandboxAcquire<'a> =
    dyn Fn(&ProviderConfig, &str, &str, &Path) -> Result<Option<Arc<dyn Environment>>> + 'a;

fn bind_workspace_request_inner(
    cfg: &ProviderConfig,
    conversation_id: Option<&str>,
    session_user_id: Option<&str>,
    workspace_root: &Path,
    acquire: &SandboxAcquire<'_>,
) -> Result<WorkspaceRequestEnv> {
    let conv = conversation_id.map(str::trim).filter(|s| !s.is_empty());
    let user = session_user_id.map(str::trim).filter(|s| !s.is_empty());
    let desired = cfg
        .resolve(user)
        .map_err(|err| anyhow::anyhow!("工作区请求解析执行档位失败：{err:#}"))?;

    // 线程上残留的环境要档位和用户范围都相符才沿用。
    if let Some(session) = current_session() {
        let user_ok = match user {
            Some(uid) => {
                super::SessionScope::id_for(uid, conv.unwrap_or(""))
                    .ok()
                    .as_deref()
                    == Some(session.scope().id.as_str())
            }
            None => false,
        };
        if user_ok && env_kind_matches_tier(session.kind(), desired.tier) {
            return Ok(WorkspaceRequestEnv::enter(session));
        }
        log::info!(
            "workspace_request_env: thread-local kind={:?} scope={} does not match user={:?} tier={}, rebinding",
            session.kind(),
            session.scope().id,
            user,
            desired.tier.as_str()
        );
    }

    if let Some(conv) = conv {
        // 该会话已经建好、且档位相符的环境直接复用，不重复解析 / 不抢建沙箱。
        if let Some(session) = cached_local(conv) {
            if env_kind_matches_tier(session.kind(), desired.tier) {
                return Ok(WorkspaceRequestEnv::enter(session));
            }
            log::info!(
                "workspace_request_env: conversation={conv} cached kind={:?} scope={} does not match user={:?} tier={}, rebinding",
                session.kind(),
                session.scope().id,
                user,
                desired.tier.as_str()
            );
        }
        let resolved = acquire(cfg, conv, user.unwrap_or(""), workspace_root)
            .with_context(|| format!("工作区请求解析执行环境失败（会话 {conv}）"))?;
        log::debug!(
            "workspace_request_env: conversation={conv} user={:?} resolved={:?}",
            user,
            resolved.as_ref().map(|e| e.kind())
        );
        return Ok(WorkspaceRequestEnv::enter(materialize_env(
            conv,
            user.unwrap_or(""),
            resolved,
            workspace_root,
        )?));
    }

    // 没有会话 id：按身份 + 部署档位解析。
    if desired.tier != Tier::Local {
        let who = match user {
            Some(user) => format!("账号 `{user}` 的执行档位是 {}", desired.tier.as_str()),
            None => format!("当前部署的默认档位是 {}", desired.tier.as_str()),
        };
        return Err(anyhow::anyhow!(
            "工作区请求缺少会话标识（conversationId）：{who}，无法定位沙箱工作区（已拒绝，未在宿主执行）"
        ));
    }
    log::warn!(
        "workspace_request_env: missing conversation id user={user:?} workspace={}",
        workspace_root.display()
    );
    Err(anyhow::anyhow!(
        "工作区请求缺少会话标识（conversationId），无法绑定用户环境"
    ))
}

/// 技能根挂载前的凭证检查（§5.5）：技能目录里不允许出现裸凭证文件。
///
/// **命中即报错，不静默剔除**——静默剔除会让人误以为"凭证放技能里也没事"，
/// 下次换个文件名就漏了。`.env` 是技能脚本需要的环境配置，**允许存在**。
pub fn verify_skill_roots(skill_roots: &[SkillRoot]) -> Result<()> {
    let mut hits: Vec<PathBuf> = Vec::new();
    for root in skill_roots {
        collect_credential_hits(&root.path, 0, CREDENTIAL_SCAN_DEPTH, &mut hits);
    }
    if hits.is_empty() {
        return Ok(());
    }
    let list = hits
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n  ");
    anyhow::bail!(
        "技能目录里发现裸凭证文件（凭证应走 §8 的请求级 env 注入，不要落在技能目录）：\n  {list}"
    );
}

/// 扫描深度：与 §5.5 的 `find -maxdepth 3` 对齐。
const CREDENTIAL_SCAN_DEPTH: usize = 3;

fn is_credential_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "token.txt" || (lower.ends_with("_token.txt") && lower.len() > "_token.txt".len())
}

fn collect_credential_hits(dir: &Path, depth: usize, max_depth: usize, hits: &mut Vec<PathBuf>) {
    if depth > max_depth {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if meta.is_dir() {
            // 跳过版本库与虚拟环境，避免把打包产物当凭证
            if matches!(
                name.as_str(),
                ".git" | ".venv" | "node_modules" | "__pycache__" | ".cache"
            ) {
                continue;
            }
            collect_credential_hits(&path, depth + 1, max_depth, hits);
        } else if meta.is_file() && is_credential_file_name(&name) {
            hits.push(path);
        }
    }
}

/// 回收某个会话的沙箱（会话删除 / 主动结束）。
pub fn release(conversation_id: &str) {
    let cache_id = conversation_bindings()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(conversation_id));
    let cache_id = cache_id.unwrap_or_else(|| conversation_id.to_string());
    if bindings_for_cache_id(&cache_id) > 0 {
        log::info!(
            "sandbox retained after conversation release conversation={conversation_id} cache_id={cache_id} remaining_bindings={}",
            bindings_for_cache_id(&cache_id)
        );
        if let Ok(mut map) = local_cache().lock() {
            map.remove(conversation_id);
        }
        set_pinned(conversation_id, false);
        return;
    }

    let entry = cache().lock().ok().and_then(|mut m| m.remove(&cache_id));
    if let Some(cached) = entry {
        if let Err(e) = cached.env.destroy() {
            log::warn!(
                "sandbox release failed conversation={conversation_id} cache_id={cache_id}: {e:#}"
            );
        } else {
            log::info!("sandbox released conversation={conversation_id} cache_id={cache_id}");
        }
    }
    crate::env::sandbox_registry::forget(conversation_id);

    set_pinned(conversation_id, false);
    let docker_entry = docker_cache()
        .lock()
        .ok()
        .and_then(|mut m| m.remove(&cache_id));
    if let Some((env, _)) = docker_entry {
        if let Err(e) = env.destroy() {
            log::warn!("sandbox release failed (docker) conversation={conversation_id} cache_id={cache_id}: {e:#}");
        } else {
            log::info!(
                "sandbox released (docker) conversation={conversation_id} cache_id={cache_id}"
            );
        }
    }
    if let Ok(mut map) = local_cache().lock() {
        map.remove(conversation_id);
    }
}

/// 会话删除时的容器处理：按**绑定粒度**分流。
///
/// 容器按 `cache_id` 绑定，粒度不一样：
///
/// - 匿名会话是会话级（`c:<conversation_id>:…`）——容器只服务这一个会话，
///   删掉就该销毁；
/// - 登录用户是用户级（`u:<user_key>:…`）——同一台容器服务该用户的其他会话和
///   后续会话，删一个会话只该摘掉这条绑定。
///
/// 这是删除会话的**唯一**分岔点：桌面 IPC（`commands::delete_conversation`）与
/// 网页 HTTP（`delete_conversation_handler`）都经 `ConversationStore::delete_conversation`
/// 走到这里，两条入口不会各写一套而漂移。
pub fn release_for_deleted_conversation(conversation_id: &str) {
    let cid = conversation_id.trim();
    if cid.is_empty() {
        return;
    }
    // 会话结束：清掉该会话在内存里的 deferred 工具已加载集合。
    crate::tools::clear_loaded_for_deleted_conversation(cid);
    match binding_for(cid) {
        Some(cache_id) if cache_id.starts_with("u:") => detach_conversation(cid),
        _ => release(cid),
    }
}

/// 只摘掉会话与容器的绑定，**不销毁容器**（登录用户级容器）。
///
/// 摘掉的东西：会话 → cache id 的绑定、local 档位会话缓存、接管页的 pin、
/// envd 沙箱注册表里这一条、以及本会话的回合登记。容器本身保持运行，
/// 该用户的其他会话 / 后续会话继续复用同一台。
///
/// 幂等：没有绑定、没有缓存、没有登记时都是空操作，重复调用不报错。
pub fn detach_conversation(conversation_id: &str) {
    let cid = conversation_id.trim();
    if cid.is_empty() {
        return;
    }
    if let Ok(mut map) = conversation_bindings().lock() {
        map.remove(cid);
    }
    if let Ok(mut map) = local_cache().lock() {
        map.remove(cid);
    }
    set_pinned(cid, false);
    // envd 沙箱注册表按会话记：这条会话没了，记录也不该留着。
    crate::env::sandbox_registry::forget(cid);
    // 删除的会话不会再有回合；残留计数会让共享容器一直判成「在用」。
    crate::run_activity::forget(cid);
}

/// 进程退出时统一回收。
pub fn release_all() {
    let entries: Vec<Cached> = match cache().lock() {
        Ok(mut m) => m.drain().map(|(_, v)| v).collect(),
        Err(_) => Vec::new(),
    };
    for cached in entries {
        let _ = cached.env.destroy();
    }

    // 同上：docker 那份也要收，否则退出应用后容器还在跑。
    let docker_entries: Vec<_> = match docker_cache().lock() {
        Ok(mut m) => m.drain().map(|(_, v)| v).collect(),
        Err(_) => Vec::new(),
    };
    for (env, _) in docker_entries {
        if let Err(e) = env.destroy() {
            log::warn!(
                "sandbox release_all failed (docker) container={}: {e:#}",
                env.container_name()
            );
        }
    }
    if let Ok(mut set) = pinned_set().lock() {
        set.clear();
    }
    if let Ok(mut map) = local_cache().lock() {
        map.clear();
    }
}

/// 当前会话是否已有缓存沙箱（测试 / 诊断用）。
pub fn cached_sandbox_id(conversation_id: &str) -> Option<String> {
    cache().lock().ok().and_then(|m| {
        m.get(conversation_id)
            .map(|c| c.env.sandbox_id().to_string())
    })
}

/// 进程启动时清一次残留的 docker 沙箱（只清已退出的）。
pub fn cleanup_docker_orphans() {
    crate::env::docker::DockerEnv::cleanup_orphans();
}

/// Docker 后端的会话缓存（容器名按会话固定，销毁幂等）。
fn docker_cache() -> &'static Mutex<HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)>>
{
    static CACHE: OnceLock<Mutex<HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn users_root_for_cfg(cfg: &ProviderConfig) -> Result<PathBuf> {
    match cfg
        .volume_host_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(dir) => Ok(crate::user_data_paths::users_root_under(Path::new(dir))),
        None => crate::user_data_paths::users_root(),
    }
}

/// 会话的容器规格（挂载计划、镜像、配额）。创建与收养共用，保证两边指纹一致。
fn docker_spec_for(
    cfg: &ProviderConfig,
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: Option<&Path>,
    tier: Tier,
) -> Result<crate::env::docker::DockerSpec> {
    let users_root = users_root_for_cfg(cfg)?;
    crate::user_data_paths::ensure_user_layout_at(
        &users_root,
        session_user_id,
        conversation_id,
        crate::env::SkillBucketMode::MountPoint,
    )?;
    // Before the container mounts home, copy org cache into this user's tree.
    materialize_org_packages_best_effort(session_user_id);
    let overlays_writable =
        crate::env::mounts::MountPlan::overlays_writable_for(session_user_id);
    let mounts = MountPlan::for_session_with_options(
        &users_root,
        session_user_id,
        conversation_id,
        None,
        overlays_writable,
    )?;
    let workdir = container_workspace(&users_root, session_user_id, conversation_id, workspace_root)?;

    let (cpus, memory_mb, disk_mb) = sandbox_resource_limits();
    Ok(crate::env::docker::DockerSpec {
        container: crate::env::docker::DockerSpec::container_name_for_identity(
            session_user_id,
            conversation_id,
        ),
        image: cfg
            .template
            .clone()
            .unwrap_or_else(|| crate::env::remote::DEFAULT_TEMPLATE.to_string()),
        mounts,
        workdir,
        tier,
        cpus,
        memory_mb,
        disk_mb,
        vnc_password: None,
    })
}

/// 收养一个已在运行的容器（应用重启后缓存为空时用），**不创建、不删除**。
///
/// 面板接管入口靠它恢复：否则重启应用后必须等会话再跑一次工具，
/// 缓存才会重新有值，接管按钮才出现。
pub fn adopt_docker_env(
    cfg: &ProviderConfig,
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: Option<&Path>,
) -> Option<Arc<dyn Environment>> {
    let spec = docker_spec_for(
        cfg,
        conversation_id,
        session_user_id,
        workspace_root,
        Tier::Desktop,
    )
    .ok()?;
    let recovery = self_heal_recovery(conversation_id, session_user_id, &spec.workdir);
    let env = Arc::new(
        match crate::env::docker::DockerEnv::attach(spec) {
            Ok(Some(env)) => env,
            // 只收养已在跑且规格匹配的容器；规格不符 / 已停止 / 不存在都返回 None。
            // 面板轮询会反复调用，这里不能创建或删除容器——重建必须留给真正取
            // 环境的会话路径（否则会把其他会话正在用的同名容器删掉）。
            _ => return None,
        }
        .with_recovery(recovery),
    );
    log::info!(
        "sandbox adopted (docker) conversation={conversation_id} container={}",
        env.container_name()
    );
    let template = cfg
        .template
        .clone()
        .unwrap_or_else(|| crate::env::remote::DEFAULT_TEMPLATE.to_string());
    let cache_id = sandbox_cache_id(
        session_user_id,
        conversation_id,
        crate::env::provider::Backend::Docker,
        Tier::Desktop,
        &template,
    );
    if let Ok(mut map) = docker_cache().lock() {
        map.insert(cache_id.clone(), (env.clone(), Instant::now()));
    }
    remember_binding(conversation_id, &cache_id);
    crate::env::sandbox_last_used::production().touch(env.container_name());
    Some(env as Arc<dyn Environment>)
}

/// 桌面接管入口的环境解析：只认**已经存在**的容器，不抢建沙箱。
///
/// 桌面端（Tauri `desktop_env`）与网页端（pointer-server 的端点查询 / WS 代理）共用
/// 这一份，避免两边各写一套后行为漂移：
///
/// 1. `env_for_conversation_peek` —— 只查不刷新活跃时间。面板每隔几秒轮询一次，
///    用普通查询会把 `last_used` 一直顶到「刚用过」，30 分钟空闲回收永远不触发。
/// 2. 缓存空（进程重启过）→ 收养已在跑的容器，避免「容器还在、按钮却没了」。
///
/// `session_user_id` 决定容器名（登录用户共用一个容器，匿名按会话）：网页端要传
/// **会话归属 uid**；桌面端本地模式传空串，与历史行为一致。
pub fn desktop_env_for_conversation(
    conversation_id: &str,
    session_user_id: &str,
) -> Option<Arc<dyn Environment>> {
    let id = conversation_id.trim();
    if id.is_empty() {
        return None;
    }
    if let Some(env) = env_for_conversation_peek(id) {
        return Some(env);
    }
    let cfg = ProviderConfig::from_env().ok()?;
    let resolved = cfg.resolve(None).ok()?;
    if resolved.backend != Backend::Docker || resolved.tier != Tier::Desktop {
        return None;
    }
    adopt_docker_env(&cfg, id, session_user_id, None)
}

/// 自愈恢复回调（注入数据面）：envd 判死时剔缓存 + 重建。
///
/// 数据面自己不知道会话是谁——「剔哪个缓存条目 / 用哪个工作区重建」只有这里知道。
/// 重建的「运行环境已重建」标记先暂存（见 [`with_deferred_rebuild`]），由重放结果
/// 决定丢弃还是落到用户面前。
fn self_heal_recovery(
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: &Path,
) -> crate::env::self_heal::RecoveryFn {
    let conversation = conversation_id.to_string();
    let user = session_user_id.to_string();
    let workspace = workspace_root.to_path_buf();
    Arc::new(move || crate::env::self_heal::rebuild_env(&conversation, &user, &workspace))
}

/// 创建或复用本地 Docker 容器作为会话环境。
///
/// Docker 后端挂载用户级 home（数据根在其中的 `.pointer`）；会话 cwd 指向
/// `/home/pointer/.pointer/workspaces/...`。
fn acquire_docker(
    cfg: &ProviderConfig,
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: Option<&Path>,
    tier: Tier,
) -> Result<Arc<crate::env::docker::DockerEnv>> {
    let template = cfg
        .template
        .clone()
        .unwrap_or_else(|| crate::env::remote::DEFAULT_TEMPLATE.to_string());
    let cache_id = sandbox_cache_id(
        session_user_id,
        conversation_id,
        crate::env::provider::Backend::Docker,
        tier,
        &template,
    );
    let creation_lock = conversation_creation_lock(&cache_id);
    let _creating = creation_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let spec = docker_spec_for(cfg, conversation_id, session_user_id, workspace_root, tier)?;
    let recovery = self_heal_recovery(conversation_id, session_user_id, &spec.workdir);
    // 懒淘汰 + 存活校验都在锁内做，`docker stop` 放到锁外（引擎卡死时一条命令能等 10s）。
    let (hit, idle) = match docker_cache().lock() {
        Ok(mut map) => {
            let idle = evict_idle_docker(&mut map, Instant::now());
            let hit = cached_docker_alive(&mut map, &cache_id);
            (hit, idle)
        }
        Err(_) => (None, Vec::new()),
    };
    stop_idle_containers(idle, hit.as_ref().map(|env| env.container_name()));
    if let Some(hit) = hit {
        let hit = if hit.workspace_root() != spec.workdir {
            let updated = Arc::new(hit.with_workdir(spec.workdir.clone()));
            if let Ok(mut map) = docker_cache().lock() {
                map.insert(cache_id.clone(), (updated.clone(), Instant::now()));
            }
            log::info!(
                "sandbox workspace (docker) conversation={conversation_id} path={}",
                spec.workdir.display()
            );
            updated
        } else {
            hit
        };
        // 缓存里那份可能是登录预热建的（没有会话 → 没注入恢复回调），补上。
        let hit = if hit.has_recovery() {
            hit
        } else {
            let rebound = Arc::new((*hit).clone().with_recovery(recovery.clone()));
            if let Ok(mut map) = docker_cache().lock() {
                map.insert(cache_id.clone(), (rebound.clone(), Instant::now()));
            }
            rebound
        };
        remember_binding(conversation_id, &cache_id);
        return Ok(hit);
    }
    // 容器存在但已停止：原地 `docker start` 恢复（容器层里的东西都还在，秒级回来），
    // 不走销毁重建。规格指纹不匹配 / 容器不存在时 resume 返回 `Ok(None)`，
    // `docker start` 或等 envd 就绪失败时返回 `Err`——两种都继续走下面的创建路径，
    // 那条路径会 `rm -f` 后用当前规格重建。
    match crate::env::docker::DockerEnv::resume(spec.clone()) {
        Ok(Some(resumed)) => {
            let env = Arc::new(resumed.with_recovery(recovery));
            log::info!(
                "sandbox resumed (docker) conversation={conversation_id} cache_id={cache_id} container={}",
                env.container_name()
            );
            crate::env::sandbox_last_used::production().touch(env.container_name());
            if let Ok(mut map) = docker_cache().lock() {
                map.insert(cache_id.clone(), (env.clone(), Instant::now()));
            }
            remember_binding(conversation_id, &cache_id);
            return Ok(env);
        }
        Ok(None) => {}
        Err(error) => log::warn!(
            "sandbox resume failed (docker) conversation={conversation_id} container={} → 销毁重建: {error:#}",
            spec.container
        ),
    }
    let (created, outcome) = crate::env::docker::DockerEnv::create_reporting(spec)?;
    let env = Arc::new(created.with_recovery(recovery));
    if outcome == crate::env::docker::CreateOutcome::Rebuilt {
        log::info!(
            "sandbox rebuilt (docker) conversation={conversation_id} cache_id={cache_id} container={}",
            env.container_name()
        );
        note_rebuilt(conversation_id);
    }
    log::info!(
        "sandbox created (docker) conversation={conversation_id} cache_id={cache_id} container={}",
        env.container_name()
    );
    crate::env::sandbox_last_used::production().touch(env.container_name());
    if let Ok(mut map) = docker_cache().lock() {
        map.insert(cache_id.clone(), (env.clone(), Instant::now()));
    }
    remember_binding(conversation_id, &cache_id);
    Ok(env)
}

/// 同一会话的沙箱创建必须单飞：面板与对话几乎同时首次进入时，
/// 两个线程都 cache miss 会各建一个沙箱，导致面板看到的 `/home/pointer/.pointer`
/// 和智能体实际用的不是同一个。
fn conversation_creation_lock(conversation_id: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(conversation_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// envd 沙箱要不要带图形桌面。
///
/// **档位是唯一事实来源**：`desktop` 有桌面、`headless` 没有——与 docker 后端的
/// `DockerEnv::capabilities()` 是同一套推导，否则同一个档位两条后端会各说一套
/// （`tier=desktop` 时 envd 报无桌面、docker 报有桌面）。
///
/// `[environment] desktop` 只作**显式覆盖**：写了就听它的，与档位矛盾时告警
/// 但不拦——模板里到底有没有 X 栈只有部署的人知道。
fn remote_desktop(tier: Tier, explicit: Option<bool>) -> bool {
    let by_tier = tier == Tier::Desktop;
    match explicit {
        None => by_tier,
        Some(want) => {
            if want != by_tier {
                log::warn!(
                    "environment.desktop={want} 与档位 {tier:?} 矛盾：该档位默认{}桌面，按显式配置{}",
                    if by_tier { "带" } else { "不带" },
                    if want { "开启" } else { "关闭" }
                );
            }
            want
        }
    }
}

fn acquire_remote(
    cfg: &ProviderConfig,
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: Option<&Path>,
    tier: Tier,
) -> Result<Arc<RemoteEnv>> {
    let template = cfg
        .template
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(crate::env::remote::DEFAULT_TEMPLATE)
        .to_string();
    let cache_id = sandbox_cache_id(
        session_user_id,
        conversation_id,
        crate::env::provider::Backend::Envd,
        tier,
        &template,
    );
    if let Ok(mut map) = cache().lock() {
        evict_idle(&mut map, Instant::now());
    }

    // 单飞：同一缓存键只允许一个线程建沙箱。
    let creation_lock = conversation_creation_lock(&cache_id);
    let _creating = creation_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let control_url = cfg
        .sandbox_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("environment.provider=headless 但未配置 environment.sandbox_url")
        })?
        .to_string();

    let volume_host_path = cfg
        .volume_host_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    // e2b-local：卷根就是沙箱根（目录名即卷名，必须是卷根下的真实目录）；
    // 否则用 app data 下的会话沙箱目录（Cube 走 metadata host-mount）。
    let users_root = match &volume_host_path {
        Some(dir) => crate::user_data_paths::users_root_under(dir),
        None => crate::user_data_paths::users_root()?,
    };
    crate::user_data_paths::ensure_user_layout_at(
        &users_root,
        session_user_id,
        conversation_id,
        crate::env::SkillBucketMode::MountPoint,
    )?;
    materialize_org_packages_best_effort(session_user_id);
    let overlays_writable =
        crate::env::mounts::MountPlan::overlays_writable_for(session_user_id);
    let mounts = MountPlan::for_session_with_options(
        &users_root,
        session_user_id,
        conversation_id,
        None,
        overlays_writable,
    )?;
    let workspace_root_guest =
        container_workspace(&users_root, session_user_id, conversation_id, workspace_root)?;
    if let Ok(mut map) = cache().lock() {
        if let Some(hit) = map.get_mut(&cache_id) {
            if remote_workspace_unchanged(&hit.env, &workspace_root_guest) {
                hit.last_used = Instant::now();
                remember_binding(conversation_id, &cache_id);
                return Ok(hit.env.clone());
            }
            log::info!(
                "sandbox workspace (remote) changed conversation={conversation_id} path={}",
                workspace_root_guest.display()
            );
        }
    }
    // Cube 走 metadata host-mount，宿主目录必须先存在；
    // e2b-local 走卷注册，目录由网关创建（预建会被判成 unmanaged）。
    if volume_host_path.is_none() {
        for mount in mounts.iter().filter(|m| !m.read_only) {
            std::fs::create_dir_all(&mount.host)
                .with_context(|| format!("create mount host dir {}", mount.host.display()))?;
        }
    }

    let spec = RemoteSpec {
        control_url,
        mounts,
        volume_host_path,
        // 桌面能力：档位是唯一事实来源，`[environment] desktop` 只作显式覆盖。
        desktop: remote_desktop(tier, crate::server_config::environment_desktop_override()),
        template: cfg
            .template
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(crate::env::remote::DEFAULT_TEMPLATE)
            .to_string(),
        workspace_root: workspace_root_guest,
        ..Default::default()
    };
    // 先查注册表：应用重启后缓存是空的，但沙箱可能还活着。不认回就会新建一个，
    // 旧的挂到超时才消失（实测攒了 26 个 e2b-envd-* 容器）。
    let recovery = self_heal_recovery(conversation_id, session_user_id, &spec.workspace_root);
    let had_registry_entry = crate::env::sandbox_registry::lookup(conversation_id).is_some();
    let reattached =
        crate::env::sandbox_registry::reattach(conversation_id, &spec.template, |entry| {
            let env =
                RemoteEnv::attach(&spec, entry.sandbox_id.clone(), entry.envd_url.clone()).ok()?;
            env.probe_alive().then(|| Arc::new(env))
        })
        // 认回来的沙箱同样要挂自愈回调（缓存里那份会直接给工具用）。
        .map(|env| Arc::new((*env).clone().with_recovery(recovery.clone())));

    let env = match reattached {
        Some(env) => env,
        None => {
            // 注册表里本来有沙箱、这次认不回来（探活失败 / 换了模板）→ 重建。
            if had_registry_entry {
                log::info!(
                    "sandbox rebuilt conversation={conversation_id} (registry entry not reusable)"
                );
                note_rebuilt(conversation_id);
            }
            let env = RemoteEnv::create(&spec).context("create remote env for session")?;
            log::info!(
                "sandbox created conversation={conversation_id} sandbox={} envd={}",
                env.sandbox_id(),
                env.envd_url()
            );
            crate::env::sandbox_registry::record(
                conversation_id,
                crate::env::sandbox_registry::Entry {
                    sandbox_id: env.sandbox_id().to_string(),
                    envd_url: env.envd_url(),
                    template: spec.template.clone(),
                },
            );
            Arc::new(env.with_recovery(recovery.clone()))
        }
    };
    if let Ok(mut map) = cache().lock() {
        map.insert(
            cache_id.clone(),
            Cached {
                env: env.clone(),
                last_used: Instant::now(),
            },
        );
    }
    remember_binding(conversation_id, &cache_id);
    Ok(env)
}

/// docker 后端的空闲淘汰：先 `docker rm -f`，再移出缓存。
/// 取缓存里这个会话的容器，**并确认它还在跑**。
///
/// 容器可能在应用不知情的情况下停下：`docker stop`（包括我们自己的空闲清扫）、
/// OOM、`docker system prune`、用户手动操作都会造成这种情况。只查缓存（或只查容器
/// 记录还在）的话，这个会话会一直打向已停止的容器——每条命令、每次截图都报
/// `envd exec request failed`，而且自己永远回不来；`last_used` 还被不断刷新，
/// 空闲淘汰也永远等不到。
///
/// 校验成本是一次 `docker inspect`（约 30ms），比随后必然发生的 `docker exec`
/// 便宜一个量级，所以放在每次取环境时做，而不是等命令失败再补救。
///
/// 判死之后**区分「停了」和「没了」**：
///
/// - **停了**：容器与容器层都还在，下次 acquire 会用 `docker start` 恢复，用户不该
///   看到「运行环境已重建」——所以这里不打重建标记；
/// - **没了**（被 rm / prune 清掉）：只能重建，打标记让下回合提示用户。
fn cached_docker_alive(
    map: &mut HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)>,
    conversation_id: &str,
) -> Option<Arc<crate::env::docker::DockerEnv>> {
    let env = map.get(conversation_id)?.0.clone();
    if env.is_alive_cheap() {
        if let Some((_, last_used)) = map.get_mut(conversation_id) {
            *last_used = Instant::now();
        }
        // 落盘时间戳（1 分钟节流）：进程重启后清扫要靠它判「这个容器多久没用了」。
        crate::env::sandbox_last_used::production().touch(env.container_name());
        return Some(env);
    }
    let gone = crate::env::docker::container_state("docker", env.container_name())
        == crate::env::docker::ContainerState::Missing;
    drop_docker_entry(
        map,
        conversation_id,
        if gone { "container missing" } else { "container stopped" },
        gone,
    );
    None
}

/// 从 docker 缓存里摘掉一个条目（**不销毁容器**）。
///
/// 抽取自 [`cached_docker_alive`] 的判死分支：自愈路径（envd 探活已死）要复用
/// 同一套剔除语义，不写第二份。容器可能已经不存在，`docker rm -f` 只是多一条
/// 失败路径，重建时 `create_reporting` 自己会处理。
///
/// `flag_rebuild`：要不要给绑在它上面的会话打「运行环境已重建」。用户可见的
/// 判死（回合开始发现容器停了）要打；**自愈内部**的剔除不打——那是系统自己换掉
/// 死掉的 envd，用户不需要知道。
fn drop_docker_entry(
    map: &mut HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)>,
    conversation_id: &str,
    reason: &str,
    flag_rebuild: bool,
) -> Option<Arc<crate::env::docker::DockerEnv>> {
    let (env, _) = map.remove(conversation_id)?;
    log::warn!(
        "sandbox cache dropped (docker) conversation={conversation_id} container={} reason={reason}",
        env.container_name()
    );
    if flag_rebuild {
        // 这一台本来有容器，下次取环境必然重建：绑在它上面的会话要收到提示。
        note_rebuilt_for_cache(conversation_id);
    }
    Some(env)
}

/// 剔除某个会话的沙箱缓存条目（**不销毁容器**）。
///
/// 自愈用：exec 出现连接级失败、且 envd 探活已死时先剔缓存，下一次 `acquire`
/// 才会真正重建容器。只剔缓存不销毁——容器可能已经被 OOM / `docker stop` 带走，
/// 对不存在的容器 `docker rm -f` 只会多一条失败日志。
///
/// **不打「运行环境已重建」标记**：自愈是内部动作（重建由
/// [`super::self_heal::rebuild_env`] 自己完成），用户不该看到提示。用户可见的
/// 重建标记来自 [`cached_docker_alive`] 判死（容器**不存在**时才打）与
/// `acquire_*` 的 `CreateOutcome`。
pub fn invalidate(conversation_id: &str) {
    let cid = conversation_id.trim();
    if cid.is_empty() {
        return;
    }
    let cache_id = binding_for(cid).unwrap_or_else(|| cid.to_string());
    // envd / remote 缓存：条目本身不带容器名，重建由 `acquire_remote` 负责。
    if let Ok(mut map) = cache().lock() {
        map.remove(&cache_id);
    }
    // docker 缓存：只剔条目，不打重建标记。
    if let Ok(mut map) = docker_cache().lock() {
        drop_docker_entry(&mut map, &cache_id, "envd unreachable", false);
    }
    log::info!("sandbox cache invalidated conversation={cid} cache_id={cache_id}");
}

/// 访问时的懒淘汰：**只 stop，不 rm**。
///
/// 返回被挑中的 `(cache_id, container)`，由调用方在**锁外**执行 `docker stop`：
/// 引擎卡死时一条命令能等 10 秒，不能把同时来取环境的线程堵在缓存锁后面。
/// 条目本身留在缓存里（标记成「刚处理过」，免得每次取环境都重试），
/// 下一次 acquire 会走 `docker start` 恢复。
fn evict_idle_docker(
    map: &mut HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)>,
    now: Instant,
) -> Vec<(String, String)> {
    let stale: Vec<String> = map
        .iter()
        .filter(|(id, (_, last_used))| {
            should_evict(*last_used, now) && !is_pinned(id) && !container_in_use(id)
        })
        .map(|(id, _)| id.clone())
        .collect();
    let mut planned = Vec::new();
    for id in stale {
        let Some((env, last_used)) = map.get_mut(&id) else {
            continue;
        };
        planned.push((id.clone(), env.container_name().to_string()));
        // 刷新内存里的活跃时间：stop 之后这条记录会被缓存/懒淘汰反复命中，
        // 每次都去问一遍 docker 没有必要。落盘时间戳**不动**（清扫要靠它判空闲）。
        *last_used = now;
    }
    planned
}

/// 锁外执行懒淘汰的 `docker stop`。
///
/// `keep` = 本次要交给调用方的容器名：它刚被「用上」，不能顺手停掉。
fn stop_idle_containers(idle: Vec<(String, String)>, keep: Option<&str>) {
    for (cache_id, container) in idle {
        if Some(container.as_str()) == keep {
            continue;
        }
        let stopped = crate::env::docker::stop_container_with("docker", &container);
        log::info!(
            "sandbox idle stopped (docker) cache_id={cache_id} container={container} \
             reason=lazy_ttl stopped_now={stopped}"
        );
    }
}

/// 缓存条目背后有没有「正在用」的会话：回合在跑 / 终端标签还开着。
///
/// 懒淘汰也要看这个：一个跑 40 分钟的工具调用期间没人刷新 `last_used`，
/// 30 分钟的空闲门槛会先把容器停掉，回合就断在半路。
fn container_in_use(cache_id: &str) -> bool {
    conversations_for_cache_id(cache_id).iter().any(|conversation| {
        crate::run_activity::has_active_turn(conversation)
            || crate::console_session::conversation_has_live_console(conversation)
    })
}

/// 磁盘压力的连续采样计数（进程内）。
///
/// 容器删除是破坏性动作：磁盘偶尔抖一下就删用户容器不可接受，所以要求连续
/// `sandbox_disk_high_water_samples` 次采样都在高压线上。
#[derive(Debug, Default)]
struct DiskPressure {
    /// 连续多少次采样 ≥ 高压线。
    consecutive_high: u32,
}

impl DiskPressure {
    /// 记一次采样；返回「是否该动手清理」。
    ///
    /// 一次低于阈值就清零：中间有一次回落就重新计数。
    fn note(&mut self, used_percent: u8, threshold: u8, samples: u32) -> bool {
        if used_percent < threshold {
            self.consecutive_high = 0;
            return false;
        }
        self.consecutive_high = self.consecutive_high.saturating_add(1);
        if self.consecutive_high < samples {
            log::info!(
                "sandbox disk high (usage={used_percent}% threshold={threshold}%) \
                 sample {}/{}",
                self.consecutive_high,
                samples
            );
            return false;
        }
        true
    }
}

static DISK_PRESSURE: OnceLock<Mutex<DiskPressure>> = OnceLock::new();

fn disk_pressure_state() -> &'static Mutex<DiskPressure> {
    DISK_PRESSURE.get_or_init(|| Mutex::new(DiskPressure::default()))
}

/// 保留原因（汇总行 `skipped=[...]` 的分桶）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeepReason {
    /// 接管页 pin 住（用户正盯着桌面）。
    Pin,
    /// 有回合在跑。
    Turn,
    /// 终端标签还开着。
    Console,
    /// 其余空闲相关保留：还没到 stop 门槛（最近用过）、容器已经停着（等磁盘压力
    /// 或用户回来恢复）、状态不明不敢动。
    Idle,
}

impl KeepReason {
    fn key(self) -> &'static str {
        match self {
            Self::Pin => "pin",
            Self::Turn => "turn",
            Self::Console => "console",
            Self::Idle => "idle",
        }
    }
}

/// 单个容器的处置判定。
enum StopDecision {
    /// 该停（空闲到门槛，且没被任何保留规则拦住）。
    Stop(&'static str),
    /// 兜底强制 stop：空闲到强制线，三条保留规则全部被压过。
    ForceStop(SuppressedRules),
    /// 留着。
    Keep(KeepReason),
}

/// 强制 stop 时**被压过**的保留规则（日志要能说清是哪几条拦不住）。
///
/// 只用于兜底日志与测试断言：正常路径仍然按 `KeepReason` 单条计账。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SuppressedRules {
    pin: bool,
    turn: bool,
    console: bool,
}

impl SuppressedRules {
    /// `pin,turn`（按固定顺序）；一条都没命中时是 `none`。
    fn describe(self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.pin {
            parts.push("pin");
        }
        if self.turn {
            parts.push("turn");
        }
        if self.console {
            parts.push("console");
        }
        if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join(",")
        }
    }
}

/// 一轮 sweep 的计数（汇总行用）。
///
/// 不变式：`scanned == stopped + kept`，`kept == pin + turn + console + idle`——
/// 汇总行因此可以自洽地对账，不需要每容器明细。
///
/// `forced` 是 `stopped` 的**子集**（不是第四种归宿）：被强制停掉的容器计进
/// `stopped`，同时单独记一笔，好让汇总行能报 `forced=N` 且 `skipped` 不重复计数。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SweepStats {
    scanned: u32,
    stopped: u32,
    forced: u32,
    pin: u32,
    turn: u32,
    console: u32,
    idle: u32,
}

impl SweepStats {
    fn note_scanned(&mut self) {
        self.scanned = self.scanned.saturating_add(1);
    }

    fn note_stopped(&mut self) {
        self.stopped = self.stopped.saturating_add(1);
    }

    /// 记一笔「强制 stop」——调用方仍要照常 [`Self::note_stopped`]。
    fn note_forced(&mut self) {
        self.forced = self.forced.saturating_add(1);
    }

    fn note_kept(&mut self, reason: KeepReason) {
        match reason {
            KeepReason::Pin => self.pin = self.pin.saturating_add(1),
            KeepReason::Turn => self.turn = self.turn.saturating_add(1),
            KeepReason::Console => self.console = self.console.saturating_add(1),
            KeepReason::Idle => self.idle = self.idle.saturating_add(1),
        }
    }

    fn kept(&self) -> u32 {
        self.pin + self.turn + self.console + self.idle
    }

    /// `skipped=[pin=1 console=1]`：只列非零项，全零时是 `[]`。
    fn skipped(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for (reason, count) in [
            (KeepReason::Pin, self.pin),
            (KeepReason::Turn, self.turn),
            (KeepReason::Console, self.console),
            (KeepReason::Idle, self.idle),
        ] {
            if count > 0 {
                parts.push(format!("{}={count}", reason.key()));
            }
        }
        format!("[{}]", parts.join(" "))
    }
}

/// 一轮磁盘回收的结果（汇总行用）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ReclaimOutcome {
    /// 真的删掉的容器数。
    reclaimed: u32,
    /// 删完（或中途读不到读数）时的使用率；一次都没删时为 `None`。
    disk_after: Option<u8>,
}

/// 一个待停止的缓存条目。
struct StopPlan {
    cache_id: String,
    env: Arc<crate::env::docker::DockerEnv>,
    last_used: Instant,
    reason: &'static str,
    /// `Some` = 兜底强制 stop（`reason` 固定 `force_idle`），带被压过的保留规则。
    forced: Option<SuppressedRules>,
}

/// 空闲清扫：把「没回合、没终端、超空闲门槛」的用户容器 **stop**（不删）。
///
/// 服务端在 docker 后端启用时每 5 分钟调一次（见 `server/src/main.rs`）。
/// 两阶段生命周期：
///
/// 1. **stop**：缓存里的用户容器逐条判保留规则（回合在跑 / 终端开着 / 空闲未到
///    门槛），通过就 `docker stop`——容器与容器层都留着，下次 acquire 用
///    `docker start` 秒级恢复；
/// 2. **rm**：只有磁盘连续 N 次采样超高压线时，才按最久未用删**已停止**的容器，
///    且删到回收目标（默认 70%）以下才停手——与高压线之间留出滞回。
///
/// 三条保留规则（接管页 pin / 有回合在跑 / 终端开着）都可能永久命中（pin 只在前端
/// 显式清除、终端没有空闲过期、卡死的回合 guard 不 Drop），所以另有一条**兜底强制
/// 线** `sandbox_force_stop_secs`（默认 24 小时）：空闲到这条线就无条件 stop，三条
/// 规则全部忽略，并打一条 warn 说明压过的是哪几条。
///
/// 不在缓存里的遗留容器（重启前留下的）同样只 stop，不删。
/// 每轮**必定**打一行 `sandbox sweep: ...` 汇总（无动作 / 读不到磁盘也照打）。
/// 任何一步失败只告警：清扫是后台兜底，不能把调用方拖挂。
pub fn sweep_idle_docker() {
    let tuning = crate::server_config::sandbox_lifecycle_tuning();
    let store = crate::env::sandbox_last_used::production();
    let mut pressure = disk_pressure_state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = sweep_idle_docker_with("docker", store, &tuning, &mut pressure, disk_usage_percent);
}

/// [`sweep_idle_docker`] 的可注入版本：`store` / `pressure` / `usage` 让测试能驱动
/// 「上次使用」「连续采样」与磁盘读数（生产传落盘表 + 进程内计数 + `statvfs`）。
///
/// 返回本轮汇总行（生产只写日志；测试据此断言字段，不必抢全局 logger）。
fn sweep_idle_docker_with(
    program: &str,
    store: &crate::env::sandbox_last_used::LastUsedStore,
    tuning: &crate::server_config::SandboxLifecycleTuning,
    pressure: &mut DiskPressure,
    mut usage: impl FnMut() -> Option<u8>,
) -> String {
    let now = Instant::now();
    let idle_stop = Duration::from_secs(tuning.idle_stop_secs);
    let force_stop = force_stop_limit(tuning);
    let mut stats = SweepStats::default();
    // 先算计划（锁内），再在锁外真发 docker 命令：引擎卡死时一条命令能等 30s，
    // 不能把同时来取环境的线程堵在缓存锁后面。
    let plans = match docker_cache().lock() {
        Ok(map) => idle_stop_plans(&map, store, now, idle_stop, force_stop, &mut stats),
        Err(_) => Vec::new(),
    };
    stop_planned(program, plans, store, now, force_stop, &mut stats);
    sweep_untracked_containers(program, store, idle_stop, force_stop, &mut stats);

    // 磁盘压力：第一次采样决定要不要开始计数，真清理时每删一个再采一次。
    let used = usage();
    let mut reclaim: Option<ReclaimOutcome> = None;
    if let Some(used_now) = used {
        if pressure.note(
            used_now,
            tuning.disk_high_water_percent,
            tuning.disk_high_water_samples,
        ) {
            reclaim = Some(reclaim_stopped_containers(
                program,
                store,
                tuning.disk_reclaim_target_percent,
                used_now,
                &mut usage,
            ));
        }
    } else {
        // 读不到磁盘用量 → 保守处理：一个容器都不删（计数清零，等下次采样）。
        pressure.consecutive_high = 0;
        log::warn!("sandbox disk usage unavailable; skipping container reclaim this sweep");
    }
    // 汇总行打的是「触发时」的连续计数（清理完成后才清零，见下）。
    let line = sweep_summary_line(&stats, used, pressure.consecutive_high, tuning, reclaim);
    log::info!("{line}");
    if reclaim.is_some() {
        // 采样计数只在清理完成后清零：还在高压线上时，再攒够 N 次采样才动手。
        pressure.consecutive_high = 0;
    }
    line
}

/// 强制兜底门槛：`sandbox_force_stop_secs = 0` 时返回 `None`（这条兜底完全关闭，
/// 行为回到三条保留规则）。
fn force_stop_limit(tuning: &crate::server_config::SandboxLifecycleTuning) -> Option<Duration> {
    (tuning.force_stop_secs > 0).then(|| Duration::from_secs(tuning.force_stop_secs))
}

/// 一轮 sweep 的汇总行：单行、固定前缀、`key=value`，可直接 grep。
///
/// ```text
/// sandbox sweep: scanned=3 stopped=1 kept=2 skipped=[pin=1 console=1] disk=42% pressure=0/3
/// sandbox sweep: scanned=3 stopped=1 forced=1 kept=2 skipped=[console=1] disk=42% pressure=0/3
/// sandbox sweep: ... reclaimed=2 target=70% disk_after=68%
/// ```
///
/// `forced` 只在真的强制停掉容器（N>0）时出现，位置紧跟 `stopped`：被强制停的
/// 容器计进 `stopped`、不计进 `skipped`，所以 `stopped + kept == scanned` 仍然成立。
///
/// 清理真的发生（至少删掉一个）时才追加 `reclaimed` / `target` / `disk_after` 那段。
fn sweep_summary_line(
    stats: &SweepStats,
    disk: Option<u8>,
    pressure: u32,
    tuning: &crate::server_config::SandboxLifecycleTuning,
    reclaim: Option<ReclaimOutcome>,
) -> String {
    let disk = match disk {
        Some(percent) => format!("{percent}%"),
        None => "?".to_string(),
    };
    let forced = if stats.forced > 0 {
        format!(" forced={}", stats.forced)
    } else {
        String::new()
    };
    let mut line = format!(
        "sandbox sweep: scanned={} stopped={}{forced} kept={} skipped={} disk={disk} pressure={pressure}/{}",
        stats.scanned,
        stats.stopped,
        stats.kept(),
        stats.skipped(),
        tuning.disk_high_water_samples,
    );
    if let Some(outcome) = reclaim {
        if outcome.reclaimed > 0 {
            let after = match outcome.disk_after {
                Some(percent) => format!("{percent}%"),
                None => "?".to_string(),
            };
            line.push_str(&format!(
                " reclaimed={} target={}% disk_after={after}",
                outcome.reclaimed, tuning.disk_reclaim_target_percent,
            ));
        }
    }
    line
}

/// 阶段一：算出该 stop 的缓存条目，并给每个「留着」的记一次保留原因。
fn idle_stop_plans(
    map: &HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)>,
    store: &crate::env::sandbox_last_used::LastUsedStore,
    now: Instant,
    idle_stop: Duration,
    force_stop: Option<Duration>,
    stats: &mut SweepStats,
) -> Vec<StopPlan> {
    let mut plans = Vec::new();
    for (cache_id, (env, last_used)) in map.iter() {
        stats.note_scanned();
        let decision = idle_stop_decision(
            cache_id,
            env.container_name(),
            *last_used,
            store,
            now,
            idle_stop,
            force_stop,
        );
        match decision {
            StopDecision::Stop(reason) => plans.push(StopPlan {
                cache_id: cache_id.clone(),
                env: env.clone(),
                last_used: *last_used,
                reason,
                forced: None,
            }),
            StopDecision::ForceStop(suppressed) => plans.push(StopPlan {
                cache_id: cache_id.clone(),
                env: env.clone(),
                last_used: *last_used,
                reason: "force_idle",
                forced: Some(suppressed),
            }),
            StopDecision::Keep(reason) => stats.note_kept(reason),
        }
    }
    plans
}

/// 判定顺序：**先兜底强制线，再三条保留规则**。
///
/// 1. 空闲 ≥ `force_stop`（配置 `sandbox_force_stop_secs`，`None` = 关闭）→
///    **无条件** stop，pin / 回合 / 终端全部忽略。这三条都可能僵死（pin 只在前端
///    显式清除、终端没有空闲过期、卡死的回合 guard 不 Drop），没有这条上限容器
///    就永远不停。被压过的规则只记进日志，方便事后定位僵死来源。
/// 2. 接管页 pin 着 → 保留。
/// 3. 有回合在跑 → 保留。
/// 4. 终端标签还开着 → 保留。
/// 5. 空闲到 `idle_stop` → stop；否则保留（`idle`）。
fn idle_stop_decision(
    cache_id: &str,
    container: &str,
    memory_last_used: Instant,
    store: &crate::env::sandbox_last_used::LastUsedStore,
    now: Instant,
    idle_stop: Duration,
    force_stop: Option<Duration>,
) -> StopDecision {
    let age = last_used_age(container, memory_last_used, store, now);
    // 兜底优先：先判强制线，命中就无条件停，不再看三条保留规则（只把命中的记下来）。
    if let Some(limit) = force_stop {
        if age >= limit {
            let conversations = conversations_for_cache_id(cache_id);
            return StopDecision::ForceStop(SuppressedRules {
                pin: conversations.iter().any(|id| is_pinned(id)),
                turn: conversations
                    .iter()
                    .any(|id| crate::run_activity::has_active_turn(id)),
                console: conversations
                    .iter()
                    .any(|id| crate::console_session::conversation_has_live_console(id)),
            });
        }
    }
    let conversations = conversations_for_cache_id(cache_id);
    // 接管页开着：用户正盯着桌面，停掉等于把人踢下线。
    if conversations.iter().any(|id| is_pinned(id)) {
        return StopDecision::Keep(KeepReason::Pin);
    }
    // 硬要求：有回合在跑绝对不能停。
    if conversations
        .iter()
        .any(|id| crate::run_activity::has_active_turn(id))
    {
        return StopDecision::Keep(KeepReason::Turn);
    }
    if conversations
        .iter()
        .any(|id| crate::console_session::conversation_has_live_console(id))
    {
        return StopDecision::Keep(KeepReason::Console);
    }
    if age >= idle_stop {
        StopDecision::Stop("idle_stop")
    } else {
        StopDecision::Keep(KeepReason::Idle)
    }
}

/// 「上次使用」距今多久。
///
/// 落盘时间戳优先：内存里的 `Instant` 在进程重启 / 收养容器时会被重置成「刚刚」，
/// 只信它的话，重启后遗留的容器永远等不到清扫。没有记录时退回内存值。
fn last_used_age(
    container: &str,
    memory_last_used: Instant,
    store: &crate::env::sandbox_last_used::LastUsedStore,
    now: Instant,
) -> Duration {
    match store.last_used(container) {
        Some(unix_secs) => {
            let age = crate::env::sandbox_last_used::now_unix().saturating_sub(unix_secs);
            Duration::from_secs(age)
        }
        None => now.saturating_duration_since(memory_last_used),
    }
}

/// 强制 stop 的 warn 文案：单行、`key=value`，可直接 grep。
///
/// `overridden` 列的是**当时命中但被压过**的保留规则（`pin,turn,console` 的子集；
/// 一条都没命中时是 `none`）——僵死排查全靠这一栏。
fn forced_stop_warn_line(
    container: &str,
    cache_id: &str,
    idle_secs: u64,
    force_secs: u64,
    suppressed: SuppressedRules,
) -> String {
    format!(
        "sandbox forced stop (docker) container={container} cache_id={cache_id} \
         reason=force_idle idle_secs={idle_secs} force_secs={force_secs} \
         overridden={}",
        suppressed.describe()
    )
}

/// 锁外真停容器；**缓存条目保留**（下次 acquire 走 `docker start` 恢复）。
///
/// 期间被刷新过的（用户回来了）跳过：`last_used` 变了说明这一条刚被用过。
fn stop_planned(
    program: &str,
    plans: Vec<StopPlan>,
    store: &crate::env::sandbox_last_used::LastUsedStore,
    now: Instant,
    force_stop: Option<Duration>,
    stats: &mut SweepStats,
) {
    for plan in plans {
        let container = plan.env.container_name().to_string();
        let unchanged = docker_cache()
            .lock()
            .map(|map| {
                map.get(&plan.cache_id)
                    .map(|(env, last_used)| {
                        Arc::ptr_eq(env, &plan.env) && *last_used == plan.last_used
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if !unchanged {
            // 期间被用户用上了：按「空闲保留」计账，不能算停。
            stats.note_kept(KeepReason::Idle);
            continue;
        }
        let idle_secs = last_used_age(&container, plan.last_used, store, now).as_secs();
        let stopped = crate::env::docker::stop_container_with(program, &container);
        if stopped {
            stats.note_stopped();
            match plan.forced {
                Some(suppressed) => {
                    // 兜底强制 stop：单独一条 warn（不是 info），带容器名 / 空闲时长 /
                    // 被压过的保留规则，事后排查僵死全靠它。
                    stats.note_forced();
                    log::warn!(
                        "{}",
                        forced_stop_warn_line(
                            &container,
                            &plan.cache_id,
                            idle_secs,
                            force_stop.map(|limit| limit.as_secs()).unwrap_or(0),
                            suppressed,
                        )
                    );
                }
                None => log::info!(
                    "sandbox idle stopped (docker) container={container} cache_id={} \
                     reason={} idle_secs={idle_secs}",
                    plan.cache_id,
                    plan.reason
                ),
            }
        } else {
            // 已经是停止状态 / 容器已不在：没有真的停，按保留计账。
            stats.note_kept(KeepReason::Idle);
        }
        // 条目留在缓存里并刷新内存活跃时间：已停止的容器不该被每轮清扫重复处理。
        // **落盘时间戳不动**——它才是「多久没用」的事实来源。
        if let Ok(mut map) = docker_cache().lock() {
            if let Some((env, last_used)) = map.get_mut(&plan.cache_id) {
                if Arc::ptr_eq(env, &plan.env) {
                    *last_used = now;
                }
            }
        }
    }
}

/// 阶段二：`docker ps -a` 里**不在缓存中**的容器（重启前遗留 / 从没被收养过）。
///
/// | 容器状态 | 处理 |
/// |---|---|
/// | `running` 且空闲 ≥ 强制线（`sandbox_force_stop_secs`） | stop（`reason=force_idle`） |
/// | `running` 但落盘表里没有记录 | stop（`reason=no_record`） |
/// | `running` 且上次使用超空闲门槛 | stop（`reason=idle_stop`） |
/// | `running` 且最近用过 | 保留 |
/// | `exited` / `created` | 保留（只在磁盘压力下删，见 [`reclaim_stopped_containers`]） |
/// | `paused` / `restarting` / `dead` 等状态不明 | 不动 |
fn sweep_untracked_containers(
    program: &str,
    store: &crate::env::sandbox_last_used::LastUsedStore,
    idle_stop: Duration,
    force_stop: Option<Duration>,
    stats: &mut SweepStats,
) {
    let cached: std::collections::HashSet<String> = match docker_cache().lock() {
        Ok(map) => map
            .values()
            .map(|(env, _)| env.container_name().to_string())
            .collect(),
        Err(_) => return,
    };
    let now_unix = crate::env::sandbox_last_used::now_unix();
    for (container, state) in crate::env::docker::list_sandbox_containers(program) {
        if cached.contains(&container) {
            continue;
        }
        stats.note_scanned();
        let decision =
            untracked_decision(&container, &state, store, now_unix, idle_stop, force_stop);
        let (reason, forced) = match decision {
            StopDecision::Stop(reason) => (reason, None),
            StopDecision::ForceStop(suppressed) => ("force_idle", Some(suppressed)),
            StopDecision::Keep(reason) => {
                stats.note_kept(reason);
                continue;
            }
        };
        let stopped = crate::env::docker::stop_container_with(program, &container);
        if stopped {
            stats.note_stopped();
            match forced {
                Some(suppressed) => {
                    stats.note_forced();
                    let idle_secs = store
                        .last_used(&container)
                        .map(|ts| now_unix.saturating_sub(ts))
                        .unwrap_or(0);
                    log::warn!(
                        "{}",
                        forced_stop_warn_line(
                            &container,
                            "-",
                            idle_secs,
                            force_stop.map(|limit| limit.as_secs()).unwrap_or(0),
                            suppressed,
                        )
                    );
                }
                None => log::info!(
                    "sandbox idle stopped (docker) container={container} cache_id=- reason={reason}"
                ),
            }
        } else {
            // 期间自己停了 / 已经不在：没有真的停，按保留计账。
            stats.note_kept(KeepReason::Idle);
        }
    }
}

/// 遗留容器（不在缓存里）的处置：只有「还在跑且确实空闲」的才停。
///
/// 没有缓存条目就没有会话绑定，判不出 pin / 回合 / 终端，所以强制线在这里只用于
/// 「比空闲门槛更早停」（配了更小的 `sandbox_force_stop_secs` 时），被压过的规则是 `none`。
fn untracked_decision(
    container: &str,
    state: &str,
    store: &crate::env::sandbox_last_used::LastUsedStore,
    now_unix: u64,
    idle_stop: Duration,
    force_stop: Option<Duration>,
) -> StopDecision {
    match state {
        "running" => match store.last_used(container) {
            // 跑着却没有任何使用记录：没人会回来用它。
            None => StopDecision::Stop("no_record"),
            Some(ts) => {
                let age = Duration::from_secs(now_unix.saturating_sub(ts));
                if let Some(limit) = force_stop {
                    if age >= limit {
                        return StopDecision::ForceStop(SuppressedRules::default());
                    }
                }
                if age >= idle_stop {
                    StopDecision::Stop("idle_stop")
                } else {
                    StopDecision::Keep(KeepReason::Idle)
                }
            }
        },
        // 已经停着的（等磁盘压力那一步按最久未用删）/ 状态不明的一律不动。
        _ => StopDecision::Keep(KeepReason::Idle),
    }
}

/// 磁盘压力下的容器回收：按 `last_used` 从旧到新删**已停止**的容器。
///
/// 规则（顺序即优先级）：
///
/// 1. 只删 `exited` / `created`——**运行中的容器一个都不碰**；
/// 2. 最久未用的先删；
/// 3. 每删一个重新读一次磁盘用量，回到**回收目标**（默认 70%）以下立即停手；
///    目标低于高压线是为了形成滞回：在 89% 停手的话下一轮采样又会超线，清理会
///    被反复触发、容器被反复删；
/// 4. 全删完仍高于目标 → 告警：说明占用在用户数据 / 镜像层，不在容器层。
///
/// `usage` 读不出来时立刻停手（保守：一个都不删）。
fn reclaim_stopped_containers(
    program: &str,
    store: &crate::env::sandbox_last_used::LastUsedStore,
    target: u8,
    mut used: u8,
    usage: &mut impl FnMut() -> Option<u8>,
) -> ReclaimOutcome {
    let mut outcome = ReclaimOutcome::default();
    let mut candidates: Vec<(String, u64)> =
        crate::env::docker::list_sandbox_containers(program)
            .into_iter()
            .filter(|(_, state)| matches!(state.as_str(), "exited" | "created"))
            .map(|(container, _)| {
                // 没有记录的当「最久未用」（0）处理：它们正是最该清掉的那批。
                let last_used = store.last_used(&container).unwrap_or(0);
                (container, last_used)
            })
            .collect();
    candidates.sort_by_key(|(_, last_used)| *last_used);

    if used < target {
        return outcome;
    }
    if candidates.is_empty() {
        log::warn!(
            "sandbox disk still above reclaim target (usage={used}% target={target}%) \
             but no stopped container to reclaim"
        );
        return outcome;
    }

    let now_unix = crate::env::sandbox_last_used::now_unix();
    for (container, last_used) in candidates {
        if used < target {
            break;
        }
        let idle_secs = now_unix.saturating_sub(last_used);
        log::info!(
            "sandbox disk reclaim (docker) container={container} idle_secs={idle_secs} \
             usage_before={used}%"
        );
        crate::env::docker::remove_container_with(program, &container);
        store.forget(&container);
        forget_cached_container(&container);
        outcome.reclaimed = outcome.reclaimed.saturating_add(1);
        match usage() {
            Some(after) => {
                used = after;
                outcome.disk_after = Some(after);
                log::info!(
                    "sandbox disk reclaim (docker) container={container} usage_after={used}%"
                );
            }
            None => {
                // 读不出来就停手：后面的删除没有依据，宁可留着容器。
                log::warn!(
                    "sandbox disk usage unavailable after reclaiming {container}; \
                     stopping container reclaim"
                );
                return outcome;
            }
        }
    }
    if used >= target {
        log::warn!(
            "sandbox disk still above reclaim target (usage={used}% target={target}%) after \
             reclaiming all stopped containers: 容器层不是主因，请排查用户数据目录与镜像占用"
        );
    }
    outcome
}

/// 删掉的容器要从缓存里摘掉：否则下一次 acquire 会拿着死条目去 resume。
fn forget_cached_container(container: &str) {
    if let Ok(mut map) = docker_cache().lock() {
        map.retain(|_, (env, _)| env.container_name() != container);
    }
}

/// 数据根所在文件系统的已用百分比（0–100）。
///
/// 用 `statvfs` 读宿主文件系统（`libc` 本来就是 unix 依赖），**不 shell 出去调
/// `df`**：清扫跑在 `spawn_blocking` 里，每次 fork 一个进程没必要，也不该依赖 PATH。
/// 读不出来返回 `None`——调用方按「保守不删」处理。
fn disk_usage_percent() -> Option<u8> {
    let root = crate::storage::app_data_dir().ok()?;
    disk_usage_percent_at(&root)
}

#[cfg(unix)]
fn disk_usage_percent_at(path: &Path) -> Option<u8> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` 是合法的 NUL 结尾 C 字符串，`stat` 是可写的 statvfs 缓冲区。
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let block = stat.f_frsize as u128;
    let total = (stat.f_blocks as u128).saturating_mul(block);
    if total == 0 {
        return None;
    }
    let available = (stat.f_bavail as u128).saturating_mul(block);
    let used = total.saturating_sub(available);
    Some(((used * 100) / total).min(100) as u8)
}

/// 非 unix 宿主（Windows）：没有 statvfs，返回 `None` → 保守不删容器。
#[cfg(not(unix))]
fn disk_usage_percent_at(_path: &Path) -> Option<u8> {
    None
}

fn evict_idle(map: &mut HashMap<String, Cached>, now: Instant) {
    let expired: Vec<String> = map
        .iter()
        .filter(|(_, c)| should_evict(c.last_used, now))
        .map(|(k, _)| k.clone())
        .collect();
    for key in expired {
        if let Some(cached) = map.remove(&key) {
            if let Err(e) = cached.env.destroy() {
                log::warn!("idle sandbox destroy failed conversation={key}: {e:#}");
            }
        }
    }
}

fn should_evict(last_used: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_used) >= IDLE_TTL
}

/// headless 模式下工具层应当使用的工作区根（guest 路径）。
pub fn guest_workspace_root(env: &Arc<dyn Environment>) -> PathBuf {
    env.workspace_root().to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::current_env;
    use crate::env::provider::{Backend, Tier};
    use std::collections::BTreeMap;

    fn local_cfg() -> ProviderConfig {
        ProviderConfig {
            tier: Some(Tier::Local),
            backend: None,
            admin_tier: Default::default(),
            sandbox_url: None,
            volume_host_path: None,
            template: None,
            admins: vec![],
            accounts: BTreeMap::new(),
            tier_backends: Default::default(),
            platform: false,
        }
    }

    fn light_cfg_without_url() -> ProviderConfig {
        ProviderConfig {
            tier: Some(Tier::Headless),
            backend: None,
            sandbox_url: None,
            ..Default::default()
        }
    }

    #[test]
    fn admin_rebind_replaces_leaked_sandbox_thread_local() {
        let cfg = ProviderConfig {
            tier: Some(Tier::Headless),
            backend: Some(Backend::Docker),
            tier_backends: BTreeMap::new(),
            admin_tier: Default::default(),
            sandbox_url: Some("http://127.0.0.1:9".into()),
            volume_host_path: None,
            template: None,
            admins: vec!["admin".into()],
            accounts: BTreeMap::new(),
            platform: true,
        };
        let leak_dir = tempfile::tempdir().expect("leaked session");
        let leaked = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots(
                "leaked-other",
                leak_dir.path(),
                leak_dir.path(),
                leak_dir.path(),
            )
            .expect("leaked session"),
        );
        assert!(!current_env().unwrap().path_map().is_host_passthrough());
        let _app_lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let dir = tempfile::tempdir().expect("tempdir");
        let conv = format!(
            "conv-admin-rebind-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        );
        let (guard, workspace) =
            bind_and_resolve_workspace_with(&cfg, &conv, "admin", dir.path().join("not-selected"))
                .expect("admin rebind");
        assert!(guard.is_some(), "档位不符时必须重新绑定，不能沿用残留环境");
        let bound = current_env().expect("admin 绑定后线程上有环境");
        assert_eq!(bound.kind(), super::super::EnvKind::Local);
        // 没有用户选定的工作区时，默认工作区落在该用户 data 下的 `workspaces/`，
        // 不会把宿主临时目录当成工作区。
        assert!(
            workspace.contains("workspaces"),
            "默认工作区不在用户数据目录: {workspace}"
        );
        assert!(!bound.path_map().is_host_passthrough());
        drop(guard);
        drop(leaked);
        let replay_conv = conv.clone();
        let replayed = std::thread::spawn(move || {
            let guard = bind_cached(&replay_conv).expect("admin 的本机环境必须能按会话重放");
            let kind = current_env().expect("重放后有环境").kind();
            drop(guard);
            kind
        })
        .join()
        .expect("join");
        assert_eq!(replayed, super::super::EnvKind::Local);
        release(&conv);
    }

    #[test]
    fn local_provider_returns_no_env() {
        let env = resolve_session_env(&local_cfg(), "conv-1", "alice", None).expect("resolve");
        assert!(env.is_none(), "local 不需要绑定环境");
    }

    /// 默认项目存的是宿主路径（`users/{key}/home/.pointer/workspaces/default`）；沙箱档位必须
    /// 按挂载表映射成 `/home/pointer/.pointer/...`，否则「选默认项目」会被当成宿主目录拒绝。
    #[test]
    fn container_workspace_maps_host_user_data_paths() {
        let _lock = crate::storage::test_app_data_dir_lock();
        // 映射的是**容器档位**的 `users/<uid>/home` 宿主背面（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(Tier::Headless);
        let app = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let users_root = crate::user_data_paths::users_root().expect("users root");
        let conv = "conv-container-ws";
        let uid = "portal:fanwei1";

        let host_default =
            crate::user_data_paths::default_session_workspace(uid, conv).expect("default ws");
        assert_eq!(
            container_workspace(&users_root, uid, conv, Some(&host_default)).unwrap(),
            PathBuf::from(crate::env::mounts::GUEST_DEFAULT_WORKSPACE)
        );

        // Legacy sandbox records also land on the default project.
        let legacy = crate::session_sandbox::SessionSandbox::default_path(conv, uid).unwrap();
        assert_eq!(
            container_workspace(&users_root, uid, conv, Some(&legacy)).unwrap(),
            PathBuf::from(crate::env::mounts::GUEST_DEFAULT_WORKSPACE)
        );

        // Other host directories are still refused.
        let other = tempfile::tempdir().expect("other");
        assert!(container_workspace(&users_root, uid, conv, Some(other.path())).is_err());

        // Guest paths pass through.
        let guest_project = format!(
            "{}/demo",
            crate::workspace_resolve::SANDBOX_WORKSPACES_ROOT
        );
        assert_eq!(
            container_workspace(&users_root, uid, conv, Some(Path::new(&guest_project))).unwrap(),
            PathBuf::from(&guest_project)
        );

        // Home root / data root are not project cwds.
        assert_eq!(
            container_workspace(
                &users_root,
                uid,
                conv,
                Some(Path::new(crate::workspace_resolve::SANDBOX_DATA_ROOT))
            )
            .unwrap(),
            PathBuf::from(crate::env::mounts::GUEST_DEFAULT_WORKSPACE)
        );
    }

    #[test]
    fn light_without_sandbox_url_errors() {
        let err = match resolve_session_env(&light_cfg_without_url(), "conv-1", "alice", None) {
            Ok(_) => panic!("headless 缺 sandbox_url 必须报错"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("sandbox_url"), "{err}");
    }

    #[test]
    fn idle_eviction_threshold() {
        let now = Instant::now();
        assert!(!should_evict(now, now));
        assert!(!should_evict(now, now + IDLE_TTL / 2));
        assert!(should_evict(now, now + IDLE_TTL));
        assert!(should_evict(now, now + IDLE_TTL * 2));
    }

    #[test]
    fn release_unknown_conversation_is_noop() {
        release("never-created");
        assert!(cached_sandbox_id("never-created").is_none());
    }

    fn write(path: &std::path::Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn credential_scan_rejects_bare_token_files() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("token.txt"), "secret");
        let roots = vec![SkillRoot::new("user", dir.path())];
        let err = verify_skill_roots(&roots).unwrap_err().to_string();
        assert!(err.contains("token.txt"), "{err}");
    }

    #[test]
    fn credential_scan_rejects_prefixed_token_files() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("cwpt/skills/cwpt_token.txt"), "secret");
        let roots = vec![SkillRoot::new("user", dir.path())];
        assert!(verify_skill_roots(&roots).is_err());
    }

    #[test]
    fn credential_scan_allows_dot_env() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("cwpt/.env"), "CWPT_BASE_URL=http://x");
        write(&dir.path().join("cwpt/SKILL.md"), "# skill");
        let roots = vec![SkillRoot::new("user", dir.path())];
        verify_skill_roots(&roots).expect(".env 是脚本环境配置，必须允许");
    }

    #[test]
    fn credential_scan_ignores_lookalikes() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("mytoken.txt"), "not a credential file");
        write(&dir.path().join("token.txt.bak"), "not matched");
        let roots = vec![SkillRoot::new("user", dir.path())];
        verify_skill_roots(&roots).expect("非 *_token.txt 不应命中");
    }

    #[test]
    fn credential_scan_skips_venv_and_git() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join(".venv/lib/token.txt"), "vendored");
        write(&dir.path().join(".git/token.txt"), "git internals");
        let roots = vec![SkillRoot::new("user", dir.path())];
        verify_skill_roots(&roots).expect("虚拟环境与版本库内部不应算凭证");
    }

    #[test]
    fn credential_scan_honors_depth_limit() {
        let dir = tempfile::tempdir().unwrap();
        // 深度 4（超过 CREDENTIAL_SCAN_DEPTH=3）不扫
        write(&dir.path().join("a/b/c/d/token.txt"), "deep");
        let roots = vec![SkillRoot::new("user", dir.path())];
        verify_skill_roots(&roots).expect("超出扫描深度不命中");
    }

    #[test]
    fn session_mounts_keep_home_data_writable_system_skills_optional_ro() {
        let dir = tempfile::tempdir().unwrap();
        let mounts = MountPlan::for_session(dir.path(), "alice", "c-1", &[]).unwrap();
        assert!(mounts.iter().all(|m| !m.guest.starts_with("/skills")));
        let writable = mounts.iter().filter(|m| !m.read_only).count();
        assert_eq!(writable, 1, "只有 home 可写（数据根在 home 里）");
        if let Some(system) = mounts.iter().find(|m| {
            m.guest.ends_with(".pointer/skills/system")
                || m.guest == std::path::Path::new(crate::env::mounts::GUEST_SYSTEM_SKILLS)
        }) {
            assert!(system.read_only);
        }
    }

    #[test]
    fn credential_scan_covers_multiple_roots() {
        let clean = tempfile::tempdir().unwrap();
        write(&clean.path().join("x/SKILL.md"), "# ok");
        let dirty = tempfile::tempdir().unwrap();
        write(&dirty.path().join("token.txt"), "secret");
        let roots = vec![
            SkillRoot::new("user", clean.path()),
            SkillRoot::new("bundled", dirty.path()),
        ];
        let err = verify_skill_roots(&roots).unwrap_err().to_string();
        assert!(
            err.contains("bundled") || err.contains("token.txt"),
            "{err}"
        );
    }

    #[test]
    fn admin_resolves_local_so_no_sandbox() {
        let mut cfg = light_cfg_without_url();
        cfg.sandbox_url = Some("http://127.0.0.1:3000".into());
        cfg.admins = vec!["admin".into()];
        // admin 默认 local：即使部署是 headless 且没配 url 也不该报错
        let env = resolve_session_env(&cfg, "conv-admin", "admin", None).expect("admin resolve");
        assert!(env.is_none());
    }

    #[test]
    fn sandbox_resource_limits_default_to_a_cap() {
        let _lock = crate::test_support::path_env_lock();
        for key in [
            "POINTER_SERVER_ENVIRONMENT_CPUS",
            "POINTER_SERVER_ENVIRONMENT_MEMORY_MB",
            "POINTER_SERVER_ENVIRONMENT_DISK_MB",
        ] {
            std::env::remove_var(key);
        }
        let (cpus, memory_mb, disk_mb) = sandbox_resource_limits();
        // 回归：以前三个都是 None，单个容器能吃满宿主。
        assert_eq!(cpus, Some(2.0));
        assert_eq!(memory_mb, Some(4096));
        assert_eq!(disk_mb, Some(10240));
    }

    #[test]
    fn sandbox_resource_limits_can_be_disabled_with_zero() {
        let _lock = crate::test_support::path_env_lock();
        std::env::set_var("POINTER_SERVER_ENVIRONMENT_MEMORY_MB", "0");
        let (_, memory_mb, _) = sandbox_resource_limits();
        std::env::remove_var("POINTER_SERVER_ENVIRONMENT_MEMORY_MB");
        assert_eq!(memory_mb, None, "显式 0 = 不限制");
    }

    #[test]
    fn adopt_returns_none_when_container_absent() {
        // 收养只在容器**已经存在**时才有意义；不存在就该老老实实返回 None，
        // 不能顺手把容器建起来（面板轮询会反复调用）。
        let cfg = ProviderConfig {
            tier: Some(Tier::Desktop),
            backend: Some(Backend::Docker),
            admin_tier: Default::default(),
            sandbox_url: None,
            volume_host_path: None,
            template: Some("pointer-sandbox-desktop:latest".to_string()),
            admins: Vec::new(),
            accounts: Default::default(),
            tier_backends: Default::default(),
            platform: false,
        };
        // 用户 id 必须每次唯一：容器名按用户派生（`pointer-sbx-u-{user_key}`），
        // 写死成 `tester` 时，并行跑的其它 docker 用例（或开发机残留的容器）会先
        // 把容器建出来，这里就不再是「容器不存在」的场景了。
        let user = crate::test_support::unique_test_user_id("adopt-absent");
        assert!(adopt_docker_env(&cfg, "conv-adopt-absent", &user, None).is_none());
    }

    #[test]
    fn desktop_endpoint_ignores_headless_docker_deployment() {
        // 回归：headless 部署下桌面面板轮询不能进入收养/重建路径，
        // 否则会把用户共用的 headless 容器删掉重建成 Desktop 规格。
        let _lock = crate::test_support::path_env_lock();
        let prev_provider = std::env::var_os("POINTER_SERVER_ENVIRONMENT_PROVIDER");
        let prev_backend = std::env::var_os("POINTER_SERVER_ENVIRONMENT_BACKEND");
        std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "headless");
        std::env::set_var("POINTER_SERVER_ENVIRONMENT_BACKEND", "docker");
        let user = crate::test_support::unique_test_user_id("desktop-gate");
        let id = format!("conv-desktop-gate-{user}");
        let env = desktop_env_for_conversation(&id, &user);
        match prev_provider {
            Some(v) => std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", v),
            None => std::env::remove_var("POINTER_SERVER_ENVIRONMENT_PROVIDER"),
        }
        match prev_backend {
            Some(v) => std::env::set_var("POINTER_SERVER_ENVIRONMENT_BACKEND", v),
            None => std::env::remove_var("POINTER_SERVER_ENVIRONMENT_BACKEND"),
        }
        assert!(env.is_none(), "headless 部署不应提供桌面接管入口");
    }

    #[test]
    fn pinned_conversation_survives_idle_eviction() {
        // 接管页 pin 住的会话不能被空闲淘汰停掉，unpin 后恢复正常淘汰（stop）。
        let id = "conv-pinned-evict";
        let container = "pointer-sbx-pinned";
        let stale = Instant::now() - IDLE_TTL - std::time::Duration::from_secs(60);
        let mut map: HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)> =
            HashMap::new();
        map.insert(
            id.to_string(),
            (
                Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                    "pointer-sbx-pinned",
                )),
                stale,
            ),
        );

        set_pinned(id, true);
        assert!(
            evict_idle_docker(&mut map, Instant::now()).is_empty(),
            "pin 住的会话不该被淘汰"
        );
        assert!(map.contains_key(id));

        set_pinned(id, false);
        let planned = evict_idle_docker(&mut map, Instant::now());
        assert_eq!(planned.len(), 1, "unpin 后应恢复正常淘汰");
        stop_idle_containers(planned, None);
        assert!(
            !map.get(id).unwrap().0.is_alive_cheap(),
            "懒淘汰只 stop，容器应已停止"
        );
        assert!(
            map.contains_key(id),
            "懒淘汰保留缓存条目（下次 acquire 走 docker start 恢复）"
        );
        crate::env::docker::set_fake_container_running(container, true);
        map.remove(id);
    }

    /// pin 是永久的：没有显式 unpin 就一直有效（不再有时间上限）。
    #[test]
    fn pin_stays_until_explicit_unpin() {
        let id = "conv-pin-permanent";
        set_pinned(id, true);
        assert!(is_pinned(id), "pin 上就该一直有效");
        // 反复查询不会把它消耗掉
        assert!(is_pinned(id));
        assert!(is_pinned(id));
        set_pinned(id, false);
        assert!(!is_pinned(id));
    }

    /// `set_pinned(false)` 立即失效。
    #[test]
    fn unpin_is_immediate() {
        let id = "conv-pin-immediate";
        set_pinned(id, true);
        assert!(is_pinned(id));
        set_pinned(id, false);
        assert!(!is_pinned(id), "unpin 必须立即生效");
    }

    // --- 空闲清扫：先 stop（保留）→ 磁盘压力才 rm ---

    fn sweep_test_store(dir: &std::path::Path) -> crate::env::sandbox_last_used::LastUsedStore {
        crate::env::sandbox_last_used::LastUsedStore::at_path(dir.join("sandbox-last-used.json"))
    }

    #[cfg(unix)]
    fn fake_docker_program(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("docker");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn sweep_map(
        cache_id: &str,
        container: &str,
    ) -> HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)> {
        let mut map = HashMap::new();
        map.insert(
            cache_id.to_string(),
            (
                Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container)),
                Instant::now(),
            ),
        );
        map
    }

    /// 把一条缓存条目塞进**全局**缓存（`sweep_idle_docker_with` 读的是它）。
    fn put_cached(cache_id: &str, container: &str) {
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                cache_id.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container)),
                    Instant::now(),
                ),
            );
        }
    }

    fn drop_cached(cache_id: &str) {
        if let Ok(mut map) = docker_cache().lock() {
            map.remove(cache_id);
        }
    }

    fn sweep_tuning() -> crate::server_config::SandboxLifecycleTuning {
        crate::server_config::SandboxLifecycleTuning::default()
    }

    fn logged_calls(path: &std::path::Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// 只关心「有没有计划要停」的测试用：计数丢掉。
    fn stop_plans_for(
        map: &HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)>,
        store: &crate::env::sandbox_last_used::LastUsedStore,
        idle_stop: Duration,
    ) -> Vec<StopPlan> {
        stop_plans_with_force(map, store, idle_stop, None)
    }

    /// 同上，但带强制兜底线（`None` = 关闭这条兜底）。
    fn stop_plans_with_force(
        map: &HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)>,
        store: &crate::env::sandbox_last_used::LastUsedStore,
        idle_stop: Duration,
        force_stop: Option<Duration>,
    ) -> Vec<StopPlan> {
        idle_stop_plans(
            map,
            store,
            Instant::now(),
            idle_stop,
            force_stop,
            &mut SweepStats::default(),
        )
    }

    /// 强制兜底线（默认 24 小时）。
    fn default_force_stop() -> Option<Duration> {
        Some(Duration::from_secs(
            crate::server_config::DEFAULT_SANDBOX_FORCE_STOP_SECS,
        ))
    }

    /// 规则 1：有回合在跑 → 即使超过空闲门槛也不 stop（硬要求）。
    #[test]
    fn idle_sweep_keeps_container_with_running_turn() {
        let conv = "conv-sweep-running-turn";
        let cache_id = "u:sweep-running-turn";
        let container = "pointer-sbx-sweep-running-turn";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(7200),
        );

        let map = sweep_map(cache_id, container);
        let _turn = crate::run_activity::TurnGuard::enter(conv);
        assert!(
            stop_plans_for(&map, &store, Duration::from_secs(900)).is_empty(),
            "有回合在跑时绝对不能停容器"
        );
    }

    /// 规则 2：有活着的终端标签 → 不 stop；关掉终端后恢复正常判定。
    #[cfg(unix)]
    #[test]
    fn idle_sweep_keeps_container_with_live_console() {
        let root = tempfile::tempdir().unwrap();
        let conv = "conv-sweep-live-console";
        let cache_id = "u:sweep-live-console";
        let container = "pointer-sbx-sweep-live-console";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(7200),
        );

        let manager = crate::console_session::ConsoleSessionManager::default();
        let env: Arc<dyn Environment> = Arc::new(crate::env::LocalEnv::new(root.path().to_path_buf()));
        let info = manager
            .open_session(
                env,
                root.path().to_str().unwrap(),
                conv,
                "sweep-user",
                None,
                80,
                24,
            )
            .expect("open console session");
        assert!(
            crate::console_session::conversation_has_live_console(conv),
            "开着的终端要能被清扫看到"
        );

        let map = sweep_map(cache_id, container);
        assert!(
            stop_plans_for(&map, &store, Duration::from_secs(900)).is_empty(),
            "终端还开着时不能停容器"
        );

        assert!(manager.close(&info.id));
        assert!(!crate::console_session::conversation_has_live_console(conv));
    }

    /// 测试 1：空闲到门槛 → `docker stop`，**不 rm**，缓存条目与落盘记录都还在。
    #[cfg(unix)]
    #[test]
    fn idle_sweep_stops_expired_container_and_keeps_cache_entry() {
        let conv = "conv-sweep-stop-expired";
        let cache_id = "u:sweep-stop-expired";
        let container = "pointer-sbx-sweep-stop-expired";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let program = fake_docker_program(
            dir.path(),
            &format!(
                "echo \"$@\" >> '{calls}'\n\
                 if [ \"$1\" = ps ]; then exit 0; fi\n\
                 if [ \"$1\" = inspect ]; then printf 'true\\n'; exit 0; fi\n\
                 exit 0",
                calls = calls.display()
            ),
        );
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(7200),
        );
        put_cached(cache_id, container);

        let mut pressure = DiskPressure::default();
        sweep_idle_docker_with(
            program.to_str().unwrap(),
            &store,
            &sweep_tuning(),
            &mut pressure,
            || None,
        );

        let logged = logged_calls(&calls);
        assert!(
            logged.contains(&format!("stop -t 10 {container}")),
            "空闲到门槛要优雅停止: {logged}"
        );
        assert!(
            !logged.contains("rm -f"),
            "空闲只能 stop，不能删容器: {logged}"
        );
        assert!(
            docker_cache()
                .lock()
                .map(|map| map.contains_key(cache_id))
                .unwrap_or(false),
            "stop 之后缓存条目必须保留（下次 acquire 走 docker start 恢复）"
        );
        assert!(
            store.last_used(container).is_some(),
            "stop 不能删落盘时间戳"
        );
        drop_cached(cache_id);
    }

    /// 测试 2：重复 sweep → 已停止的不再 stop，不报错。
    #[cfg(unix)]
    #[test]
    fn idle_sweep_stop_is_idempotent() {
        let conv = "conv-sweep-stop-twice";
        let cache_id = "u:sweep-stop-twice";
        let container = "pointer-sbx-sweep-stop-twice";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let state = dir.path().join("running");
        std::fs::write(&state, "").unwrap();
        let program = fake_docker_program(
            dir.path(),
            &format!(
                "echo \"$@\" >> '{calls}'\n\
                 if [ \"$1\" = ps ]; then exit 0; fi\n\
                 if [ \"$1\" = inspect ]; then\n\
                   if [ -f '{state}' ]; then printf 'true\\n'; else printf 'false\\n'; fi\n\
                   exit 0\n\
                 fi\n\
                 if [ \"$1\" = stop ]; then rm -f '{state}'; exit 0; fi\n\
                 exit 0",
                calls = calls.display(),
                state = state.display()
            ),
        );
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(7200),
        );
        put_cached(cache_id, container);

        let mut pressure = DiskPressure::default();
        for _ in 0..2 {
            sweep_idle_docker_with(
                program.to_str().unwrap(),
                &store,
                &sweep_tuning(),
                &mut pressure,
                || None,
            );
        }

        let logged = logged_calls(&calls);
        assert_eq!(
            logged.matches(&format!("stop -t 10 {container}")).count(),
            1,
            "第二次 sweep 时容器已经停了，不能再发 stop: {logged}"
        );
        assert!(
            docker_cache()
                .lock()
                .map(|map| map.contains_key(cache_id))
                .unwrap_or(false),
            "重复 sweep 不能把缓存条目弄丢"
        );
        drop_cached(cache_id);
    }

    /// 门槛的反面：15 分钟内用过 → 不停。
    #[test]
    fn idle_sweep_keeps_recently_used_container() {
        let conv = "conv-sweep-recent";
        let cache_id = "u:sweep-recent";
        let container = "pointer-sbx-sweep-recent";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(60),
        );

        let map = sweep_map(cache_id, container);
        assert!(
            stop_plans_for(&map, &store, Duration::from_secs(900)).is_empty(),
            "刚用过一分钟的容器不该被停"
        );
    }

    /// 兜底强制线：pin 命中也照样 stop（25 小时 > 24 小时），reason=force_idle，
    /// 并记下「被压过的是 pin」。
    #[test]
    fn forced_stop_overrides_pin_after_force_window() {
        let conv = "conv-sweep-force-pin";
        let cache_id = "u:sweep-force-pin";
        let container = "pointer-sbx-sweep-force-pin";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(25 * 3600),
        );
        set_pinned(conv, true);

        let map = sweep_map(cache_id, container);
        let plans = stop_plans_with_force(
            &map,
            &store,
            Duration::from_secs(900),
            default_force_stop(),
        );
        set_pinned(conv, false);

        assert_eq!(plans.len(), 1, "超过 24 小时必须无条件 stop，pin 压不住");
        assert_eq!(plans[0].reason, "force_idle");
        assert_eq!(
            plans[0].forced,
            Some(SuppressedRules {
                pin: true,
                turn: false,
                console: false,
            }),
            "要记下被压过的是 pin"
        );
    }

    /// 兜底强制线：有活跃回合也照样 stop（用户明确要求——跑不满 24 小时的回合
    /// 基本可以判定为卡死）。
    #[test]
    fn forced_stop_overrides_running_turn_after_force_window() {
        let conv = "conv-sweep-force-turn";
        let cache_id = "u:sweep-force-turn";
        let container = "pointer-sbx-sweep-force-turn";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(25 * 3600),
        );
        let _turn = crate::run_activity::TurnGuard::enter(conv);

        let map = sweep_map(cache_id, container);
        let plans = stop_plans_with_force(
            &map,
            &store,
            Duration::from_secs(900),
            default_force_stop(),
        );

        assert_eq!(plans.len(), 1, "活跃回合也不能挡住强制线");
        assert_eq!(plans[0].reason, "force_idle");
        assert_eq!(
            plans[0].forced.map(|s| s.turn),
            Some(true),
            "要记下被压过的是 turn"
        );
    }

    /// 兜底强制线：终端开着也照样 stop。
    #[cfg(unix)]
    #[test]
    fn forced_stop_overrides_live_console_after_force_window() {
        let root = tempfile::tempdir().unwrap();
        let conv = "conv-sweep-force-console";
        let cache_id = "u:sweep-force-console";
        let container = "pointer-sbx-sweep-force-console";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(25 * 3600),
        );

        let manager = crate::console_session::ConsoleSessionManager::default();
        let env: Arc<dyn Environment> = Arc::new(crate::env::LocalEnv::new(root.path().to_path_buf()));
        let info = manager
            .open_session(
                env,
                root.path().to_str().unwrap(),
                conv,
                "force-user",
                None,
                80,
                24,
            )
            .expect("open console session");

        let map = sweep_map(cache_id, container);
        let plans = stop_plans_with_force(
            &map,
            &store,
            Duration::from_secs(900),
            default_force_stop(),
        );
        assert!(manager.close(&info.id));

        assert_eq!(plans.len(), 1, "终端开着也不能挡住强制线");
        assert_eq!(plans[0].reason, "force_idle");
        assert_eq!(
            plans[0].forced.map(|s| s.console),
            Some(true),
            "要记下被压过的是 console"
        );
    }

    /// 23 小时（未到 24 小时强制线）：三条保留规则照旧生效。
    #[test]
    fn keep_rules_still_hold_below_force_window() {
        let conv = "conv-sweep-under-force";
        let cache_id = "u:sweep-under-force";
        let container = "pointer-sbx-sweep-under-force";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(23 * 3600),
        );
        set_pinned(conv, true);

        let map = sweep_map(cache_id, container);
        let pinned = stop_plans_with_force(
            &map,
            &store,
            Duration::from_secs(900),
            default_force_stop(),
        );
        set_pinned(conv, false);
        assert!(pinned.is_empty(), "23 小时时 pin 仍然压得住");

        let _turn = crate::run_activity::TurnGuard::enter(conv);
        let turning = stop_plans_with_force(
            &map,
            &store,
            Duration::from_secs(900),
            default_force_stop(),
        );
        assert!(turning.is_empty(), "23 小时时活跃回合仍然压得住");
    }

    /// `sandbox_force_stop_secs = 0` → 这条兜底完全关闭：25 小时也不 stop。
    #[test]
    fn force_window_disabled_when_zero() {
        let conv = "conv-sweep-force-off";
        let cache_id = "u:sweep-force-off";
        let container = "pointer-sbx-sweep-force-off";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(25 * 3600),
        );
        set_pinned(conv, true);

        let map = sweep_map(cache_id, container);
        let plans = stop_plans_with_force(&map, &store, Duration::from_secs(900), None);
        set_pinned(conv, false);

        assert!(plans.is_empty(), "兜底关掉后 pin 又说了算");
        assert_eq!(
            force_stop_limit(&crate::server_config::SandboxLifecycleTuning {
                force_stop_secs: 0,
                ..crate::server_config::SandboxLifecycleTuning::default()
            }),
            None,
            "0 必须翻译成「关闭」而不是「0 秒立刻停」"
        );
    }

    /// 强制 stop 的 warn 文案：单行、带 reason / 容器名 / 空闲时长 / 被压过的规则。
    #[test]
    fn forced_stop_warn_line_names_reason_and_overridden_rules() {
        let line = forced_stop_warn_line(
            "pointer-sbx-force-log",
            "u:force-log",
            90_000,
            86_400,
            SuppressedRules {
                pin: true,
                turn: false,
                console: true,
            },
        );
        assert!(!line.contains('\n'), "必须单行可 grep: {line}");
        for key in [
            "container=pointer-sbx-force-log",
            "cache_id=u:force-log",
            "reason=force_idle",
            "idle_secs=90000",
            "force_secs=86400",
            "overridden=pin,console",
        ] {
            assert!(line.contains(key), "缺字段 {key}: {line}");
        }
        assert!(
            forced_stop_warn_line(
                "c",
                "-",
                0,
                0,
                SuppressedRules::default()
            )
            .contains("overridden=none"),
            "一条规则都没命中时要写 none"
        );
    }

    /// 重启后内存时间戳是「刚刚」，落盘时间戳才是事实来源。
    #[test]
    fn idle_sweep_uses_persisted_timestamp_after_restart() {
        let conv = "conv-sweep-after-restart";
        let cache_id = "u:sweep-after-restart";
        let container = "pointer-sbx-sweep-after-restart";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(7200),
        );

        // 内存里是 `Instant::now()`（收养 / 重启后的样子）。
        let map = sweep_map(cache_id, container);
        let plans = stop_plans_for(&map, &store, Duration::from_secs(900));
        assert_eq!(
            plans.len(),
            1,
            "重启后要按落盘时间戳判，不能因为内存里「刚刚」就永远不停"
        );
    }

    /// 枚举阶段：running 且无记录 / 过期 → stop；已停止的与新鲜的 → 不动。
    #[cfg(unix)]
    #[test]
    fn idle_sweep_stops_untracked_running_containers() {
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let body = format!(
            "echo \"$@\" >> '{log}'\n\
             if [ \"$1\" = ps ]; then printf \
             'pointer-sbx-u-exited\\texited\\npointer-sbx-u-created\\tcreated\\n\
             pointer-sbx-u-norecord\\trunning\\npointer-sbx-u-stale\\trunning\\n\
             pointer-sbx-u-fresh\\trunning\\n'; exit 0; fi\n\
             if [ \"$1\" = inspect ]; then printf 'true\\n'; exit 0; fi\n\
             exit 0",
            log = calls.display()
        );
        let program = fake_docker_program(dir.path(), &body);
        let now = crate::env::sandbox_last_used::now_unix();
        store.touch_at("pointer-sbx-u-stale", now.saturating_sub(7200));
        store.touch_at("pointer-sbx-u-fresh", now.saturating_sub(60));

        sweep_untracked_containers(
            program.to_str().unwrap(),
            &store,
            Duration::from_secs(900),
            default_force_stop(),
            &mut SweepStats::default(),
        );

        let logged = logged_calls(&calls);
        for stopped in ["pointer-sbx-u-norecord", "pointer-sbx-u-stale"] {
            assert!(
                logged.contains(&format!("stop -t 10 {stopped}")),
                "{stopped} 应被 stop: {logged}"
            );
        }
        assert!(
            !logged.contains("rm -f"),
            "枚举阶段也只 stop，不删容器: {logged}"
        );
        assert!(
            !logged.contains("stop -t 10 pointer-sbx-u-fresh"),
            "15 分钟内用过的遗留容器不该停: {logged}"
        );
        assert!(
            !logged.contains("stop -t 10 pointer-sbx-u-exited"),
            "已经停着的容器不用再 stop: {logged}"
        );
        assert!(
            store.last_used("pointer-sbx-u-stale").is_some(),
            "stop 不能删落盘记录（否则恢复后就判不出空闲了）"
        );
    }

    /// 磁盘压力测试的假 docker：`ps` 固定返回给定容器表，`rm -f` 记账。
    #[cfg(unix)]
    fn disk_pressure_program(
        dir: &std::path::Path,
        calls: &std::path::Path,
        ps_table: &str,
    ) -> std::path::PathBuf {
        fake_docker_program(
            dir,
            &format!(
                "echo \"$@\" >> '{calls}'\n\
                 if [ \"$1\" = ps ]; then printf '{ps_table}'; exit 0; fi\n\
                 if [ \"$1\" = inspect ]; then printf 'false\\n'; exit 0; fi\n\
                 exit 0",
                calls = calls.display(),
                ps_table = ps_table
            ),
        )
    }

    /// 测试 5：磁盘 89%（未到高压线）→ 一个容器都不删。
    #[cfg(unix)]
    #[test]
    fn disk_below_high_water_deletes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let program = disk_pressure_program(
            dir.path(),
            &calls,
            "pointer-sbx-disk-old\\texited\\npointer-sbx-disk-live\\trunning\\n",
        );

        let mut pressure = DiskPressure::default();
        for _ in 0..3 {
            sweep_idle_docker_with(
                program.to_str().unwrap(),
                &store,
                &sweep_tuning(),
                &mut pressure,
                || Some(89),
            );
        }

        let logged = logged_calls(&calls);
        assert!(
            !logged.contains("rm -f"),
            "没到高压线不许删容器: {logged}"
        );
        assert_eq!(pressure.consecutive_high, 0, "低于阈值要清零计数");
    }

    /// 测试 6：91% 但采样不足 3 次 → 不删。
    #[cfg(unix)]
    #[test]
    fn disk_high_water_needs_consecutive_samples() {
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let program =
            disk_pressure_program(dir.path(), &calls, "pointer-sbx-disk-old\\texited\\n");

        let mut pressure = DiskPressure::default();
        for _ in 0..2 {
            sweep_idle_docker_with(
                program.to_str().unwrap(),
                &store,
                &sweep_tuning(),
                &mut pressure,
                || Some(91),
            );
        }
        assert!(
            !logged_calls(&calls).contains("rm -f"),
            "连续 2 次超线还不够，不能删"
        );
        assert_eq!(pressure.consecutive_high, 2);

        // 第三次才动手。
        sweep_idle_docker_with(
            program.to_str().unwrap(),
            &store,
            &sweep_tuning(),
            &mut pressure,
            || Some(91),
        );
        assert!(
            logged_calls(&calls).contains("rm -f pointer-sbx-disk-old"),
            "连续 3 次超线要开始删已停止的容器"
        );
    }

    /// 测试 7：连续 3 次超线 → 从最久未用开始删，删到**回收目标（70%）以下**才停手。
    ///
    /// 95% 触发；删第一个后 82%（仍高于 70%）→ 继续删；删第二个后 68% → 停手，
    /// 第三个候选不删。滞回就靠这个：在 89% 停手的话下一轮采样又会超线，
    /// 清理会被反复触发、容器被反复删。
    #[cfg(unix)]
    #[test]
    fn disk_pressure_reclaims_until_reclaim_target() {
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let program = disk_pressure_program(
            dir.path(),
            &calls,
            "pointer-sbx-disk-old\\texited\\npointer-sbx-disk-mid\\texited\\n\
             pointer-sbx-disk-new\\texited\\npointer-sbx-disk-live\\trunning\\n",
        );
        let now = crate::env::sandbox_last_used::now_unix();
        store.touch_at("pointer-sbx-disk-old", now.saturating_sub(7200));
        store.touch_at("pointer-sbx-disk-mid", now.saturating_sub(3600));
        store.touch_at("pointer-sbx-disk-new", now.saturating_sub(600));
        store.touch_at("pointer-sbx-disk-live", now.saturating_sub(60));

        // 三次 95% 触发；删完第一个 82%，删完第二个 68% → 停手（第三个不删）。
        let mut readings = vec![95u8, 95, 95, 82, 68].into_iter();
        let mut pressure = DiskPressure::default();
        let mut line = String::new();
        for _ in 0..3 {
            line = sweep_idle_docker_with(
                program.to_str().unwrap(),
                &store,
                &sweep_tuning(),
                &mut pressure,
                || readings.next(),
            );
        }

        let logged = logged_calls(&calls);
        assert!(
            logged.contains("rm -f pointer-sbx-disk-old"),
            "最久未用的先删: {logged}"
        );
        assert!(
            logged.contains("rm -f pointer-sbx-disk-mid"),
            "82% 还高于 70%，要继续删: {logged}"
        );
        assert!(
            !logged.contains("rm -f pointer-sbx-disk-new"),
            "到 68%（< 70%）必须停手: {logged}"
        );
        assert!(
            !logged.contains("rm -f pointer-sbx-disk-live"),
            "运行中的容器永远不进删除候选: {logged}"
        );
        assert!(line.contains("reclaimed=2"), "汇总行要报删了几个: {line}");
        assert!(line.contains("target=70%"), "{line}");
        assert!(line.contains("disk_after=68%"), "{line}");
        assert_eq!(pressure.consecutive_high, 0, "清理完要重新计数");
    }

    /// 汇总行：字段齐全、单行、`key=value`。
    #[test]
    fn sweep_summary_line_has_all_fields() {
        let stats = SweepStats {
            scanned: 3,
            stopped: 1,
            pin: 1,
            turn: 0,
            console: 1,
            idle: 0,
            ..Default::default()
        };
        let line = sweep_summary_line(&stats, Some(42), 0, &sweep_tuning(), None);
        assert_eq!(
            line,
            "sandbox sweep: scanned=3 stopped=1 kept=2 skipped=[pin=1 console=1] disk=42% pressure=0/3"
        );
        assert!(!line.contains('\n'), "必须单行可 grep");
    }

    /// 强制 stop 计进 `stopped`（`forced` 是它的子集），**不进** `skipped`：
    /// 汇总行因此既不重复计数，`scanned = stopped + kept` 也仍然自洽。
    #[test]
    fn forced_stop_is_counted_in_stopped_not_skipped() {
        let mut stats = SweepStats::default();
        stats.note_scanned();
        stats.note_stopped();
        stats.note_forced();
        let line = sweep_summary_line(&stats, Some(42), 0, &sweep_tuning(), None);
        assert!(
            line.contains("stopped=1 forced=1 kept=0 skipped=[]"),
            "强制段紧跟 stopped，且 skipped 不重复计数: {line}"
        );
        assert_eq!(stats.scanned, stats.stopped + stats.kept());

        // 没有强制 stop 时不出现 forced=。
        let plain = sweep_summary_line(&SweepStats::default(), Some(42), 0, &sweep_tuning(), None);
        assert!(!plain.contains("forced="), "N=0 不出现该字段: {plain}");
    }

    /// 端到端：pin 住 + 空闲 25 小时 → 真的发 `docker stop`，汇总行报 `forced=1`。
    #[cfg(unix)]
    #[test]
    fn forced_stop_stops_pinned_container_and_reports_forced_count() {
        let conv = "conv-sweep-force-e2e";
        let cache_id = "u:sweep-force-e2e";
        let container = "pointer-sbx-sweep-force-e2e";
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let program = fake_docker_program(
            dir.path(),
            &format!(
                "echo \"$@\" >> '{calls}'\n\
                 if [ \"$1\" = ps ]; then exit 0; fi\n\
                 if [ \"$1\" = inspect ]; then printf 'true\\n'; exit 0; fi\n\
                 exit 0",
                calls = calls.display()
            ),
        );
        remember_binding(conv, cache_id);
        store.touch_at(
            container,
            crate::env::sandbox_last_used::now_unix().saturating_sub(25 * 3600),
        );
        set_pinned(conv, true);
        put_cached(cache_id, container);

        let mut pressure = DiskPressure::default();
        let line = sweep_idle_docker_with(
            program.to_str().unwrap(),
            &store,
            &sweep_tuning(),
            &mut pressure,
            || None,
        );
        set_pinned(conv, false);

        let logged = logged_calls(&calls);
        assert!(
            logged.contains(&format!("stop -t 10 {container}")),
            "超过强制线必须真的 stop: {logged}"
        );
        assert!(
            !logged.contains("rm -f"),
            "强制线只管 stop，不许删容器: {logged}"
        );
        assert!(line.contains("forced=1"), "汇总行要报强制次数: {line}");
        assert!(line.contains("stopped=1"), "{line}");
        assert!(
            store.last_used(container).is_some(),
            "强制 stop 也不动落盘时间戳"
        );
        assert!(
            docker_cache()
                .lock()
                .map(|map| map.contains_key(cache_id))
                .unwrap_or(false),
            "缓存条目保留（下次 acquire 走 docker start）"
        );
        drop_cached(cache_id);
    }

    /// 读不到磁盘使用率也照打一行，`disk=?`。
    #[test]
    fn sweep_summary_line_without_disk_usage() {
        let stats = SweepStats::default();
        let line = sweep_summary_line(&stats, None, 0, &sweep_tuning(), None);
        assert_eq!(
            line,
            "sandbox sweep: scanned=0 stopped=0 kept=0 skipped=[] disk=? pressure=0/3"
        );
    }

    /// 未达触发条件也照常打：`pressure=2/3` 这种中间态要能看见。
    #[test]
    fn sweep_summary_line_reports_pressure_below_trigger() {
        let stats = SweepStats::default();
        let line = sweep_summary_line(&stats, Some(91), 2, &sweep_tuning(), None);
        assert!(line.contains("pressure=2/3"), "{line}");
        assert!(line.contains("disk=91%"), "{line}");
    }

    /// 清理真的发生时追加 `reclaimed` / `target` / `disk_after`；一个没删就不追加。
    #[test]
    fn sweep_summary_line_appends_reclaim_segment() {
        let stats = SweepStats {
            scanned: 2,
            stopped: 0,
            idle: 2,
            ..Default::default()
        };
        let line = sweep_summary_line(
            &stats,
            Some(95),
            3,
            &sweep_tuning(),
            Some(ReclaimOutcome {
                reclaimed: 2,
                disk_after: Some(68),
            }),
        );
        assert!(line.starts_with("sandbox sweep: "), "{line}");
        assert!(
            line.ends_with("reclaimed=2 target=70% disk_after=68%"),
            "{line}"
        );

        let untouched = sweep_summary_line(
            &stats,
            Some(95),
            3,
            &sweep_tuning(),
            Some(ReclaimOutcome {
                reclaimed: 0,
                disk_after: None,
            }),
        );
        assert!(
            !untouched.contains("reclaimed="),
            "没删容器就不追加清理段: {untouched}"
        );
    }

    /// 计数自洽：`scanned = stopped + kept`，`kept` 按四个原因分桶。
    #[test]
    fn sweep_stats_accounting_is_consistent() {
        let mut stats = SweepStats::default();
        stats.note_scanned();
        stats.note_stopped();
        stats.note_scanned();
        stats.note_kept(KeepReason::Pin);
        stats.note_scanned();
        stats.note_kept(KeepReason::Console);
        stats.note_scanned();
        stats.note_kept(KeepReason::Idle);
        assert_eq!(stats.scanned, 4);
        assert_eq!(stats.stopped, 1);
        assert_eq!(stats.kept(), 3);
        assert_eq!(stats.skipped(), "[pin=1 console=1 idle=1]");
    }

    /// 每轮 sweep 一行汇总：无动作、读不到磁盘也要打（`disk=?` / `pressure=0/3`）。
    ///
    /// 这里只断言**格式**：`scanned` 会读到并行测试留在全局缓存里的条目，具体数字
    /// 不稳定（数字自洽由 `sweep_summary_line_has_all_fields` 等纯函数用例保证）。
    #[cfg(unix)]
    #[test]
    fn sweep_emits_one_summary_line_per_run() {
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let program = disk_pressure_program(dir.path(), &calls, "");
        let mut pressure = DiskPressure::default();

        let line = sweep_idle_docker_with(
            program.to_str().unwrap(),
            &store,
            &sweep_tuning(),
            &mut pressure,
            || None,
        );

        assert!(line.starts_with("sandbox sweep: "), "{line}");
        assert!(!line.contains('\n'), "汇总必须是单行: {line}");
        for key in [
            "scanned=",
            "stopped=",
            "kept=",
            "skipped=[",
            "disk=?",
            "pressure=0/3",
        ] {
            assert!(line.contains(key), "缺字段 {key}: {line}");
        }
        assert!(line.contains(']'), "skipped 要有方括号: {line}");
    }

    /// 测试 8：只有运行中的容器时，磁盘再高也一个都不删。
    #[cfg(unix)]
    #[test]
    fn disk_pressure_never_reclaims_running_container() {
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let program =
            disk_pressure_program(dir.path(), &calls, "pointer-sbx-disk-live\\trunning\\n");

        let mut pressure = DiskPressure::default();
        for _ in 0..3 {
            sweep_idle_docker_with(
                program.to_str().unwrap(),
                &store,
                &sweep_tuning(),
                &mut pressure,
                || Some(99),
            );
        }

        assert!(
            !logged_calls(&calls).contains("rm -f"),
            "运行中的容器永远不能删: {}",
            logged_calls(&calls)
        );
    }

    /// 测试 9：读不到磁盘用量（statvfs 失败）→ 不删任何容器，只告警。
    #[cfg(unix)]
    #[test]
    fn disk_usage_failure_deletes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = sweep_test_store(dir.path());
        let calls = dir.path().join("calls");
        let program =
            disk_pressure_program(dir.path(), &calls, "pointer-sbx-disk-old\\texited\\n");

        let mut pressure = DiskPressure::default();
        for _ in 0..5 {
            sweep_idle_docker_with(
                program.to_str().unwrap(),
                &store,
                &sweep_tuning(),
                &mut pressure,
                || None,
            );
        }

        assert!(
            !logged_calls(&calls).contains("rm -f"),
            "磁盘读数失败时保守处理：不删任何容器: {}",
            logged_calls(&calls)
        );
        assert_eq!(pressure.consecutive_high, 0);
    }

    #[test]
    fn release_retains_user_env_when_other_conversation_bound() {
        let cache_id = "u:shared-cache";
        let a = "conv-shared-a";
        let b = "conv-shared-b";
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                cache_id.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                        "pointer-sbx-shared",
                    )),
                    Instant::now(),
                ),
            );
        }
        remember_binding(a, cache_id);
        remember_binding(b, cache_id);
        release(a);
        assert!(
            env_for_conversation_peek(b).is_some(),
            "同用户另一会话仍应复用 Environment"
        );
        release(b);
        assert!(env_for_conversation_peek(b).is_none());
    }

    #[test]
    fn release_drops_docker_cache_entry() {
        // 回归：release 只清 envd 缓存时，删会话后容器会一直跑到空闲淘汰。
        let id = "conv-release-docker";
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                id.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                        "pointer-sbx-release",
                    )),
                    Instant::now(),
                ),
            );
        }
        remember_binding(id, id);
        assert!(env_for_conversation_peek(id).is_some());

        release(id);

        assert!(
            env_for_conversation_peek(id).is_none(),
            "release 必须同时清掉 docker 缓存"
        );
    }

    /// 匿名会话的容器是会话级：删会话就该销毁。
    #[test]
    fn delete_anonymous_conversation_destroys_container() {
        let conv = "conv-delete-anon";
        let cache_id = "c:conv-delete-anon:docker:desktop:pointer-sandbox-desktop:latest";
        let container = "pointer-sbx-delete-anon";
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                cache_id.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container)),
                    Instant::now(),
                ),
            );
        }
        remember_binding(conv, cache_id);
        assert!(env_for_conversation_peek(conv).is_some());

        release_for_deleted_conversation(conv);

        assert!(
            !docker_cache()
                .lock()
                .map(|map| map.contains_key(cache_id))
                .unwrap_or(false),
            "匿名会话的容器只服务这一个会话，删除即销毁"
        );
        assert!(env_for_conversation_peek(conv).is_none());
        assert!(binding_for(conv).is_none());
    }

    /// 登录用户的容器是用户级：删会话只摘绑定，容器留给其他 / 后续会话。
    #[test]
    fn delete_user_conversation_keeps_container() {
        let conv = "conv-delete-user";
        let cache_id = "u:delete-user:docker:desktop:pointer-sandbox-desktop:latest";
        let container = "pointer-sbx-delete-user";
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                cache_id.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container)),
                    Instant::now(),
                ),
            );
        }
        remember_binding(conv, cache_id);
        set_pinned(conv, true);

        release_for_deleted_conversation(conv);

        assert!(
            docker_cache()
                .lock()
                .map(|map| map.contains_key(cache_id))
                .unwrap_or(false),
            "登录用户的容器要留给该用户的其他 / 后续会话，不能销毁"
        );
        assert!(binding_for(conv).is_none(), "这一条绑定要摘掉");
        assert!(!is_pinned(conv), "接管页的 pin 要清掉");
    }

    /// 登录用户多个会话删一个：其余会话仍能取到同一台容器。
    #[test]
    fn delete_one_of_user_conversations_keeps_container_for_the_rest() {
        let a = "conv-multi-a";
        let b = "conv-multi-b";
        let cache_id = "u:multi:docker:desktop:pointer-sandbox-desktop:latest";
        let container = "pointer-sbx-multi";
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                cache_id.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container)),
                    Instant::now(),
                ),
            );
        }
        remember_binding(a, cache_id);
        remember_binding(b, cache_id);

        release_for_deleted_conversation(a);

        let still_cached = docker_cache().lock().ok().and_then(|map| {
            map.get(cache_id)
                .map(|(env, _)| env.container_name().to_string())
        });
        assert_eq!(still_cached.as_deref(), Some(container));
        assert!(
            env_for_conversation_peek(b).is_some(),
            "同用户另一个会话仍要取到同一台容器"
        );
    }

    /// 重建标记：首次创建不弹，重建弹一次，取用即清除。
    #[test]
    fn rebuilt_flag_fires_once_for_rebuild_only() {
        let fresh = "conv-rebuilt-fresh";
        assert!(
            !take_rebuilt_flag(fresh),
            "首次创建不能弹「环境已重建」"
        );

        let rebuilt = "conv-rebuilt-once";
        note_rebuilt(rebuilt);
        assert!(take_rebuilt_flag(rebuilt), "重建要提示一次");
        assert!(
            !take_rebuilt_flag(rebuilt),
            "取用即清除：一个回合只弹一次"
        );
    }

    /// 缓存里有、但容器已经停了被剔除 → **不**打重建标记：容器与容器层都还在，
    /// 下次 acquire 走 `docker start` 恢复，用户不该看到「运行环境已重建」。
    #[test]
    fn stopped_container_does_not_mark_rebuild() {
        let conv = "conv-stopped-marks-rebuilt";
        let cache_id = "u:stopped-marks:docker:desktop:pointer-sandbox-desktop:latest";
        let container = "pointer-sbx-stopped-marks";
        let env = Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container));
        crate::env::docker::set_fake_container_running(container, false);
        remember_binding(conv, cache_id);
        let mut map: HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)> = HashMap::new();
        map.insert(cache_id.to_string(), (env, Instant::now()));
        let _ = take_rebuilt_flag(conv);

        assert!(cached_docker_alive(&mut map, cache_id).is_none());
        assert!(!map.contains_key(cache_id), "停止的容器要从缓存里剔除");
        assert!(
            !take_rebuilt_flag(conv),
            "容器只是停了（可 docker start 恢复），不该提示「运行环境已重建」"
        );
        crate::env::docker::set_fake_container_running(container, true);
    }

    /// 摘绑定要幂等：重复调用不报错，也绝不碰容器。
    #[test]
    fn detach_conversation_is_idempotent() {
        let conv = "conv-detach-idempotent";
        let cache_id = "u:detach-idempotent:docker:desktop:pointer-sandbox-desktop:latest";
        let container = "pointer-sbx-detach-idempotent";
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                cache_id.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container)),
                    Instant::now(),
                ),
            );
        }
        remember_binding(conv, cache_id);
        set_pinned(conv, true);

        detach_conversation(conv);
        detach_conversation(conv);
        detach_conversation("   ");

        assert!(binding_for(conv).is_none());
        assert!(!is_pinned(conv));
        assert!(
            docker_cache()
                .lock()
                .map(|map| map.contains_key(cache_id))
                .unwrap_or(false),
            "摘绑定不能销毁容器"
        );
        assert!(
            env_for_conversation_peek(conv).is_none(),
            "绑定摘掉后这个会话不该再看到容器"
        );
    }

    #[test]
    fn peek_finds_local_env_without_touching_activity() {
        // 回归：peek 只查沙箱缓存时，「该会话有没有环境」对 local 会话永远答 None，
        // 面板就把宿主环境的会话当成「没有桌面」。
        let dir = tempfile::tempdir().unwrap();
        remember_local_for_test("conv-local-peek", dir.path());

        let env = env_for_conversation_peek("conv-local-peek").expect("local 会话必须 peek 得到");
        assert_eq!(env.kind(), crate::env::EnvKind::Local);
        let expected = dir.path().canonicalize().expect("workspace");
        assert_eq!(env.workspace_root(), expected.as_path());

        release("conv-local-peek");
        assert!(
            env_for_conversation_peek("conv-local-peek").is_none(),
            "release 必须摘掉 local 缓存"
        );
    }

    #[test]
    fn peek_does_not_refresh_last_used() {
        // 面板轮询不能算活跃：否则 30 分钟空闲回收永远不触发。
        let id = "conv-peek-no-touch";
        let stale = Instant::now() - std::time::Duration::from_secs(5);
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                id.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                        "pointer-sbx-peek",
                    )),
                    stale,
                ),
            );
        }
        remember_binding(id, id);

        let _ = env_for_conversation_peek(id);
        let after_peek = docker_cache()
            .lock()
            .ok()
            .and_then(|map| map.get(id).map(|(_, last_used)| *last_used))
            .expect("peek 不该摘掉条目");
        assert_eq!(after_peek, stale, "peek 不能刷新 last_used");

        let _ = env_for_conversation(id);
        let after_get = docker_cache()
            .lock()
            .ok()
            .and_then(|map| map.get(id).map(|(_, last_used)| *last_used))
            .expect("普通查询不该摘掉条目");
        assert!(after_get > stale, "普通查询要刷新 last_used");

        if let Ok(mut map) = docker_cache().lock() {
            map.remove(id);
        }
    }

    #[test]
    fn env_lookup_covers_both_backends() {
        // 回归：docker 后端上线后，工具线程重放必须也能查到它，
        // 否则 effective_env() 会退到 DeniedEnv，工具报"执行环境未绑定"。
        let conv = "conv-docker-lookup";
        // 不真的起容器：塞一个 fake 实例进 docker 缓存，只验证查找链路。
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                conv.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                        "pointer-sbx-docker-lookup",
                    )),
                    Instant::now(),
                ),
            );
        }
        remember_binding(conv, conv);

        let found = env_for_conversation(conv).expect("docker 缓存里的会话必须查得到");
        assert!(
            found.capabilities().desktop,
            "fake 是 container 档，应当带桌面"
        );
        assert!(
            env_for_conversation("conv-not-registered").is_none(),
            "没注册过的会话不该查到环境"
        );

        // 清理：直接摘缓存条目，fake 实例不连真实容器。
        if let Ok(mut map) = docker_cache().lock() {
            map.remove(conv);
        }
    }

    /// 容器被 stop 之后不能继续复用：缓存条目要摘掉（acquire 会先尝试 `docker start`）。
    #[test]
    fn cached_docker_alive_drops_stopped_container() {
        let id = "conv-docker-stopped-alive";
        let container = "pointer-sbx-stopped-alive";
        let env = Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container));
        // fake 默认登记为在跑，这里模拟 `docker stop` / OOM。
        crate::env::docker::set_fake_container_running(container, false);
        let mut map: HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)> =
            HashMap::new();
        map.insert(id.to_string(), (env, Instant::now()));

        assert!(
            cached_docker_alive(&mut map, id).is_none(),
            "停止的容器不能当可用环境"
        );
        assert!(!map.contains_key(id), "停止的容器必须从缓存里剔除");
    }

    /// 自愈用：`invalidate` 摘掉缓存条目，但**不打**「运行环境已重建」标记。
    ///
    /// 自愈是内部动作（重建由 `self_heal::rebuild_env` 自己完成），用户不该看到
    /// 提示；只有「回合开始发现容器已死」这类可见异常才提示。
    #[test]
    fn invalidate_drops_cached_sandbox_without_rebuild_notice() {
        let conv = "conv-invalidate-self-heal";
        let container = "pointer-sbx-invalidate-self-heal";
        crate::env::docker::set_fake_container_running(container, true);
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(
                conv.to_string(),
                (
                    Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container)),
                    Instant::now(),
                ),
            );
        }
        remember_binding(conv, conv);
        // 只断言本次 invalidate 的标记，先清掉可能残留的。
        let _ = take_rebuilt_flag(conv);

        invalidate(conv);

        assert!(
            env_for_conversation_peek(conv).is_none(),
            "invalidate 必须摘掉缓存条目，下一次 acquire 才会重建"
        );
        assert!(
            !take_rebuilt_flag(conv),
            "自愈内部的重建不许弹「运行环境已重建」"
        );
        assert!(
            crate::env::docker::DockerEnv::fake_for_tests(container).is_alive_cheap(),
            "invalidate 只剔缓存，不销毁容器"
        );
        crate::env::docker::set_fake_container_running(container, true);
    }

    /// 非自愈路径：容器**停了**被剔除时**不**打重建标记——停是可恢复状态，
    /// 下一次 acquire 会 `docker start` 恢复，用户不该看到「运行环境已重建」。
    /// 真的重建（容器被删 / 规格变了）由 `CreateOutcome::Rebuilt` 打标。
    #[test]
    fn stopped_container_drop_does_not_flag_rebuild() {
        let conv = "conv-visible-rebuild-flag";
        let container = "pointer-sbx-visible-rebuild";
        // 先建替身（它会把自己登记成「在跑」），再模拟 `docker stop` / OOM。
        let env = Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container));
        crate::env::docker::set_fake_container_running(container, false);
        let mut map: HashMap<String, (Arc<crate::env::docker::DockerEnv>, Instant)> =
            HashMap::new();
        map.insert(conv.to_string(), (env, Instant::now()));
        remember_binding(conv, conv);
        let _ = take_rebuilt_flag(conv);

        assert!(cached_docker_alive(&mut map, conv).is_none());

        assert!(
            !take_rebuilt_flag(conv),
            "容器只是停了（可恢复），不该提示「运行环境已重建」"
        );
        crate::env::docker::set_fake_container_running(container, true);
    }

    /// 自愈内部的重建（deferred）先暂存：重放成功 → 丢弃（用户无感）。
    #[test]
    fn deferred_rebuild_is_silent_when_discarded() {
        let conv = "conv-deferred-rebuild-discard";
        let _ = take_rebuilt_flag(conv);

        with_deferred_rebuild(|| note_rebuilt(conv));
        assert!(
            !take_rebuilt_flag(conv),
            "暂存期间不能直接打标（否则用户会看到一条还没定夺的提示）"
        );

        discard_pending_rebuilds();
        assert!(
            !take_rebuilt_flag(conv),
            "重放成功覆盖了这次失败：重建对用户不可见"
        );

        // 退出 deferred 后恢复正常打标（标记不能一直是「关」的）。
        note_rebuilt(conv);
        assert!(take_rebuilt_flag(conv));
    }

    /// 自愈内部的重建（deferred）没有被重放覆盖 → 提示必须落到用户面前。
    #[test]
    fn deferred_rebuild_surfaces_when_not_covered() {
        let conv = "conv-deferred-rebuild-surface";
        let _ = take_rebuilt_flag(conv);

        with_deferred_rebuild(|| note_rebuilt(conv));
        surface_pending_rebuilds();

        assert!(
            take_rebuilt_flag(conv),
            "没重放 / 重放失败时用户得知道环境被重置过"
        );
        assert!(
            !take_rebuilt_flag(conv),
            "取用即清除：一个回合只弹一次"
        );
    }

    /// 工具层取环境：容器停了返回 None（调用方走 acquire 重建），不把死环境递出去。
    #[test]
    fn env_for_conversation_skips_stopped_container() {
        let conv = "conv-docker-stopped-lookup";
        let container = "pointer-sbx-stopped-lookup";
        let env = Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container));
        crate::env::docker::set_fake_container_running(container, false);
        if let Ok(mut map) = docker_cache().lock() {
            map.insert(conv.to_string(), (env, Instant::now()));
        }
        remember_binding(conv, conv);

        assert!(
            env_for_conversation(conv).is_none(),
            "停止的容器不能当可用环境返回"
        );
        assert!(
            !docker_cache()
                .lock()
                .map(|map| map.contains_key(conv))
                .unwrap_or(false),
            "查询顺手剔除缓存，避免反复打向死容器"
        );
    }

    /// 回合快照：容器停了就不复用（否则整回合都打在死容器上）。
    #[test]
    fn turn_snapshot_skips_stopped_container() {
        let conv = "conv-snapshot-stopped";
        let container = "pointer-sbx-snapshot-stopped";
        let inner = Arc::new(crate::env::docker::DockerEnv::fake_for_tests(container))
            as Arc<dyn Environment>;
        let session = SessionEnv::wrap("snapshot-user", conv, inner).expect("session");
        remember_local(conv, session.clone());

        crate::env::docker::set_fake_container_running(container, false);
        assert!(
            !snapshot_reusable(&session, Tier::Desktop, conv),
            "容器停了不能复用回合快照"
        );

        crate::env::docker::set_fake_container_running(container, true);
        assert!(
            snapshot_reusable(&session, Tier::Desktop, conv),
            "容器在跑时快照照常复用"
        );

        if let Ok(mut map) = local_cache().lock() {
            map.remove(conv);
        }
    }

    // --- local 档位也要显式绑定：admin 走宿主 + 普通用户走沙箱并存 ---
    /// 沙箱档位的部署配置（desktop + docker），`[auth] admins` 里有 `admin`。
    fn sandbox_deployment_cfg() -> ProviderConfig {
        ProviderConfig {
            tier: Some(Tier::Desktop),
            backend: Some(Backend::Docker),
            admin_tier: Default::default(),
            sandbox_url: None,
            volume_host_path: None,
            template: None,
            admins: vec!["admin".into()],
            accounts: Default::default(),
            tier_backends: Default::default(),
            platform: true,
        }
    }

    #[test]
    fn container_spec_refuses_host_workspace() {
        let cfg = sandbox_deployment_cfg();
        let _app_lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let host = tempfile::tempdir().unwrap();
        let refused = docker_spec_for(
            &cfg,
            "conv-refuse-host",
            "alice",
            Some(host.path()),
            Tier::Desktop,
        );
        let Err(err) = refused else {
            panic!("宿主目录不能进入容器");
        };
        assert!(err.to_string().contains("沙箱工作区只能选择"), "{err}");

        let spec = docker_spec_for(
            &cfg,
            "conv-guest-ws",
            "alice",
            Some(Path::new("/home/pointer/.pointer/workspaces/proj")),
            Tier::Desktop,
        )
        .expect("容器内目录可以作为工作区");
        assert_eq!(
            spec.workdir,
            PathBuf::from("/home/pointer/.pointer/workspaces/proj")
        );
        assert!(
            spec.mounts.iter().all(|mount| mount.host != host.path()),
            "宿主目录不应出现在挂载表里"
        );
    }

    #[test]
    fn admin_on_sandbox_deployment_binds_local_env() {
        // 部署是 desktop（非 local 档位），admin 命中名单 → 解析成 local 档位。
        let cfg = sandbox_deployment_cfg();
        let dir = tempfile::tempdir().unwrap();
        let resolved = resolve_session_env(&cfg, "conv-admin-bind", "admin", Some(dir.path()))
            .expect("admin 解析不能报错");
        assert!(resolved.is_none(), "admin 是 local 档位，不该建沙箱");

        let _app_lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let (guard, workspace) = bind_resolved_env(
            "conv-admin-bind",
            resolved,
            dir.path().to_path_buf(),
            "admin",
        )
        .expect("bind");
        let guard = guard.expect("local 档位也必须绑定 LocalEnv");
        let selected = dir
            .path()
            .canonicalize()
            .unwrap_or_else(|_| dir.path().to_path_buf());
        let bound = PathBuf::from(&workspace);
        let bound = bound.canonicalize().unwrap_or(bound);
        assert_eq!(
            bound, selected,
            "用户选中的目录就是这次会话的工作区: {workspace}"
        );

        let env = current_env().expect("绑定后必须能读到环境");
        assert_eq!(env.kind(), crate::env::EnvKind::Local);
        assert_eq!(env.workspace_root().to_string_lossy(), workspace);
        assert!(!env.path_map().is_host_passthrough());

        // 回归：以前工具线程拿到的是 DeniedEnv，这里报「工作区目录无效或不存在」。
        let ctx = crate::session_ctx::SessionCtx::new(
            env.clone(),
            "admin",
            "conv-admin-bind",
            PathBuf::from(&workspace),
        );
        let cwd = crate::tools::terminal::effective_terminal_cwd(&ctx, None, &workspace)
            .expect("admin 的用户工作区必须可用");
        assert_eq!(cwd, PathBuf::from(&workspace).canonicalize().unwrap());

        drop(guard);
        release("conv-admin-bind");
    }

    #[test]
    fn non_admin_on_sandbox_deployment_stays_in_sandbox() {
        // 同一份配置下普通用户仍是沙箱档位——local 绑定不能把沙箱用户带回宿主。
        // 真正建容器由 `tests/desktop_tier_it.rs` 覆盖，这里只锁档位判定。
        let cfg = sandbox_deployment_cfg();
        let resolved = cfg.resolve(Some("alice")).expect("resolve");
        assert_eq!(resolved.tier, Tier::Desktop);
        assert_eq!(resolved.backend, Backend::Docker);
        assert!(
            cached_local("conv-alice").is_none(),
            "沙箱用户不该有 local 缓存"
        );
    }

    #[test]
    fn local_env_is_replayable_on_tool_threads() {
        // 工具线程（`spawn_blocking`）上没有 thread-local，只能按会话缓存重放。
        // 查不到就会退到 DeniedEnv——这正是 admin 宿主工具全挂的原因。
        let _app_lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let dir = tempfile::tempdir().unwrap();
        let (guard, workspace) = bind_resolved_env(
            "conv-local-replay",
            None,
            dir.path().join("not-selected"),
            "admin",
        )
        .expect("bind");
        assert!(workspace.contains("workspaces"), "{workspace}");
        drop(guard);

        let expected = PathBuf::from(&workspace).canonicalize().unwrap();
        let ws = workspace.clone();
        let cwd = std::thread::spawn(move || {
            assert!(current_env().is_none(), "新线程不该有 thread-local 绑定");
            let _g = bind_cached("conv-local-replay").expect("local 档位必须能按会话重放");
            let env = current_env().expect("重放后必须能读到环境");
            assert_eq!(
                env.kind(),
                crate::env::EnvKind::Local,
                "重放出来的必须是 LocalEnv"
            );
            let ctx = crate::session_ctx::SessionCtx::new(
                env,
                "admin",
                "conv-local-replay",
                PathBuf::from(&ws),
            );
            crate::tools::terminal::effective_terminal_cwd(&ctx, None, &ws)
        })
        .join()
        .unwrap()
        .expect("重放后 terminal 必须能定位工作区");
        assert_eq!(cwd, expected);
        release("conv-local-replay");
    }

    #[test]
    fn release_drops_local_cache_entry() {
        let _app_lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let dir = tempfile::tempdir().unwrap();
        let (_guard, _ws) = bind_resolved_env(
            "conv-local-release",
            None,
            dir.path().to_path_buf(),
            "admin",
        )
        .expect("bind");
        assert!(cached_local("conv-local-release").is_some());
        release("conv-local-release");
        assert!(
            cached_local("conv-local-release").is_none(),
            "release 必须清掉 local 缓存"
        );
    }

    // --- 桌面能力：档位是唯一事实来源，`[environment] desktop` 只作显式覆盖 ---

    #[test]
    fn remote_desktop_follows_tier_when_unset() {
        // 与 docker 后端 `DockerEnv::capabilities()` 同一套推导：不能一个说有一个说没有。
        assert!(
            remote_desktop(Tier::Desktop, None),
            "desktop 档位默认带桌面"
        );
        assert!(
            !remote_desktop(Tier::Headless, None),
            "headless 档位默认不带桌面"
        );
        assert!(!remote_desktop(Tier::Local, None));
    }

    #[test]
    fn explicit_desktop_overrides_tier_both_ways() {
        // 显式 true + headless → 覆盖为 true（并告警）
        assert!(remote_desktop(Tier::Headless, Some(true)));
        // 显式 false + container → 覆盖为 false（并告警）
        assert!(!remote_desktop(Tier::Desktop, Some(false)));
        // 与档位一致时结果不变
        assert!(remote_desktop(Tier::Desktop, Some(true)));
        assert!(!remote_desktop(Tier::Headless, Some(false)));
    }

    #[test]
    fn envd_capabilities_follow_tier_derived_desktop() {
        // envd 侧的 `capabilities().desktop` 只取决于 `RemoteSpec.desktop`；
        // 后者现在由档位推导，因此 desktop 档的 envd 沙箱同样报"有桌面"。
        let spec_for = |tier| crate::env::remote::RemoteSpec {
            desktop: remote_desktop(tier, None),
            ..Default::default()
        };
        assert!(spec_for(Tier::Desktop).desktop);
        assert!(!spec_for(Tier::Headless).desktop);
    }

    // --- 面板 / 工作区 UI 请求：按会话解析并绑定环境 ---
    //
    // 回归：这些请求不是对话回合，线程上没有 thread-local 绑定。以前面板内部各自调
    // `effective_env()`，沙箱档位部署下取到 `DeniedEnv`——连解析成 local 档位的
    // admin 都报「执行环境未绑定」，工作区 / Git 面板全挂。

    /// 面板请求的沙箱替身：只验证「绑的是哪一个环境」，不连真实容器。
    fn fake_sandbox_env() -> Arc<dyn Environment> {
        Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
            "pointer-sbx-panel-request",
        ))
    }

    /// 在 `dir` 里初始化一个 git 仓库并放一个未跟踪文件（面板要能看到它）。
    fn init_repo_with_untracked(dir: &Path) {
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("git 必须可用");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init"]);
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
    }

    #[test]
    fn admin_panel_request_on_sandbox_deployment_binds_local_env() {
        // 面板要真跑列目录与 git status（LocalEnv 直连宿主）；Windows 上环境差异大，
        // 跳过并打印原因。
        if crate::env::skip_test_without_posix_shell(
            "admin_panel_request_on_sandbox_deployment_binds_local_env",
        ) {
            return;
        }
        // provider = desktop（非 local 档位）+ admin 身份 + 工作区路径：
        // 面板必须拿到 LocalEnv，列目录与 git status 都要成功。
        let cfg = sandbox_deployment_cfg();
        let _app_lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let dir = tempfile::tempdir().unwrap();
        let conv = "conv-panel-admin";

        let acquire = |cfg: &ProviderConfig, conv: &str, user: &str, root: &Path| {
            resolve_session_env(cfg, conv, user, Some(root))
        };
        let bound =
            bind_workspace_request_inner(&cfg, Some(conv), Some("admin"), dir.path(), &acquire)
                .expect("admin 的面板请求不能报错");

        assert_eq!(bound.env().kind(), crate::env::EnvKind::Local);
        let workspace = bound.env().workspace_root().to_path_buf();
        init_repo_with_untracked(&workspace);

        let entries = crate::workspace_read::list_directory(bound.env(), &workspace, None)
            .expect("admin 的面板必须能列目录");
        assert!(
            entries.iter().any(|entry| entry.path == "a.txt"),
            "{entries:?}"
        );

        let status = crate::workspace_read::git_status(bound.env(), &workspace)
            .expect("admin 的面板必须能跑 git status");
        assert_eq!(status.len(), 1, "{status:?}");
        assert_eq!(status[0].path, "a.txt");

        drop(bound);
        release(conv);
    }

    #[test]
    fn normal_user_panel_request_binds_session_sandbox_env() {
        // 同一份部署配置下普通用户必须走沙箱：面板绑的是该会话的沙箱环境，
        // 工作区根是 guest 路径，而不是宿主目录。
        let cfg = sandbox_deployment_cfg();
        let dir = tempfile::tempdir().unwrap();
        let conv = "conv-panel-alice";

        let seen = std::cell::RefCell::new(Vec::new());
        let acquire = |_: &ProviderConfig, conv: &str, user: &str, _: &Path| {
            seen.borrow_mut().push((conv.to_string(), user.to_string()));
            Ok(Some(fake_sandbox_env()))
        };
        let bound =
            bind_workspace_request_inner(&cfg, Some(conv), Some("alice"), dir.path(), &acquire)
                .expect("普通用户的面板请求要拿到沙箱环境");

        assert_eq!(
            seen.borrow().as_slice(),
            &[(conv.to_string(), "alice".to_string())],
            "必须按会话 + 身份解析沙箱"
        );
        assert_ne!(
            bound.env().kind(),
            crate::env::EnvKind::Local,
            "普通用户不能绑到宿主"
        );
        assert_eq!(
            bound.env().workspace_root(),
            Path::new(crate::workspace_resolve::SANDBOX_WORKSPACES_ROOT)
        );

        drop(bound);
        release(conv);
    }

    #[test]
    fn panel_request_reuses_cached_conversation_env() {
        // 会话已经跑过回合（环境已缓存）→ 面板直接复用，不重复解析 / 不抢建沙箱。
        let cfg = sandbox_deployment_cfg();
        let dir = tempfile::tempdir().unwrap();
        let conv = "conv-panel-cached";
        remember_local_for_test(conv, dir.path());

        let acquire = |_: &ProviderConfig,
                       _: &str,
                       _: &str,
                       _: &Path|
         -> Result<Option<Arc<dyn Environment>>> {
            panic!("缓存命中时不该再解析环境")
        };
        let bound =
            bind_workspace_request_inner(&cfg, Some(conv), Some("admin"), dir.path(), &acquire)
                .expect("缓存命中");
        assert_eq!(bound.env().kind(), crate::env::EnvKind::Local);
        let expected = dir.path().canonicalize().expect("workspace");
        assert_eq!(bound.env().workspace_root(), expected.as_path());

        drop(bound);
        release(conv);
    }

    #[test]
    fn panel_request_does_not_reuse_wrong_tier_cache() {
        let cfg = sandbox_deployment_cfg();
        let dir = tempfile::tempdir().unwrap();
        let conv = format!("conv-panel-wrong-tier-{}", std::process::id());
        remember_local_for_test(&conv, dir.path());
        let seen = std::cell::RefCell::new(0u32);
        let acquire = |_: &ProviderConfig, _: &str, _: &str, _: &Path| {
            *seen.borrow_mut() += 1;
            Ok(Some(fake_sandbox_env()))
        };
        let bound =
            bind_workspace_request_inner(&cfg, Some(&conv), Some("alice"), dir.path(), &acquire)
                .expect("普通用户不能沿用 local 缓存");
        assert_eq!(*seen.borrow(), 1, "档位不符必须重新解析");
        assert_ne!(bound.env().kind(), crate::env::EnvKind::Local);
        drop(bound);
        release(&conv);
    }

    #[test]
    fn panel_request_ignores_leaked_thread_local() {
        // admin 面板切回宿主要建该用户的 home / data 树，落在**进程级** app data 根上；
        // 同模块里凡是覆盖 app data 根的用例都拿这把锁，这里不拿就会撞上「临时根被删」，
        // `create_dir_all` 报 `File exists`。锁只串行化，不改这条用例的语义。
        let _app_lock = crate::storage::test_app_data_dir_lock();
        let cfg = sandbox_deployment_cfg();
        let dir = tempfile::tempdir().unwrap();
        let conv = format!("conv-panel-leak-{}", std::process::id());
        let leak_dir = tempfile::tempdir().unwrap();
        let leaked = crate::env::EnvironmentGuard::enter(
            SessionEnv::open_roots(
                "leaked-other",
                leak_dir.path(),
                leak_dir.path(),
                leak_dir.path(),
            )
            .unwrap(),
        );
        let acquire = |cfg: &ProviderConfig, conv: &str, user: &str, root: &Path| {
            resolve_session_env(cfg, conv, user, Some(root))
        };
        let bound =
            bind_workspace_request_inner(&cfg, Some(&conv), Some("admin"), dir.path(), &acquire)
                .expect("admin 面板要切回宿主");
        assert_eq!(bound.env().kind(), crate::env::EnvKind::Local);
        drop(bound);
        drop(leaked);
        release(&conv);
    }

    #[test]
    fn panel_request_without_conversation_fails_closed_for_admin() {
        // 没有 conversationId：即使身份是 admin、档位是 local，也不再绑整机环境。
        let cfg = sandbox_deployment_cfg();
        let dir = tempfile::tempdir().unwrap();

        let acquire = |_: &ProviderConfig,
                       _: &str,
                       _: &str,
                       _: &Path|
         -> Result<Option<Arc<dyn Environment>>> {
            panic!("没有会话 id 时不该去建沙箱")
        };
        let err = bind_workspace_request_inner(&cfg, None, Some("admin"), dir.path(), &acquire)
            .expect_err("没有会话 id 不能绑定环境");
        let msg = format!("{err:#}");
        assert!(msg.contains("缺少会话标识"), "{msg}");
        assert!(
            !msg.contains("执行环境未绑定"),
            "不能笼统报「未绑定」：{msg}"
        );
        assert!(current_env().is_none(), "失败不能留下线程绑定");
    }

    #[test]
    fn panel_request_without_conversation_or_identity_fails_closed() {
        // 身份与会话 id 都缺 → 沙箱档位下无法定位沙箱：显式报错，且文案点名缺什么，
        // 不是笼统的「执行环境未绑定」。
        let cfg = sandbox_deployment_cfg();
        let dir = tempfile::tempdir().unwrap();

        let acquire = |_: &ProviderConfig,
                       _: &str,
                       _: &str,
                       _: &Path|
         -> Result<Option<Arc<dyn Environment>>> {
            panic!("缺信息时不该去建沙箱")
        };
        let err = bind_workspace_request_inner(&cfg, None, None, dir.path(), &acquire)
            .expect_err("缺会话与身份必须报错");
        let msg = format!("{err:#}");
        assert!(msg.contains("conversationId"), "{msg}");
        assert!(msg.contains("desktop"), "要点名部署档位：{msg}");
        assert!(
            !msg.contains("执行环境未绑定"),
            "不能笼统报「未绑定」：{msg}"
        );
        assert!(current_env().is_none(), "失败不能留下线程绑定");
    }

    /// app data 不可用时，「是不是旧沙箱目录」无从判断——不能当成「不是」而
    /// 把旧目录当项目目录绑定。
    #[test]
    fn choose_workspace_reports_unavailable_app_data_instead_of_selected_host() {
        let _unavailable = crate::storage::TestAppDataUnavailable::set();
        let error = match choose_workspace(Path::new("/tmp/legacy-or-project")) {
            Ok(_) => panic!("unavailable app data must be an error, not SelectedHost"),
            Err(error) => error,
        };
        assert!(
            format!("{error:#}").contains("无法获取数据目录"),
            "unexpected error: {error:#}"
        );
    }

    /// 契约形态 `~/...` 必须先展开再判 is_dir，否则默认项目会被误判不存在并打 WARN。
    #[test]
    fn local_workspace_expands_home_contract_before_checking_dir() {
        let _app_lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let home = app.path().join("home");
        let data = home.join(".pointer");
        let default_ws = data.join("workspaces").join("default");
        std::fs::create_dir_all(&default_ws).unwrap();
        let layout = crate::user_data_paths::UserLayout {
            home,
            data,
            created_home: false,
            skills_copied: 0,
            plugins_copied: 0,
            agents_copied: 0,
        };
        let resolved =
            local_workspace(&layout, Path::new("~/.pointer/workspaces/default")).unwrap();
        assert_eq!(resolved, default_ws);
    }

    /// 按用户查环境：登记过才命中，登出清理后回到未命中（不回落宿主）。
    #[test]
    fn env_for_user_hits_only_registered_users() {
        let dir = tempfile::tempdir().unwrap();
        let uid = "env-for-user-1";
        let key = crate::user_key::user_key(uid);
        assert!(env_for_user(&key).is_none(), "没登记的用户不能命中");
        let session = remember_user_env_for_test(uid, dir.path(), dir.path(), dir.path());
        let hit = env_for_user(&key).expect("registered user env");
        assert_eq!(hit.kind(), session.kind());
        assert_eq!(hit.home_root(), session.home_root());
        forget_user_env(&key);
        assert!(env_for_user(&key).is_none(), "清理后不能命中");
    }

    /// 缓存键仍是 `sandbox_cache_id` 那一种，用户索引只是它的反向查找。
    #[test]
    fn user_binding_uses_the_same_cache_id() {
        let cache_id = sandbox_cache_id(
            "portal:fanwei1",
            "conv-1",
            crate::env::provider::Backend::Envd,
            Tier::Headless,
            "base",
        );
        assert_eq!(cache_id, "u:portal-fanwei1:envd:headless:base");
        remember_binding("conv-1", &cache_id);
        assert_eq!(
            user_binding_for("portal-fanwei1").as_deref(),
            Some(cache_id.as_str())
        );
        // 匿名会话（`c:` 前缀）不进用户索引。
        let anon = sandbox_cache_id(
            "",
            "conv-2",
            crate::env::provider::Backend::Envd,
            Tier::Headless,
            "base",
        );
        remember_binding("conv-2", &anon);
        assert!(user_binding_for("anon").is_none());
        forget_user_env("portal-fanwei1");
    }

    /// 登录预热在**容器档位**下必须真的去建容器——不是只建目录、也不是直接报错。
    ///
    /// 事故背景：`ensure_user_env` 以前在非 local 档位直接 bail，`warm()` 只打一条
    /// warn，登录预热在容器部署里等于没做。
    #[test]
    fn warm_creates_container_in_container_tier() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cfg = ProviderConfig {
            tier: Some(Tier::Headless),
            backend: Some(Backend::Docker),
            ..Default::default()
        };
        let uid = "warm-container-user";
        let key = crate::user_key::user_key(uid);
        forget_user_env(&key);
        crate::user_ctx::evict(uid);

        let calls = AtomicUsize::new(0);
        ensure_user_env_with(
            &cfg,
            uid,
            true,
            |_, _| {
                Ok(ResolvedEnv {
                    tier: Tier::Headless,
                    backend: Backend::Docker,
                })
            },
            |cfg, uid, tier| {
                calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(uid, "warm-container-user");
                assert_eq!(tier, Tier::Headless);
                assert_eq!(cfg.backend, Some(Backend::Docker));
                Ok(Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                    "pointer-sbx-u-warm-container-user",
                )) as Arc<dyn Environment>)
            },
        )
        .expect("容器档位下预热要建容器");

        assert_eq!(calls.load(Ordering::SeqCst), 1, "必须调用一次建容器");
        forget_user_env(&key);
    }

    /// local 档位预热：**不建 `users/<uid>`**，home 指向真实家目录（单机单用户）。
    ///
    /// 桌面端登录预热走这条路：启动时在真实家目录建好的三桶就是它要用的技能根，
    /// 不再另建一套 per-user 树（Windows 上那一步建链接正是崩溃点）。
    #[test]
    fn warm_in_local_tier_uses_host_home_without_user_tree() {
        let _app = crate::test_support::isolate_app_data_dir();
        let home_root = _app.dir().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home_root.join(".pointer"));
        let cfg = ProviderConfig {
            tier: Some(Tier::Local),
            ..Default::default()
        };
        let uid = crate::test_support::unique_test_user_id("warm-local-host");
        let key = crate::user_key::user_key(&uid);
        forget_user_env(&key);
        crate::user_ctx::evict(&uid);

        let env = ensure_user_env_with(
            &cfg,
            &uid,
            true,
            |_, _| {
                Ok(ResolvedEnv {
                    tier: Tier::Local,
                    backend: Backend::Host,
                })
            },
            |_, _, _| panic!("local 档位不该建容器"),
        )
        .expect("local 档位预热要成功");

        assert_eq!(env.kind(), crate::env::EnvKind::Local);
        assert_eq!(
            env.home_root(),
            home_root.canonicalize().expect("host home exists"),
            "local 档位的 home 必须是真实家目录"
        );
        let users = crate::user_data_paths::users_root().expect("users root");
        assert!(!users.join(&key).exists(), "local 档位不该建 users/<uid>");
        // 预热要登记进用户索引：首回合 / 插件装配复用同一份环境。
        assert!(
            env_for_user(&key).is_some(),
            "预热后要能按用户查回同一份环境"
        );
        forget_user_env(&key);
        crate::user_ctx::evict(&uid);
    }

    /// 容器档位预热保持原样：仍然建该用户的 per-user 树（容器要挂载的那份宿主目录）。
    #[test]
    fn warm_in_container_tier_still_builds_the_user_tree() {
        let _app = crate::test_support::isolate_app_data_dir();
        let home_root = _app.dir().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home_root.join(".pointer"));
        let cfg = ProviderConfig {
            tier: Some(Tier::Headless),
            backend: Some(Backend::Docker),
            ..Default::default()
        };
        let uid = crate::test_support::unique_test_user_id("warm-container-tree");
        let key = crate::user_key::user_key(&uid);
        forget_user_env(&key);
        crate::user_ctx::evict(&uid);

        let env = ensure_user_docker_env_with(&cfg, &uid, Tier::Headless, |_spec| {
            Ok(Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                "pointer-sbx-u-warm-container-tree",
            )))
        })
        .expect("容器档位预热要建容器");

        let users = crate::user_data_paths::users_root().expect("users root");
        let tree = users.join(&key);
        assert!(tree.join("home").is_dir(), "容器档位仍建 users/<uid>/home");
        assert!(
            tree.join("home").join(".pointer").join("workspaces").join("default").is_dir(),
            "容器档位的数据根在 home/.pointer，且默认工作区已建好"
        );
        assert_ne!(
            env.home_root(),
            crate::storage::host_home_dir()
                .expect("host home")
                .canonicalize()
                .expect("host home exists"),
            "容器档位不能落到宿主家目录"
        );
        forget_user_env(&key);
        crate::user_ctx::evict(&uid);
    }

    /// `user_host_view_env` 在 local 档位返回**宿主视图**：真实家目录 + 宿主 data，
    /// 且不建 `users/<uid>`。
    #[test]
    fn host_view_in_local_tier_is_the_host_home() {
        let _app = crate::test_support::isolate_app_data_dir();
        let home_root = _app.dir().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home_root.join(".pointer"));
        let uid = crate::test_support::unique_test_user_id("host-view-local");

        let env = user_host_view_env_with(&uid, "", true).expect("local host view");
        assert_eq!(env.kind(), crate::env::EnvKind::Local);
        assert!(
            !env.path_map().is_host_passthrough(),
            "不是整机直通：只挂宿主 home / data"
        );
        assert_eq!(
            env.home_root(),
            home_root.canonicalize().expect("host home exists")
        );
        let users = crate::user_data_paths::users_root().expect("users root");
        assert!(
            !users.join(crate::user_key::user_key(&uid)).exists(),
            "宿主视图不该顺手建 users/<uid>"
        );
    }

    /// 容器档位的宿主视图保持原样：只挂该用户的 `users/<uid>/{home,data}`。
    #[test]
    fn host_view_in_container_tier_stays_the_user_tree() {
        let _app = crate::test_support::isolate_app_data_dir();
        let home_root = _app.dir().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home_root.join(".pointer"));
        let uid = crate::test_support::unique_test_user_id("host-view-container");
        let key = crate::user_key::user_key(&uid);

        let env = user_host_view_env_with(&uid, "", false).expect("container host view");
        let expected_home = crate::user_data_paths::users_root()
            .expect("users root")
            .join(&key)
            .join("home");
        assert_eq!(
            env.home_root(),
            expected_home.canonicalize().expect("user home exists")
        );
        assert_ne!(
            env.home_root(),
            crate::storage::host_home_dir()
                .expect("host home")
                .canonicalize()
                .expect("host home exists"),
            "容器档位不能落到宿主家目录"
        );
    }

    /// 已经有 `users/<uid>` 的机器：local 档位预热**不报错、不删除**，只是忽略它。
    #[test]
    fn local_warm_ignores_existing_user_tree_without_deleting_it() {
        let _app = crate::test_support::isolate_app_data_dir();
        let home_root = _app.dir().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home_root.join(".pointer"));
        let cfg = ProviderConfig {
            tier: Some(Tier::Local),
            ..Default::default()
        };
        let uid = crate::test_support::unique_test_user_id("warm-local-legacy");
        let key = crate::user_key::user_key(&uid);
        forget_user_env(&key);
        crate::user_ctx::evict(&uid);

        let legacy = crate::user_data_paths::users_root()
            .expect("users root")
            .join(&key)
            .join("home");
        std::fs::create_dir_all(&legacy).expect("seed legacy tree");
        let marker = legacy.join("keep.txt");
        std::fs::write(&marker, b"old").expect("seed marker");

        let env = ensure_user_env_with(
            &cfg,
            &uid,
            true,
            |_, _| {
                Ok(ResolvedEnv {
                    tier: Tier::Local,
                    backend: Backend::Host,
                })
            },
            |_, _, _| panic!("local 档位不该建容器"),
        )
        .expect("旧的 per-user 树不该让预热失败");

        assert!(marker.is_file(), "旧数据只忽略，不删");
        assert_eq!(
            env.home_root(),
            home_root.canonicalize().expect("host home exists"),
            "local 档位仍用真实家目录"
        );
        forget_user_env(&key);
        crate::user_ctx::evict(&uid);
    }

    /// 非登录路径（后台循环遍历已知用户）**不建容器**：容器档位下没有现成沙箱就报错。
    ///
    /// 否则 MCP watchdog / 技能 curator 每轮都会给磁盘上每个用户拉一个 2C4G 的容器。
    #[test]
    fn ensure_user_env_does_not_create_container_for_background_users() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cfg = ProviderConfig::default();
        let uid = "bg-container-user";
        let key = crate::user_key::user_key(uid);
        forget_user_env(&key);
        crate::user_ctx::evict(uid);

        let calls = AtomicUsize::new(0);
        let error = match ensure_user_env_with(
            &cfg,
            uid,
            false,
            |_, _| {
                Ok(ResolvedEnv {
                    tier: Tier::Headless,
                    backend: Backend::Docker,
                })
            },
            |_, _, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                    "pointer-sbx-u-bg-container-user",
                )) as Arc<dyn Environment>)
            },
        ) {
            Ok(_) => panic!("没有现成沙箱时必须报错"),
            Err(error) => error,
        };
        assert_eq!(calls.load(Ordering::SeqCst), 0, "后台路径不该建容器");
        let text = format!("{error:#}");
        assert!(text.contains("还没有已创建的沙箱"), "{text}");
    }

    /// 远程 envd 档位仍按原样报错：按用户预建只支持 local / docker。
    #[test]
    fn ensure_user_env_still_refuses_remote_tier() {
        let cfg = ProviderConfig::default();
        let uid = "warm-remote-user";
        forget_user_env(&crate::user_key::user_key(uid));
        let error = match ensure_user_env_with(
            &cfg,
            uid,
            true,
            |_, _| {
                Ok(ResolvedEnv {
                    tier: Tier::Headless,
                    backend: Backend::Envd,
                })
            },
            |_, _, _| panic!("envd 档位不该走建容器路径"),
        ) {
            Ok(_) => panic!("envd 档位拿不到沙箱必须报错"),
            Err(error) => error,
        };
        let text = format!("{error:#}");
        assert!(text.contains("还没有已创建的沙箱"), "{text}");
    }

    /// 按用户建容器**不需要会话 id**：容器名按用户、挂载只有该用户的 home、
    /// cwd 是默认项目——所以登录预热不用伪造一个假会话。
    #[test]
    fn user_docker_spec_is_user_scoped_without_conversation() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let cfg = ProviderConfig::default();
        let spec = docker_spec_for(&cfg, "", "warm-spec-user", None, Tier::Headless)
            .expect("按用户出容器规格");

        assert_eq!(spec.container, "pointer-sbx-u-warm-spec-user");
        assert_eq!(
            spec.workdir,
            PathBuf::from(crate::env::mounts::GUEST_DEFAULT_WORKSPACE),
            "没有会话时工作区就是默认项目"
        );
        let user_root = app
            .path()
            .canonicalize()
            .unwrap_or_else(|_| app.path().to_path_buf())
            .join("users")
            .join("warm-spec-user");
        let home_mount = spec
            .mounts
            .iter()
            .find(|m| m.guest == Path::new(crate::env::mounts::GUEST_HOME))
            .expect("缺少 home 挂载");
        assert!(
            home_mount.host.starts_with(&user_root),
            "home 必须是该用户的目录: {}",
            home_mount.host.display()
        );
        assert_eq!(
            crate::env::mounts::data_host_from_mounts(&spec.mounts).expect("data host"),
            home_mount.host.join(crate::env::mounts::POINTER_DIR),
            "数据根就是 home 下的 .pointer"
        );
    }

    /// 建出来的容器要进用户索引：首回合 `env_for_user` 直接复用，不再建第二个容器。
    #[test]
    fn user_docker_env_registers_binding_and_reuses_it() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let cfg = ProviderConfig::default();
        let uid = "warm-bind-user";
        let key = crate::user_key::user_key(uid);
        forget_user_env(&key);

        let calls = AtomicUsize::new(0);
        let first = ensure_user_docker_env_with(&cfg, uid, Tier::Headless, |spec| {
            calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(spec.container, "pointer-sbx-u-warm-bind-user");
            Ok(Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                &spec.container,
            )))
        })
        .expect("按用户建容器");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            env_for_user(&key).is_some(),
            "建好后要登记到用户索引（首回合才复用得到）"
        );

        // 第二次（模拟首回合）：命中用户索引，不再建容器。
        let second = ensure_user_docker_env_with(&cfg, uid, Tier::Headless, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(anyhow::anyhow!("不该再建一次容器"))
        })
        .expect("应命中已建环境");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "第二次不能再建容器");
        assert!(Arc::ptr_eq(&first, &second), "同一用户复用同一个环境");
        forget_user_env(&key);
    }

    /// 会话没有沙箱时（首回合没跑过 / 容器被空闲淘汰）附件仍要能读：
    /// 回落的是**该用户数据卷的宿主视图**——不建容器、不整机直通、不跨用户。
    ///
    /// 回归背景：附件 GET 曾回落 `user_ctx::get_or_create`，容器档位下它走
    /// `ensure_user_env`（不建容器），沙箱被空闲淘汰后直接报「还没有已创建的沙箱」，
    /// 预览 / 下载 / 流播整片 500。
    #[test]
    fn user_host_view_reads_own_volume_without_a_sandbox() {
        let _app = crate::test_support::isolate_app_data_dir();
        // 跨用户读不到别人的卷，是**容器档位**（per-user 卷）的语义；
        // local 档位共用宿主目录，正向断言见 `host_view_in_local_tier_is_the_host_home`。
        let _tier = crate::env::TestTierOverride::set(Tier::Headless);
        let owner = "portal:fanwei1";
        let other = "portal:admin";
        let conv = "conv-host-view-own";
        crate::user_storage::ensure_conversation_session_user(conv, owner).expect("conv owner");

        // 走真实保存路径：附件落在该用户 data 卷的 `attachments/{conv}/` 下。
        let rel = crate::media::save_attachment_bytes(conv, "", b"fanwei1-bytes", "fw.txt")
            .expect("save attachment");
        assert!(rel.starts_with("data:attachments/"), "{rel}");

        // 没有沙箱，只有该用户 home / data 的宿主视图。
        let env = user_host_view_env(owner).expect("host view");
        assert_eq!(env.kind(), crate::env::EnvKind::Local);
        assert!(
            !env.path_map().is_host_passthrough(),
            "宿主视图不是整机直通（只挂该用户两棵树）"
        );
        let users = crate::user_data_paths::users_root().expect("users root");
        let expected_data = crate::user_data_paths::user_data_host(&users, owner, "")
            .expect("owner data")
            .canonicalize()
            .expect("canonical data root");
        assert_eq!(
            env.data_root(),
            expected_data,
            "data_root 只指向该用户的数据卷"
        );
        assert!(
            env.workspace_root().starts_with(&expected_data),
            "工作区落在该用户 data 下: {}",
            env.workspace_root().display()
        );

        // 读自己卷里的附件：字节一致（不经过任何容器）。
        let preview = crate::media::read_chat_media_preview_in_env(Some(owner), &rel, &env)
            .expect("own attachment readable without a sandbox");
        assert!(
            preview.file_name.ends_with("_fw.txt"),
            "unexpected file name: {}",
            preview.file_name
        );
        let bytes = {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(&preview.data_base64)
                .expect("decode preview")
        };
        assert_eq!(bytes, b"fanwei1-bytes");

        // 别的用户拿到的宿主视图只指向自己的卷：同一份宿主文件读不到，
        // 因为无会话段的用户路径按 actor 解析，只会落在 actor 自己的树里。
        // （附件形状 `data:attachments/{conv}/…` 的归属由入口层
        // `require_media_rel_access` 判——跨用户 403，见 server 的
        // `user_volume_media_is_owned_by_the_conversation_owner`；这里不重复造那层。）
        let other_env = user_host_view_env(other).expect("other host view");
        assert_ne!(other_env.data_root(), env.data_root());
        let secret = crate::user_data_paths::memories_host_dir(owner, "")
            .expect("owner memories dir")
            .join("secret.md");
        std::fs::write(&secret, b"owner-secret").expect("write secret");
        crate::media::read_chat_media_preview_in_env(Some(owner), "data:memories/secret.md", &env)
            .expect("owner reads own data file");
        let error = crate::media::read_chat_media_preview_in_env(
            Some(other),
            "data:memories/secret.md",
            &other_env,
        )
        .expect_err("另一个用户的宿主视图读不到别人的卷");
        assert!(
            !format!("{error:#}").contains("owner-secret"),
            "错误里不能带出别人的内容: {error:#}"
        );
    }

    /// 后台任务取环境（容器档位）：必须等**已存在**的容器，没有就报错。
    ///
    /// 不抢建（后台循环会遍历磁盘上所有已知用户，抢建等于每人拉一个沙箱），
    /// 也不回落宿主视图（卷不在宿主上时那是写到空处）。错误文案要说明是哪一种用途。
    #[test]
    fn background_user_env_waits_for_an_existing_container() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cfg = ProviderConfig {
            tier: Some(Tier::Headless),
            backend: Some(Backend::Docker),
            ..Default::default()
        };
        let uid = "bg-user-env-docker";
        let key = crate::user_key::user_key(uid);
        forget_user_env(&key);
        crate::user_ctx::evict(uid);

        let created = AtomicUsize::new(0);
        let error = match user_env_with(
            uid,
            EnvUse::Background,
            |uid| {
                ensure_user_env_with(
                    &cfg,
                    uid,
                    false,
                    |_, _| {
                        Ok(ResolvedEnv {
                            tier: Tier::Headless,
                            backend: Backend::Docker,
                        })
                    },
                    |_, _, _| {
                        created.fetch_add(1, Ordering::SeqCst);
                        Ok(Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
                            "pointer-sbx-bg-user-env-docker",
                        )) as Arc<dyn Environment>)
                    },
                )
            },
            |_| panic!("Background 不该走 Bootstrap 分支"),
        ) {
            Ok(_) => panic!("没有现成容器时后台任务必须报错"),
            Err(error) => error,
        };
        assert_eq!(created.load(Ordering::SeqCst), 0, "后台任务不许抢建容器");
        let text = format!("{error:#}");
        assert!(text.contains("还没有已创建的沙箱"), "{text}");
        assert!(
            text.contains("Background"),
            "错误要说明是哪一种用途: {text}"
        );
        forget_user_env(&key);
    }

    /// 建环境流程取环境（`Bootstrap`）：拿到的是该用户两棵树的宿主视图。
    ///
    /// 能力位为 true（字节落在宿主上），但路径不越出该用户：不是整机直通。
    #[test]
    fn bootstrap_user_env_is_the_users_host_view() {
        let _app = crate::test_support::isolate_app_data_dir();
        // 这条断言的是**容器档位**下「只挂该用户两棵树」的宿主视图；
        // local 档位共用宿主目录，正向断言见 `host_view_in_local_tier_is_the_host_home`。
        let _tier = crate::env::TestTierOverride::set(Tier::Headless);
        let uid = "portal:bootstrap-user";
        let env = user_env(uid, EnvUse::Bootstrap).expect("bootstrap env");

        assert!(env.uses_host_filesystem(), "Bootstrap 落在宿主上");
        assert_eq!(env.kind(), crate::env::EnvKind::Local);
        assert!(
            !env.path_map().is_host_passthrough(),
            "不是整机直通：只挂该用户两棵树"
        );

        let users = crate::user_data_paths::users_root().expect("users root");
        let expected_home = crate::user_data_paths::user_home_host(&users, uid, "")
            .expect("home path")
            .canonicalize()
            .expect("canonical home");
        let expected_data = crate::user_data_paths::user_data_host(&users, uid, "")
            .expect("data path")
            .canonicalize()
            .expect("canonical data");
        assert_eq!(
            env.home_root(),
            expected_home,
            "home_root 只指向该用户的 home"
        );
        assert_eq!(
            env.data_root(),
            expected_data,
            "data_root 只指向该用户的 data"
        );
        assert!(
            env.workspace_root().starts_with(&expected_data),
            "工作区落在该用户 data 下: {}",
            env.workspace_root().display()
        );
        assert!(
            env.read_file(Path::new("/etc/hosts")).is_err(),
            "视图外的路径必须被拒（Bootstrap 不是整机直通）"
        );
    }

    /// 空用户 id：三种用途都在入口报错，且错误里说明用途。
    #[test]
    fn user_env_rejects_empty_user() {
        for use_ in [EnvUse::Background, EnvUse::Bootstrap, EnvUse::Volume] {
            let error = match user_env("   ", use_) {
                Ok(_) => panic!("空用户 id 必须报错（{use_:?}）"),
                Err(error) => error,
            };
            let text = format!("{error:#}");
            assert!(text.contains("空用户 id"), "{text}");
            assert!(text.contains(use_.as_str()), "错误要说明用途: {text}");
        }
    }
}
