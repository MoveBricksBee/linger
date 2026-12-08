//! Versioned native ACP extensions. Responses go to the original RPC, never chat.
use serde_json::{json, Map, Value};
pub fn supported(method: &str) -> bool {
    matches!(
        method,
        "_kiro/userInput"
            | "_kiro/mcp/elicitation"
            | "x.ai/ask_user_question"
            | "x.ai/exit_plan_mode"
            | "x.ai/mcp/elicit"
    )
}
fn form(p: &Value) -> &Value {
    if p.get("elicitation").is_some() {
        &p["elicitation"]
    } else {
        p
    }
}
pub fn card(engine: &str, request: &Value) -> Value {
    let p = &request["params"];
    let method = request["method"].as_str().unwrap_or("");
    let questions=match method{
        "_kiro/userInput"=>Some(vec![json!({"id":"answer","prompt":p["question"].as_str().unwrap_or("需要你回答"),"required":true,"allowCustomText":true,"options":p["options"].as_array().into_iter().flatten().filter_map(|o|Some(json!({"id":o["title"].as_str()?,"label":o["title"],"description":o["description"]}))).collect::<Vec<_>>()})]),
        "x.ai/ask_user_question"=>p["questions"].as_array().map(|rows|rows.iter().enumerate().map(|(i,q)|json!({"id":i.to_string(),"prompt":q["question"],"required":true,"allowCustomText":true,"selectionMode":if q["multiSelect"]==true||q["multi_select"]==true{"multiple"}else{"single"},"options":q["options"].as_array().into_iter().flatten().filter_map(|o|Some(json!({"id":o["label"].as_str()?,"label":o["label"],"description":o["description"]}))).collect::<Vec<_>>()})).collect()),
        "x.ai/exit_plan_mode"=>Some(vec![]),
        _=>form_questions(form(p)),
    };
    let mut questions = questions;
    if method == "x.ai/ask_user_question" && p["mode"] == "plan" {
        if let Some(q) = questions.as_mut() {
            for row in q.iter_mut() {
                row["required"] = json!(false);
            }
            q.push(json!({"id":"nativeAction","prompt":"下一步","required":true,"allowCustomText":false,"options":[{"id":"accepted","label":"提交回答"},{"id":"chat_about_this","label":"讨论此问题"},{"id":"skip_interview","label":"跳过访谈并规划"}]}));
        }
    }
    let supported = questions.is_some();
    json!({"source":engine,"bubbleId":crate::store::gen_id("native-input"),"kind":"ask_question","blocking":true,"allowAccept":supported,"allowReject":true,"title":p["question"].as_str().or_else(||p["message"].as_str()).or_else(||p["elicitation"]["message"].as_str()).unwrap_or(if method=="x.ai/exit_plan_mode"{"确认执行计划？"}else{"需要你的输入"}),"command":p["planContent"].as_str().unwrap_or(""),"questions":questions.unwrap_or_default(),"sourceRequestId":p["toolCallId"],"recoveryHint":if supported{Value::Null}else{json!("此表单需要原客户端交互，请在原端处理或拒绝")}})
}
pub(super) fn form_questions(p: &Value) -> Option<Vec<Value>> {
    if p["mode"].as_str().unwrap_or("form") != "form" {
        return None;
    }
    let schema = &p["requestedSchema"];
    if schema["type"] != "object" {
        return None;
    }
    let props = schema["properties"].as_object()?;
    props.iter().map(|(id,s)|{
        let typ=s["type"].as_str()?;if !matches!(typ,"string"|"number"|"integer"|"boolean"|"array"){return None}
        let field=if typ=="array"{&s["items"]}else{s};
        let choices=field["enum"].as_array().cloned().or_else(||field["anyOf"].as_array().map(|a|a.iter().map(|v|v["const"].clone()).collect())).unwrap_or_else(||if typ=="boolean"{vec![json!(true),json!(false)]}else{vec![]});
        if typ=="array"&&(choices.is_empty()||choices.iter().any(|v|!v.is_string())){return None}
        Some(json!({"id":id,"prompt":s["title"].as_str().unwrap_or(id),"required":schema["required"].as_array().is_some_and(|a|a.iter().any(|v|v==id)),"selectionMode":if typ=="array"{"multiple"}else{"single"},"allowCustomText":choices.is_empty(),"secret":s["format"]=="password","options":choices.iter().map(|v|json!({"id":v.to_string(),"label":v.as_str().map(str::to_owned).unwrap_or_else(||v.to_string())})).collect::<Vec<_>>()}))
    }).collect()
}
pub fn response(
    request: &Value,
    card: &Value,
    action: &str,
    answers: Option<&Value>,
) -> Result<Value, String> {
    let p = &request["params"];
    let method = request["method"].as_str().unwrap_or("");
    let accept = action == "accept";
    if !accept {
        return Ok(cancel(method));
    }
    if card["allowAccept"] == false {
        return Err("此请求需在原客户端填写".into());
    }
    let validated = crate::wait::decision::response(card, action, answers)?;
    let rows = validated["answers"].as_array().ok_or("答案格式无效")?;
    let text = |a: &Value| a["freeformText"].as_str().unwrap_or("").to_string();
    let selected = |a: &Value| {
        a["selectedOptionIds"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    match method {
        "_kiro/userInput" => {
            let a = rows.first().ok_or("请回答问题")?;
            Ok(
                json!({"action":"answered","answer":if !text(a).is_empty(){text(a)}else{selected(a).iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")}}),
            )
        }
        "x.ai/ask_user_question" => {
            let native_action = if p["mode"] == "plan" {
                rows.iter()
                    .find(|a| a["questionId"] == "nativeAction")
                    .and_then(|a| a["selectedOptionIds"][0].as_str())
                    .ok_or("请选择下一步")?
            } else {
                "accepted"
            };
            let mut values = Map::new();
            let mut annotations = Map::new();
            for (i, q) in p["questions"]
                .as_array()
                .ok_or("无效问题")?
                .iter()
                .enumerate()
            {
                let a = rows
                    .iter()
                    .find(|a| a["questionId"] == i.to_string())
                    .ok_or("请回答全部问题")?;
                let key = q["question"].as_str().ok_or("无效问题")?;
                if values.contains_key(key) {
                    return Err("重复问题文本无法准确回传，请在原端处理".into());
                }
                let mut choice = selected(a);
                let note = text(a);
                if choice.is_empty() && note.is_empty() {
                    if native_action == "accepted" {
                        return Err("请回答全部问题".into());
                    }
                    continue;
                }
                if choice.is_empty() && !note.is_empty() {
                    choice.push(json!("Other"));
                }
                if !note.is_empty() {
                    annotations.insert(key.into(), json!({"notes":note}));
                }
                values.insert(key.into(), json!(choice));
            }
            if native_action != "accepted" {
                let partial: Map<String, Value> = values
                    .into_iter()
                    .filter_map(|(k, v)| Some((k, v.as_array()?.first()?.clone())))
                    .collect();
                return Ok(json!({"outcome":native_action,"partial_answers":partial}));
            }
            Ok(json!({"outcome":"accepted","answers":values,"annotations":annotations}))
        }
        "x.ai/exit_plan_mode" => Ok(json!({"outcome":"approved"})),
        _ => {
            let f = form(p);
            let schema = &f["requestedSchema"];
            let mut content = Map::new();
            for (id, s) in schema["properties"].as_object().ok_or("不支持的表单")? {
                let Some(a) = rows.iter().find(|a| a["questionId"] == *id) else {
                    continue;
                };
                let choices = selected(a);
                let raw = text(a);
                if choices.is_empty() && raw.is_empty() {
                    continue;
                }
                let value = if s["type"] == "array" {
                    json!(choices
                        .iter()
                        .map(|v| serde_json::from_str::<Value>(v.as_str().unwrap_or("")))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|_| "无效选项")?)
                } else if let Some(v) = choices.first() {
                    serde_json::from_str(v.as_str().ok_or("无效选项")?).map_err(|_| "无效选项")?
                } else {
                    match s["type"].as_str() {
                        Some("number" | "integer") => serde_json::from_str::<Value>(&raw)
                            .ok()
                            .filter(Value::is_number)
                            .ok_or("无效数值")?,
                        _ => json!(raw),
                    }
                };
                if s["type"] == "integer" && !value.is_i64() && !value.is_u64() {
                    return Err("请输入整数".into());
                }
                if let Some(n) = value.as_f64() {
                    if s["minimum"].as_f64().is_some_and(|v| n < v)
                        || s["maximum"].as_f64().is_some_and(|v| n > v)
                    {
                        return Err("数值超出表单范围".into());
                    }
                }
                if let Some(values) = value.as_array() {
                    if s["minItems"]
                        .as_u64()
                        .is_some_and(|n| values.len() < (n as usize))
                        || s["maxItems"]
                            .as_u64()
                            .is_some_and(|n| values.len() > (n as usize))
                    {
                        return Err("选择数量不符合表单要求".into());
                    }
                }
                if let Some(text) = value.as_str() {
                    if s["minLength"]
                        .as_u64()
                        .is_some_and(|n| text.chars().count() < (n as usize))
                        || s["maxLength"]
                            .as_u64()
                            .is_some_and(|n| text.chars().count() > (n as usize))
                    {
                        return Err("文本长度不符合表单要求".into());
                    }
                }
                content.insert(id.clone(), value);
            }
            Ok(if method == "x.ai/mcp/elicit" {
                json!({"outcome":"accept","content":content})
            } else {
                json!({"action":"accept","content":content})
            })
        }
    }
}
pub fn cancel(method: &str) -> Value {
    match method {
        "_kiro/userInput" => json!({"action":"dismissed"}),
        "_kiro/mcp/elicitation" => json!({"action":"cancel"}),
        "x.ai/mcp/elicit" => json!({"outcome":"cancel"}),
        _ => json!({"outcome":"cancelled"}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_mode_exposes_each_native_action_and_keeps_partial_answers() {
        for action in ["chat_about_this", "skip_interview"] {
            let request = json!({"method":"x.ai/ask_user_question","params":{"mode":"plan","questions":[{"question":"Q","options":[{"label":"A"}]}]}});
            let c = card("grok", &request);
            let result = response(
                &request,
                &c,
                "accept",
                Some(&json!([{"questionId":"nativeAction","selectedOptionIds":[action]}])),
            )
            .unwrap();
            assert_eq!(result["outcome"], action);
            assert_eq!(result["partial_answers"], json!({}));
            assert!(response(
                &request,
                &c,
                "accept",
                Some(&json!([{"questionId":"nativeAction","selectedOptionIds":["accepted"]}]))
            )
            .is_err());
        }
    }
    #[test]
    fn native_forms_validate_types_cardinality_and_typed_multi_values() {
        let request = json!({"method":"x.ai/mcp/elicit","params":{"mode":"form","requestedSchema":{"type":"object","properties":{"tags":{"type":"array","minItems":1,"maxItems":2,"items":{"type":"string","enum":["A","B"]}},"count":{"type":"integer","minimum":1}}}}});
        let c = card("grok", &request);
        let result=response(&request,&c,"accept",Some(&json!([{"questionId":"tags","selectedOptionIds":["\"A\"","\"B\""]},{"questionId":"count","text":"2"}]))).unwrap();
        assert_eq!(result["content"], json!({"tags":["A","B"],"count":2}));
        for raw in ["0", "1.5", "null"] {
            assert!(response(
                &request,
                &c,
                "accept",
                Some(&json!([{"questionId":"count","text":raw}]))
            )
            .is_err());
        }
        let url = json!({"method":"x.ai/mcp/elicit","params":{"mode":"url"}});
        let card = card("grok", &url);
        assert_eq!(card["allowAccept"], false);
        assert!(response(&url, &card, "accept", Some(&json!([]))).is_err());
        assert_eq!(
            response(&url, &card, "reject", None).unwrap(),
            json!({"outcome":"cancel"})
        );
    }
    #[test]
    fn native_extensions_preserve_each_wire_response_and_exact_request() {
        for (method, p, answers, expected) in [
            (
                "_kiro/userInput",
                json!({"question":"Choose","options":[{"title":"Alpha"}]}),
                json!([{"questionId":"answer","selectedOptionIds":["Alpha"]}]),
                json!({"action":"answered","answer":"Alpha"}),
            ),
            (
                "x.ai/ask_user_question",
                json!({"questions":[{"question":"Choose","options":[{"label":"A"},{"label":"B"}],"multiSelect":true}]}),
                json!([{"questionId":"0","selectedOptionIds":["A","B"],"text":"note"}]),
                json!({"outcome":"accepted","answers":{"Choose":["A","B"]},"annotations":{"Choose":{"notes":"note"}}}),
            ),
            (
                "x.ai/exit_plan_mode",
                json!({"planContent":"Plan"}),
                json!([]),
                json!({"outcome":"approved"}),
            ),
            (
                "x.ai/mcp/elicit",
                json!({"mode":"form","requestedSchema":{"type":"object","required":["n"],"properties":{"n":{"type":"integer","minimum":1}}}}),
                json!([{"questionId":"n","text":"3"}]),
                json!({"outcome":"accept","content":{"n":3}}),
            ),
            (
                "_kiro/mcp/elicitation",
                json!({"elicitation":{"mode":"form","requestedSchema":{"type":"object","properties":{"flag":{"type":"boolean"}}}}}),
                json!([{"questionId":"flag","selectedOptionIds":["false"]}]),
                json!({"action":"accept","content":{"flag":false}}),
            ),
        ] {
            let request = json!({"id":42,"method":method,"params":p});
            let q = super::super::decisions::PermissionQueue::default();
            q.enqueue("fixture", "s", &request);
            let live = q.live("fixture");
            let card = &live["s"]["pendingDecision"];
            assert!(q
                .take_response(
                    "other",
                    card["bubbleId"].as_str().unwrap(),
                    "ask_question",
                    "accept",
                    Some(&answers)
                )
                .is_err());
            let response = q
                .take_response(
                    "s",
                    card["bubbleId"].as_str().unwrap(),
                    "ask_question",
                    "accept",
                    Some(&answers),
                )
                .unwrap();
            assert_eq!(response["id"], 42);
            assert_eq!(response["result"], expected);
        }
    }
    #[test]
    fn reused_rpc_content_invalidates_old_card_and_native_resolution_retracts() {
        let q = super::super::decisions::PermissionQueue::default();
        let mut request = json!({"id":"r","method":"_kiro/userInput","params":{"toolCallId":"t","question":"Old"}});
        q.enqueue("kiro", "s", &request);
        let old = q.live("kiro")["s"]["pendingDecision"]["bubbleId"]
            .as_str()
            .unwrap()
            .to_owned();
        request["params"]["question"] = json!("New");
        q.enqueue("kiro", "s", &request);
        assert!(q
            .take_response("s", &old, "ask_question", "reject", None)
            .is_err());
        q.observe_resolution(
            "other",
            &json!({"type":"interaction_resolved","toolCallId":"t"}),
        );
        assert!(!q.live("kiro")["s"].is_null());
        q.observe_resolution(
            "s",
            &json!({"type":"interaction_resolved","toolCallId":"t"}),
        );
        assert!(q.live("kiro")["s"].is_null());
    }
}
