//! An explicit user action resumes one paused turn, with a durable ID
//! shared by PC and phone. Unknown deliveries are checked, never replayed.
use serde_json::{json, Value};
use crate::{store::{Session, Store}, wait::WaitState};
use super::chatgpt_desktop::SendOrigin;

pub(crate) const FIELD: &str = "chatgptPausedTurn";
pub(super) const QUOTA: &str = "usageLimitExceeded";
const CONTINUE: &str = "继续完成刚才尚未完成的任务，沿用原会话的上下文和要求。先核对已经完成的工作，再从中断处继续。";

fn thread(session: &Session) -> Option<&str> {
    session.extra.get("chatgptThreadId").and_then(Value::as_str)
        .filter(|id| super::chatgpt_desktop::thread_uuid(id).as_deref() == Some(*id))
}

pub(crate) fn mark_paused(store: &Store, id: &str, reason: &str, explicit: bool) -> Result<bool, String> {
    mark_paused_with_cutoff(store, id, reason, explicit, None)
}

pub(crate) fn mark_interrupted_before(store: &Store, id: &str, ended_at: i64) -> Result<bool, String> {
    mark_paused_with_cutoff(store, id, "interrupted", true, Some(ended_at))
}

fn mark_paused_with_cutoff(store: &Store, id: &str, reason: &str, explicit: bool, cutoff: Option<i64>) -> Result<bool, String> {
    let changed = store.mutate_sessions_if_dirty(|data| {
        let Some(s) = data.sessions.iter_mut().find(|s| s.id == id) else { return (false, false); };
        if s.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent") { return (false, false); }
        let Some(thread) = thread(s).map(str::to_owned) else { return (false, false); };
        let Some(index) = s.messages.iter().rposition(|m| m.role == "user") else { return (false, false); };
        let user = &s.messages[index];
        if cutoff.is_some_and(|at| user.ts > at) { return (false, false); }
        if !explicit && s.messages[index + 1..].iter().any(|m| m.role == "assistant") { return (false, false); }
        if s.extra.get(FIELD).is_some_and(|p| p["userMessageId"] == user.id && p["threadId"] == thread) {
            return (false, false);
        }
        let pause_id = crate::store::gen_id("pause-");
        let marker = json!({"id":pause_id,"threadId":thread,"userMessageId":user.id,
            "at":crate::store::now_ms(),"reason":reason,"phase":"paused"});
        s.extra.insert(FIELD.into(), marker);
        (true, true)
    })?;
    if changed { crate::bridge::request_state_push(); }
    Ok(changed)
}

fn marker(store: &Store, session: &str, pause_id: &str) -> Result<Value, String> {
    store.read(|data| {
        let s = data.sessions.sessions.iter().find(|s| s.id == session).ok_or("会话不存在")?;
        let p = s.extra.get(FIELD).filter(|p| p["id"] == pause_id).ok_or("暂停状态已更新，请刷新会话")?;
        if (p["reason"] == QUOTA) != (s.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent")) {
            return Err("原会话通道已变化，未继续任务".into());
        }
        if thread(s) != p["threadId"].as_str() { return Err("原会话绑定已变化，未继续任务".into()); }
        Ok(p.clone())
    })
}

fn same_user(store: &Store, session: &str, p: &Value) -> bool {
    store.read(|data| data.sessions.sessions.iter().find(|s| s.id == session)
        .and_then(|s| s.messages.iter().rev().find(|m| m.role == "user"))
        .is_some_and(|m| p["userMessageId"] == m.id))
}

fn phase(store: &Store, session: &str, pause_id: &str, value: &str, error: Option<&str>) -> Result<(), String> {
    store.mutate_sessions_if_dirty(|data| {
        let Some(p) = data.sessions.iter_mut().find(|s| s.id == session)
            .and_then(|s| s.extra.get_mut(FIELD)).filter(|p| p["id"] == pause_id) else { return ((), false); };
        // A concurrent readback must not demote a completed recovery.
        if p["phase"] == "resumed" && value != "resumed" { return ((), false); }
        let old = p.clone();
        p["phase"] = json!(value);
        p["error"] = error.map(|e| json!(e.chars().take(500).collect::<String>())).unwrap_or(Value::Null);
        ((), *p != old)
    })?;
    crate::bridge::request_state_push();
    Ok(())
}

fn idle(snapshot: &Value) -> bool {
    snapshot["stop"] != true && snapshot["reconnecting"] != true
        && (matches!(snapshot["threadState"].as_str(), Some("idle" | "error" | "paused" | "interrupted"))
            || (snapshot["matched"] == true && snapshot["stopped"] == true))
}

pub(crate) fn resume(store: &Store, wait: &WaitState, session: &str, pause_id: &str,
    check_only: bool, origin: SendOrigin) -> Result<Value, String> {
    crate::session_list::guard_visible(store, session)?;
    resume_with(store, wait, session, pause_id, check_only,
        || super::chatgpt_desktop::resume_snapshot(store, session),
        || {
            // Only a send that passed pause, receipt and idle checks can
            // request a manual takeover. submit() owns the autonomy guard.
            crate::workflows::runtime::guard_send(session)?;
            super::chatgpt_desktop::submit(store, wait, session, CONTINUE.into(), Vec::new(), origin)
        })
}

fn resume_with(store: &Store, wait: &WaitState, session: &str, pause_id: &str, check_only: bool,
    probe: impl FnOnce() -> Result<Value, String>, send: impl FnOnce() -> Result<Value, String>) -> Result<Value, String> {
    let p = marker(store, session, pause_id)?;
    let delivery = format!("chatgpt-resume-{pause_id}");
    let status = if p["reason"] == QUOTA {
        super::chatgpt_native::delivery_status(store, wait, session, &delivery)
    } else { None }.or_else(|| super::chatgpt_delivery::query_status(store, session, &delivery));
    if p["phase"] == "resumed" || !same_user(store, session, &p)
        || status.as_ref().is_some_and(|s| s["accepted"] == true) {
        phase(store, session, pause_id, "resumed", None)?;
        return Ok(json!({"ok":true,"resumed":true}));
    }
    if status.as_ref().is_some_and(|s| s["deliveryUnknown"] == true) {
        phase(store, session, pause_id, "unknown", None)?;
        return Ok(json!({"ok":true,"pending":true,"deliveryUnknown":true}));
    }
    if matches!(p["phase"].as_str(), Some("resuming" | "unknown"))
        && !status.as_ref().is_some_and(|s| s["deliveryRejected"] == true) {
        // Losing or pruning a receipt is not proof that no send happened.
        // A crashed process could have dispatched and lost the acknowledgement.
        phase(store, session, pause_id, "unknown", None)?;
        return Ok(json!({"ok":true,"pending":true,"deliveryUnknown":true}));
    }
    if check_only {
        phase(store, session, pause_id, "paused", None)?;
        return Ok(json!({"ok":true,"ready":true}));
    }
    let result = super::chatgpt_delivery::once(store, session, Some(&delivery), CONTINUE, &[], || {
        let current = marker(store, session, pause_id)?;
        if !same_user(store, session, &current) { return Err("原会话已有新消息，请刷新后查看".into()); }
        if wait.is_replying(session) || wait.has_pending_for_session(session)
            || wait.model_wait_pending(session) || super::chatgpt_desktop::is_generating(session)
            || super::chatgpt_decisions::has_pending(session) {
            return Err("原会话正在执行或等待处理，请先查看当前状态".into());
        }
        phase(store, session, pause_id, "resuming", None)?;
        let sent = if current["reason"] == QUOTA {
            // The silent owner checks its own turn history and quota. Never
            // navigate or submit through a desktop window for this session.
            super::chatgpt_native::submit_quota_resume(store, wait, session, CONTINUE, &delivery, pause_id)?
        } else {
            if !idle(&probe()?) { return Err("暂时无法确认原会话已暂停，请检查客户端连接后重试".into()); }
            if !same_user(store, session, &current) { return Err("原会话已有新消息，未发送继续指令".into()); }
            send()?
        };
        match sent {
            Value::Bool(false) => Err("客户端暂时繁忙，继续指令尚未发送，请稍后重试".into()),
            value => Ok(value),
        }
    });
    match result {
        Ok(_) => {
            phase(store, session, pause_id, "resumed", None)?;
            Ok(json!({"ok":true,"resumed":true}))
        }
        Err(e) if e.contains("delivery_unknown") || e.contains("尚未确认发送结果") => {
            phase(store, session, pause_id, "unknown", None)?;
            Ok(json!({"ok":true,"pending":true,"deliveryUnknown":true}))
        }
        Err(e) => {
            phase(store, session, pause_id, "paused", Some(&e))?;
            Ok(json!({"ok":false,"deliveryRejected":true,"error":e}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const THREAD: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    struct Lab { store: Store, wait: WaitState, dir: std::path::PathBuf, pause: String }
    impl Lab {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("linger-resume-{name}-{}-{}",std::process::id(),crate::store::now_ms()));
            let store = Store::load(dir.clone());
            store.op_upsert_empty_session("chatgpt-resume-test").unwrap();
            store.mutate_sessions(|d| { d.sessions[0].extra.insert("chatgptThreadId".into(),json!(THREAD)); }).unwrap();
            store.op_append_message("chatgpt-resume-test","user".into(),"unfinished task".into(),false).unwrap();
            assert!(mark_paused(&store,"chatgpt-resume-test","interrupted",true).unwrap());
            let pause=store.read(|d|d.sessions.sessions[0].extra[FIELD]["id"].as_str().unwrap().to_owned());
            Self{store,wait:WaitState::default(),dir,pause}
        }
        fn run(&self,check:bool,probe:impl FnOnce()->Result<Value,String>,send:impl FnOnce()->Result<Value,String>)->Value {
            resume_with(&self.store,&self.wait,"chatgpt-resume-test",&self.pause,check,probe,send).unwrap()
        }
    }
    impl Drop for Lab { fn drop(&mut self) { let _=std::fs::remove_dir_all(&self.dir); } }

    #[test]
    fn resume_button_sends_once_across_clients_and_reloads() {
        let lab=Lab::new("once");
        assert_eq!(lab.run(false,||Ok(json!({"threadState":"idle"})),||Ok(json!(true)))["resumed"],true);
        assert_eq!(lab.run(false,||panic!("no second probe"),||panic!("no duplicate send"))["resumed"],true);
        let loaded=Store::load(lab.dir.clone());
        assert_eq!(resume_with(&loaded,&lab.wait,"chatgpt-resume-test",&lab.pause,false,||panic!(),||panic!()).unwrap()["resumed"],true);
    }

    #[test]
    fn resume_button_unknown_delivery_only_checks_and_never_replays() {
        let lab=Lab::new("unknown");
        assert_eq!(lab.run(false,||Ok(json!({"matched":true,"stopped":true})),||Err("[delivery_unknown] lost ACK".into()))["deliveryUnknown"],true);
        for check in [false,true] { assert_eq!(lab.run(check,||panic!(),||panic!("unknown must not resend"))["deliveryUnknown"],true); }
        lab.store.op_append_message("chatgpt-resume-test","user".into(),CONTINUE.into(),false).unwrap();
        assert_eq!(lab.run(true,||panic!(),||panic!())["resumed"],true);
    }

    #[test]
    fn resume_button_missing_receipt_after_interrupted_dispatch_is_not_replayed() {
        let lab = Lab::new("lost-receipt");
        phase(&lab.store,"chatgpt-resume-test",&lab.pause,"resuming",None).unwrap();
        assert_eq!(lab.run(true,||panic!(),||panic!())["deliveryUnknown"],true);
        assert_eq!(lab.run(false,||panic!(),||panic!("missing receipt is not proof of non-delivery"))["deliveryUnknown"],true);
    }

    #[test]
    fn resume_button_parallel_pc_and_phone_clicks_share_one_dispatch() {
        let lab=Lab::new("parallel");
        let (started,ready)=std::sync::mpsc::channel();
        let (release,gate)=std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let lab_ref=&lab;
            let first=scope.spawn(move || lab_ref.run(false,||Ok(json!({"threadState":"idle"})),||{
                started.send(()).unwrap(); gate.recv_timeout(std::time::Duration::from_secs(5)).unwrap(); Ok(json!(true))
            }));
            ready.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            let second=lab.run(false,||panic!("second client cannot probe/send"),||panic!());
            release.send(()).unwrap();
            assert_eq!(first.join().unwrap()["resumed"],true);
            assert_eq!(second["deliveryUnknown"],true);
        });
    }

    #[test]
    fn resume_button_waits_running_unknown_and_rejected_sends_stay_retryable() {
        for snapshot in [json!({}),json!({"threadState":"loading"}),json!({"threadState":"idle","stop":true}),json!({"threadState":"idle","reconnecting":true})] {
            let lab=Lab::new("guards");
            assert_eq!(lab.run(false,||Ok(snapshot),||panic!("not confirmed paused"))["deliveryRejected"],true);
            assert_eq!(lab.run(false,||Ok(json!({"threadState":"idle"})),||Ok(json!(false)))["deliveryRejected"],true);
            assert_eq!(lab.run(true,||panic!(),||panic!())["ready"],true);
            assert_eq!(lab.run(false,||Ok(json!({"threadState":"idle"})),||Ok(json!(true)))["resumed"],true);
        }
        let lab=Lab::new("waiting");
        lab.wait.start_replying_from_user("chatgpt-resume-test","chatgpt-resume-test");
        assert_eq!(lab.run(false,||panic!(),||panic!())["deliveryRejected"],true);
    }

    #[test]
    fn resume_button_marker_keeps_its_boundary_and_ignores_successful_idle_turns() {
        let lab=Lab::new("boundary");
        assert!(!mark_paused(&lab.store,"chatgpt-resume-test","interrupted",true).unwrap());
        lab.store.op_append_message("chatgpt-resume-test","user".into(),"new task".into(),false).unwrap();
        let new_user_at=lab.store.read(|d|d.sessions.sessions[0].messages.last().unwrap().ts);
        assert!(!mark_interrupted_before(&lab.store,"chatgpt-resume-test",new_user_at-1).unwrap());
        assert_eq!(lab.run(false,||panic!(),||panic!("new input supersedes pause"))["resumed"],true);
        lab.store.op_append_message("chatgpt-resume-test","assistant".into(),"done".into(),false).unwrap();
        assert!(!mark_paused(&lab.store,"chatgpt-resume-test","idle",false).unwrap());
    }

    #[test]
    fn resume_readback_never_reaches_the_manual_takeover_send_boundary() {
        let lab = Lab::new("readback");
        let sends = std::cell::Cell::new(0);
        let send = || { sends.set(sends.get() + 1); Ok(json!(true)) };
        let result = resume_with(&lab.store,&lab.wait,"chatgpt-resume-test","stale",false,
            || panic!("stale marker must not probe"),send);
        assert!(result.is_err());
        assert_eq!(lab.run(true,||panic!("readback must not probe"),send)["ready"],true);
        assert_eq!(lab.run(false,||Ok(json!({"threadState":"loading"})),send)["deliveryRejected"],true);
        assert_eq!(sends.get(),0);
        assert_eq!(lab.run(false,||Ok(json!({"threadState":"idle"})),send)["resumed"],true);
        assert_eq!(sends.get(),1);
    }

    #[test]
    fn resume_button_rejects_rebound_threads_and_stale_pause_ids() {
        let lab=Lab::new("rebound");
        assert!(resume_with(&lab.store,&lab.wait,"chatgpt-resume-test","wrong-pause",false,||panic!(),||panic!()).is_err());
        lab.store.mutate_sessions(|d|{d.sessions[0].extra.insert("chatgptThreadId".into(),json!("11111111-2222-3333-4444-555555555555"));}).unwrap();
        assert!(resume_with(&lab.store,&lab.wait,"chatgpt-resume-test",&lab.pause,false,||panic!(),||panic!()).is_err());
    }
}
