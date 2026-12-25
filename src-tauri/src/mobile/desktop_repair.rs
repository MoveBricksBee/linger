//! A phone confirms the action from a fresh check. The relay may time out before
//! the desktop client has exited and reconnected, so the phone only polls after POST.
use super::{
    generate_token, json_response, query_param, AccountAuthorization, Dispatch, MobileHost,
    MobileState, Request,
};
use crate::quota::chatgpt_reset::Pairing;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

struct Check {
    id: String,
    pairing: Pairing,
    restart: bool,
    at: Instant,
}

struct Job {
    check: Check,
    result: Arc<OnceLock<Result<Value, String>>>,
}

#[derive(Default)]
pub(super) struct Repairs {
    // Keep at most one outstanding confirmation and the latest result in memory.
    check: Option<Check>,
    job: Option<Job>,
    quota_job: Option<QuotaJob>,
}

struct QuotaJob {
    id: String,
    pairing: Pairing,
    result: Arc<OnceLock<Result<Value, String>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QuotaRequest {
    request_id: String,
}

fn quota_progress(job: &QuotaJob) -> Dispatch {
    match job.result.get() {
        None => json_response(202, &json!({"ok":true,"pending":true})),
        Some(Ok(snapshot)) => json_response(200, &json!({"ok":true,"antigravity":snapshot})),
        Some(Err(error)) => failed(error),
    }
}

// Refresh is read-only with respect to authentication and sessions. A single
// paired job has a receipt so relay/phone timeouts never resubmit the work.
pub(super) fn dispatch_quota(
    state: &MobileState,
    host: &Arc<dyn MobileHost>,
    request: &Request,
    relay_generation: Option<u64>,
    _gate: AccountAuthorization<'_>,
) -> Dispatch {
    let Some(pairing) = state.reset_pairing() else {
        return failed("手机账号或配对已变化，请重新确认");
    };
    let mut inner = state.inner.lock().expect("mobile lock");
    let repairs = &mut inner.antigravity_repair;
    if request.method == "GET" {
        let id = query_param(&request.query, "requestId").unwrap_or_default();
        return match &repairs.quota_job {
            Some(job) if job.id == id && job.pairing == pairing => quota_progress(job),
            _ => failed("暂时无法确认额度刷新结果，请重新检查"),
        };
    }
    let Ok(action) = serde_json::from_str::<QuotaRequest>(&request.body) else {
        return json_response(400, &json!({"ok":false,"error":"缺少有效的额度刷新请求"}));
    };
    if !(1..=64).contains(&action.request_id.len()) ||
        !action.request_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return json_response(400, &json!({"ok":false,"error":"无效的额度刷新编号"}));
    }
    if let Some(job) = &repairs.quota_job {
        if job.id == action.request_id && job.pairing == pairing {
            return quota_progress(job);
        }
        if job.result.get().is_none() {
            return failed("Antigravity 额度正在刷新，请稍候");
        }
    }
    let result = Arc::new(OnceLock::new());
    let worker_result = result.clone();
    let state = state.clone();
    let host = host.clone();
    let owner = pairing.clone();
    let worker = move || {
        let run = || {
            drop(state.lock_pairing(&owner, relay_generation)?);
            let snapshot = host.antigravity_quota_refresh()?;
            let _guard = state.lock_pairing(&owner, relay_generation)?;
            Ok(snapshot)
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
            .unwrap_or_else(|_| Err("额度刷新中断，请重试".into()));
        let _ = worker_result.set(outcome);
    };
    if std::thread::Builder::new().name("phone-antigravity-quota".into()).spawn(worker).is_err() {
        return failed("无法启动额度刷新，请重试");
    }
    repairs.quota_job = Some(QuotaJob { id: action.request_id, pairing, result });
    json_response(202, &json!({"ok":true,"pending":true}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Confirmation {
    repair_id: String,
    confirm_restart: bool,
}

fn failed(message: &str) -> Dispatch {
    json_response(409, &json!({"ok":false, "error":message}))
}

fn progress(job: &Job) -> Dispatch {
    match job.result.get() {
        None => json_response(202, &json!({"ok":true, "pending":true})),
        Some(Ok(status)) if status["connected"] == true => {
            json_response(200, &json!({"ok":true, "connected":true}))
        }
        Some(Ok(status)) => failed(
            status["message"]
                .as_str()
                .unwrap_or("客户端连接尚未恢复"),
        ),
        Some(Err(error)) => failed(error),
    }
}

pub(super) fn dispatch(
    state: &MobileState,
    host: &Arc<dyn MobileHost>,
    request: &Request,
    relay_generation: Option<u64>,
    gate: AccountAuthorization<'_>,
) -> Dispatch {
    let Some(pairing) = state.reset_pairing() else {
        return failed("手机账号或配对已变化，请重新确认");
    };
    // Each client has its own confirmation and job. A check for one client
    // must never authorize restarting the other.
    let chatgpt = request.path.starts_with("/api/chatgpt/");
    if request.path.ends_with("/environment") {
        drop(gate);
        let status = if chatgpt { host.chatgpt_environment() } else { host.antigravity_environment() };
        let Ok(_gate) = state.lock_pairing(&pairing, relay_generation) else {
            return failed("手机账号或配对已变化，请重新确认");
        };
        let mut status = match status {
            Ok(status) => status,
            Err(error) => return failed(&error),
        };
        let mut inner = state.inner.lock().expect("mobile lock");
        let repairs = if chatgpt { &mut inner.chatgpt_repair } else { &mut inner.antigravity_repair };
        if repairs
            .job
            .as_ref()
            .is_some_and(|job| job.result.get().is_none())
        {
            return failed("客户端正在修复，请稍候");
        }
        if status["connected"] == false && status["canRepair"] == true {
            let Some(restart) = status["restartRequired"].as_bool() else {
                return failed("未能确认客户端运行状态");
            };
            let Ok(id) = generate_token() else {
                return failed("无法准备修复，请重试");
            };
            status["repairId"] = json!(id);
            repairs.check = Some(Check {
                id,
                pairing,
                restart,
                at: Instant::now(),
            });
        }
        return json_response(200, &status);
    }

    let mut inner = state.inner.lock().expect("mobile lock");
    let repairs = if chatgpt { &mut inner.chatgpt_repair } else { &mut inner.antigravity_repair };
    if request.method == "GET" {
        let id = query_param(&request.query, "repairId").unwrap_or_default();
        return match &repairs.job {
            Some(job) if job.check.id == id && job.check.pairing == pairing => progress(job),
            _ => failed("未能确认修复结果，请重新检查连接"),
        };
    }

    let Ok(action) = serde_json::from_str::<Confirmation>(&request.body) else {
        return json_response(400, &json!({"ok":false, "error":"缺少有效的修复确认"}));
    };
    let matches = |check: &Check| {
        check.id == action.repair_id
            && check.pairing == pairing
            && check.restart == action.confirm_restart
    };
    if let Some(job) = &repairs.job {
        if matches(&job.check) {
            return progress(job);
        }
        if job.result.get().is_none() {
            return failed("客户端正在修复，请稍候");
        }
    }
    if !repairs
        .check
        .as_ref()
        .is_some_and(|check| matches(check) && check.at.elapsed() < Duration::from_secs(120))
    {
        return failed("修复确认已失效，请重新检查连接");
    }
    let check = repairs.check.take().unwrap();
    let result = Arc::new(OnceLock::new());
    let worker_result = result.clone();
    let state = state.clone();
    let host = host.clone();
    let worker = move || {
        // Recheck admission after scheduling, without locking out state reads
        // or account changes for the duration of a restart.
        let run = || {
            drop(state.lock_pairing(&pairing, relay_generation)?);
            if chatgpt { host.repair_chatgpt(action.confirm_restart) } else { host.repair_antigravity(action.confirm_restart) }
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
            .unwrap_or_else(|_| Err("环境修复中断，请重新检查连接".into()));
        let _ = worker_result.set(outcome);
    };
    if std::thread::Builder::new()
        .name("phone-desktop-repair".into())
        .spawn(worker)
        .is_err()
    {
        return failed("无法启动修复，请稍后重试");
    }
    repairs.job = Some(Job { check, result });
    json_response(202, &json!({"ok":true, "pending":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::{dispatch as send, Transport};
    use std::sync::{mpsc, Mutex};

    const ENV: &str = "/api/antigravity/environment";
    const REPAIR: &str = "/api/antigravity/repair";

    struct Host {
        status: Mutex<Value>,
        started: mpsc::Sender<bool>,
        finish: Mutex<mpsc::Receiver<Result<Value, String>>>,
    }
    impl MobileHost for Host {
        fn chatgpt_environment(&self) -> Result<Value, String> {
            self.antigravity_environment()
        }
        fn repair_chatgpt(&self, restart: bool) -> Result<Value, String> {
            self.repair_antigravity(restart)
        }
        fn antigravity_environment(&self) -> Result<Value, String> {
            Ok(self.status.lock().unwrap().clone())
        }
        fn repair_antigravity(&self, restart: bool) -> Result<Value, String> {
            self.started.send(restart).unwrap();
            self.finish
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
        }
        fn antigravity_quota_refresh(&self) -> Result<Value, String> {
            self.started.send(false).unwrap();
            self.finish.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap()
        }
        fn state_json(&self, _: Option<&str>) -> Value {
            unreachable!()
        }
        fn reply(&self, _: &str, _: &str) -> Result<Value, String> {
            unreachable!()
        }
        fn mirror_subscribe(&self, _: &str, _: &str) -> Result<Value, String> {
            unreachable!()
        }
        fn mirror_unsubscribe(&self, _: &str, _: &str) {
            unreachable!()
        }
        fn mirror_snapshot(&self, _: &str) -> Value {
            unreachable!()
        }
    }

    #[test]
    fn only_current_paired_confirmation_runs_once_and_reports_the_actual_result() {
        check_repair(ENV, REPAIR);
    }

    #[test]
    fn paired_quota_refresh_is_deduplicated_and_receipt_is_pairing_scoped() {
        let state = MobileState::default();
        state.configure(true, "secret".into());
        let (started, calls) = mpsc::channel();
        let (finish, results) = mpsc::channel();
        let host: Arc<dyn MobileHost> = Arc::new(Host {
            status: Mutex::new(json!({})),
            started,
            finish: Mutex::new(results),
        });
        let call = |query: &str, body: Option<Value>| {
            let request = Request {
                method: if body.is_some() { "POST" } else { "GET" }.into(),
                path: "/api/antigravity/quota-refresh".into(),
                query: query.into(),
                body: body.map(|b| b.to_string()).unwrap_or_default(),
            };
            let Dispatch::Response(res) = send(&state, &host, &request, Transport::Local) else { panic!() };
            (res.status, serde_json::from_slice::<Value>(&res.body).unwrap())
        };
        let body = json!({"requestId":"fixture-quota"});
        assert_eq!(call("k=wrong", Some(body.clone())).0, 401);
        assert_eq!(call("k=secret", Some(body.clone())).0, 202);
        calls.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(call("k=secret", Some(body)).0, 202);
        assert_eq!(call("k=secret", Some(json!({"requestId":"another"}))).0, 409);
        assert_eq!(call("k=secret&requestId=fixture-quota", None).0, 202);
        let snapshot = json!({"ok":true,"updatedAt":42,"usedPercent":20});
        finish.send(Ok(snapshot.clone())).unwrap();
        let mut receipt = call("k=secret&requestId=fixture-quota", None);
        for _ in 0..100 {
            if receipt.0 == 200 { break; }
            std::thread::sleep(Duration::from_millis(10));
            receipt = call("k=secret&requestId=fixture-quota", None);
        }
        assert_eq!(receipt.0, 200);
        assert_eq!(receipt.1["antigravity"], snapshot);
        assert!(calls.try_recv().is_err());
        state.configure(true, "changed".into());
        assert_eq!(call("k=changed&requestId=fixture-quota", None).0, 409);
    }

    #[test]
    fn chatgpt_repair_requires_its_own_confirmation_and_runs_once() {
        check_repair("/api/chatgpt/environment", "/api/chatgpt/repair");
    }

    fn check_repair(env: &str, repair: &str) {
        let state = MobileState::default();
        state.configure(true, "secret".into());
        let (started, calls) = mpsc::channel();
        let (finish, results) = mpsc::channel();
        let fixture = Arc::new(Host {
            status: Mutex::new(json!({"connected":false,"canRepair":true,"restartRequired":true})),
            started,
            finish: Mutex::new(results),
        });
        let host: Arc<dyn MobileHost> = fixture.clone();
        let call = |path: &str, query: &str, body: Option<Value>| {
            let request = Request {
                method: if body.is_some() { "POST" } else { "GET" }.into(),
                path: path.into(),
                query: query.into(),
                body: body.map(|b| b.to_string()).unwrap_or_default(),
            };
            let Dispatch::Response(res) = send(&state, &host, &request, Transport::Local) else {
                panic!()
            };
            (
                res.status,
                serde_json::from_slice::<Value>(&res.body).unwrap(),
            )
        };
        let inspect = || call(env, "k=secret", None).1["repairId"].clone();
        let submit = |body: Value| call(repair, "k=secret", Some(body));
        assert_eq!(call(env, "k=wrong", None).0, 401);
        let old = inspect();
        state.configure(true, "changed".into());
        state.configure(true, "secret".into());
        assert_eq!(submit(json!({"repairId":old,"confirmRestart":true})).0, 409);

        let id = inspect();
        let body = json!({"repairId":id,"confirmRestart":true});
        let other = if repair == REPAIR { "/api/chatgpt/repair" } else { REPAIR };
        assert_eq!(call(other, "k=secret", Some(body.clone())).0, 409);
        assert_eq!(call(repair, "k=wrong", Some(body.clone())).0, 401);
        assert_eq!(submit(json!({"repairId":id})).0, 400);
        assert_eq!(
            submit(json!({"repairId":id,"confirmRestart":"true"})).0,
            400
        );
        assert_eq!(submit(json!({"repairId":id,"confirmRestart":false})).0, 409);
        assert_eq!(
            submit(json!({"repairId":id,"confirmRestart":true,"path":"other"})).0,
            400
        );
        assert!(calls.try_recv().is_err());

        let poll = |id: &Value| {
            call(
                repair,
                &format!("k=secret&repairId={}", id.as_str().unwrap()),
                None,
            )
        };
        let wait = |id: &Value| {
            let start = Instant::now();
            loop {
                let response = poll(id);
                if response.0 != 202 {
                    return response;
                }
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert_eq!(submit(body.clone()).0, 202);
        assert!(calls.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(state.auth_gate.try_lock().is_some());
        assert_eq!(poll(&id).1["pending"], true);
        assert_eq!(submit(body.clone()).0, 202);
        assert_eq!(poll(&old).0, 409);
        finish.send(Err("退出失败".into())).unwrap();
        let error = wait(&id);
        assert_eq!(error.0, 409);
        assert_eq!(error.1["error"], "退出失败");
        assert_eq!(submit(body).0, 409);

        fixture.status.lock().unwrap()["restartRequired"] = json!(false);
        let id = inspect();
        assert_eq!(submit(json!({"repairId":id,"confirmRestart":true})).0, 409);
        assert_eq!(submit(json!({"repairId":id,"confirmRestart":false})).0, 202);
        assert!(!calls.recv_timeout(Duration::from_secs(5)).unwrap());
        finish.send(Ok(json!({"connected":true}))).unwrap();
        assert_eq!(wait(&id), (200, json!({"ok":true,"connected":true})));
        *fixture.status.lock().unwrap() = json!({"connected":false,"canRepair":false,"busy":true});
        assert!(inspect().is_null());
        assert!(calls.try_recv().is_err());
    }
}
