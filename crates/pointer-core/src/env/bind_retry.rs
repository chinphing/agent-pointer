//! 环境绑定的自动重试：只覆盖「还没产生副作用」的那一段。
//!
//! 回合开始时容器 / 引擎可能瞬时不可用（引擎假活、创建超时、连接被拒）。
//! 这个阶段本轮**什么都没做**，重试是纯的；一旦工具跑过（建单、上传），
//! 重试就是重复提交，比失败更糟。所以重试只包住
//! [`super::session_env::resolve_turn_session`] 这一处，工具调用不重试。
//!
//! 不可重试的确定性错误（配置缺失、用户无法确定、挂载计划不完整、校验失败）
//! 直接失败——重试只会把同一句错误重复三遍再报给用户。

use std::future::Future;
use std::time::Duration;

use anyhow::Result;

use super::docker::{DockerEngineUnresponsive, DockerTimeout};

/// 环境绑定最多尝试几次：首次 + 2 次重试。
pub(crate) const ENV_BIND_MAX_ATTEMPTS: u32 = 3;

/// 第 N 次失败后等多久再试（`[2s, 4s, 8s]`）。
///
/// 只有**还会再试**时才睡；第 3 次失败后不再等，所以 8s 这一档留给以后加次数。
pub(crate) const ENV_BIND_BACKOFF: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// 连接类瞬时失败的错误文本标记（已小写化后匹配）。
///
/// 只收「连不上 / 连断 / 超时」这类按定义可重试的文案；确定性错误
/// （配置缺失、路径不存在、参数非法）不在此列。
const RETRYABLE_MESSAGE_MARKERS: &[&str] = &[
    "connection refused",
    "connection reset",
    "connection timed out",
    "operation timed out",
    "tcp connect error",
    "no route to host",
    "network is unreachable",
    "broken pipe",
    "连接被拒绝",
    "连接超时",
    "连接重置",
    "网络不可达",
];

/// 这条绑定错误是否值得重试。
///
/// 先看类型（[`DockerEngineUnresponsive`] / [`DockerTimeout`] 是引擎层明确标注的
/// 瞬时失败），再看错误链的文本是否命中连接类标记。两者都不中就是确定性错误。
pub(crate) fn is_retryable_bind_error(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if cause.downcast_ref::<DockerEngineUnresponsive>().is_some()
            || cause.downcast_ref::<DockerTimeout>().is_some()
        {
            return true;
        }
    }
    let text = format!("{err:#}").to_ascii_lowercase();
    RETRYABLE_MESSAGE_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
}

/// 重试进度文案：`正在重试连接（2/3）…`（`next` 是**即将**尝试的次序）。
pub(crate) fn retry_progress_text(next: u32, max_attempts: u32) -> String {
    format!("正在重试连接（{next}/{max_attempts}）…")
}

/// 带退避地执行一次「环境绑定」，最多 `max_attempts` 次。
///
/// - `attempt`：真正的绑定动作（同步，内部本来就是阻塞的 docker 调用）。
/// - `on_retry`：每次**决定再试之前**回调 `(刚失败的次数, 总次数, 错误)`，
///   调用方在这里记日志、发进度事件。
/// - `sleep`：退避等待，注入是为了测试不用真睡。
///
/// 全部尝试失败时，把尝试次数接在原错误文案末尾（保留原因，UI 只显示一行）。
pub(crate) async fn with_bind_retry<T, A, R, S, F>(
    max_attempts: u32,
    mut attempt: A,
    mut on_retry: R,
    mut sleep: S,
) -> Result<T>
where
    A: FnMut() -> Result<T>,
    R: FnMut(u32, u32, &anyhow::Error),
    S: FnMut(Duration) -> F,
    F: Future<Output = ()>,
{
    let max_attempts = max_attempts.max(1);
    let mut attempt_no: u32 = 1;
    loop {
        let err = match attempt() {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        let retryable = is_retryable_bind_error(&err);
        if !retryable || attempt_no >= max_attempts {
            if attempt_no == 1 {
                return Err(err);
            }
            // 次数接在**原文案末尾**：UI 只显示最外层 `to_string()`，
            // 用 `.context()` 会把「Docker 引擎未响应…」挤到第二层，用户只剩一句次数。
            let detail = format!("{err:#}");
            return Err(anyhow::anyhow!(
                "{detail}（已自动重试 {} 次，共 {} 次尝试）",
                attempt_no - 1,
                attempt_no
            ));
        }
        on_retry(attempt_no, max_attempts, &err);
        let index = (attempt_no as usize - 1).min(ENV_BIND_BACKOFF.len() - 1);
        sleep(ENV_BIND_BACKOFF[index]).await;
        attempt_no += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn engine_unresponsive() -> anyhow::Error {
        DockerEngineUnresponsive("Docker 引擎未响应（30s 无响应）；请确认 Docker 已启动".into())
            .into()
    }

    fn create_timeout() -> anyhow::Error {
        DockerTimeout("容器创建超时（30s）：pointer-x".into()).into()
    }

    async fn no_sleep(_: Duration) {}

    #[tokio::test]
    async fn retryable_error_succeeds_on_second_attempt() {
        let calls = Cell::new(0u32);
        let retries = RefCell::new(Vec::new());
        let result = with_bind_retry(
            ENV_BIND_MAX_ATTEMPTS,
            || {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Err(engine_unresponsive())
                } else {
                    Ok("bound")
                }
            },
            |failed, max, _err| retries.borrow_mut().push((failed, max)),
            no_sleep,
        )
        .await;

        assert_eq!(result.unwrap(), "bound");
        assert_eq!(calls.get(), 2, "第 2 次就该成功，不该再建环境");
        assert_eq!(retries.borrow().as_slice(), &[(1, ENV_BIND_MAX_ATTEMPTS)]);
    }

    #[tokio::test]
    async fn all_attempts_fail_reports_attempt_count() {
        let calls = Cell::new(0u32);
        let retries = Cell::new(0u32);
        let result: Result<()> = with_bind_retry(
            ENV_BIND_MAX_ATTEMPTS,
            || {
                calls.set(calls.get() + 1);
                Err(create_timeout())
            },
            |_, _, _| retries.set(retries.get() + 1),
            no_sleep,
        )
        .await;

        let err = result.unwrap_err();
        let text = format!("{err:#}");
        assert_eq!(calls.get(), ENV_BIND_MAX_ATTEMPTS);
        assert_eq!(retries.get(), ENV_BIND_MAX_ATTEMPTS - 1);
        assert!(
            text.contains("已自动重试 2 次") && text.contains("共 3 次尝试"),
            "错误里要带次数：{text}"
        );
        // 原因仍要留在同一行文案里（UI 只显示最外层）。
        assert!(text.contains("容器创建超时"), "错误里要带原因：{text}");
    }

    #[tokio::test]
    async fn deterministic_error_is_not_retried() {
        let calls = Cell::new(0u32);
        let retries = Cell::new(0u32);
        let result: Result<()> = with_bind_retry(
            ENV_BIND_MAX_ATTEMPTS,
            || {
                calls.set(calls.get() + 1);
                Err(anyhow::anyhow!("无法确定用户所属组织，请先在设置里绑定"))
            },
            |_, _, _| retries.set(retries.get() + 1),
            no_sleep,
        )
        .await;

        let err = result.unwrap_err();
        assert_eq!(calls.get(), 1, "业务错误只该尝试一次");
        assert_eq!(retries.get(), 0);
        assert!(!format!("{err:#}").contains("已自动重试"));
    }

    #[test]
    fn connection_class_errors_are_retryable() {
        let err = anyhow::anyhow!("error sending request: tcp connect error: Connection refused");
        assert!(is_retryable_bind_error(&err));
        let err = anyhow::anyhow!("挂载计划里没有 /data 对应的宿主目录");
        assert!(!is_retryable_bind_error(&err));
    }

    #[test]
    fn progress_text_names_the_upcoming_attempt() {
        assert_eq!(retry_progress_text(2, 3), "正在重试连接（2/3）…");
    }
}
