//! 沙箱自愈：连接级失败后的「探测 → 重试 / 重建重试」。
//!
//! **唯一实现处。** 探测阶梯、失败分类、恢复编排都只在这里；调用它的只有数据面
//! 出口（[`super::envd_backed::EnvdBackedEnv`]）。工具层不再各自包一层重试——
//! 所有沙箱操作最终都经过 `exec` / `spawn` / `fs.*`，在那一处包一次就覆盖全部
//! 工具（terminal / file_* / git / computer / media 读取……）。
//!
//! 三条路径的代价必须分开，别让调用方猜：
//!
//! 1. **执行前**只做便宜检查（[`super::Environment::is_alive_cheap`]）：一次
//!    `docker inspect`，5 秒缓存，**不发网络请求**。健康环境不为自愈付任何代价。
//! 2. **失败后**才探测 envd（[`probe_health_with_retry`]）：3 次尝试，等待
//!    1s / 3s / 10s，单次 3s 超时（最坏约 23s，只在已经失败时付）。
//! 3. **拼提示词路径**只读便宜检查，绝不阻塞在网络探测上——否则每条消息都可能
//!    多等二十几秒。
//!
//! 恢复只重试**一次**：探测本身已有 3 次阶梯，再叠 3 次重试就变成 6 次，用户
//! 等的是同一个结果却多付一倍时间。重建后的那次重试也不再自愈（[`is_retry_attempt`]），
//! 否则「重建 → 又失败 → 又探测 → 又重建」可以无限嵌套。
//!
//! 重试的安全边界：只有**请求根本没送达**才重试。已经发出请求的失败（reset /
//! 超时 / broken pipe / HTTP 非 2xx）一律不重试——命令可能已经执行过，重放会
//! 重复副作用（建单、上传、`rm`），比失败更糟。

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;

use super::Environment;

/// 探活尝试次数。
pub(crate) const PROBE_ATTEMPTS: u32 = 3;

/// 每次尝试**之前**等待多久（第 1 次也等，见模块注释里的最坏耗时）。
pub(crate) const PROBE_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(10),
];

/// 单测里的等待阶梯：探测的**结构**要测，真等 14 秒没有意义。
#[cfg(test)]
const PROBE_DELAYS_IN_TESTS: [Duration; 3] = [Duration::ZERO; 3];

/// 实际使用的等待阶梯（单测零等待）。
fn probe_delays() -> &'static [Duration] {
    #[cfg(test)]
    {
        &PROBE_DELAYS_IN_TESTS
    }
    #[cfg(not(test))]
    {
        &PROBE_DELAYS
    }
}

/// 单次探测超时（连接 + 响应）。
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// 探测失败的原因。日志要能区分「连接被拒」和「超时」：前者多半是 envd 进程
/// 没了（重建），后者可能是容器卡住（重建也可能白费）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProbeFailure {
    /// 连接被拒 / 连不上（`error sending request` + `connection refused`）。
    Refused,
    /// 连上了但 3 秒内没有响应。
    Timeout,
    /// envd 回了非 2xx。
    Http(u16),
    /// 其他（构造 client 失败等）。
    Other(String),
}

impl ProbeFailure {
    /// 日志用的稳定短标签（便于事后按原因统计自愈率）。
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Timeout => "timeout",
            Self::Http(_) => "http",
            Self::Other(_) => "other",
        }
    }

    /// 日志用的细节（HTTP 码 / 原始错误文本）。
    pub(crate) fn detail(&self) -> String {
        match self {
            Self::Refused => "connection refused".to_string(),
            Self::Timeout => "no response within 3s".to_string(),
            Self::Http(code) => format!("HTTP {code}"),
            Self::Other(text) => text.clone(),
        }
    }
}

/// 一次探活的结论。
#[derive(Debug, Clone)]
pub(crate) struct ProbeReport {
    pub alive: bool,
    /// 实际尝试了几次（活着时提前返回，可能小于 [`PROBE_ATTEMPTS`]）。
    pub attempts: u32,
    /// 最后一次失败原因（活着时为 `None`）。
    pub last_failure: Option<ProbeFailure>,
}

impl ProbeReport {
    /// 日志字段：`alive=true attempts=1` / `alive=false attempts=3 reason=timeout …`。
    pub(crate) fn log_fields(&self) -> String {
        match &self.last_failure {
            None => format!("alive=true attempts={}", self.attempts),
            Some(failure) => format!(
                "alive={} attempts={} reason={} detail={}",
                self.alive,
                self.attempts,
                failure.label(),
                failure.detail()
            ),
        }
    }
}

/// 带阶梯等待的探测核心：`probe` 返回 `Ok(())` 表示活着。
///
/// 第 N 次尝试**之前**等 `delays[N-1]`。`sleep` 注入是为了单测不用真睡。
pub(crate) fn probe_with_retry<P, S>(delays: &[Duration], mut probe: P, mut sleep: S) -> ProbeReport
where
    P: FnMut() -> std::result::Result<(), ProbeFailure>,
    S: FnMut(Duration),
{
    let mut last_failure = None;
    let mut attempts = 0;
    for delay in delays {
        sleep(*delay);
        attempts += 1;
        match probe() {
            Ok(()) => {
                return ProbeReport {
                    alive: true,
                    attempts,
                    last_failure: None,
                }
            }
            Err(failure) => last_failure = Some(failure),
        }
    }
    ProbeReport {
        alive: false,
        attempts,
        last_failure,
    }
}

/// 探测 envd `/health`：3 次尝试，等待 1s / 3s / 10s，单次 3s 超时。
///
/// 每次尝试都打一条日志（含 `reason=refused|timeout|http|other`），失败原因
/// 事后可统计；最终结论再打一条汇总。
pub(crate) fn probe_health_with_retry(envd_url: &str) -> ProbeReport {
    let url = envd_url.trim_end_matches('/').to_string();
    let mut attempt_no: u32 = 0;
    let report = probe_with_retry(
        probe_delays(),
        || {
            attempt_no += 1;
            let result = probe_health_once(&url);
            match &result {
                Ok(()) => log::info!(
                    "sandbox self-heal: envd probe url={url} attempt={attempt_no}/{PROBE_ATTEMPTS} result=alive"
                ),
                Err(failure) => log::warn!(
                    "sandbox self-heal: envd probe url={url} attempt={attempt_no}/{PROBE_ATTEMPTS} result=failed reason={} detail={}",
                    failure.label(),
                    failure.detail()
                ),
            }
            result
        },
        std::thread::sleep,
    );
    if report.alive {
        log::info!(
            "sandbox self-heal: envd probe url={url} {}",
            report.log_fields()
        );
    } else {
        log::warn!(
            "sandbox self-heal: envd probe url={url} {}",
            report.log_fields()
        );
    }
    report
}

/// 单次探测。`reqwest::blocking` 在异步线程上会 panic，统一走 [`super::run_blocking`]。
fn probe_health_once(envd_url: &str) -> std::result::Result<(), ProbeFailure> {
    let url = format!("{envd_url}/health");
    super::run_blocking(move || {
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(PROBE_TIMEOUT)
            .timeout(PROBE_TIMEOUT)
            .build()
            .map_err(|error| ProbeFailure::Other(format!("build envd probe client: {error}")))?;
        match client.get(&url).send() {
            Ok(resp) if resp.status().is_success() => Ok(()),
            Ok(resp) => Err(ProbeFailure::Http(resp.status().as_u16())),
            Err(error) => Err(classify_probe_error(&error)),
        }
    })
}

/// reqwest 错误 → 探测失败原因。超时与连接被拒要分开：处置不同、日志要能区分。
fn classify_probe_error(error: &reqwest::Error) -> ProbeFailure {
    if error.is_timeout() {
        return ProbeFailure::Timeout;
    }
    if error.is_connect() {
        return ProbeFailure::Refused;
    }
    ProbeFailure::Other(format!("{error}"))
}

/// 「请求根本没送达」的标记（已小写化后匹配）。
///
/// 只有连接**没建立**才算：这时 envd 一个字节都没收到，重放没有副作用。
const NOT_SENT_MARKERS: &[&str] = &[
    "error trying to connect",
    "tcp connect error",
    "connection refused",
    "连接被拒",
];

/// 「请求可能已经送达」的标记：一律**不**重试。
///
/// `connection reset` / `timed out` / `broken pipe` 都说明连接已经建立过、请求
/// 可能已经执行——重试可能把同一个 `rm` / 上传 / 建单做第二遍。
const SENT_OR_UNKNOWN_MARKERS: &[&str] = &[
    "connection reset",
    "connection aborted",
    "broken pipe",
    "timed out",
    "timeout",
    "连接重置",
    "连接中断",
    "连接超时",
];

/// 「请求根本没送达」的错误标记。
///
/// 渲染文本与普通错误**完全一致**（`{e}` 与 `{e:#}` 都只印 message），所以工具
/// 结果里看到的文案不变；它只是给 [`is_connection_level_failure`] 一个结构化依据。
///
/// 为什么需要它：`reqwest::Error` 的 Display 不含 source——连接被拒和中途重置
/// 都只印 `error sending request for url (...)`。只靠文本会把「请求已经发出去、
/// 连接被重置」误判成可重试，那才是真的会重复副作用。
#[derive(Debug)]
pub(crate) struct NotSent {
    message: String,
}

impl std::fmt::Display for NotSent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NotSent {}

/// 数据面请求失败的统一构造：文本与原实现一致，但「没送达」时带上结构化标记。
///
/// `prefix` 是原来的错误前缀（`envd exec request failed` 等），`error` 是
/// `reqwest::Error`。连接**没建立**（且不是超时）才标 [`NotSent`]。
pub(crate) fn transport_error(prefix: &str, error: reqwest::Error) -> anyhow::Error {
    let message = format!("{prefix}: {error}");
    if error.is_connect() && !error.is_timeout() {
        return anyhow::Error::new(NotSent { message });
    }
    anyhow::anyhow!("{message}")
}

/// 这条执行错误是不是「连接级失败」（请求没送达，值得探测 + 重试）。
///
/// 判定顺序是有意的：先看结构化标记，再排除「已经发出」的形态，最后才按文本兜底。
pub(crate) fn is_connection_level_failure(err: &anyhow::Error) -> bool {
    // 1. 数据面自己标的「没送达」（见 [`NotSent`]）。
    if err.chain().any(|cause| cause.is::<NotSent>()) {
        return true;
    }
    // 2. 原始 `reqwest::Error` 还在链上（`EnvdFs` 的 `with_context` 会保留 source）：
    //    连接失败且不是超时才算没送达。
    if let Some(error) = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
    {
        return error.is_connect() && !error.is_timeout();
    }
    // 3. 文本兜底（测试夹具 / 其他来源的错误）。
    let text = format!("{err:#}").to_ascii_lowercase();
    if SENT_OR_UNKNOWN_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
    {
        return false;
    }
    // `envd exec failed: HTTP 502 …`：envd 已经回了响应，不是连接级失败。
    if mentions_http_status(&text) {
        return false;
    }
    NOT_SENT_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
}

/// 错误文本里有没有 `HTTP <三位数>`（已收到响应 → 不可重试）。
fn mentions_http_status(lowercased: &str) -> bool {
    lowercased.match_indices("http ").any(|(index, _)| {
        lowercased[index + 5..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

/// 「环境不可用且恢复失败」时追加给模型的指引。
///
/// 只出现在这一条路径上：连接级失败 → 探测判死 → 没有恢复回调 / 重建失败，
/// 而且这次调用也没被重放救回来。此时再跑一遍同一条命令只会重走二十几秒的
/// 探测阶梯、拿到同一个错误——必须明确告诉模型停手，改为告知用户。
///
/// 放在**错误文本里**而不是工具层：工具层有十几处 `format!("ERROR: {err}")`，
/// 逐个判断迟早漏；让文本从错误本身带出来，一处覆盖全部。
pub(crate) const ENV_UNAVAILABLE_HINT: &str =
    "[environment unavailable] 已尝试自动恢复但失败。不要重试同一命令；请告知用户运行环境暂不可用。";

/// 「环境不可用且恢复失败」的错误包装：**原文在最前**，后面追加一句指引。
///
/// 为什么不直接 `anyhow!("{err}\n{hint}")`：原文的 source 链要留着（`{err:#}`
/// 里的 `Caused by` 是排查依据），而工具层打印的是 `{err}`（Display）——
/// 指引只有写进 Display，才会出现在模型看到的那一行里。
#[derive(Debug)]
struct EnvUnavailable {
    original: anyhow::Error,
}

impl std::fmt::Display for EnvUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}\n\n{ENV_UNAVAILABLE_HINT}", self.original)
    }
}

impl std::error::Error for EnvUnavailable {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        // 原文的 message 已经印在 Display 里，这里只往上挂它自己的 cause，
        // 否则 `{err:#}` 会把同一段话印两遍。
        self.original.source()
    }
}

/// 给错误补上「环境不可用，别重试」的指引（原文保持在前）。
///
/// 幂等：已经带指引的错误原样返回，嵌套调用不会叠加两遍。
fn mark_env_unavailable(err: anyhow::Error) -> anyhow::Error {
    if format!("{err}").contains(ENV_UNAVAILABLE_HINT) {
        return err;
    }
    anyhow::Error::new(EnvUnavailable { original: err })
}

/// 恢复回调：envd 判死时剔缓存 + 重建，把**新环境**交给数据面重试。
///
/// `session_env` 在构造环境时注入（会话 / 缓存 id 在那里才有）；数据面自己不
/// 需要知道会话是谁。返回 `None` = 放弃恢复，原始错误原样上抛。
pub(crate) type RecoveryFn = Arc<dyn Fn() -> Option<Arc<dyn Environment>> + Send + Sync>;

thread_local! {
    /// 当前线程正在跑「重建后的那次重试」。
    static RETRY_ATTEMPT: Cell<bool> = const { Cell::new(false) };
}

/// 当前调用是不是自愈后的那次重试（是 → 只跑一遍，不再探测 / 重建）。
pub(crate) fn is_retry_attempt() -> bool {
    RETRY_ATTEMPT.with(|flag| flag.get())
}

/// 在「重试中」标记下执行 `f`，结束后恢复原值（支持嵌套）。
fn with_retry_attempt<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            RETRY_ATTEMPT.with(|flag| flag.set(self.0));
        }
    }
    let previous = RETRY_ATTEMPT.with(|flag| flag.replace(true));
    let _restore = Restore(previous);
    f()
}

/// 数据面出口的统一自愈：**连接级失败**时探活 envd，再决定怎么处理。
///
/// 两个开关互相独立，别把它们合成一个：
///
/// - **恢复**（探测 → 判死 → 剔缓存 / 重建）：连接级失败时**永远执行**，
///   与 `retryable` 无关。不恢复的话，`retryable: false` 的写操作（点击 / 输入）
///   失败一次后缓存仍认为容器活着，之后每次操作都撞同一具尸体。
/// - **重放**（把这次请求再跑一遍）：只由 `retryable` 决定。
///
/// ```text
/// 数据面调用失败
///   ↓ 判定：连接级失败（请求根本没送达）
/// 探 envd（3 次 / 1s·3s·10s / 单次 3s）
///   ↓ 活着 → retryable ? 重放一次（同一数据面）: 原样返回错误
///   ↓ 死了 → recovery 回调（剔缓存 + 重建）
///              ↓ retryable ? 用新环境重放一次 : 原样返回错误
///   ↓ 没有 recovery 回调 → 原样返回错误
/// ```
///
/// 「运行环境已重建」提示**只在这次失败被重放成功覆盖时静默**：重放成功 → 用户
/// 无感；没重放（`retryable: false`）或重放仍失败 → 用户这次操作确实失败了，
/// 得知道环境被重置过。
///
/// **恢复失败时错误文本会追加一句指引**（[`ENV_UNAVAILABLE_HINT`]）：原文在最前，
/// 后面写「不要重试同一命令；请告知用户运行环境暂不可用」。只有「连接级失败 +
/// 恢复没成功（没有恢复回调 / 重建失败）」才追加——重放成功、环境还活着、
/// 非连接级失败都不加，用户与模型看到的文案保持原样。
///
/// `first` 是原数据面（不是外壳），`op` 对任意 [`Environment`] 跑同一次请求：
/// 同一环境时它落到原数据面，重建后它落到新环境。`probe` 只在已经失败时才调用。
pub(crate) fn with_self_heal<T>(
    retryable: bool,
    first: &dyn Environment,
    probe: impl FnOnce() -> bool,
    recover: Option<&RecoveryFn>,
    op: impl Fn(&dyn Environment) -> Result<T>,
) -> Result<T> {
    // 重建后的那次重放：只跑一遍。再失败就是真失败，不能再探测 / 重建。
    if is_retry_attempt() {
        return op(first);
    }
    let err = match op(first) {
        Ok(value) => return Ok(value),
        Err(err) => err,
    };
    if !is_connection_level_failure(&err) {
        // 普通业务错误（文件不存在 / 路径被守卫拒绝 / HTTP 非 2xx）不是自愈事件；
        // 错误本身会原样返回给调用方，这里只在 debug 留痕，避免 INFO 日志噪音。
        log::debug!("sandbox self-heal: not a connection failure, skip probe err={err:#}");
        return Err(err);
    }
    log::warn!(
        "sandbox self-heal: connection-level failure, probing retryable={retryable} err={err:#}"
    );

    // 探测 + 恢复与 retryable 无关：这次不重放，也得把死掉的 envd 换掉。
    // 重建期间的「已重建」标记先暂存，等重放结果出来再定夺。
    super::session_env::discard_pending_rebuilds();
    let rebuilt = if probe() {
        None
    } else {
        let Some(recover) = recover else {
            log::warn!("sandbox self-heal: no recovery hook, surfacing original error err={err:#}");
            // 没人能重建：环境不可用且无法自愈，别再让模型重跑一遍探测阶梯。
            return Err(mark_env_unavailable(err));
        };
        match recover() {
            Some(env) => Some(env),
            None => {
                log::warn!("sandbox self-heal: rebuild failed, surfacing original error err={err:#}");
                super::session_env::surface_pending_rebuilds();
                return Err(mark_env_unavailable(err));
            }
        }
    };

    if !retryable {
        // 这次操作确实失败了，而且没重放：环境若被重建过，用户得知道。
        super::session_env::surface_pending_rebuilds();
        log::info!(
            "sandbox self-heal: no replay (caller opted out) rebuilt={} err={err:#}",
            rebuilt.is_some()
        );
        return Err(err);
    }

    let outcome = with_retry_attempt(|| match &rebuilt {
        None => op(first),
        Some(env) => op(env.as_ref()),
    });
    match outcome {
        Ok(value) => {
            // 失败被重放覆盖了：重建对用户不可见。
            super::session_env::discard_pending_rebuilds();
            log::info!(
                "sandbox self-heal: replay succeeded rebuilt={} (rebuild notice suppressed)",
                rebuilt.is_some()
            );
            Ok(value)
        }
        Err(retry_err) => {
            super::session_env::surface_pending_rebuilds();
            if is_connection_level_failure(&retry_err) {
                log::warn!(
                    "sandbox self-heal: replay failed after rebuild (connection-level) rebuilt={} err={retry_err:#}",
                    rebuilt.is_some()
                );
            } else {
                // 环境已经能连上，重放只是拿到了操作自身的业务错误（如 ENOENT）：
                // 不是自愈失败，调用方会按原语义处理；不要记成 WARN 误导排查。
                log::debug!(
                    "sandbox self-heal: replay returned non-connection error after rebuild rebuilt={} err={retry_err:#}",
                    rebuilt.is_some()
                );
            }
            Err(retry_err)
        }
    }
}

/// 剔缓存 + 重新取环境（会重建容器）。失败只记日志——调用方保留原始错误。
///
/// 重建的「运行环境已重建」标记**先暂存**（[`super::session_env::with_deferred_rebuild`]），
/// 由 [`with_self_heal`] 按重放结果决定丢弃还是落到用户面前。
pub(crate) fn rebuild_env(
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: &std::path::Path,
) -> Option<Arc<dyn Environment>> {
    super::session_env::with_deferred_rebuild(|| {
        super::session_env::invalidate(conversation_id);
        let cfg = match super::provider::ProviderConfig::from_env() {
            Ok(cfg) => cfg,
            Err(error) => {
                log::warn!(
                    "sandbox self-heal: rebuild skipped, config unavailable conversation={conversation_id}: {error:#}"
                );
                return None;
            }
        };
        match super::session_env::resolve_session_env(
            &cfg,
            conversation_id,
            session_user_id,
            Some(workspace_root),
        ) {
            Ok(Some(env)) => Some(env),
            Ok(None) => {
                log::warn!(
                    "sandbox self-heal: rebuild resolved local tier conversation={conversation_id}"
                );
                None
            }
            Err(error) => {
                log::warn!(
                    "sandbox self-heal: rebuild failed conversation={conversation_id}: {error:#}"
                );
                None
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::env::envd_backed::{EnvdBackedEnv, SandboxControl};
    use crate::env::envd_env::{EnvdEnv, EnvdEnvSpec};
    use crate::env::{Capabilities, EnvKind, PathMap};

    fn no_sleep(_: Duration) {}

    /// 1. 前两次失败第三次成功 → 判定活着，且只用了 3 次里的 3 次。
    #[test]
    fn probe_alive_when_third_attempt_succeeds() {
        let calls = Cell::new(0u32);
        let report = probe_with_retry(
            &PROBE_DELAYS,
            || {
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Err(ProbeFailure::Refused)
                } else {
                    Ok(())
                }
            },
            no_sleep,
        );
        assert!(report.alive, "第三次成功必须判定活着");
        assert_eq!(report.attempts, 3);
        assert_eq!(calls.get(), 3);
    }

    /// 2. 三次都失败 → 判定死了，且保留最后一次的原因。
    #[test]
    fn probe_dead_after_all_attempts_fail() {
        let calls = Cell::new(0u32);
        let report = probe_with_retry(
            &PROBE_DELAYS,
            || {
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Err(ProbeFailure::Refused)
                } else {
                    Err(ProbeFailure::Timeout)
                }
            },
            no_sleep,
        );
        assert!(!report.alive);
        assert_eq!(report.attempts, PROBE_ATTEMPTS);
        assert_eq!(report.last_failure, Some(ProbeFailure::Timeout));
    }

    /// 3. 超时与连接被拒在日志里可区分（自愈率要按原因统计）。
    #[test]
    fn probe_failure_kinds_are_distinguishable_in_logs() {
        let refused = ProbeReport {
            alive: false,
            attempts: 3,
            last_failure: Some(ProbeFailure::Refused),
        };
        let timeout = ProbeReport {
            alive: false,
            attempts: 3,
            last_failure: Some(ProbeFailure::Timeout),
        };
        assert!(refused.log_fields().contains("reason=refused"));
        assert!(timeout.log_fields().contains("reason=timeout"));
        assert_ne!(refused.log_fields(), timeout.log_fields());

        let http = ProbeReport {
            alive: false,
            attempts: 1,
            last_failure: Some(ProbeFailure::Http(503)),
        };
        assert!(http.log_fields().contains("reason=http"));
        assert!(http.log_fields().contains("HTTP 503"));
    }

    /// 探测真的会区分「连接被拒」和 HTTP 失败（不睡，单次）。
    #[test]
    fn probe_once_classifies_refused_and_http() {
        let dead = closed_port_url();
        assert_eq!(
            probe_health_once(&dead),
            Err(ProbeFailure::Refused),
            "关掉的端口必须是 refused"
        );

        let (url, _hits) = spawn_fake_envd(FakeMode::Http(503));
        assert_eq!(probe_health_once(&url), Err(ProbeFailure::Http(503)));

        let (url, _hits) = spawn_fake_envd(FakeMode::Healthy);
        assert_eq!(probe_health_once(&url), Ok(()));
    }

    /// 4. 只有「请求没送达」才重试：`reset` / `timed out` / `broken pipe` / HTTP 非 2xx
    ///    都不可重试——请求可能已经执行过。
    #[test]
    fn connection_level_classifier_splits_not_sent_from_already_sent() {
        // 没连上 → 可重试。
        assert!(is_connection_level_failure(&anyhow::anyhow!(
            "envd spawn 失败: error sending request for url (http://127.0.0.1:9/process.Process/Start): error trying to connect: tcp connect error: Connection refused"
        )));
        assert!(is_connection_level_failure(&anyhow::anyhow!(
            "envd exec request failed: error trying to connect: dns error: failed to lookup address"
        )));

        // 已经建立过连接 → 不可重试（哪怕带 `error sending request` 外壳）。
        assert!(!is_connection_level_failure(&anyhow::anyhow!(
            "envd exec request failed: error sending request for url (http://127.0.0.1:9/process.Process/Start): connection reset by peer"
        )));
        assert!(!is_connection_level_failure(&anyhow::anyhow!(
            "envd exec request failed: error sending request for url (http://127.0.0.1:9/x): operation timed out"
        )));
        assert!(!is_connection_level_failure(&anyhow::anyhow!(
            "envd exec request failed: broken pipe"
        )));
        assert!(!is_connection_level_failure(&anyhow::anyhow!(
            "envd exec failed: HTTP 502 upstream connect error or disconnect"
        )));

        // 与连接无关的确定性失败 → 不可重试。
        assert!(!is_connection_level_failure(&anyhow::anyhow!(
            "envd exec: 30s 内没收到 start 事件——网关没有把 Start 响应流式返回"
        )));
        assert!(!is_connection_level_failure(&anyhow::anyhow!(
            "spawn: empty argv"
        )));
    }

    /// 5. envd 活着 → 同一个数据面重试一次就成功，不重建。
    #[test]
    fn retry_once_on_same_env_when_envd_alive() {
        let env = fake_env(&closed_port_url());
        let calls = Cell::new(0u32);
        let recovered = Cell::new(false);

        let result: Result<&str> = with_self_heal(
            true,
            &env,
            || true,
            None,
            |_env| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Err(anyhow::anyhow!("envd exec request failed: connection refused"))
                } else {
                    Ok("ok")
                }
            },
        );
        let _ = recovered;

        assert_eq!(result.unwrap(), "ok");
        assert_eq!(calls.get(), 2, "只重试一次");
    }

    /// 6. envd 死了 → 走 recovery 回调，并用**新环境**重试成功。
    #[test]
    fn retry_once_on_rebuilt_env_when_envd_dead() {
        let env = fake_env(&closed_port_url());
        let rebuilt_env: Arc<dyn Environment> = Arc::new(fake_env(&closed_port_url()));
        let expected_url = rebuilt_env.envd_url().unwrap();
        let calls = Cell::new(0u32);
        let recovered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_rebuilt = Cell::new(false);

        let recovery: RecoveryFn = {
            let rebuilt_env = rebuilt_env.clone();
            let recovered = recovered.clone();
            Arc::new(move || {
                recovered.store(true, Ordering::SeqCst);
                Some(rebuilt_env.clone())
            })
        };

        let result: Result<&str> = with_self_heal(
            true,
            &env,
            || false,
            Some(&recovery),
            |current| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Err(anyhow::anyhow!("envd exec request failed: connection refused"))
                } else {
                    saw_rebuilt.set(current.envd_url().as_deref() == Some(expected_url.as_str()));
                    Ok("ok")
                }
            },
        );

        assert_eq!(result.unwrap(), "ok");
        assert_eq!(calls.get(), 2);
        assert!(
            recovered.load(Ordering::SeqCst),
            "判死必须走重建回调"
        );
        assert!(saw_rebuilt.get(), "重试必须用重建后的环境");
    }

    /// 7. `retryable = false`（桌面写操作）→ **照样探测**，只是不重放。
    #[test]
    fn opt_out_still_probes_but_never_replays() {
        let env = fake_env(&closed_port_url());
        let calls = Cell::new(0u32);
        let probed = Cell::new(false);

        let result: Result<&str> = with_self_heal(
            false,
            &env,
            || {
                probed.set(true);
                true
            },
            None,
            |_env| {
                calls.set(calls.get() + 1);
                Err(anyhow::anyhow!("envd exec request failed: connection refused"))
            },
        );

        assert!(result.is_err());
        assert!(probed.get(), "探测（恢复）与 retryable 无关，必须执行");
        assert_eq!(calls.get(), 1, "opt-out 时一次都不许重放");
    }

    /// 7b. `retryable = false` + envd 死了 → 照样重建（否则缓存一直指着尸体，
    /// 之后每次点击都失败），但不重放；重建提示**不能**被静默。
    #[test]
    fn opt_out_recovers_without_replay_and_surfaces_rebuild() {
        let conv = "conv-self-heal-opt-out-rebuild";
        let _ = crate::env::session_env::take_rebuilt_flag(conv);
        let env = fake_env(&closed_port_url());
        let rebuilt_env: Arc<dyn Environment> = Arc::new(fake_env(&closed_port_url()));
        let calls = Cell::new(0u32);
        let recovered = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let recovery: RecoveryFn = {
            let rebuilt_env = rebuilt_env.clone();
            let recovered = recovered.clone();
            Arc::new(move || {
                recovered.store(true, Ordering::SeqCst);
                // 模拟 `rebuild_env`：重建在「暂存」标记下打标。
                crate::env::session_env::with_deferred_rebuild(|| {
                    crate::env::session_env::note_rebuilt_for_test(conv)
                });
                Some(rebuilt_env.clone())
            })
        };

        let result: Result<&str> = with_self_heal(
            false,
            &env,
            || false,
            Some(&recovery),
            |_env| {
                calls.set(calls.get() + 1);
                Err(anyhow::anyhow!("envd exec request failed: connection refused"))
            },
        );

        assert!(result.is_err(), "opt-out 时连接级失败只能报错");
        assert!(
            recovered.load(Ordering::SeqCst),
            "判死必须重建——缓存不能继续指着死 envd"
        );
        assert_eq!(calls.get(), 1, "opt-out 不重放");
        assert!(
            crate::env::session_env::take_rebuilt_flag(conv),
            "这次失败没被重放覆盖：用户得知道环境被重建了"
        );
    }

    /// 7c. `retryable = true` + 重放成功 → 重建提示被静默（用户无感）。
    #[test]
    fn rebuild_notice_suppressed_when_replay_succeeds() {
        let conv = "conv-self-heal-replay-ok";
        let _ = crate::env::session_env::take_rebuilt_flag(conv);
        let env = fake_env(&closed_port_url());
        let healed: Arc<dyn Environment> = Arc::new(fake_env(&closed_port_url()));
        let calls = Cell::new(0u32);

        let recovery: RecoveryFn = {
            let healed = healed.clone();
            Arc::new(move || {
                crate::env::session_env::with_deferred_rebuild(|| {
                    crate::env::session_env::note_rebuilt_for_test(conv)
                });
                Some(healed.clone())
            })
        };

        let result: Result<&str> =
            with_self_heal(true, &env, || false, Some(&recovery), |_env| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Err(anyhow::anyhow!("envd exec request failed: connection refused"))
                } else {
                    Ok("ok")
                }
            });

        assert_eq!(result.unwrap(), "ok");
        assert_eq!(calls.get(), 2, "重放一次");
        assert!(
            !crate::env::session_env::take_rebuilt_flag(conv),
            "失败被重放覆盖：重建对用户不可见"
        );
    }

    /// 7d. `retryable = true` + 重放仍失败 → 错误上抛，且重建提示**不静默**。
    #[test]
    fn rebuild_notice_surfaces_when_replay_also_fails() {
        let conv = "conv-self-heal-replay-failed";
        let _ = crate::env::session_env::take_rebuilt_flag(conv);
        let env = fake_env(&closed_port_url());
        let healed: Arc<dyn Environment> = Arc::new(fake_env(&closed_port_url()));
        let calls = Cell::new(0u32);

        let recovery: RecoveryFn = {
            let healed = healed.clone();
            Arc::new(move || {
                crate::env::session_env::with_deferred_rebuild(|| {
                    crate::env::session_env::note_rebuilt_for_test(conv)
                });
                Some(healed.clone())
            })
        };

        let result: Result<&str> =
            with_self_heal(true, &env, || false, Some(&recovery), |_env| {
                calls.set(calls.get() + 1);
                Err(anyhow::anyhow!("envd exec request failed: connection refused"))
            });

        assert!(result.is_err(), "重放也失败就是真失败");
        assert_eq!(calls.get(), 2, "原调用 + 重放各一次");
        assert!(
            crate::env::session_env::take_rebuilt_flag(conv),
            "用户看到失败，也该看到环境被重置过"
        );
    }

    /// 8. 非连接级失败 / 没有 recovery 回调 → 原样返回，不探测、不恢复、不重放。
    #[test]
    fn no_retry_for_deterministic_failure_or_missing_recovery() {
        let env = fake_env(&closed_port_url());

        let calls = Cell::new(0u32);
        let probed = Cell::new(0u32);
        let result: Result<&str> = with_self_heal(
            true,
            &env,
            || {
                probed.set(probed.get() + 1);
                true
            },
            None,
            |_env| {
                calls.set(calls.get() + 1);
                Err(anyhow::anyhow!("缺少 command"))
            },
        );
        assert!(result.is_err());
        assert_eq!(calls.get(), 1);
        assert_eq!(probed.get(), 0, "非连接级失败不探测");

        let calls = Cell::new(0u32);
        let result: Result<&str> = with_self_heal(
            true,
            &env,
            || false,
            None,
            |_env| {
                calls.set(calls.get() + 1);
                Err(anyhow::anyhow!("envd exec request failed: connection refused"))
            },
        );
        assert!(result.is_err(), "没人能重建就只能报错");
        assert_eq!(calls.get(), 1);
    }

    /// 9. 重建后的重试里再失败 → 不再探测 / 重建（否则可以无限嵌套）。
    #[test]
    fn retry_attempt_never_heals_again() {
        let env = fake_env(&closed_port_url());
        let probed = Cell::new(0u32);
        let nested: Cell<Option<bool>> = Cell::new(None);

        let result: Result<&str> = with_self_heal(
            true,
            &env,
            || {
                probed.set(probed.get() + 1);
                true
            },
            None,
            |current| {
                // 重试里再调一次自愈出口：它必须直接跑一遍、不再探测。
                nested.set(Some(is_retry_attempt()));
                let _ = current;
                Err(anyhow::anyhow!("envd exec request failed: connection refused"))
            },
        );

        assert!(result.is_err());
        assert_eq!(nested.get(), Some(true), "重试里必须看得到重试标记");
        assert_eq!(probed.get(), 1, "只探测一次");
    }

    /// 10. 执行前与拼提示词路径只做便宜检查：假 envd 必须**零请求**。
    #[test]
    fn cheap_alive_check_never_touches_envd() {
        let (url, hits) = spawn_fake_envd(FakeMode::Healthy);
        let env = fake_env(&url);
        assert!(env.is_alive_cheap(), "容器在跑就是便宜判定为活");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "执行前 / 拼提示词的存活检查绝不能发 envd 请求"
        );
    }

    /// 执行路径的存活检查会真的探一次 envd。
    #[test]
    fn execution_alive_check_probes_envd() {
        let (url, hits) = spawn_fake_envd(FakeMode::Healthy);
        let env = fake_env(&url);
        assert!(env.is_alive_for_execution());
        assert!(
            hits.load(Ordering::SeqCst) >= 1,
            "执行路径的存活检查必须探 envd"
        );
    }

    /// 11. 数据面出口覆盖 `exec`：连接级失败 + 重建 → 重试成功。
    #[test]
    fn data_plane_exec_recovers_after_rebuild() {
        let dead = fake_env(&closed_port_url());
        let (url, _hits) = spawn_fake_envd(FakeMode::Healthy);
        let healed: Arc<dyn Environment> = Arc::new(fake_env(&url));

        let result = dead
            .with_recovery(Arc::new(move || Some(healed.clone())))
            .exec(
                &["git".to_string(), "status".to_string()],
                crate::env::ExecOptions::new().with_cwd("/home/pointer/.pointer"),
            );

        let out = result.expect("重建后必须重试成功");
        assert_eq!(out.status, 0, "假 envd 的 Start 流是 exit 0");
        assert_eq!(out.stdout_str(), "on branch main\n");
    }

    /// 11b. 自愈后**旧实例原地换到新端点**：同一环境的副本（回合快照 / 线程槽）
    ///      后续操作直接走新 envd，不再反复探测旧端口 / 重建（自愈循环回归）。
    #[test]
    fn recovered_endpoint_is_adopted_in_place_for_later_calls() {
        let env = fake_env(&closed_port_url());
        let peer = env.clone();
        let (url, hits) = spawn_fake_envd(FakeMode::Healthy);
        let healed: Arc<dyn Environment> = Arc::new(fake_env(&url));
        let recoveries = Arc::new(AtomicUsize::new(0));
        let counter = recoveries.clone();

        let env = env.with_recovery(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Some(healed.clone())
        }));

        let out = env
            .exec(
                &["git".to_string(), "status".to_string()],
                crate::env::ExecOptions::new().with_cwd("/home/pointer/.pointer"),
            )
            .expect("重建后必须重试成功");
        assert_eq!(out.status, 0);
        assert_eq!(
            env.envd_url().as_deref(),
            Some(url.as_str()),
            "旧实例必须原地切到新端点"
        );
        assert_eq!(
            peer.envd_url().as_deref(),
            Some(url.as_str()),
            "同一环境的副本必须一起看到新端点"
        );
        assert_eq!(recoveries.load(Ordering::SeqCst), 1);

        let hits_before = hits.load(Ordering::SeqCst);
        env.exec(
            &["git".to_string(), "status".to_string()],
            crate::env::ExecOptions::new().with_cwd("/home/pointer/.pointer"),
        )
        .expect("后续操作应直接走新端点");
        assert_eq!(
            recoveries.load(Ordering::SeqCst),
            1,
            "后续操作不应再触发恢复（否则就是自愈循环）"
        );
        assert!(hits.load(Ordering::SeqCst) > hits_before);
    }

    /// 12. 数据面出口覆盖文件读：连接级失败 + 重建 → 重试成功。
    #[test]
    fn data_plane_read_file_recovers_after_rebuild() {
        let dead = fake_env(&closed_port_url());
        let (url, _hits) = spawn_fake_envd(FakeMode::Healthy);
        let healed: Arc<dyn Environment> = Arc::new(fake_env(&url));

        let bytes = dead
            .with_recovery(Arc::new(move || Some(healed.clone())))
            .read_file(std::path::Path::new("/home/pointer/.pointer/notes.md"))
            .expect("重建后必须重试成功");
        assert_eq!(bytes, b"ok");
    }

    /// 13. 数据面出口覆盖文件写：连接级失败 + 重建 → 重试成功。
    #[test]
    fn data_plane_write_file_recovers_after_rebuild() {
        let dead = fake_env(&closed_port_url());
        let (url, _hits) = spawn_fake_envd(FakeMode::Healthy);
        let healed: Arc<dyn Environment> = Arc::new(fake_env(&url));

        dead.with_recovery(Arc::new(move || Some(healed.clone())))
            .write_file(std::path::Path::new("/home/pointer/.pointer/out.md"), b"hello")
            .expect("重建后必须重试成功");
    }

    /// 14. 桌面写操作（`retryable=false`）在数据面出口：**不重放**，但 envd 判死后
    ///     照样重建——否则缓存继续指着死 envd，之后每次点击都失败。
    #[test]
    fn data_plane_exec_opt_out_recovers_without_replay() {
        let dead = fake_env(&closed_port_url());
        let (url, hits) = spawn_fake_envd(FakeMode::Healthy);
        let healed: Arc<dyn Environment> = Arc::new(fake_env(&url));
        let rebuilt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let recovered = rebuilt.clone();

        let result = dead
            .with_recovery(Arc::new(move || {
                recovered.store(true, Ordering::SeqCst);
                Some(healed.clone())
            }))
            .exec(
                &["xdotool".to_string(), "click".to_string(), "1".to_string()],
                crate::env::ExecOptions::new().without_retry(),
            );

        assert!(result.is_err(), "opt-out 时连接级失败只能报错");
        assert!(
            rebuilt.load(Ordering::SeqCst),
            "opt-out 也要重建：缓存不能继续指着死 envd"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "不该有任何请求打到新环境（点击不能重放）"
        );
    }

    /// 15. 已经收到输出后流断开 → **不是** Err，因此根本不会进重试分支。
    ///
    /// 数据面的 exec 只有「一个字节都没收到」才返回 Err；中途断开按 Ok 返回
    /// （`status=-1` + 已收到的输出），重放副作用的机会在结构上就不存在。
    /// `hits == 1` 是这条的硬证据：整个调用只发了一次 `Process/Start`，没有
    /// 探测 `/health`，也就没有重试。
    #[test]
    fn partial_output_returns_ok_so_no_retry_is_possible() {
        let (url, hits) = spawn_fake_envd(FakeMode::TruncatedStream);
        let env = fake_env(&url).with_recovery(Arc::new(|| None::<Arc<dyn Environment>>));

        let out = env
            .exec(
                &["git".to_string(), "status".to_string()],
                crate::env::ExecOptions::new(),
            )
            .expect("已经收到输出 → Ok（不是 Err）");

        assert_eq!(out.status, -1, "流断开 → 没有 end 事件，按 -1 收尾");
        assert_eq!(out.stdout_str(), "partial\n", "已收到的输出必须保留");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "只发了一次请求：没有探测、没有重试"
        );
    }

    /// 16. 连接级失败 + **没有恢复回调** → 错误文本追加「环境不可用」指引，
    ///     且原文仍排在最前面（它才是排查依据）。
    #[test]
    fn unrecovered_connection_failure_without_recovery_hook_is_marked() {
        let env = fake_env(&closed_port_url());
        let original = "envd exec request failed: error sending request for url \
                        (http://127.0.0.1:33167/process.Process/Start): \
                        error trying to connect: tcp connect error: Connection refused";

        let result: Result<&str> = with_self_heal(true, &env, || false, None, |_env| {
            Err(anyhow::anyhow!("{original}"))
        });
        let text = format!("{}", result.unwrap_err());

        assert!(
            text.starts_with(original),
            "原文必须原样排在最前：{text}"
        );
        assert!(
            text.contains(ENV_UNAVAILABLE_HINT),
            "恢复失败必须告诉模型别再重试：{text}"
        );
        assert_eq!(
            text.matches("[environment unavailable]").count(),
            1,
            "指引只出现一次：{text}"
        );
    }

    /// 17. 连接级失败 + 重建失败（recovery 返回 None）→ 同样追加指引。
    #[test]
    fn unrecovered_connection_failure_when_rebuild_fails_is_marked() {
        let env = fake_env(&closed_port_url());
        let attempts = Cell::new(0u32);
        let recovery: RecoveryFn = Arc::new(|| None);

        let result: Result<&str> = with_self_heal(
            true,
            &env,
            || false,
            Some(&recovery),
            |_env| {
                attempts.set(attempts.get() + 1);
                Err(anyhow::anyhow!(
                    "envd exec request failed: connection refused"
                ))
            },
        );
        let text = format!("{}", result.unwrap_err());

        assert_eq!(attempts.get(), 1, "重建失败后没有环境可以重放");
        assert!(text.starts_with("envd exec request failed: connection refused"));
        assert!(text.contains(ENV_UNAVAILABLE_HINT), "{text}");
    }

    /// 18. `retryable = false` + 恢复失败 → 不重放，但**要**追加指引
    ///     （这次点击确实失败了，而且环境换不掉）。
    #[test]
    fn opt_out_with_failed_recovery_is_marked() {
        let env = fake_env(&closed_port_url());
        let attempts = Cell::new(0u32);
        let recovery: RecoveryFn = Arc::new(|| None);

        let result: Result<&str> = with_self_heal(
            false,
            &env,
            || false,
            Some(&recovery),
            |_env| {
                attempts.set(attempts.get() + 1);
                Err(anyhow::anyhow!(
                    "envd exec request failed: connection refused"
                ))
            },
        );
        let text = format!("{}", result.unwrap_err());

        assert_eq!(attempts.get(), 1, "opt-out 不重放");
        assert!(text.contains(ENV_UNAVAILABLE_HINT), "{text}");
    }

    /// 19. 不该带指引的路径：非连接级失败、重放成功、恢复成功后重放失败。
    #[test]
    fn hint_only_attached_when_recovery_failed() {
        let env = fake_env(&closed_port_url());

        // 非连接级失败 → 原文原样。
        let result: Result<&str> = with_self_heal(true, &env, || true, None, |_env| {
            Err(anyhow::anyhow!("spawn: empty argv"))
        });
        let text = format!("{}", result.unwrap_err());
        assert_eq!(text, "spawn: empty argv", "非连接级失败不许改文案");

        // 重放成功 → Ok，用户无感。
        let calls = Cell::new(0u32);
        let result: Result<&str> = with_self_heal(true, &env, || true, None, |_env| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err(anyhow::anyhow!("envd exec request failed: connection refused"))
            } else {
                Ok("ok")
            }
        });
        assert_eq!(result.unwrap(), "ok");

        // 恢复成功（重建出环境）但重放仍失败 → 环境是换过的，不是「不可用」。
        let healed: Arc<dyn Environment> = Arc::new(fake_env(&closed_port_url()));
        let recovery: RecoveryFn = Arc::new(move || Some(healed.clone()));
        let result: Result<&str> =
            with_self_heal(true, &env, || false, Some(&recovery), |_env| {
                Err(anyhow::anyhow!("envd exec request failed: connection refused"))
            });
        let text = format!("{}", result.unwrap_err());
        assert!(
            !text.contains(ENV_UNAVAILABLE_HINT),
            "重建成功过就不该说「恢复失败」：{text}"
        );
    }

    /// 20. 指引是幂等的：已经带指引的错误不会被再叠一遍。
    #[test]
    fn env_unavailable_hint_is_idempotent() {
        let once = mark_env_unavailable(anyhow::anyhow!("boom"));
        let twice = mark_env_unavailable(once);
        let text = format!("{twice}");
        assert!(text.starts_with("boom"));
        assert_eq!(text.matches("[environment unavailable]").count(), 1, "{text}");
    }

    /// 21. 数据面出口端到端：envd 死掉且没人能重建 → 工具层拿到的就是带指引的文本。
    #[test]
    fn data_plane_exec_reports_env_unavailable_when_unrecoverable() {
        let dead = fake_env(&closed_port_url());

        let err = dead
            .exec(
                &["git".to_string(), "status".to_string()],
                crate::env::ExecOptions::new(),
            )
            .expect_err("envd 死了且没有 recovery 回调，只能报错");
        let text = format!("ERROR: {err}");

        assert!(text.contains("[environment unavailable]"), "{text}");
        assert!(
            text.contains("envd exec request failed"),
            "原文必须保留在指引之前：{text}"
        );
        assert!(
            text.find("envd exec request failed")
                < text.find("[environment unavailable]"),
            "原文必须排在指引前面：{text}"
        );
    }

    // ---------------------------------------------------------------- 夹具

    fn fake_env(url: &str) -> EnvdBackedEnv<NoopControl> {
        EnvdBackedEnv::new(
            NoopControl,
            EnvdEnv::stub_for_tests(EnvdEnvSpec {
                envd_url: url.to_string(),
                workspace_root: PathBuf::from("/home/pointer/.pointer/workspaces"),
                skills_root: PathBuf::from("/home/pointer/.pointer/skills"),
                home_root: PathBuf::from("/home/pointer"),
                data_root: PathBuf::from("/home/pointer/.pointer"),
                path_map: PathMap::identity(),
                kind: EnvKind::Headless,
                capabilities: Capabilities::headless(),
                enforce_guest_map: false,
                guest_os_hint: Some("Linux"),
                default_env: std::collections::BTreeMap::new(),
                guest_user: None,
            }),
        )
    }

    /// 控制面替身：容器恒在跑（存活判定只看 envd 探活）。
    #[derive(Clone)]
    struct NoopControl;

    impl SandboxControl for NoopControl {
        fn destroy(&self) -> Result<()> {
            Ok(())
        }
    }

    /// 假 envd 的行为。
    #[derive(Clone, Copy)]
    enum FakeMode {
        /// `/health` 200；`Process/Start` 回 start + data + end(0)；`/files` 200。
        Healthy,
        /// `/health` 回指定状态码。
        Http(u16),
        /// `Process/Start` 只发 start + data，然后**直接断开**（模拟中途断流）。
        TruncatedStream,
    }

    /// 最小的假 envd：按路径分派，返回够用的响应；每条连接计数（断言「零请求」用）。
    fn spawn_fake_envd(mode: FakeMode) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake envd");
        let addr = listener.local_addr().expect("fake envd addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_for_thread = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                hits_for_thread.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || serve_fake_envd(stream, mode));
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn serve_fake_envd(mut stream: TcpStream, mode: FakeMode) {
        let Some(head) = read_request_head(&mut stream) else {
            return;
        };
        let request_line = head.lines().next().unwrap_or("").to_string();
        let is_start = request_line.contains("Process/Start");

        match mode {
            FakeMode::Http(code) => {
                let _ = write!(
                    stream,
                    "HTTP/1.1 {code} nope\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
            FakeMode::Healthy | FakeMode::TruncatedStream if !is_start => {
                // `/health` 与 `/files` 都回 200 + `ok`：探活与读写都够用。
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                );
            }
            FakeMode::Healthy => {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/connect+json\r\n\
                     Transfer-Encoding: chunked\r\n\r\n"
                );
                write_connect_chunk(&mut stream, &start_frame());
                write_connect_chunk(&mut stream, &data_frame("on branch main\n"));
                write_connect_chunk(&mut stream, &end_frame(0));
                let _ = write!(stream, "0\r\n\r\n");
            }
            FakeMode::TruncatedStream => {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/connect+json\r\n\
                     Transfer-Encoding: chunked\r\n\r\n"
                );
                write_connect_chunk(&mut stream, &start_frame());
                write_connect_chunk(&mut stream, &data_frame("partial\n"));
                // 不给 end 帧、不给终止 chunk：直接断开。
            }
        }
        let _ = stream.flush();
    }

    /// 只读请求头 + 把 body 也读干净：**不读 body 就回响应然后关连接**会让
    /// `reqwest` 在「发送请求」阶段就报错（连接被对端关掉），测的就不是我们要
    /// 验的那条路径了。
    fn read_request_head(stream: &mut TcpStream) -> Option<String> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            let read = stream.read(&mut chunk).ok()?;
            if read == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..read]);
            if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
                break pos;
            }
            if buf.len() > 64 * 1024 {
                return None;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let body_start = head_end + 4;
        let length = content_length(&head).unwrap_or(0);
        while buf.len() < body_start + length {
            let read = stream.read(&mut chunk).ok()?;
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
        }
        Some(head)
    }

    fn content_length(head: &str) -> Option<usize> {
        head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse().ok()
            } else {
                None
            }
        })
    }

    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    /// 写一帧 connect 消息（chunked 编码：`<len hex>\r\n<payload>\r\n`）。
    fn write_connect_chunk(stream: &mut TcpStream, payload: &[u8]) {
        let mut framed = Vec::with_capacity(payload.len() + 5);
        framed.push(0u8);
        framed.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        framed.extend_from_slice(payload);
        let _ = write!(stream, "{:X}\r\n", framed.len());
        let _ = stream.write_all(&framed);
        let _ = write!(stream, "\r\n");
    }

    fn start_frame() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({ "event": { "start": { "pid": 4242 } } }))
            .expect("start frame")
    }

    fn data_frame(text: &str) -> Vec<u8> {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        serde_json::to_vec(&serde_json::json!({ "event": { "data": { "stdout": encoded } } }))
            .expect("data frame")
    }

    fn end_frame(code: i32) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({ "event": { "end": { "exitCode": code } } }))
            .expect("end frame")
    }

    /// 一个确定没人监听的本地端口（连接立刻被拒）。
    fn closed_port_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind probe port");
        let addr = listener.local_addr().expect("probe addr");
        drop(listener);
        format!("http://{addr}")
    }
}
