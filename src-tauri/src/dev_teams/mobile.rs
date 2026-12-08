//! Authenticated phone access to desktop-owned team tasks.
//! Files, team administration and decisions attributed to a desktop user stay on desktop.
use super::{types::Request, Result, Runtime};
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::Manager;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
enum MobileRequest {
    AnswerTask { #[serde(rename="operationId")] operation_id:String,#[serde(rename="runId")] run_id:String,#[serde(rename="expectedControlRevision")] expected_control_revision:u64,#[serde(rename="taskId")] task_id:String,#[serde(rename="dispatchId")] dispatch_id:String,answer:String },
    Status {},
    SetEnabled { enabled: bool },
    Request { request: Request },
    Autonomous { request: Request },
}

pub(crate) fn allowed_request(request: &Request) -> bool {
    matches!(
        request,
        Request::List {}
            | Request::GetRole { .. }
            | Request::GetTeam { .. }
            | Request::RoleHistory { .. }
            | Request::ListProjects {}
            | Request::GetProject { .. }
            | Request::ListGoals {}
            | Request::GetGoal { .. }
            | Request::SaveGoal { .. }
            | Request::StartGoal { .. }
            | Request::GetGoalExecution { .. }
            | Request::ListRuns {}
            | Request::ListArchivedRuns {}
            | Request::GetRun { .. }
            | Request::RunEvents { .. }
            | Request::GetRunEvidence { .. }
            | Request::RunDecisions { .. }
            | Request::RunDefects { .. }
            | Request::GetRunExecution { .. }
            | Request::GetDelivery { .. }
    )
}

pub(crate) fn redact_response(request: &Request, mut value: Value) -> Value {
    match request {
        Request::GetProject { .. } => {
            if let Some(project) = value.as_object_mut() {
                project.remove("sourcePath");
                project.remove("baselinePath");
            }
        }
        Request::GetDelivery { .. } => {
            if let Some(package) = value.as_object_mut() {
                package.remove("path");
                package.insert("desktopRequired".into(), json!(true));
            }
        }
        _ => {}
    }
    value
}

pub(crate) fn dispatch(runtime: &Runtime, method: &str, body: &Value) -> Result<Value> {
    // GET is always an observation, even if a caller supplies a mutating body.
    if method == "GET" {
        return Ok(runtime.status());
    }
    if method != "POST" {
        return Err("team_mobile_invalid_method".into());
    }
    let request: MobileRequest = serde_json::from_value(body.clone())
        .map_err(|_| "team_mobile_invalid_request".to_string())?;
    match request {
        MobileRequest::AnswerTask{operation_id,run_id,expected_control_revision,task_id,dispatch_id,answer}=>runtime.request(Request::AnswerRunTaskFromPhone{operation_id,run_id,expected_control_revision,task_id,dispatch_id,answer}),
        MobileRequest::Autonomous{..}=>Err("team_mobile_desktop_required".into()),
        MobileRequest::Status {} => Ok(runtime.status()),
        MobileRequest::SetEnabled { enabled } => runtime.set_enabled(enabled),
        MobileRequest::Request { request } => {
            // Keep this explicit allowlist ahead of the shared runtime. New desktop
            // commands must never become remotely callable just by extending Request.
            if !allowed_request(&request) {
                return Err("team_mobile_desktop_required".into());
            }
            runtime
                .request(request.clone())
                .map(|value| redact_response(&request, value))
        }
    }
}

pub(crate) fn handle(app: &tauri::AppHandle, method: &str, body: &Value) -> Result<Value> {
    if method=="POST" && body["action"]=="autonomous" {
        let envelope:MobileRequest=serde_json::from_value(body.clone()).map_err(|_|"team_mobile_invalid_request")?;
        let MobileRequest::Autonomous{mut request}=envelope else{return Err("team_mobile_invalid_request".into())};
        let store=app.state::<crate::store::Store>();
        let session=match &request{Request::SubmitAutonomousGoal{session_id,..}|Request::GetAutonomousGoals{session_id}|Request::ControlAutonomousGoal{session_id,..}|Request::AmendAutonomousGoal{session_id,..}=>session_id,_=>return Err("team_mobile_desktop_required".into())};
        if !store.knows_session(session){return Err("team_autonomous_session_missing".into())}
        if let Request::SubmitAutonomousGoal{session_id,source_path,..}=&mut request{
            // Remote clients can execute only in an already bound workspace, never import a supplied path.
            if !source_path.is_empty(){return Err("team_mobile_desktop_required".into())}
            *source_path=store.session_workspace(session_id).filter(|p|!p.trim().is_empty()).ok_or("team_autonomous_workspace_required")?;
        }
        let runtime=app.state::<Runtime>();runtime.attach(app.clone());return runtime.request(request)
    }
    dispatch(&app.state::<Runtime>(), method, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> Runtime {
        Runtime::new(std::env::temp_dir().join(format!(
            "linger-team-phone-policy-{}-{}",
            std::process::id(),
            crate::store::gen_id("test-")
        )))
    }
    fn request(value: Value) -> Request {
        serde_json::from_value(value).expect("policy case must be a valid desktop request")
    }

    #[test]
    fn phone_team_bridge_allows_goal_creation_and_observation_without_dispatching_models() {
        let mut cases = vec![
            json!({"action":"list"}),
            json!({"action":"listProjects"}),
            json!({"action":"listGoals"}),
            json!({"action":"listRuns"}),
            json!({"action":"listArchivedRuns"}),
        ];
        for action in [
            "getRun",
            "runEvents",
            "runDecisions",
            "runDefects",
            "getRunExecution",
        ] {
            cases.push(json!({"action":action,"runId":"run-1"}));
        }
        for action in ["getGoal", "getGoalExecution"] {
            cases.push(json!({"action":action,"goalId":"goal-1"}));
        }
        cases.extend([
            json!({"action":"getRole","roleId":"role-1","revision":1}),
            json!({"action":"getTeam","teamId":"team-1","revision":1}),
            json!({"action":"roleHistory","roleId":"role-1"}),
            json!({"action":"getProject","projectId":"project-1"}),
            json!({"action":"getRunEvidence","runId":"run-1","evidenceId":"evidence-1"}),
            json!({"action":"getDelivery","runId":"run-1","packageHash":"a".repeat(64)}),
            json!({"action":"startGoal","operationId":"op-1","goalId":"goal-1","expectedGoalRevision":1}),
            json!({"action":"saveGoal","operationId":"op-2","goal":{"goalId":"goal-1","revision":0,"title":"Phone goal","requirement":"Preserve exact requirement","projectId":"project-1","teamId":"team-1","teamRevision":1,"maxAttempts":3,"maxReworks":0,"maxDurationMs":120000}}),
        ]);
        assert_eq!(cases.len(), 20);
        for value in cases {
            assert!(allowed_request(&request(value.clone())), "{value}");
        }
        // This test intentionally examines the policy only: it never starts a Runtime worker.
    }

    #[test]
    fn phone_team_bridge_rejects_desktop_identity_and_file_operations_before_runtime() {
        let runtime = runtime();
        let plan = json!({"runId":"run-1","teamId":"team-1","teamRevision":1,"originalRequirement":"Untrusted phone plan","requirements":[],"tasks":[],"qualityPolicy":{"revision":1,"checks":[],"manualAcceptanceIds":[]},"baselineHash":"a".repeat(64),"maxAttempts":3,"maxReworks":0,"maxDurationMs":120000});
        for value in [
            json!({"action":"stopGoal","operationId":"op","goalId":"goal-1","expectedGoalRevision":1}),
            json!({"action":"importProject","operationId":"op","projectId":"project-1","name":"Forbidden","sourcePath":"C:/private"}),
            json!({"action":"controlRun","operationId":"op","runId":"run-1","expectedRevision":1,"control":"stop"}),
            json!({"action":"controlRunIntent","operationId":"op","runId":"run-1","expectedControlRevision":1,"control":"pause"}),
            json!({"action":"answerRunTask","operationId":"op","runId":"run-1","expectedControlRevision":1,"taskId":"task-1","dispatchId":"dispatch-1","answer":"forged desktop response"}),
            json!({"action":"recordAcceptance","operationId":"op","runId":"run-1","expectedRevision":1,"requirementId":"AC-1","candidateHash":"a".repeat(64),"packageHash":"b".repeat(64),"accepted":true,"note":"forged desktop signature"}),
            json!({"action":"archiveRole","operationId":"op","roleId":"role-1","expectedRevision":1}),
            json!({"action":"archiveTeam","operationId":"op","teamId":"team-1","expectedRevision":1}),
            json!({"action":"archiveRun","operationId":"op","runId":"run-1","expectedControlRevision":1}),
            json!({"action":"restoreRun","operationId":"op","runId":"run-1","expectedControlRevision":1}),
            json!({"action":"setRunMemberAdmission","operationId":"op","runId":"run-1","expectedControlRevision":1,"memberId":"member-1","acceptingTasks":true}),
            json!({"action":"createDefectGoal","operationId":"op","defectId":"defect-1"}),
            json!({"action":"reportRunDefect","operationId":"op","runId":"run-1","packageHash":"a".repeat(64),"summary":"x","reproduction":"x","expected":"x","actual":"x"}),
            json!({"action":"prepareRun","operationId":"op","plan":plan.clone()}),
            json!({"action":"prepareGoalRun","operationId":"op","goalId":"goal-1","expectedGoalRevision":1,"plan":plan}),
        ] {
            assert!(!allowed_request(&request(value.clone())), "{value}");
            assert_eq!(
                dispatch(
                    &runtime,
                    "POST",
                    &json!({"action":"request","request":value})
                )
                .unwrap_err(),
                "team_mobile_desktop_required"
            );
        }
        assert!(!runtime.status()["configurationEnabled"].as_bool().unwrap());
    }

    #[test]
    fn phone_team_bridge_get_is_observation_and_post_rejects_envelope_bypasses() {
        let runtime = runtime();
        let status = dispatch(
            &runtime,
            "GET",
            &json!({"action":"setEnabled","enabled":true}),
        )
        .unwrap();
        assert_eq!(status["configurationEnabled"], false);
        for body in [
            json!({"action":"status","enabled":true}),
            json!({"action":"setEnabled","enabled":true,"request":{"action":"list"}}),
            json!({"action":"request","request":{"action":"list","sourcePath":"C:/private"}}),
            json!({"action":"request","request":{"action":"recordEvidence","passed":true}}),
            json!({"action":"openDelivery","path":"C:/private"}),
        ] {
            assert_eq!(
                dispatch(&runtime, "POST", &body).unwrap_err(),
                "team_mobile_invalid_request"
            );
        }
        assert_eq!(
            dispatch(&runtime, "DELETE", &json!({})).unwrap_err(),
            "team_mobile_invalid_method"
        );
        assert_eq!(
            dispatch(
                &runtime,
                "POST",
                &json!({"action":"request","request":{"action":"list"}})
            )
            .unwrap_err(),
            "team_configuration_disabled"
        );
        assert_eq!(
            dispatch(
                &runtime,
                "POST",
                &json!({"action":"setEnabled","enabled":true})
            )
            .unwrap()["configurationEnabled"],
            true
        );
        assert_eq!(
            dispatch(
                &runtime,
                "POST",
                &json!({"action":"setEnabled","enabled":false})
            )
            .unwrap()["configurationEnabled"],
            false
        );
    }

    #[test]
    fn phone_team_bridge_redacts_host_directories_without_losing_package_identity() {
        let project = redact_response(
            &request(json!({"action":"getProject","projectId":"project-1"})),
            json!({"projectId":"project-1","name":"Example","sourcePath":"C:/private","baselinePath":"C:/cache","manifest":{"files":[]}}),
        );
        assert!(project.get("sourcePath").is_none() && project.get("baselinePath").is_none());
        assert_eq!(project["projectId"], "project-1");
        let package = redact_response(
            &request(json!({"action":"getDelivery","runId":"run-1","packageHash":"a".repeat(64)})),
            json!({"runId":"run-1","packageHash":"a".repeat(64),"path":"C:/private","instructions":"Read the verified package"}),
        );
        assert!(package.get("path").is_none());
        assert_eq!(package["desktopRequired"], true);
        assert_eq!(package["packageHash"], "a".repeat(64));
    }
}
