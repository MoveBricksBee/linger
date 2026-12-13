//! Structured MCP decisions. Caller ids are correlation keys, never routing handles.
use super::{BridgeReply, WaitState};
use p256::elliptic_curve::rand_core::{OsRng, RngCore};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
static OBSERVED: OnceLock<Mutex<Option<WaitState>>> = OnceLock::new();
static IDENTITY: OnceLock<Identity> = OnceLock::new();
pub fn identity() -> Option<&'static Identity> {
    IDENTITY.get()
}
pub(super) fn reply_key(session: &str, workspace: Option<&str>, input: &Value) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(json!([session, workspace, input]).to_string().as_bytes())
    )
}
#[derive(Clone, Debug)]
pub struct Identity {
    pub host_id: String,
    pub backend_instance_id: String,
}
impl Identity {
    pub fn load(dir: &std::path::Path) -> Result<Self, String> {
        use std::io::Write;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let path = dir.join("decision-host-id");
        // Publish a fully written identity. A competing process must never read
        // a newly created but still empty destination file.
        if !path.exists() {
            let id = nonce()?;
            let staging = dir.join(format!(".decision-host-{}", nonce()?));
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&staging)
                .map_err(|e| e.to_string())?;
            file.write_all(id.as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|e| e.to_string())?;
            drop(file);
            let published = std::fs::hard_link(&staging, &path);
            let _ = std::fs::remove_file(&staging);
            match published {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        let host_id = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        if host_id.len() != 64 || !host_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("宿主身份文件无效，请修复数据目录".into());
        }
        Ok(Self {
            host_id,
            backend_instance_id: nonce()?,
        })
    }
}
pub fn initialize(dir: &std::path::Path) -> Result<(), String> {
    if IDENTITY.get().is_none() {
        let _ = IDENTITY.set(Identity::load(dir)?);
    }
    Ok(())
}
pub fn observe(wait: WaitState) {
    *OBSERVED.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(wait);
}
pub fn merge_live(mut live: Value) -> Value {
    let wait = OBSERVED
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .clone();
    if let Some(wait) = wait {
        for (id, row) in wait.structured_live().as_object().into_iter().flatten() {
            let mut combined = live.get(id).cloned().unwrap_or_else(|| json!({}));
            let existing = combined
                .get("decisions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_else(|| {
                    combined
                        .get("pendingDecision")
                        .filter(|v| !v.is_null())
                        .cloned()
                        .into_iter()
                        .collect()
                });
            let mut cards = row["decisions"].as_array().unwrap().clone();
            cards.extend(existing);
            combined["pendingDecision"] = cards[0].clone();
            combined["decisionCount"] = json!(cards.len());
            combined["decisions"] = json!(cards);
            live[id] = combined;
        }
    }
    live
}
pub fn resolve(
    session: &str,
    handle: &str,
    action: &str,
    answers: Option<&Value>,
) -> Result<Value, String> {
    let wait = OBSERVED
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .clone()
        .ok_or("决策后端未连接")?;
    wait.resolve_structured(session, handle, action, answers)
}
pub fn status(session: &str, handle: &str) -> Result<Value, String> {
    let wait = OBSERVED
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .clone()
        .ok_or("决策后端未连接")?;
    Ok(wait.structured_status(session, handle))
}

impl WaitState {
    pub fn structured_status(&self, session: &str, handle: &str) -> Value {
        let inner = self.inner.lock().unwrap();
        match inner.queue.iter().find(|e| {
            e.session_id == session
                && e.decision
                    .as_ref()
                    .is_some_and(|c| c["decisionHandle"] == handle)
        }) {
            Some(e) => {
                json!({"state":"pending","authoritative":true,"connected":e.reply_tx.is_some()&&e.source_client_id.as_ref().is_some_and(|id|inner.connections.contains_key(id))})
            }
            None => json!({"state":"resolved","authoritative":true}),
        }
    }
    pub fn has_structured_decision(&self, session: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .queue
            .iter()
            .any(|e| e.session_id == session && e.decision.is_some())
    }
    pub fn structured_live(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let mut live = json!({});
        for e in &inner.queue {
            let Some(card) = &e.decision else { continue };
            let mut card = card.clone();
            card.as_object_mut().unwrap().remove("_input");
            card["sessionId"] = json!(e.session_id);
            card["workspaceId"] = json!(e.workspace);
            card["connected"] = json!(e.reply_tx.is_some());
            if live.get(&e.session_id).is_none() {
                live[&e.session_id] = json!({"source":"mcp","pendingDecision":card,"decisions":[],"generating":false});
            }
            live[&e.session_id]["decisions"]
                .as_array_mut()
                .unwrap()
                .push(card);
            let count = live[&e.session_id]["decisions"].as_array().unwrap().len();
            live[&e.session_id]["decisionCount"] = json!(count);
        }
        live
    }
    pub fn resolve_structured(
        &self,
        session: &str,
        handle: &str,
        action: &str,
        answers: Option<&Value>,
    ) -> Result<Value, String> {
        let mut inner = self.inner.lock().unwrap();
        let index = inner
            .queue
            .iter()
            .position(|e| {
                e.session_id == session
                    && e.decision
                        .as_ref()
                        .is_some_and(|c| c["decisionHandle"] == handle)
            })
            .ok_or("决策已失效或属于其他宿主/会话")?;
        let e = &inner.queue[index];
        let card = e.decision.as_ref().unwrap();
        let result = response(card, action, answers)?;
        let text = serde_json::to_string(&result).map_err(|e| e.to_string())?;
        let wire = e.wire_id();
        let tx = e
            .reply_tx
            .as_ref()
            .ok_or("[decision_not_sent] 原调用正在重连，请稍后重试")?;
        tx.send(BridgeReply::Frame(json!({"type":"resolve","payload":{"requestId":wire,"sessionId":session,"text":text,"images":[],"decisionResponse":result}}))).map_err(|_|"[decision_not_sent] 原调用已断开，答案未发送")?;
        let key = reply_key(session, e.workspace.as_deref(), &card["_input"]);
        if inner.decision_results.len() >= 128 {
            inner.decision_results.clear();
        }
        inner.decision_results.insert(key, result);
        let removed = inner.queue.remove(index).unwrap();
        let now = super::now_ms();
        let composer_id = super::replying_composer_after_resolve(&removed);
        let meta = inner
            .session_meta
            .entry(removed.session_id.clone())
            .or_insert_with(|| super::SessionMeta::new(now));
        meta.block_new_waits = false;
        meta.model_wait_open = false;
        meta.model_wait_at = None;
        meta.replying = Some(super::Replying {
            since: now,
            composer_id,
            stopped_at: None,
            confirmed_running_at: None,
        });
        drop(inner);
        self.persist_inflight();
        crate::bridge::request_state_push();
        Ok(json!({"ok":true,"status":"written","receiptLevel":"bridge","decisionHandle":handle}))
    }
}

pub fn nonce() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| "无法生成决策身份")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn card(input: &Value) -> Result<Value, String> {
    if input.to_string().len() > 256_000 {
        return Err("决策内容过大".into());
    }
    if input["schemaVersion"] != 1 {
        return Err("不支持的决策协议版本".into());
    }
    if input
        .get("revision")
        .is_some_and(|v| v.as_u64().is_none_or(|n| n == 0))
    {
        return Err("决策版本无效".into());
    }
    let id = input["decisionId"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        .ok_or("缺少决策ID")?;
    let questions = input["questions"]
        .as_array()
        .filter(|q| !q.is_empty() && q.len() <= 64)
        .ok_or("决策问题数量无效")?;
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for q in questions {
        if q.get("options").is_some_and(|v| !v.is_array()) {
            return Err("选项必须是数组".into());
        }
        for name in ["required", "allowCustomText", "secret"] {
            if q.get(name).is_some_and(|v| !v.is_boolean()) {
                return Err("问题布尔字段无效".into());
            }
        }
        let qid = q["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("缺少问题ID")?;
        if !seen.insert(qid) {
            return Err("问题ID重复".into());
        }
        let mode = q["selectionMode"].as_str().unwrap_or("single");
        if !matches!(mode, "single" | "multiple") {
            return Err("无效选择模式".into());
        }
        let mut options = Vec::new();
        let mut ids = HashSet::new();
        for option in q["options"].as_array().into_iter().flatten() {
            let oid = option["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("缺少选项ID")?;
            if !ids.insert(oid) {
                return Err("选项ID重复".into());
            }
            let label = option["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("缺少选项标签")?;
            options.push(json!({"id":oid,"label":label,"description":option["description"].as_str().unwrap_or("")}));
        }
        if options.len() > 128 {
            return Err("选项数量过多".into());
        }
        normalized.push(json!({"id":qid,"prompt":q["prompt"].as_str().ok_or("缺少问题内容")?,"options":options,
            "selectionMode":mode,"required":q["required"].as_bool().unwrap_or(true),
            "allowCustomText":q["allowCustomText"].as_bool().unwrap_or(true),"secret":q["secret"].as_bool().unwrap_or(false)}));
    }
    let handle = format!("mcp-decision:{}", nonce()?);
    Ok(
        json!({"schemaVersion":1,"source":"mcp","transport":"mcp","ownerId":input["_ownerId"].as_str(),"decisionId":id,"decisionHandle":handle,
        "hostId":IDENTITY.get().map(|i|i.host_id.as_str()),"backendInstanceId":IDENTITY.get().map(|i|i.backend_instance_id.as_str()),
        "bubbleId":handle,"revision":input["revision"].as_u64().unwrap_or(1),"kind":"ask_question",
        "title":input["title"].as_str().unwrap_or("需要你的决策"),"blocking":true,"allowAccept":true,
        "allowReject":input["allowReject"].as_bool().unwrap_or(true),"questions":normalized,
        "chatIndependent":false,"receiptLevel":"bridge"}),
    )
}

pub fn response(card: &Value, action: &str, answers: Option<&Value>) -> Result<Value, String> {
    if !matches!(action, "accept" | "reject") {
        return Err("无效决策操作".into());
    }
    if action == "reject" && card["allowReject"] == false {
        return Err("此决策不支持拒绝".into());
    }
    let mut result = Vec::new();
    if action == "accept" {
        let rows = answers.and_then(Value::as_array).ok_or("缺少答案")?;
        let mut supplied = HashSet::new();
        for row in rows {
            if row
                .get("selectedOptionIds")
                .zip(row.get("selected"))
                .is_some_and(|(a, b)| a != b)
                || row
                    .get("freeformText")
                    .zip(row.get("text"))
                    .is_some_and(|(a, b)| a != b)
            {
                return Err("答案兼容字段存在冲突".into());
            }
            for name in ["selectedOptionIds", "selected"] {
                if row.get(name).is_some_and(|v| !v.is_array()) {
                    return Err("答案选项必须是数组".into());
                }
            }
            for name in ["freeformText", "text"] {
                if row.get(name).is_some_and(|v| !v.is_string()) {
                    return Err("答案文本必须是字符串".into());
                }
            }
            let id = row["questionId"].as_str().ok_or("答案没有问题ID")?;
            if !supplied.insert(id)
                || !card["questions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|q| q["id"] == id)
            {
                return Err("重复或未知问题答案".into());
            }
        }
        for q in card["questions"].as_array().ok_or("问题无效")? {
            let a = rows.iter().find(|a| a["questionId"] == q["id"]);
            let text = a
                .and_then(|a| a.get("freeformText").or_else(|| a.get("text")))
                .and_then(Value::as_str)
                .map(|text| {
                    if q["secret"] == true {
                        text
                    } else {
                        text.trim()
                    }
                })
                .unwrap_or("");
            let selected = a
                .and_then(|a| a.get("selectedOptionIds").or_else(|| a.get("selected")))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if text.len() > 64000 {
                return Err("答案过长".into());
            }
            if !text.is_empty() && q["allowCustomText"] == false {
                return Err("此题不支持自由填写".into());
            }
            if selected.len() > 1 && q["selectionMode"] != "multiple" {
                return Err("此题只能单选".into());
            }
            let mut ids = HashSet::new();
            let mut labels = Vec::new();
            for id in &selected {
                let id = id.as_str().ok_or("无效选项ID")?;
                if !ids.insert(id) {
                    return Err("重复选择".into());
                }
                let option = q["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|o| o["id"] == id)
                    .ok_or("无效答案选项")?;
                labels.push(option["label"].as_str().unwrap_or(id));
            }
            if q["required"] != false && text.is_empty() && selected.is_empty() {
                return Err("请回答全部必填问题".into());
            }
            result.push(json!({"questionId":q["id"],"selectedOptionIds":selected,"labels":labels,"freeformText":text}));
        }
    }
    Ok(
        json!({"decisionId":card["decisionId"],"decisionHandle":card["decisionHandle"],"revision":card["revision"],"action":action,"answers":result}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completed_text_wait_and_followups_do_not_create_decisions() {
        let wait=WaitState::default();
        let (tx,_rx)=std::sync::mpsc::channel();
        wait.enqueue(super::super::WaitRequest::from_frame(&json!({"requestId":"reply-complete","sessionId":"s","message":"工作已完成。选择下一步或输入消息。","followups":["检查测试报告","开始下一个任务"]})),None,Some(tx));
        assert!(!wait.has_structured_decision("s"));
        assert_eq!(wait.structured_live(),json!({}));
    }
    #[test]
    fn secret_answers_preserve_exact_whitespace() {
        let c=card(&json!({"schemaVersion":1,"decisionId":"private","questions":[{"id":"p","prompt":"Password","secret":true}]})).unwrap();
        assert_eq!(
            response(
                &c,
                "accept",
                Some(&json!([{"questionId":"p","text":"  private fixture  "}]))
            )
            .unwrap()["answers"][0]["freeformText"],
            "  private fixture  "
        );
    }
    #[test]
    fn restored_decisions_require_exact_owner_rebind_and_fresh_handles() {
        let dir =
            std::env::temp_dir().join(format!("linger-wait-rebind 海鸥-{}", nonce().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replying.json");
        let mut f = fixture();
        f["_ownerId"] = json!("surviving-bridge");
        let request = super::super::WaitRequest::from_frame(
            &json!({"requestId":"old-wire","sessionId":"s","message":"Prompt","decision":f}),
        );
        let first = WaitState::default();
        first.enable_replying_persist(path.clone());
        let (tx, _) = std::sync::mpsc::channel();
        first.enqueue(request.clone(), None, Some(tx));
        let old = first.structured_live()["s"]["pendingDecision"]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        let restored = WaitState::default();
        restored.enable_replying_persist(path);
        assert_eq!(
            restored.restore_waiting_file(&HashSet::from(["s".into()])),
            1
        );
        let card = restored.structured_live()["s"]["pendingDecision"].clone();
        assert_eq!(card["connected"], false);
        assert_ne!(card["bubbleId"], old);
        assert!(restored
            .resolve_structured("s", &old, "reject", None)
            .is_err());
        let mut renewed = request.clone();
        renewed.request_id = "new-wire".into();
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(restored.adopt_renewal(&renewed, "new-client", tx).is_some());
        let new = restored.structured_live()["s"]["pendingDecision"].clone();
        assert_eq!(new["connected"], true);
        restored
            .resolve_structured("s", new["bubbleId"].as_str().unwrap(), "reject", None)
            .unwrap();
        assert_eq!(
            rx.recv().unwrap().to_frame()["payload"]["requestId"],
            "new-wire"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn identical_source_ids_from_distinct_bridge_owners_keep_separate_callbacks() {
        let wait = WaitState::default();
        let mut receivers = Vec::new();
        for owner in ["owner-a", "owner-b"] {
            let (tx, rx) = std::sync::mpsc::channel();
            receivers.push(rx);
            let mut f = fixture();
            f["_ownerId"] = json!(owner);
            wait.enqueue_in_workspace(
                super::super::WaitRequest::from_frame(
                    &json!({"requestId":owner,"sessionId":"s","decision":f}),
                ),
                None,
                Some(tx),
                Some(format!("workspace-{owner}")),
            );
        }
        let v = wait.structured_live();
        assert_eq!(v["s"]["decisionCount"], 2);
        assert_ne!(
            v["s"]["decisions"][0]["ownerId"],
            v["s"]["decisions"][1]["ownerId"]
        );
        assert_ne!(
            v["s"]["decisions"][0]["workspaceId"],
            v["s"]["decisions"][1]["workspaceId"]
        );
        let h = v["s"]["decisions"][1]["bubbleId"].as_str().unwrap();
        wait.resolve_structured("s", h, "reject", None).unwrap();
        assert_eq!(
            receivers[1].recv().unwrap().to_frame()["payload"]["requestId"],
            "owner-b"
        );
        assert!(receivers[0].try_recv().is_err());
    }
    fn fixture() -> Value {
        json!({"schemaVersion":1,"decisionId":"same","questions":[{"id":"q","prompt":"Choose","selectionMode":"multiple","allowCustomText":false,"options":[{"id":"a","label":"Alpha"},{"id":"b","label":"Beta"}]}]})
    }
    #[test]
    fn handles_are_server_generated_even_for_same_source_id() {
        let a = card(&fixture()).unwrap();
        let b = card(&fixture()).unwrap();
        assert_ne!(a["decisionHandle"], b["decisionHandle"]);
    }
    #[test]
    fn malformed_optional_answers_and_revision_are_rejected() {
        let mut f = fixture();
        f["questions"][0]["required"] = json!(false);
        let c = card(&f).unwrap();
        for a in [
            json!([{"questionId":"q","selectedOptionIds":"a"}]),
            json!([{"questionId":"q","text":123}]),
        ] {
            assert!(response(&c, "accept", Some(&a)).is_err());
        }
        for revision in [json!(0), json!("1"), json!(-1)] {
            f["revision"] = revision;
            assert!(card(&f).is_err());
        }
    }
    #[test]
    fn identity_is_atomic_under_competing_instances_and_unicode_paths() {
        let dir = std::env::temp_dir().join(format!("linger 决策 identity {}", nonce().unwrap()));
        let joins = (0..8)
            .map(|_| {
                let d = dir.clone();
                std::thread::spawn(move || Identity::load(&d).unwrap())
            })
            .collect::<Vec<_>>();
        let ids = joins
            .into_iter()
            .map(|j| j.join().unwrap())
            .collect::<Vec<_>>();
        assert!(ids.iter().all(|id| id.host_id == ids[0].host_id));
        assert_ne!(ids[0].backend_instance_id, ids[1].backend_instance_id);
        std::fs::write(dir.join("decision-host-id"), "broken").unwrap();
        assert!(Identity::load(&dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn validates_multi_and_rejects_forged_or_duplicate_answers() {
        let c = card(&fixture()).unwrap();
        let a = json!([{"questionId":"q","selectedOptionIds":["a","b"]}]);
        assert_eq!(
            response(&c, "accept", Some(&a)).unwrap()["answers"][0]["labels"],
            json!(["Alpha", "Beta"])
        );
        for a in [
            json!([{"questionId":"q","selectedOptionIds":["bad"]}]),
            json!([{"questionId":"q","selectedOptionIds":["a","a"]}]),
            json!([{"questionId":"other"}]),
            json!([{"questionId":"q","text":"forbidden"}]),
        ] {
            assert!(response(&c, "accept", Some(&a)).is_err())
        }
    }
    #[test]
    fn required_optional_and_rejection() {
        let mut f = fixture();
        let c = card(&f).unwrap();
        assert!(response(&c, "accept", Some(&json!([]))).is_err());
        assert!(response(&c, "reject", None).is_ok());
        f["questions"][0]["required"] = json!(false);
        assert!(response(&card(&f).unwrap(), "accept", Some(&json!([]))).is_ok());
    }
    #[test]
    fn duplicate_question_and_single_cardinality() {
        let mut f = fixture();
        f["questions"][0]["selectionMode"] = json!("single");
        assert!(response(
            &card(&f).unwrap(),
            "accept",
            Some(&json!([{"questionId":"q","selected":["a","b"]}]))
        )
        .is_err());
        f["questions"]
            .as_array_mut()
            .unwrap()
            .push(fixture()["questions"][0].clone());
        assert!(card(&f).is_err())
    }
    #[test]
    fn original_wait_receives_structured_answer_without_chat_consuming_it() {
        let wait = WaitState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let req = super::super::WaitRequest::from_frame(
            &json!({"requestId":"r","sessionId":"s","message":"choose","decision":fixture()}),
        );
        wait.enqueue(req, None, Some(tx));
        let live = wait.structured_live();
        let h = live["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
        assert!(wait
            .resolve_front("s", "ordinary chat".into(), vec![])
            .is_none());
        assert!(wait.resolve_structured("other", h, "reject", None).is_err());
        wait.resolve_structured(
            "s",
            h,
            "accept",
            Some(&json!([{"questionId":"q","selected":["b"]}])),
        )
        .unwrap();
        let frame = rx.recv().unwrap().to_frame();
        assert_eq!(frame["payload"]["requestId"], "r");
        assert_eq!(
            frame["payload"]["decisionResponse"]["answers"][0]["labels"],
            json!(["Beta"])
        );
        assert!(wait.resolve_structured("s", h, "reject", None).is_err());
    }
    #[test]
    fn queue_and_cross_backend_handles_are_isolated() {
        let a = WaitState::default();
        let b = WaitState::default();
        let mut receivers = vec![];
        for (wait, id) in [(&a, "r1"), (&a, "r2"), (&b, "r1")] {
            let (tx, rx) = std::sync::mpsc::channel();
            receivers.push(rx);
            let mut f = fixture();
            f["decisionId"] = json!(id);
            wait.enqueue(super::super::WaitRequest::from_frame(&json!({"requestId":id,"sessionId":"same","mcpClient":"chatgpt","message":"same","decision":f})),None,Some(tx));
        }
        let live = a.structured_live();
        assert_eq!(live["same"]["decisionCount"], 2);
        let h = live["same"]["decisions"][1]["bubbleId"].as_str().unwrap();
        assert!(b.resolve_structured("same", h, "reject", None).is_err());
        a.resolve_structured("same", h, "reject", None).unwrap();
        assert_eq!(
            receivers[1].recv().unwrap().to_frame()["payload"]["requestId"],
            "r2"
        );
        assert!(receivers[0].try_recv().is_err());
    }
    #[test]
    fn answered_request_renewal_replays_typed_result_to_new_wire_without_new_card() {
        let wait = WaitState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        wait.enqueue(
            super::super::WaitRequest::from_frame(
                &json!({"requestId":"one","sessionId":"s","decision":fixture()}),
            ),
            None,
            Some(tx),
        );
        let h = wait.structured_live()["s"]["pendingDecision"]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        wait.resolve_structured("s", &h, "reject", None).unwrap();
        rx.recv().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(wait
            .enqueue(
                super::super::WaitRequest::from_frame(
                    &json!({"requestId":"renewed","sessionId":"s","decision":fixture()})
                ),
                None,
                Some(tx)
            )
            .is_null());
        let f = rx.recv().unwrap().to_frame();
        assert_eq!(f["payload"]["requestId"], "renewed");
        assert_eq!(f["payload"]["decisionResponse"]["action"], "reject");
        assert!(!wait.has_structured_decision("s"));
    }
    #[test]
    fn revised_source_request_retires_old_callback_and_rejects_rollback() {
        let wait = WaitState::default();
        let mut f = fixture();
        f["revision"] = json!(1);
        let (tx, rx) = std::sync::mpsc::channel();
        wait.enqueue(
            super::super::WaitRequest::from_frame(
                &json!({"requestId":"one","sessionId":"s","decision":f}),
            ),
            None,
            Some(tx),
        );
        let old = wait.structured_live()["s"]["pendingDecision"]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        f["revision"] = json!(2);
        let (tx, _rx) = std::sync::mpsc::channel();
        wait.enqueue(
            super::super::WaitRequest::from_frame(
                &json!({"requestId":"two","sessionId":"s","decision":f}),
            ),
            None,
            Some(tx),
        );
        assert_eq!(wait.structured_live()["s"]["decisionCount"], 1);
        assert!(wait.resolve_structured("s", &old, "reject", None).is_err());
        assert_eq!(rx.recv().unwrap().to_frame()["type"], "waitCancel");
        f["revision"] = json!(1);
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(wait
            .enqueue(
                super::super::WaitRequest::from_frame(
                    &json!({"requestId":"three","sessionId":"s","decision":f})
                ),
                None,
                Some(tx)
            )
            .is_null());
        assert_eq!(rx.recv().unwrap().to_frame()["type"], "waitCancel");
    }
    #[test]
    fn resolving_structured_decision_puts_session_into_replying_instead_of_offline() {
        let dir =
            std::env::temp_dir().join(format!("linger-decision-replying-{}", nonce().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let replying_path = dir.join("replying.json");
        let wait = WaitState::default();
        wait.enable_replying_persist(replying_path.clone());

        // Antigravity decision (accept): enters replying without a Cursor composerId probe target.
        let (tx, rx) = std::sync::mpsc::channel();
        let ag_session = "antigravity-draft-local-decision-1";
        wait.enqueue(
            super::super::WaitRequest::from_frame(&json!({
                "requestId": "ag-req",
                "sessionId": ag_session,
                "mcpClient": "antigravity",
                "composerId": "11111111-2222-3333-4444-555555555555",
                "message": "请选择方案",
                "decision": fixture()
            })),
            None,
            Some(tx),
        );
        assert_eq!(
            wait.snapshot(Some(ag_session))["sessionRuntimeStatuses"][ag_session]["status"],
            "waitingUser"
        );
        let ag_handle = wait.structured_live()[ag_session]["pendingDecision"]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        wait.resolve_structured(
            ag_session,
            &ag_handle,
            "accept",
            Some(&json!([{"questionId":"q","selectedOptionIds":["a"]}])),
        )
        .unwrap();
        let _ = rx.recv().unwrap();
        let snap = wait.snapshot(Some(ag_session));
        assert_eq!(
            snap["sessionRuntimeStatuses"][ag_session]["status"],
            "replying"
        );
        assert_eq!(
            snap["sessionRuntimeStatuses"][ag_session]["label"],
            "回复中"
        );
        assert!(snap["sessionRuntimeStatuses"][ag_session]["composerId"].is_null());
        assert_eq!(
            wait.replying_targets(),
            vec![(ag_session.to_string(), None)]
        );
        let persisted: Value =
            serde_json::from_str(&std::fs::read_to_string(&replying_path).unwrap()).unwrap();
        assert!(persisted["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == ag_session && row["replying"] == true));

        // Cursor decision (reject): also enters replying and retains its composerId for liveness/mirror.
        let (tx2, rx2) = std::sync::mpsc::channel();
        let cursor_session = "cursor-decision-1";
        let cursor_composer = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.enqueue(
            super::super::WaitRequest::from_frame(&json!({
                "requestId": "cursor-req",
                "sessionId": cursor_session,
                "composerId": cursor_composer,
                "message": "确认继续吗",
                "decision": fixture()
            })),
            None,
            Some(tx2),
        );
        let cursor_handle = wait.structured_live()[cursor_session]["pendingDecision"]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        wait.resolve_structured(cursor_session, &cursor_handle, "reject", None)
            .unwrap();
        let _ = rx2.recv().unwrap();
        let cursor_snap = wait.snapshot(Some(cursor_session));
        assert_eq!(
            cursor_snap["sessionRuntimeStatuses"][cursor_session]["status"],
            "replying"
        );
        assert_eq!(
            cursor_snap["sessionRuntimeStatuses"][cursor_session]["composerId"],
            cursor_composer
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn failed_structured_decision_delivery_does_not_mark_session_replying() {
        let wait = WaitState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        wait.enqueue(
            super::super::WaitRequest::from_frame(&json!({
                "requestId": "disconnected-req",
                "sessionId": "s-disconnected",
                "mcpClient": "antigravity",
                "decision": fixture()
            })),
            None,
            Some(tx),
        );
        let handle = wait.structured_live()["s-disconnected"]["pendingDecision"]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        drop(rx);
        let err = wait
            .resolve_structured("s-disconnected", &handle, "reject", None)
            .unwrap_err();
        assert!(err.starts_with("[decision_not_sent]"));
        assert!(!wait.is_replying("s-disconnected"));
        assert_eq!(
            wait.snapshot(Some("s-disconnected"))["sessionRuntimeStatuses"]["s-disconnected"]["status"],
            "waitingUser"
        );
    }
    #[test]
    fn resolving_one_of_multiple_decisions_keeps_waiting_until_last_is_resolved() {
        let wait = WaitState::default();
        let mut receivers = Vec::new();
        for id in ["d1", "d2"] {
            let (tx, rx) = std::sync::mpsc::channel();
            receivers.push(rx);
            let mut f = fixture();
            f["decisionId"] = json!(id);
            wait.enqueue(
                super::super::WaitRequest::from_frame(&json!({
                    "requestId": id,
                    "sessionId": "s-multi",
                    "mcpClient": "antigravity",
                    "decision": f
                })),
                None,
                Some(tx),
            );
        }
        let live = wait.structured_live();
        let first = live["s-multi"]["decisions"][0]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        let second = live["s-multi"]["decisions"][1]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        wait.resolve_structured("s-multi", &first, "reject", None)
            .unwrap();
        assert_eq!(
            wait.snapshot(Some("s-multi"))["sessionRuntimeStatuses"]["s-multi"]["status"],
            "waitingUser"
        );
        wait.resolve_structured("s-multi", &second, "reject", None)
            .unwrap();
        assert_eq!(
            wait.snapshot(Some("s-multi"))["sessionRuntimeStatuses"]["s-multi"]["status"],
            "replying"
        );
        assert_eq!(
            wait.snapshot(Some("s-multi"))["sessionRuntimeStatuses"]["s-multi"]["label"],
            "回复中"
        );
    }
}
