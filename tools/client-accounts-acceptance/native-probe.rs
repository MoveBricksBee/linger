use super::{dispatch, tests::DirectHost, Dispatch, MobileHost, MobileState, Request, Transport};
use crate::{client_accounts, store::Store, wait::WaitState};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};

const PAIRING: &str = "managed-client-accounts-fixture";

#[test]
fn inspect_account_routes() {
    let directory = PathBuf::from(std::env::var_os("LINGER_ACCOUNT_PROBE_ROOT").unwrap());
    assert!(directory.is_dir());
    assert!(directory.file_name().unwrap().to_string_lossy().starts_with("linger-account-probe-"));
    assert!(same_file::is_same_file(directory.parent().unwrap(), std::env::temp_dir()).unwrap());
    let store = Arc::new(Store::load(directory.join("store")));
    let state = MobileState::default();
    state.configure(true, PAIRING.into());
    let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
        store: store.clone(),
        wait: WaitState::default(),
        mirror: None,
    });

    let desktop = |request| match client_accounts::handle(&store, request, true) {
        Ok(value) => json!({"status": 200, "body": value}),
        Err(error) => json!({"status": 409, "body": {"error": error}}),
    };
    let phone = |request: Value, key: &str| {
        let request = Request {
            method: "POST".into(),
            path: "/api/client-accounts".into(),
            query: format!("k={key}"),
            body: request.to_string(),
        };
        let Dispatch::Response(response) = dispatch(&state, &host, &request, Transport::Local) else {
            panic!("account API should return a JSON response");
        };
        json!({
            "status": response.status,
            "body": serde_json::from_slice::<Value>(&response.body).unwrap(),
        })
    };

    let mut report = serde_json::Map::new();
    for id in ["chatgpt", "claude", "grok", "kiro", "cursor", "antigravity", "grok-bot", "unknown-fixture-client"] {
        let list = json!({"action":"list", "clientId":id});
        let before = desktop(list.clone());
        let revision = before["body"]["revision"].as_u64().unwrap_or(0);
        report.insert(id.into(), json!({
            "desktop": before,
            "pairedPhone": phone(list.clone(), PAIRING),
            "unpairedPhone": phone(list.clone(), "unpaired"),
            "phoneLogin": phone(json!({"action":"login", "clientId":id, "revision":revision}), PAIRING),
            "phoneRegister": phone(json!({"action":"register", "clientId":id, "path":"fixture-profile", "revision":revision}), PAIRING),
            "phoneSelectWithPath": phone(json!({"action":"select", "clientId":id,"id":"missing-account","path":"fixture-profile","revision":revision}), PAIRING),
            "phoneRemoveWithPath": phone(json!({"action":"remove", "clientId":id,"id":"missing-account","path":"fixture-profile","revision":revision}), PAIRING),
            "phoneRemoveUnknown": phone(json!({"action":"remove", "clientId":id,"id":"missing-account","revision":revision}), PAIRING),
            "phoneRemoveUnpaired": phone(json!({"action":"remove", "clientId":id,"id":"missing-account","revision":revision}), "unpaired"),
            "unknownAccount": phone(json!({"action":"select", "clientId":id,"id":"missing-account","revision":revision}), PAIRING),
            "staleRevision": phone(json!({"action":"select", "clientId":id,"id":"missing-account","revision":revision+1}), PAIRING),
            "desktopAfterRejections": desktop(list),
        }));
    }
    println!("LINGER_ACCOUNT_ROUTE_PROBE={}", Value::Object(report));
}
