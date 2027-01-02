//! 进程内单飞（single-flight）扫描协调。
//!
//! 同一 key 的并发扫描只让一个调用方真正执行；等待者若在等待期间拿到新结果，
//! 直接复用，不再重复扫盘。显式 `force` 重扫仍会串行执行，保证能看到刚落盘的文件。
//!
//! 注意：锁是不可重入的，扫描闭包里不要再次对同一 key 调用 [`SingleFlight::run`]。

use parking_lot::Mutex;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

struct Slot<T> {
    lock: Mutex<()>,
    generation: AtomicU64,
    last: Mutex<Option<(u64, T)>>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            lock: Mutex::new(()),
            generation: AtomicU64::new(0),
            last: Mutex::new(None),
        }
    }
}

pub(crate) struct SingleFlight<K, T> {
    slots: Mutex<HashMap<K, Arc<Slot<T>>>>,
}

impl<K, T> Default for SingleFlight<K, T> {
    fn default() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }
}

impl<K, T> SingleFlight<K, T> {
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

impl<K, T> SingleFlight<K, T>
where
    K: Eq + Hash + Clone,
    T: Clone,
{
    /// 串行化同一 key 的扫描；非 `force` 调用若等待期间已有成功结果，直接复用。
    ///
    /// 失败不会写入代次：等待者会自行重试，不会把错误结果缓存给后续调用方。
    pub(crate) fn run<F>(&self, key: K, force: bool, f: F) -> anyhow::Result<T>
    where
        F: FnOnce() -> anyhow::Result<T>,
    {
        let slot = {
            let mut slots = self.slots.lock();
            slots
                .entry(key)
                .or_insert_with(|| Arc::new(Slot::default()))
                .clone()
        };
        let started_at = slot.generation.load(Ordering::Acquire);
        let _guard = slot.lock.lock();
        if !force {
            let now = slot.generation.load(Ordering::Acquire);
            if now > started_at {
                if let Some((gen, value)) = slot.last.lock().clone() {
                    if gen == now {
                        return Ok(value);
                    }
                }
            }
        }
        let value = f()?;
        let gen = slot.generation.fetch_add(1, Ordering::AcqRel) + 1;
        *slot.last.lock() = Some((gen, value.clone()));
        Ok(value)
    }
}

/// 环境缓存键：local 档位按 `home_root`；沙箱档位再带 `envd_url`
/// （guest home 都叫 `/home/pointer`，只有数据面地址能区分不同用户的沙箱）。
pub(crate) fn env_identity_key(env: &dyn crate::env::Environment) -> String {
    match env.envd_url() {
        Some(url) => format!("remote:{url}:{}", env.home_root().display()),
        None => format!("local:{}", env.home_root().display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Barrier;
    use std::time::Duration;

    #[test]
    fn concurrent_calls_for_same_key_share_one_scan() {
        let flight = Arc::new(SingleFlight::<String, usize>::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(4));

        let handles: Vec<_> = (0..4)
            .map(|_| {
                let flight = flight.clone();
                let calls = calls.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    flight
                        .run("same".to_string(), false, || {
                            calls.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(50));
                            Ok(7)
                        })
                        .unwrap()
                })
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), 7);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn force_runs_again_after_completion() {
        let flight: SingleFlight<String, usize> = SingleFlight::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let run = |force: bool| {
            let calls = calls.clone();
            flight
                .run("k".to_string(), force, move || {
                    Ok(calls.fetch_add(1, Ordering::SeqCst) + 1)
                })
                .unwrap()
        };
        assert_eq!(run(false), 1);
        assert_eq!(run(false), 2);
        assert_eq!(run(true), 3);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn error_is_not_cached_and_waiter_retries() {
        let flight: SingleFlight<String, usize> = SingleFlight::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls1 = calls.clone();
        let first = flight.run("k".to_string(), false, move || {
            calls1.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("boom")
        });
        assert!(first.is_err());
        let calls2 = calls.clone();
        let second = flight.run("k".to_string(), false, move || {
            Ok(calls2.fetch_add(1, Ordering::SeqCst) + 1)
        });
        assert_eq!(second.unwrap(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
