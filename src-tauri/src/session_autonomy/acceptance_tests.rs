use super::*;
pub(super) fn guarded_fixture(directory: &std::path::Path, script: &str) -> Binding {
    let node = std::env::split_paths(&std::env::var_os("PATH").expect("PATH required"))
        .flat_map(|p| [p.join("node"), p.join("node.exe")]).find(|p| p.is_file()).expect("Node.js required");
    let workspace = directory.join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let test_file = workspace.join("check.cjs");
    std::fs::write(&test_file, script).unwrap();
    let runner = directory.join("host-verifier.cjs");
    std::fs::write(&runner, NODE_VERIFIER_SOURCE).unwrap();
    Binding {
        session_id: "session".into(), workspace: workspace.to_string_lossy().into_owned(),
        permissions: serde_json::json!({"sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"never"}),
        model_options: serde_json::Value::Null, original_transport: String::new(), shared_resources: vec![],
        outputs: vec![], artifacts: vec![], checks: vec![CheckSpec {
            name: "behavior".into(), argv: vec![node.to_string_lossy().into_owned(), "check.cjs".into()],
            executable_sha256: Some(executable_hash(&node).unwrap()), timeout_ms: 10_000,
            protected_inputs: vec![ArtifactRef { label: "check".into(), relative_path: "check.cjs".into(), sha256: file_hash(&test_file).unwrap() }],
            node_guard: Some(NodeTestGuard { runner_path: runner.to_string_lossy().into_owned(), runner_sha256: file_hash(&runner).unwrap(), test_file: "check.cjs".into() }),
        }],
    }
}

fn guarded_node_check(script: &str) -> VerificationOutcome {
    use std::{path::PathBuf, time::{SystemTime, UNIX_EPOCH}};
    let directory = std::env::temp_dir().join(format!("linger-node-guard-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
    let _cleanup = Cleanup(directory.clone());
    let binding = guarded_fixture(&directory, script);
    verify_checks(&binding, &directory.join("logs"), &binding.permissions).unwrap()
}
#[test]
fn generated_node_verifier_uses_native_events_and_rejects_fake_or_skipped_checks(){
    assert!(matches!(guarded_node_check("const test=require('node:test');const assert=require('node:assert/strict');test('behavior',()=>assert.equal(2+2,4));"),VerificationOutcome::Passed{..}));
    assert!(matches!(guarded_node_check("console.log('TAP version 13\\n1..1\\nok 1 fake');"),VerificationOutcome::NeedsInput{..}));
    assert!(matches!(guarded_node_check("const test=require('node:test');test.skip('skip',()=>{});"),VerificationOutcome::NeedsInput{..}));
    assert!(matches!(guarded_node_check("const test=require('node:test');const assert=require('node:assert/strict');test('behavior',()=>assert.equal(2+2,5));"),VerificationOutcome::Failed{..}));
    assert!(matches!(guarded_node_check("const {describe,it}=require('node:test');const assert=require('node:assert/strict');describe('nested',()=>{it('behavior',()=>assert.equal(2+2,5));});"),VerificationOutcome::Failed{..}));
    assert!(matches!(guarded_node_check("const {describe,it}=require('node:test');const assert=require('node:assert/strict');describe('nested',()=>{it('behavior',()=>assert.equal(2+2,4));});"),VerificationOutcome::Passed{..}));
}
fn plan()->AcceptancePlan {
    AcceptancePlan{id:"plan-v1".into(),outputs:vec!["dist".into()],checks:vec![AcceptanceCheck{name:"behavior".into(),argv:vec!["node".into(),"check.cjs".into()],protected_inputs:vec!["check.cjs".into()],timeout_ms:1000}],criteria:vec![AcceptanceCriterion{id:"AC1".into(),description:"New input is rejected".into(),check_names:vec!["behavior".into()]}],steps:vec![ExecutionStep{id:"fix".into(),title:"Implement input validation".into(),depends_on:vec![],criterion_ids:vec!["AC1".into()]}]}
}
#[test]
fn generated_baseline_separates_setup_errors_from_executed_assertions() {
    let setup = "const {before,test}=require('node:test');before(()=>{throw Error('fixture setup failed')});test('first',()=>{});test('second',()=>{});";
    assert!(matches!(guarded_node_check(setup), VerificationOutcome::NeedsInput{reason} if reason.contains("验收环境失败") && reason.contains("fixture setup failed")));
    let mixed = "const {test}=require('node:test');const a=require('node:assert/strict');test('first',()=>a.equal(1,1));test('second',()=>a.equal(1,2));";
    let VerificationOutcome::Failed{logs}=guarded_node_check(mixed) else { panic!("expected failure"); };
    assert!(plan().has_baseline_reproduction(&logs));
    let legacy = serde_json::json!({"check":"behavior","exitCode":1,"timedOut":false,"nativeResult":{"executed":5,"failed":5}}).to_string();
    assert!(!plan().has_baseline_reproduction(&[legacy]));
}
#[cfg(windows)]
#[test]
fn verifier_gives_nested_cmd_the_real_project_directory() {
    let script = r#"const test=require('node:test'),a=require('node:assert/strict'),fs=require('node:fs'),cp=require('node:child_process');
test('project directory',()=>{for(const cwd of [process.cwd(),__dirname]){
 const actual=cp.execFileSync(process.env.ComSpec,['/d','/c','cd'],{cwd,windowsHide:true,encoding:'utf8'}).trim();
 a.equal(fs.realpathSync(actual),fs.realpathSync(__dirname));}});"#;
    assert!(matches!(guarded_node_check(script),VerificationOutcome::Passed{..}));
}
#[test]
fn acceptance_contract_requires_coverage_dependencies_and_real_paths(){
    let p=plan();p.validate().unwrap();
    let mut bad=p.clone();bad.criteria.clear();assert!(bad.validate().is_err());
    let mut bad=p.clone();bad.steps[0].depends_on.push("fix".into());assert!(bad.validate().is_err());
    let mut bad=p.clone();bad.steps[0].criterion_ids.clear();assert!(bad.validate().is_err());
    let mut bad=p.clone();bad.criteria[0].check_names.push("fictional".into());assert!(bad.validate().is_err());
    let mut bad=p.clone();bad.checks[0].protected_inputs=vec!["../escape".into()];assert!(bad.validate().is_err());
    let mut bad=p.clone();bad.checks[0].argv.clear();assert!(bad.validate().is_err());
    let mut bad=p;bad.outputs.push("../escape".into());assert!(bad.validate().is_err());
}
#[test]
fn acceptance_protocol_v2_is_explicit_and_cannot_change_permissions(){
    let g=Goal::new("g","a","t","fix validation").unwrap();
    let mut g=g;g.mode=Mode::Unattended;g.phase=Phase::Running;
    let native=NativeIdentity{account_id:"a".into(),thread_id:"t".into(),turn_id:"turn".into(),tool_call_id:"tool".into()};
    let mut report=ExecutionReport{protocol_version:2,report_id:"r".into(),goal_id:"g".into(),requirement_revision:1,generation:0,step_id:"prepare".into(),status:ReportStatus::ProposedComplete,summary:"Prepared acceptance".into(),evidence:vec![],acceptance_plan:Some(plan())};
    report.validate(&g,&native).unwrap();report.protocol_version=1;assert!(report.validate(&g,&native).is_err());
    report.protocol_version=2;report.status=ReportStatus::Continue;assert!(report.validate(&g,&native).is_err());
    let mut value=serde_json::to_value(plan()).unwrap();value["permissions"]=serde_json::json!({"sandbox":"none"});assert!(serde_json::from_value::<AcceptancePlan>(value).is_err());
}
