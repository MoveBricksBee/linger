//! Backend-owned credentials. Settings is a projection, never an import after
//! the vault exists. A staged projection is not an activation commit.
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex, MutexGuard,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::{now_ms, Store};

const FILE: &str = "account-vault.bin";
fn public_relay_origin()->String{crate::mobile::relay::PUBLIC_RELAY_URL.into()}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    pub user_id: Option<String>,
    pub email: String,
    pub label: String,
    pub credential: String,
    pub status: String,
    pub last_used_at: i64,
    pub last_validated_at: Option<i64>,
}

impl Account {
    pub fn metadata(&self, active: bool) -> Value {
        json!({"id":self.id,"userId":self.user_id,"email":self.email,
            "label":self.label,"status":self.status,"active":active,
            "lastUsedAt":self.last_used_at,"lastValidatedAt":self.last_validated_at})
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    pub credential: String,
    pub generation: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    pub operation_id: String,
    pub source_revision: u64,
    pub target_account_id: Option<String>,
    pub next_direct_pairing: Pairing,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteIntent {
    pub operation_id: String,
    pub kind: String,
    pub account_id: Option<String>,
    pub email: String,
    #[serde(default)]
    pub result_account: Option<Account>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultData {
    #[serde(default="public_relay_origin")]
    pub relay_origin:String,
    pub schema_version: u32,
    pub revision: u64,
    pub active_account_id: Option<String>,
    pub committed_operation_id: Option<String>,
    pub direct_pairing: Pairing,
    pub workspace_id: String,
    pub pending_activation: Option<Pending>,
    pub remote_intent: Option<RemoteIntent>,
    pub accounts: Vec<Account>,
}

impl VaultData {
    pub fn active(&self) -> Option<&Account> {
        self.active_account_id
            .as_ref()
            .and_then(|id| self.accounts.iter().find(|a| &a.id == id))
    }
    pub fn projection(&self) -> (String, String, String) {
        let (email, token) = self
            .active()
            .map(|a| (a.email.clone(), a.credential.clone()))
            .unwrap_or_default();
        (email, token, self.direct_pairing.credential.clone())
    }
    pub fn metadata(&self, ready: bool) -> Value {
        let mut rows = self.accounts.iter().collect::<Vec<_>>();
        rows.sort_by_key(|a| {
            (
                self.active_account_id.as_deref() != Some(a.id.as_str()),
                std::cmp::Reverse(a.last_used_at),
            )
        });
        json!({"ok":true,"revision":self.revision,"activeAccountId":self.active_account_id,"relayOrigin":self.relay_origin,
            "recoveryRequired":!ready || self.remote_intent.is_some(),"accounts":rows.into_iter().map(|a| a.metadata(self.active_account_id.as_deref()==Some(a.id.as_str()))).collect::<Vec<_>>()})
    }
    fn validate(&self) -> Result<(), String> {
        if !matches!(self.schema_version,1|2)
            || (self.schema_version==1&&self.relay_origin!=public_relay_origin())
            || crate::mobile::relay::normalize_origin(&self.relay_origin).as_deref()!=Ok(self.relay_origin.as_str())
            || self.workspace_id.is_empty()
            || self.direct_pairing.credential.is_empty()
        {
            return Err("vault_schema_invalid".into());
        }
        let mut ids = std::collections::HashSet::new();
        let mut users = std::collections::HashSet::new();
        for a in &self.accounts {
            if a.id.is_empty()
                || !ids.insert(&a.id)
                || a.user_id.as_ref().is_some_and(|u| !users.insert(u))
            {
                return Err("vault_identity_duplicate".into());
            }
        }
        if self.active_account_id.is_some() && self.active().is_none() {
            return Err("vault_active_missing".into());
        }
        Ok(())
    }
}

fn migration(settings: crate::store::Settings) -> Result<VaultData, String> {
    if settings
        .extra
        .get("accountVaultSchema")
        .and_then(Value::as_u64)
        == Some(1)
    {
        return Err("vault_missing_after_migration".into());
    }
    let mut accounts = Vec::new();
    let active = if settings.mobile_account_session.is_empty() {
        None
    } else {
        let id = crate::mobile::generate_token()?;
        accounts.push(Account {
            id: id.clone(),
            user_id: None,
            email: settings.mobile_account_email.trim().to_lowercase(),
            label: String::new(),
            credential: settings.mobile_account_session,
            status: "saved".into(),
            last_used_at: now_ms(),
            last_validated_at: None,
        });
        Some(id)
    };
    let data = VaultData {
        relay_origin:public_relay_origin(),
        schema_version: 1,
        revision: 1,
        active_account_id: active,
        committed_operation_id: None,
        direct_pairing: Pairing {
            credential: if settings.mobile_sync_token.is_empty() {
                crate::mobile::generate_token()?
            } else {
                settings.mobile_sync_token
            },
            generation: 1,
        },
        workspace_id: crate::mobile::generate_token()?,
        pending_activation: None,
        remote_intent: None,
        accounts,
    };
    Ok(data)
}

trait Protection: Send + Sync {
    fn seal(&self, bytes: &[u8]) -> Result<Vec<u8>, String>;
    fn open(&self, bytes: &[u8]) -> Result<Vec<u8>, String>;
}

pub struct AccountVault {
    path: PathBuf,
    protection: Mutex<Result<Box<dyn Protection>, String>>,
    data: Mutex<Option<VaultData>>,
    operations: Mutex<()>,
    ready: AtomicBool,
}

impl AccountVault {
    pub fn open(store: &Store) -> Self {
        let path = store.dir().join(FILE);
        let protection = startup_protection(store.dir(), path.exists());
        let vault = Self {
            path,
            protection: Mutex::new(protection),
            data: Mutex::new(None),
            operations: Mutex::new(()),
            ready: AtomicBool::new(false),
        };
        store.manage_account_projection();
        store.account_transition(true);
        let result: Result<(), String> = (|| {
            let data = if vault.path.exists() {
                vault.read_disk()?
            } else {
                let data = migration(store.read(|d| d.settings.clone()))?;
                vault.write_disk(&data)?;
                data
            };
            *vault.data.lock().map_err(|_| "vault_lock")? = Some(data);
            vault.recover(store)
        })();
        if result.is_err() {
            // Do not leak an unrecovered Settings identity to startup consumers.
            let _ = store.publish_account_projection("", "", "");
            eprintln!("[account] recovery required; authenticated consumers remain stopped");
        }
        vault
    }

    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }
    pub fn suspend(&self, store: &Store) {
        self.ready.store(false, Ordering::SeqCst);
        store.account_transition(true);
    }
    pub fn resolve_remote(
        &self,
        store: &Store,
        check: impl Fn(&str) -> Result<bool, String>,
    ) -> Result<(), String> {
        self.resolve_remote_at(store,|_origin,token|check(token))
    }
    pub fn resolve_remote_at(
        &self,store:&Store,check:impl Fn(&str,&str)->Result<bool,String>,
    )->Result<(),String>{
        // Only the explicit account recovery action may ask for Keychain access.
        if self.protection.lock().map_err(|_| "credential_protection_lock")?.is_err() {
            let protection = system_protection(store.dir(), self.path.exists())?;
            *self.protection.lock().map_err(|_| "credential_protection_lock")? = Ok(protection);
        }
        if !self.path.exists() {
            return self.recover(store);
        }
        let mut data = self.read_disk()?;
        if let Some(intent) = data.remote_intent.clone() {
            if let Some(mut result) = intent.result_account.clone() {
                let valid = check(&data.relay_origin,&result.credential)?;
                if !valid {
                    result.credential.clear();
                    result.status = "reauth_required".into();
                }
                let was_active =
                    data.active_account_id == intent.account_id && intent.account_id.is_some();
                let result_id = result.id.clone();
                if let Some(row) = data.accounts.iter_mut().find(|row| row.id == result_id) {
                    *row = result;
                } else {
                    data.accounts.push(result);
                }
                if was_active {
                    data.active_account_id = if valid { Some(result_id) } else { None };
                    data.direct_pairing = Pairing {
                        credential: crate::mobile::generate_token()?,
                        generation: data
                            .direct_pairing
                            .generation
                            .checked_add(1)
                            .ok_or("pairing_generation_exhausted")?,
                    };
                }
                data.remote_intent = None;
                data.pending_activation = None;
                data.revision += 1;
                self.write_disk(&data)?;
                *self.data.lock().map_err(|_| "vault_lock")? = Some(data);
                return self.recover(store);
            }
            let local_forget = intent.kind == "remove" || intent.kind == "logout";
            let mut invalid = local_forget;
            if let Some(account) = data
                .accounts
                .iter_mut()
                .find(|a| Some(&a.id) == intent.account_id.as_ref())
            {
                if !local_forget && !account.credential.is_empty() {
                    invalid = !check(&data.relay_origin,&account.credential)?;
                }
                if invalid {
                    account.credential.clear();
                    account.status = "reauth_required".into();
                }
            }
            if invalid && intent.account_id.is_some() && data.active_account_id == intent.account_id
            {
                data.active_account_id = None;
                data.direct_pairing = Pairing {
                    credential: crate::mobile::generate_token()?,
                    generation: data
                        .direct_pairing
                        .generation
                        .checked_add(1)
                        .ok_or("pairing_generation_exhausted")?,
                };
            }
            if intent.kind == "remove" {
                data.accounts
                    .retain(|a| Some(&a.id) != intent.account_id.as_ref());
            }
            data.remote_intent = None;
            data.pending_activation = None;
            data.revision += 1;
            self.write_disk(&data)?;
            *self.data.lock().map_err(|_| "vault_lock")? = Some(data);
        }
        self.recover(store)
    }

    pub fn operation(&self) -> Result<MutexGuard<'_, ()>, String> {
        self.operations
            .lock()
            .map_err(|_| "account_operation_lock".into())
    }
    pub fn try_operation(&self) -> Result<MutexGuard<'_, ()>, String> {
        self.operations
            .try_lock()
            .map_err(|_| "account_operation_busy: 账号操作正在进行，请稍后保存设置".into())
    }
    pub fn snapshot(&self) -> Result<VaultData, String> {
        self.data
            .lock()
            .map_err(|_| "vault_lock")?
            .clone()
            .ok_or_else(|| "recovery_required: 凭据仓库暂不可用".into())
    }
    pub fn metadata(&self) -> Value {
        match self.snapshot() {
            Ok(d) => d.metadata(self.ready()),
            Err(_) => {
                let access_pending = self.protection.lock().is_ok_and(|protection| {
                    matches!(&*protection, Err(error) if error == KEYCHAIN_AUTHORIZATION_REQUIRED)
                });
                json!({"ok":true,"revision":0,"activeAccountId":null,"recoveryRequired":true,
                    "keychainAccessPending":access_pending,"accounts":[]})
            }
        }
    }
    /// The caller holds the operation lock and pauses all authenticated
    /// consumers. Provider archives remain encrypted with the same OS key.
    pub fn select_relay(&self,store:&Store,origin:&str,operation:&str,expected:u64)->Result<(),String>{
        use sha2::{Digest,Sha256};
        let origin=crate::mobile::relay::normalize_origin(origin)?;
        if operation.is_empty()||operation.len()>256||operation.chars().any(char::is_control){return Err("invalid_relay_operation".into());}
        if !self.ready(){return Err("recovery_required".into());}
        let old=self.snapshot()?;
        if old.committed_operation_id.as_deref()==Some(operation){return if old.relay_origin==origin{Ok(())}else{Err("relay_operation_conflict".into())};}
        if old.relay_origin==origin{return Ok(());}
        if old.revision!=expected{return Err("account_revision_conflict".into());}
        if old.remote_intent.is_some()||old.pending_activation.is_some(){return Err("remote_result_unknown".into());}
        let directory=self.path.parent().ok_or("vault_parent")?.join("relay-vaults");
        fs::create_dir_all(&directory).map_err(|_|"relay_vault_directory_unavailable")?;
        let archive_path=|base:&str|directory.join(format!("{:x}.bin",Sha256::digest(base.as_bytes())));
        let sealed=self.protect(&serde_json::to_vec(&old).map_err(|_|"vault_encode_failed")?,true)?;
        durable_write(&archive_path(&old.relay_origin),&sealed)?;
        let path=archive_path(&origin);
        let mut target=match fs::read(&path){
            Ok(bytes)=>{let plain=self.protect(&bytes,false)?;let data:VaultData=serde_json::from_slice(&plain).map_err(|_|"relay_vault_decode_failed")?;data.validate()?;if data.relay_origin!=origin{return Err("relay_vault_origin_mismatch".into());}data},
            Err(error)if error.kind()==std::io::ErrorKind::NotFound=>migration(crate::store::Settings::default())?,
            Err(_)=>return Err("relay_vault_read_failed".into()),
        };
        target.schema_version=if origin==public_relay_origin(){1}else{2};target.relay_origin=origin.clone();
        target.revision=old.revision.max(target.revision).checked_add(1).ok_or("account_revision_exhausted")?;
        target.active_account_id=None;target.pending_activation=None;target.remote_intent=None;target.committed_operation_id=Some(operation.into());
        target.direct_pairing=Pairing{credential:crate::mobile::generate_token()?,generation:old.direct_pairing.generation.max(target.direct_pairing.generation).checked_add(1).ok_or("pairing_generation_exhausted")?};
        self.suspend(store);
        let written=self.write_disk(&target);
        let recovered=self.recover(store);
        recovered?;
        if self.snapshot()?.relay_origin==origin {return Ok(());}
        written?;Err("relay_selection_not_committed".into())
    }
    fn protect(&self, bytes: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
        let protection = self
            .protection
            .lock()
            .map_err(|_| "credential_protection_lock")?;
        let protector = protection.as_ref().map_err(Clone::clone)?;
        if encrypt {
            protector.seal(bytes)
        } else {
            protector.open(bytes)
        }
    }
    fn read_disk(&self) -> Result<VaultData, String> {
        let sealed = fs::read(&self.path).map_err(|_| "vault_read_failed")?;
        let plain = self.protect(&sealed, false)?;
        let data: VaultData = serde_json::from_slice(&plain).map_err(|_| "vault_decode_failed")?;
        data.validate()?;
        Ok(data)
    }
    fn write_disk(&self, data: &VaultData) -> Result<(), String> {
        data.validate()?;
        let bytes = serde_json::to_vec(data).map_err(|_| "vault_encode_failed")?;
        let sealed = self.protect(&bytes, true)?;
        durable_write(&self.path, &sealed)
    }
    /// Caller holds the account operation lock. Used for directory-only edits
    /// and for recording irreversible remote intent before issuing its request.
    pub fn save_directory(&self, data: VaultData) -> Result<(), String> {
        if !self.ready() {
            return Err("recovery_required".into());
        }
        let old = self.snapshot()?;
        if old.active_account_id != data.active_account_id || old.projection() != data.projection() || old.relay_origin!=data.relay_origin
        {
            return Err("activation_required".into());
        }
        if let Err(error) = self.write_disk(&data) {
            self.ready.store(false, Ordering::SeqCst);
            return Err(format!("recovery_required: {error}"));
        }
        *self.data.lock().map_err(|_| "vault_lock")? = Some(data);
        Ok(())
    }
    /// No running consumer may read the staged Settings projection. Caller
    /// freezes mobile and account sync before entering this function.
    pub fn activate(&self, store: &Store, mut target: VaultData) -> Result<(), String> {
        if !self.ready() {
            return Err("recovery_required".into());
        }
        let old = self.snapshot()?;
        if old.relay_origin != target.relay_origin {
            return Err("relay_selection_required".into());
        }
        self.ready.store(false, Ordering::SeqCst);
        store.account_transition(true);
        let operation_id = crate::mobile::generate_token()?;
        if old.active_account_id != target.active_account_id
            || old.projection().1 != target.projection().1
        {
            target.direct_pairing = Pairing {
                credential: crate::mobile::generate_token()?,
                generation: old
                    .direct_pairing
                    .generation
                    .checked_add(1)
                    .ok_or("pairing_generation_exhausted")?,
            };
        }
        let mut prepared = old.clone();
        prepared.pending_activation = Some(Pending {
            operation_id: operation_id.clone(),
            source_revision: old.revision,
            target_account_id: target.active_account_id.clone(),
            next_direct_pairing: target.direct_pairing.clone(),
        });
        let result: Result<(), String> = (|| {
            self.write_disk(&prepared)?;
            let (email, token, direct) = target.projection();
            store.stage_account_projection(&email, &token, &direct)?;
            target.revision = old
                .revision
                .checked_add(1)
                .ok_or("account_revision_exhausted")?;
            target.committed_operation_id = Some(operation_id);
            target.pending_activation = None;
            self.write_disk(&target)?; // The single activation commit.
            *self.data.lock().map_err(|_| "vault_lock")? = Some(target);
            store.publish_account_projection(&email, &token, &direct)?;
            self.ready.store(true, Ordering::SeqCst);
            store.account_transition(false);
            Ok(())
        })();
        if let Err(error) = result {
            // Re-read the actual committed operation rather than assume the
            // failed syscall left the old file. Recovery also resolves pending.
            let recovered = self.recover(store);
            if recovered.is_ok()
                && self.snapshot()?.committed_operation_id != old.committed_operation_id
            {
                return Ok(());
            }
            return Err(if recovered.is_ok() {
                format!("账号未切换: {error}")
            } else {
                "recovery_required: 账号状态待恢复，请重试".into()
            });
        }
        Ok(())
    }
    pub fn recover(&self, store: &Store) -> Result<(), String> {
        self.ready.store(false, Ordering::SeqCst);
        store.account_transition(true);
        if !self.path.exists() {
            let settings = match fs::read(store.dir().join(crate::store::SETTINGS_FILE)) {
                Ok(bytes) => {
                    serde_json::from_slice(&bytes).map_err(|_| "migration_settings_invalid")?
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    crate::store::Settings::default()
                }
                Err(_) => return Err("migration_settings_unavailable".into()),
            };
            self.write_disk(&migration(settings)?)?;
        }
        let mut data = self.read_disk()?;
        // Unknown remote revocation cannot be rolled back. Keep its token only
        // for a subsequent identity check, never in the active projection.
        if let Some(intent) = &data.remote_intent {
            if data.active_account_id == intent.account_id && intent.account_id.is_some() {
                return Err("remote_result_unknown: 请核验账号操作结果".into());
            }
        }
        let (email, token, direct) = data.projection();
        store.stage_account_projection(&email, &token, &direct)?;
        data.pending_activation = None;
        self.write_disk(&data)?;
        store.publish_account_projection(&email, &token, &direct)?;
        *self.data.lock().map_err(|_| "vault_lock")? = Some(data);
        store.account_transition(false);
        self.ready.store(true, Ordering::SeqCst);
        Ok(())
    }
}

// Per-thread, per-path fault injection never affects another fixture or a
// production build. Occurrence selects prepared, commit, or recovery writes.
#[cfg(test)]
thread_local! {
    static WRITE_FAULT: std::cell::RefCell<Option<(PathBuf, &'static str, usize, usize)>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
fn write_fault(path: &Path, stage: &str) -> Result<(), String> {
    WRITE_FAULT.with(|fault| {
        let mut fault = fault.borrow_mut();
        if let Some((target, at, occurrence, seen)) = fault.as_mut() {
            if target == path && *at == stage {
                *seen += 1;
                if *seen == *occurrence {
                    return Err(format!("fixture_{stage}_failed"));
                }
            }
        }
        Ok(())
    })
}

/// Atomic replacement plus durable file/directory barriers. Files contain
/// credentials (or their compatibility projection), so use owner-only mode.
pub(crate) fn durable_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("storage_parent_missing")?;
    fs::create_dir_all(parent).map_err(|_| "storage_mkdir_failed")?;
    let temp = path.with_extension("json.tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(test)]
    write_fault(path, "open")?;
    let mut file = options.open(&temp).map_err(|_| "storage_open_failed")?;
    #[cfg(test)]
    write_fault(path, "write")?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "storage_sync_failed")?;
    #[cfg(test)]
    write_fault(path, "file_sync")?;
    drop(file);
    #[cfg(test)]
    write_fault(path, "replace")?;
    #[cfg(not(windows))]
    {
        fs::rename(&temp, path).map_err(|_| "storage_replace_failed")?;
        File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|_| "storage_directory_sync_failed")?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
        }
        let from = temp
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let to = path
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 1 | 8) } == 0 {
            return Err("storage_replace_failed".into());
        }
    }
    #[cfg(test)]
    write_fault(path, "directory_sync")?;
    Ok(())
}

#[cfg(target_os = "macos")]
struct KeychainProtection {
    key: Vec<u8>,
}
#[cfg(any(target_os = "macos", test))]
fn aes_seal(key: &[u8], bytes: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::{
        aead::{Aead, KeyInit},
        Aes256Gcm, Nonce,
    };
    use p256::elliptic_curve::rand_core::{OsRng, RngCore};
    let mut nonce = [0; 12];
    OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(|_| "credential_random_failed")?;
    let mut out = b"LVA1".to_vec();
    out.extend(nonce);
    out.extend(
        Aes256Gcm::new_from_slice(key)
            .map_err(|_| "credential_key_invalid")?
            .encrypt(Nonce::from_slice(&nonce), bytes)
            .map_err(|_| "credential_seal_failed")?,
    );
    Ok(out)
}
#[cfg(any(target_os = "macos", test))]
fn aes_open(key: &[u8], bytes: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::{
        aead::{Aead, KeyInit},
        Aes256Gcm, Nonce,
    };
    if bytes.len() < 32 || &bytes[..4] != b"LVA1" {
        return Err("credential_envelope_invalid".into());
    }
    Aes256Gcm::new_from_slice(key)
        .map_err(|_| "credential_key_invalid")?
        .decrypt(Nonce::from_slice(&bytes[4..16]), &bytes[16..])
        .map_err(|_| "credential_open_failed".into())
}
#[cfg(target_os = "macos")]
impl Protection for KeychainProtection {
    fn seal(&self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        aes_seal(&self.key, bytes)
    }
    fn open(&self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        aes_open(&self.key, bytes)
    }
}

const KEYCHAIN_AUTHORIZATION_REQUIRED: &str = "keychain_authorization_required";

#[cfg(not(target_os = "macos"))]
use self::system_protection as startup_protection;

#[cfg(target_os = "macos")]
fn startup_protection(dir: &Path, exists: bool) -> Result<Box<dyn Protection>, String> {
    use security_framework::os::macos::keychain::SecKeychain;
    // The file-based login Keychain uses a process-wide interaction setting.
    // Scope it to the lookup during setup, before account consumers start.
    let allowed = SecKeychain::user_interaction_allowed().map_err(|_| KEYCHAIN_AUTHORIZATION_REQUIRED)?;
    let _quiet = if allowed {
        Some(SecKeychain::disable_user_interaction().map_err(|_| KEYCHAIN_AUTHORIZATION_REQUIRED)?)
    } else {
        None
    };
    system_protection(dir, exists)
}

#[cfg(target_os = "macos")]
fn system_protection(dir: &Path, exists: bool) -> Result<Box<dyn Protection>, String> {
    use p256::elliptic_curve::rand_core::{OsRng, RngCore};
    use security_framework::passwords::{get_generic_password, set_generic_password};
    use sha2::{Digest, Sha256};
    let account = format!("{:x}", Sha256::digest(dir.to_string_lossy().as_bytes()));
    let service = "com.linger.account-vault.v1";
    let keychain_error = |code, fallback: &'static str| match code {
        // errSecAuthFailed, errSecInteractionNotAllowed, errSecInteractionRequired
        -25293 | -25308 | -25315 => KEYCHAIN_AUTHORIZATION_REQUIRED,
        _ => fallback,
    };
    let key = match get_generic_password(service, &account) {
        Ok(key) => key,
        Err(error) if !exists && error.code() == -25300 => {
            let mut key = vec![0; 32];
            OsRng
                .try_fill_bytes(&mut key)
                .map_err(|_| "credential_random_failed")?;
            set_generic_password(service, &account, &key)
                .map_err(|error| keychain_error(error.code(), "keychain_store_failed"))?;
            key
        }
        Err(error) => return Err(keychain_error(error.code(), "keychain_unavailable").into()),
    };
    if key.len() != 32 {
        return Err("credential_key_invalid".into());
    }
    Ok(Box::new(KeychainProtection { key }))
}

#[cfg(windows)]
struct DpapiProtection;
#[cfg(windows)]
impl DpapiProtection {
    fn convert(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
        #[repr(C)]
        struct Blob {
            len: u32,
            data: *mut u8,
        }
        #[link(name = "crypt32")]
        extern "system" {
            fn CryptProtectData(
                input: *const Blob,
                description: *const u16,
                entropy: *const Blob,
                reserved: *mut core::ffi::c_void,
                prompt: *mut core::ffi::c_void,
                flags: u32,
                out: *mut Blob,
            ) -> i32;
            fn CryptUnprotectData(
                input: *const Blob,
                description: *mut *mut u16,
                entropy: *const Blob,
                reserved: *mut core::ffi::c_void,
                prompt: *mut core::ffi::c_void,
                flags: u32,
                out: *mut Blob,
            ) -> i32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn LocalFree(data: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
        }
        let input = Blob {
            len: u32::try_from(bytes.len()).map_err(|_| "credential_size")?,
            data: bytes.as_ptr() as *mut u8,
        };
        let mut out = Blob {
            len: 0,
            data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            if encrypt {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    1,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    1,
                    &mut out,
                )
            }
        };
        if ok == 0 {
            return Err("dpapi_unavailable".into());
        }
        let value = unsafe { std::slice::from_raw_parts(out.data, out.len as usize).to_vec() };
        unsafe {
            LocalFree(out.data.cast());
        }
        Ok(value)
    }
}
#[cfg(windows)]
impl Protection for DpapiProtection {
    fn seal(&self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        Self::convert(bytes, true)
    }
    fn open(&self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        Self::convert(bytes, false)
    }
}
#[cfg(windows)]
fn system_protection(_: &Path, _: bool) -> Result<Box<dyn Protection>, String> {
    Ok(Box::new(DpapiProtection))
}
#[cfg(not(any(windows, target_os = "macos")))]
fn system_protection(_: &Path, _: bool) -> Result<Box<dyn Protection>, String> {
    Err("credential_protection_unsupported".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct FixtureProtection;
    impl Protection for FixtureProtection {
        fn seal(&self, b: &[u8]) -> Result<Vec<u8>, String> {
            aes_seal(&[7; 32], b)
        }
        fn open(&self, b: &[u8]) -> Result<Vec<u8>, String> {
            aes_open(&[7; 32], b)
        }
    }
    fn fixture() -> (Store, AccountVault) {
        let dir = std::env::temp_dir().join(format!(
            "linger-vault-{}",
            crate::mobile::generate_token().unwrap()
        ));
        let store = Store::load(dir.clone());
        let a = Account {
            id: "a".into(),
            user_id: Some("ua".into()),
            email: "a@test".into(),
            label: String::new(),
            credential: "secret-a".into(),
            status: "saved".into(),
            last_used_at: 0,
            last_validated_at: None,
        };
        let mut b = a.clone();
        b.id = "b".into();
        b.user_id = Some("ub".into());
        b.email = "b@test".into();
        b.credential = "secret-b".into();
        let data = VaultData {
            relay_origin:public_relay_origin(),
            schema_version: 1,
            revision: 1,
            active_account_id: Some("a".into()),
            committed_operation_id: None,
            direct_pairing: Pairing {
                credential: "old-k".into(),
                generation: 1,
            },
            workspace_id: "workspace".into(),
            pending_activation: None,
            remote_intent: None,
            accounts: vec![a, b],
        };
        let vault = AccountVault {
            path: dir.join(FILE),
            protection: Mutex::new(Ok(Box::new(FixtureProtection))),
            data: Mutex::new(Some(data.clone())),
            operations: Mutex::new(()),
            ready: AtomicBool::new(true),
        };
        store.manage_account_projection();
        vault.write_disk(&data).unwrap();
        vault.recover(&store).unwrap();
        (store, vault)
    }
    #[test]
    fn p0_p2_relay_selection_isolates_saved_credentials_and_clears_active_projection() {
        let (store,vault)=fixture();
        let old=vault.snapshot().unwrap();
        vault.select_relay(&store,"https://private.example","select-private",old.revision).unwrap();
        let selected=vault.snapshot().unwrap();
        assert_eq!(selected.schema_version,2);
        assert_eq!(selected.relay_origin,"https://private.example");
        assert!(selected.accounts.is_empty());
        assert!(selected.active_account_id.is_none());
        assert_ne!(selected.direct_pairing.credential,old.direct_pairing.credential);
        assert!(store.read(|d|d.settings.mobile_account_session.is_empty()));
        vault.select_relay(&store,"https://private.example","select-private",old.revision).unwrap();
        assert_eq!(vault.snapshot().unwrap().revision,selected.revision);
        assert!(vault.select_relay(&store,"https://other.example","stale",old.revision).is_err());
        let mut wrong=selected.clone();wrong.relay_origin=public_relay_origin();
        assert!(vault.activate(&store,wrong).is_err());
        vault.select_relay(&store,&public_relay_origin(),"select-public",selected.revision).unwrap();
        let restored=vault.snapshot().unwrap();
        assert_eq!(restored.accounts.len(),old.accounts.len());
        assert_eq!(restored.accounts[0].credential,"secret-a");
        assert!(restored.active_account_id.is_none());
        assert!(restored.revision>selected.revision);
        assert!(store.read(|d|d.settings.mobile_account_session.is_empty()));
        vault.recover(&store).unwrap();
        assert_eq!(vault.snapshot().unwrap().relay_origin,public_relay_origin());
        fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn durable_fault_matrix_uses_committed_identity_after_every_write_stage() {
        let mut cases = 0;
        for projection in [false, true] {
            for occurrence in if projection { 1..=1 } else { 1..=2 } {
                for stage in ["open", "write", "file_sync", "replace", "directory_sync"] {
                    let (store, vault) = fixture();
                    let path = if projection {
                        store.dir().join(crate::store::SETTINGS_FILE)
                    } else {
                        vault.path.clone()
                    };
                    WRITE_FAULT
                        .with(|fault| *fault.borrow_mut() = Some((path, stage, occurrence, 0)));
                    let mut target = vault.snapshot().unwrap();
                    target.active_account_id = Some("b".into());
                    let result = vault.activate(&store, target);
                    WRITE_FAULT.with(|fault| *fault.borrow_mut() = None);
                    // A target rename already completed before its directory
                    // durability acknowledgement failed: rereading sees B.
                    let committed = !projection && occurrence == 2 && stage == "directory_sync";
                    assert_eq!(
                        result.is_ok(),
                        committed,
                        "projection={projection} occurrence={occurrence} stage={stage}"
                    );
                    assert!(vault.ready());
                    let expected = if committed { "b" } else { "a" };
                    assert_eq!(
                        vault.snapshot().unwrap().active_account_id.as_deref(),
                        Some(expected)
                    );
                    let restarted = Store::load(store.dir().to_path_buf());
                    restarted.manage_account_projection();
                    vault.recover(&restarted).unwrap();
                    assert_eq!(
                        restarted.read(|data| data.settings.mobile_account_session.clone()),
                        if committed { "secret-b" } else { "secret-a" }
                    );
                    if !committed {
                        assert_eq!(vault.snapshot().unwrap().direct_pairing.credential, "old-k");
                    }
                    fs::remove_dir_all(store.dir()).unwrap();
                    cases += 1;
                }
            }
        }
        assert_eq!(cases, 15);
    }

    #[test]
    fn pending_keychain_authorization_preserves_account_until_recovery() {
        let (store, vault) = fixture();
        let original = fs::read(&vault.path).unwrap();
        *vault.data.lock().unwrap() = None;
        *vault.protection.lock().unwrap() = Err(KEYCHAIN_AUTHORIZATION_REQUIRED.into());

        assert_eq!(vault.recover(&store).unwrap_err(), KEYCHAIN_AUTHORIZATION_REQUIRED);
        assert!(!vault.ready());
        assert_eq!(vault.metadata()["keychainAccessPending"], true);
        assert_eq!(fs::read(&vault.path).unwrap(), original);

        *vault.protection.lock().unwrap() = Ok(Box::new(FixtureProtection));
        vault.resolve_remote(&store, |_| panic!("no pending remote operation")).unwrap();
        assert!(vault.ready());
        assert_eq!(vault.metadata()["activeAccountId"], "a");
        assert_eq!(store.read(|d| d.settings.mobile_account_session.clone()), "secret-a");
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn unavailable_credential_protection_never_falls_back_to_plaintext() {
        struct Unavailable;
        impl Protection for Unavailable {
            fn seal(&self, _: &[u8]) -> Result<Vec<u8>, String> {
                Err("protection_unavailable".into())
            }
            fn open(&self, _: &[u8]) -> Result<Vec<u8>, String> {
                Err("protection_unavailable".into())
            }
        }
        let (store, vault) = fixture();
        let original = fs::read(&vault.path).unwrap();
        *vault.protection.lock().unwrap() = Ok(Box::new(Unavailable));
        let mut target = vault.snapshot().unwrap();
        target.active_account_id = Some("b".into());
        assert!(vault
            .activate(&store, target)
            .unwrap_err()
            .contains("recovery_required"));
        assert!(!vault.ready());
        assert_eq!(fs::read(&vault.path).unwrap(), original);
        assert_eq!(
            store.read(|data| data.settings.mobile_account_session.clone()),
            "secret-a"
        );
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn settings_application_cannot_cross_account_operation_boundary() {
        let (store, vault) = fixture();
        let operation = vault.operation().unwrap();
        assert!(vault.try_operation().is_err());
        drop(operation);
        assert!(vault.try_operation().is_ok());
        fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn activation_rotates_pairing_and_never_leaks_saved_credentials() {
        let (store, vault) = fixture();
        let mut d = vault.snapshot().unwrap();
        d.active_account_id = Some("b".into());
        vault.activate(&store, d).unwrap();
        let k = vault.snapshot().unwrap().direct_pairing.credential;
        assert_ne!(k, "old-k");
        assert_eq!(
            store.read(|d| d.settings.mobile_account_session.clone()),
            "secret-b"
        );
        let metadata = vault.metadata().to_string();
        assert!(!metadata.contains("secret-"));
        assert!(!metadata.contains(&k));
        assert!(!String::from_utf8_lossy(&fs::read(&vault.path).unwrap()).contains("secret-a"));
        let mut stale = store.read(|d| d.settings.clone());
        stale.mobile_account_session = "secret-a".into();
        stale.mobile_sync_token = "old-k".into();
        store.op_update_settings(stale).unwrap();
        assert_eq!(store.read(|d| d.settings.mobile_sync_token.clone()), k);
        let mut a = vault.snapshot().unwrap();
        a.active_account_id = Some("a".into());
        vault.activate(&store, a).unwrap();
        assert_ne!(vault.snapshot().unwrap().direct_pairing.credential, k);
        fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn prepared_projection_recovers_source_before_publication() {
        let (store, vault) = fixture();
        let mut d = vault.snapshot().unwrap();
        d.pending_activation = Some(Pending {
            operation_id: "op".into(),
            source_revision: 1,
            target_account_id: Some("b".into()),
            next_direct_pairing: Pairing {
                credential: "next-k".into(),
                generation: 2,
            },
        });
        vault.write_disk(&d).unwrap();
        store
            .stage_account_projection("b@test", "secret-b", "next-k")
            .unwrap();
        vault.recover(&store).unwrap();
        assert_eq!(
            store.read(|d| d.settings.mobile_account_session.clone()),
            "secret-a"
        );
        assert!(vault.snapshot().unwrap().pending_activation.is_none());
        fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn corrupted_vault_never_imports_settings_or_marks_ready() {
        let (store, vault) = fixture();
        fs::write(&vault.path, b"corrupt").unwrap();
        assert!(vault.recover(&store).is_err());
        assert!(!vault.ready());
        assert!(store
            .op_update_settings(store.read(|d| d.settings.clone()))
            .is_err());
        fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn projection_and_rollback_failure_require_recovery_without_publishing_target() {
        let (store, vault) = fixture();
        let blocked = store
            .dir()
            .join(crate::store::SETTINGS_FILE)
            .with_extension("json.tmp");
        fs::create_dir(&blocked).unwrap();
        let mut target = vault.snapshot().unwrap();
        target.active_account_id = Some("b".into());
        assert!(vault
            .activate(&store, target)
            .unwrap_err()
            .contains("recovery_required"));
        assert!(!vault.ready());
        assert_eq!(
            store.read(|d| d.settings.mobile_account_session.clone()),
            "secret-a"
        );
        assert_eq!(
            vault.read_disk().unwrap().active_account_id.as_deref(),
            Some("a")
        );
        fs::remove_dir(blocked).unwrap();
        vault.recover(&store).unwrap();
        assert!(vault.ready());
        assert_eq!(
            store.read(|d| d.settings.mobile_sync_token.clone()),
            "old-k"
        );
        fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn committed_target_repairs_stale_projection_on_restart() {
        let (store, vault) = fixture();
        let mut target = vault.snapshot().unwrap();
        target.active_account_id = Some("b".into());
        target.revision = 2;
        target.committed_operation_id = Some("committed-b".into());
        target.direct_pairing = Pairing {
            credential: "new-k".into(),
            generation: 2,
        };
        vault.write_disk(&target).unwrap();
        let restored = Store::load(store.dir().to_path_buf());
        restored.manage_account_projection();
        vault.recover(&restored).unwrap();
        assert_eq!(
            restored.read(|d| d.settings.mobile_account_session.clone()),
            "secret-b"
        );
        assert_eq!(
            restored.read(|d| d.settings.mobile_sync_token.clone()),
            "new-k"
        );
        fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn unknown_remote_revocation_cannot_restore_revoked_identity() {
        let (store, vault) = fixture();
        let mut data = vault.snapshot().unwrap();
        data.remote_intent = Some(RemoteIntent {
            operation_id: "reset-a".into(),
            kind: "reset".into(),
            account_id: Some("a".into()),
            email: "a@test".into(),
            result_account: None,
        });
        vault.save_directory(data).unwrap();
        vault.suspend(&store);
        assert!(vault.recover(&store).is_err());
        vault.resolve_remote(&store, |_| Ok(false)).unwrap();
        let data = vault.snapshot().unwrap();
        assert!(data.active_account_id.is_none());
        assert!(data
            .accounts
            .iter()
            .find(|a| a.id == "a")
            .unwrap()
            .credential
            .is_empty());
        assert_eq!(
            data.accounts
                .iter()
                .find(|a| a.id == "b")
                .unwrap()
                .credential,
            "secret-b"
        );
        assert_ne!(data.direct_pairing.credential, "old-k");
        fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn missing_migrated_vault_never_reimports_old_settings() {
        let (store, vault) = fixture();
        fs::remove_file(&vault.path).unwrap();
        assert!(vault
            .recover(&store)
            .unwrap_err()
            .contains("vault_missing_after_migration"));
        assert!(!vault.ready());
        assert!(!vault.path.exists());
        fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn persisted_relogin_result_survives_failed_activation() {
        let (store, vault) = fixture();
        let mut data = vault.snapshot().unwrap();
        let mut result = data.active().unwrap().clone();
        result.credential = "new-secret-a".into();
        data.remote_intent = Some(RemoteIntent {
            operation_id: "login-a".into(),
            kind: "login".into(),
            account_id: Some("a".into()),
            email: "a@test".into(),
            result_account: Some(result),
        });
        vault.save_directory(data).unwrap();
        vault.suspend(&store);
        vault
            .resolve_remote(&store, |token| Ok(token == "new-secret-a"))
            .unwrap();
        assert_eq!(
            store.read(|d| d.settings.mobile_account_session.clone()),
            "new-secret-a"
        );
        assert_ne!(vault.snapshot().unwrap().direct_pairing.credential, "old-k");
        fs::remove_dir_all(store.dir()).unwrap();
    }
}
