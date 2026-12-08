//! A relay request has a 30s deadline; desktop submission can outlive it.
//! Reserve once, run once, and return the same delivery result to short polls.
use super::{json_response, Dispatch, Response};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
pub(super) struct Receipts(Arc<Mutex<HashMap<String, Entry>>>);

struct Entry {
    session_id: String,
    fingerprint: Vec<u8>,
    completed_at: Option<Instant>,
    result: Option<Response>,
}

fn pending(id: &str) -> Dispatch {
    json_response(202, &json!({ "ok": true, "pending": true, "requestId": id }))
}

fn valid_id(id: &str) -> bool {
    (8..=128).contains(&id.len())
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

impl Receipts {
    pub(super) fn poll_completed(&self, id: &str, session_id: &str) -> Option<Dispatch> {
        let entries = self.0.lock().expect("reply receipt lock");
        entries.get(id).filter(|entry| entry.session_id == session_id)
            .and_then(|entry| entry.result.as_ref())
            .map(|result| Dispatch::Response(result.clone()))
    }

    pub(super) fn poll_pending(&self, id: &str, session_id: &str) -> Option<Dispatch> {
        let entries = self.0.lock().expect("reply receipt lock");
        entries.get(id)
            .filter(|entry| entry.session_id == session_id && entry.result.is_none())
            .map(|_| pending(id))
    }

    pub(super) fn confirm(&self,id:&str,session:&str){
        let mut entries=self.0.lock().expect("reply receipt lock");
        if let Some(entry)=entries.get_mut(id).filter(|entry|entry.session_id==session){
            if let Dispatch::Response(response)=json_response(200,&json!({"ok":true,"accepted":true,"requestId":id})){entry.result=Some(response);entry.completed_at=Some(Instant::now());}
        }
    }
    pub(super) fn start(&self, id: &str, body: &Value, run: impl FnOnce() -> Dispatch + Send + 'static) -> Dispatch {
        if !valid_id(id) {
            return json_response(400, &json!({ "ok": false, "error": "invalid requestId" }));
        }
        let fingerprint = Sha256::digest(serde_json::to_vec(body).expect("reply JSON")).to_vec();
        let mut entries = self.0.lock().expect("reply receipt lock");
        entries.retain(|_, entry| entry.completed_at.map_or(true, |at| at.elapsed() < Duration::from_secs(30 * 60)));
        if let Some(entry) = entries.get(id) {
            if entry.fingerprint != fingerprint {
                return json_response(409, &json!({ "ok": false, "error": "requestId already used for another message" }));
            }
            let uncertain=entry.result.as_ref().is_some_and(|result|serde_json::from_slice::<Value>(&result.body).ok().is_some_and(|body|body["deliveryUnknown"]==true));
            // A retry of an uncertain result re-enters the persistent delivery
            // ledger with the same ID. It can confirm acceptance, never replay it.
            if !uncertain{return entry.result.as_ref().map(|result| Dispatch::Response(result.clone())).unwrap_or_else(|| pending(id));}
        }
        // Never evict an in-flight submission or forget a recent deduplication key.
        if (!entries.contains_key(id) && entries.len() >= 256) || entries.values().filter(|entry| entry.result.is_none()).count() >= 16 {
            return json_response(429, &json!({ "ok": false, "error": "发送处理中，请稍后再试" }));
        }
        entries.insert(id.to_owned(), Entry {
            session_id: body["sessionId"].as_str().unwrap_or("").to_owned(), fingerprint,
            completed_at: None, result: None,
        });
        let receipts = self.clone();
        let key = id.to_owned();
        // Spawn under the reservation lock so a failed spawn cannot race a retry.
        let spawned = std::thread::Builder::new().name("mobile-reply".into()).spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
                .unwrap_or_else(|_| json_response(500, &json!({ "ok": false, "deliveryUnknown": true,
                    "error": "桌面发送中断，尚未确认结果，请先核对会话消息" })));
            if let Dispatch::Response(response) = result {
                if let Some(entry) = receipts.0.lock().expect("reply receipt lock").get_mut(&key) {
                    let confirmed=entry.result.as_ref().is_some_and(|known|serde_json::from_slice::<Value>(&known.body).ok().is_some_and(|value|value["accepted"]==true));
                    if !confirmed{entry.result = Some(response);entry.completed_at = Some(Instant::now());}
                }
            }
        });
        if spawned.is_err() {
            entries.remove(id);
            return json_response(503, &json!({ "ok": false, "error": "无法启动发送任务" }));
        }
        pending(id)
    }

    pub(super) fn poll(&self, id: &str, session_id: &str, retry_original: bool) -> Dispatch {
        let entries = self.0.lock().expect("reply receipt lock");
        match entries.get(id).filter(|entry| entry.session_id == session_id) {
            Some(entry) => entry.result.as_ref().map(|result| Dispatch::Response(result.clone())).unwrap_or_else(|| pending(id)),
            None => json_response(404, &json!({
                "ok": false,
                "error": "桌面端暂时查不到原提交的回执",
                "deliveryUnknown": true,
                "requestId": id,
                "retryOriginal": retry_original && valid_id(id) && !entries.contains_key(id),
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::{AtomicUsize, Ordering}, mpsc};

    fn unpack(reply: Dispatch) -> (u16, Value) {
        match reply {
            Dispatch::Response(response) => (response.status, serde_json::from_slice(&response.body).unwrap()),
            _ => panic!("receipt must be JSON"),
        }
    }

    #[test]
    fn slow_submission_returns_immediately_and_lost_response_never_replays_images() {
        let receipts = Receipts::default();
        let body = json!({ "sessionId": "chatgpt-test", "text": "image", "images": [{ "data": "png" }] });
        let (release, blocked) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let started = Instant::now();
        assert_eq!(unpack(receipts.start("phone-test", &body, move || {
            count.fetch_add(1, Ordering::SeqCst);
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            json_response(200, &json!({ "ok": true, "queued": true, "position": 1 }))
        })).0, 202);
        assert!(started.elapsed() < Duration::from_secs(1));
        for _ in 0..3 {
            assert_eq!(unpack(receipts.poll_pending("phone-test", "chatgpt-test").unwrap()).0, 202);
            assert!(receipts.poll_pending("phone-test", "other-thread").is_none());
            assert_eq!(unpack(receipts.poll("phone-test", "chatgpt-test", false)).0, 202);
            assert_eq!(unpack(receipts.start("phone-test", &body, || panic!("duplicate upload"))).0, 202);
        }
        let (status, result) = unpack(receipts.poll("phone-test", "other-thread", true));
        assert_eq!(status, 404);
        assert_eq!(result["retryOriginal"], false);
        let mut changed = body.clone(); changed["text"] = json!("different message");
        assert_eq!(unpack(receipts.start("phone-test", &changed, || panic!("conflicting key"))).0, 409);
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let (status, result) = unpack(receipts.poll("phone-test", "chatgpt-test", false));
            if status == 200 {
                assert_eq!(result["queued"], true);
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(receipts.poll_pending("phone-test", "chatgpt-test").is_none());
        assert_eq!(unpack(receipts.start("phone-test", &body, || panic!("completed replay"))).0, 200);
    }

    #[test]
    fn failures_are_retained_and_missing_receipts_are_ambiguous() {
        let receipts = Receipts::default();
        let body = json!({ "sessionId": "chatgpt-test", "text": "hello" });
        assert_eq!(unpack(receipts.start("bad", &body, || panic!("invalid id"))).0, 400);
        let (status, result) = unpack(receipts.poll("missing-key", "chatgpt-test", false));
        assert_eq!(status, 404);
        assert_eq!(result["deliveryUnknown"], true);
        assert_eq!(result["retryOriginal"], false);
        receipts.start("failure-key", &body, || json_response(500, &json!({ "ok": false, "error": "native rejected" })));
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let (status, result) = unpack(receipts.poll("failure-key", "chatgpt-test", false));
            if status == 500 {
                assert_eq!(result["error"], "native rejected");
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(unpack(receipts.start("failure-key", &body, || panic!("failure replay"))).0, 500);
    }

    #[test]
    fn capacity_does_not_evict_pending_submissions() {
        let receipts = Receipts::default();
        let mut entries = receipts.0.lock().unwrap();
        for n in 0..16 {
            entries.insert(format!("pending-{n}"), Entry { session_id: "s".into(), fingerprint: vec![], completed_at: None, result: None });
        }
        drop(entries);
        assert_eq!(unpack(receipts.start("overflow-key", &json!({ "sessionId": "s" }), || panic!("must refuse"))).0, 429);
        assert_eq!(receipts.0.lock().unwrap().len(), 16);
    }
}
