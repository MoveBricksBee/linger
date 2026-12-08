//! 桌面设置里的中继账号。密码只放在这一次发往中继的请求里，不写 settings.json。

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::mobile;
use crate::store::Store;

fn relay_base(app: &AppHandle) -> Result<String, String> {
    Ok(app.state::<crate::account_vault::AccountVault>().snapshot()?.relay_origin)
}

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client: {e}"))
}

fn request_json(
    get: bool,
    url: &str,
    body: Option<Value>,
    bearer: Option<String>,
) -> Result<Value, String> {
    let http = client()?;
    let mut builder = if get { http.get(url) } else { http.post(url) };
    if let Some(body) = body {
        builder = builder.json(&body);
    }
    if let Some(token) = bearer {
        builder = builder.bearer_auth(token);
    }
    let response = builder.send().map_err(|e| format!("中继没有连上: {e}"))?;
    let status = response.status();
    let text = response.text().unwrap_or_default();
    let parsed: Value =
        serde_json::from_str(&text).unwrap_or_else(|_| json!({ "ok": false, "error": text }));
    if !status.is_success() {
        let err = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("请求没有成功");
        return Err(if status.is_client_error() {
            format!("request_rejected: {err}")
        } else {
            "network: 中继请求未完成".into()
        });
    }
    Ok(parsed)
}

fn freeze(app: &AppHandle) {
    if let Some(state) = app.try_state::<mobile::MobileState>() {
        state.pause_account();
    }
    crate::quick_commands::pause_account(app);
}

fn finish(app: &AppHandle, refresh: bool) {
    use tauri::Emitter;
    let vault = app.state::<crate::account_vault::AccountVault>();
    if !vault.ready() {
        freeze(app);
    } else if refresh {
        mobile::apply_from_settings(app);
        crate::quick_commands::on_account_changed(app);
    }
    let _ = app.emit("linger:accounts", vault.metadata());
    crate::bridge::request_state_push();
}

async fn account_operation<F>(app: AppHandle, work: F) -> Result<Value, String>
where
    F: FnOnce(&AppHandle, &crate::account_vault::AccountVault, &Store) -> Result<Value, String>
        + Send
        + 'static,
{
    block(move || {
        let vault = app.state::<crate::account_vault::AccountVault>();
        let _operation = vault.operation()?;
        if !vault.ready() {
            return Err("recovery_required: 请先恢复账号状态".into());
        }
        if vault.snapshot()?.remote_intent.is_some() {
            return Err("remote_result_unknown: 请先核验上一次账号操作".into());
        }
        let before = vault.snapshot()?.projection();
        let result = work(&app, &vault, &app.state::<Store>());
        if result.is_err() {
            if let Ok(mut data) = vault.snapshot() {
                if data.remote_intent.is_some() {
                    if result
                        .as_ref()
                        .err()
                        .is_some_and(|error| error.starts_with("request_rejected:"))
                    {
                        data.remote_intent = None;
                        if vault.save_directory(data).is_err() {
                            vault.suspend(&app.state::<Store>());
                        }
                    } else if data.remote_intent.as_ref().is_some_and(|intent| {
                        intent.account_id.is_some() && intent.account_id == data.active_account_id
                    }) {
                        vault.suspend(&app.state::<Store>());
                    }
                }
            }
        }
        let changed = vault
            .snapshot()
            .map(|data| data.projection() != before)
            .unwrap_or(true)
            || app
                .try_state::<mobile::MobileState>()
                .is_some_and(|state| state.account_paused());
        finish(&app, changed);
        result
    })
    .await
}

fn identity(origin:&str,token: &str) -> Result<Value, String> {
    let response = client()?
        .get(format!("{origin}/_account/me"))
        .bearer_auth(token)
        .send()
        .map_err(|_| "network: 身份检查未完成，请稍后重试")?;
    let status = response.status().as_u16();
    let body: Value = response.json().map_err(|_| "network: 身份检查响应无效")?;
    if status == 404 {
        return Err("server_upgrade_required: 中继服务需要升级".into());
    }
    if status == 401 || status == 403 {
        return Err("credential_invalid: 保存的登录态已失效，请重新登录".into());
    }
    if status != 200 {
        return Err("network: 暂时无法检查登录态".into());
    }
    if body["kind"] != "desktop"
        || body["userId"].as_str().unwrap_or_default().is_empty()
        || body["email"].as_str().unwrap_or_default().is_empty()
    {
        return Err("identity_mismatch: 返回的设备身份无效".into());
    }
    Ok(body)
}

fn begin_remote(
    vault: &crate::account_vault::AccountVault,
    kind: &str,
    id: Option<String>,
    email: &str,
) -> Result<(), String> {
    let mut data = vault.snapshot()?;
    data.remote_intent = Some(crate::account_vault::RemoteIntent {
        operation_id: mobile::generate_token()?,
        kind: kind.into(),
        account_id: id,
        email: email.into(),
        result_account: None,
    });
    vault.save_directory(data)
}

fn activate(
    app: &AppHandle,
    vault: &crate::account_vault::AccountVault,
    store: &Store,
    data: crate::account_vault::VaultData,
) -> Result<(), String> {
    freeze(app);
    vault.activate(store, data)
}

fn save_login(
    app: &AppHandle,
    vault: &crate::account_vault::AccountVault,
    store: &Store,
    parsed: Value,
    repair: Option<&str>,
) -> Result<Value, String> {
    let token = token_of(&parsed)?;
    let user = parsed["userId"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or("identity_missing")?
        .to_string();
    let email = parsed["email"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or("identity_missing")?
        .to_string();
    if parsed["kind"] != "desktop" {
        return Err("identity_mismatch".into());
    }
    let mut data = vault.snapshot()?;
    if let Some(id) = repair {
        let target = data
            .accounts
            .iter()
            .find(|a| a.id == id)
            .ok_or("account_not_found")?;
        if target.user_id.as_deref().is_some_and(|id| id != user) || target.email != email {
            return Err("identity_mismatch: 请登录所选账号".into());
        }
    }
    let old_target = data
        .accounts
        .iter()
        .find(|a| a.user_id.as_deref() == Some(&user) || a.user_id.is_none() && a.email == email)
        .map(|a| a.id.clone());
    let id = old_target.unwrap_or(mobile::generate_token()?);
    let account = if let Some(account) = data.accounts.iter_mut().find(|a| a.id == id) {
        account
    } else {
        data.accounts.push(crate::account_vault::Account {
            id: id.clone(),
            user_id: None,
            email: email.clone(),
            label: String::new(),
            credential: String::new(),
            status: "saved".into(),
            last_used_at: 0,
            last_validated_at: None,
        });
        data.accounts.last_mut().unwrap()
    };
    account.user_id = Some(user);
    account.email = email;
    account.credential = token;
    account.status = "saved".into();
    account.last_validated_at = Some(crate::store::now_ms());
    account.last_used_at = crate::store::now_ms();
    let returned_account = account.clone();
    let mut recorded = vault.snapshot()?;
    if let Some(intent) = recorded.remote_intent.as_mut() {
        intent.result_account = Some(returned_account);
    }
    vault.save_directory(recorded)?;
    data.remote_intent = None;
    // Persist a newly added inactive credential before attempting activation.
    // A failed activation can retain B in the directory without affecting A.
    if data.active_account_id.as_deref() != Some(&id) {
        data.revision += 1;
        vault.save_directory(data.clone())?;
        if repair.is_some() {
            return Ok(vault.metadata());
        }
    }
    data.active_account_id = Some(id);
    activate(app, vault, store, data)?;
    Ok(vault.metadata())
}

async fn block<F>(work: F) -> Result<Value, String>
where
    F: FnOnce() -> Result<Value, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| format!("账号请求中断: {e}"))?
}

fn token_of(parsed: &Value) -> Result<String, String> {
    parsed
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "中继没有返回会话".into())
}

#[tauri::command(async)]
pub async fn mobile_account_captcha(app: AppHandle) -> Result<Value, String> {
    let base = relay_base(&app)?;
    block(move || request_json(true, &format!("{base}/_account/captcha"), None, None)).await
}

#[tauri::command(async)]
pub async fn mobile_account_send_code(
    app: AppHandle,
    email: String,
    captcha_id: String,
    captcha: String,
    purpose: String,
) -> Result<Value, String> {
    let base = relay_base(&app)?;
    let path = match purpose.as_str() {
        "register" => "/_account/register/email",
        "reset" => "/_account/forgot",
        _ => return Err("未知的发码用途".into()),
    };
    let email = email.trim().to_string();
    block(move || {
        request_json(
            false,
            &format!("{base}{path}"),
            Some(json!({
                "email": email,
                "captchaId": captcha_id,
                "captcha": captcha,
            })),
            None,
        )
    })
    .await
}

#[tauri::command]
pub fn mobile_account_list(app: AppHandle) -> Value {
    app.state::<crate::account_vault::AccountVault>().metadata()
}

#[tauri::command(async)]
pub async fn mobile_account_set_label(
    app: AppHandle,
    account_id: String,
    label: String,
) -> Result<Value, String> {
    account_operation(app, move |_, vault, _| {
        let label = label.trim();
        if label.chars().count() > 60 {
            return Err("备注最多 60 字".into());
        }
        let mut data = vault.snapshot()?;
        data.accounts
            .iter_mut()
            .find(|row| row.id == account_id)
            .ok_or("account_not_found")?
            .label = label.into();
        data.revision += 1;
        vault.save_directory(data)?;
        Ok(vault.metadata())
    })
    .await
}

#[tauri::command(async)]
pub async fn mobile_account_refresh_identity(app: AppHandle) -> Result<Value, String> {
    account_operation(app, move |app, vault, store| {
        let mut data = vault.snapshot()?;
        let Some(account) = data.active().cloned() else {
            return Ok(vault.metadata());
        };
        if account.user_id.is_some() {
            return Ok(vault.metadata());
        }
        match identity(&data.relay_origin,&account.credential) {
            Ok(me) => {
                let row = data
                    .accounts
                    .iter_mut()
                    .find(|row| row.id == account.id)
                    .ok_or("account_not_found")?;
                if !row.email.is_empty() && row.email != me["email"].as_str().unwrap() {
                    return Err("identity_mismatch".into());
                }
                row.user_id = Some(me["userId"].as_str().unwrap().into());
                row.email = me["email"].as_str().unwrap().into();
                row.last_validated_at = Some(crate::store::now_ms());
                if data.projection() != vault.snapshot()?.projection() {
                    activate(app, vault, store, data)?;
                } else {
                    data.revision += 1;
                    vault.save_directory(data)?;
                }
                mobile::apply_from_settings(app);
                crate::quick_commands::on_account_changed(app);
                Ok(vault.metadata())
            }
            Err(error) if error.starts_with("credential_invalid:") => {
                let row = data
                    .accounts
                    .iter_mut()
                    .find(|row| row.id == account.id)
                    .ok_or("account_not_found")?;
                row.credential.clear();
                row.status = "reauth_required".into();
                data.active_account_id = None;
                activate(app, vault, store, data)?;
                Ok(vault.metadata())
            }
            Err(error) => Err(error),
        }
    })
    .await
}

#[tauri::command(async)]
pub async fn mobile_account_switch(app: AppHandle, account_id: String) -> Result<Value, String> {
    account_operation(app, move |app, vault, store| {
        let mut data = vault.snapshot()?;
        if data.active_account_id.as_deref() == Some(&account_id) {
            return Ok(vault.metadata());
        }
        let account = data
            .accounts
            .iter_mut()
            .find(|a| a.id == account_id)
            .ok_or("account_not_found")?;
        if account.credential.is_empty() {
            return Err("credential_invalid: 请重新登录此账号".into());
        }
        let me = match identity(&data.relay_origin,&account.credential) {
            Ok(me) => me,
            Err(error) => {
                if error.starts_with("credential_invalid:") {
                    account.status = "reauth_required".into();
                    data.revision += 1;
                    vault.save_directory(data)?;
                }
                return Err(error);
            }
        };
        let user = me["userId"].as_str().unwrap();
        let email = me["email"].as_str().unwrap();
        if account.user_id.as_deref().is_some_and(|id| id != user)
            || !account.email.is_empty() && account.email != email
        {
            return Err("identity_mismatch".into());
        }
        account.user_id = Some(user.into());
        account.email = email.into();
        account.status = "saved".into();
        account.last_validated_at = Some(crate::store::now_ms());
        account.last_used_at = crate::store::now_ms();
        data.active_account_id = Some(account_id);
        activate(app, vault, store, data)?;
        Ok(vault.metadata())
    })
    .await
}

#[tauri::command(async)]
pub async fn mobile_account_register(
    app: AppHandle,
    email: String,
    password: String,
    email_code: String,
) -> Result<Value, String> {
    account_operation(app, move |app, vault, store| {
        let email = email.trim().to_lowercase();
        begin_remote(vault, "register", None, &email)?;
        let parsed = request_json(
            false,
            &format!("{}/_account/register", vault.snapshot()?.relay_origin),
            Some(
                json!({"email":email,"password":password,"emailCode":email_code,"kind":"desktop","deviceId":vault.snapshot()?.workspace_id,"deviceName":std::env::var("COMPUTERNAME").or_else(|_|std::env::var("HOSTNAME")).unwrap_or_else(|_|"Linger".into())}),
            ),
            None,
        )?;
        save_login(app, vault, store, parsed, None)
    })
    .await
}

#[tauri::command(async)]
pub async fn mobile_account_login(
    app: AppHandle,
    email: String,
    password: String,
    account_id: Option<String>,
) -> Result<Value, String> {
    account_operation(app, move |app, vault, store| {
        let email = email.trim().to_lowercase();
        let id = vault
            .snapshot()?
            .accounts
            .iter()
            .find(|a| a.email == email)
            .map(|a| a.id.clone());
        begin_remote(vault, "login", id, &email)?;
        let parsed = request_json(
            false,
            &format!("{}/_account/login", vault.snapshot()?.relay_origin),
            Some(json!({"email":email,"password":password,"kind":"desktop","deviceId":vault.snapshot()?.workspace_id,"deviceName":std::env::var("COMPUTERNAME").or_else(|_|std::env::var("HOSTNAME")).unwrap_or_else(|_|"Linger".into())})),
            None,
        )?;
        save_login(app, vault, store, parsed, account_id.as_deref())
    })
    .await
}

async fn forget_account(
    app: AppHandle,
    account_id: Option<String>,
    remove: bool,
) -> Result<Value, String> {
    account_operation(app, move |app, vault, store| {
        let mut data = vault.snapshot()?;
        let Some(id) = account_id.or_else(|| data.active_account_id.clone()) else {
            return Ok(vault.metadata());
        };
        let account = data
            .accounts
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or("account_not_found")?;
        begin_remote(
            vault,
            if remove { "remove" } else { "logout" },
            Some(id.clone()),
            &account.email,
        )?;
        if data.active_account_id.as_deref() == Some(&id) {
            freeze(app);
        }
        let revoked = account.credential.is_empty()
            || request_json(
                false,
                &format!("{}/_account/logout", vault.snapshot()?.relay_origin),
                Some(json!({})),
                Some(account.credential),
            )
            .is_ok();
        data.remote_intent = None;
        if remove {
            data.accounts.retain(|a| a.id != id);
        } else if let Some(a) = data.accounts.iter_mut().find(|a| a.id == id) {
            a.credential.clear();
            a.status = "reauth_required".into();
        }
        if data.active_account_id.as_deref() == Some(&id) {
            data.active_account_id = None;
            activate(app, vault, store, data)?;
        } else {
            data.revision += 1;
            vault.save_directory(data)?;
        }
        let mut result = vault.metadata();
        result["revoked"] = json!(revoked);
        if !revoked {
            result["warning"] = json!("仅已从本机清除登录态，服务端撤销未确认");
        }
        Ok(result)
    })
    .await
}

#[tauri::command(async)]
pub async fn mobile_account_logout(
    app: AppHandle,
    account_id: Option<String>,
) -> Result<Value, String> {
    forget_account(app, account_id, false).await
}
#[tauri::command(async)]
pub async fn mobile_account_remove(app: AppHandle, account_id: String) -> Result<Value, String> {
    forget_account(app, Some(account_id), true).await
}

#[tauri::command(async)]
pub async fn mobile_account_change_password(
    app: AppHandle,
    password: String,
    next: String,
) -> Result<Value, String> {
    account_operation(app, move |_, vault, _| {
        let data = vault.snapshot()?;
        let account = data.active().ok_or("还没有登录")?;
        request_json(
            false,
            &format!("{}/_account/password", vault.snapshot()?.relay_origin),
            Some(json!({"password":password,"next":next})),
            Some(account.credential.clone()),
        )?;
        Ok(vault.metadata())
    })
    .await
}

#[tauri::command(async)]
pub async fn mobile_account_reset(
    app: AppHandle,
    email: String,
    email_code: String,
    password: String,
) -> Result<Value, String> {
    account_operation(app, move |app, vault, store| {
        let email = email.trim().to_lowercase();
        let mut data = vault.snapshot()?;
        let id = data
            .accounts
            .iter()
            .find(|a| a.email == email)
            .map(|a| a.id.clone());
        begin_remote(vault, "reset", id.clone(), &email)?;
        request_json(
            false,
            &format!("{}/_account/reset", vault.snapshot()?.relay_origin),
            Some(json!({"email":email,"emailCode":email_code,"password":password})),
            None,
        )?;
        data.remote_intent = None;
        if let Some(a) = data
            .accounts
            .iter_mut()
            .find(|a| Some(&a.id) == id.as_ref())
        {
            a.credential.clear();
            a.status = "reauth_required".into();
        }
        if id.is_some() && data.active_account_id == id {
            data.active_account_id = None;
            activate(app, vault, store, data)?;
        } else {
            data.revision += 1;
            vault.save_directory(data)?;
        }
        Ok(vault.metadata())
    })
    .await
}

#[tauri::command(async)]
pub async fn mobile_account_recover(app: AppHandle) -> Result<Value, String> {
    block(move || {
        let vault = app.state::<crate::account_vault::AccountVault>();
        let _operation = vault.operation()?;
        let store = app.state::<Store>();
        let affects_active = vault
            .snapshot()
            .map(|data| {
                data.remote_intent.as_ref().is_some_and(|intent| {
                    intent.account_id.is_some() && intent.account_id == data.active_account_id
                })
            })
            .unwrap_or(true);
        if !vault.ready() || affects_active {
            freeze(&app);
        }
        let result = vault.resolve_remote_at(&store, |origin,token| match identity(origin,token) {
            Ok(_) => Ok(true),
            Err(error) if error.starts_with("credential_invalid:") => Ok(false),
            Err(error) => Err(error),
        });
        finish(&app, result.is_ok());
        result?;
        Ok(vault.metadata())
    })
    .await
}
#[tauri::command(async)]
pub async fn mobile_relay_select(app:AppHandle,origin:String,operation_id:String,expected_revision:u64)->Result<Value,String>{
    account_operation(app,move|app,vault,store|{freeze(app);vault.select_relay(store,&origin,&operation_id,expected_revision)?;Ok(vault.metadata())}).await
}
