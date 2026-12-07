//! 沙箱自愈：连接级失败后的「探测 → 重试 / 重建重试」。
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
//! 等的是同一个结果却多付一倍时间。
//!
//! 重试的安全边界：只有**一个字节输出都没收到**才重试。命令跑了一半再重试会
//! 重复副作用（建单、上传、`rm`），比失败更糟。

use std::sync::atomic::{AtomicBool, Ordering};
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
        &PROBE_DELAYS,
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

/// 连接级失败标记（已小写化后匹配）。
///
/// 只收「连不上 / 连断 / 超时」这类按定义可重试的文案；`envd exec: 30s 内没收到
/// start 事件` 这类**已经发出请求**的失败不在此列——重试可能重复副作用。
const CONNECTION_FAILURE_MARKERS: &[&str] = &[
    "error sending request",
    "connection refused",
    "connection reset",
    "connection timed out",
    "tcp connect error",
    "broken pipe",
    "连接被拒",
    "连接超时",
    "连接重置",
];

/// 这条执行错误是不是「连接级失败」（值得探测 + 重试）。
pub(crate) fn is_connection_level_failure(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}").to_ascii_lowercase();
    CONNECTION_FAILURE_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
}

/// 自愈结果：重试该用哪个环境，以及是否发生了重建。
pub(crate) struct Recovery {
    pub env: Arc<dyn Environment>,
    /// `true` = 探活判定 envd 已死，走了「剔缓存 + 重建」。
    pub rebuilt: bool,
}

/// 探测结论 → 恢复动作。`probe` / `reacquire` 注入，两条分支都能单测。
///
/// - 活着：瞬时抖动，原环境直接重试；
/// - 死了：`reacquire` 内部负责剔缓存 + 重建（真实现见
///   [`recover_after_connection_failure`]）。
pub(crate) fn recover_with<P, R>(
    env: Arc<dyn Environment>,
    probe: P,
    reacquire: R,
) -> Option<Recovery>
where
    P: FnOnce() -> bool,
    R: FnOnce() -> Option<Arc<dyn Environment>>,
{
    if probe() {
        return Some(Recovery {
            env,
            rebuilt: false,
        });
    }
    reacquire().map(|env| Recovery { env, rebuilt: true })
}

/// 真实现：探测 envd → 活着复用原环境；死了剔缓存重建。
///
/// 探测走 [`super::Environment::is_alive_for_execution`]：容器还在跑 **且** envd
/// 探得通才算活。容器已经没了时探 envd 是白花 23 秒，先判容器能直接走重建。
///
/// 没有 envd 地址（local 档位）时不恢复：宿主执行没有可探测的数据面。
pub(crate) fn recover_after_connection_failure(
    env: Arc<dyn Environment>,
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: &std::path::Path,
) -> Option<Recovery> {
    let Some(envd_url) = env.envd_url().map(str::to_string) else {
        log::info!(
            "sandbox self-heal: environment has no envd url, skip conversation={conversation_id} kind={:?}",
            env.kind()
        );
        return None;
    };
    let probe_env = env.clone();
    let recovery = recover_with(
        env,
        || probe_env.is_alive_for_execution(),
        || rebuild_env(conversation_id, session_user_id, workspace_root),
    );
    match &recovery {
        Some(r) if r.rebuilt => log::info!(
            "sandbox self-heal: rebuilt environment conversation={conversation_id} kind={:?}",
            r.env.kind()
        ),
        Some(_) => log::info!(
            "sandbox self-heal: envd alive, retry same environment conversation={conversation_id}"
        ),
        None => log::warn!(
            "sandbox self-heal: recovery unavailable conversation={conversation_id} envd_url={envd_url}"
        ),
    }
    recovery
}

/// 剔缓存 + 重新取环境（会重建容器）。失败只记日志——调用方保留原始错误。
fn rebuild_env(
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: &std::path::Path,
) -> Option<Arc<dyn Environment>> {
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
            log::warn!("sandbox self-heal: rebuild failed conversation={conversation_id}: {error:#}");
            None
        }
    }
}

/// 执行一次；**连接级失败且零输出**时自愈并重试一次。
///
/// `emitted` 由调用方在每段输出时置位——有输出就不重试（重复副作用）。
/// `recover` 返回 `None` = 放弃恢复，原错误原样上抛。
///
/// `attempt` 拿到的是 `&Arc<dyn Environment>` 而不是 `&dyn`：重建后调用方要能
/// 判断「这次用的是不是新环境」（旧 ctx 里还指着死 envd）。
pub(crate) fn execute_with_self_heal_using<T, A, R>(
    env: Arc<dyn Environment>,
    emitted: &AtomicBool,
    mut attempt: A,
    recover: R,
) -> Result<T>
where
    A: FnMut(&Arc<dyn Environment>) -> Result<T>,
    R: FnOnce(Arc<dyn Environment>) -> Option<Recovery>,
{
    let err = match attempt(&env) {
        Ok(value) => return Ok(value),
        Err(err) => err,
    };
    if emitted.load(Ordering::SeqCst) {
        log::info!("sandbox self-heal: no retry (output already produced) err={err:#}");
        return Err(err);
    }
    if !is_connection_level_failure(&err) {
        log::info!("sandbox self-heal: no retry (not a connection failure) err={err:#}");
        return Err(err);
    }
    log::warn!("sandbox self-heal: connection-level failure, probing err={err:#}");
    let Some(recovery) = recover(env) else {
        log::warn!("sandbox self-heal: no recovery, surfacing original error err={err:#}");
        return Err(err);
    };
    log::info!(
        "sandbox self-heal: retrying once rebuilt={} kind={:?}",
        recovery.rebuilt,
        recovery.env.kind()
    );
    match attempt(&recovery.env) {
        Ok(value) => {
            log::info!(
                "sandbox self-heal: retry succeeded rebuilt={}",
                recovery.rebuilt
            );
            Ok(value)
        }
        Err(retry_err) => {
            log::warn!(
                "sandbox self-heal: retry failed rebuilt={} err={retry_err:#}",
                recovery.rebuilt
            );
            Err(retry_err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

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

        let (url, _hits) = spawn_fake_envd("503 Service Unavailable");
        assert_eq!(probe_health_once(&url), Err(ProbeFailure::Http(503)));

        let (url, _hits) = spawn_fake_envd("200 OK");
        assert_eq!(probe_health_once(&url), Ok(()));
    }

    /// 只有连接级失败才重试：`envd exec: 30s 内没收到 start 事件` 不重试。
    #[test]
    fn connection_level_classifier_matches_only_connection_text() {
        assert!(is_connection_level_failure(&anyhow::anyhow!(
            "envd spawn 失败: error sending request for url (http://127.0.0.1:9/process.Process/Start): error trying to connect: tcp connect error: Connection refused"
        )));
        assert!(!is_connection_level_failure(&anyhow::anyhow!(
            "envd spawn: 30s 内没收到 start 事件——网关没有把 Start 响应流式返回"
        )));
        assert!(!is_connection_level_failure(&anyhow::anyhow!(
            "spawn: empty argv"
        )));
    }

    fn fake_env(url: &str) -> Arc<dyn Environment> {
        struct NoopControl;
        impl SandboxControl for NoopControl {
            fn destroy(&self) -> Result<()> {
                Ok(())
            }
        }
        Arc::new(EnvdBackedEnv::new(
            NoopControl,
            EnvdEnv::stub_for_tests(EnvdEnvSpec {
                envd_url: url.to_string(),
                workspace_root: PathBuf::from("/data/workspaces"),
                skills_root: PathBuf::from("/home/pointer/.pointer/skills"),
                home_root: PathBuf::from("/home/pointer"),
                data_root: PathBuf::from("/data"),
                path_map: PathMap::identity(),
                kind: EnvKind::Headless,
                capabilities: Capabilities::headless(),
                enforce_guest_map: false,
                guest_os_hint: Some("Linux"),
                default_env: std::collections::BTreeMap::new(),
            }),
        ))
    }

    /// 4 / 8. 执行前与拼提示词路径只做便宜检查：假 envd 必须**零请求**。
    #[test]
    fn cheap_alive_check_never_touches_envd() {
        let (url, hits) = spawn_fake_envd("200 OK");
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
        let (url, hits) = spawn_fake_envd("200 OK");
        let env = fake_env(&url);
        assert!(env.is_alive_for_execution());
        assert!(
            hits.load(Ordering::SeqCst) >= 1,
            "执行路径的存活检查必须探 envd"
        );
    }

    /// 5. 连接级失败 + envd 活着 → 重试一次成功，且没有重建。
    #[test]
    fn retry_once_when_envd_still_alive() {
        let env = fake_env("http://127.0.0.1:9");
        let emitted = AtomicBool::new(false);
        let calls = Cell::new(0u32);
        let recovered = RefCell::new(Vec::new());

        let result: Result<&str> = execute_with_self_heal_using(
            env.clone(),
            &emitted,
            |_env| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Err(anyhow::anyhow!(
                        "envd spawn 失败: error sending request: tcp connect error: Connection refused"
                    ))
                } else {
                    Ok("ok")
                }
            },
            |_env| {
                recovered.borrow_mut().push(false);
                Some(Recovery {
                    env,
                    rebuilt: false,
                })
            },
        );

        assert_eq!(result.unwrap(), "ok");
        assert_eq!(calls.get(), 2, "只重试一次");
        assert_eq!(recovered.borrow().as_slice(), &[false]);
    }

    /// 6. 连接级失败 + envd 死了 → 重建后重试一次成功。
    #[test]
    fn retry_once_after_rebuild_when_envd_dead() {
        let env = fake_env("http://127.0.0.1:9");
        let rebuilt_env = fake_env("http://127.0.0.1:8");
        let emitted = AtomicBool::new(false);
        let calls = Cell::new(0u32);
        let saw_rebuilt_env = Cell::new(false);

        let result: Result<&str> = execute_with_self_heal_using(
            env.clone(),
            &emitted,
            |current| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Err(anyhow::anyhow!("envd exec request failed: connection refused"))
                } else {
                    saw_rebuilt_env.set(current.envd_url() == Some("http://127.0.0.1:8"));
                    Ok("ok")
                }
            },
            |_env| {
                Some(Recovery {
                    env: rebuilt_env,
                    rebuilt: true,
                })
            },
        );

        assert_eq!(result.unwrap(), "ok");
        assert_eq!(calls.get(), 2);
        assert!(saw_rebuilt_env.get(), "重试必须用重建后的环境");
    }

    /// 7. 已经收到输出后再失败 → 不重试（重复副作用比失败更糟）。
    #[test]
    fn no_retry_after_output_was_emitted() {
        let env = fake_env("http://127.0.0.1:9");
        let emitted = AtomicBool::new(true);
        let calls = Cell::new(0u32);
        let recovered = Cell::new(false);

        let result: Result<&str> = execute_with_self_heal_using(
            env.clone(),
            &emitted,
            |_env| {
                calls.set(calls.get() + 1);
                Err(anyhow::anyhow!("error sending request: Connection refused"))
            },
            |_env| {
                recovered.set(true);
                Some(Recovery {
                    env,
                    rebuilt: false,
                })
            },
        );

        assert!(result.is_err());
        assert_eq!(calls.get(), 1, "有输出就不许重试");
        assert!(!recovered.get(), "有输出时不该去探测 / 重建");
    }

    /// 非连接级失败也不重试。
    #[test]
    fn no_retry_for_deterministic_failure() {
        let env = fake_env("http://127.0.0.1:9");
        let emitted = AtomicBool::new(false);
        let calls = Cell::new(0u32);

        let result: Result<&str> = execute_with_self_heal_using(
            env.clone(),
            &emitted,
            |_env| {
                calls.set(calls.get() + 1);
                Err(anyhow::anyhow!("缺少 command"))
            },
            |_env| None,
        );

        assert!(result.is_err());
        assert_eq!(calls.get(), 1);
    }

    /// `recover_with`：探测活着 → 复用原环境；死了 → 走重建。
    #[test]
    fn recover_with_chooses_retry_or_rebuild() {
        let env = fake_env("http://127.0.0.1:9");
        let alive = recover_with(env.clone(), || true, || unreachable!("活着不该重建"));
        let alive = alive.expect("alive 分支必须有结果");
        assert!(!alive.rebuilt);
        assert_eq!(alive.env.envd_url(), Some("http://127.0.0.1:9"));

        let rebuilt_env = fake_env("http://127.0.0.1:8");
        let rebuilt = recover_with(
            env.clone(),
            || false,
            || Some(rebuilt_env as Arc<dyn Environment>),
        )
        .expect("重建成功要有结果");
        assert!(rebuilt.rebuilt);
        assert_eq!(rebuilt.env.envd_url(), Some("http://127.0.0.1:8"));

        assert!(
            recover_with(env, || false, || None).is_none(),
            "重建失败 = 放弃恢复"
        );
    }

    /// 没有 envd 地址（local 档位 / 无数据面）时不恢复。
    #[test]
    fn recovery_skipped_without_envd_url() {
        let env: Arc<dyn Environment> = crate::env::test_denied_env();
        assert!(env.envd_url().is_none(), "夹具没有 envd 数据面");
        assert!(
            recover_after_connection_failure(env, "conv-no-envd", "", std::path::Path::new("/"))
                .is_none(),
            "没有 envd 可探就不能自愈"
        );
    }

    /// 真实现走通「envd 活着 → 复用原环境重试」这一支（1s 等待 + 一次探活）。
    #[test]
    fn recover_after_connection_failure_keeps_env_when_envd_alive() {
        let (url, hits) = spawn_fake_envd("200 OK");
        let env = fake_env(&url);
        let recovery = recover_after_connection_failure(
            env.clone(),
            "conv-heal-alive",
            "",
            std::path::Path::new("/data/workspaces"),
        )
        .expect("envd 活着必须能恢复");
        assert!(!recovery.rebuilt, "envd 活着不该重建");
        assert_eq!(recovery.env.envd_url(), env.envd_url());
        assert!(hits.load(Ordering::SeqCst) >= 1, "必须真的探过 envd");
    }

    /// 最小的假 envd：每条连接回一个固定状态行，并计数（断言「零请求」用）。
    fn spawn_fake_envd(status_line: &'static str) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake envd");
        let addr = listener.local_addr().expect("fake envd addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_for_thread = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                hits_for_thread.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let body = "ok";
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), hits)
    }

    /// 一个确定没人监听的本地端口（连接立刻被拒）。
    fn closed_port_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind probe port");
        let addr = listener.local_addr().expect("probe addr");
        drop(listener);
        format!("http://{addr}")
    }
}
