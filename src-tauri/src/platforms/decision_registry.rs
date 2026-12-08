//! Backend-scoped routing and delivery journal shared by all decision producers.
//! Native adapters retain their original callbacks; these handles never cross
//! backend lifetimes. Only hashes of answers enter the delivery journal.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[derive(Default)]
pub struct DecisionRegistry {
    entries: HashMap<String, Entry>,
    journal: HashMap<String, Value>,
    path: Option<PathBuf>,
    blocked: Option<String>,
    account_scope: String,
    paused: bool,
}
struct Entry {
    session: String,
    original: String,
    key: String,
    card: Value,
    active: bool,
    submitting: bool,
}
static REGISTRY: OnceLock<Mutex<DecisionRegistry>> = OnceLock::new();
fn global() -> &'static Mutex<DecisionRegistry> {
    REGISTRY.get_or_init(Default::default)
}
fn scope(session: &str) -> &str {
    session.strip_prefix("cursor:").unwrap_or(session)
}
fn digest(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string().as_bytes()))
}

pub fn initialize(dir: &Path) -> Result<(), String> {
    let mut registry = global().lock().map_err(|_| "决策登记不可用")?;
    if let Err(error) = crate::wait::decision::initialize(dir) {
        registry.blocked = Some(error.clone());
        return Err(error);
    }
    let result = registry.load(dir.join("decision-deliveries-v1.json"));
    if let Err(error) = &result {
        registry.blocked = Some(error.clone());
    }
    result
}
pub fn requires_handles() -> bool {
    let r = global().lock().unwrap();
    r.path.is_some() || r.blocked.is_some()
}
/// Source queries only: no answer is reconstructed or automatically resent.
pub fn spawn_reconciliation(app: tauri::AppHandle) {
    use tauri::Manager;
    let _ = std::thread::Builder::new()
        .name("decision-reconcile".into())
        .spawn(move || {
            let mut queried = HashMap::<String, std::time::Instant>::new();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                let candidates = {
                    let r = global().lock().unwrap();
                    r.entries
                        .iter()
                        .filter(|(_, e)| {
                            e.active
                                && !e.submitting
                                && r.journal.get(&e.key).is_some_and(|v| {
                                    v["state"] != "written" && v["state"] != "resolved"
                                })
                        })
                        .map(|(h, e)| (h.clone(), e.session.clone()))
                        .collect::<Vec<_>>()
                };
                let current = candidates
                    .iter()
                    .map(|(h, _)| h.clone())
                    .collect::<HashSet<_>>();
                queried.retain(|h, _| current.contains(h));
                for (handle, session) in candidates {
                    if queried
                        .get(&handle)
                        .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(30))
                    {
                        continue;
                    }
                    queried.insert(handle.clone(), std::time::Instant::now());
                    let _ = crate::commands::resolve_decision_json(
                        &app.state::<crate::store::Store>(),
                        &app.state::<crate::autochat::LingerBridge>(),
                        &session,
                        &handle,
                        "",
                        "reconcile",
                        None,
                    );
                }
            }
        });
}
pub fn pause_account() {
    let mut r = global().lock().unwrap();
    r.entries.clear();
    r.paused = true;
}
pub fn bind_account(owner: &str) {
    let mut r = global().lock().unwrap();
    if r.account_scope != owner {
        r.entries.clear();
        r.account_scope = owner.into();
    }
    r.paused = false;
}
impl DecisionRegistry {
    fn load(&mut self, path: PathBuf) -> Result<(), String> {
        if self.path.is_some() {
            return Ok(());
        }
        if path.exists() {
            let file: Value =
                serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            if file["schemaVersion"] != 1 {
                return Err("决策回执版本不受支持".into());
            }
            self.journal =
                serde_json::from_value(file["deliveries"].clone()).map_err(|e| e.to_string())?;
            // The old process may have only queued a write. A fresh producer
            // still reporting that request is authoritative evidence to keep
            // it visible for reconciliation, never to send it again.
            for row in self.journal.values_mut() {
                if row["state"] != "not_sent" && row["state"] != "resolved" {
                    row["state"] = json!("delivery_unknown");
                }
            }
        }
        self.path = Some(path);
        Ok(())
    }
    fn persist(&self) -> Result<(), String> {
        if let Some(path) = &self.path {
            crate::store::write_json_atomic(
                path,
                &json!({"schemaVersion":1,"deliveries":self.journal}),
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    pub fn project(&mut self, mut live: Value) -> Result<Value, String> {
        if let Some(error) = &self.blocked {
            return Err(error.clone());
        }
        if self.paused {
            return Err("账号正在切换".into());
        }
        let mut seen = HashSet::new();
        for (session, row) in live.as_object_mut().into_iter().flatten() {
            let cards = row["decisions"].as_array().cloned().unwrap_or_else(|| {
                row.get("pendingDecision")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .into_iter()
                    .collect()
            });
            let mut visible = Vec::new();
            let mut unique = HashSet::new();
            for mut card in cards {
                let Some(original) = card["bubbleId"].as_str().map(str::to_owned) else {
                    continue;
                };
                // A merged view may already have been projected. Never wrap it twice.
                if original.starts_with("decision:") {
                    visible.push(card);
                    seen.insert(original);
                    continue;
                }
                let mut identity = card.clone();
                for field in ["connected", "deliveryState", "hostId", "backendInstanceId", "recoveryHint", "surfaceConflict"] {
                    identity.as_object_mut().unwrap().remove(field);
                }
                // MCP reconnects receive fresh transient routing handles while
                // retaining the source decision identity and revision.
                if identity["source"] == "mcp" {
                    identity.as_object_mut().unwrap().remove("bubbleId");
                    identity.as_object_mut().unwrap().remove("decisionHandle");
                }
                let account = self
                    .account_scope
                    .rsplit_once(':')
                    .map(|(id, _)| id)
                    .unwrap_or(&self.account_scope);
                let key = digest(&json!([account, scope(session), identity]));
                if !unique.insert(key.clone()) {
                    continue;
                }
                let handle = match self.entries.iter().find(|(_, e)| e.key == key) {
                    Some((h, _)) => h.clone(),
                    None => format!("decision:{}", crate::wait::decision::nonce()?),
                };
                seen.insert(handle.clone());
                let entry = self.entries.entry(handle.clone()).or_insert_with(|| Entry {
                    session: scope(session).into(),
                    original: original.clone(),
                    key: key.clone(),
                    card: card.clone(),
                    active: true,
                    submitting: false,
                });
                entry.active = true;
                entry.original = original;
                entry.card = card.clone();
                card["sourceBubbleId"] = card["bubbleId"].clone();
                card["bubbleId"] = json!(handle);
                card["decisionHandle"] = card["bubbleId"].clone();
                if let Some(identity) = crate::wait::decision::identity() {
                    card["hostId"] = json!(identity.host_id);
                    card["backendInstanceId"] = json!(identity.backend_instance_id);
                }
                if let Some(receipt) = self.journal.get(&key) {
                    if receipt["state"] == "written" || receipt["state"] == "resolved" {
                        continue;
                    }
                    card["deliveryState"] = json!("delivery_unknown");
                    card["allowAccept"] = json!(false);
                    card["allowReject"] = json!(false);
                    card["recoveryHint"] =
                        json!("投递结果待核对，请在原客户端确认；可切换处理其他请求");
                }
                visible.push(card);
            }
            // Blocking requests are discoverable first, but every queue item is selectable.
            visible.sort_by_key(|c| c["blocking"] == false);
            row["decisionCount"] = json!(visible.len());
            row["pendingDecision"] = visible.first().cloned().unwrap_or(Value::Null);
            row["decisions"] = json!(visible);
        }
        for (handle, entry) in &mut self.entries {
            entry.active = seen.contains(handle);
        }
        // Bound transient handles without discarding a durable delivery record.
        if self.entries.len() > 8192 {
            self.entries.retain(|_, e| e.active || e.submitting);
        }
        Ok(live)
    }
    fn begin(
        &mut self,
        session: &str,
        handle: &str,
        kind: &str,
        action: &str,
        answers: Option<&Value>,
    ) -> Result<Start, String> {
        let e = self
            .entries
            .get_mut(handle)
            .ok_or("决策属于其他宿主、旧连接或已失效")?;
        if e.session != scope(session) || e.card["kind"] != kind {
            return Err("决策作用域或类型不匹配".into());
        }
        let canonical = if kind == "ask_question" {
            crate::wait::decision::response(&e.card, action, answers)?["answers"].clone()
        } else if action == "reject" {
            json!([])
        } else {
            answers.cloned().unwrap_or(Value::Null)
        };
        let fingerprint = digest(&json!([action, canonical]));
        if let Some(receipt) = self.journal.get(&e.key) {
            if receipt["fingerprint"] == fingerprint && receipt["state"] == "written" {
                return Ok(Start::Receipt(receipt["receipt"].clone()));
            }
            return Err("决策已提交或投递结果待核对，请勿重复发送".into());
        }
        if !e.active || e.submitting {
            return Err("决策已失效或正在提交".into());
        }
        if e.card["connected"] == false {
            return Err("原决策通道正在重连".into());
        }
        if action == "accept" && e.card["allowAccept"] == false
            || action == "reject" && e.card["allowReject"] == false
        {
            return Err("来源不允许此操作".into());
        }
        if kind == "ask_question" {
            crate::wait::decision::response(&e.card, action, answers)?;
        }
        e.submitting = true;
        let original = e.original.clone();
        let key = e.key.clone();
        self.journal.insert(key.clone(),json!({"state":"submitting","fingerprint":fingerprint,"policy":"ask_user","origin":"explicit-decision-submit"}));
        if let Err(error) = self.persist() {
            self.journal.remove(&key);
            self.entries.get_mut(handle).unwrap().submitting = false;
            return Err(format!("决策回执写入失败，尚未发送：{error}"));
        }
        Ok(Start::Send(original))
    }
    fn finish(&mut self, handle: &str, result: &Result<Value, String>) -> Result<(), String> {
        let e = self.entries.get_mut(handle).ok_or("决策登记丢失")?;
        e.submitting = false;
        let receipt = self.journal.get_mut(&e.key).ok_or("决策回执丢失")?;
        match result {
            Ok(result) => {
                receipt["state"] = json!("written");
                receipt["receipt"] = json!({"ok":true,"status":result["status"].as_str().unwrap_or("written"),"receiptLevel":result["receiptLevel"].as_str().unwrap_or("adapter"),"decisionHandle":handle});
            }
            Err(error) => {
                receipt["state"] = json!(if error.starts_with("[decision_not_sent]") {
                    "not_sent"
                } else {
                    "delivery_unknown"
                });
            }
        }
        // A failed completion write leaves the durable pre-send fence intact.
        self.persist()
    }
}
enum Start {
    Receipt(Value),
    Send(String),
}
/// A fresh read may retire an ended request. Retry is enabled only when the
/// journal proves the previous attempt never reached the source transport.
pub fn reconcile<F: FnOnce(&str, &Value) -> Result<Value, String>>(
    session: &str,
    handle: &str,
    probe: F,
) -> Result<Value, String> {
    let (original, card, key) = {
        let registry = global().lock().unwrap();
        let e = registry
            .entries
            .get(handle)
            .filter(|e| e.session == scope(session) && e.active)
            .ok_or("决策属于其他宿主、旧连接或已失效")?;
        if e.submitting {
            return Err("决策正在提交，请等待回执".into());
        }
        (e.original.clone(), e.card.clone(), e.key.clone())
    };
    let observed = match probe(&original, &card) {
        Ok(v) => v,
        Err(_) => json!({"state":"unknown","authoritative":false}),
    };
    let mut registry = global().lock().unwrap();
    if !registry.entries.get(handle).is_some_and(|e| {
        e.session == scope(session)
            && e.key == key
            && e.original == original
            && e.active
            && !e.submitting
    }) {
        return Err("核对期间决策连接已变化".into());
    }
    let result = registry.apply_reconciliation(&key, &observed)?;
    drop(registry);
    crate::bridge::request_state_push();
    Ok(result)
}
impl DecisionRegistry {
    fn commit_reconciled(&mut self, key: &str, row: Value) -> Result<(), String> {
        let previous = self.journal.insert(key.into(), row);
        if let Err(error) = self.persist() {
            if let Some(row) = previous {
                self.journal.insert(key.into(), row);
            } else {
                self.journal.remove(key);
            }
            return Err(error);
        }
        Ok(())
    }
    fn apply_reconciliation(&mut self, key: &str, observed: &Value) -> Result<Value, String> {
        if let Some(row) = self.journal.get(key).filter(|r| r["state"] == "written") {
            return Ok(row["receipt"].clone());
        }
        let authoritative = observed["authoritative"] == true;
        match observed["state"].as_str().unwrap_or("unknown") {
            "accepted" if authoritative => {
                let mut row = self.journal.get(key).cloned().unwrap_or_else(|| json!({}));
                row["state"] = json!("written");
                row["receipt"] = json!({"ok":true,"state":"accepted","status":"accepted","receiptLevel":observed["receiptLevel"].as_str().unwrap_or("source-query"),"retryAllowed":false});
                let result = row["receipt"].clone();
                self.commit_reconciled(key, row)?;
                Ok(result)
            }
            "resolved" | "changed" if authoritative => {
                let mut row = self.journal.get(key).cloned().unwrap_or_else(|| json!({}));
                row["state"] = json!("resolved");
                row["resolutionOrigin"] = json!("fresh-source-query");
                self.commit_reconciled(key, row)?;
                Ok(
                    json!({"ok":true,"state":"resolved","retryAllowed":false,"message":"原端已结束或更新此请求"}),
                )
            }
            "pending" if authoritative => {
                let retry = self
                    .journal
                    .get(key)
                    .is_none_or(|r| r["state"] == "not_sent")
                    && observed["connected"] == true;
                if retry {
                    let previous = self.journal.remove(key);
                    if let Err(error) = self.persist() {
                        if let Some(row) = previous {
                            self.journal.insert(key.into(), row);
                        }
                        return Err(error);
                    }
                }
                Ok(
                    json!({"ok":true,"state":if retry{"pending"}else{"delivery_unknown"},"retryAllowed":retry,"requiresOriginal":!retry,"message":if retry{"原请求仍待回答，已允许你重新提交"}else{"原请求仍可见，但尚不能证明上次未投递，请在原端确认"}}),
                )
            }
            _ => Ok(
                json!({"ok":true,"state":"delivery_unknown","retryAllowed":false,"requiresOriginal":true,"message":"此来源无法确认投递结果，请定位原会话处理或稍后处理此卡"}),
            ),
        }
    }
}
pub fn project(live: Value) -> Value {
    match global().lock().unwrap().project(live.clone()) {
        Ok(v) => v,
        Err(_) => {
            let mut live = live;
            for (_, row) in live.as_object_mut().into_iter().flatten() {
                let mut cards = row["decisions"].as_array().cloned().unwrap_or_else(|| {
                    row.get("pendingDecision")
                        .filter(|v| !v.is_null())
                        .cloned()
                        .into_iter()
                        .collect()
                });
                for card in &mut cards {
                    card["allowAccept"] = json!(false);
                    card["allowReject"] = json!(false);
                    card["deliveryState"] = json!("delivery_unknown");
                    card["recoveryHint"] = json!("决策存储或连接身份暂不可用，请在原客户端处理");
                }
                row["pendingDecision"] = cards.first().cloned().unwrap_or(Value::Null);
                row["decisionCount"] = json!(cards.len());
                row["decisions"] = json!(cards);
                row["decisionError"] = json!("决策身份不可用，请在原客户端处理");
            }
            live
        }
    }
}
pub fn dispatch<F: FnOnce(&str, &Value) -> Result<Value, String>>(
    session: &str,
    handle: &str,
    kind: &str,
    action: &str,
    answers: Option<&Value>,
    send: F,
) -> Result<Value, String> {
    let start = global()
        .lock()
        .unwrap()
        .begin(session, handle, kind, action, answers)?;
    let Start::Send(original) = start else {
        if let Start::Receipt(receipt) = start {
            return Ok(receipt);
        }
        unreachable!()
    };
    let card = global()
        .lock()
        .unwrap()
        .entries
        .get(handle)
        .ok_or("决策登记丢失")?
        .card
        .clone();
    let result = send(&original, &card);
    let persisted = global().lock().unwrap().finish(handle, &result);
    crate::bridge::request_state_push();
    persisted.map_err(|_| "已尝试投递但回执未落盘，请在原客户端核对，勿重发".to_string())?;
    result.map(|mut result| {
        if !result.is_object() {
            result = json!({"ok":true});
        }
        if result.get("status").is_none() {
            result["status"] = json!("written");
        }
        if result.get("receiptLevel").is_none() {
            result["receiptLevel"] = json!("adapter");
        }
        result["decisionHandle"] = json!(handle);
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn connection_metadata_keeps_handle_and_durable_fence_for_the_same_source(){
        let mut registry=DecisionRegistry::default();let first=registry.project(live()).unwrap();let handle=first["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();registry.begin("s",handle,"ask_question","reject",None).unwrap();registry.finish(handle,&Err("unknown transport".into())).unwrap();
        let mut offline=live();offline["s"]["decisions"][0]["connected"]=json!(false);offline["s"]["decisions"][0]["recoveryHint"]=json!("reconnect");offline["s"]["decisions"][0]["surfaceConflict"]=json!(true);
        let projected=registry.project(offline).unwrap();assert_eq!(projected["s"]["pendingDecision"]["bubbleId"],handle);assert_eq!(projected["s"]["pendingDecision"]["deliveryState"],"delivery_unknown");assert!(registry.begin("s",handle,"ask_question","reject",None).is_err());
    }
    #[test]
    fn reconciliation_persistence_failure_does_not_hide_unknown_requests() {
        let dir = std::env::temp_dir().join(format!(
            "linger-reconcile-{}",
            crate::wait::decision::nonce().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut r = DecisionRegistry::default();
        let v = r.project(live()).unwrap();
        let h = v["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
        r.begin("s", h, "ask_question", "reject", None).unwrap();
        r.finish(h, &Err("uncertain".into())).unwrap();
        let key = r.entries[h].key.clone();
        r.path = Some(dir.clone());
        assert!(r
            .apply_reconciliation(&key, &json!({"state":"accepted","authoritative":true}))
            .is_err());
        assert_eq!(r.journal[&key]["state"], "delivery_unknown");
        assert_eq!(r.project(live()).unwrap()["s"]["decisionCount"], 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn restart_rebinds_fresh_handles_and_keeps_ended_requests_terminal() {
        for ended in [false, true] {
            let dir = std::env::temp_dir().join(format!(
                "linger-rebind-海鸥 {}",
                crate::wait::decision::nonce().unwrap()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("deliveries.json");
            let mut a = DecisionRegistry::default();
            a.load(path.clone()).unwrap();
            let v = a.project(live()).unwrap();
            let old = v["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
            a.begin("s", old, "ask_question", "reject", None).unwrap();
            a.finish(old, &Err("[decision_not_sent] disconnected".into()))
                .unwrap();
            let key = a.entries[old].key.clone();
            if ended {
                a.apply_reconciliation(&key, &json!({"state":"resolved","authoritative":true}))
                    .unwrap();
            }
            let mut b = DecisionRegistry::default();
            b.load(path).unwrap();
            let fresh = b.project(live()).unwrap();
            assert!(b.begin("s", old, "ask_question", "reject", None).is_err());
            if ended {
                assert_eq!(fresh["s"]["decisionCount"], 0);
            } else {
                let handle = fresh["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
                assert_ne!(old, handle);
                assert_eq!(
                    b.apply_reconciliation(
                        &key,
                        &json!({"state":"pending","connected":true,"authoritative":true})
                    )
                    .unwrap()["retryAllowed"],
                    true
                );
                assert!(b.begin("s", handle, "ask_question", "reject", None).is_ok());
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn reconciliation_never_retries_unknown_delivery_but_restores_proven_not_sent() {
        for (failure, retry) in [
            ("pipe broke after write", false),
            ("[decision_not_sent] owner disconnected", true),
        ] {
            let mut r = DecisionRegistry::default();
            let v = r.project(live()).unwrap();
            let h = v["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
            r.begin("s", h, "ask_question", "reject", None).unwrap();
            r.finish(h, &Err(failure.into())).unwrap();
            let key = r.entries[h].key.clone();
            let observed = r
                .apply_reconciliation(
                    &key,
                    &json!({"state":"pending","authoritative":true,"connected":true}),
                )
                .unwrap();
            assert_eq!(observed["retryAllowed"], retry);
            assert_eq!(
                r.begin("s", h, "ask_question", "reject", None).is_ok(),
                retry
            );
        }
    }
    #[test]
    fn reconciliation_can_confirm_native_ack_or_retire_ended_request_without_sending() {
        for state in ["accepted", "resolved", "changed"] {
            let mut r = DecisionRegistry::default();
            let v = r.project(live()).unwrap();
            let h = v["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
            r.begin("s", h, "ask_question", "reject", None).unwrap();
            r.finish(h, &Err("ACK lost".into())).unwrap();
            let key = r.entries[h].key.clone();
            r.apply_reconciliation(&key, &json!({"state":state,"authoritative":false}))
                .unwrap();
            assert_eq!(r.journal[&key]["state"], "delivery_unknown");
            r.apply_reconciliation(&key, &json!({"state":state,"authoritative":true}))
                .unwrap();
            assert_eq!(r.project(live()).unwrap()["s"]["decisionCount"], 0);
        }
    }
    fn live() -> Value {
        json!({"s":{"decisions":[{"source":"fixture","bubbleId":"same","kind":"ask_question","questions":[{"id":"q","prompt":"Q","required":false,"allowCustomText":true,"options":[]}]}]}})
    }
    #[test]
    fn scope_revision_and_backend_fences() {
        let mut a = DecisionRegistry::default();
        let mut b = DecisionRegistry::default();
        let v = a.project(live()).unwrap();
        let h = v["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
        b.project(live()).unwrap();
        assert!(b.begin("s", h, "ask_question", "reject", None).is_err());
        assert!(a.begin("other", h, "ask_question", "reject", None).is_err());
        let mut changed = live();
        changed["s"]["decisions"][0]["revision"] = json!(2);
        a.project(changed).unwrap();
        assert!(a.begin("s", h, "ask_question", "reject", None).is_err());
    }
    #[test]
    fn receipts_replay_without_reexecuting_and_never_store_secret() {
        let mut a = DecisionRegistry::default();
        let v = a.project(live()).unwrap();
        let h = v["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
        let answers = json!([{"questionId":"q","text":"private-answer"}]);
        assert!(matches!(
            a.begin("s", h, "ask_question", "accept", Some(&answers))
                .unwrap(),
            Start::Send(_)
        ));
        assert!(a
            .begin("s", h, "ask_question", "accept", Some(&answers))
            .is_err());
        a.finish(h, &Ok(json!({"ok":true,"receiptLevel":"native-ack"})))
            .unwrap();
        assert!(matches!(
            a.begin("s", h, "ask_question", "accept", Some(&answers))
                .unwrap(),
            Start::Receipt(_)
        ));
        assert!(!serde_json::to_string(&a.journal)
            .unwrap()
            .contains("private-answer"));
        assert!(a.begin("s", h, "ask_question", "reject", None).is_err());
    }
    #[test]
    fn storage_failure_does_not_begin_delivery_and_account_change_invalidates_handles() {
        let dir = std::env::temp_dir().join(format!(
            "linger-registry-{}",
            crate::wait::decision::nonce().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut a = DecisionRegistry::default();
        a.path = Some(dir.clone());
        a.account_scope = "account-A:1".into();
        let v = a.project(live()).unwrap();
        let h = v["s"]["pendingDecision"]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(a.begin("s", &h, "ask_question", "reject", None).is_err());
        assert!(a.journal.is_empty());
        a.path = None;
        a.entries.clear();
        a.account_scope = "account-B:2".into();
        a.project(live()).unwrap();
        assert!(a.begin("s", &h, "ask_question", "reject", None).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn crash_fence_recovers_as_unknown_while_other_queue_items_remain_actionable() {
        let dir = std::env::temp_dir().join(format!(
            "linger-decision-{}",
            crate::wait::decision::nonce().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("deliveries.json");
        let mut a = DecisionRegistry::default();
        a.load(path.clone()).unwrap();
        let v = a.project(live()).unwrap();
        let h = v["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
        a.begin("s", h, "ask_question", "reject", None).unwrap();
        drop(a);
        let mut b = DecisionRegistry::default();
        b.load(path).unwrap();
        let mut input = live();
        let mut second = input["s"]["decisions"][0].clone();
        second["bubbleId"] = json!("second");
        input["s"]["decisions"].as_array_mut().unwrap().push(second);
        let v = b.project(input).unwrap();
        assert_eq!(v["s"]["decisionCount"], 2);
        assert_eq!(v["s"]["decisions"][0]["deliveryState"], "delivery_unknown");
        let h2 = v["s"]["decisions"][1]["bubbleId"].as_str().unwrap();
        assert!(b.begin("s", h2, "ask_question", "reject", None).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
