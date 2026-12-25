//! Evidence required to rejoin a writer or continue from a settled quota failure.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs::File, io::{BufRead, BufReader, Read}};

pub(super) const ENDPOINT_MISSING: &str = "[native_owner_endpoint_missing] ";

pub(super) fn unsettled(extra:&serde_json::Map<String,Value>)->bool {
    extra.get("chatgptNativeReceipt").is_some_and(|r|
        !matches!(r["status"].as_str(),Some("accepted"|"completed"|"failed"|"interrupted"|"rejected")))
    || extra.get("chatgptNativeDeliveries").is_some_and(|ledger|
        ledger.as_object().map_or(true,|entries|entries.values().any(|v|v["status"]!="accepted")))
}

pub(super) fn resume_conflict(method:&str,thread:&str,rejected:bool,error:&str)->bool {
    rejected && method=="thread/resume" && !thread.is_empty()
        && error==format!("thread {thread} already has an active writer")
}

pub(super) fn quota_failure(error: &Value) -> bool {
    matches!(error["codexErrorInfo"].as_str(), Some("usageLimitExceeded" | "UsageLimitExceeded"))
}

pub(super) fn quota_receipt(extra: &serde_json::Map<String, Value>) -> Option<&Value> {
    let receipt = extra.get("chatgptNativeReceipt")?;
    (extra.get("chatgptNativeConnection").is_some_and(|kind| kind == "owned")
        && !extra.contains_key("chatgptAutonomyPermissions")
        && receipt["status"] == "failed"
        && receipt["localStopped"] != true
        && receipt["ownerKind"].is_null()
        && receipt["workflowDispatchId"].is_null()
        && !receipt["deliveryId"].as_str().is_some_and(|id| id.starts_with("autonomy:"))
        && receipt["turnId"].as_str().is_some_and(|id| !id.is_empty())
        && quota_failure(&receipt["error"])
        && !unsettled(extra))
        .then_some(receipt)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Account {
    user_digest: String,
    workspace_digest: Option<String>,
}

impl Account {
    fn from_ids(user_id: &Value, workspace_id: &Value) -> Option<Self> {
        let digest = |value: &Value| value.as_str().filter(|id| !id.trim().is_empty())
            .map(|id| format!("{:x}", Sha256::digest(id.as_bytes())));
        Some(Self { user_digest: digest(user_id)?, workspace_digest: digest(workspace_id) })
    }

    pub(super) fn from_identity(identity: &Value) -> Option<Self> {
        let account = Self::from_ids(&identity["userId"], &identity["accountId"])?;
        account.workspace_digest.as_ref()?;
        Some(account)
    }

    /// Recovery requires both the exact original user and workspace. A
    /// missing workspace is unknown, not a match.
    pub(super) fn matches_identity(&self, identity: &Value) -> bool {
        let Some(current) = Self::from_identity(identity) else { return false; };
        self.user_digest == current.user_digest
            && self.workspace_digest.is_some()
            && self.workspace_digest == current.workspace_digest
    }

    pub(super) fn from_login(login: &Value) -> Option<Self> {
        if login["account"]["type"] != "chatgpt" { return None; }
        Self::from_ids(&login["userId"], &login["workspaceRouting"]["chatgptAccountId"])
    }

    pub(super) fn differs_from(&self, previous: &Self) -> bool {
        !previous.user_digest.is_empty() && (self.user_digest != previous.user_digest
            || self.workspace_digest.as_ref().zip(previous.workspace_digest.as_ref())
                .is_some_and(|(current, old)| current != old))
    }
}

pub(super) fn previous_account(receipt: &Value, source: &Value) -> Option<Account> {
    if let Some(account) = receipt.get("quotaAccount") {
        return serde_json::from_value(account.clone()).ok();
    }
    // Earlier releases omitted the last account. The SDK's exact local
    // rollout records the original creator without exposing credentials.
    let file = File::open(source["path"].as_str()?).ok()?;
    let mut line = Vec::new();
    BufReader::new(file).take(256 * 1024).read_until(b'\n', &mut line).ok()?;
    if line.last() != Some(&b'\n') { return None; }
    let record: Value = serde_json::from_slice(&line).ok()?;
    let meta = &record["payload"];
    if record["type"] != "session_meta" || meta["id"] != source["id"] { return None; }
    Account::from_ids(&meta["creator_user_id"], &meta["creator_account_id"])
}

pub(super) fn fork_matches(response: &Value, source: &str) -> bool {
    let thread = &response["thread"];
    thread["id"].as_str().is_some_and(|id| !id.is_empty() && id != source)
        && thread["forkedFromId"] == source
        && thread["ephemeral"] == false
        && thread["status"]["type"] == "idle"
}

