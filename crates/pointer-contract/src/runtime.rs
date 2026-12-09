//! 多线程 tokio runtime 的显式构造（`pointer-server` / `pointer-admin` 共用）。
//!
//! 为什么不用 `#[tokio::main]` / `Builder::new_multi_thread().enable_all()`：
//! 默认 worker 数等于 CPU 核数，而这两个进程里有大量同步阻塞调用（配置文件
//! 读写、sqlite、`Command::new`、容器 exec）。只要几个请求同时踩到同步路径，
//! 全部 worker 被占死，连 `GET /api/health` 都要排队几十秒——反代那边就是超时。
//!
//! 所以这里把两件事显式化：
//! - **worker 数固定**（默认 [`DEFAULT_WORKERS`] = 16），不随 CPU 核数变化；
//! - **阻塞线程池上限**（默认 [`DEFAULT_BLOCKING_THREADS`] = 64），配合
//!   `spawn_blocking` 把同步 IO 全部赶出 async worker。

use std::time::Duration;

/// 默认异步工作线程数。**固定值**，不随 CPU 核数变化。
pub const DEFAULT_WORKERS: usize = 16;

/// 默认阻塞线程池上限（`spawn_blocking`）。
pub const DEFAULT_BLOCKING_THREADS: usize = 64;

/// 默认普通请求超时（秒）。SSE / 长连接不受此限。
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;

/// 空闲 worker 线程保留时长（秒）。突发流量过后不必立刻销毁线程。
pub const THREAD_KEEP_ALIVE_SECS: u64 = 60;

/// 线程池规模。配置缺省时用 [`RuntimeTuning::default`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeTuning {
    pub workers: usize,
    pub blocking_threads: usize,
}

impl Default for RuntimeTuning {
    fn default() -> Self {
        Self {
            workers: DEFAULT_WORKERS,
            blocking_threads: DEFAULT_BLOCKING_THREADS,
        }
    }
}

impl RuntimeTuning {
    /// 0 会让 tokio 的 builder 直接 panic，所以入口处兜一次底。
    pub fn sanitized(self) -> Self {
        Self {
            workers: self.workers.max(1),
            blocking_threads: self.blocking_threads.max(1),
        }
    }
}

/// 按显式参数构造多线程 runtime。
///
/// `thread_name` 只影响排障时 `ps` / backtrace 里的线程名（例如
/// `pointer-worker`）。`stack_size` 为 `None` 时用 tokio 默认栈大小。
pub fn build_multi_thread(
    tuning: RuntimeTuning,
    thread_name: &str,
    stack_size: Option<usize>,
) -> std::io::Result<tokio::runtime::Runtime> {
    let tuning = tuning.sanitized();
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder
        .worker_threads(tuning.workers)
        .max_blocking_threads(tuning.blocking_threads)
        .thread_keep_alive(Duration::from_secs(THREAD_KEEP_ALIVE_SECS))
        .thread_name(thread_name)
        .enable_all();
    if let Some(stack) = stack_size {
        builder.thread_stack_size(stack);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_fixed_not_cpu_scaled() {
        let tuning = RuntimeTuning::default();
        assert_eq!(tuning.workers, 16);
        assert_eq!(tuning.blocking_threads, 64);
        assert_eq!(DEFAULT_REQUEST_TIMEOUT_SECS, 30);
    }

    #[test]
    fn zero_is_clamped_to_one() {
        let tuning = RuntimeTuning {
            workers: 0,
            blocking_threads: 0,
        }
        .sanitized();
        assert_eq!(tuning.workers, 1);
        assert_eq!(tuning.blocking_threads, 1);
    }

    /// 构造出来的 runtime 必须能跑 `spawn_blocking`——这正是改造要保住的路径。
    #[test]
    fn runtime_runs_blocking_tasks() {
        let rt = build_multi_thread(
            RuntimeTuning {
                workers: 2,
                blocking_threads: 2,
            },
            "pointer-contract-test",
            None,
        )
        .expect("runtime");
        let value = rt
            .block_on(async { tokio::task::spawn_blocking(|| 40 + 2).await.unwrap() });
        assert_eq!(value, 42);
    }
}
