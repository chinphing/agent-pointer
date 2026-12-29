use super::{build_fts_query, load_discover_windows, render_discovery, DbHandle};
use crate::conversation_store::ConversationStore;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Run only on a disposable copy. The writer deliberately uses the same
/// connection and metadata save path as a concurrent desktop IPC request.
#[test]
#[ignore = "requires a disposable conversation database copy"]
fn profile_recall_lock_scope_on_db_copy() {
    let path = std::env::var("POINTER_RECALL_PROFILE_DB_COPY").expect("set the disposable DB path");
    let target = std::env::var("POINTER_RECALL_PROFILE_CONV").expect("set a conversation id");
    let query = std::env::var("POINTER_RECALL_PROFILE_QUERY").expect("set a matching query");
    crate::conversation_store::cjk_fts::ensure_registered().unwrap();
    let store = ConversationStore {
        db: DbHandle::open(path.as_ref()).unwrap(),
    };
    let meta = store.load_meta(&target).unwrap().expect("target metadata");
    let uid = store.session_user_id(&target).unwrap();
    let fts_query = build_fts_query(&query);
    let discover = |conn: &rusqlite::Connection| {
        load_discover_windows(
            conn,
            &fts_query,
            3,
            5,
            None,
            None,
            Some(&target),
            None,
            None,
            &uid,
        )
    };
    let expected = render_discovery(store.db.with_conn(discover).unwrap(), &query);
    let expected_json: serde_json::Value = serde_json::from_str(&expected).unwrap();
    assert!(
        expected_json["count"].as_u64().unwrap() > 0,
        "query did not match"
    );

    // Both arms use identical SQL and attachment serialization. The comparison
    // isolates lock placement; it is not a replay of the old deadlocking binary.
    let mut held_render = Vec::new();
    let mut unlocked_render = Vec::new();
    std::thread::scope(|scope| {
        let (start_tx, start_rx) = mpsc::channel::<()>();
        let (save_tx, save_rx) = mpsc::channel();
        let store = &store;
        let session_user = &uid;
        scope.spawn(move || {
            for () in start_rx {
                let start = Instant::now();
                store
                    .save_meta_all_with_platform_user(
                        std::slice::from_ref(&meta),
                        Some(session_user),
                    )
                    .unwrap();
                save_tx.send(start.elapsed()).unwrap();
            }
        });
        for i in 0..40 {
            let start = Instant::now();
            let (response, timing, samples) = if i % 2 == 0 {
                let (response, timing) = store
                    .db
                    .with_conn_timed(|conn| {
                        start_tx.send(())?;
                        Ok(render_discovery(discover(conn)?, &query))
                    })
                    .unwrap();
                (response, timing, &mut held_render)
            } else {
                let (windows, timing) = store
                    .db
                    .with_conn_timed(|conn| {
                        start_tx.send(())?;
                        discover(conn)
                    })
                    .unwrap();
                (
                    render_discovery(windows, &query),
                    timing,
                    &mut unlocked_render,
                )
            };
            let elapsed = start.elapsed();
            assert_eq!(
                response, expected,
                "render placement changed search results"
            );
            let save = save_rx.recv_timeout(Duration::from_secs(30)).unwrap();
            samples.push([timing.wait, timing.held, elapsed, save]);
        }
    });

    for (mode, samples) in [
        ("render_locked", held_render),
        ("render_unlocked", unlocked_render),
    ] {
        for (i, phase) in [
            "lock_wait",
            "lock_held",
            "search_total",
            "concurrent_meta_save",
        ]
        .into_iter()
        .enumerate()
        {
            let mut values: Vec<_> = samples.iter().map(|sample| sample[i]).collect();
            values.sort_unstable();
            let p50 = values[(values.len() * 50).div_ceil(100) - 1].as_secs_f64() * 1000.0;
            let p95 = values[(values.len() * 95).div_ceil(100) - 1].as_secs_f64() * 1000.0;
            eprintln!(
                "{mode} {phase} n={} p50_ms={p50:.3} p95_ms={p95:.3}",
                values.len()
            );
        }
    }
}
