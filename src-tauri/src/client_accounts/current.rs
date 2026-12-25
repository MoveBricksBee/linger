//! Desktop-only discovery tickets and the shared registration transaction.
use super::{repository_lock, write_registry, Client, MAX_ACCOUNTS, STALE};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

const TICKET_TTL: Duration = Duration::from_secs(120);
const RETRY: &str = "当前账号检测结果已失效，请重新检测";
pub(super) const DIRECTORY_CHANGED: &str = "此配置已登记其他账号，请使用独立配置目录或实例";

pub(super) type Ignored = BTreeSet<String>;

pub(super) fn identity_digest(client: Client, identity: impl Serialize) -> String {
    let bytes =
        serde_json::to_vec(&(client.id(), identity)).expect("serializable account identity");
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn is_action(request: &Value) -> bool {
    matches!(
        request["action"].as_str(),
        Some("detectCurrent" | "registerCurrent")
    )
}

pub(super) enum Observed<P> {
    Registered {
        id: String,
        label: String,
    },
    /// The native login is verified but cannot be registered without changing
    /// an existing configuration or the routing policy. Display it only.
    Visible {
        label: String,
        message: String,
    },
    /// A native current-login observation may carry a read-only quota without
    /// creating a registry entry or a routing identity.
    VisibleQuota {
        label: String,
        message: String,
        quota: Value,
    },
    Candidate {
        profile: P,
        digest: String,
        source: Value,
        label: String,
    },
}

pub(super) trait Registry: Serialize {
    type Profile;

    fn revision(&self) -> u64;
    fn automatic(&self) -> bool;
    fn ignored(&self) -> &Ignored;
    fn len(&self) -> usize;
    fn insert_current(&mut self, profile: Self::Profile, digest: &str) -> Result<String, String>;
}

struct Ticket {
    id: String,
    revision: u64,
    digest: String,
    source: Value,
    issued: Instant,
}

#[derive(Default)]
struct Discovery {
    ticket: Option<Ticket>,
    last_detection: Option<(Instant, u64, Value)>,
}

type Slot = Arc<Mutex<Discovery>>;
fn slot(root: &Path, client: Client) -> Slot {
    static SLOTS: OnceLock<Mutex<HashMap<(PathBuf, Client), Slot>>> = OnceLock::new();
    SLOTS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap()
        .entry((root.to_owned(), client))
        .or_default()
        .clone()
}

pub(super) fn handle<S: Registry, G>(
    root: &Path,
    client: Client,
    request: &Value,
    desktop: bool,
    check: &impl Fn() -> Result<G, String>,
    load: impl Fn() -> Result<S, String>,
    observe: impl Fn(&S) -> Result<Observed<S::Profile>, String>,
) -> Result<Value, String> {
    if !desktop || request.get("path").is_some() {
        return Err("请在电脑端检测和登记当前账号".into());
    }
    let started = Instant::now();
    let slot = slot(root, client);
    let mut discovery = slot.lock().map_err(|_| "当前账号检测暂不可用")?;
    check()?;
    let mut state = load()?;
    let revision = state.revision();
    if request["revision"].as_u64() != Some(revision) {
        return Err(STALE.into());
    }
    if request["action"] == "detectCurrent" {
        if let Some((completed, version, result)) = &discovery.last_detection {
            if *completed >= started && *version == revision {
                return Ok(result.clone());
            }
        }
        let observed = observe(&state);
        check()?;
        if load()?.revision() != revision {
            return Err(STALE.into());
        }
        let result = match observed {
            Ok(Observed::Registered { id, label }) => {
                discovery.ticket = None;
                json!({"status":"registered","currentId":id,"label":label,"revision":revision})
            }
            Ok(Observed::Visible { label, message }) => {
                discovery.ticket = None;
                json!({"status":"observedOnly","label":label,"message":message,"revision":revision})
            }
            Ok(Observed::VisibleQuota { label, message, quota }) => {
                discovery.ticket = None;
                json!({"status":"observedOnly","label":label,"message":message,"currentQuota":quota,"revision":revision})
            }
            Ok(Observed::Candidate {
                digest,
                source,
                label,
                ..
            }) if state.len() < MAX_ACCOUNTS => {
                let status = if state.ignored().contains(&digest) {
                    "ignored"
                } else if state.automatic() {
                    "confirmBackup"
                } else {
                    "available"
                };
                let id = discovery
                    .ticket
                    .as_ref()
                    .filter(|ticket| {
                        ticket.revision == revision
                            && ticket.digest == digest
                            && ticket.source == source
                            && ticket.issued.elapsed() < TICKET_TTL
                    })
                    .map(|ticket| ticket.id.clone())
                    .unwrap_or_else(|| crate::store::gen_id("current-account-"));
                let result =
                    json!({"status":status,"candidateId":id,"label":label,"revision":revision});
                discovery.ticket = Some(Ticket {
                    id,
                    revision,
                    digest,
                    source,
                    issued: Instant::now(),
                });
                result
            }
            Ok(Observed::Candidate { label, .. }) => {
                discovery.ticket = None;
                json!({"status":"observedOnly","label":label,"message":"已达到账号数量上限，当前登录仅显示","revision":revision})
            }
            Err(message) => {
                discovery.ticket = None;
                json!({"status":"unavailable","message":message,"revision":revision})
            }
        };
        discovery.last_detection = Some((Instant::now(), revision, result.clone()));
        return Ok(result);
    }

    let ticket = discovery
        .ticket
        .as_ref()
        .filter(|ticket| {
            request["candidateId"].as_str() == Some(ticket.id.as_str())
                && ticket.revision == revision
                && ticket.issued.elapsed() < TICKET_TTL
        })
        .ok_or(RETRY)?;
    if (state.automatic() || state.ignored().contains(&ticket.digest))
        && request["confirmed"] != true
    {
        return Err("请确认添加当前账号".into());
    }
    let ticket = discovery
        .ticket
        .take()
        .expect("candidate was validated above");
    discovery.last_detection = None;
    let Observed::Candidate {
        profile,
        digest,
        source,
        label,
    } = observe(&state)?
    else {
        return Err(RETRY.into());
    };
    if ticket.digest != digest || ticket.source != source {
        return Err(RETRY.into());
    }
    let _authorization = check()?;
    let _lock = repository_lock(root, client)?;
    state = load()?;
    if state.revision() != revision {
        return Err(STALE.into());
    }
    if (state.automatic() || state.ignored().contains(&digest)) && request["confirmed"] != true {
        return Err("请确认添加当前账号".into());
    }
    if state.len() >= MAX_ACCOUNTS {
        return Err("已达到账号数量上限".into());
    }
    let id = state.insert_current(profile, &digest)?;
    write_registry(root, client, &state)?;
    crate::bridge::request_state_push();
    Ok(json!({"status":"added","currentId":id,"label":label,"revision":state.revision()}))
}

pub(super) fn next_revision(revision: u64) -> Result<u64, String> {
    revision
        .checked_add(1)
        .ok_or_else(|| "账号列表版本超出上限".into())
}
