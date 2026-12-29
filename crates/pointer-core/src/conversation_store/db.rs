//! SQLite connection tuning aligned with Hermes `SessionDB` (WAL, write retry).

use anyhow::{anyhow, Context, Result};
use parking_lot::{Mutex, MutexGuard};
use rand::Rng;
use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub const WRITE_MAX_RETRIES: u32 = 15;
pub const WRITE_RETRY_MIN_MS: u64 = 20;
pub const WRITE_RETRY_MAX_MS: u64 = 150;
pub const CHECKPOINT_EVERY_N_WRITES: u32 = 50;

pub struct DbHandle {
    conn: Mutex<Connection>,
    write_count: AtomicU32,
}

thread_local! {
    static ACTIVE_CONNECTIONS: RefCell<Vec<*const DbHandle>> = const { RefCell::new(Vec::new()) };
}

struct CheckedConnection<'a> {
    conn: MutexGuard<'a, Connection>,
    key: *const DbHandle,
}

impl Drop for CheckedConnection<'_> {
    fn drop(&mut self) {
        ACTIVE_CONNECTIONS.with_borrow_mut(|active| {
            let index = active
                .iter()
                .position(|key| *key == self.key)
                .expect("checked connection is registered until drop");
            active.remove(index);
        });
    }
}

#[derive(Debug)]
pub(super) struct ConnTiming {
    pub wait: Duration,
    pub held: Duration,
}

impl DbHandle {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create conversation db dir {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("open conversation db {}", path.display()))?;
        apply_wal_with_fallback(&conn, "conversations.db")?;
        conn.execute_batch(
            "PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;",
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
            write_count: AtomicU32::new(0),
        })
    }

    /// Read-only wrap for profiling an existing `conversations.db` (no schema migrate).
    #[cfg(test)]
    pub(crate) fn wrap_connection(conn: Connection) -> Self {
        Self {
            conn: Mutex::new(conn),
            write_count: AtomicU32::new(0),
        }
    }

    #[track_caller]
    fn lock_checked(&self) -> Result<CheckedConnection<'_>> {
        let key = std::ptr::from_ref(self);
        if ACTIVE_CONNECTIONS.with_borrow(|active| active.contains(&key)) {
            let caller = std::panic::Location::caller();
            log::error!("conversation_store: reentrant SQLite connection access at {caller}");
            return Err(anyhow!(
                "reentrant access to the conversation database connection"
            ));
        }
        let conn = self.conn.lock();
        ACTIVE_CONNECTIONS.with_borrow_mut(|active| active.push(key));
        Ok(CheckedConnection { conn, key })
    }

    /// Keep connection work synchronous and local. Reuse `conn` for nested SQL,
    /// and return owned data before calling services, callbacks or path resolvers.
    #[track_caller]
    pub(super) fn with_conn<T>(&self, op: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let guard = self.lock_checked()?;
        op(&guard.conn)
    }

    #[track_caller]
    pub(super) fn with_conn_timed<T>(
        &self,
        op: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<(T, ConnTiming)> {
        let started = Instant::now();
        let guard = self.lock_checked()?;
        let acquired = Instant::now();
        let result = op(&guard.conn);
        drop(guard);
        let timing = ConnTiming {
            wait: acquired.duration_since(started),
            held: acquired.elapsed(),
        };
        result.map(|value| (value, timing))
    }

    #[track_caller]
    pub fn execute_write<F, T>(&self, op: F) -> Result<T>
    where
        F: Fn(&Connection) -> Result<T>,
    {
        let mut last_err = None;
        for attempt in 0..WRITE_MAX_RETRIES {
            match self.try_write(&op) {
                Ok(value) => {
                    let n = self.write_count.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_multiple_of(CHECKPOINT_EVERY_N_WRITES) {
                        self.try_wal_checkpoint();
                    }
                    return Ok(value);
                }
                Err(e) => {
                    if is_sqlite_busy(&e) && attempt + 1 < WRITE_MAX_RETRIES {
                        last_err = Some(e);
                        let sleep_ms =
                            rand::thread_rng().gen_range(WRITE_RETRY_MIN_MS..=WRITE_RETRY_MAX_MS);
                        thread::sleep(Duration::from_millis(sleep_ms));
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("database is locked after max retries")))
    }

    #[track_caller]
    fn try_write<F, T>(&self, op: &F) -> Result<T>
    where
        F: Fn(&Connection) -> Result<T>,
    {
        self.with_conn(|conn| {
            let transaction = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            match op(&transaction) {
                Ok(value) => {
                    transaction.commit()?;
                    Ok(value)
                }
                Err(err) => {
                    if let Err(rollback_err) = transaction.rollback() {
                        log::warn!("conversation_store: rollback failed: {rollback_err}");
                    }
                    Err(err)
                }
            }
        })
    }

    fn try_wal_checkpoint(&self) {
        let checkpoint_t = Instant::now();
        let result = self.with_conn_timed(|conn| {
            Ok(conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((
                    r.get::<_, i32>(0)?,
                    r.get::<_, i32>(1)?,
                    r.get::<_, i32>(2)?,
                ))
            })?)
        });
        match result {
            Ok(((busy, log_pages, checkpointed), timing)) => {
                // Runs inline in `execute_write`, so a slow checkpoint would otherwise be
                // charged to whichever write happened to be the 50th.
                crate::logging::log_phase_elapsed_extra(
                    "db_wal_checkpoint",
                    "-",
                    checkpoint_t.elapsed().as_millis(),
                    &format!(
                    "lock_wait_ms={} busy={busy} log_pages={log_pages} checkpointed={checkpointed}",
                    timing.wait.as_millis()
                ),
                );
                if log_pages > 0 {
                    log::debug!(
                        "conversation_store: WAL checkpoint {checkpointed}/{log_pages} pages"
                    );
                }
            }
            Err(err) => log::warn!("conversation_store: WAL checkpoint failed: {err:#}"),
        }
    }
}

fn is_sqlite_busy(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn apply_wal_with_fallback(conn: &Connection, label: &str) -> Result<()> {
    match conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0)) {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => Ok(()),
        Ok(_) => Ok(()),
        Err(err) => {
            let msg = err.to_string().to_ascii_lowercase();
            if msg.contains("disk i/o")
                || msg.contains("readonly")
                || msg.contains("unable to open")
                || msg.contains("not supported")
            {
                log::warn!("{label}: WAL unavailable ({err}); falling back to journal_mode=DELETE");
                conn.execute_batch("PRAGMA journal_mode=DELETE")?;
                Ok(())
            } else {
                Err(err.into())
            }
        }
    }
}
