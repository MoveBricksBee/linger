//! A write-ahead record for Antigravity sends. Only positive evidence from
//! the original route can move a possibly submitted delivery to accepted.
use super::{
    antigravity_desktop,
    antigravity_transcript::{self as transcript, Cursor, NativeInputIdentity},
};
use crate::{
    client_accounts::{managed, Client},
    store::{self, Message, Store},
    wait::WaitState,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Mutex;

const FIELD: &str = "antigravityDeliveries";
pub(crate) const RUN_OBSERVATION: &str = "antigravityRunObservation";
pub(super) const UNKNOWN: &str = "[delivery_unknown] Antigravity 发送结果待核对，请查看原会话";
pub(super) static OPERATION: Mutex<()> = Mutex::new(());

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct DesktopAttempt {
    pub(super) account: String,
    pub(super) body: String,
    pub(super) token: String,
    pub(super) cursor: Option<Cursor>,
    pub(super) thread: Option<String>,
    pub(super) project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) page: Option<DeliveryPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) display: Option<ImageDisplay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) history: Option<HistoryAnchor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) input_witness: Option<PageInputWitness>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PageInputWitness {
    pub(super) input: Option<NativeInputIdentity>,
    replaces_tail: bool,
}

impl PageInputWitness {
    pub(super) fn from_ui(receipt: &Value) -> Option<Self> {
        let input = serde_json::from_value::<NativeInputIdentity>(receipt["nativeInput"].clone()).ok();
        let replaces_tail = receipt["replacesTail"] == true;
        (!replaces_tail || input.is_some()).then_some(Self { input, replaces_tail })
    }

    pub(super) fn matches(&self, input: &transcript::MatchedInput) -> bool {
        match self.input.as_ref() {
            Some(rendered) => input.identity.matches(rendered)
                && (!self.replaces_tail || input.identity.has_position()),
            None => !self.replaces_tail,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct DeliveryPage {
    pub(super) id: String,
    pub(super) origin: String,
    pub(super) previous_thread: String,
    pub(super) known_threads: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ImageDisplay {
    text: String,
    images: Vec<DisplayImage>,
}

#[derive(Clone, Serialize, Deserialize)]
struct DisplayImage {
    name: String,
    mime: String,
    encoded_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<String>,
}

impl ImageDisplay {
    pub(super) fn capture(text: &str, images: &[Value]) -> Option<Self> {
        let images = images
            .iter()
            .map(|image| {
                let (name, mime, data) = crate::wait::image_markdown_parts(image)?;
                Some(DisplayImage {
                    name,
                    mime,
                    encoded_digest: transcript::digest(data.as_bytes()),
                    data: Some(data),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            text: text.to_owned(),
            images,
        })
    }

    fn body(&self, model_input: &str, workspace: Option<&str>) -> Option<String> {
        if let Some(images) = self
            .images
            .iter()
            .map(|image| image.value(image.data.as_deref()?))
            .collect::<Option<Vec<_>>>()
        {
            return Some(crate::wait::markdown_body_with_images(&self.text, &images));
        }
        let mut references = model_input
            .lines()
            .rev()
            .take(self.images.len())
            .collect::<Vec<_>>();
        references.reverse();
        if references.len() != self.images.len() {
            return None;
        }
        let directory = super::grok::attachment_dir(workspace)?
            .canonicalize()
            .ok()?;
        let images = self
            .images
            .iter()
            .zip(references)
            .enumerate()
            .map(|(index, (image, line))| {
                let path = line
                    .strip_prefix(&format!("[Image #{}: ", index + 1))?
                    .strip_suffix(']')?;
                let file = std::path::Path::new(path).canonicalize().ok()?;
                if file.parent()? != directory
                    || !file.file_name()?.to_str()?.starts_with("img")
                    || file.metadata().ok()?.len() > 9 * 1024 * 1024
                {
                    return None;
                }
                let data = STANDARD.encode(std::fs::read(file).ok()?);
                image.value(&data)
            })
            .collect::<Option<Vec<_>>>()?;
        Some(crate::wait::markdown_body_with_images(&self.text, &images))
    }

    fn body_from_retry(&self, inputs: &[Value]) -> Option<String> {
        if self.images.len() != inputs.len() {
            return None;
        }
        let images = self
            .images
            .iter()
            .zip(inputs)
            .map(|(image, input)| {
                let (_, _, data) = crate::wait::image_markdown_parts(input)?;
                image.value(&data)
            })
            .collect::<Option<Vec<_>>>()?;
        Some(crate::wait::markdown_body_with_images(&self.text, &images))
    }
}

impl DisplayImage {
    fn value(&self, data: &str) -> Option<Value> {
        (transcript::digest(data.as_bytes()) == self.encoded_digest)
            .then(|| json!({"name":self.name,"mimeType":self.mime,"data":data}))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(super) enum Stage {
    Ready,
    Busy,
    Unsent,
    Rejected {
        error: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        quota_rejected: bool,
    },
    Mcp {
        request: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<AcceptedTurn>,
    },
    Sending {
        attempt: DesktopAttempt,
    },
    Witnessed {
        attempt: DesktopAttempt,
        thread: String,
    },
    Accepted,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    fingerprint: String,
    account: Option<String>,
    workspace: Option<String>,
    #[serde(default)]
    workflow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workflow_dispatch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_turn: Option<AcceptedTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_history: Option<PendingImageHistory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unordered_history: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history_message: Option<String>,
    #[serde(flatten)]
    stage: Stage,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct AcceptedTurn {
    pub(crate) thread: String,
    pub(crate) cursor: Cursor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) stop_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) page_input: Option<NativeInputIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) log_input: Option<transcript::LoggedInput>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) verified_mcp_input: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) continued_after: Option<Cursor>,
}

impl AcceptedTurn {
    pub(super) fn matches_result_input(&self, path: &std::path::Path, turn: &transcript::Turn) -> bool {
        self.matches_input(path, turn, false)
    }

    pub(crate) fn matches_workflow_result_input(&self, path: &std::path::Path, turn: &transcript::Turn) -> bool {
        // A compact position, even with matching text, cannot identify a
        // same-content replacement of this turn.
        (self.page_input.is_some() || self.log_input.as_ref().is_some_and(transcript::LoggedInput::has_identity))
            && self.matches_input(path, turn, true)
    }

    fn matches_input(&self, path: &std::path::Path, turn: &transcript::Turn, require_identity: bool) -> bool {
        if self.cursor != turn.cursor || (self.continued_after.is_some() && !self.has_mcp_input_evidence()) {
            return false;
        }
        if self.page_input.is_none() && self.log_input.is_none() {
            return true;
        }
        let identity = if turn.output.is_some() || turn.failed_at.is_some() {
            turn.reread_logged_input(path, &self.thread)
        } else {
            turn.logged_input(&self.thread)
        };
        identity.is_ok_and(|logged| {
            (!require_identity || logged.has_identity())
                && self.log_input.as_ref().is_none_or(|original| logged.matches_saved(original))
                && self.page_input.as_ref().is_none_or(|expected| logged.matches(expected))
        })
    }

    pub(super) fn has_mcp_input_evidence(&self) -> bool {
        self.log_input.is_some() || self.stop_page_input().is_some()
    }

    pub(super) fn stop_page_input(&self) -> Option<&NativeInputIdentity> {
        // Older MCP receipts could acquire a page identity from only the
        // compact log coordinates. That evidence cannot authorize a click.
        if self.continued_after.is_some() && !self.verified_mcp_input {
            return None;
        }
        self.page_input.as_ref()
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct RunObservation {
    pub(super) thread: String,
    pub(super) cursor: Cursor,
    pub(super) pending: bool,
}

impl RunObservation {
    fn new(turn: &AcceptedTurn) -> Self {
        Self { thread: turn.thread.clone(), cursor: turn.cursor.clone(), pending: true }
    }

    pub(super) fn read(row: &store::Session) -> Option<Self> {
        serde_json::from_value(row.extra.get(RUN_OBSERVATION)?.clone()).ok()
    }

    pub(super) fn save(&self, row: &mut store::Session) {
        row.extra.insert(RUN_OBSERVATION.into(), json!(self));
    }
}

pub(super) fn legacy_run_observations(store: &Store) -> Vec<(String, RunObservation)> {
    let unobserved = store.read(|data| {
        data.sessions.sessions.iter().filter(|row| !row.extra.contains_key(RUN_OBSERVATION))
            .filter_map(|row| {
                let turns = row.extra.get(FIELD)?.as_object()?.values().filter_map(|entry| {
                    let turn: AcceptedTurn = serde_json::from_value(entry.get("native_turn")?.clone()).ok()?;
                    turn.continued_after.is_none().then_some(turn)
                }).collect::<Vec<_>>();
                (!turns.is_empty()).then(|| (row.id.clone(), turns))
            }).collect::<Vec<_>>()
    });
    unobserved.into_iter().filter_map(|(session, turns)| {
        let thread = antigravity_desktop::bound_conversation(store, &session)?;
        let path = antigravity_desktop::transcript_path(&thread)?;
        let current = transcript::latest_input_cursor(&path).ok()?;
        let turn = turns.iter().find(|turn| turn.thread == thread && turn.cursor == current)?;
        Some((session, RunObservation::new(turn)))
    }).collect()
}

fn later_history_index(row: &store::Session, turn: &AcceptedTurn) -> Option<usize> {
    let path = antigravity_desktop::transcript_path(&turn.thread)?;
    let mut earlier = None;
    let mut later = None;
    for entry in row.extra.get(FIELD)?.as_object()?.values() {
        let Some((saved, id)) = (|| {
            let saved: AcceptedTurn = serde_json::from_value(entry.get("native_turn")?.clone()).ok()?;
            Some((saved, entry["history_message"].as_str()?))
        })() else { continue; };
        if saved.thread != turn.thread || saved.account != turn.account || !transcript::checked(&path, &saved.cursor) {
            continue;
        }
        let Some(index) = row.messages.iter().position(|message| message.id == id) else { continue; };
        if saved.cursor.follows(&turn.cursor) {
            later = Some(later.map_or(index, |old: usize| old.min(index)));
        } else if turn.cursor.follows(&saved.cursor) {
            earlier = Some(earlier.map_or(index, |old: usize| old.max(index)));
        }
    }
    let later = later?;
    let after_earlier = earlier.map_or(0, |index| index + 1);
    (!row.messages.get(after_earlier..later)?.iter().any(|message| message.role == "user"))
        .then_some(later)
}

#[derive(Clone, Serialize, Deserialize)]
struct PendingImageHistory {
    message: String,
    display: ImageDisplay,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct HistoryAnchor {
    tail: Option<String>,
    captured_at: i64,
}

impl HistoryAnchor {
    pub(super) fn capture(store: &Store, session: &str) -> Self {
        store.read(|data| Self {
            tail: data
                .sessions
                .sessions
                .iter()
                .find(|row| row.id == session)
                .and_then(|row| row.messages.last())
                .map(|message| message.id.clone()),
            captured_at: store::now_ms(),
        })
    }

    fn insertion_index(&self, row: &store::Session, turn: Option<&AcceptedTurn>) -> usize {
        let messages = &row.messages;
        let start = match &self.tail {
            None => 0,
            Some(tail) => messages
                .iter()
                .position(|message| message.id == *tail)
                .map_or_else(
                    || {
                        messages
                            .iter()
                            .position(|message| message.ts >= self.captured_at)
                            .unwrap_or(messages.len())
                    },
                    |index| index + 1,
                ),
        };
        let Some(turn) = turn.filter(|turn| turn.continued_after.is_none()) else {
            return start;
        };
        let Some(path) = antigravity_desktop::transcript_path(&turn.thread) else {
            return start;
        };
        let Some(entries) = row.extra.get(FIELD).and_then(Value::as_object) else {
            return start;
        };
        let prior = entries.values().filter_map(|entry| {
            Some((entry.get("history_message")?.as_str()?, entry.get("native_turn")?))
        }).collect::<std::collections::HashMap<_, _>>();
        start + messages[start..].iter().take_while(|message| {
            prior.get(message.id.as_str())
                .and_then(|value| serde_json::from_value::<AcceptedTurn>((*value).clone()).ok())
                .is_some_and(|saved| saved.thread == turn.thread && saved.account == turn.account
                    && saved.continued_after.is_none() && turn.cursor.follows(&saved.cursor)
                    && transcript::checked(&path, &saved.cursor))
        }).count()
    }
}

pub(super) fn enabled() -> bool {
    std::env::var_os("LINGER_ANTIGRAVITY_CONFIRMED_DELIVERY").is_some_and(|value| value == "1")
}

fn raw(store: &Store, session: &str, id: &str) -> Option<Value> {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|row| row.id == session)?
            .extra
            .get(FIELD)?
            .get(id)
            .cloned()
    })
}

pub(super) fn exists(store: &Store, session: &str, id: &str) -> bool {
    raw(store, session, id).is_some()
}

pub(crate) fn is_accepted(store: &Store, session: &str, id: &str) -> bool {
    raw(store, session, id).is_some_and(|entry| entry["status"] == "accepted")
}

pub(crate) fn accepted_workflow_turn(
    store: &Store,
    session: &str,
    id: &str,
    dispatch: &str,
) -> Option<AcceptedTurn> {
    let entry: Entry = serde_json::from_value(raw(store, session, id)?).ok()?;
    (matches!(entry.stage, Stage::Accepted)
        && entry.workflow_dispatch.as_deref().or_else(|| entry.workflow.then_some(id)) == Some(dispatch)
        && belongs_to_session(store, session, &entry))
        .then_some(entry.native_turn)
        .flatten()
}

pub(crate) fn recover_workflow_mcp(
    store: &Store, wait: &WaitState, session: &str, id: &str, dispatch: &str, prompt: &str,
    verify: impl FnOnce(&AcceptedTurn) -> bool,
) -> Result<bool, String> {
    let Some(saved) = raw(store, session, id).filter(|entry| entry["status"] == "mcp") else {
        return Ok(false);
    };
    let Ok(_operation) = OPERATION.try_lock() else { return Ok(false); };
    if raw(store, session, id).as_ref() != Some(&saved) {
        return Ok(false);
    }
    let mut delivery = Delivery::new(store, session, id, prompt, &[])?;
    if delivery.entry.workflow_dispatch.as_deref().or_else(|| delivery.entry.workflow.then_some(id)) != Some(dispatch) {
        return Ok(false);
    }
    let Stage::Mcp { request, turn: Some(turn) } = delivery.stage() else { return Ok(false); };
    if request.is_empty() || !verify(turn) {
        return Ok(false);
    }
    // The old wait may still be parked from the crash. Retire only its entry
    // before sealing the receipt, while its request ID is still durable.
    wait.retire_consumed_wait(session, request);
    // Use the attempt's original send timestamp when reconstructing history.
    let turn = turn.clone();
    delivery.commit_acceptance(
        crate::wait::markdown_body_with_images(prompt, &[]),
        Some(prompt),
        Some(turn),
        None,
        None,
    )?;
    Ok(true)
}

pub(super) fn recorded_native_runs(row: &store::Session) -> impl Iterator<Item = AcceptedTurn> + '_ {
    row.extra.get(FIELD).and_then(Value::as_object).into_iter().flat_map(|entries| entries.values())
        .filter_map(|value| {
            // An MCP reply can have been consumed before the host saved its receipt.
            let proof = match value["status"].as_str()? {
                "accepted" => value.get("native_turn")?,
                "mcp" => value.get("turn")?,
                _ => return None,
            };
            AcceptedTurn::deserialize(proof).ok()
        })
}

pub(super) fn native_run_for_stop(store: &Store, session: &str, thread: &str, cursor: &Cursor) -> Option<AcceptedTurn> {
    store.read(|data| {
        let row = data.sessions.sessions.iter().find(|row| row.id == session)?;
        recorded_native_runs(row).filter(|turn| {
            turn.thread == thread && turn.cursor == *cursor && (turn.continued_after.is_none() || turn.has_mcp_input_evidence())
        }).max_by_key(|turn| turn.continued_after.as_ref().map(Cursor::offset))
    })
}

fn account_stamp(profile: Option<&managed::Profile>) -> Option<String> {
    profile.map(|profile| {
        transcript::digest(
            &serde_json::to_vec(&json!([profile.id, profile.identity.key,]))
                .expect("Antigravity account identity"),
        )
    })
}

pub(super) struct Delivery<'a> {
    store: &'a Store,
    session: &'a str,
    id: &'a str,
    entry: Entry,
}

impl<'a> Delivery<'a> {
    pub(super) fn new(
        store: &'a Store,
        session: &'a str,
        id: &'a str,
        text: &str,
        images: &[Value],
    ) -> Result<Self, String> {
        if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
            return Err("无效的投递标识".into());
        }
        let payload = serde_json::to_vec(&json!([text, images])).expect("Antigravity message JSON");
        let profile = managed::session_profile(store, Client::Antigravity, session)?;
        let entry = Entry {
            fingerprint: transcript::digest(&payload),
            account: account_stamp(profile.as_ref()),
            workspace: store
                .session_workspace(session)
                .map(|cwd| transcript::digest(cwd.as_bytes())),
            workflow: false,
            workflow_dispatch: crate::workflows::runtime::outgoing_stamp(),
            native_turn: None,
            image_history: None,
            unordered_history: None,
            history_message: None,
            stage: Stage::Ready,
        };
        let Some(value) = raw(store, session, id) else {
            let mut delivery = Self {
                store,
                session,
                id,
                entry,
            };
            delivery.set(Stage::Ready)?;
            return Ok(delivery);
        };
        let old: Entry = serde_json::from_value(value).map_err(|_| UNKNOWN.to_owned())?;
        if old.fingerprint != entry.fingerprint {
            return Err("投递标识已用于另一条消息".into());
        }
        if old.account != entry.account || old.workspace != entry.workspace {
            return Err(UNKNOWN.into());
        }
        Ok(Self {
            store,
            session,
            id,
            entry: old,
        })
    }

    pub(super) fn stage(&self) -> &Stage {
        &self.entry.stage
    }

    pub(super) fn possibly_submitted(&self) -> bool {
        matches!(
            self.stage(),
            Stage::Mcp { .. } | Stage::Sending { .. } | Stage::Witnessed { .. }
        )
    }

    pub(super) fn set(&mut self, stage: Stage) -> Result<(), String> {
        let mut entry = self.entry.clone();
        entry.stage = stage;
        let value = serde_json::to_value(&entry).map_err(|error| error.to_string())?;
        self.store
            .commit_session_metadata(
                |data| {
                    data.sessions
                        .iter()
                        .any(|row| row.id == self.session)
                        .then_some(())
                },
                |data, _| {
                    let row = data
                        .sessions
                        .iter_mut()
                        .find(|row| row.id == self.session)
                        .expect("delivery owner");
                    row.extra.entry(FIELD).or_insert_with(|| json!({}))[self.id] = value.clone();
                },
            )?
            .ok_or("会话不存在")?;
        self.entry = entry;
        Ok(())
    }

    pub(super) fn accept_mcp(&mut self, body: String, history: &HistoryAnchor) -> Result<(), String> {
        let Stage::Mcp { turn, .. } = &self.entry.stage else {
            return Err(UNKNOWN.into());
        };
        self.commit_acceptance(body, None, turn.clone(), None, Some(history))
    }

    fn commit_acceptance(
        &mut self,
        body: String,
        title_text: Option<&str>,
        native_turn: Option<AcceptedTurn>,
        missing_display: Option<ImageDisplay>,
        history: Option<&HistoryAnchor>,
    ) -> Result<(), String> {
        let mut entry = self.entry.clone();
        entry.stage = Stage::Accepted;
        let thread = native_turn.as_ref().map(|turn| turn.thread.clone());
        entry.native_turn = native_turn;
        let dispatch = entry.workflow_dispatch.as_deref().or_else(|| entry.workflow.then_some(self.id));
        let legacy_native = thread.is_some() && history.is_none();
        let original_start = if legacy_native {
            dispatch.and_then(|dispatch| {
                crate::workflows::runtime::original_send_start(self.store, self.session, dispatch)
            })
        } else {
            None
        };
        let mut message = Message {
            id: store::gen_id("m"),
            role: "user".into(),
            ts: history.map(|history| history.captured_at).or(original_start).unwrap_or_else(store::now_ms),
            body,
            extra: Default::default(),
        };
        if let Some(dispatch) = crate::workflows::runtime::outgoing_dispatch() {
            dispatch.stamp(&mut message.extra);
        } else if let Some(dispatch) = dispatch {
            message
                .extra
                .insert("workflowDispatchId".into(), json!(dispatch));
        }
        let fixed = crate::busy_auto::stamp_wanted()
            || self.id.starts_with("auto-")
            || self.id.starts_with("auto:");
        if fixed {
            message.extra.insert("busyAuto".into(), json!(true));
        }
        entry.image_history = missing_display.map(|display| PendingImageHistory {
            message: message.id.clone(),
            display,
        });
        let cap = self.store.read(|data| data.settings.max_messages as usize);
        let (entry, _, _) = self.store
            .commit_session_metadata(
                |data| {
                    data.sessions
                        .iter()
                        .find(|row| row.id == self.session)
                        .filter(|row| {
                            thread.as_deref().is_none_or(|thread| {
                                row.extra
                                    .get("antigravityConversationId")
                                    .and_then(Value::as_str)
                                    .is_none_or(|current| current == thread)
                            })
                        })
                        .map(|row| {
                            let index = if let Some(history) = history {
                                Some(history.insertion_index(row, entry.native_turn.as_ref()))
                            } else if let Some(start) = original_start {
                                Some(row.messages.iter().position(|message| message.ts >= start)
                                    .unwrap_or(row.messages.len()))
                            } else if legacy_native && !row.messages.is_empty() {
                                entry.native_turn.as_ref().and_then(|turn| later_history_index(row, turn))
                            } else {
                                Some(row.messages.len())
                            };
                            let mut entry = entry.clone();
                            entry.unordered_history = index.is_none().then(|| message.clone());
                            entry.history_message = index.map(|_| message.id.clone());
                            let value = serde_json::to_value(&entry).expect("Antigravity delivery entry");
                            (entry, value, index)
                        })
                },
                |data, (_, value, index)| {
                    let row = data
                        .sessions
                        .iter_mut()
                        .find(|row| row.id == self.session)
                        .expect("delivery owner");
                    row.extra.get_mut(FIELD).expect("delivery ledger")[self.id] = value.clone();
                    if let Some(thread) = thread.as_deref() {
                        row.extra
                            .insert("antigravityConversationId".into(), json!(thread));
                        row.extra.insert("antigravityDraft".into(), json!(false));
                    }
                    if let Some(turn) = entry.native_turn.as_ref().filter(|turn| turn.continued_after.is_none()) {
                        let observation = RunObservation::new(turn);
                        let is_new = RunObservation::read(row).is_none_or(|prior| {
                            prior.thread != observation.thread || prior.cursor != observation.cursor
                                && !prior.cursor.follows(&observation.cursor)
                        });
                        if is_new {
                            observation.save(row);
                        }
                    }
                    if fixed {
                        row.extra
                            .insert("sessionFixedReplyUsed".into(), json!(true));
                    }
                    if let Some(index) = *index {
                        let mut inserted = message.clone();
                        if legacy_native && original_start.is_none() {
                            if let Some(later) = row.messages.get(index) {
                                inserted.ts = later.ts.saturating_sub(1);
                            }
                        }
                        row.messages.insert(index, inserted);
                        let opening = title_text.unwrap_or(message.body.as_str());
                        store::apply_opening_title_from_send(row, opening);
                    }
                    if cap > 0 && row.messages.len() > cap {
                        row.messages.drain(..row.messages.len() - cap);
                    }
                },
            )
            .map_err(|_| UNKNOWN.to_owned())?
            .ok_or(UNKNOWN)?;
        self.entry = entry;
        crate::bridge::request_state_push();
        Ok(())
    }

    pub(super) fn reconcile(
        &mut self,
        wait: &WaitState,
        images: Option<&[Value]>,
    ) -> Result<bool, String> {
        if matches!(self.stage(), Stage::Accepted) {
            if let Err(error) = self.restore_image_history(images) {
                eprintln!("[antigravity] accepted image preview could not be restored: {error}");
            }
            self.resume_wait(wait);
            return Ok(true);
        }
        if let Stage::Sending { attempt } = self.stage().clone() {
            if let Some((recovered, page, proof)) =
                antigravity_desktop::recover_delivery_witness(self.store, self.session, &attempt)
            {
                match recovered {
                    antigravity_desktop::DeliveryRecovery::Witnessed(thread, witness) => {
                        self.witness(attempt, thread, witness)?;
                    }
                    antigravity_desktop::DeliveryRecovery::Unsent => self.set(Stage::Unsent)?,
                }
                antigravity_desktop::forget_delivery_witness(&page, &proof);
            }
        }
        let Stage::Witnessed { attempt, thread } = self.stage().clone() else {
            return Ok(false);
        };
        let Some(transcript::MatchedInput { cursor, body: model_input, identity }) = native_input(&attempt, &thread) else {
            return Ok(false);
        };
        if !antigravity_desktop::verify_delivery_account(
            self.store,
            self.session,
            &thread,
            &attempt.account,
        ) {
            return Ok(false);
        }
        let title_override = attempt.display.as_ref().map(|display| display.text.clone());
        let (body, missing_display) = match attempt.display {
            Some(display) => {
                let body = images
                    .and_then(|images| display.body_from_retry(images))
                    .or_else(|| {
                        display.body(
                            &model_input,
                            self.store.session_workspace(self.session).as_deref(),
                        )
                    });
                match body {
                    Some(body) => (body, None),
                    None => {
                        let text = display.text.trim();
                        let caption = if text.is_empty() {
                            "图片已发送，预览待恢复".to_owned()
                        } else {
                            format!("{text}\n\n图片已发送，预览待恢复")
                        };
                        (caption, Some(display))
                    }
                }
            }
            None => (model_input, None),
        };
        self.commit_acceptance(
            body,
            title_override.as_deref(),
            Some(AcceptedTurn { thread, cursor, account: Some(attempt.account),
                stop_token: Some(attempt.token), page_input: attempt.input_witness.and_then(|witness| witness.input),
                log_input: Some(identity), verified_mcp_input: false, continued_after: None }),
            missing_display,
            attempt.history.as_ref(),
        )?;
        self.resume_wait(wait);
        Ok(true)
    }

    fn resume_wait(&self, wait: &WaitState) {
        if let Some(turn) = self.entry.native_turn.as_ref().filter(|turn| turn.continued_after.is_none()) {
            antigravity_desktop::resume_delivery_wait(
                self.store,
                wait,
                self.session,
                &turn.thread,
                &turn.cursor,
            );
        }
    }

    fn restore_image_history(&mut self, images: Option<&[Value]>) -> Result<(), String> {
        let Some(pending) = &self.entry.image_history else {
            return Ok(());
        };
        let Some(body) = images.and_then(|images| pending.display.body_from_retry(images)) else {
            return Ok(());
        };
        let mut entry = self.entry.clone();
        entry.image_history = None;
        if let Some(message) = entry.unordered_history.as_mut() {
            message.body.clone_from(&body);
        }
        let value = serde_json::to_value(&entry).map_err(|e| e.to_string())?;
        self.store
            .commit_session_metadata(
                |data| {
                    data.sessions
                        .iter()
                        .any(|row| row.id == self.session)
                        .then_some(())
                },
                |data, _| {
                    let row = data
                        .sessions
                        .iter_mut()
                        .find(|row| row.id == self.session)
                        .expect("delivery owner");
                    if let Some(message) = row
                        .messages
                        .iter_mut()
                        .find(|message| message.id == pending.message)
                    {
                        message.body.clone_from(&body);
                    }
                    row.extra.get_mut(FIELD).expect("delivery ledger")[self.id] = value.clone();
                },
            )?
            .ok_or("会话不存在")?;
        self.entry = entry;
        crate::bridge::request_state_push();
        Ok(())
    }

    pub(super) fn witness(
        &mut self,
        mut attempt: DesktopAttempt,
        thread: String,
        witness: PageInputWitness,
    ) -> Result<(), String> {
        attempt.input_witness = Some(witness);
        self.set(Stage::Witnessed { attempt, thread })
            .map_err(|_| UNKNOWN.to_owned())
    }
}

fn native_input(attempt: &DesktopAttempt, thread: &str) -> Option<transcript::MatchedInput> {
    if attempt
        .thread
        .as_deref()
        .is_some_and(|bound| bound != thread)
    {
        return None;
    }
    let path = antigravity_desktop::transcript_path(thread)?;
    if attempt.thread.is_some() && attempt.cursor.is_none() {
        return None;
    }
    // Antigravity receives images as read_file references within USER_INPUT.
    // The digest covers the complete submitted text, including each reference.
    let input = transcript::matching_input(&path, thread, attempt.cursor.as_ref(), &attempt.body).ok()?;
    attempt.input_witness.as_ref().is_none_or(|witness| witness.matches(&input)).then_some(input)
}

fn belongs_to_session(store: &Store, session: &str, entry: &Entry) -> bool {
    managed::session_profile(store, Client::Antigravity, session)
        .is_ok_and(|profile| account_stamp(profile.as_ref()) == entry.account)
        && store
            .session_workspace(session)
            .map(|cwd| transcript::digest(cwd.as_bytes()))
            == entry.workspace
}

pub(super) fn restore_preview(
    store: &Store,
    session: &str,
    id: &str,
    text: &str,
    images: &[Value],
) -> bool {
    let needs_preview =
        |entry: &Value| entry["status"] == "accepted" && entry["image_history"].is_object();
    if !raw(store, session, id).as_ref().is_some_and(needs_preview) {
        return false;
    }
    let Ok(_operation) = OPERATION.try_lock() else {
        return false;
    };
    let Ok(_activity) = store.reserve_reply(session, None) else {
        return false;
    };
    if !raw(store, session, id).as_ref().is_some_and(needs_preview) {
        return false;
    }
    let Ok(mut delivery) = Delivery::new(store, session, id, text, images) else {
        return false;
    };
    delivery.restore_image_history(Some(images)).is_ok() && delivery.entry.image_history.is_none()
}

pub(super) fn reconcile_before_recycle(
    store: &Store,
    wait: &WaitState,
    session: &str,
) -> Result<bool, String> {
    let (mut tracked_native, pending) = store.read(|data| {
        let mut tracked_native = false;
        let pending = data.sessions
            .sessions
            .iter()
            .find(|row| row.id == session)
            .and_then(|row| row.extra.get(FIELD))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(id, value)| {
                match value["status"].as_str() {
                    Some("mcp") => tracked_native = true,
                    Some("accepted") => tracked_native |= value["native_turn"].is_object(),
                    Some("ready" | "busy" | "rejected" | "unsent") => {}
                    _ => return Some(id.clone()),
                }
                None
            })
            .collect::<Vec<_>>();
        (tracked_native, pending)
    });
    if pending.is_empty() {
        return Ok(tracked_native);
    }
    let _operation = OPERATION.try_lock().map_err(|_| UNKNOWN)?;
    for id in &pending {
        let entry = raw(store, session, id)
            .and_then(|value| serde_json::from_value(value).ok())
            .ok_or(UNKNOWN)?;
        if !belongs_to_session(store, session, &entry) {
            return Err(UNKNOWN.into());
        }
        let mut delivery = Delivery {
            store,
            session,
            id,
            entry,
        };
        if delivery.possibly_submitted() {
            delivery.reconcile(wait, None)?;
            if delivery.possibly_submitted() { return Err(UNKNOWN.into()); }
        }
        tracked_native |= delivery.entry.native_turn.is_some();
    }
    Ok(tracked_native)
}

pub(super) fn unsent_receipt(id: &str) -> Value {
    json!({"ok":false,"deliveryRejected":true,"confirmedUnsent":true,"retryable":true,
        "requestId":id,"error":"原提交尚未发出，内容已保留，可用原标识重试"})
}

pub(super) fn status(store: &Store, wait: &WaitState, session: &str, id: &str) -> Option<Value> {
    let value = raw(store, session, id)?;
    let unknown = || json!({"ok":false,"deliveryUnknown":true,"requestId":id,"error":UNKNOWN});
    let Ok(entry) = serde_json::from_value::<Entry>(value) else {
        return Some(unknown());
    };
    if !belongs_to_session(store, session, &entry) {
        return Some(unknown());
    }
    let mut delivery = Delivery {
        store,
        session,
        id,
        entry,
    };
    let _operation = if matches!(delivery.stage(), Stage::Accepted) {
        None
    } else {
        let Ok(guard) = OPERATION.try_lock() else {
            return Some(json!({"ok":true,"pending":true,"requestId":id,"deliveryUnknown":true}));
        };
        let Some(current) =
            raw(store, session, id).and_then(|value| serde_json::from_value(value).ok())
        else {
            return Some(unknown());
        };
        if !belongs_to_session(store, session, &current) {
            return Some(unknown());
        }
        delivery.entry = current;
        Some(guard)
    };
    let _ = delivery.reconcile(wait, None);
    Some(match delivery.stage() {
        Stage::Accepted => {
            json!({"ok":true,"accepted":true,"requestId":id,"deliveryUnknown":false,
                "imagePreviewPending":delivery.entry.image_history.is_some(),
                "historyOrderPending":delivery.entry.unordered_history.is_some()})
        }
        Stage::Ready | Stage::Busy => {
            json!({"ok":false,"deliveryRejected":true,"retryable":true,"requestId":id,
            "error":"原提交尚未发出，内容已保留，可重试发送"})
        }
        Stage::Unsent => unsent_receipt(id),
        Stage::Rejected { error, quota_rejected } => {
            json!({"ok":false,"deliveryRejected":true,"quotaRejected":quota_rejected,"retryable":true,"requestId":id,"error":error})
        }
        _ => unknown(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_mcp_scope_is_not_independent_native_stop_evidence() {
        let cursor: Cursor = serde_json::from_value(json!({"file":"native-log", "offset":1, "anchor":"input"})).unwrap();
        let original = json!({"thread":"native-thread", "cursor":cursor, "continued_after":cursor,
            "page_input":{"position":{"stepIndex":0,"createdAtSeconds":10},"trajectoryId":"trajectory","nanos":0}});
        let mut proof: AcceptedTurn = serde_json::from_value(original).unwrap();
        assert!(proof.stop_page_input().is_none());
        proof.verified_mcp_input = true;
        assert!(proof.stop_page_input().is_some());
        proof.verified_mcp_input = false;
        proof.continued_after = None;
        assert!(proof.stop_page_input().is_some());
    }

    #[test]
    fn compact_input_digest_detects_body_edits_but_cannot_identify_a_workflow_turn() {
        let path = std::env::temp_dir().join(store::gen_id("antigravity-compact-input-"));
        let text = format!("original Dispatch: specimen\n{}", "x".repeat(8192));
        let input = json!({"type":"USER_INPUT", "step_index":2, "created_at":"2026-12-07T01:01:01Z", "content":text});
        let output = json!({"type":"PLANNER_RESPONSE", "status":"DONE", "content":"result"});
        std::fs::write(&path, format!("{input}\n{output}\n")).unwrap();
        let original = transcript::latest_turn(&path).unwrap();
        let proof = AcceptedTurn {
            thread: "native-thread".into(), cursor: original.cursor.clone(), account: None,
            stop_token: None, page_input: None, log_input: Some(original.logged_input("native-thread").unwrap()),
            verified_mcp_input: false, continued_after: None,
        };
        assert!(proof.matches_result_input(&path, &original));
        assert!(!proof.matches_workflow_result_input(&path, &original));
        let rewrite = input.to_string().replacen("original Dispatch:", "replaced Dispatch:", 1);
        std::fs::write(&path, format!("{rewrite}\n{output}\n")).unwrap();
        let replacement = transcript::latest_turn(&path).unwrap();
        assert_eq!(original.cursor, replacement.cursor);
        assert!(!proof.matches_result_input(&path, &replacement));
        assert!(!proof.matches_workflow_result_input(&path, &replacement));
        std::fs::remove_file(path).unwrap();
    }

    const SESSION: &str = "antigravity-test";

    #[test]
    fn legacy_workflow_acceptance_retains_unordered_history_without_taking_over_the_latest_input() {
        let root = std::env::temp_dir().join(store::gen_id("antigravity-legacy-order-"));
        let store = Store::load(root.clone());
        store.op_upsert_empty_session(SESSION).unwrap();
        let mut delivery = Delivery::new(&store, SESSION, "dispatch", "workflow input", &[]).unwrap();
        delivery.entry.workflow = true;
        store.op_append_message(SESSION, "user".into(), "new manual input".into(), false).unwrap();
        let path = root.join("native.log");
        std::fs::write(&path, b"{\"type\":\"USER_INPUT\",\"content\":\"workflow input\"}\n").unwrap();
        delivery.commit_acceptance("workflow input".into(), None, Some(AcceptedTurn {
            thread: "native-thread".into(), cursor: transcript::checkpoint(&path).unwrap(),
            account: Some("native-account".into()), stop_token: None, page_input: None,
            log_input: None, verified_mcp_input: false, continued_after: None,
        }), None, None).unwrap();
        assert!(matches!(delivery.stage(), Stage::Accepted));
        assert_eq!(delivery.entry.unordered_history.as_ref().unwrap().body, "workflow input");
        store.read(|data| {
            let messages = &data.sessions.sessions[0].messages;
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].body, "new manual input");
        });
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delivered_legacy_image_retains_acceptance_and_repairs_its_original_bubble() {
        let root = std::env::temp_dir().join(store::gen_id("antigravity-legacy-image-"));
        let image = json!({"name":"original.png","mimeType":"image/png","data":"QUJD"});
        let wait = WaitState::default();
        let store = Store::load(root.clone());
        store.op_upsert_empty_session(SESSION).unwrap();
        let history = HistoryAnchor::capture(&store, SESSION);
        store
            .op_append_message(SESSION, "user".into(), "later manual message".into(), false)
            .unwrap();
        let mut attempt = Delivery::new(&store, SESSION, "image", "", &[image.clone()]).unwrap();
        let mut old_display = ImageDisplay::capture("", &[image.clone()]).unwrap();
        old_display.images[0].data = None;
        assert!(old_display.body("", None).is_none());
        attempt
            .commit_acceptance(
                "图片已发送，预览待恢复".into(),
                Some(""),
                None,
                Some(old_display),
                Some(&history),
            )
            .unwrap();
        let saved_id = store.read(|data| data.sessions.sessions[0].messages[0].id.clone());
        drop(store);

        let store = Store::load(root.clone());
        let receipt = status(&store, &wait, SESSION, "image").unwrap();
        assert_eq!(receipt["accepted"], true);
        assert_eq!(receipt["imagePreviewPending"], true);
        assert!(Delivery::new(&store, SESSION, "image", "changed", &[image.clone()]).is_err());
        let images = [image];
        let mut retry = Delivery::new(&store, SESSION, "image", "", &images).unwrap();
        assert!(retry.reconcile(&wait, Some(&images)).unwrap());
        assert_eq!(
            status(&store, &wait, SESSION, "image").unwrap()["imagePreviewPending"],
            false
        );
        store.read(|data| {
            let messages = &data.sessions.sessions[0].messages;
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].id, saved_id);
            assert_eq!(
                messages[0].body,
                "![original.png](data:image/png;base64,QUJD)\n\n"
            );
            assert_eq!(messages[1].body, "later manual message");
        });
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn receipts_survive_restart_and_only_accepted_intents_get_a_bubble() {
        let root = std::env::temp_dir().join(store::gen_id(&format!(
            "antigravity-{}-",
            std::process::id()
        )));
        std::fs::create_dir(&root).unwrap();
        let store = Store::load(root.clone());
        let wait = WaitState::default();
        store.op_upsert_empty_session(SESSION).unwrap();
        let mut first = Delivery::new(&store, SESSION, "one", "continue", &[]).unwrap();
        first
            .set(Stage::Mcp {
                request: "wait-one".into(),
                turn: None,
            })
            .unwrap();
        first.accept_mcp("continue".into(), &HistoryAnchor::capture(&store, SESSION)).unwrap();
        let mut second = Delivery::new(&store, SESSION, "two", "continue", &[]).unwrap();
        second
            .set(Stage::Mcp {
                request: "wait-two".into(),
                turn: None,
            })
            .unwrap();
        drop(store);

        let store = Store::load(root.clone());
        let accepted = Delivery::new(&store, SESSION, "one", "continue", &[]).unwrap();
        assert!(matches!(accepted.stage(), Stage::Accepted));
        assert!(Delivery::new(&store, SESSION, "one", "different", &[]).is_err());
        assert_eq!(
            status(&store, &wait, SESSION, "two").unwrap()["deliveryUnknown"],
            true
        );
        assert_eq!(
            status(&store, &wait, SESSION, "one").unwrap()["accepted"],
            true
        );
        assert_eq!(
            store.read(|data| data.sessions.sessions[0].messages.len()),
            1
        );
        assert!(!raw(&store, SESSION, "one")
            .unwrap()
            .to_string()
            .contains("continue"));
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn commit_acceptance_updates_provisional_opening_title_and_skips_image_placeholder() {
        let root = std::env::temp_dir().join(store::gen_id(&format!(
            "antigravity-title-{}-",
            std::process::id()
        )));
        std::fs::create_dir(&root).unwrap();
        let store = Store::load(root.clone());

        store.op_upsert_empty_session(SESSION).unwrap();
        store.op_set_provisional_title(SESSION, "linger".into()).unwrap();
        let mut delivery = Delivery::new(&store, SESSION, "open-1", "修复侧栏会话标题", &[]).unwrap();
        delivery
            .commit_acceptance(
                "修复侧栏会话标题".into(),
                None,
                None,
                None,
                Some(&HistoryAnchor::capture(&store, SESSION)),
            )
            .unwrap();
        store.read(|data| {
            let row = data.sessions.sessions.iter().find(|s| s.id == SESSION).unwrap();
            assert_eq!(row.title, "修复侧栏会话标题");
            assert!(row.title_provisional);
        });

        let image_only = "antigravity-draft-image-only";
        store.op_upsert_empty_session(image_only).unwrap();
        store.op_set_provisional_title(image_only, "linger".into()).unwrap();
        let mut img_delivery = Delivery::new(&store, image_only, "img-1", "", &[]).unwrap();
        img_delivery
            .commit_acceptance(
                "图片已发送，预览待恢复".into(),
                Some(""),
                None,
                None,
                Some(&HistoryAnchor::capture(&store, image_only)),
            )
            .unwrap();
        store.read(|data| {
            let row = data.sessions.sessions.iter().find(|s| s.id == image_only).unwrap();
            assert_eq!(row.title, "linger", "image-only preview note must not become title");
            assert!(row.title_provisional);
        });

        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }
}
