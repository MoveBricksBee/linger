//! Private native scheduler adapter. Durable receipts prevent recovery from repeating a send.
use super::{
    controller as c,
    native_env::Environment,
    native_protocol::Source,
    native_turn::{Completed, Turn},
    quality,
    run_types::Attempt,
    scheduler::{Handoff, NativeClient, Observation},
    workspace, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, fs, io::Write, path::PathBuf, time::Duration};
#[derive(Serialize, Deserialize)]
struct Journal {
    #[serde(default)]
    task_id: String,
    #[serde(default)]
    baseline_hash: String,
    #[serde(default)]
    instance: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    aborted_settled: bool,
    dispatch: String,
    input: String,
    candidate: PathBuf,
    session: Option<String>,
    turn: Option<String>,
    terminal: Option<Final>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Final {
    body: String,
    success: bool,
    hash: String,
}
pub(super) struct Client {
    instance: String,
    recovered_owner: bool,
    env: Environment,
    root: PathBuf,
    live: BTreeMap<String, Turn>,
}
impl Client {
    pub(super) fn new(env: Environment, root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        Ok(Self {
            instance: crate::store::gen_id("native-owner-"),
            recovered_owner: false,
            env,
            root,
            live: BTreeMap::new(),
        })
    }
    fn path(&self, dispatch: &str) -> Result<PathBuf> {
        Ok(self
            .root
            .join(format!("{}.json", quality::fingerprint(&dispatch)?)))
    }
    fn read(&self, dispatch: &str) -> Result<Journal> {
        let raw = fs::read(self.path(dispatch)?).map_err(|_| "team_native_journal_missing")?;
        if raw.len() > 128 * 1024 {
            return Err("team_native_journal_invalid".into());
        }
        serde_json::from_slice(&raw).map_err(|_| "team_native_journal_invalid".into())
    }
    fn save(&self, journal: &Journal) -> Result<()> {
        let path = self.path(&journal.dispatch)?;
        let stage = path.with_extension("preparing");
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&stage)
            .map_err(|e| e.to_string())?;
        f.write_all(&serde_json::to_vec(journal).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        fs::rename(stage, path).map_err(|e| e.to_string())
    }
    fn finish(&self, dispatch: &str, completed: Completed) -> Result<Observation> {
        let mut journal = self.read(dispatch)?;
        if journal.session.as_ref() != Some(&completed.session)
            || journal.turn.as_ref() != Some(&completed.turn)
        {
            return Err("team_terminal_mismatch".into());
        }
        // The owned Job has already drained. Hash actual disk bytes only after that barrier.
        let mut success = completed.success;
        let mut body = completed.text;
        let (hash, issue) = match workspace::scan(&journal.candidate) {
            Ok(manifest) if manifest.excluded.is_empty() => (manifest.tree_hash, None),
            Ok(manifest) => (
                manifest.tree_hash,
                Some(format!(
                    "Candidate contains reserved files: {}",
                    manifest.excluded.join(", ")
                )),
            ),
            Err(error) => {
                super::run_types::hash(&journal.baseline_hash)?;
                (
                    journal.baseline_hash.clone(),
                    Some(format!(
                        "Candidate cannot be verified; retained its last trusted hash. {error}"
                    )),
                )
            }
        };
        if let Some(issue) = issue {
            success = false;
            body = issue;
        }
        if !success
            || super::native_protocol::parse(
                Source::AssistantStructured,
                &body,
                &journal.task_id,
                &journal.dispatch,
                &journal.input,
                &[],
            )
            .is_err()
        {
            success = false;
            let summary = format!(
                "Native task failed or its result contract was invalid. {}",
                body.chars().take(900).collect::<String>()
            );
            body=json!({"version":1,"taskId":journal.task_id,"dispatchId":journal.dispatch,"inputManifestHash":journal.input,"status":"failed","summary":summary,"artifactIds":[]}).to_string();
        }
        journal.terminal = Some(Final {
            body,
            success,
            hash,
        });
        self.save(&journal)?;
        self.observation(&journal)
    }
    fn observation(&self, j: &Journal) -> Result<Observation> {
        let (Some(session), Some(turn), Some(f)) = (&j.session, &j.turn, &j.terminal) else {
            return Ok(Observation::Unknown);
        };
        Ok(Observation::Final {
            event_id: format!("native-terminal-{}", j.dispatch),
            session: session.clone(),
            turn: turn.clone(),
            source: Source::AssistantStructured,
            body: f.body.clone(),
            native_success: f.success,
            write_settled: true,
            candidate_hash: f.hash.clone(),
            artifact_ids: vec![],
        })
    }
    pub(super) fn is_settled(&self) -> bool {
        self.live.is_empty()
    }
    pub(super) fn certify_owner(
        &mut self,
        certificate: &super::native_certification::Certificate,
        owner: &super::window_lease::TeamWindow,
    ) -> Result<()> {
        if certificate.profile_hash() != self.env.fingerprint()? || owner.run_id().is_empty() {
            return Err("team_native_profile_mismatch".into());
        }
        self.recovered_owner = true;
        Ok(())
    }
    pub(super) fn shutdown(&mut self) -> Result<()> {
        for dispatch in self.live.keys().cloned().collect::<Vec<_>>() {
            let mut turn = self
                .live
                .remove(&dispatch)
                .ok_or("team_native_turn_missing")?;
            turn.stop()?;
            self.finish(
                &dispatch,
                Completed {
                    session: turn.session,
                    turn: turn.turn,
                    text: "Native execution stopped; owned processes drained.".into(),
                    success: false,
                },
            )?;
        }
        Ok(())
    }
}
impl NativeClient for Client {
    fn dispatch(&mut self, h: &Handoff) -> c::Receipt {
        let dispatch = h.dispatch_id.clone();
        let result = (|| -> Result<c::Receipt> {
            let path = self.path(&dispatch)?;
            if path.exists() {
                let j = self.read(&dispatch)?;
                if j.input != h.input_manifest_hash {
                    return Err("team_native_journal_mismatch".into());
                }
                return Ok(match (j.session, j.turn) {
                    (Some(session), Some(turn)) => c::Receipt::Accepted { session, turn },
                    _ => c::Receipt::Unknown,
                });
            }
            let candidate = fs::canonicalize(
                h.candidate_path
                    .as_ref()
                    .ok_or("team_candidate_origin_missing")?,
            )
            .map_err(|e| e.to_string())?;
            let mut j = Journal {
                task_id: h.task_id.clone(),
                baseline_hash: h.candidate_hash.clone(),
                instance: self.instance.clone(),
                error: None,
                aborted_settled: false,
                dispatch: dispatch.clone(),
                input: h.input_manifest_hash.clone(),
                candidate: candidate.clone(),
                session: None,
                turn: None,
                terminal: None,
            };
            self.save(&j)?; // durable intent precedes any native turn
            let writer = h.task.required_capabilities.iter().any(|c| {
                matches!(
                    c,
                    super::types::Capability::EditCandidate | super::types::Capability::Integrate
                )
            });
            let write = if writer {
                h.task
                    .owned_paths
                    .iter()
                    .map(|p| candidate.join(p))
                    .collect::<Vec<_>>()
            } else {
                vec![]
            };
            let schema = json!({"type":"object","additionalProperties":false,"required":["version","taskId","dispatchId","inputManifestHash","status","summary","artifactIds"],"properties":{
                "version":{"type":"integer","const":1},"taskId":{"type":"string","const":h.task_id},"dispatchId":{"type":"string","const":dispatch},"inputManifestHash":{"type":"string","const":h.input_manifest_hash},"status":{"type":"string","enum":["completed","failed","needs_input"]},"summary":{"type":"string","maxLength":1000},"artifactIds":{"type":"array","items":{"type":"string"},"maxItems":0}}});
            let mut input = serde_json::to_value(h).map_err(|e| e.to_string())?;
            input["resultContract"]["format"] =
                json!("one native outputSchema JSON object, no Markdown fences");
            let recipe_file = self.env.control.join(format!("recipe-{}.json", h.run_id));
            if recipe_file.exists() {
                let recipe: super::native_quality::Recipe =
                    serde_json::from_slice(&fs::read(recipe_file).map_err(|e| e.to_string())?)
                        .map_err(|_| "team_verifier_missing")?;
                if super::native_env::file_hash(&recipe.test_file)? != recipe.verifier_hash {
                    return Err("team_verifier_changed".into());
                }
                input["protectedAcceptanceTests"] =
                    json!(fs::read_to_string(&recipe.test_file).map_err(|e| e.to_string())?);
                if let Some(check)=recipe.task_verifiers.iter().find(|v|h.task.validation_check_ids.contains(&v.check_id)) {
                    if super::native_env::file_hash(&check.test_file)?!=check.verifier_hash{return Err("team_verifier_changed".into())}
                    input["protectedTaskTests"]=json!(fs::read_to_string(&check.test_file).map_err(|e|e.to_string())?);
                    input["executionRules"]=json!("Implement only this assigned task and its owned paths. Dependencies are already implemented. The full acceptance suite includes future tasks; make protectedTaskTests pass at this stage, preserve prior behavior, and leave unrelated future tasks to their assigned turns. Final host checks run every task suite and the full acceptance suite.");
                }
            }
            fn hashes(value: &serde_json::Value, out: &mut std::collections::BTreeSet<String>) {
                match value {
                    serde_json::Value::Object(map) => {
                        for (k, v) in map {
                            if k == "log_hash" {
                                if let Some(hash) = v.as_str() {
                                    if super::run_types::hash(hash).is_ok() {
                                        out.insert(hash.into());
                                    }
                                }
                            } else {
                                hashes(v, out)
                            }
                        }
                    }
                    serde_json::Value::Array(values) => {
                        for v in values {
                            hashes(v, out)
                        }
                    }
                    _ => {}
                }
            }
            let mut logs = std::collections::BTreeSet::new();
            for feedback in &h.feedback {
                hashes(feedback, &mut logs)
            }
            let mut diagnostics = vec![];
            for hash in logs.iter().take(8) {
                let path = self
                    .env
                    .control
                    .join("quality/logs")
                    .join(format!("{hash}.json"));
                if let Ok(bytes) = fs::read(path) {
                    if bytes.len() < 128 * 1024 {
                        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                            if quality::fingerprint(&value)? == *hash {
                                diagnostics.push(json!({"logHash":hash,"actualCheckOutput":value["stdout"].as_str().unwrap_or("").chars().take(12000).collect::<String>()}));
                            }
                        }
                    }
                }
            }
            input["verificationDiagnostics"] = json!(diagnostics);
            let turn = match Turn::start_tracked(
                &self.env,
                &candidate,
                &write,
                &self
                    .root
                    .join(format!("temp-{}", quality::fingerprint(&dispatch)?)),
                &h.member.member.model_preference,
                &h.member.role.instructions,
                &input,
                schema,
                Duration::from_secs(600),
            ) {
                Ok(turn) => turn,
                Err(failure) => {
                    j.error = Some(failure.message().chars().take(4000).collect());
                    j.aborted_settled = failure.settled() && !failure.not_sent();
                    self.save(&j)?;
                    return Ok(if failure.not_sent() {
                        c::Receipt::NotSent
                    } else {
                        c::Receipt::Unknown
                    });
                }
            };
            j.session = Some(turn.session.clone());
            j.turn = Some(turn.turn.clone());
            self.save(&j)?;
            let receipt = c::Receipt::Accepted {
                session: turn.session.clone(),
                turn: turn.turn.clone(),
            };
            self.live.insert(dispatch, turn);
            Ok(receipt)
        })();
        match result {
            Ok(receipt) => receipt,
            Err(error) => {
                if let Ok(mut journal) = self.read(&h.dispatch_id) {
                    journal.error = Some(error.chars().take(4000).collect());
                    let _ = self.save(&journal);
                }
                c::Receipt::Unknown
            }
        }
    }
    fn poll(&mut self, a: &Attempt) -> Observation {
        let result = (|| -> Result<Observation> {
            let mut journal = self.read(&a.dispatch_id)?;
            if journal.input != a.input_hash {
                return Err("team_native_journal_mismatch".into());
            }
            if journal.terminal.is_some() {
                return self.observation(&journal);
            }
            if journal.instance != self.instance && self.recovered_owner {
                if let (Some(session), Some(turn)) = (&journal.session, &journal.turn) {
                    return self.finish(&a.dispatch_id,Completed{session:session.clone(),turn:turn.clone(),text:"Previous owned service ended. Its process jobs were closed; this incomplete turn is failed and will be reverified after bounded repair.".into(),success:false});
                }
                journal.aborted_settled = true;
                journal.error=Some("Previous uncertain launch was reclaimed after exclusive ownership and native process certification".into());
                self.save(&journal)?;
            }
            if journal.aborted_settled {
                let manifest = workspace::scan(&journal.candidate)?;
                if !manifest.excluded.is_empty() {
                    return Err("team_candidate_reserved_files".into());
                }
                return Ok(Observation::Aborted {
                    candidate_hash: manifest.tree_hash,
                    summary: journal.error.unwrap_or_else(|| {
                        "Native turn aborted after its owned processes drained".into()
                    }),
                });
            }
            if let Some(turn) = self.live.get_mut(&a.dispatch_id) {
                match turn.poll() {
                    Ok(Some(done)) => {
                        self.live.remove(&a.dispatch_id);
                        return self.finish(&a.dispatch_id, done);
                    }
                    Ok(None) => return Ok(Observation::Running),
                    Err(_) => {
                        turn.stop()?;
                        let done = Completed {
                            session: turn.session.clone(),
                            turn: turn.turn.clone(),
                            text: "Native transport failed; inspect the attempt before repair."
                                .into(),
                            success: false,
                        };
                        self.live.remove(&a.dispatch_id);
                        return self.finish(&a.dispatch_id, done);
                    }
                }
            }
            // Never resend an interrupted/unknown send. A recovered accepted receipt can be
            // reconciled only after the service has certified that its old owned process is gone.
            Ok(Observation::Unknown)
        })();
        result.unwrap_or(Observation::Unknown)
    }
    fn cancel(&mut self, ticket: &c::CancelTicket) -> Result<()> {
        if let Some(mut turn) = self.live.remove(&ticket.dispatch_id) {
            turn.stop()?;
            let done = Completed {
                session: turn.session,
                turn: turn.turn,
                text: "Stopped by the controller.".into(),
                success: false,
            };
            self.finish(&ticket.dispatch_id, done)?;
            Ok(())
        } else {
            Err("team_native_reconciliation_required".into())
        }
    }
}
