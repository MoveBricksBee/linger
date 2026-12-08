use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::*;

fn store(tag: &str) -> (PathBuf, Arc<Store>) {
    let dir = std::env::temp_dir().join(format!("linger-history-performance-{tag}-{}", gen_id("")));
    let store = Arc::new(Store::load(dir.clone()));
    store.op_append_message("s", "assistant".into(), "history".repeat(100_000), true).unwrap();
    (dir, store)
}

#[test]
fn history_performance_noop_mutations_do_not_save_the_history() {
    let (dir, store) = store("noop");
    let before = fs::read(dir.join(SESSIONS_FILE)).unwrap();
    let writes = store.persistence.lock().unwrap().writes;
    let start = Instant::now();
    for _ in 0..5 {
        store.mutate_sessions(|_| ()).unwrap();
        assert_eq!(store.discard_toolchain_grok_sessions().unwrap(), 0);
    }
    let unchanged_elapsed = start.elapsed();
    assert_eq!(store.persistence.lock().unwrap().writes, writes);
    assert_eq!(fs::read(dir.join(SESSIONS_FILE)).unwrap(), before);
    store.mutate_sessions(|s| s.sessions[0].messages[0].body.replace_range(123..124, "X")).unwrap();
    assert_eq!(store.persistence.lock().unwrap().writes, writes + 1);
    assert_eq!(Store::load(dir.clone()).snapshot().sessions, store.snapshot().sessions);
    println!("history-performance: unchanged_mutations=10 history_writes=0 elapsed_ms={:.3}", unchanged_elapsed.as_secs_f64()*1000.0);
    drop(store);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn history_performance_silent_draft_writes_history_once() {
    let (dir, store) = store("silent-draft");
    let writes = store.persistence.lock().unwrap().writes;
    let created = crate::platforms::chatgpt_native::create_session(&store, dir.to_str().unwrap(), "", "", None).unwrap();
    let id = created["sessionId"].as_str().unwrap();
    assert_eq!(store.persistence.lock().unwrap().writes, writes + 1);
    Store::load(dir.clone()).read(|data| {
        let session = data.sessions.sessions.iter().find(|row| row.id == id).unwrap();
        assert!(session.workspace_is_authoritative());
        assert_eq!(session.extra["chatgptTransport"], "silent");
        assert_eq!(session.extra["chatgptNativeState"], "idle");
        assert_eq!(session.extra["draft"], true);
    });
    drop(store);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn history_performance_active_only_mutation_uses_the_sidecar() {
    let (dir, store) = store("active-only");
    store.op_upsert_empty_session("next").unwrap();
    let writes = store.persistence.lock().unwrap().writes;
    let before = fs::read(dir.join(SESSIONS_FILE)).unwrap();
    store.mutate_sessions(|sessions| sessions.active_session_id = Some("next".into())).unwrap();
    assert_eq!(store.persistence.lock().unwrap().writes, writes);
    assert_eq!(fs::read(dir.join(SESSIONS_FILE)).unwrap(), before);
    assert_eq!(Store::load(dir.clone()).snapshot().sessions.active_session_id.as_deref(), Some("next"));
    drop(store);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn history_performance_failed_write_is_retried_without_losing_original() {
    let (dir, store) = store("retry");
    let before = fs::read(dir.join(SESSIONS_FILE)).unwrap();
    fs::create_dir(dir.join("sessions.json.tmp")).unwrap();
    assert!(store.mutate_sessions(|s| s.sessions[0].title = "after failure".into()).is_err());
    assert_eq!(fs::read(dir.join(SESSIONS_FILE)).unwrap(), before);
    fs::remove_dir(dir.join("sessions.json.tmp")).unwrap();
    store.mutate_sessions(|_| ()).unwrap();
    assert_eq!(Store::load(dir.clone()).snapshot().sessions.sessions[0].title, "after failure");
    drop(store);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn history_performance_readers_selection_and_order_survive_slow_writes() {
    let (dir, store) = store("concurrent");
    store.op_upsert_empty_session("next").unwrap();
    store.op_set_active(Some("s".into())).unwrap();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (entered_tx, entered_rx) = mpsc::channel();
    let gate_for_write = gate.clone();
    let hook_calls = std::sync::atomic::AtomicUsize::new(0);
    let dir_for_hook = dir.clone();
    store.persistence.lock().unwrap().before_write = Some(Arc::new(move || {
        if hook_calls.fetch_add(1, Ordering::SeqCst) == 1 {
            assert_eq!(Store::load(dir_for_hook.clone()).snapshot().sessions.active_session_id.as_deref(), Some("next"),
                "the first snapshot must not overwrite a selection made while it was saving");
        }
        entered_tx.send(()).unwrap();
        let (lock, ready) = &*gate_for_write;
        let open = lock.lock().unwrap();
        drop(ready.wait_while(open, |open| !*open).unwrap());
    }));
    let writer_store = store.clone();
    let first = std::thread::spawn(move || writer_store.mutate_sessions(|s| s.sessions[0].title = "first".into()));
    let entered = entered_rx.recv_timeout(Duration::from_secs(5));
    let (read_tx, read_rx) = mpsc::channel();
    let read_store = store.clone();
    let reader = std::thread::spawn(move || {
        let title = read_store.read(|d| d.sessions.sessions[0].title.clone());
        let selection = read_store.op_set_active(Some("next".into()));
        read_tx.send((title, selection)).unwrap();
    });
    // Always release and join owned threads before asserting on the outcome.
    let read_result = read_rx.recv_timeout(Duration::from_secs(2));
    let (second_tx, second_rx) = mpsc::channel();
    let second_store = store.clone();
    let second = std::thread::spawn(move || {
        let result = second_store.mutate_sessions(|s| s.sessions[0].title = "second".into());
        second_tx.send(result).unwrap();
    });
    let premature = second_rx.recv_timeout(Duration::from_millis(100));
    {
        let (lock, ready) = &*gate;
        *lock.lock().unwrap() = true;
        ready.notify_all();
    }
    let first_result = first.join().unwrap();
    reader.join().unwrap();
    second.join().unwrap();
    assert!(entered.is_ok(), "writer must reach the off-lock save boundary");
    let (title, selection) = read_result.expect("reader/selection blocked on snapshot encoding or I/O");
    assert_eq!(title, "first");
    assert!(selection.is_ok());
    assert!(premature.is_err(), "a later writer must not overtake an older write");
    first_result.unwrap();
    second_rx.recv_timeout(Duration::from_secs(1)).unwrap().unwrap();
    let restored = Store::load(dir.clone()).snapshot();
    assert_eq!(restored.sessions.sessions[0].title, "second");
    assert_eq!(restored.sessions.active_session_id.as_deref(), Some("next"));
    store.persistence.lock().unwrap().before_write = None;
    drop(store);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn history_performance_failed_selection_refresh_requires_a_retry() {
    let (dir, store) = store("sidecar-retry");
    store.op_upsert_empty_session("next").unwrap();
    store.op_set_active(Some("s".into())).unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let hook_gate = gate.clone();
    store.persistence.lock().unwrap().before_write = Some(Arc::new(move || {
        entered_tx.send(()).unwrap();
        let (lock, ready) = &*hook_gate;
        drop(ready.wait_while(lock.lock().unwrap(), |open| !*open).unwrap());
    }));
    let writer_store = store.clone();
    let writer = std::thread::spawn(move || writer_store.mutate_sessions(|s| s.sessions[0].title = "changed".into()));
    let entered = entered_rx.recv_timeout(Duration::from_secs(5));
    let selection = store.op_set_active(Some("next".into()));
    let blocked = fs::create_dir(dir.join("active-session.txt.tmp"));
    {
        let (lock, ready) = &*gate;
        *lock.lock().unwrap() = true;
        ready.notify_all();
    }
    let result = writer.join().unwrap();
    store.persistence.lock().unwrap().before_write = None;
    assert!(entered.is_ok());
    selection.unwrap();
    blocked.unwrap();
    assert!(result.is_err(), "a failed refresh must not silently confirm a stale selection");
    fs::remove_dir(dir.join("active-session.txt.tmp")).unwrap();
    store.mutate_sessions(|_| ()).unwrap();
    assert_eq!(Store::load(dir.clone()).snapshot().sessions.active_session_id.as_deref(), Some("next"));
    drop(store);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn chatgpt_lifecycle_metadata_save_preserves_concurrent_active_selection() {
    for fail_sidecar in [false, true] {
        let (dir, store) = store("lifecycle-selection");
        store.op_upsert_empty_session("next").unwrap();
        store.op_set_active(Some("s".into())).unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let hold_write = gate.clone();
        store.persistence.lock().unwrap().before_write = Some(Arc::new(move || {
            let _ = entered_tx.send(());
            let (lock, ready) = &*hold_write;
            drop(ready.wait_while(lock.lock().unwrap(), |open| !*open).unwrap());
        }));
        let writer_store = store.clone();
        let writer = std::thread::spawn(move || writer_store.commit_session_metadata(
            |_| Some(()),
            |sessions, _| sessions.sessions[0].title = "Archived".into(),
        ));
        let entered = entered_rx.recv_timeout(Duration::from_secs(5));
        let selection = store.op_set_active(Some("next".into()));
        let blocked = fail_sidecar.then(|| fs::create_dir(dir.join("active-session.txt.tmp")));
        {
            let (lock, ready) = &*gate;
            *lock.lock().unwrap() = true;
            ready.notify_all();
        }
        let result = writer.join().unwrap();
        store.persistence.lock().unwrap().before_write = None;
        entered.unwrap();
        let selected_revision = selection.unwrap();
        assert!(result.unwrap().is_some());
        assert_eq!(store.read(|data| data.sessions.sessions[0].title.clone()), "Archived");
        if let Some(blocked) = blocked {
            blocked.unwrap();
            assert!(store.persistence.lock().unwrap().active_sidecar_needs_refresh);
            fs::OpenOptions::new().write(true).open(dir.join(ACTIVE_SESSION_FILE)).unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000)).unwrap();
            let before_retry = Store::load(dir.clone()).snapshot();
            assert_eq!(before_retry.sessions.active_session_id.as_deref(), Some("next"));
            assert_eq!(before_retry.sessions.active_revision, selected_revision);
            fs::remove_dir(dir.join("active-session.txt.tmp")).unwrap();
            assert!(store.commit_session_metadata::<()>(|_| None, |_, _| unreachable!()).unwrap().is_none());
        }
        let restored = Store::load(dir.clone()).snapshot();
        assert_eq!(restored.sessions.sessions[0].title, "Archived");
        assert_eq!(restored.sessions.active_session_id.as_deref(), Some("next"));
        drop(store);
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn history_performance_streamed_json_preserves_format_and_cleans_failed_temp() {
    let (dir, store) = store("json");
    let value = serde_json::json!({"utf8":"薯条🦤","unknown":{"nested":[1,true,null]},"escaped":"\n\"\\"});
    let path = dir.join("streamed.json");
    write_json_atomic(&path, &value).unwrap();
    assert_eq!(fs::read(&path).unwrap(), serde_json::to_vec_pretty(&value).unwrap());
    fs::create_dir(dir.join("blocked.json")).unwrap();
    assert!(write_json_atomic(&dir.join("blocked.json"), &value).is_err());
    assert!(!dir.join("blocked.json.tmp").exists());
    drop(store);
    let _ = fs::remove_dir_all(dir);
}
