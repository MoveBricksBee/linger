use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};

const INTERVAL: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_POLICY_BYTES: u64 = 4096;
const POLICY_PATH: &str = "/_relay/activation-policy";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PolicyValue {
    require_activation_code: bool,
}

struct RefreshState {
    last_attempt: Option<Instant>,
    saved: Option<bool>,
}

pub(super) struct ActivationPolicy {
    file: Option<PathBuf>,
    latest: RwLock<Option<bool>>,
    refresh: Mutex<RefreshState>,
}

impl ActivationPolicy {
    pub(super) fn open(dir: &Path) -> Self {
        let file = dir.join("activation-policy.json");
        let saved = File::open(&file).ok().and_then(read_policy);
        Self {
            file: Some(file),
            latest: RwLock::new(None),
            refresh: Mutex::new(RefreshState {
                last_attempt: None,
                saved,
            }),
        }
    }

    pub(super) fn standalone() -> Self {
        Self {
            file: None,
            latest: RwLock::new(Some(false)),
            refresh: Mutex::new(RefreshState {
                last_attempt: None,
                saved: None,
            }),
        }
    }

    pub(super) fn is_standalone(&self) -> bool {
        self.file.is_none()
    }

    pub(super) fn current(&self) -> Option<bool> {
        *self.latest.read()
    }

    pub(super) fn refresh(&self, force: bool) -> Option<bool> {
        self.refresh_with(force, fetch_policy)
    }

    pub(super) fn refresh_with(
        &self,
        force: bool,
        read_remote: impl FnOnce() -> Option<bool>,
    ) -> Option<bool> {
        let Some(file) = &self.file else {
            return self.current();
        };
        let requested = Instant::now();
        let mut state = self.refresh.lock();
        if state
            .last_attempt
            .is_some_and(|last| last >= requested || (!force && last.elapsed() < INTERVAL))
        {
            return self.current();
        }

        let next = read_remote();
        let current = next.or_else(|| self.current()).or(state.saved);
        *self.latest.write() = current;
        if let Some(required) = next.filter(|_| next != state.saved) {
            let value = PolicyValue {
                require_activation_code: required,
            };
            let saved = serde_json::to_vec(&value)
                .map_err(|error| error.to_string())
                .and_then(|bytes| crate::account_vault::durable_write(file, &bytes));
            match saved {
                Ok(()) => state.saved = next,
                Err(error) => eprintln!("[license] activation policy cache write failed: {error}"),
            }
        }
        state.last_attempt = Some(Instant::now());
        current
    }

    pub(super) fn until_refresh(&self) -> Duration {
        self.refresh
            .lock()
            .last_attempt
            .map(|last| INTERVAL.saturating_sub(last.elapsed()))
            .unwrap_or_default()
    }
}

fn read_policy(input: impl Read) -> Option<bool> {
    let mut bytes = Vec::new();
    input
        .take(MAX_POLICY_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_POLICY_BYTES {
        return None;
    }
    let value: PolicyValue = serde_json::from_slice(&bytes).ok()?;
    Some(value.require_activation_code)
}

fn fetch_policy() -> Option<bool> {
    static CLIENT: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    let client = CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .min_tls_version(reqwest::tls::Version::TLS_1_2)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(REQUEST_TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()?;
    let url = format!("{}{POLICY_PATH}", crate::mobile::relay::PUBLIC_RELAY_URL);
    let response = client.get(url).send().ok()?.error_for_status().ok()?;
    if !response.status().is_success() {
        return None;
    }
    read_policy(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_policy_starts_open_without_fetching_or_caching() {
        let policy = ActivationPolicy::standalone();
        assert_eq!(policy.current(), Some(false));
        assert_eq!(
            policy.refresh_with(true, || panic!("standalone cannot fetch a remote policy")),
            Some(false)
        );
        assert!(policy.is_standalone());
    }

    #[test]
    fn a_valid_boolean_is_the_only_policy_value() {
        assert_eq!(
            read_policy(&br#"{"requireActivationCode":false}"#[..]),
            Some(false)
        );
        assert_eq!(
            read_policy(&br#"{"requireActivationCode":true}"#[..]),
            Some(true)
        );
        assert_eq!(
            read_policy(&br#"{"requireActivationCode":"false"}"#[..]),
            None
        );
        assert_eq!(read_policy(&br#"{"requireActivationCode":null}"#[..]), None);
        assert_eq!(read_policy(&b"{}"[..]), None);
        let mut oversized = br#"{"requireActivationCode":false}"#.to_vec();
        oversized.resize(MAX_POLICY_BYTES as usize + 1, b' ');
        assert_eq!(read_policy(&oversized[..]), None);
    }

    #[test]
    fn sync_keeps_the_last_policy_until_a_successful_refresh() {
        let dir = std::env::temp_dir().join(format!(
            "linger-activation-policy-{}",
            super::super::device::new_nonce()
        ));
        let policy = ActivationPolicy::open(&dir);
        assert_eq!(policy.refresh_with(false, || None), None);
        assert_eq!(
            policy.refresh_with(false, || panic!("polling is rate-limited")),
            None
        );
        assert_eq!(policy.refresh_with(true, || Some(false)), Some(false));
        assert_eq!(policy.refresh_with(true, || Some(true)), Some(true));
        assert_eq!(policy.refresh_with(true, || None), Some(true));
        let restarted = ActivationPolicy::open(&dir);
        assert_eq!(restarted.refresh_with(false, || None), Some(true));
        assert_eq!(restarted.refresh_with(true, || Some(false)), Some(false));
        assert_eq!(
            ActivationPolicy::open(&dir).refresh_with(false, || None),
            Some(false)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
