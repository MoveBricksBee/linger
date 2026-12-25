// AUTO-GENERATED main (P0 skeleton). Registers all 157 stub commands.
// Desktop debug builds must not allocate a console when opened from Explorer.
// Diagnostics still go to stderr when launched with redirected handles.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod account_vault;
mod client_accounts;
mod client_account_commands;
mod client_catalog;
mod autochat;
mod artifacts;
mod bridge;
mod busy_auto;
mod commands;
mod dev_teams;
mod host;
mod instructions;
mod cursor_identity;
mod cursor_net;
mod license;
mod legacy_compat;
mod markdown_plain;
mod migrate;
mod mirror;
mod mobile;
mod modes;
mod platforms;
mod quota;
mod quick_commands;
mod refund;
mod reply_sound;
mod reply_toast;
mod screen;
mod single_instance;
mod session_autonomy;
mod session_autonomy_runtime;
mod session_handoff;
mod session_list;
mod store;
#[cfg(feature = "standalone")]
mod standalone_desktop;
mod wait;
mod workflows;
mod viewport;
mod window_chrome;

use std::sync::Arc;

use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

/// 主窗口标签。`bridge` 的 focusWindow 与 `open_authorized_main_window` 都要认它，
/// 拼错一个字母就是「第二个实例悄无声息地退了」。
pub(crate) const MAIN_WINDOW_LABEL: &str = "linger-authorized-main";

pub(crate) fn app_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

#[cfg(feature = "standalone")]
fn main() {
    standalone_desktop::run();
}

#[cfg(not(feature = "standalone"))]
fn main() {
    // Historical runs can be repaired without starting or interrupting a client.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--attach-workflow-verification")) {
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        let result = (|| -> workflows::Result<_> {
            let [db, run_id] = args.as_slice() else {
                return Err("usage: --attach-workflow-verification <existing-workflows.db> <run-id>".into());
            };
            let path = std::path::Path::new(db);
            if !path.is_file() { return Err("workflow_database_missing".into()); }
            let repo = workflows::repository::Repository::open(path)?;
            let run = workflows::runtime::attach_saved_verification(&repo, run_id.to_str().ok_or("invalid_run_id")?)?;
            Ok(serde_json::json!({"runId":run.id,"revision":run.revision,"status":run.status,
                "codeSnapshotId":run.code_snapshot_id,"hostVerification":run.verification["status"],
                "executorReportSha256":run.verification["executorReport"]["sha256"]}))
        })();
        match result {
            Ok(receipt) => println!("{receipt}"),
            Err(error) => { eprintln!("{error}"); std::process::exit(1); }
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if let Some(result) = session_autonomy::macos_writer::child_from_args() {
        if let Err(error) = result {
            eprintln!("[macos-writer] {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref()==Some("--dev-team-host") {
        let result=std::env::args_os().nth(2).map(std::path::PathBuf::from).ok_or_else(||"team_host_path".to_string()).and_then(dev_teams::run_host);
        if let Err(error)=result{eprintln!("[team-host] {error}");std::process::exit(1);}return;
    }
    #[cfg(debug_assertions)]
    if let Some(profile)=std::env::args().skip_while(|a|a!="--workflow-host").nth(1){
        if let Err(error)=workflows::harness::run(std::path::PathBuf::from(profile)){eprintln!("[workflow-test] {error}");std::process::exit(1);}return;
    }
    // 注入助手必须在单实例交接之前退出，否则第二个 linger 会被正在跑的窗口吞掉。
    if let Some(code) = platforms::grok_terminal::inject_cli_from_args() {
        std::process::exit(code);
    }
    // A GUI relaunched from a silent turn inherits that turn's environment.
    // Restore the desktop home before Tauri or any Codex consumers start.
    let context = app_context();
    let data_dir = dirs::data_dir().map(|dir| dir.join(&context.config().identifier));
    client_accounts::codex_home::restore_for_desktop(data_dir.as_deref());
    #[cfg(target_os = "macos")]
    apply_macos_system_proxy();
    tauri::Builder::default()
        // 原生文件/文件夹对话框与「用系统默认程序打开」。两者都只从 Rust 侧命令调用，
        // 不暴露给前端 JS，所以 capabilities 里无需追加对应权限。
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        // 「回复到了」的系统通知。同样只从 Rust 侧（`bridge::show_reply_notification`）
        // 调用，前端不碰它的 IPC 命令，所以 capabilities 里也不需要追加权限。
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .expect("cannot resolve app data dir");
            eprintln!("[store] data dir: {}", data_dir.display());
            // identifier 迁至 com.linger.app 之后，老用户的
            // 会话与设置都还在旧目录里。任何人读 data_dir 之前先把它们搬过来。
            // Do not start with an empty profile when adoption fails. Startup
            // would write records into it and turn a retryable error into a skip.
            migrate::adopt_legacy_data_dir(&data_dir).map_err(|error| {
                std::io::Error::new(error.kind(), format!(
                    "Could not migrate Linger's existing profile to {}. Original data was kept; retry after resolving: {error}",
                    data_dir.display()
                ))
            })?;
            // 同 profile 已经有实例在跑就把它叫到前面、自己退出。必须排在所有初始化
            // 之前：两个实例共用一份 sessions.json，各持内存副本、每次整文件覆写，
            // 谁后写谁赢——多活一秒就多一次互相覆盖的机会。
            if single_instance::hand_off_to_running_instance(&data_dir) {
                std::process::exit(0);
            }
            // 退款链的配置与凭证在 refund.json，与 settings.json 分开——
            // 后者是前端契约的镜像、且是导出/同步的候选，凭证不能跟着一起走。
            let refund = Arc::new(refund::RefundRuntime::new(data_dir.clone()));
            refund.set_emitter(Arc::new(commands::TauriEmitter(app.handle().clone())));
            app.manage(refund);

            // 过程镜像：只读 Cursor 的全局库。轮询线程要等到前端真的订阅了才起，
            // 没人看的时候一次查询都不发。
            match mirror::store::SqliteBubbles::default_path() {
                Some(path) => {
                    eprintln!("[mirror] cursor db: {}", path.display());
                    let mirror = Arc::new(mirror::MirrorRuntime::new(Arc::new(
                        mirror::store::SqliteBubbles::new(path.clone()),
                    )));
                    mirror
                        .set_emitter(Arc::new(commands::TauriMirrorEmitter(app.handle().clone())));
                    app.manage(mirror);
                    // 侧栏「回复中」的活性探针。**另起一个 `SqliteBubbles`**：它内部是
                    // 「一条缓存连接 + 一把 Mutex」，与过程镜像共用的话，一次撞上
                    // 3 秒 busy_timeout 的读会把对方一起挡住。
                    app.manage(Arc::new(mirror::liveness::LivenessProbe::new(Arc::new(
                        mirror::store::SqliteBubbles::new(path.clone()),
                    ))));
                    // 会话身份反查。同样另起一条连接：它卡在「等待落盘」前面，
                    // 被别人的慢查询挡住就是消息在桌面上迟迟不出现。
                    app.manage(Arc::new(cursor_identity::IdentityResolver::new(Arc::new(
                        cursor_identity::SqliteTail::new(path),
                    ))));
                }
                None => {
                    let runtime = Arc::new(mirror::MirrorRuntime::new(Arc::new(mirror::store::UnavailableBubbles)));
                    runtime.set_emitter(Arc::new(commands::TauriMirrorEmitter(app.handle().clone())));
                    app.manage(runtime);
                }
            }

            artifacts::init(&data_dir);
            app.manage(store::Store::load(data_dir.clone()));
            if let Err(error)=platforms::decision_registry::initialize(&data_dir){
                eprintln!("[decision] initialization failed: {error}");
            }
            // Account recovery precedes consumers of the compatibility projection.
            app.manage(account_vault::AccountVault::open(&app.state::<store::Store>()));
            app.manage(Arc::new(session_autonomy_runtime::Runtime::open(&data_dir)));
            app.manage(Arc::new(session_handoff::Runtime::open(&data_dir)));
            // Disabled by default; this only stores a path, with no I/O or host.
            app.manage(dev_teams::Runtime::new(data_dir.join("dev-teams").join("teams.db")));
            app.state::<dev_teams::Runtime>().attach(app.handle().clone());
            if matches!(artifacts::repair(&app.state::<store::Store>()), Ok(true)) {
                eprintln!("[artifacts] restored published output links");
            }
            // Workflow data is independent of chat history. Failure disables
            // workflow IPC state, never resets or overwrites the user's chats.
            match workflows::repository::Repository::open(&data_dir.join("workflows.db")) {
                Ok(repo) => {
                    let store = app.state::<store::Store>();
                    if let Err(error) = repo.load_project_groups(&mut store.workflow_groups.write()) {
                        eprintln!("[workflow] project groups unavailable: {error}");
                    }
                    app.manage(repo);
                }
                Err(error) => eprintln!("[workflow] storage unavailable: {error}"),
            }
            app.manage(quick_commands::install(data_dir.clone()));
            quick_commands::boot(app.handle());
            let license_gate = Arc::new(license::LicenseGate::open(data_dir.clone()));
            app.manage(Arc::clone(&license_gate));
            let app_handle = app.handle().clone();
            license_gate.spawn_heartbeat(move || {
                use tauri::Emitter;
                let _ = app_handle.emit_to(MAIN_WINDOW_LABEL, license::ACCESS_CHANGED, ());
            });
            // 右下角回复弹框的卡片栈。必须排在 bridge 起来之前：第一条等待到达时桥接线程就会来取。
            app.manage(reply_toast::ToastState::default());
            commands::ensure_active_workspace_rules();
            // 按 Cursor 库里的对话归属对账一遍：补空的，也纠正被进程级 cwd 盖错的。
            // 幂等，且必须排在 bridge 起来之前——第一条等待到达时章就该已经在位。
            {
                let store = app.state::<store::Store>();
                let reconciled = commands::reconcile_session_workspaces(&store);
                if reconciled > 0 {
                    eprintln!("[reconcile] 校准 {reconciled} 条会话的工作区归属");
                }
                let leftover = commands::reconcile_leftover_mcp_stamps(&store);
                if leftover > 0 {
                    eprintln!("[reconcile] 纠正 {leftover} 条 leftover mcp 工作区章");
                }
                match store.promote_grok_reported_workspaces() {
                    Ok(promoted) if promoted > 0 => {
                        eprintln!("[reconcile] {promoted} 条 Grok 会话升成项目分组");
                    }
                    Ok(_) => {}
                    Err(error) => eprintln!("[reconcile] Grok 分组升级失败: {error}"),
                }
                match commands::restamp_grok_cli_workspaces(&store) {
                    Ok(n) if n > 0 => {
                        eprintln!("[reconcile] 按 Grok CLI 目录重盖 {n} 条会话");
                    }
                    Ok(_) => {}
                    Err(error) => eprintln!("[reconcile] Grok CLI 目录重盖失败: {error}"),
                }
                match store.discard_toolchain_grok_sessions() {
                    Ok(dropped) if dropped > 0 => {
                        eprintln!("[reconcile] 去掉 {dropped} 条落在 src-tauri 的临时 Grok 会话");
                    }
                    Ok(_) => {}
                    Err(error) => eprintln!("[reconcile] 清理 src-tauri 临时会话失败: {error}"),
                }
                let discarded = store.discard_redundant_minted_sessions();
                if discarded > 0 {
                    eprintln!("[reconcile] 回收 {discarded} 条已被真身覆盖的临时号");
                }
                let adopted = store.adopt_minted_by_unique_title();
                if adopted > 0 {
                    eprintln!("[reconcile] 按唯一标题收编 {adopted} 条临时号");
                }
                if let Some(resolver) =
                    app.try_state::<std::sync::Arc<cursor_identity::IdentityResolver>>()
                {
                    let stamped = commands::reconcile_ungrouped_minted(&store, resolver.inner());
                    if stamped > 0 {
                        eprintln!("[reconcile] 按 Cursor 气泡收编 {stamped} 条未归类临时号");
                    }
                }
            }

            let wait_state = wait::WaitState::default();
            // 必须排在桥接开听之前。重连的等待一入队就会覆写 waits.json，
            // 关机前排在后面的等待就没了。
            wait_state.enable_replying_persist(data_dir.join("replying.json"));
            {
                let store = app.state::<store::Store>();
                platforms::grok::restore_persisted_wait_state(&store, &wait_state);
                // Consolidate exact thread aliases before restart watchers can
                // attach independently to the draft and discovery fallback.
                let _ = platforms::chatgpt_identity::reconcile(&store, &wait_state);
            }
            app.manage(wait_state.clone());
            match bridge::start(wait_state.clone(), app.handle().clone()) {
                Ok(server) => {
                    eprintln!(
                        "[bridge] port file {} -> {}",
                        server.port_file.display(),
                        server.port
                    );
                    single_instance::record(&data_dir, server.port);
                    app.manage(server);
                }
                Err(e) => eprintln!("[bridge] startup failed: {e}"),
            }
            // 消费 Settings 里的 agentTimeoutMin / autoRenew / renewBeforeMin /
            // forceRenewMin：等待超时收束 + 自动续期 + 续期计数。
            bridge::spawn_wait_ticker(wait_state.clone(), app.handle().clone());
            // 数据面改动的唯一出口：命令打脏标记，它合并后推 `linger:state`。
            // 前端不轮询会话状态，不推这一帧界面就不会动。
            bridge::spawn_state_emitter(app.handle().clone());
            quota::spawn_refresh();
            // 存量会话缺开场提问时，从 Cursor 库把第一句补回第 0 位。
            bridge::spawn_retrofill(app.handle().clone());

            // AutoChatState holds batch/task/progress; drivers are pushed over the
            // linger-bridge SSE transport below (the linger-ui-style /auto-chat poll
            // server in autochat::server is kept for reference but NOT started, to
            // avoid squatting linger's default 36199 port).
            let auto_chat = autochat::AutoChatState::default();
            app.manage(auto_chat.clone());

            let screen = Arc::new(screen::ScreenRuntime::new());
            screen.set_emitter(Arc::new(commands::TauriScreenEmitter(app.handle().clone())));
            app.manage(screen);

            let linger_bridge = autochat::LingerBridge::default();
            client_accounts::cursor::attach(&linger_bridge);
            match autochat::start_linger_bridge(
                linger_bridge.clone(),
                auto_chat,
                app.handle().clone(),
                autochat::DEFAULT_LINGER_BRIDGE_PORT,
            ) {
                Ok(server) => {
                    eprintln!(
                        "[linger-bridge] http listening on 127.0.0.1:{}",
                        server.port
                    );
                    app.manage(server);
                }
                Err(e) => eprintln!("[linger-bridge] startup failed: {e}"),
            }
            app.manage(linger_bridge);
            // Install workflow ingress before clients can emit their first event.
            workflows::runtime::attach(app.handle());
            let grok = std::sync::Arc::new(platforms::grok::GrokRuntime::new());
            grok.attach(app.handle().clone(), wait_state.clone());
            platforms::grok_bot::attach(app.handle().clone());
            platforms::grok::install(grok.clone());
            app.manage(grok);
            platforms::acp_cli::attach_all(app.handle(), &wait_state);
            platforms::chatgpt_desktop::attach(app.handle().clone());
            platforms::chatgpt_native::attach(app.handle().clone());
            session_autonomy_runtime::attach(app.handle().clone());
            session_handoff::attach(app.handle().clone());
            platforms::antigravity_desktop::attach(app.handle().clone());
            platforms::chatgpt_workspaces::spawn(app.handle().clone());
            platforms::chatgpt_ingress::spawn(app.handle().clone());
            platforms::chatgpt_lifecycle::spawn(app.handle().clone());
            platforms::chatgpt_recovery::spawn(app.handle().clone());
            platforms::chatgpt_decisions::spawn(app.handle().clone());
            platforms::desktop_decisions::spawn(app.handle().clone());
            platforms::decision_registry::spawn_reconciliation(app.handle().clone());
            // Waits and client identities are available before workflow
            // recovery. Recovery marks uncertain turns; it never resends them.
            if let Some(repo) = app.try_state::<workflows::repository::Repository>() {
                if let Err(error) = repo.recover(store::now_ms()) {
                    eprintln!("[workflow] recovery failed: {error}");
                }
            }
            let _ = platforms::antigravity_desktop::sync_sessions_to_store(&app.state::<store::Store>());
            platforms::antigravity_desktop::spawn(app.handle().clone());
            // 等待清单已经在桥接开听前填回。这里只续跑没有等待的用户句，并接上还在回复的文件。
            // 离线时发出去、还没跑起来的那句（例如「review一下」）留在原会话里执行。
            {
                let handle = app.handle().clone();
                let _ = std::thread::Builder::new()
                    .name("linger-grok-resume".into())
                    .spawn(move || {
                        let store = handle.state::<store::Store>();
                        let wait = handle.state::<wait::WaitState>();
                        platforms::grok::resume_after_restart(&store, &wait);
                        platforms::acp_cli::resume_trailing_user_turn(&store, &wait);
                        platforms::chatgpt_desktop::resume_trailing_user_turn(&store, &wait);
                    });
            }
            // 「回复中」的执行谓词轮询（信号层 2）：问已装补丁的 Cursor「这一轮还在
            // 跑吗」。必须排在 linger_bridge manage 之后，线程里 try_state 才拿得到。
            bridge::spawn_replying_status_poller(app.handle().clone());
            workflows::runtime::spawn(app.handle());

            // 批后链：批次全部停靠 → 延时 → 退款 → 查用量 → 按需甄别。
            //
            // 挂在终态钩子上，而不是像从前那样在派发之后就给退款上倒计时。
            // 这推翻了退款链 §4.1 的第一条，理由见
            // `docs/plans/2026-08-04-usage-screening.md` §二：派发后 4 秒撤的是那一刻
            // 之前的扣费，而这一批的绝大部分消耗发生在那之后。
            commands::install_post_batch_chain(app.handle().clone());

            // 手机同步：默认关，开着才 bind（0.0.0.0）——不开就不碰网络，
            // 也就不会一启动就触发 Windows 防火墙弹窗。要排在 Store / WaitState /
            // MirrorRuntime 都 manage 之后：服务线程按需 `state::<…>()` 取它们。
            app.manage(mobile::MobileState::default());
            mobile::apply_from_settings(app.handle());
            // Restored phone messages also need a first attempt when no new
            // desktop send/window release occurs after startup.
            platforms::chatgpt_desktop::dispatch_queued_phone_replies();
            // 关机前还没发出去的代回。过点的当场重判，没过点的接着等。
            {
                let handle = app.handle().clone();
                let _ = std::thread::Builder::new()
                    .name("linger-busy-auto-resume".into())
                    .spawn(move || busy_auto::resume(handle));
            }

            let window_builder = WebviewWindowBuilder::new(
                app,
                MAIN_WINDOW_LABEL,
                WebviewUrl::App("index.html".into()),
            )
            .title("linger")
            .initialization_script(viewport::INIT_SCRIPT)
            .inner_size(1280.0, 820.0)
            // 先藏着建，染完色再露面。DWM 的标题栏色要等一次非客户区重绘才落到画面上，
            // 建完就可见的话，深色主题下能实测到约 600ms 的白栏。
            .visible(false);
            let window = window_chrome::configure(window_builder).build()?;
            // 系统标题栏跟着主题走。这一步必须在 Rust 侧做：窗口显示在前端 JS 跑起来之前，
            // 等前端上报颜色的话白闪躲不掉。
            let theme = app
                .state::<store::Store>()
                .read(|data| data.settings.color_theme.clone());
            commands::titlebar::apply(&window, &theme);
            // apply 内部不会 panic（染不上只记日志），所以 show 一定到得了——否则窗口就永远
            // 不露面了。
            let _ = window.show();
            #[cfg(target_os = "macos")]
            install_macos_window_lifecycle(app.handle(), &window);
            #[cfg(target_os = "macos")]
            spawn_macos_app_nap(app.handle().clone());
            Ok(())
        })
        .invoke_handler(license::guard_desktop(tauri::generate_handler![
            commands::get_client_inventory,
            commands::set_default_client_variant,
            commands::check_client_versions,
            commands::update_client_installation,
            commands::update_kiro_cli,
            session_autonomy_runtime::session_autonomy_request,
            session_handoff::session_handoff_request,
            dev_teams::commands::dev_team_status,
            dev_teams::commands::dev_team_set_enabled,
            dev_teams::commands::dev_team_request,
            dev_teams::commands::dev_team_conversation_context,
            dev_teams::commands::dev_team_open_delivery,
            artifacts::read_artifact,
            artifacts::preview_local_file,
            artifacts::open_artifact,
            artifacts::reveal_artifact,
            artifacts::artifact_file_path,
            viewport::repair_main_viewport,
            workflows::commands::workflow_catalog,
            workflows::commands::workflow_validate,
            workflows::commands::workflow_save,
            workflows::commands::workflow_list,
            workflows::commands::workflow_sessions,
            workflows::commands::workflow_project_groups,
            workflows::commands::workflow_branches,
            workflows::commands::workflow_preview,
            workflows::commands::workflow_get_run,
            workflows::commands::workflow_conversation,
            workflows::commands::workflow_events,
            workflows::commands::workflow_start,
            workflows::commands::workflow_rename_run,
            workflows::commands::workflow_control,
            workflows::commands::workflow_runs,
            workflows::commands::workflow_delete,
            workflows::commands::workflow_export,
            workflows::commands::workflow_models,
            workflows::commands::workflow_retarget,
            commands::refresh_workspace,
            commands::get_recent_workspaces,
            commands::linger_workspace_branches,
            commands::lock_workspace,
            commands::pick_folder,
            commands::pick_file,
            commands::pick_reply_sound_file,
            commands::play_reply_sound,
            commands::get_download_dir,
            commands::get_state,
            commands::get_desktop_state,
            quota::linger_account_quota,
            client_account_commands::linger_client_accounts,
            quota::linger_chatgpt_quota_refresh,
            quota::linger_antigravity_quota_refresh,
            quota::linger_provider_quota_refresh,
            quota::linger_chatgpt_reset_credit,
            commands::linger_list_session_workspaces,
            commands::linger_create_grok_session,
            commands::linger_create_acp_session,
            commands::linger_acp_compose_models,
            commands::linger_compose_catalog,
            commands::linger_create_chatgpt_desktop_session,
            commands::linger_list_chatgpt_desktop_threads,
            commands::linger_create_antigravity_session,
            commands::linger_list_antigravity_summaries,
            commands::linger_sync_antigravity_sessions,
            commands::linger_get_antigravity_status,
            commands::linger_grok_compose_models,
            commands::linger_ensure_grok_session,
            commands::linger_get_grok_bot_status,
            commands::linger_list_grok_bot_agents,
            commands::linger_focus_grok_bot_agent,
            commands::linger_delete_grok_bot_agent_group,
            commands::linger_create_grok_bot_session,
            commands::linger_open_grok_bot_app,
            commands::linger_resync_grok_bot_session,
            commands::linger_set_composer_mode,
            commands::linger_set_composer_model,
            commands::linger_get_session_model,
            commands::linger_set_session_model,
            commands::linger_resolve_composer_decision,
            commands::get_local_settings,
            commands::set_active_session,
            commands::rename_session,
            commands::clear_messages,
            commands::delete_message,
            commands::delete_session,
            commands::clear_all_sessions,
            commands::delete_sessions_batch,
            commands::toggle_pin_session,
            commands::reorder_sessions,
            commands::submit_reply,
            commands::resume_chatgpt_task,
            commands::chatgpt_session_lifecycle,
            commands::chatgpt_task_recovery,
            commands::reply_delivery_status,
            commands::submit_reply_payload,
            commands::append_message,
            commands::stop_session,
            commands::stop_sessions,
            commands::cancel_wait,
            commands::clear_session_waits,
            commands::clear_session_waits_local_only,
            commands::broadcast,
            commands::update_settings,
            commands::update_session_payload,
            commands::restore_session,
            commands::list_deleted_sessions,
            commands::clear_deleted_sessions,
            commands::restore_deleted_session_exact,
            commands::session_link_states,
            commands::has_legacy_session_json_files,
            commands::remove_legacy_session_json_files,
            commands::write_rules,
            commands::resolve_exclusive_wait,
            commands::install_mcp,
            commands::check_mcp_installed,
            commands::check_mcp_session_patch_installed,
            commands::diagnose_mcp_bridge,
            commands::diagnose_and_retry_mcp_bridge,
            commands::uninstall_mcp_components,
            commands::update_queued_wait,
            commands::cursor_list_agent_chat_workspaces,
            commands::cursor_get_composer_model,
            commands::cursor_list_inactive_agent_chat_workspaces,
            commands::cursor_clear_agent_chat_workspaces,
            commands::cursor_clear_inactive_agent_chat_workspaces,
            commands::cursor_export_agent_transcript,
            commands::cursor_get_custom_path,
            commands::cursor_check_install_path,
            commands::cursor_ensure_local_paths,
            commands::cursor_set_custom_path,
            commands::cursor_validate_path,
            commands::cursor_get_default_path,
            commands::cursor_select_executable_path,
            commands::cursor_check_auto_update_disabled,
            commands::cursor_disable_auto_update,
            commands::cursor_enable_auto_update,
            commands::cursor_check_main_js_permission,
            commands::overage_monitor_snapshot,
            commands::overage_monitor_rows,
            commands::overage_monitor_set_cap_threshold,
            commands::overage_monitor_enabled_count,
            commands::overage_monitor_set_account,
            commands::overage_monitor_list_auth_sessions,
            commands::overage_monitor_revoke_auth_session,
            commands::overage_monitor_clear_logs,
            commands::overage_monitor_clear_arrears_block,
            commands::overage_monitor_clear_ondemand_used_cap,
            commands::read_dir_tree,
            commands::get_active_file,
            commands::get_active_workspace,
            commands::list_cursor_skills,
            instructions::instruction_request,
            commands::read_file_content,
            commands::write_file_content,
            commands::search_files_by_name,
            commands::inspect_path,
            commands::read_image_as_data_url,
            commands::list_modes,
            commands::list_panel_config,
            commands::linger_list_models,
            commands::auto_chat_preview_batch,
            commands::auto_chat_start,
            commands::auto_chat_start_retry,
            commands::auto_chat_pause,
            commands::auto_chat_resume,
            commands::auto_chat_stop,
            commands::auto_chat_pause_task,
            commands::auto_chat_resume_task,
            commands::auto_chat_retry_task,
            commands::linger_create_group_session,
            commands::linger_cursor_compose_models,
            commands::linger_create_cursor_session,
            commands::auto_chat_start_sidebar_retry,
            commands::auto_chat_stop_sidebar_retry,
            commands::auto_chat_delete_task,
            commands::auto_chat_get_progress,
            commands::auto_chat_network_debug,
            commands::auto_chat_switch_network_type,
            commands::refund_get_state,
            commands::refund_update_config,
            commands::refund_set_token,
            commands::refund_set_card,
            commands::refund_check_token,
            commands::refund_run_now,
            commands::refund_cancel,
            commands::refund_clear_log,
            commands::refund_disclosure,
            commands::screen_get_state,
            commands::screen_cancel,
            commands::mirror_subscribe,
            commands::mirror_unsubscribe,
            commands::mirror_get,
            commands::mirror_archive,
            commands::mirror_step_body,
            commands::mobile_sync_status,
            commands::mobile_sync_security,
            busy_auto::linger_busy_auto_snapshot,
            busy_auto::linger_busy_auto_apply,
            busy_auto::linger_busy_auto_skip,
            commands::mobile_sync_open_pair,
            commands::mobile_account_list,
            commands::mobile_account_set_label,
            commands::mobile_account_refresh_identity,
            commands::mobile_account_switch,
            commands::mobile_account_remove,
            commands::mobile_account_recover,
            commands::mobile_relay_select,
            commands::mobile_account_captcha,
            commands::mobile_account_send_code,
            commands::mobile_account_register,
            commands::mobile_account_login,
            commands::mobile_account_logout,
            commands::mobile_account_change_password,
            quick_commands::quick_commands_state,
            quick_commands::quick_commands_save,
            quick_commands::quick_commands_resolve,
            quick_commands::quick_commands_bind_local,
            quick_commands::quick_commands_import,
            commands::mobile_account_reset,
            commands::fs_watch_start,
            commands::fs_watch_stop,
            commands::fs_watch_update_paths,
            commands::get_stable_machine_uid,
            commands::open_external,
            commands::save_image_from_url,
            commands::linger_get_platform,
            commands::linger_chatgpt_environment_status,
            commands::linger_chatgpt_environment_confirm,
            commands::linger_chatgpt_environment_repair,
            commands::linger_antigravity_environment_status,
            commands::linger_antigravity_environment_confirm,
            commands::linger_antigravity_environment_repair,
            commands::linger_download_update,
            commands::linger_open_installer,
            commands::linger_show_in_folder,
            commands::linger_force_exit,
            commands::linger_restart_app,
            commands::linger_get_encoding_status,
            commands::linger_open_windows_region_settings,
            commands::linger_apply_titlebar_theme,
            commands::linger_focus_main_window,
            commands::linger_request_attention,
            commands::reply_toast_ready,
            commands::reply_toast_hover,
            commands::reply_toast_open,
            commands::reply_toast_close,
            commands::get_activation_status,
            commands::retry_activation_policy,
            commands::get_launch_color_theme,
            commands::get_access_identity_preview,
            commands::activation_redeem_invite_code,
            commands::recover_activation,
            commands::open_authorized_main_window,
            commands::revoke_local_activation_and_show_access,
            commands::get_close_eligibility,
            commands::create_invite_code,
            commands::get_access_auth_secret,
            commands::set_access_auth_secret,
            commands::set_access_identity
        ]))
        .build(context)
        .expect("error while running tauri application")
        .run(|app_handle, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = &event {
                if let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) {
                    let _ = window.unminimize();
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            let _ = (&app_handle, &event);
        });
}

#[cfg(target_os = "macos")]
fn apply_macos_system_proxy() {
    let output = match std::process::Command::new("scutil").arg("--proxy").output() {
        Ok(output) if output.status.success() => output,
        _ => return,
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let keys = [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ];
    let owned: Vec<(String, String)> = keys
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| ((*key).to_string(), value)))
        .collect();
    let pairs: Vec<(&str, &str)> = owned.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
    let Some(url) = crate::host::proxy_assignments(&pairs, &text) else {
        return;
    };
    if url.is_empty() {
        return;
    }
    std::env::set_var("HTTP_PROXY", &url);
    std::env::set_var("HTTPS_PROXY", &url);
    std::env::set_var("ALL_PROXY", &url);
    eprintln!("[proxy] 已采用系统代理");
}

#[cfg(target_os = "macos")]
fn install_macos_window_lifecycle(app: &tauri::AppHandle, window: &tauri::WebviewWindow) {
    match tauri::menu::Menu::default(app) {
        Ok(menu) => {
            if let Err(error) = app.set_menu(menu) {
                eprintln!("[mac] 系统菜单没挂上：{error}");
            }
        }
        Err(error) => eprintln!("[mac] 系统菜单没建出来：{error}"),
    }
    let hide_target = window.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = hide_target.hide();
        }
    });
}

#[cfg(target_os = "macos")]
fn spawn_macos_app_nap(app: tauri::AppHandle) {
    let _ = std::thread::Builder::new()
        .name("linger-app-nap".into())
        .spawn(move || loop {
            let awake = macos_host_should_stay_awake(&app);
            crate::host::set_app_nap_blocked(awake);
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
}

#[cfg(target_os = "macos")]
fn macos_host_should_stay_awake(app: &tauri::AppHandle) -> bool {
    use tauri::Manager;
    let waits = app
        .try_state::<wait::WaitState>()
        .is_some_and(|state| state.keeps_host_awake());
    let sync = app
        .try_state::<store::Store>()
        .is_some_and(|store| store.read(|data| data.settings.mobile_sync_enabled));
    waits || sync
}
