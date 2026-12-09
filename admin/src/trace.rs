//! 请求级诊断日志。
//!
//! 目标：**一行日志看出时间花在哪**。以「模型列表」为例：
//!
//! ```text
//! admin http: GET /api/admin/resources?kind=model status=200 total=312.4ms auth=48.2ms [session=6.1ms user=4.0ms roles=16.3ms perms=21.8ms] handler=264.2ms [queries=2 db=241.0ms acquire=3.1ms] auth_cache=miss
//! ```
//!
//! 设计要点：
//!
//! - 用 `tokio::task_local!` 而不是请求扩展：`current_auth` 和 DB 辅助方法拿不到
//!   `Request`，但都跑在同一个 task 里，task-local 天然能读到。
//! - 计时用 `Mutex<Inner>`，临界区里**没有 await**，不会成为热点。
//! - 输出策略：5xx 与超过阈值走 INFO，其余走 DEBUG——正常请求不刷屏，
//!   出事时一行就够。
//! - 不打印 SQL 全文与参数（可能含敏感值），只打条数与耗时。
//!
//! 请求级连接复用也挂在这里：`with_conn`（见 [`crate::db`]）把连接放进
//! [`RequestTrace`]，让鉴权与业务查询共用同一条 `PoolConnection`。

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use sqlx::pool::PoolConnection;
use sqlx::Any;

use crate::state::Shared;

tokio::task_local! {
    static CURRENT: Arc<RequestTrace>;
}

/// 慢请求阈值默认值（毫秒），可用 `POINTER_ADMIN_SLOW_REQUEST_MS` 覆盖。
pub const DEFAULT_SLOW_REQUEST_MS: u64 = 150;

/// 鉴权缓存的命中情况，只用于日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthCacheOutcome {
    Hit,
    Miss,
}

impl AuthCacheOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Miss => "miss",
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    /// 鉴权总耗时（`current_auth` 全程）。
    auth: Duration,
    /// 是否正处在 `current_auth` 里。只有这个窗口内的 `timed` 才算鉴权分段
    /// （登录也会查 roles/perms，但那属于 handler，不该混进 `auth=[…]`）。
    auth_open: bool,
    /// 鉴权内部各段：session / user / roles / perms。
    auth_steps: Vec<(&'static str, Duration)>,
    /// 所有 SQL 耗时之和。
    db: Duration,
    /// 所有取连接耗时之和。
    acquire: Duration,
    /// 取连接次数（一个请求应该只有 1 次）。
    acquires: u32,
    /// SQL 条数。
    queries: u32,
    /// 鉴权缓存命中情况；`None` 表示这条请求没走鉴权（登录、公开接口）。
    auth_cache: Option<AuthCacheOutcome>,
}

/// 一次请求的诊断数据。
pub struct RequestTrace {
    method: String,
    path: String,
    /// 已脱敏的查询串（含前导 `?`），没有就是空串。
    query_suffix: String,
    started: Instant,
    inner: Mutex<Inner>,
    /// 本请求已借出的连接。`with_conn` 会复用它，让鉴权 + 业务查询共用一条。
    conn: tokio::sync::Mutex<Option<PoolConnection<Any>>>,
}

impl RequestTrace {
    pub fn new(method: &str, path: &str, query: Option<&str>) -> Arc<Self> {
        let query_suffix = match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(raw) => format!("?{}", sanitize_query(raw)),
            None => String::new(),
        };
        Arc::new(Self {
            method: method.to_string(),
            path: path.to_string(),
            query_suffix,
            started: Instant::now(),
            inner: Mutex::new(Inner::default()),
            conn: tokio::sync::Mutex::new(None),
        })
    }

    /// 请求级连接槽。用 `try_lock`：同一请求内重入时返回 `None`，
    /// 调用方退化成「临时取一条」，不会自锁。
    pub fn try_conn(&self) -> Option<tokio::sync::MutexGuard<'_, Option<PoolConnection<Any>>>> {
        self.conn.try_lock().ok()
    }

    fn with_inner<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        // 中毒也继续：诊断日志不该因为别处 panic 而丢掉。
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    fn record_auth_step(&self, name: &'static str, took: Duration) {
        self.with_inner(|inner| {
            if inner.auth_open {
                inner.auth_steps.push((name, took));
            }
        });
    }

    /// 打开鉴权窗口并清空上一轮分段。
    fn begin_auth(&self) {
        self.with_inner(|inner| {
            inner.auth_open = true;
            inner.auth_steps.clear();
        });
    }

    fn record_sql(&self, took: Duration) {
        self.with_inner(|inner| {
            inner.db += took;
            inner.queries += 1;
        });
    }

    fn record_acquire(&self, took: Duration) {
        self.with_inner(|inner| {
            inner.acquire += took;
            inner.acquires += 1;
        });
    }

    fn set_auth_cache(&self, outcome: AuthCacheOutcome) {
        self.with_inner(|inner| inner.auth_cache = Some(outcome));
    }

    fn finish_auth(&self, took: Duration) {
        self.with_inner(|inner| {
            inner.auth = took;
            inner.auth_open = false;
        });
    }

    /// 一行汇总。字段固定为 `key=value`，前缀固定 `admin http:`，方便 grep。
    pub fn summary(&self, status: u16, total: Duration) -> String {
        self.with_inner(|inner| {
            let mut out = format!(
                "admin http: {} {}{} status={} total={} auth={}",
                self.method,
                self.path,
                self.query_suffix,
                status,
                ms(total),
                ms(inner.auth)
            );
            if !inner.auth_steps.is_empty() {
                out.push_str(" [");
                for (index, (name, took)) in inner.auth_steps.iter().enumerate() {
                    if index > 0 {
                        out.push(' ');
                    }
                    out.push_str(name);
                    out.push('=');
                    out.push_str(&ms(*took));
                }
                out.push(']');
            }
            out.push_str(&format!(
                " handler={} [queries={} db={} acquire={}] auth_cache={}",
                ms(total.saturating_sub(inner.auth)),
                inner.queries,
                ms(inner.db),
                ms(inner.acquire),
                inner.auth_cache.map(AuthCacheOutcome::as_str).unwrap_or("none")
            ));
            out
        })
    }

    fn log(&self, status: u16, total: Duration, slow_ms: u64) {
        let line = self.summary(status, total);
        if is_info_level(status, total, slow_ms) {
            log::info!("{line}");
        } else {
            log::debug!("{line}");
        }
    }

    /// 本次请求已经发过的 SQL 条数。诊断用，也是「缓存命中后不再查库」的测试依据。
    pub fn query_count(&self) -> u32 {
        self.with_inner(|inner| inner.queries)
    }

    /// 本次请求累计的取连接耗时。
    pub fn acquire_time(&self) -> Duration {
        self.with_inner(|inner| inner.acquire)
    }

    /// 本次请求取了几次连接。一个请求共用一条连接时这里应该是 1。
    pub fn acquire_count(&self) -> u32 {
        self.with_inner(|inner| inner.acquires)
    }
}

/// 在给定 trace 的作用域里跑一个 future。中间件与测试共用。
pub async fn scoped<F>(trace: Arc<RequestTrace>, fut: F) -> F::Output
where
    F: Future,
{
    CURRENT.scope(trace, fut).await
}

/// 5xx 一律 INFO；超过阈值也 INFO；其余 DEBUG。
pub fn is_info_level(status: u16, total: Duration, slow_ms: u64) -> bool {
    status >= 500 || total.as_millis() as u64 >= slow_ms
}

/// 毫秒，一位小数：既能看出「哪一段是 0.3ms」，也还是 `key=NNN.Nms` 的形状。
fn ms(took: Duration) -> String {
    format!("{:.1}ms", took.as_secs_f64() * 1000.0)
}

/// 查询串脱敏：键名像密钥的，值一律打成 `***`。
///
/// 管理端接口目前只出现 `kind=` 这类参数，但日志是长期资产——将来有人加上
/// `?token=` 不该因为「当时没有」而漏掉。
pub fn sanitize_query(raw: &str) -> String {
    const SENSITIVE: [&str; 6] = ["token", "secret", "password", "passwd", "key", "code"];
    let mut out = String::with_capacity(raw.len());
    for (index, pair) in raw.split('&').enumerate() {
        if index > 0 {
            out.push('&');
        }
        let key = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
        let lowered = key.to_ascii_lowercase();
        if SENSITIVE.iter().any(|needle| lowered.contains(needle)) {
            out.push_str(key);
            out.push_str("=***");
        } else {
            out.push_str(pair);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 埋点辅助
// ---------------------------------------------------------------------------

/// 当前请求的 trace；不在请求作用域里（测试、启动期）返回 `None`。
pub fn current() -> Option<Arc<RequestTrace>> {
    CURRENT.try_with(|trace| trace.clone()).ok()
}

/// 记一段鉴权耗时（session / user / roles / perms）。
pub async fn timed<F>(name: &'static str, fut: F) -> F::Output
where
    F: Future,
{
    let start = Instant::now();
    let out = fut.await;
    if let Some(trace) = current() {
        trace.record_auth_step(name, start.elapsed());
    }
    out
}

/// 记一条 SQL。返回值原样透传，调用点只多一层括号。
pub async fn timed_sql<F>(fut: F) -> F::Output
where
    F: Future,
{
    let start = Instant::now();
    let out = fut.await;
    if let Some(trace) = current() {
        trace.record_sql(start.elapsed());
    }
    out
}

/// 记一次取连接。
pub fn record_acquire(took: Duration) {
    if let Some(trace) = current() {
        trace.record_acquire(took);
    }
}

/// 记鉴权缓存结果。
pub fn record_auth_cache(outcome: AuthCacheOutcome) {
    if let Some(trace) = current() {
        trace.set_auth_cache(outcome);
    }
}

/// 记鉴权总耗时。
pub fn record_auth_total(took: Duration) {
    if let Some(trace) = current() {
        trace.finish_auth(took);
    }
}

/// 打开鉴权窗口：之后 [`timed`] 记的分段才算 `auth=[…]`。
pub fn begin_auth() {
    if let Some(trace) = current() {
        trace.begin_auth();
    }
}

// ---------------------------------------------------------------------------
// 中间件
// ---------------------------------------------------------------------------

/// 请求级诊断中间件。挂在整棵路由最外层（在超时层之外），
/// 这样即使请求被超时打断，也能留下一条 `status=408` 的记录。
///
/// 只处理 `/api/admin/*`：静态资源、营销页、下载不产生这类日志。
pub async fn middleware(State(state): State<Shared>, req: Request, next: Next) -> Response {
    if !req.uri().path().starts_with("/api/admin") {
        return next.run(req).await;
    }

    let trace = RequestTrace::new(
        req.method().as_str(),
        req.uri().path(),
        req.uri().query(),
    );
    let for_scope = trace.clone();
    let resp = scoped(for_scope, next.run(req)).await;
    let total = trace.started.elapsed();
    let status = resp.status().as_u16();
    trace.log(status, total, state.config.slow_request_ms);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Arc<RequestTrace> {
        let trace = RequestTrace::new("GET", "/api/admin/resources", Some("kind=model"));
        trace.begin_auth();
        trace.record_auth_step("session", Duration::from_micros(6_100));
        trace.record_auth_step("user", Duration::from_micros(4_000));
        trace.record_auth_step("roles", Duration::from_micros(16_300));
        trace.record_auth_step("perms", Duration::from_micros(21_800));
        trace.finish_auth(Duration::from_micros(48_200));
        trace.record_acquire(Duration::from_micros(3_100));
        trace.record_sql(Duration::from_micros(180_000));
        trace.record_sql(Duration::from_micros(61_000));
        trace.set_auth_cache(AuthCacheOutcome::Miss);
        trace
    }

    /// 一行日志必须能看出「鉴权各段 / 业务查询 / 取连接」分别多少。
    #[test]
    fn summary_is_one_line_with_every_section() {
        let trace = sample();
        let line = trace.summary(200, Duration::from_micros(312_400));

        assert!(!line.contains('\n'), "汇总必须是一行：{line}");
        assert!(
            line.starts_with("admin http: GET /api/admin/resources?kind=model status=200"),
            "前缀与状态不对：{line}"
        );
        assert!(line.contains("total=312.4ms"), "{line}");
        assert!(line.contains("auth=48.2ms"), "{line}");
        assert!(
            line.contains("[session=6.1ms user=4.0ms roles=16.3ms perms=21.8ms]"),
            "鉴权分段缺失：{line}"
        );
        // handler = total - auth = 312.4 - 48.2
        assert!(line.contains("handler=264.2ms"), "{line}");
        assert!(line.contains("[queries=2 db=241.0ms acquire=3.1ms]"), "{line}");
        assert!(line.contains("auth_cache=miss"), "{line}");
    }

    /// 没有鉴权（登录、公开接口）时不留空括号。
    #[test]
    fn summary_omits_auth_steps_when_none() {
        let trace = RequestTrace::new("POST", "/api/admin/auth/login", None);
        let line = trace.summary(401, Duration::from_micros(5_000));
        assert!(line.contains("auth=0.0ms"), "{line}");
        assert!(!line.contains("[]"), "空分段不该出现：{line}");
        assert!(line.contains("auth_cache=none"), "{line}");
        assert!(line.contains("status=401"), "{line}");
    }

    /// 敏感查询参数不能原样落进日志。
    #[test]
    fn query_values_are_redacted_for_secretish_keys() {
        assert_eq!(
            sanitize_query("kind=model&token=abc123&api_key=k1"),
            "kind=model&token=***&api_key=***"
        );
        assert_eq!(sanitize_query("kind=model"), "kind=model");
        // 键名本身要留下，否则排查时不知道发生过什么
        assert_eq!(sanitize_query("password=x"), "password=***");
    }

    #[test]
    fn redacted_query_is_wired_into_the_line() {
        let trace = RequestTrace::new("GET", "/api/admin/x", Some("token=deadbeef"));
        let line = trace.summary(200, Duration::from_millis(1));
        assert!(line.contains("?token=***"), "{line}");
        assert!(!line.contains("deadbeef"), "明文 token 泄漏：{line}");
    }

    /// 阈值与 5xx 决定 INFO / DEBUG。
    #[test]
    fn info_level_follows_threshold_and_status() {
        let slow = Duration::from_millis(150);
        assert!(is_info_level(200, Duration::from_millis(312), 150));
        assert!(is_info_level(200, slow, 150), "等于阈值也算慢");
        assert!(!is_info_level(200, Duration::from_millis(149), 150));
        assert!(is_info_level(500, Duration::from_millis(1), 150), "5xx 一律 INFO");
        assert!(is_info_level(503, Duration::from_millis(0), 150));
        assert!(!is_info_level(404, Duration::from_millis(1), 150));
    }

    /// 作用域外取 trace 是 None，不能 panic。
    #[tokio::test]
    async fn trace_is_absent_outside_scope() {
        assert!(current().is_none());
        // 埋点函数在无 trace 时必须安静地什么都不做
        record_acquire(Duration::from_millis(1));
        record_auth_cache(AuthCacheOutcome::Hit);
        record_auth_total(Duration::from_millis(1));
        let out = timed("session", async { 7 }).await;
        assert_eq!(out, 7);
    }

    /// 一个独立的 async fn：用来验证 task-local 能穿过函数边界与 await 点。
    async fn sees_trace_after_yield() -> bool {
        tokio::task::yield_now().await;
        current().is_some()
    }

    /// task-local 能穿透 await 与嵌套调用（`current_auth` / `with_conn` 依赖这点）。
    #[tokio::test]
    async fn scope_is_visible_inside_nested_await() {
        let trace = RequestTrace::new("GET", "/api/admin/me", None);
        let seen = CURRENT
            .scope(trace.clone(), sees_trace_after_yield())
            .await;
        assert!(seen, "作用域内必须能拿到 trace");
        assert!(current().is_none(), "作用域结束后必须清干净");
    }

    /// 同一请求只能借出一次连接；重入时 `try_conn` 返回 None 而不是死锁。
    #[tokio::test]
    async fn conn_slot_is_not_reentrant() {
        let trace = RequestTrace::new("GET", "/api/admin/me", None);
        let first = trace.try_conn().expect("首次可借");
        assert!(trace.try_conn().is_none(), "重入必须失败而不是自锁");
        drop(first);
        assert!(trace.try_conn().is_some(), "释放后可再借");
    }
}
