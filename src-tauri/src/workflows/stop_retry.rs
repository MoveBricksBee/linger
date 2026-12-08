//! Deduplicate acknowledged stop requests, retry failed transport requests.
use std::{collections::HashMap, sync::Mutex};

#[derive(Default)]
pub(super) struct StopRequests(Mutex<HashMap<String, Request>>);
#[derive(Default)]
struct Request {
    in_flight: bool,
    sent: bool,
    failures: usize,
    retry_at: i64,
}
pub(super) struct Claim<'a> {
    requests: &'a StopRequests,
    dispatch: String,
    completed: bool,
}
impl StopRequests {
    pub fn claim(&self, dispatch: &str, now: i64) -> Option<Claim<'_>> {
        let mut requests = self.0.lock().ok()?;
        let request = requests.entry(dispatch.into()).or_default();
        if request.in_flight || request.sent || request.retry_at > now {
            return None;
        }
        request.in_flight = true;
        Some(Claim {
            requests: self,
            dispatch: dispatch.into(),
            completed: false,
        })
    }
    fn finish(&self, dispatch: &str, success: bool, now: i64) {
        if let Ok(mut requests) = self.0.lock() {
            if let Some(request) = requests.get_mut(dispatch) {
                request.in_flight = false;
                request.sent = success;
                if !success {
                    let delays = [2_000, 4_000, 8_000, 15_000];
                    request.retry_at = now.saturating_add(delays[request.failures.min(3)]);
                    request.failures = request.failures.saturating_add(1);
                }
            }
        }
    }
}
impl Claim<'_> {
    pub fn complete(mut self, success: bool, now: i64) {
        self.requests.finish(&self.dispatch, success, now);
        self.completed = true;
    }
}
impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.requests
                .finish(&self.dispatch, false, crate::store::now_ms());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_stop_retries_after_backoff_and_success_waits_for_native_ack() {
        let requests = StopRequests::default();
        let first = requests.claim("dispatch", 0).unwrap();
        assert!(
            requests.claim("dispatch", 0).is_none(),
            "no concurrent stop"
        );
        first.complete(false, 100);
        assert!(requests.claim("dispatch", 2099).is_none());
        requests
            .claim("dispatch", 2100)
            .unwrap()
            .complete(false, 2200);
        assert!(requests.claim("dispatch", 6199).is_none());
        requests
            .claim("dispatch", 6200)
            .unwrap()
            .complete(true, 6300);
        assert!(
            requests.claim("dispatch", i64::MAX).is_none(),
            "successful request is not an acknowledgement or a reason to click again"
        );
        assert!(requests.claim("other-dispatch", 0).is_some());
    }
    #[test]
    fn unwinding_stop_does_not_leave_a_permanent_in_flight_claim() {
        let requests = StopRequests::default();
        let result = std::panic::catch_unwind(|| {
            let _claim = requests.claim("dispatch", 0).unwrap();
            panic!("transport panic");
        });
        assert!(result.is_err());
        assert!(requests.claim("dispatch", i64::MAX).is_some());
    }
}
