//! Shared decision payloads for every client. ACP requests stay on their original
//! process/JSON-RPC channel until an explicit choice is submitted.
use serde_json::{json, Value};
use std::sync::Mutex;

#[derive(Default)]
pub struct PermissionQueue(Mutex<Vec<Permission>>);

struct Permission {
    session: String,
    rpc_id: Value,
    card: Value,
    options: Vec<Value>,
    request: Value,
}

impl PermissionQueue {
    pub fn observe_resolution(&self,session:&str,params:&Value){
        let update=params.get("update").unwrap_or(params);
        if update["sessionUpdate"]!="interaction_resolved"&&update["type"]!="interaction_resolved"{return;}
        let Some(tool)=update.get("toolCallId").or_else(||update.get("tool_call_id")).and_then(Value::as_str)else{return;};
        self.0.lock().unwrap().retain(|e|{
            let p=&e.request["params"];let current=p.get("toolCallId").or_else(||p["toolCall"].get("toolCallId"));
            e.session!=session||current.and_then(Value::as_str)!=Some(tool)||update.get("consentRound").zip(p.get("consentRound")).is_some_and(|(a,b)|a!=b)
        });crate::bridge::request_state_push();
    }
    pub fn enqueue(&self, engine: &str, session: &str, request: &Value) {
        let mut queue = self.0.lock().unwrap();
        if queue.iter().any(|entry| entry.session==session&&entry.request==*request){return;}
        queue.retain(|entry|!(entry.session==session&&entry.rpc_id==request["id"]));
        let options = request["params"]["options"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let tool = &request["params"]["toolCall"];
        let mut card = json!({"source":engine,"bubbleId":crate::store::gen_id("permission"),"kind":"ask_question","blocking":true,
            "title":tool["title"].as_str().unwrap_or("需要你的授权"),"allowReject":true,"allowAccept":!options.is_empty(),
            "command":tool.get("rawInput").map(|input|serde_json::to_string_pretty(input).unwrap_or_default()).unwrap_or_default(),
            "questions":[{"id":"permission","prompt":"请选择这次操作的权限","allowCustomText":false,
                "options":options.iter().filter_map(|option|Some(json!({"id":option["optionId"].as_str()?,"label":option["name"].as_str().unwrap_or("权限选项"),"description":option["kind"].as_str().unwrap_or("")}))).collect::<Vec<_>>()}]});
        if super::native_interactions::supported(request["method"].as_str().unwrap_or("")){card=super::native_interactions::card(engine,request);}
        queue.push(Permission {
            session: session.into(),
            rpc_id: request["id"].clone(),
            card,
            options,
            request: request.clone(),
        });
        drop(queue);
        crate::bridge::request_state_push();
    }

    pub fn live(&self, engine: &str) -> Value {
        let mut live = json!({});
        for entry in self.0.lock().unwrap().iter() {
            if live.get(&entry.session).is_none() {
                live[&entry.session] =
                    json!({"source":engine,"pendingDecision":entry.card,"decisions":[],"generating":false});
            }
            live[&entry.session]["decisions"].as_array_mut().unwrap().push(entry.card.clone());
            live[&entry.session]["decisionCount"]=json!(live[&entry.session]["decisions"].as_array().unwrap().len());

        }
        live
    }

    #[cfg(test)]
    pub fn take_response(&self,session:&str,bubble:&str,kind:&str,action:&str,answers:Option<&Value>)->Result<Value,String>{
        self.dispatch_response(session,bubble,kind,action,answers, |_|Ok(()))
    }
    pub fn dispatch_response<F:FnOnce(&Value)->Result<(),String>>(
        &self, session:&str, bubble:&str, kind:&str, action:&str, answers:Option<&Value>, send:F
    )->Result<Value,String>{
        if kind != "ask_question" || !matches!(action, "accept" | "reject") {
            return Err("无效决策操作".into());
        }
        let mut queue = self.0.lock().unwrap();
        let index = queue
            .iter()
            .position(|entry| entry.session == session && entry.card["bubbleId"] == bubble)
            .ok_or("决策已处理或已过期")?;
        let entry = &queue[index];
        if !entry.card["deliveryState"].is_null(){return Err("此授权正在提交或结果待核对，请在原客户端处理".into());}
        let result=if super::native_interactions::supported(entry.request["method"].as_str().unwrap_or("")) {
            super::native_interactions::response(&entry.request,&entry.card,action,answers)?
        }else{
        let outcome = if action == "reject" {
            match entry
                .options
                .iter()
                .find(|option| option["kind"] == "reject_once")
            {
                Some(option) => json!({"outcome":"selected","optionId":option["optionId"]}),
                None => json!({"outcome":"cancelled"}),
            }
        } else {
            let selected = answers
                .and_then(Value::as_array)
                .and_then(|answers| {
                    answers
                        .iter()
                        .find(|answer| answer["questionId"] == "permission")
                })
                .and_then(|answer| {
                    answer
                        .get("selectedOptionIds")
                        .or_else(|| answer.get("selected"))
                })
                .and_then(Value::as_array)
                .filter(|ids| ids.len() == 1)
                .and_then(|ids| ids[0].as_str())
                .ok_or("请选择一个权限选项")?;
            if !entry
                .options
                .iter()
                .any(|option| option["optionId"] == selected)
            {
                return Err("无效权限选项".into());
            }
            json!({"outcome":"selected","optionId":selected})
        };
        json!({"outcome":outcome})};
        let response=json!({"jsonrpc":"2.0","id":entry.rpc_id,"result":result});
        queue[index].card["deliveryState"]=json!("submitting");
        drop(queue);
        let sent=send(&response);
        let mut queue=self.0.lock().unwrap();
        if let Some(index)=queue.iter().position(|e|e.session==session&&e.card["bubbleId"]==bubble){
            if sent.is_ok(){queue.remove(index);}else{
                queue[index].card["deliveryState"]=json!("delivery_unknown");
                queue[index].card["allowAccept"]=json!(false);queue[index].card["allowReject"]=json!(false);
                queue[index].card["title"]=json!("授权投递结果待核对，请在原客户端确认");
            }
        }
        drop(queue);crate::bridge::request_state_push();
        sent.map_err(|_|"授权投递结果未知，已保留请求；请在原客户端核对，勿重复批准".to_string())?;
        Ok(response)
    }

    pub fn clear_session(&self, session: &str) {
        self.0
            .lock()
            .unwrap()
            .retain(|entry| entry.session != session);
        crate::bridge::request_state_push();
    }
    pub fn cancel_responses(&self, session: &str) -> Vec<Value> {
        let mut queue = self.0.lock().unwrap();
        let mut responses = Vec::new();
        queue.retain(|entry|{
            if entry.session!=session{return true}
            // A partial write may already have reached the original process.
            // Do not send a second, contradictory response while stopping.
            if entry.card["deliveryState"].is_null(){let method=entry.request["method"].as_str().unwrap_or("");let result=if super::native_interactions::supported(method){super::native_interactions::cancel(method)}else{json!({"outcome":{"outcome":"cancelled"}})};responses.push(json!({"jsonrpc":"2.0","id":entry.rpc_id,"result":result}));}false
        });
        drop(queue);
        crate::bridge::request_state_push();
        responses
    }
    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
        crate::bridge::request_state_push();
    }
}

pub fn merge_live(live: Value) -> Value {
    let mut live = super::chatgpt_decisions::merge_live(live);
    for native in [
        super::grok::decision_live_if_initialized(),
        super::desktop_decisions::live(),
    ]
    .into_iter()
    .chain(
        super::acp_cli::live_runtimes().into_iter().map(|runtime| runtime.decision_live()),
    ) {
        if let (Some(out), Some(entries)) = (live.as_object_mut(), native.as_object()) {
            out.extend(entries.clone());
        }
    }
    super::decision_registry::project(crate::dev_teams::decisions::merge_live(crate::wait::decision::merge_live(live)))
}

pub fn cancel_owned(session: &str) {
    for runtime in super::acp_cli::live_runtimes() {
        if runtime.decision_live().get(session).is_some() {
            let _ = runtime.cancel(session);
        }
    }
    if super::grok::decision_live_if_initialized()
        .get(session)
        .is_some()
    {
        let _ = super::grok::runtime_for_id(session).cancel(session);
    }
}

pub fn decorate_status(frame: &mut Value, live: &Value) {
    let ids: Vec<String> = frame["sessions"]
        .as_array()
        .map(|sessions| {
            sessions
                .iter()
                .filter_map(|session| session["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    for id in ids {
        let composer = id.rsplit(':').next().unwrap_or(&id);
        let row = live.get(&id).or_else(|| live.get(composer));
        if row.is_some_and(|row| !row["pendingDecision"].is_null()) {
            frame["waitSnapshot"]["sessionRuntimeStatuses"][&id] =
                json!({"status":"waitingUser","label":"需要决策","interactionKind":"decision"});
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn execution_decisions_are_distinct_from_completed_replies() {
        let mut frame = json!({"sessions":[{"id":"running"},{"id":"completed","messages":[{"role":"assistant","body":"工作已完成，请选择下一步"}]}],"waitSnapshot":{"sessionRuntimeStatuses":{"running":{"status":"replying"},"completed":{"status":"waitingUser","label":"等待回复"}}}});
        decorate_status(&mut frame, &json!({"running":{"generating":true,"pendingDecision":{"bubbleId":"original-request","kind":"ask_question"}},"completed":{"generating":false,"pendingDecision":null}}));
        let statuses=&frame["waitSnapshot"]["sessionRuntimeStatuses"];
        assert_eq!(statuses["running"]["interactionKind"],"decision");
        assert_eq!(statuses["running"]["label"],"需要决策");
        assert_eq!(statuses["completed"]["label"],"等待回复");
        assert!(statuses["completed"]["interactionKind"].is_null());
    }
    #[test]
    fn failed_permission_write_retains_unknown_card_without_allowing_repeat(){
        let queue=PermissionQueue::default();
        queue.enqueue("claude","s",&json!({"id":"r","params":{"options":[{"optionId":"a","name":"Allow","kind":"allow_once"}]}}));
        let live=queue.live("claude");let bubble=live["s"]["pendingDecision"]["bubbleId"].as_str().unwrap();
        let answer=json!([{"questionId":"permission","selectedOptionIds":["a"]}]);
        assert!(queue.dispatch_response("s",bubble,"ask_question","accept",Some(&answer),|_|Err("partial pipe failure".into())).is_err());
        assert_eq!(queue.live("claude")["s"]["pendingDecision"]["deliveryState"],"delivery_unknown");
        assert!(queue.dispatch_response("s",bubble,"ask_question","accept",Some(&answer),|_|panic!("must not send twice")).is_err());
    }
    #[test]
    fn acp_decisions_require_explicit_choice_keep_ids_and_isolate_sessions() {
        for engine in ["grok", "claude", "kiro"] {
            let queue = PermissionQueue::default();
            let request = json!({"id":"native-id","params":{"toolCall":{"title":"Write file","rawInput":{"path":"fixture"}},"options":[{"optionId":"allow-one","name":"允许一次","kind":"allow_once"},{"optionId":"deny-one","name":"拒绝","kind":"reject_once"}]}});
            queue.enqueue(engine, "s1", &request);
            queue.enqueue(engine, "s1", &request);
            let live = queue.live(engine);
            let bubble = live["s1"]["pendingDecision"]["bubbleId"].as_str().unwrap();
            assert!(queue
                .take_response("s2", bubble, "ask_question", "accept", None)
                .is_err());
            assert!(queue
                .take_response("s1", bubble, "ask_question", "accept", None)
                .is_err());
            let response = queue
                .take_response(
                    "s1",
                    bubble,
                    "ask_question",
                    "accept",
                    Some(&json!([{"questionId":"permission","selectedOptionIds":["allow-one"]}])),
                )
                .unwrap();
            assert_eq!(response["id"], "native-id");
            assert_eq!(response["result"]["outcome"]["optionId"], "allow-one");
            assert!(queue
                .take_response("s1", bubble, "ask_question", "accept", None)
                .is_err());
            queue.enqueue(engine, "s1", &request);
            let live = queue.live(engine);
            let denied = queue
                .take_response(
                    "s1",
                    live["s1"]["pendingDecision"]["bubbleId"].as_str().unwrap(),
                    "ask_question",
                    "reject",
                    None,
                )
                .unwrap();
            assert_eq!(denied["result"]["outcome"]["optionId"], "deny-one");
        }
    }
    #[test]
    fn cancellation_without_reject_option_does_not_select_allow() {
        let queue = PermissionQueue::default();
        queue.enqueue(
            "kiro",
            "s",
            &json!({"id":12,"params":{"options":[{"optionId":"allow","kind":"allow_once"}]}}),
        );
        let live = queue.live("kiro");
        let response = queue
            .take_response(
                "s",
                live["s"]["pendingDecision"]["bubbleId"].as_str().unwrap(),
                "ask_question",
                "reject",
                None,
            )
            .unwrap();
        assert_eq!(response["result"]["outcome"]["outcome"], "cancelled");
    }
}
