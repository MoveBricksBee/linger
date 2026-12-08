//! Exact-card redemptions and receipts owned by the desktop host.
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use p256::elliptic_curve::rand_core::{OsRng, RngCore};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    chatgpt,
    chatgpt_native::{self, AuthStamp, ConsumeResult, PinnedReader},
};
use crate::{mobile::MobileState, store::now_ms};

const DATABASE_ERROR: &str = "重置卡记录暂不可用，请稍后查询";
const INVALID_CONFIRMATION: &str = "账号或重置卡已变化，请刷新并重新选择";
const BUSY: &str = "请先核实当前用卡记录";
const DRAFT_LIFETIME_MS: i64 = 5 * 60_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Credit {
    pub id: String,
    title: Option<String>,
    description: Option<String>,
    expires_at: Option<i64>,
    status: String,
    reset_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Wallet {
    available_count: u64,
    credits: Option<Vec<Credit>>,
}

impl Wallet {
    pub fn read(value: &Value) -> Option<Self> {
        let available_count = value["availableCount"].as_u64()?;
        let credits = value["credits"].as_array().map(|rows| {
            let mut cards = rows
                .iter()
                .filter_map(|row| {
                    let id = identifier(&row["id"])?;
                    Some(Credit {
                        id: id.into(),
                        title: label(&row["title"], 120),
                        description: label(&row["description"], 600),
                        expires_at: row["expiresAt"].as_i64(),
                        status: label(&row["status"], 40).unwrap_or_else(|| "unknown".into()),
                        reset_type: label(&row["resetType"], 40)
                            .unwrap_or_else(|| "unknown".into()),
                    })
                })
                .collect::<Vec<_>>();
            cards.sort_by(|a, b| {
                (a.expires_at.unwrap_or(i64::MAX), &a.id)
                    .cmp(&(b.expires_at.unwrap_or(i64::MAX), &b.id))
            });
            cards
        });
        Some(Self {
            available_count,
            credits,
        })
    }

    fn selectable(&self, id: &str, now: i64) -> Option<&Credit> {
        let cards = self.credits.as_ref()?;
        let mut ids = BTreeSet::new();
        if self.available_count == 0
            || !cards.iter().all(|card| ids.insert(&card.id))
            || cards
                .iter()
                .filter(|card| card.status == "available")
                .count() as u64
                > self.available_count
        {
            return None;
        }
        cards.iter().find(|card| {
            card.id == id
                && card.status == "available"
                && card.reset_type == "codexRateLimits"
                && card.expires_at.map_or(true, |end| end > now / 1000)
        })
    }
}

fn identifier(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
}

fn label(value: &Value, max: usize) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(max).collect())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Owner {
    user: String,
    account: String,
}

impl Owner {
    fn read(value: &Value) -> Option<Self> {
        Some(Self {
            user: identifier(&value["user_id"])?.into(),
            account: identifier(&value["account_id"])?.into(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    limit_id: String,
    duration_minutes: i64,
    used_percent: f64,
    resets_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Observation {
    at: i64,
    windows: Vec<Window>,
}

impl Observation {
    fn read(value: &Value, at: i64) -> Self {
        let limit_id = identifier(&value["limit_id"]).unwrap_or("codex");
        let windows = ["primary_window", "secondary_window"]
            .into_iter()
            .filter_map(|key| {
                let row = &value["rate_limit"][key];
                let duration = row["limit_window_seconds"].as_i64()? / 60;
                let used_percent = row["used_percent"].as_f64()?;
                (duration > 0 && (0.0..=100.0).contains(&used_percent)).then(|| Window {
                    limit_id: limit_id.into(),
                    duration_minutes: duration,
                    used_percent,
                    resets_at: row["reset_at"].as_i64(),
                })
            })
            .collect();
        Self { at, windows }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Improvement {
    duration_minutes: i64,
    before_remaining: f64,
    after_remaining: f64,
    next_reset_at: Option<i64>,
}

fn improvements(before: &Observation, after: &Observation) -> Vec<Improvement> {
    if after.at <= before.at {
        return Vec::new();
    }
    before
        .windows
        .iter()
        .filter_map(|old| {
            let new = after.windows.iter().find(|new| {
                new.duration_minutes == old.duration_minutes && new.limit_id == old.limit_id
            })?;
            (new.used_percent < old.used_percent).then(|| Improvement {
                duration_minutes: old.duration_minutes,
                before_remaining: 100.0 - old.used_percent,
                after_remaining: 100.0 - new.used_percent,
                next_reset_at: new.resets_at,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Account {
    owner: Owner,
    pub stamp: Option<AuthStamp>,
    pub wallet: Option<Wallet>,
    pub revision: String,
    pub login: String,
    display_name: Option<String>,
    workspace: Option<String>,
    observed: Observation,
}

impl Account {
    pub fn read(
        value: &Value,
        stamp: Option<AuthStamp>,
        wallet: Option<Wallet>,
        at: i64,
    ) -> Option<Self> {
        Some(Self {
            owner: Owner::read(value)?,
            stamp,
            wallet,
            revision: String::new(),
            login: String::new(),
            display_name: label(&value["email"], 254),
            workspace: label(&value["workspace_name"], 128),
            observed: Observation::read(value, at),
        })
    }

    pub fn assign_revision(&mut self, previous: Option<&Self>) {
        let same = previous.filter(|prev| prev.owner == self.owner && prev.stamp == self.stamp);
        self.login = same.map(|prev| prev.login.clone()).unwrap_or_else(new_id);
        self.revision = same
            .filter(|prev| prev.wallet == self.wallet)
            .map(|prev| prev.revision.clone())
            .unwrap_or_else(new_id);
    }

    pub fn can_redeem(&self) -> bool {
        self.stamp.as_ref().is_some_and(AuthStamp::still_current)
    }
}

fn new_id() -> String {
    let mut octets = [0u8; 16];
    OsRng.fill_bytes(&mut octets);
    octets[6] = (octets[6] & 0x0f) | 0x40;
    octets[8] = (octets[8] & 0x3f) | 0x80;
    let raw: String = octets.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &raw[..8],
        &raw[8..12],
        &raw[12..16],
        &raw[16..20],
        &raw[20..]
    )
}

fn boot_id() -> &'static str {
    static BOOT: OnceLock<String> = OnceLock::new();
    BOOT.get_or_init(new_id)
}

fn jobs() -> &'static parking_lot::Mutex<HashSet<String>> {
    static JOBS: OnceLock<parking_lot::Mutex<HashSet<String>>> = OnceLock::new();
    JOBS.get_or_init(Default::default)
}

struct Job(String);

impl Job {
    fn reserve(id: &str) -> Option<Self> {
        jobs().lock().insert(id.into()).then(|| Self(id.into()))
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        jobs().lock().remove(&self.0);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pairing {
    pub subject: String,
    pub workspace: String,
    pub generation: u64,
    pub device_generation: u64,
}

impl Pairing {
    fn same_owner(&self, other: &Self) -> bool {
        self.subject == other.subject && self.workspace == other.workspace
    }
}

#[derive(Clone)]
pub(crate) struct Caller {
    pub pairing: Option<Pairing>,
    pub phone: Option<MobileState>,
    pub relay_generation: Option<u64>,
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum Request {
    Prepare { credit_id: String, revision: String },
    Confirm { request_id: String },
    Cancel { request_id: String },
    Retry { request_id: String },
    Status { request_id: Option<String> },
    Refresh { request_id: Option<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    Prepared,
    Queued,
    Sending,
    Unknown,
    Cancelled,
    NoCredit,
    NothingToReset,
    Redeemed,
    Unavailable,
}

impl Status {
    fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Sending | Self::Unknown)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Receipt {
    id: String,
    owner: Owner,
    pairing: Option<Pairing>,
    prepared_on_phone: bool,
    login: String,
    revision: String,
    admission: i64,
    prepared_after: i64,
    created_at: i64,
    credit: Credit,
    status: Status,
    worker: String,
    replay: bool,
    baseline: Option<Observation>,
    changes: Vec<Improvement>,
}

impl Receipt {
    fn visible_to(&self, caller: &Caller) -> bool {
        caller.phone.is_none()
            || self
                .pairing
                .as_ref()
                .zip(caller.pairing.as_ref())
                .is_some_and(|(old, new)| old.same_owner(new))
    }

    fn same_confirmation(&self, caller: &Caller) -> bool {
        self.prepared_on_phone == caller.phone.is_some()
            && (!self.prepared_on_phone || self.pairing == caller.pairing)
    }

    fn recover(&mut self) -> bool {
        if self.worker == boot_id()
            && (self.status == Status::Prepared || jobs().lock().contains(&self.id))
        {
            return false;
        }
        self.status = match self.status {
            Status::Queued if self.replay => Status::Unknown,
            Status::Sending => Status::Unknown,
            Status::Prepared | Status::Queued => Status::Cancelled,
            _ => return false,
        };
        true
    }

    fn response(&self, account: &Account) -> Value {
        json!({"requestId": self.id, "status": self.status, "credit": self.credit,
            "displayName": account.display_name, "workspace": account.workspace,
            "windows": account.observed.windows, "changes":self.changes})
    }
}

struct Ledger(Connection);

impl Ledger {
    fn open(directory: &Path) -> Result<Self, String> {
        let connection = Connection::open(directory.join("chatgpt-reset-receipts.sqlite3"))
            .map_err(|_| DATABASE_ERROR)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(|_| DATABASE_ERROR)?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS redemption (
                id TEXT PRIMARY KEY, user TEXT NOT NULL, account TEXT NOT NULL,
                created_at INTEGER NOT NULL, active INTEGER NOT NULL, redeemed INTEGER NOT NULL,
                credit TEXT NOT NULL,
                admitted INTEGER NOT NULL, receipt TEXT NOT NULL
            );
            CREATE UNIQUE INDEX IF NOT EXISTS redemption_active ON redemption (user,account) WHERE active = 1;
            CREATE INDEX IF NOT EXISTS redemption_history ON redemption (user,account,admitted DESC);"
        ).map_err(|_| DATABASE_ERROR)?;
        Ok(Self(connection))
    }

    fn run<T>(
        &mut self,
        fun: impl FnOnce(&Transaction<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| DATABASE_ERROR)?;
        let result = fun(&tx)?;
        tx.commit().map_err(|_| DATABASE_ERROR)?;
        Ok(result)
    }
}

fn get(tx: &Transaction<'_>, owner: &Owner, id: &str) -> Result<Option<Receipt>, String> {
    let serialized: Option<String> = tx
        .query_row(
            "SELECT receipt FROM redemption WHERE user=?1 AND account=?2 AND id=?3",
            params![owner.user, owner.account, id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| DATABASE_ERROR)?;
    deserialize_receipt(serialized)
}

fn deserialize_receipt(value: Option<String>) -> Result<Option<Receipt>, String> {
    value
        .map(|raw| serde_json::from_str(&raw).map_err(|_| DATABASE_ERROR.into()))
        .transpose()
}

fn latest(tx: &Transaction<'_>, owner: &Owner) -> Result<Option<Receipt>, String> {
    let serialized: Option<String> = tx
        .query_row(
            "SELECT receipt FROM redemption WHERE user=?1 AND account=?2 AND admitted>0
         ORDER BY admitted DESC LIMIT 1",
            params![owner.user, owner.account],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| DATABASE_ERROR)?;
    deserialize_receipt(serialized)
}

fn save(tx: &Transaction<'_>, row: &Receipt) -> Result<(), String> {
    let raw = serde_json::to_string(row).map_err(|_| DATABASE_ERROR)?;
    tx.execute(
        "INSERT INTO redemption (id,user,account,created_at,active,redeemed,credit,admitted,receipt)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
         ON CONFLICT(id) DO UPDATE SET active=excluded.active, redeemed=excluded.redeemed,
         admitted=excluded.admitted, receipt=excluded.receipt",
        params![row.id, row.owner.user, row.owner.account, row.created_at, row.status.active(),
            row.status == Status::Redeemed, row.credit.id, row.admission, raw],
    ).map_err(|_| DATABASE_ERROR)?;
    Ok(())
}

fn current(tx: &Transaction<'_>, owner: &Owner) -> Result<Option<Receipt>, String> {
    let Some(mut row) = latest(tx, owner)? else {
        return Ok(None);
    };
    if row.recover() {
        save(tx, &row)?;
    }
    Ok(Some(row))
}

fn already_used(tx: &Transaction<'_>, owner: &Owner, credit: &str) -> Result<bool, String> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM redemption WHERE user=?1 AND account=?2 AND credit=?3 AND redeemed=1)",
        params![owner.user, owner.account, credit], |row| row.get(0),
    ).map_err(|_| DATABASE_ERROR.into())
}

struct Service {
    directory: PathBuf,
    account: Account,
    caller: Caller,
}

impl Service {
    fn prepare(&self, id: &str, revision: &str, now: i64) -> Result<Receipt, String> {
        if !self.account.can_redeem() {
            return Err(chatgpt_native::RESET_UNAVAILABLE.into());
        }
        if self.account.revision != revision {
            return Err(INVALID_CONFIRMATION.into());
        }
        let card = self
            .account
            .wallet
            .as_ref()
            .and_then(|wallet| wallet.selectable(id, now))
            .ok_or(INVALID_CONFIRMATION)?
            .clone();
        Ledger::open(&self.directory)?.run(|tx| {
            let previous = current(tx, &self.account.owner)?;
            if previous.as_ref().is_some_and(|old| old.status.active()) {
                return Err(BUSY.into());
            }
            if already_used(tx, &self.account.owner, id)? {
                return Err(INVALID_CONFIRMATION.into());
            }
            tx.execute(
                "DELETE FROM redemption WHERE admitted=0 AND created_at<?1",
                [now - DRAFT_LIFETIME_MS],
            )
            .map_err(|_| DATABASE_ERROR)?;
            let row = Receipt {
                id: new_id(),
                owner: self.account.owner.clone(),
                pairing: self.caller.pairing.clone(),
                prepared_on_phone: self.caller.phone.is_some(),
                login: self.account.login.clone(),
                revision: self.account.revision.clone(),
                admission: 0,
                prepared_after: previous.map_or(0, |old| old.admission),
                created_at: now,
                credit: card,
                status: Status::Prepared,
                worker: boot_id().into(),
                replay: false,
                baseline: None,
                changes: Vec::new(),
            };
            save(tx, &row)?;
            Ok(row)
        })
    }

    fn lookup(&self, tx: &Transaction<'_>, id: &str) -> Result<Receipt, String> {
        let mut row = get(tx, &self.account.owner, id)?
            .filter(|r| r.visible_to(&self.caller))
            .ok_or(INVALID_CONFIRMATION)?;
        if row.recover() {
            save(tx, &row)?;
        }
        Ok(row)
    }

    fn admit(&self, id: &str, replay: bool) -> Result<(Receipt, Option<Job>), String> {
        let now = now_ms();
        Ledger::open(&self.directory)?.run(|tx| {
            let mut row = self.lookup(tx, id)?;
            if !replay && !row.same_confirmation(&self.caller) {
                return Err(INVALID_CONFIRMATION.into());
            }
            let expected = if replay {
                Status::Unknown
            } else {
                Status::Prepared
            };
            if row.status != expected {
                return Ok((row, None));
            }
            if !self.account.can_redeem() {
                return Err(chatgpt_native::RESET_UNAVAILABLE.into());
            }
            if !replay {
                if row.login != self.account.login
                    || row.revision != self.account.revision
                    || now.saturating_sub(row.created_at) > DRAFT_LIFETIME_MS
                    || self
                        .account
                        .wallet
                        .as_ref()
                        .and_then(|wallet| wallet.selectable(&row.credit.id, now))
                        .is_none()
                {
                    row.status = Status::Cancelled;
                    save(tx, &row)?;
                    return Ok((row, None));
                }
                let previous = current(tx, &self.account.owner)?;
                let latest = previous.as_ref().map_or(0, |p| p.admission);
                if previous.as_ref().is_some_and(|p| p.status.active())
                    || latest != row.prepared_after
                {
                    row.status = Status::Cancelled;
                    save(tx, &row)?;
                    return Ok((row, None));
                }
                if already_used(tx, &row.owner, &row.credit.id)? {
                    return Err(INVALID_CONFIRMATION.into());
                }
                row.admission = latest + 1;
            }
            let job = Job::reserve(id).ok_or(BUSY)?;
            row.status = Status::Queued;
            row.worker = boot_id().into();
            row.replay = replay;
            save(tx, &row)?;
            Ok((row, Some(job)))
        })
    }

    fn cancel(&self, id: &str) -> Result<Receipt, String> {
        Ledger::open(&self.directory)?.run(|tx| {
            let mut row = self.lookup(tx, id)?;
            if row.status == Status::Prepared && row.same_confirmation(&self.caller) {
                row.status = Status::Cancelled;
                save(tx, &row)?;
            }
            Ok(row)
        })
    }

    fn status(&self, id: Option<&str>) -> Result<Value, String> {
        Ledger::open(&self.directory)?.run(|tx| {
            let previous = current(tx, &self.account.owner)?;
            let blocked = previous.as_ref().is_some_and(|r| r.status.active());
            let row = match id {
                Some(id) => Some(self.lookup(tx, id)?),
                None => previous.filter(|r| r.visible_to(&self.caller)),
            };
            let used = {
                let mut statement = tx.prepare("SELECT credit FROM redemption WHERE user=?1 AND account=?2 AND redeemed=1")
                    .map_err(|_| DATABASE_ERROR)?;
                let rows = statement.query_map(params![self.account.owner.user, self.account.owner.account],
                    |r| r.get::<_, String>(0)).map_err(|_| DATABASE_ERROR)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(|_| DATABASE_ERROR)?
            };
            Ok(json!({"receipt":row.map(|r|r.response(&self.account)), "blocked":blocked, "usedCreditIds":used}))
        })
    }

    fn submit(self, id: &str, replay: bool) -> Result<Value, String> {
        let (row, job) = self.admit(id, replay)?;
        let response = row.response(&self.account);
        if let Some(job) = job {
            let directory = self.directory.clone();
            let owner = row.owner.clone();
            let id = row.id.clone();
            if std::thread::Builder::new()
                .name("chatgpt-reset-credit".into())
                .spawn(move || {
                    let _job = job;
                    self.run(row);
                })
                .is_err()
            {
                let _ = change(&directory, &owner, &id, Status::Queued, |r| {
                    r.status = if replay {
                        Status::Unknown
                    } else {
                        Status::Unavailable
                    };
                });
                return Err(DATABASE_ERROR.into());
            }
        }
        Ok(response)
    }

    fn run(self, row: Receipt) {
        match self.send(&row) {
            Ok(outcome) => {
                let status = match outcome {
                    ConsumeResult::Redeemed => Status::Redeemed,
                    ConsumeResult::NoCredit => Status::NoCredit,
                    ConsumeResult::NothingToReset => Status::NothingToReset,
                    ConsumeResult::Unsupported if !row.replay => Status::Unavailable,
                    ConsumeResult::Unsupported | ConsumeResult::Unknown => Status::Unknown,
                };
                if change(&self.directory, &row.owner, &row.id, Status::Sending, |r| {
                    r.status = status
                })
                .is_err()
                {
                    let _ = change(&self.directory, &row.owner, &row.id, Status::Sending, |r| {
                        r.status = Status::Unknown
                    });
                    return;
                }
                crate::bridge::request_state_push();
                if status == Status::Redeemed {
                    sync_usage(&self.directory, &row.owner, &row.id, true);
                } else if matches!(status, Status::NothingToReset | Status::NoCredit) {
                    chatgpt::refresh_now();
                }
            }
            Err(_) => {
                let status = if row.replay {
                    Status::Unknown
                } else {
                    Status::Cancelled
                };
                let _ = change(&self.directory, &row.owner, &row.id, Status::Queued, |r| {
                    r.status = status
                });
                crate::bridge::request_state_push();
            }
        }
    }

    fn send(&self, row: &Receipt) -> Result<ConsumeResult, String> {
        let stamp = self
            .account
            .stamp
            .as_ref()
            .filter(|stamp| stamp.still_current())
            .ok_or(INVALID_CONFIRMATION)?;
        let mut reader = PinnedReader::start(stamp)?;
        let usage = reader.usage()?;
        if Owner::read(&usage).as_ref() != Some(&row.owner) {
            return Err(INVALID_CONFIRMATION.into());
        }
        if !row.replay
            && Wallet::read(&usage["reset_credits"])
                .and_then(|wallet| wallet.selectable(&row.credit.id, now_ms()).cloned())
                .as_ref()
                != Some(&row.credit)
        {
            return Err(INVALID_CONFIRMATION.into());
        }
        let binding = || -> Result<(), String> {
            let current = chatgpt::reset_account().ok_or(INVALID_CONFIRMATION)?;
            if current.owner != row.owner
                || current.login != self.account.login
                || !stamp.still_current()
            {
                return Err(INVALID_CONFIRMATION.into());
            }
            let observation = Observation::read(&usage, now_ms());
            change(&self.directory, &row.owner, &row.id, Status::Queued, |r| {
                if r.baseline.is_none() {
                    r.baseline = Some(observation);
                }
                r.status = Status::Sending;
            })
        };
        let mut dispatch = || -> Result<bool, String> {
            binding()?;
            // The receipt is already durable. Partial pipe writes are uncertain.
            Ok(reader.begin(&row.credit.id, &row.id).is_ok())
        };
        let sent = match self.caller.phone.as_ref() {
            Some(phone) => phone.with_reset_pairing(
                self.caller.pairing.as_ref().ok_or(INVALID_CONFIRMATION)?,
                self.caller.relay_generation,
                dispatch,
            )?,
            None => dispatch()?,
        };
        Ok(if sent {
            reader.outcome()
        } else {
            ConsumeResult::Unknown
        })
    }
}

fn change(
    directory: &Path,
    owner: &Owner,
    id: &str,
    from: Status,
    edit: impl FnOnce(&mut Receipt),
) -> Result<(), String> {
    Ledger::open(directory)?.run(|tx| {
        let mut row = get(tx, owner, id)?
            .filter(|r| r.status == from)
            .ok_or(INVALID_CONFIRMATION)?;
        edit(&mut row);
        save(tx, &row)
    })
}

fn sync_usage(directory: &Path, owner: &Owner, id: &str, backoff: bool) {
    let delays: &[u64] = if backoff { &[0, 2, 5] } else { &[0] };
    for &delay in delays {
        if delay > 0 {
            std::thread::sleep(Duration::from_secs(delay));
        }
        chatgpt::refresh_now();
        let Some(account) = chatgpt::reset_account().filter(|a| &a.owner == owner) else {
            return;
        };
        let result = Ledger::open(directory).and_then(|mut ledger| {
            ledger.run(|tx| {
                let Some(mut row) = get(tx, owner, id)?.filter(|r| r.status == Status::Redeemed)
                else {
                    return Ok(false);
                };
                if !row.changes.is_empty() {
                    return Ok(true);
                }
                let Some(before) = row.baseline.as_ref() else {
                    return Ok(false);
                };
                let changes = improvements(before, &account.observed);
                if changes.is_empty() {
                    return Ok(false);
                }
                row.changes = changes;
                save(tx, &row)?;
                Ok(true)
            })
        });
        if result == Ok(true) {
            crate::bridge::request_state_push();
            break;
        }
    }
}

pub(crate) fn request(
    directory: PathBuf,
    caller: Caller,
    action: Request,
) -> Result<Value, String> {
    let account = chatgpt::reset_account();
    if let Request::Refresh { request_id } = action {
        let target = match request_id {
            Some(id) => {
                let account = account.ok_or(INVALID_CONFIRMATION)?;
                let service = Service {
                    directory: directory.clone(),
                    account,
                    caller,
                };
                let row = Ledger::open(&directory)?.run(|tx| service.lookup(tx, &id))?;
                Some((row.owner, id))
            }
            None => None,
        };
        std::thread::Builder::new()
            .name("chatgpt-reset-usage".into())
            .spawn(move || {
                if let Some((owner, id)) = target {
                    sync_usage(&directory, &owner, &id, false);
                } else {
                    chatgpt::refresh_now();
                }
            })
            .map_err(|_| DATABASE_ERROR)?;
        return Ok(json!({"refreshing":true}));
    }
    let Some(account) = account else {
        return if matches!(action, Request::Status { request_id: None }) {
            Ok(json!({"receipt":null,"blocked":false,"usedCreditIds":[]}))
        } else {
            Err(INVALID_CONFIRMATION.into())
        };
    };
    let service = Service {
        directory,
        account,
        caller,
    };
    match action {
        Request::Prepare {
            credit_id,
            revision,
        } => Ok(service
            .prepare(&credit_id, &revision, now_ms())?
            .response(&service.account)),
        Request::Confirm { request_id } => service.submit(&request_id, false),
        Request::Retry { request_id } => service.submit(&request_id, true),
        Request::Cancel { request_id } => {
            Ok(service.cancel(&request_id)?.response(&service.account))
        }
        Request::Status { request_id } => service.status(request_id.as_deref()),
        Request::Refresh { .. } => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("linger-card-ledger-{}", new_id()));
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("auth.json"), b"fixture metadata only").unwrap();
            Self(path)
        }

        fn service(&self, user: &str, account_id: &str, phone: bool) -> Service {
            let value = json!({"user_id":user,"account_id":account_id,"email":"fixture@example.invalid",
            "workspace_name":"fixture","limit_id":"codex","rate_limit":{
                "primary_window":{"used_percent":92,"limit_window_seconds":604800,"reset_at":99}
            }});
            let wallet = Wallet::read(&json!({"availableCount":2,"credits":[
                {"id":"a1","title":"Full reset","status":"available","resetType":"codexRateLimits"},
                {"id":"a2","title":"Full reset","status":"available","resetType":"codexRateLimits"}
            ]}));
            let mut account = Account::read(
                &value,
                Some(AuthStamp::read(&self.0).unwrap()),
                wallet,
                now_ms(),
            )
            .unwrap();
            account.assign_revision(None);
            Service {
                directory: self.0.clone(),
                account,
                caller: Caller {
                    pairing: Some(Pairing {
                        subject: "phone-user".into(),
                        workspace: "phone-work".into(),
                        generation: 1,
                        device_generation: 1,
                    }),
                    phone: phone.then(MobileState::default),
                    relay_generation: None,
                },
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let (Ok(parent), Ok(path)) =
                (std::env::temp_dir().canonicalize(), self.0.canonicalize())
            {
                if path.parent() == Some(parent.as_path())
                    && self
                        .0
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("linger-card-ledger-")
                {
                    let _ = std::fs::remove_dir_all(path);
                }
            }
        }
    }

    #[test]
    fn windows_witness_uses_a_fresh_matching_bucket_and_never_card_count() {
        let fixture = Fixture::new();
        let service = fixture.service("a", "workspace", false);
        let old = service.account.observed;
        let mut next = old.clone();
        next.at += 1000;
        next.windows[0].resets_at = Some(101);
        assert!(improvements(&old, &next).is_empty());
        next.windows[0].used_percent = 3.0;
        next.windows[0].limit_id = "other".into();
        assert!(improvements(&old, &next).is_empty());
        next.windows[0].limit_id = "codex".into();
        assert_eq!(improvements(&old, &next)[0].after_remaining, 97.0);
        next.at = old.at;
        assert!(improvements(&old, &next).is_empty());
    }

    #[test]
    fn choosing_requires_complete_id_and_rejects_expired_or_duplicate_cards() {
        let fixture = Fixture::new();
        let mut service = fixture.service("a", "workspace", false);
        let revision = service.account.revision.clone();
        assert!(service.prepare("", &revision, now_ms()).is_err());
        assert!(service.prepare("a2", "not-visible", now_ms()).is_err());
        let draft = service.prepare("a2", &revision, now_ms()).unwrap();
        assert_eq!(service.cancel(&draft.id).unwrap().status, Status::Cancelled);
        assert!(service.admit(&draft.id, false).unwrap().1.is_none());
        let wallet = service.account.wallet.as_mut().unwrap();
        let cards = wallet.credits.as_mut().unwrap();
        cards[1].expires_at = Some(now_ms() / 1000);
        assert!(wallet.selectable("a2", now_ms()).is_none());
        wallet.credits.as_mut().unwrap()[1].id = "a1".into();
        assert!(wallet.selectable("a1", now_ms()).is_none());
        wallet.credits = None;
        assert!(wallet.selectable("a1", now_ms()).is_none());
    }

    #[test]
    fn atomic_admission_rejects_competing_drafts_even_after_first_completes() {
        let fixture = Fixture::new();
        let desktop = fixture.service("a", "workspace", false);
        let mut phone = fixture.service("a", "workspace", true);
        phone.account = desktop.account.clone();
        let a = desktop
            .prepare("a2", &desktop.account.revision, now_ms())
            .unwrap();
        let b = phone
            .prepare("a1", &phone.account.revision, now_ms())
            .unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                barrier.wait();
                desktop.admit(&a.id, false)
            });
            let second = scope.spawn(|| {
                barrier.wait();
                phone.admit(&b.id, false)
            });
            let result = [first.join().unwrap().ok(), second.join().unwrap().ok()];
            let (winner, _job) = result
                .into_iter()
                .flatten()
                .find(|(_, job)| job.is_some())
                .unwrap();
            assert!(desktop.admit(&a.id, false).unwrap().1.is_none());
            assert!(phone.admit(&b.id, false).unwrap().1.is_none());
            change(
                &fixture.0,
                &winner.owner,
                &winner.id,
                Status::Queued,
                |row| row.status = Status::Redeemed,
            )
            .unwrap();
            assert!(desktop
                .prepare(&winner.credit.id, &desktop.account.revision, now_ms())
                .is_err());
            let unused = if winner.credit.id == "a2" { "a1" } else { "a2" };
            drop(
                desktop
                    .prepare(unused, &desktop.account.revision, now_ms())
                    .unwrap(),
            );
            let loser = if winner.id == a.id {
                phone.admit(&b.id, false)
            } else {
                desktop.admit(&a.id, false)
            };
            assert_eq!(loser.unwrap().0.status, Status::Cancelled);
        });
    }

    #[test]
    fn retry_recovers_same_card_without_inventory_and_respects_user_workspace_and_pairing() {
        let fixture = Fixture::new();
        let mut service = fixture.service("a", "workspace", true);
        let row = service
            .prepare("a2", &service.account.revision, now_ms())
            .unwrap();
        let mut new_pairing = service.caller.clone();
        new_pairing.pairing.as_mut().unwrap().device_generation += 1;
        let replaced_phone = Service {
            directory: fixture.0.clone(),
            account: service.account.clone(),
            caller: new_pairing,
        };
        assert!(replaced_phone.admit(&row.id, false).is_err());
        let (_, job) = service.admit(&row.id, false).unwrap();
        assert!(job.is_some());
        change(&fixture.0, &row.owner, &row.id, Status::Queued, |receipt| {
            receipt.status = Status::Sending
        })
        .unwrap();
        drop(job);
        assert_eq!(
            service.status(Some(&row.id)).unwrap()["receipt"]["status"],
            "unknown"
        );
        assert!(fixture
            .service("b", "workspace", true)
            .status(Some(&row.id))
            .is_err());
        assert!(fixture
            .service("a", "different-workspace", true)
            .admit(&row.id, true)
            .is_err());
        service.account.wallet = None;
        let (replay, job) = service.admit(&row.id, true).unwrap();
        assert!(job.is_some());
        assert_eq!((replay.id, replay.credit.id), (row.id, "a2".into()));
    }
}
