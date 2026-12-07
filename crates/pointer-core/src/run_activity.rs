//! 进程内「哪些对话回合正在跑」的登记表。
//!
//! 空闲清扫要回答一个问题：**这个用户现在有回合在跑吗**。答案决定容器能不能收掉，
//! 而「有回合在跑时绝对不能销毁」是硬要求。
//!
//! runs 表是持久化的（`conversation_store::runs`），但清扫跑在普通线程里，不该为了
//! 一次判断去查库、也不该依赖某个 `AppState` 实例。这里只在 runner 的生命周期内维护
//! 一份内存计数：进 [`TurnGuard::enter`] 加一，guard 掉落（正常结束、panic、任务被
//! abort 都算）减一。
//!
//! 计数而不是布尔：同一会话可能同时有多个 run（排队 + 取消中的旧 run）。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

fn active_turns() -> &'static Mutex<HashMap<String, usize>> {
    static TURNS: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    TURNS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 回合存活凭证：进入即登记，掉落即注销。
pub struct TurnGuard {
    conversation_id: String,
}

impl TurnGuard {
    pub fn enter(conversation_id: &str) -> Self {
        let id = conversation_id.trim();
        if !id.is_empty() {
            if let Ok(mut map) = active_turns().lock() {
                *map.entry(id.to_string()).or_insert(0) += 1;
            }
        }
        Self {
            conversation_id: id.to_string(),
        }
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        if self.conversation_id.is_empty() {
            return;
        }
        if let Ok(mut map) = active_turns().lock() {
            let Some(count) = map.get_mut(&self.conversation_id) else {
                return;
            };
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(&self.conversation_id);
            }
        }
    }
}

/// 该会话当前有没有回合在跑。
pub fn has_active_turn(conversation_id: &str) -> bool {
    let id = conversation_id.trim();
    if id.is_empty() {
        return false;
    }
    active_turns()
        .lock()
        .map(|map| map.get(id).copied().unwrap_or(0) > 0)
        .unwrap_or(false)
}

/// 摘掉某个会话的登记（会话删除时用）。
///
/// 删除的会话不会再有回合，残留计数会让共享容器一直被判成「在用」，空闲清扫
/// 永远等不到。正常路径上 guard 掉落就已经清零，这里只是兜住漏网的计数。
pub fn forget(conversation_id: &str) {
    let id = conversation_id.trim();
    if id.is_empty() {
        return;
    }
    if let Ok(mut map) = active_turns().lock() {
        map.remove(id);
    }
}

/// 有回合在跑的会话数（诊断用）。
pub fn active_conversation_count() -> usize {
    active_turns().lock().map(|map| map.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_marks_and_unmarks() {
        let conv = format!("conv-run-activity-{}", uuid::Uuid::new_v4());
        assert!(!has_active_turn(&conv));
        {
            let _guard = TurnGuard::enter(&conv);
            assert!(has_active_turn(&conv));
        }
        assert!(!has_active_turn(&conv));
    }

    #[test]
    fn nested_guards_keep_turn_alive_until_last_drop() {
        let conv = format!("conv-run-activity-nested-{}", uuid::Uuid::new_v4());
        let first = TurnGuard::enter(&conv);
        let second = TurnGuard::enter(&conv);
        drop(first);
        assert!(has_active_turn(&conv), "还有一个 run 在跑就不能算结束");
        drop(second);
        assert!(!has_active_turn(&conv));
    }

    #[test]
    fn blank_conversation_is_ignored() {
        let before = active_conversation_count();
        let guard = TurnGuard::enter("   ");
        assert!(!has_active_turn("   "));
        drop(guard);
        assert_eq!(active_conversation_count(), before);
    }
}
