//! 当前账号额度。Cursor 套餐、Grok Bot 周额度、Grok CLI 账户额度各自刷新，热路径只读缓存。

mod auth;
mod bot_auth;
mod chatgpt;
mod chatgpt_native;
pub(crate) use chatgpt_native::{configure_registered_profile, registered_profile_usage};
pub(crate) mod chatgpt_reset;
mod grok_auth;
pub(crate) use grok_auth::parse_rfc3339_ms;
mod parse;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use crate::refund::auth::encode_component;
use crate::refund::http::{HttpRequest, HttpTransport, ReqwestTransport};

use auth::LocalAuth;
use parse::{ParsedQuota, SandQuota};

const SUMMARY_URL: &str = "https://cursor.com/api/usage-summary";
const SAND_URL: &str = "https://cursor.com/api/dashboard/get-sand-usage-status";
const GROK_BILLING_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const REFRESH_EVERY: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, PartialEq, Default)]
struct Snapshot {
    account_key: Option<String>,
    bot_account_id: Option<String>,
    bot_email: Option<String>,
    email: Option<String>,
    plan: Option<String>,
    used: Option<i64>,
    limit: Option<i64>,
    percent: Option<i64>,
    auto_percent: Option<i64>,
    api_percent: Option<i64>,
    on_demand_used: Option<i64>,
    cycle_start: Option<String>,
    cycle_end: Option<String>,
    bot_percent: Option<i64>,
    bot_period_start: Option<String>,
    bot_reset_at: Option<String>,
    grok_email: Option<String>,
    grok_plan: Option<String>,
    grok_used: Option<i64>,
    grok_limit: Option<i64>,
    grok_percent: Option<i64>,
    grok_period: Option<String>,
    grok_cycle_start: Option<String>,
    grok_cycle_end: Option<String>,
    grok_on_demand_used: Option<i64>,
    grok_on_demand_cap: Option<i64>,
    updated_at: i64,
    error: Option<String>,
    bot_error: Option<String>,
    grok_error: Option<String>,
}

impl Snapshot {
    fn loading() -> Self {
        Self::default()
    }

    fn to_json(&self) -> Value {
        json!({
            "accountKey": self.account_key,
            "botAccountId": self.bot_account_id,
            "botEmail": self.bot_email,
            "email": self.email,
            "plan": self.plan,
            "used": self.used,
            "limit": self.limit,
            "percent": self.percent,
            "autoPercent": self.auto_percent,
            "apiPercent": self.api_percent,
            "onDemandUsed": self.on_demand_used,
            "cycleStart": self.cycle_start,
            "cycleEnd": self.cycle_end,
            "botPercent": self.bot_percent,
            "botPeriodStart": self.bot_period_start,
            "botResetAt": self.bot_reset_at,
            "grokEmail": self.grok_email,
            "grokPlan": self.grok_plan,
            "grokUsed": self.grok_used,
            "grokLimit": self.grok_limit,
            "grokPercent": self.grok_percent,
            "grokPeriod": self.grok_period,
            "grokCycleStart": self.grok_cycle_start,
            "grokCycleEnd": self.grok_cycle_end,
            "grokOnDemandUsed": self.grok_on_demand_used,
            "grokOnDemandCap": self.grok_on_demand_cap,
            "updatedAt": self.updated_at,
            "error": self.error,
            "botError": self.bot_error,
            "grokError": self.grok_error,
        })
    }

    fn visible_same(&self, other: &Snapshot) -> bool {
        self.account_key == other.account_key
            && self.bot_account_id == other.bot_account_id
            && self.email == other.email
            && self.plan == other.plan
            && self.used == other.used
            && self.limit == other.limit
            && self.percent == other.percent
            && self.auto_percent == other.auto_percent
            && self.api_percent == other.api_percent
            && self.on_demand_used == other.on_demand_used
            && self.cycle_start == other.cycle_start
            && self.cycle_end == other.cycle_end
            && self.bot_percent == other.bot_percent
            && self.bot_period_start == other.bot_period_start
            && self.bot_reset_at == other.bot_reset_at
            && self.grok_email == other.grok_email
            && self.grok_plan == other.grok_plan
            && self.grok_used == other.grok_used
            && self.grok_limit == other.grok_limit
            && self.grok_percent == other.grok_percent
            && self.grok_period == other.grok_period
            && self.grok_cycle_start == other.grok_cycle_start
            && self.grok_cycle_end == other.grok_cycle_end
            && self.grok_on_demand_used == other.grok_on_demand_used
            && self.grok_on_demand_cap == other.grok_on_demand_cap
            && self.error == other.error
            && self.bot_error == other.bot_error
            && self.grok_error == other.grok_error
    }
}

struct QuotaState {
    selected_key: String,
    by_account: HashMap<String, Snapshot>,
}

fn cache() -> &'static Mutex<QuotaState> {
    static CACHE: std::sync::OnceLock<Mutex<QuotaState>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(QuotaState {
            selected_key: String::new(),
            by_account: HashMap::new(),
        })
    })
}

pub fn cached_json() -> Value {
    let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    let mut value = guard.by_account.get(&guard.selected_key)
        .map(Snapshot::to_json).unwrap_or_else(|| Snapshot::loading().to_json());
    drop(guard);
    let grok = grok_display_cache().lock().unwrap_or_else(|e| e.into_inner()).to_json();
    for (key, data) in grok.as_object().into_iter().flatten() {
        if key.starts_with("grok") { value[key] = data.clone(); }
    }
    value["grokUpdatedAt"] = grok["updatedAt"].clone();
    value["grokBuild"] = grok_build_display();
    value["chatgpt"] = chatgpt::cached_json();
    value["antigravity"] = antigravity_cache().lock().unwrap_or_else(|e| e.into_inner()).clone();
    value["kiro"] = kiro_cache().lock().unwrap_or_else(|e| e.into_inner()).clone();
    value
}

const GROK_BUILD_USAGE_NOTE: &str = "Grok Build 与旧 Cursor 套餐独立；当前没有可核验的 Grok Build 额度接口，请在客户端原生 Usage 或官方 grok.com/dashboard/usage 查看（旧套餐查看 Billing）。";

fn grok_build_display() -> Value {
    json!({"status":"unavailable","reason":GROK_BUILD_USAGE_NOTE,"usageUrl":"https://grok.com/dashboard/usage"})
}

pub(crate) fn grok_build_unavailable_reason() -> String {
    GROK_BUILD_USAGE_NOTE.to_owned()
}

fn grok_display_cache() -> &'static Mutex<Snapshot> {
    static CACHE: OnceLock<Mutex<Snapshot>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Snapshot::loading()))
}

fn refresh_grok_display(force: bool) {
    static REFRESH: Mutex<()> = Mutex::new(());
    let _refresh = REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    let fetched = fetch_grok_billing(&ReqwestTransport, force);
    let changed = {
        let mut cached = grok_display_cache().lock().unwrap_or_else(|e| e.into_inner());
        // No cached number or identity survives an unverified current login.
        // This cache is independent from the legacy Cursor/Bot cache.
        let empty = Snapshot::loading();
        let mut next = Snapshot::loading();
        merge_grok(&mut next, &empty, fetched);
        next.updated_at = crate::store::now_ms();
        let changed = !cached.visible_same(&next) || cached.updated_at != next.updated_at;
        *cached = next;
        changed
    };
    if changed { crate::bridge::request_state_push(); }
}

fn refresh_grok_display_now() {
    refresh_grok_display(true);
}

fn antigravity_cache() -> &'static Mutex<Value> {
    static CACHE: OnceLock<Mutex<Value>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(json!({"ok":false,"engine":"antigravity","label":"Antigravity 2.0","active":false,"note":"尚未刷新"})))
}

fn kiro_cache() -> &'static Mutex<Value> {
    static CACHE: OnceLock<Mutex<Value>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(json!({"ok":false,"engine":"kiro","error":"尚未刷新"})))
}

pub(crate) fn refresh_antigravity_now() {
    static REFRESH: Mutex<()> = Mutex::new(());
    let _refresh = REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    let next = crate::platforms::antigravity_desktop::read_display_quota().unwrap_or_else(|error|
        json!({"ok":false,"engine":"antigravity","label":"Antigravity 2.0","active":false,"error":error}));
    let changed = {
        let mut cached = antigravity_cache().lock().unwrap_or_else(|e| e.into_inner());
        // A failed display read may mean a different login or instance.
        // Never present the prior instance's numeric quota as the new one.
        let merged = next;
        let changed = *cached != merged;
        *cached = merged;
        changed
    };
    if changed {
        crate::bridge::request_state_push();
    }
}

pub fn spawn_refresh() {
    chatgpt::spawn_refresh();
    let _ = std::thread::Builder::new().name("grok-display-quota-refresh".into()).spawn(|| loop {
        refresh_grok_display(false);
        std::thread::sleep(Duration::from_secs(60));
    });
    let _ = std::thread::Builder::new().name("kiro-quota-refresh".into()).spawn(|| loop {
        let result=crate::platforms::kiro_cli_data::usage();
        let mut cached=kiro_cache().lock().unwrap_or_else(|e|e.into_inner());
        match result { Ok(next)=>*cached=next, Err(error)=>{cached["ok"]=json!(false);cached["error"]=json!(error);} }
        drop(cached);
        crate::bridge::request_state_push();
        std::thread::sleep(Duration::from_secs(60));
    });
    let _ = std::thread::Builder::new().name("antigravity-quota-refresh".into()).spawn(|| loop {
        refresh_antigravity_now();
        std::thread::sleep(Duration::from_secs(60));
    });
    std::thread::Builder::new()
        .name("quota-refresh".into())
        .spawn(|| {
            let transport = ReqwestTransport;
            let mut last_full = std::time::Instant::now()
                .checked_sub(REFRESH_EVERY)
                .unwrap_or_else(std::time::Instant::now);
            loop {
                let key_now = selection_cache_key();
                let selected = cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .selected_key
                    .clone();
                let selection_changed = !key_now.is_empty() && key_now != selected;
                let due = last_full.elapsed() >= REFRESH_EVERY;
                if selection_changed || due || selected.is_empty() {
                    if refresh_once(&transport) {
                        crate::bridge::request_state_push();
                    }
                    last_full = std::time::Instant::now();
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        })
        .ok();
}

fn selection_cache_key() -> String {
    let cursor = auth::resolve_selected_auth()
        .map(|(k, _)| k)
        .unwrap_or_default();
    let bot_slot = crate::platforms::grok_bot::cached_signed_in_account().unwrap_or_default();
    format!("{cursor}||{bot_slot}")
}

fn refresh_once(transport: &dyn HttpTransport) -> bool {
    static REFRESH: Mutex<()> = Mutex::new(());
    let _refresh = REFRESH.lock().unwrap_or_else(|error| error.into_inner());
    let now = crate::store::now_ms();
    let bot_account_id = crate::platforms::grok_bot::cached_signed_in_account();
    let cursor = auth::resolve_selected_auth();
    let bot = bot_auth::resolve_bot_auth(bot_account_id.as_deref());
    let selected_key = {
        let c = cursor.as_ref().map(|(k, _)| k.as_str()).unwrap_or("");
        let b = match &bot {
            Ok((k, _)) => k.as_str(),
            Err(_) => bot_account_id.as_deref().unwrap_or("none"),
        };
        format!("{c}||{b}")
    };

    let fetched = match &cursor {
        Err(err) => Err(err.clone()),
        Ok((cursor_key, cursor_auth)) => {
            let sand_auth = match &bot {
                Ok((_bk, ba)) => ba,
                Err(err) => {
                    eprintln!("[quota] bot auth fallback to cursor: {err}");
                    cursor_auth
                }
            };
            let bot_email = bot.as_ref().ok().and_then(|(_, a)| a.email.clone());
            let parsed = fetch_with_retry(|| fetch_summary(transport, cursor_auth));
            let sand = fetch_with_retry(|| fetch_sand(transport, sand_auth));
            if let Err(err) = &sand {
                eprintln!("[quota] sand fail {err}");
            }
            if let Err(err) = &parsed {
                eprintln!("[quota] summary fail {err}");
            }
            Ok((
                parsed,
                cursor_auth.email.clone(),
                sand,
                cursor_key.clone(),
                bot_email,
            ))
        }
    };

    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    let key_changed = guard.selected_key != selected_key;
    let prev = if key_changed {
        let old_key = guard.selected_key.clone();
        match guard.by_account.get(&old_key) {
            Some(old) => carry_on_key_change(&old_key, &selected_key, old),
            None => Snapshot::loading(),
        }
    } else {
        guard
            .by_account
            .get(&selected_key)
            .cloned()
            .unwrap_or_else(Snapshot::loading)
    };

    let cursor_key_fallback = cursor.as_ref().ok().map(|(k, _)| k.clone());
    let (mut next, bot_email_opt) = match fetched {
        Ok((parsed, email, sand, cursor_key, bot_email)) => {
            let mut snap = apply(&prev, Ok((parsed, email, sand)), now);
            snap.account_key = Some(cursor_key);
            (snap, bot_email)
        }
        Err(err) => {
            let mut snap = apply(&prev, Err(err), now);
            if snap.account_key.is_none() {
                snap.account_key = cursor_key_fallback.or_else(|| prev.account_key.clone());
            }
            (snap, None)
        }
    };
    next.bot_account_id = bot_account_id;
    next.bot_email = bot_email_opt.or_else(|| prev.bot_email.clone());
    let changed = key_changed || !prev.visible_same(&next);
    if changed {
        let grok_pct = next
            .grok_percent
            .map(|n| n.to_string())
            .unwrap_or_else(|| "-".into());
        let grok_err = next.grok_error.as_deref().unwrap_or("-");
        match next.error.as_deref() {
            Some(err) => eprintln!(
                "[quota] refresh fail key={} err={err} grok%={grok_pct} grok_err={grok_err}",
                short_key(&selected_key)
            ),
            None => eprintln!(
                "[quota] refresh ok cursor={} email={} percent={} bot_email={} bot%={}|slot={} grok%={grok_pct} grok_err={grok_err}",
                short_key(next.account_key.as_deref().unwrap_or("-")),
                next.email.as_deref().unwrap_or("-"),
                next.percent
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "-".into()),
                next.bot_email.as_deref().unwrap_or("-"),
                next.bot_percent
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "-".into()),
                next.bot_account_id.as_deref().unwrap_or("-")
            ),
        }
    }
    guard.selected_key = selected_key.clone();
    guard.by_account.insert(selected_key, next);
    changed
}

fn short_key(key: &str) -> String {
    let t = key.trim();
    if t.chars().count() <= 24 {
        return t.to_string();
    }
    t.chars().take(22).collect::<String>() + ".."
}

/// Auth/db failure is hard; Cursor summary and Bot sand are independent.
/// Cursor usage-summary hang still pulls sand, otherwise Grok Bot weekly quota stays blank.

fn fetch_with_retry<T>(mut once: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    match once() {
        Ok(v) => Ok(v),
        Err(err) => {
            let transient = err.contains("没有通")
                || err.contains("timeout")
                || err.contains("timed out")
                || err.contains("TLS")
                || err.contains("ssl")
                || err.contains("connection")
                || err.contains("sending request");
            if !transient {
                return Err(err);
            }
            std::thread::sleep(Duration::from_millis(700));
            // Last error only. Stacking both attempts made the popover show
            // "→ retry:" twice for one handshake flake.
            once()
        }
    }
}

fn fetch_summary(transport: &dyn HttpTransport, local: &LocalAuth) -> Result<ParsedQuota, String> {
    let cookie = encode_component(&format!("{}::{}", local.user_id, local.access_token));
    let response = transport.send(
        HttpRequest::get(SUMMARY_URL, TIMEOUT)
            .header("Cookie", format!("WorkosCursorSessionToken={cookie}")),
    );
    if let Some(err) = response.transport_error {
        return Err(format!("用量接口没问通：{err}"));
    }
    if response.status == 401 || response.status == 403 {
        return Err(format!("登录凭证已失效（HTTP {}）", response.status));
    }
    if !(200..300).contains(&response.status) {
        return Err(format!("用量接口返回 HTTP {}", response.status));
    }
    let json = response
        .json
        .ok_or_else(|| "用量接口返回的不是 JSON".to_string())?;
    parse::parse_usage_summary(&json)
}

fn fetch_sand(transport: &dyn HttpTransport, local: &LocalAuth) -> Result<SandQuota, String> {
    let cookie = encode_component(&format!("{}::{}", local.user_id, local.access_token));
    let response = transport.send(
        HttpRequest::post_json(SAND_URL, "{}", TIMEOUT)
            .header("Cookie", format!("WorkosCursorSessionToken={cookie}"))
            .header("Origin", "https://cursor.com"),
    );
    if let Some(err) = response.transport_error {
        return Err(format!("Bot 额度没问通：{err}"));
    }
    if !(200..300).contains(&response.status) {
        return Err(format!("Bot 额度返回 HTTP {}", response.status));
    }
    let json = response
        .json
        .ok_or_else(|| "Bot 额度返回的不是 JSON".to_string())?;
    Ok(parse::parse_sand_status(&json))
}

fn fetch_grok_with(
    transport: &dyn HttpTransport,
    auth: &grok_auth::GrokAuth,
) -> Result<(parse::GrokQuota, Option<String>), String> {
    let response = transport.send(
        HttpRequest::get(GROK_BILLING_URL, TIMEOUT)
            .header("Authorization", format!("Bearer {}", auth.token))
            .header("X-XAI-Token-Auth", "xai-grok-cli"),
    );
    if let Some(err) = response.transport_error {
        return Err(format!("Grok 额度没问通：{err}"));
    }
    if response.status == 401 || response.status == 403 {
        return Err("Grok 登录已失效，请运行 grok login".into());
    }
    if !(200..300).contains(&response.status) {
        return Err(format!("Grok 额度返回 HTTP {}", response.status));
    }
    let json = response
        .json
        .ok_or_else(|| "Grok 额度返回的不是 JSON".to_string())?;
    let quota = parse::parse_grok_billing(&json)?;
    Ok((quota, auth.email.clone()))
}

fn fetch_grok_billing(
    transport: &dyn HttpTransport,
    force: bool,
) -> Result<(parse::GrokQuota, Option<String>), String> {
    // Current Grok Build TUI owns its login and returns verified weekly usage
    // via native status/usage commands; legacy CLI falls back to ACP billing.
    #[cfg(not(test))]
    {
        let _ = transport;
        let directory = crate::client_accounts::managed::profile_directory(None, "GROK_HOME", ".grok")?;
        if crate::platforms::grok::is_unified_build_installed(&directory) {
            let native = crate::platforms::grok::read_native_display_quota(&directory, force)?;
            let quota = parse::GrokQuota {
                plan: native.plan,
                percent: native.percent,
                period: Some("USAGE_PERIOD_TYPE_WEEKLY".into()),
                cycle_end: native.cycle_end,
                ..parse::GrokQuota::default()
            };
            return Ok((quota, native.email));
        }
        let (billing, identity) = crate::platforms::grok::read_billing_display(&directory, None)?;
        let parsed = parse::parse_grok_billing(&billing)?;
        if parsed.percent.is_none() { return Err("Grok CLI 未返回可核验的套餐额度，请在官方 /usage 中查看".into()); }
        Ok((parsed, Some(identity.label)))
    }
    #[cfg(test)]
    {
        let _ = force;
        let auth = grok_auth::load(crate::store::now_ms())?;
        fetch_grok_with(transport, &auth)
    }
}

/// Grok CLI 登录和 `cursor||bot` 键无关，换 Cursor 或 Bot 账号时额度整份带着走。
/// 不带走 Cursor 的 `error`，避免旧账号的失败贴到新账号上。
fn carry_on_key_change(old_key: &str, new_key: &str, old: &Snapshot) -> Snapshot {
    let mut blank = Snapshot::loading();
    let old_bot = old_key.split_once("||").map(|(_, b)| b);
    let new_bot = new_key.split_once("||").map(|(_, b)| b);
    if old_bot == new_bot {
        blank.bot_percent = old.bot_percent;
        blank.bot_period_start = old.bot_period_start.clone();
        blank.bot_reset_at = old.bot_reset_at.clone();
        blank.bot_email = old.bot_email.clone();
        blank.bot_account_id = old.bot_account_id.clone();
    }
    let old_cursor = old_key.split_once("||").map(|(c, _)| c);
    let new_cursor = new_key.split_once("||").map(|(c, _)| c);
    if old_cursor == new_cursor {
        blank.account_key = old.account_key.clone();
        blank.email = old.email.clone();
        blank.plan = old.plan.clone();
        blank.used = old.used;
        blank.limit = old.limit;
        blank.percent = old.percent;
        blank.auto_percent = old.auto_percent;
        blank.api_percent = old.api_percent;
        blank.on_demand_used = old.on_demand_used;
        blank.cycle_start = old.cycle_start.clone();
        blank.cycle_end = old.cycle_end.clone();
    }
    blank.grok_email = old.grok_email.clone();
    blank.grok_plan = old.grok_plan.clone();
    blank.grok_used = old.grok_used;
    blank.grok_limit = old.grok_limit;
    blank.grok_percent = old.grok_percent;
    blank.grok_period = old.grok_period.clone();
    blank.grok_cycle_start = old.grok_cycle_start.clone();
    blank.grok_cycle_end = old.grok_cycle_end.clone();
    blank.grok_on_demand_used = old.grok_on_demand_used;
    blank.grok_on_demand_cap = old.grok_on_demand_cap;
    blank.grok_error = old.grok_error.clone();
    blank
}

fn is_transient_quota(err: &str) -> bool {
    err.contains("没问通")
        || err.contains("没有通")
        || err.contains("timeout")
        || err.contains("timed out")
        || err.contains("EOF")
        || err.contains("handshake")
        || err.contains("sending request")
        || err.contains("connection")
}

/// A transport flake must not replace a still-valid cached number with a red error.
fn soften_cached(err: Option<String>, have_number: bool) -> Option<String> {
    match err {
        Some(err) if have_number && is_transient_quota(&err) => None,
        other => other,
    }
}

fn merge_grok(
    snap: &mut Snapshot,
    prev: &Snapshot,
    fetched: Result<(parse::GrokQuota, Option<String>), String>,
) {
    match fetched {
        Ok((quota, email)) => {
            snap.grok_percent = quota.percent;
            snap.grok_used = quota.used;
            snap.grok_limit = quota.limit;
            snap.grok_period = quota.period;
            snap.grok_cycle_start = quota.cycle_start;
            snap.grok_cycle_end = quota.cycle_end;
            snap.grok_on_demand_used = quota.on_demand_used;
            snap.grok_on_demand_cap = quota.on_demand_cap;
            snap.grok_email = email.or_else(|| prev.grok_email.clone());
            snap.grok_plan = quota.plan.or_else(|| prev.grok_plan.clone());
            snap.grok_error = None;
        }
        Err(err) => {
            snap.grok_error = soften_cached(Some(err), prev.grok_percent.is_some());
        }
    }
}

/// Keep last good numbers on failure; Cursor plan and Bot sand quotas are independent.
fn apply(
    prev: &Snapshot,
    fetched: Result<
        (
            Result<ParsedQuota, String>,
            Option<String>,
            Result<SandQuota, String>,
        ),
        String,
    >,
    now: i64,
) -> Snapshot {
    match fetched {
        Ok((parsed_res, email, sand_res)) => {
            let mut snap = prev.clone();
            snap.updated_at = now;
            snap.email = email.or_else(|| prev.email.clone());
            let summary_err = match parsed_res {
                Ok(parsed) => {
                    snap.plan = parsed.plan;
                    snap.used = parsed.used;
                    snap.limit = parsed.limit;
                    snap.percent = parsed.percent;
                    snap.auto_percent = parsed.auto_percent;
                    snap.api_percent = parsed.api_percent;
                    snap.on_demand_used = parsed.on_demand_used;
                    snap.cycle_start = parsed.cycle_start;
                    snap.cycle_end = parsed.cycle_end;
                    None
                }
                Err(err) => Some(err),
            };
            let sand_err = match sand_res {
                Ok(sand) => {
                    snap.bot_percent = sand.percent;
                    snap.bot_period_start = sand.period_start;
                    snap.bot_reset_at = sand.reset_at;
                    None
                }
                Err(err) => Some(err),
            };
            snap.error = soften_cached(
                summary_err,
                snap.percent.is_some() || prev.percent.is_some(),
            );
            snap.bot_error = soften_cached(
                sand_err,
                snap.bot_percent.is_some() || prev.bot_percent.is_some(),
            );
            snap
        }
        Err(err) => {
            if prev.percent.is_some() || prev.used.is_some() || prev.bot_percent.is_some() {
                let mut kept = prev.clone();
                kept.updated_at = now;
                kept.error = Some(err);
                kept
            } else {
                let mut snap = prev.clone();
                snap.used = None;
                snap.limit = None;
                snap.percent = None;
                snap.auto_percent = None;
                snap.api_percent = None;
                snap.on_demand_used = None;
                snap.updated_at = now;
                snap.error = Some(err);
                snap
            }
        }
    }
}

pub(crate) fn cursor_account_key() -> Result<String, String> {
    auth::resolve_selected_auth().map(|(key, _)| key)
}

pub(crate) fn cursor_quota_fresh() -> Result<(String, ParsedQuota), String> {
    let (key, auth) = auth::resolve_selected_auth()?;
    let parsed = fetch_summary(&ReqwestTransport, &auth)?;
    Ok((key, parsed))
}

/// Explicit repair bypasses the polling cache and returns the verified result.
#[tauri::command]
pub async fn linger_chatgpt_quota_refresh() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        chatgpt::refresh_now();
        cached_json()
    }).await.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn linger_antigravity_quota_refresh() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        refresh_antigravity_now();
        cached_json()
    }).await.map_err(|error| error.to_string())
}

/// Refresh only the requested provider. The Grok Build compatibility slot
/// deliberately returns unavailable without inspecting old Cursor credentials.
fn refresh_provider(engine: &str, antigravity: impl FnOnce(), grok: impl FnOnce()) -> Result<(), String> {
    match engine {
        "antigravity" => antigravity(),
        "grok" => grok(),
        "cursor" => (),
        _ => return Err("当前客户端不支持此额度刷新".into()),
    }
    Ok(())
}

#[tauri::command]
pub async fn linger_provider_quota_refresh(engine: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        refresh_provider(&engine, refresh_antigravity_now, refresh_grok_display_now)?;
        Ok(cached_json())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn linger_chatgpt_reset_credit(
    store: tauri::State<'_, crate::store::Store>,
    phone: tauri::State<'_, crate::mobile::MobileState>,
    payload: chatgpt_reset::Request,
) -> Result<Value, String> {
    let directory = store.dir().to_owned();
    let caller = chatgpt_reset::Caller {
        pairing: phone.reset_pairing(),
        phone: None,
        relay_generation: None,
    };
    tauri::async_runtime::spawn_blocking(move || chatgpt_reset::request(directory, caller, payload))
        .await.map_err(|_| "重置卡操作暂不可用".to_owned())?
}

/// Optional `{ "email" | "accountKey" | "userId": "..." }` selects that saved account
/// (from account.json) and returns its cached quota, fetching immediately if missing.
#[tauri::command]
pub fn linger_account_quota(payload: Option<Value>) -> Result<Value, String> {
    if let Some(payload) = payload.as_ref() {
        let want = payload
            .get("accountKey")
            .or_else(|| payload.get("userId"))
            .or_else(|| payload.get("email"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(want) = want {
            if let Some(entry) = auth::read_account_file_entries().into_iter().find(|e| {
                e.key() == want
                    || e.user_id == want
                    || e.email
                        .as_ref()
                        .map(|m| m.eq_ignore_ascii_case(want))
                        .unwrap_or(false)
            }) {
                let key = entry.key();
                let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
                let need_fetch = guard.selected_key != key
                    || !guard.by_account.contains_key(&key)
                    || guard
                        .by_account
                        .get(&key)
                        .map(|s| {
                            s.percent.is_none() && s.bot_percent.is_none() && s.error.is_some()
                        })
                        .unwrap_or(true);
                guard.selected_key = key.clone();
                drop(guard);
                if need_fetch {
                    let transport = ReqwestTransport;
                    let _ = refresh_once(&transport);
                    crate::bridge::request_state_push();
                }
            }
        }
    }
    Ok(cached_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_keeps_previous_percent() {
        let prev = Snapshot {
            email: Some("a@b.c".into()),
            plan: Some("pro".into()),
            used: Some(10),
            limit: Some(100),
            percent: Some(10),
            auto_percent: Some(8),
            api_percent: Some(12),
            bot_percent: Some(3),
            grok_percent: Some(8),
            updated_at: 1,
            ..Snapshot::default()
        };
        let next = apply(&prev, Err("登录凭证已失效（HTTP 401）".into()), 2);
        assert_eq!(next.percent, Some(10));
        assert_eq!(next.bot_percent, Some(3));
        assert_eq!(next.used, Some(10));
        assert_eq!(next.grok_percent, Some(8));
        assert!(next.grok_error.is_none());
        assert_eq!(next.error.as_deref(), Some("登录凭证已失效（HTTP 401）"));
    }

    #[test]
    fn success_clears_error_and_visible_change_is_detected() {
        let prev = Snapshot::loading();
        let parsed = ParsedQuota {
            plan_percent: Some(73.3),
            plan: Some("pro".into()),
            used: Some(1466),
            limit: Some(2000),
            percent: Some(73),
            auto_percent: Some(41),
            api_percent: Some(100),
            on_demand_used: Some(1),
            on_demand_enabled: Some(true),
            on_demand_limit: None,
            on_demand_remaining: None,
            cycle_start: Some("2026-08-25T00:00:00.000Z".into()),
            cycle_end: Some("2026-09-25T00:00:00.000Z".into()),
        };
        let sand = Ok(SandQuota {
            percent: Some(0),
            period_start: Some("2026-09-24T00:00:00Z".into()),
            reset_at: Some("2026-10-01T00:00:00Z".into()),
        });
        let next = apply(&prev, Ok((Ok(parsed), Some("a@b.c".into()), sand)), 5);
        assert!(next.error.is_none());
        assert!(!prev.visible_same(&next));
        assert_eq!(next.percent, Some(73));
        assert_eq!(next.bot_percent, Some(0));
        assert_eq!(next.bot_reset_at.as_deref(), Some("2026-10-01T00:00:00Z"));
    }

    #[test]
    fn summary_fail_still_applies_sand_bot_quota() {
        let prev = Snapshot::loading();
        let sand = Ok(SandQuota {
            percent: Some(42),
            period_start: Some("2026-09-24T00:00:00Z".into()),
            reset_at: Some("2026-10-01T00:00:00Z".into()),
        });
        let next = apply(
            &prev,
            Ok((Err("summary HTTP 500".into()), Some("a@b.c".into()), sand)),
            9,
        );
        assert_eq!(next.bot_percent, Some(42));
        assert_eq!(next.email.as_deref(), Some("a@b.c"));
        assert_eq!(next.percent, None);
        assert!(next.error.as_deref().unwrap_or("").contains("500"));
    }

    #[test]
    fn sand_fail_keeps_summary_and_surfaces_when_no_bot() {
        let prev = Snapshot::loading();
        let parsed = ParsedQuota {
            plan_percent: Some(10.0),
            plan: Some("pro".into()),
            used: Some(10),
            limit: Some(100),
            percent: Some(10),
            auto_percent: None,
            api_percent: None,
            on_demand_used: None,
            on_demand_enabled: None,
            on_demand_limit: None,
            on_demand_remaining: None,
            cycle_start: None,
            cycle_end: None,
        };
        let next = apply(
            &prev,
            Ok((
                Ok(parsed),
                Some("a@b.c".into()),
                Err("Bot sand timeout".into()),
            )),
            11,
        );
        assert_eq!(next.percent, Some(10));
        assert_eq!(next.bot_percent, None);
        assert!(next.error.is_none());
        assert!(next.bot_error.as_deref().unwrap_or("").contains("Bot"));
    }

    #[test]
    fn grok_billing_request_uses_cli_headers_and_parses_percent() {
        use crate::refund::http::testing::FakeTransport;
        use crate::refund::http::{HttpResponse, Method};

        let body = r#"{"creditUsagePercent":8.0,"onDemandCap":{"val":0},"onDemandUsed":{"val":0}}"#;
        let transport = FakeTransport::new(vec![HttpResponse::ok(200, body)]);
        let auth = grok_auth::GrokAuth {
            token: "test-token-not-real".into(),
            email: Some("k@example.com".into()),
        };
        let (quota, email) = fetch_grok_with(&transport, &auth).unwrap();
        assert_eq!(quota.percent, Some(8));
        assert_eq!(email.as_deref(), Some("k@example.com"));
        let reqs = transport.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, Method::Get);
        assert_eq!(reqs[0].url, GROK_BILLING_URL);
        assert_eq!(
            reqs[0].headers.get("Authorization").map(String::as_str),
            Some("Bearer test-token-not-real")
        );
        assert_eq!(
            reqs[0].headers.get("X-XAI-Token-Auth").map(String::as_str),
            Some("xai-grok-cli")
        );
        assert!(!reqs[0].headers.contains_key("Cookie"));
    }

    #[test]
    fn grok_401_asks_for_login_without_the_token() {
        use crate::refund::http::testing::FakeTransport;
        use crate::refund::http::HttpResponse;

        let transport = FakeTransport::new(vec![HttpResponse::ok(401, r#"{"error":"no"}"#)]);
        let auth = grok_auth::GrokAuth {
            token: "test-token-not-real".into(),
            email: None,
        };
        let err = fetch_grok_with(&transport, &auth).unwrap_err();
        assert_eq!(err, "Grok 登录已失效，请运行 grok login");
        assert!(!err.contains("test-token-not-real"));
    }

    #[test]
    fn merge_failure_keeps_grok_percent_and_leaves_cursor_error() {
        let prev = Snapshot {
            percent: Some(1),
            grok_percent: Some(8),
            ..Snapshot::default()
        };
        let mut snap = prev.clone();
        snap.error = Some("cursor down".into());
        merge_grok(
            &mut snap,
            &prev,
            Err("Grok 登录已过期，请运行 grok login".into()),
        );
        assert_eq!(snap.grok_percent, Some(8));
        assert_eq!(
            snap.grok_error.as_deref(),
            Some("Grok 登录已过期，请运行 grok login")
        );
        assert_eq!(snap.error.as_deref(), Some("cursor down"));
    }

    #[test]
    fn merge_success_clears_stale_percent_and_keeps_email_plan() {
        let prev = Snapshot {
            grok_email: Some("old@x.ai".into()),
            grok_plan: Some("GrokBuild".into()),
            grok_percent: Some(8),
            grok_error: Some("stale".into()),
            error: Some("cursor".into()),
            ..Snapshot::default()
        };
        let mut snap = prev.clone();
        merge_grok(&mut snap, &prev, Ok((parse::GrokQuota::default(), None)));
        assert_eq!(snap.grok_percent, None);
        assert_eq!(snap.grok_email.as_deref(), Some("old@x.ai"));
        assert_eq!(snap.grok_plan.as_deref(), Some("GrokBuild"));
        assert!(snap.grok_error.is_none());
        assert_eq!(snap.error.as_deref(), Some("cursor"));
    }

    #[test]
    fn key_change_always_copies_grok_half() {
        let old = Snapshot {
            email: Some("cursor@x".into()),
            percent: Some(4),
            bot_percent: Some(9),
            grok_percent: Some(8),
            grok_error: Some("keep".into()),
            error: Some("do not copy".into()),
            ..Snapshot::default()
        };
        let next = carry_on_key_change("old-cursor||old-bot", "new-cursor||new-bot", &old);
        assert_eq!(next.grok_percent, Some(8));
        assert_eq!(next.grok_error.as_deref(), Some("keep"));
        assert!(next.error.is_none());
        assert!(next.percent.is_none());
        assert!(next.bot_percent.is_none());
        assert!(next.email.is_none());
    }

    #[test]
    fn key_change_keeps_bot_when_only_bot_half_matches() {
        let old = Snapshot {
            bot_percent: Some(9),
            percent: Some(4),
            grok_percent: Some(8),
            ..Snapshot::default()
        };
        let next = carry_on_key_change("a||same", "b||same", &old);
        assert_eq!(next.bot_percent, Some(9));
        assert!(next.percent.is_none());
        assert_eq!(next.grok_percent, Some(8));
    }

    #[test]
    fn provider_refresh_dispatch_isolated_and_grok_build_unknown() {
        use std::cell::Cell;
        let antigravity = Cell::new(0);
        let grok = Cell::new(0);
        let refresh = |engine| refresh_provider(engine, || antigravity.set(antigravity.get()+1), || grok.set(grok.get()+1));
        refresh("cursor").unwrap();
        assert_eq!((antigravity.get(),grok.get()),(0,0));
        refresh("grok").unwrap();
        assert_eq!((antigravity.get(),grok.get()),(0,1));
        refresh("antigravity").unwrap();
        assert_eq!((antigravity.get(),grok.get()),(1,1));
        assert!(refresh("grok-bot").is_err());
        let unavailable = grok_build_display();
        assert_eq!(unavailable["status"],"unavailable");
        assert!(unavailable.get("percent").is_none());
        assert_eq!(unavailable["usageUrl"],"https://grok.com/dashboard/usage");
    }

    #[test]
    fn to_json_includes_grok_percent() {
        let snap = Snapshot {
            grok_percent: Some(8),
            ..Snapshot::default()
        };
        assert_eq!(snap.to_json()["grokPercent"], 8);
    }
}

/// Fresh, merged read for unattended dispatch; never returns a failed historical snapshot.
pub(crate) fn chatgpt_fresh() -> Result<Value,String> {
    #[cfg(debug_assertions)]if let Some(mut value)=AUTONOMY_TEST_QUOTA.get_or_init(Default::default).lock().map_err(|_|"test_quota_lock")?.clone(){
        if let Some(error)=value["error"].as_str(){return Err(error.into());}
        if value["refreshAtRead"]==true{value["updatedAt"]=serde_json::json!(crate::store::now_ms());value.as_object_mut().unwrap().remove("refreshAtRead");}return Ok(value);
    }
    chatgpt::fresh_json()
}
#[cfg(debug_assertions)]static AUTONOMY_TEST_QUOTA:std::sync::OnceLock<std::sync::Mutex<Option<Value>>>=std::sync::OnceLock::new();
#[cfg(debug_assertions)]pub(crate) fn set_autonomy_test_quota(value:Value){*AUTONOMY_TEST_QUOTA.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner())=if value.is_null(){None}else{Some(value)};}

pub(crate) fn chatgpt_cached() -> Value {
    #[cfg(debug_assertions)]
    if let Some(value)=AUTONOMY_TEST_QUOTA.get_or_init(Default::default).lock().ok().and_then(|v|v.clone()) {
        return value;
    }
    chatgpt::cached_json()
}

pub(crate) use chatgpt_native::read_identity_with as read_chatgpt_identity_with;

/// Authorization may reuse an identity only while its login stamp is current.
/// Other credential stores must answer a new identity read for each decision.
pub(crate) fn chatgpt_execution_identity() -> Value {
    #[cfg(debug_assertions)]
    if let Some(value) = AUTONOMY_TEST_QUOTA.get_or_init(Default::default).lock().ok().and_then(|v| v.clone()) {
        return value.get("currentIdentity").cloned().unwrap_or(value);
    }
    chatgpt::execution_identity()
}

/// Fast identity proof for passive list projections. Unmonitored snapshots are
/// only shown by an explicit, authorized autonomy status read.
pub(crate) fn chatgpt_pinned_identity() -> Value {
    #[cfg(debug_assertions)]
    if let Some(value) = AUTONOMY_TEST_QUOTA.get_or_init(Default::default).lock().ok().and_then(|v| v.clone()) {
        return if value.get("currentIdentity").is_some() { Value::Null } else { value };
    }
    chatgpt::pinned_identity().unwrap_or(Value::Null)
}

pub(crate) fn refresh_chatgpt_after_account_switch(user_id: Option<&str>, account_id: Option<&str>) {
    chatgpt::invalidate_and_refresh_for_switch(user_id, account_id);
}
