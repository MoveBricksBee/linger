use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::commands::WorkspaceClaim;
use crate::mirror::liveness::LivenessProbe;
use crate::wait::{
    BridgeReply, Pulse, WaitPolicy, WaitRequest, WaitState, EXPLICIT_STOP_WAIT_REASON,
};

mod backfill;
#[cfg(test)]
mod confirmed_tests;

const WAIT_TICK_INTERVAL: Duration = Duration::from_secs(1);
/// 状态推送的合并窗口。够短到察觉不出延迟，够长到把一串连续改动吃成一帧。
const STATE_PUSH_COALESCE: Duration = Duration::from_millis(60);
/// 探测另一个实例的超时。回环上有人监听就是立刻返回，没人监听是立刻拒绝，
/// 这个值只兜住机器卡到连回环都慢的极端情况——它压在启动路径上，不能给大。
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);
/// 第一帧之前同步等身份。气泡大约 2–3 秒才刷进 Cursor 库；先画出未归类再跳组，
/// 用户看到的就是那一下闪动。这段只堵当前这条连接，别的等待不受影响。
const FIRST_FRAME_IDENTITY_WAIT: Duration = Duration::from_secs(4);

#[derive(Debug, Clone)]
pub struct BridgeServer {
    pub port: u16,
    pub port_file: PathBuf,
    private_port_file: Option<PathBuf>,
}

impl Drop for BridgeServer {
    fn drop(&mut self) {
        for path in std::iter::once(&self.port_file).chain(self.private_port_file.as_ref()) {
            if read_port_file(path) == Some(self.port) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

pub fn start(wait: WaitState, app: AppHandle) -> Result<BridgeServer, String> {
    start_with_port_file(wait, default_port_file(), Some(app))
}

pub(crate) fn private_port_file(data_dir: &Path) -> PathBuf {
    data_dir.join(format!("mcp-bridge-{}.port", crate::single_instance::PROFILE))
}

pub fn start_with_port_file(
    wait: WaitState,
    port_file: PathBuf,
    app: Option<AppHandle>,
) -> Result<BridgeServer, String> {
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("bind bridge listener: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("read bridge listener addr: {e}"))?
        .port();
    let claim = claim_port_file(&port_file, port)?;
    wait.set_bridge_port(port);
    wait.set_port_claim(claim.owned, claim.block, port_file.clone());
    let mut server = BridgeServer { port, port_file, private_port_file: None };
    if let Some(store) = app.as_ref().and_then(|app| app.try_state::<crate::store::Store>()) {
        let path = private_port_file(store.dir());
        // Owned MCPs must find this instance even when the public port file
        // belongs to another build. The path stays the same across restarts.
        match crate::store::write_json_atomic(&path, &port) {
            Ok(()) => server.private_port_file = Some(path),
            Err(error) => eprintln!("[bridge] profile port file failed: {error}"),
        }
    }

    let thread_wait = wait.clone();
    thread::Builder::new()
        .name("linger-bridge-accept".into())
        .spawn(move || accept_loop(listener, thread_wait, app))
        .map_err(|e| format!("spawn bridge accept thread: {e}"))?;

    Ok(server)
}

fn accept_loop(listener: TcpListener, wait: WaitState, app: Option<AppHandle>) {
    eprintln!(
        "[bridge] listening {}",
        listener
            .local_addr()
            .map(|addr| addr.to_string())
            .unwrap_or_else(|_| "127.0.0.1:<unknown>".into())
    );
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let client_wait = wait.clone();
                let client_app = app.clone();
                let id = WaitState::next_connection_id();
                let _ = thread::Builder::new()
                    .name(format!("linger-bridge-client-{id}"))
                    .spawn(move || handle_client(id, stream, client_wait, client_app));
            }
            Err(e) => eprintln!("[bridge] accept failed: {e}"),
        }
    }
}

fn handle_client(id: String, stream: TcpStream, wait: WaitState, app: Option<AppHandle>) {
    wait.register_connection(id.clone(), None, None);
    emit_state(app.as_ref(), &wait);
    let peer = stream
        .peer_addr()
        .map(|addr| addr.to_string())
        .unwrap_or_else(|_| "<unknown>".into());
    eprintln!("[bridge] client {id} connected from {peer}");

    let (reply_tx, reply_rx) = mpsc::channel::<BridgeReply>();
    let writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(e) => {
            eprintln!("[bridge] clone writer failed for {id}: {e}");
            let gone = release_client(app.as_ref(), &wait, &id);
            eprintln!(
                "[bridge] client {id} disconnected removed_waits={}",
                gone.removed_waits
            );
            return;
        }
    };
    let writer_id = id.clone();
    let writer_handle = thread::Builder::new()
        .name(format!("linger-bridge-writer-{writer_id}"))
        .spawn(move || writer_loop(writer, reply_rx));

    let (frames, queued) = mpsc::channel();
    let (dispatch_id, dispatch_wait, dispatch_app, dispatch_reply) =
        (id.clone(), wait.clone(), app.clone(), reply_tx.clone());
    match thread::Builder::new()
        .name(format!("linger-bridge-dispatch-{id}"))
        .spawn(move || {
            for frame in queued {
                if let Err(e) = handle_frame(&dispatch_id, &dispatch_wait, dispatch_app.as_ref(), &dispatch_reply, frame) {
                    eprintln!("[bridge] frame error client={dispatch_id}: {e}");
                }
            }
        })
    {
        Ok(dispatch) => {
            read_client_frames(&id, &wait, BufReader::new(stream), frames);
            let _ = dispatch.join();
        }
        Err(e) => eprintln!("[bridge] spawn dispatch failed for {id}: {e}"),
    }

    // Grok CLI 进程还在时只摘通道、队列留着：重启或闪断后桥接会把同一条
    // waitRequest 再发来。当场摘掉的话，工具还卡着，侧栏已经没有「等待回复」。
    let gone = release_client(app.as_ref(), &wait, &id);
    // 掉的是最后一条连接时也必须推一帧：`bridgeConnected` 刚从 true 翻成 false，而这条
    // 边上没有别的推送源——ticker 只在等待续期/超时时推，没有等待就永远不响。不推的话
    // Cursor 都关掉半天了，桌面还亮着「已连接」。
    if gone.removed_waits > 0 || !wait.bridge_connected() {
        emit_state(app.as_ref(), &wait);
    }
    drop(reply_tx);
    if let Ok(handle) = writer_handle {
        let _ = handle.join();
    }
    eprintln!(
        "[bridge] client {id} disconnected removed_waits={}",
        gone.removed_waits
    );
}

fn frame_kind(frame: &Value) -> &str {
    frame.get("type").or_else(|| frame.get("kind")).and_then(Value::as_str).unwrap_or("")
}

fn read_client_frames(id: &str, wait: &WaitState, reader: impl BufRead, frames: mpsc::Sender<Value>) {
    for line in reader.lines() {
        let line = match line {
            Ok(line) if line.trim().is_empty() => continue,
            Ok(line) => line,
            Err(e) => {
                eprintln!("[bridge] read failed client={id}: {e}");
                break;
            }
        };
        let frame: Value = match serde_json::from_str(&line) {
            Ok(frame) => frame,
            Err(e) => {
                eprintln!("[bridge] frame error client={id}: parse json: {e}");
                continue;
            }
        };
        // An incoming wait can synchronously deliver an outbox item. Its ACK
        // must bypass the dispatcher waiting for it on this very connection.
        if frame_kind(&frame) == "resolveReceipt" {
            wait.acknowledge_reply(id, frame.get("payload").unwrap_or(&frame));
        } else if frames.send(frame).is_err() {
            break;
        }
    }
}

/// 进程还在就留下等待；进程已经没了才摘队并停会话。
fn release_client(app: Option<&AppHandle>, wait: &WaitState, id: &str) -> crate::wait::ClientGone {
    let (_grok_conn, pid) = wait.connection_grok_pid(id);
    if wait.connection_should_park(id) && process_alive(pid) == Some(true) {
        eprintln!("[bridge] client {id} dropped but pid={pid:?} is alive; keeping the wait");
        return wait.park_client(id);
    }
    let gone = wait.disconnect_client(id);
    stop_grok_sessions_if_cli_exited(app, wait, &gone);
    gone
}

/// 进程还在 = 桥接重连，侧栏保持原样。进程已经没了 = CLI 退出。
pub(crate) fn cli_exit_should_stop(grok: bool, pid_alive: Option<bool>) -> bool {
    grok && pid_alive == Some(false)
}

fn process_alive(pid: Option<i64>) -> Option<bool> {
    let pid = pid.filter(|pid| *pid > 0)?;
    #[cfg(windows)]
    {
        Some(windows_process_alive(pid as u32))
    }
    #[cfg(target_os = "macos")]
    {
        Some(crate::host::process_exists(pid))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

#[cfg(windows)]
fn windows_process_alive(pid: u32) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> *mut core::ffi::c_void;
        fn GetExitCodeProcess(handle: *mut core::ffi::c_void, code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
        fn GetLastError() -> u32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    const ERROR_INVALID_PARAMETER: u32 = 87;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        ok == 0 || code == STILL_ACTIVE
    }
}

fn stop_grok_sessions_if_cli_exited(
    app: Option<&AppHandle>,
    wait: &WaitState,
    gone: &crate::wait::ClientGone,
) {
    if !cli_exit_should_stop(gone.grok, process_alive(gone.pid)) {
        return;
    }
    let mut changed = false;
    for session_id in &gone.sessions {
        let runtime = crate::platforms::grok::runtime_for_id(session_id);
        let busy = wait.is_replying(session_id) || !wait.pending_request_ids(session_id).is_empty();
        if !busy && !runtime.tracks_mirror(session_id) {
            continue;
        }
        runtime.halt_for_cli_exit(session_id);
        let aborted = wait.abort_session_waits(session_id);
        wait.end_replying(session_id);
        eprintln!("[bridge] cli exit stopped session={session_id} waits={aborted}");
        changed = true;
    }
    if changed {
        emit_state(app, wait);
    }
}

fn writer_loop(mut writer: TcpStream, reply_rx: mpsc::Receiver<BridgeReply>) {
    for reply in reply_rx {
        let frame = reply.to_frame();
        let Ok(mut line) = serde_json::to_string(&frame) else {
            continue;
        };
        line.push('\n');
        if let Err(e) = writer.write_all(line.as_bytes()) {
            eprintln!("[bridge] write failed: {e}");
            break;
        }
        let _ = writer.flush();
    }
}

fn handle_frame(
    id: &str,
    wait: &WaitState,
    app: Option<&AppHandle>,
    reply_tx: &mpsc::Sender<BridgeReply>,
    frame: Value,
) -> Result<(), String> {
    let kind = frame_kind(&frame);

    match kind {
        "bridgeHello" => {
            let payload = frame.get("payload").unwrap_or(&frame);
            let cwd = payload
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::to_string);
            let pid = payload.get("pid").and_then(Value::as_i64);
            // 只有 `WORKSPACE_FOLDER_PATHS` 报出来的路径才配当工作区。整个 Cursor 应用
            // 共用一个 stdio MCP 进程，桥接那侧的 `process.cwd()` 兜底值跟「这条等待属于
            // 哪个仓库」毫无关系——盖上去就是把一个假路径锁死在会话上，而盖章是单向门。
            // 缺这个字段的旧版桥接一律按兜底处理：宁可不归类，也不能归错。
            let trusted = payload
                .get("cwdSource")
                .and_then(Value::as_str)
                .is_some_and(|source| source == "workspaceFolders");
            // 校验放在这里而不是 WaitState 里：它要摸文件系统，不能压在那把锁下面。
            let workspace = cwd
                .as_deref()
                .filter(|_| trusted)
                .and_then(crate::commands::verify_workspace_path);
            wait.update_connection(id, cwd.clone(), pid, workspace.clone());
            wait.set_reply_receipts(id, payload["replyReceipts"].as_bool() == Some(true));
            wait.set_decision_protocol(id,if payload["decisionProtocolVersion"].as_u64()==Some(1){1}else{0});
            if payload["decisionProtocolVersion"]==1&&payload["requestId"].is_string(){let _=reply_tx.send(BridgeReply::Frame(json!({"type":"bridgeHelloAck","payload":{"requestId":payload["requestId"],"decisionProtocolVersion":1}})));}
            wait.set_autonomy_protocol(id, if payload["autonomyProtocolVersion"].as_u64()==Some(1){if payload["autonomyReportVersion"]==2{2}else{1}}else{0});
            emit_state(app, wait);
            eprintln!(
                "[bridge] hello client={id} pid={pid:?} cwd={cwd:?} trusted={trusted} workspace={workspace:?}"
            );
            if let Some(app) = app {
                request_reconnect_reconcile(app, id);
            }
        }
        "waitRequest" => {
            let mut request = WaitRequest::from_frame(&frame);
            retarget_embedded_grok_wait(wait, id, &mut request);
            // Grok 的对话不在 Cursor 库里。入队前去扫 bubble 表会把这条连接堵住：
            // 工具已经挂上，队列却还是空的，侧栏就没有回复、也没有「等待回复」。
            let owned_engine = request_client_engine(&request);
            // Grok、Claude、ChatGPT 的对话都不在 Cursor 库里。入队前去扫 bubble 会把
            // mcp-* 收成某条 composer UUID，再把平台章盖到那条 Cursor 会话上。
            let owned_wait = matches!(
                owned_engine,
                Some("grok" | "claude" | "chatgpt" | "kiro" | "kiro-ide" | "antigravity")
            );
            // Cursor 没把 composerId 交出来时，从它自己的库里认回来。同步这一下多半
            // 是空的（气泡实测晚 6~9 秒才刷盘）。认不出就先铸临时号落地，后台守着
            // 认出来再收编——未认定的 UUID 不得先落，否则 6–9 秒里回车会进错标签。
            let claimed_before = claimed_composer_id(&request).map(str::to_string);
            let mut identified = true;
            if !owned_wait {
                identified = adopt_composer_identity(app, wait, &frame, &mut request);
                if !identified {
                    identified = await_first_frame_identity(
                        app,
                        wait,
                        &mut request,
                        claimed_before.as_deref(),
                    );
                }
            }
            if owned_engine == Some("grok") {
                if let Some(app) = app {
                    let store = app.state::<crate::store::Store>();
                    retarget_grok_wait_to_bound_session(&store, &mut request);
                }
            }
            if let Some(engine @ ("claude" | "chatgpt" | "kiro" | "kiro-ide")) = owned_engine {
                if let Some(app) = app {
                    let store = app.state::<crate::store::Store>();
                    let bind_id = frame_bind_id(&frame);
                    retarget_owned_wait(
                        &store,
                        engine,
                        bind_id.as_deref(),
                        &mut request,
                    );
                }
            }
            let chatgpt_owner = if owned_engine == Some("chatgpt") {
                app.and_then(|app| {
                    let store = app.state::<crate::store::Store>();
                    if let Err(error) = crate::platforms::chatgpt_identity::reconcile(&store, wait) {
                        eprintln!("[chatgpt] identity reconciliation failed: {error}");
                    }
                    if let Some(target)=crate::platforms::chatgpt_identity::resolve_alias(&store,&request.session_id) {
                        request.session_id=target;
                        request.composer_id=None;
                    }
                    let owner = crate::platforms::chatgpt_workspaces::wait_owner(&store, &request);
                    if let Some((thread, _)) = &owner {
                        retarget_chatgpt_wait_to_thread(&store, &mut request, thread);
                    }
                    owner
                })
            } else { None };
            let antigravity_owner = if owned_engine == Some("antigravity") {
                app.and_then(|app| {
                    let store = app.state::<crate::store::Store>();
                    let owner = crate::platforms::antigravity_desktop::wait_owner(&store, &request);
                    if let Some((target, _)) = &owner {
                        request.session_id = target.clone();
                        request.composer_id = None;
                    }
                    owner
                })
            } else { None };
            // A yielded exec from the previous turn can still renew while the
            // new user request is running. Reject it before adoption, persistence
            // or enqueue can clear the new turn's reply watcher/status.
            if owned_engine == Some("chatgpt") && app.is_some_and(|app| {
                let store = app.state::<crate::store::Store>();
                crate::platforms::chatgpt_wait_turn::is_stale(&store, &request.session_id, wait_probe_text(&request))
            }) {
                eprintln!("[bridge] refuse superseded wait req={} session={}", request.request_id, request.session_id);
                let _ = reply_tx.send(BridgeReply::Cancel {
                    request_id: request.request_id.clone(),
                    session_id: request.session_id.clone(),
                    silent: true,
                    reason: Some(crate::platforms::chatgpt_wait_turn::STALE_WAIT_REASON.into()),
                });
                return Ok(());
            }
            // 同会话、同文的等待已经在排队 = 模型把上一条回答又发了一遍（老桥接脚本仍会撞
            // Cursor 的 60 分钟上限被就地 reject；硬上限到期后也会）。接回原条目：换通道、
            // 不落盘、不出气泡、不通知、不推送；旧通道那次调用在 Cursor 侧早已死掉，撤掉它
            // 顺手把「用户下一条回复被死等待吞掉」也堵上。主路径（新桥接脚本原地接回、只发
            // waitRenew）根本不会走到这里；这是给版本错位与未来 Cursor 改上限留的兜底。
            if let Some(items) = wait.adopt_renewal(&request, id, reply_tx.clone()) {
                if let Some(app) = app {
                    let store = app.state::<crate::store::Store>();
                    stamp_renewed_followups(
                        &store, &request.session_id, wait_probe_text(&request), None, &items,
                    );
                }
                eprintln!(
                    "[bridge] resend adopted as renewal req={} session={}",
                    request.request_id, request.session_id
                );
                emit_state(app, wait);
                return Ok(());
            }
            // 必须在 enqueue 之前落盘：落盘被拒（这条 wait 来自另一个项目）时**不能**
            // 入队——入了队用户就会在一个属于别的项目的标签上看到它，回复也会顺着投回去。
            // 回一帧 waitCancel，MCP 那侧才不会一直挂着。
            let owned_workspace = chatgpt_owner.as_ref().and_then(|(_, cwd)| cwd.as_ref())
                .or_else(|| antigravity_owner.as_ref().map(|(_, cwd)| cwd));
            let mut claim = grok_workspace_claim(
                wait,
                id,
                &request,
                resolve_workspace_claim(app, wait, id, &request),
            );
            if let Some(cwd) = owned_workspace {
                claim = WorkspaceClaim::Authoritative(cwd.clone());
            }
            // 重启后队列空、补丁又没注入 composerId：临时号对不上真身。同工作区恰好一条
            // UUID 以同一句 assistant 收尾，才把号改过去再试一次续接。没有工作区 hint
            // 不猜——全库唯一同文会把别的项目的等待贴过来。
            if let Some(app) = app {
                let store = app.state::<crate::store::Store>();
                if rebase_minted_wait_if_renewal(
                    &store,
                    wait,
                    &mut request,
                    &claim,
                    id,
                    reply_tx.clone(),
                ) {
                    eprintln!(
                        "[bridge] resend adopted as renewal req={} session={} after rebase",
                        request.request_id, request.session_id
                    );
                    emit_state(Some(app), wait);
                    return Ok(());
                }
                claim = grok_workspace_claim(
                    wait,
                    id,
                    &request,
                    resolve_workspace_claim(Some(app), wait, id, &request),
                );
                if let Some(cwd) = owned_workspace {
                    claim = WorkspaceClaim::Authoritative(cwd.clone());
                }
            }
            let pending_identity = (!identified).then(|| PendingIdentity {
                request_id: request.request_id.clone(),
                session_id: request.session_id.clone(),
                claimed: claimed_before,
                message: request.message.clone(),
                tool_call_id: request.tool_call_id.clone(),
                title: request.title.clone(),
                message_id: None,
            });
            // 用户刚在桌面或手机点过停止。模型还会把「工具失败」当成续跑，再调一次
            // wait。这次不落盘、不入队、不通知，侧栏保持停住。用户自己再发一句
            // （start_replying_from_user）之后才放行。入队里还有同一把锁的复查，
            // 防止停止和这条请求交错。
            if wait.blocks_new_wait(&request.session_id) {
                eprintln!(
                    "[bridge] refuse wait after explicit stop req={} session={}",
                    request.request_id, request.session_id
                );
                let _ = reply_tx.send(BridgeReply::Cancel {
                    request_id: request.request_id.clone(),
                    session_id: request.session_id.clone(),
                    silent: true,
                    reason: Some(EXPLICIT_STOP_WAIT_REASON.to_string()),
                });
                return Ok(());
            }
            // 正文与会话最后一条 assistant 气泡逐字相同 = 又是一次重发（例如硬上限到期后模型
            // 重来一遍，这时旧条目已被摘掉，上面的续接匹配不到）。等待照常入队，但不再落
            // 第二条同文气泡。Grok 更宽：文件线程往往已经把这一轮的答复写进聊天，这条也算
            // 「不再写气泡」。未读点、右下角提醒、提示音不看这个标志。队列里已经有同一条
            // 等待时，上面的 `adopt_renewal` 已经返回，到不了通知。
            let resend = repeats_last_assistant_bubble(app, &request);
            if resend {
                eprintln!(
                    "[bridge] wait req={} session={} repeats the last answer; no new bubble",
                    request.request_id, request.session_id
                );
            }
            let persisted_message_id =
                match persist_wait_request(app, wait, &request, &claim, !resend) {
                    Ok(message_id) => message_id,
                    Err(reason) => {
                        eprintln!(
                            "[bridge] refuse wait req={} session={}: {reason}",
                            request.request_id, request.session_id
                        );
                        // 走 Frame 而不是 BridgeReply::Cancel，是为了把 reason 一起带过去。
                        let _ = reply_tx.send(BridgeReply::Frame(json!({
                            "type": "waitCancel",
                            "requestId": request.request_id,
                            "sessionId": request.session_id,
                            "payload": {
                                "requestId": request.request_id,
                                "sessionId": request.session_id,
                                "reason": reason,
                            },
                        })));
                        return Ok(());
                    }
                };
            let busy_assistant_id = persisted_message_id.clone();
            if let (Some(app), Some((thread, _))) = (app, &chatgpt_owner) {
                let store = app.state::<crate::store::Store>();
                let _ = store.mutate_sessions(|data| {
                    if let Some(session) = data.sessions.iter_mut().find(|s| s.id == request.session_id) {
                        let _ = crate::platforms::chatgpt_identity::bind_confirmed_thread(session, thread);
                    }
                });
            }
            let pending_identity = pending_identity.map(|mut pending| {
                pending.message_id = persisted_message_id;
                pending
            });
            // 身份已知、会话却没有用户那句（对话流首帧晚于等待、补丁没加载、预建被收且回收站
            // 已被挤掉）：后台从 Cursor 库把这一轮的提问补到第一条回答前面。预建成功的会话在
            // 门口就返回，不起线程。身份未知的等身份反查认出 composerId 后再补（见 watch_composer_identity）。
            if let Some(app) = app {
                if identified && !resend {
                    backfill::spawn_backfill(app, &request.session_id);
                }
                if !resend {
                    backfill::spawn_turn_ingest(app, &request.session_id);
                }
            }
            if request.decision.is_some() {
                if let Some(app)=app {
                    let store=app.state::<crate::store::Store>();
                    if let Err(error)=crate::wait::decision::initialize(store.dir()) {
                        let _=reply_tx.send(BridgeReply::Cancel{request_id:request.request_id.clone(),session_id:request.session_id.clone(),silent:false,reason:Some(error)});
                        return Ok(());
                    }
                }
            }
            let workspace = claim.value().map(str::to_string);
            // 通知载荷要在 `request` 被 move 进队列之前取；但发是在 `emit_state` 之后，
            // 让侧栏先有这个会话——用户被通知叫过来时点开的是已经画好的那一条。
            let mut notice = reply_notice(app, &request);
            let outbox_session = request.session_id.clone();
            let busy_request = request.request_id.clone();
            let busy_message = request.message.clone();
            let busy_images = request.images.len();
            // 气泡上的推荐已经落定。队首用同一份，手机才不会和 PC 各画各的。
            // 本轮气泡上是空的、模型也没带时，队首保持空，不造固定占位。
            if let Some(app) = app {
                let store = app.state::<crate::store::Store>();
                let current = store.current_turn_assistant_followups(&request.session_id);
                request.followups = queue_followups(current.as_deref(), &request.followups);
            }
            let enqueued = wait.enqueue_in_workspace(
                request,
                Some(id.to_string()),
                Some(reply_tx.clone()),
                workspace,
            );
            // null = 停止和这条请求交错，锁内复查没让它进队列。气泡可能已经落盘，
            // 但不得再刷「等待回复」、不得把待发队列投进去、也不得通知。
            if enqueued.is_null() {
                eprintln!("[bridge] wait dropped after explicit stop session={outbox_session}");
                emit_state(app, wait);
                return Ok(());
            }
            if chatgpt_owner.is_some() {
                crate::platforms::chatgpt_desktop::on_verified_linger_wait(&outbox_session);
            }
            let delivered_stash = if let Some(app) = app {
                let store = app.state::<crate::store::Store>();
                crate::commands::deliver_stashed_resume_to_wait(&store, wait, &outbox_session)
            } else {
                false
            };
            crate::session_handoff::on_wait_arrived(&outbox_session, &busy_message);
            // 手机在 agent 回复期间排下的消息：等待一到就替用户回出去，用户不用守着。
            // 必须在 emit_state **之前**：emit_state 同步广播给手机，先推一帧「等待中」再回掉，
            // 手机会为这条只活了几十毫秒的等待弹一次「回来了」。桌面弹框不叫人——
            // 那条等待已经被回掉。手机系统通知仍发：人在后台要看到这句回复完成了。
            // 身份收编的后台线程照起：等待被回掉后 rebind 会落空，但消息合并仍要做。
            let delivered_from_outbox = flush_mobile_outbox(app, &outbox_session);
            // 待发队列已经替人回掉时不再代回。代回要先把 pending 落盘，再决定叫不叫人。
            let still_waiting = should_announce_reply(delivered_stash, delivered_from_outbox);
            let armed = if still_waiting {
                if let Some(app) = app {
                    let store = app.state::<crate::store::Store>();
                    crate::busy_auto::on_wait_enqueued(
                        app,
                        &store,
                        wait,
                        &outbox_session,
                        &busy_request,
                        &busy_message,
                        busy_images,
                        busy_assistant_id.as_deref(),
                        delivered_from_outbox,
                    )
                } else {
                    false
                }
            } else {
                false
            };
            if !armed && still_waiting {
                if let Some(app) = app {
                    let busy_on = app.state::<crate::store::Store>().read(|data| {
                        crate::busy_auto::session_live(
                            &data.settings.busy_auto,
                            &outbox_session,
                            crate::store::now_ms(),
                        )
                    });
                    if busy_on {
                        if let Some(notice) = notice.as_mut() {
                            notice["body"] =
                                json!(crate::busy_auto::you_decide_line(&busy_message));
                        }
                    }
                }
            }
            emit_state(app, wait);
            // 代回这一轮不推、不响、不弹、不点未读。留下的才叫人。
            // 忙碌开着且这一轮留下时，推送第一行改成「要你定：」。关掉时正文不动。
            if !armed {
                push_mobile_turn(app, notice.as_ref());
                if still_waiting && !cfg!(feature = "standalone") {
                    emit_reply_notice(app, notice.as_ref());
                    ring_reply_sound(app, &outbox_session);
                    crate::reply_toast::notify(app, notice.as_ref());
                }
            }
            // 起在最后：守到身份就要改队列、并会话，那几步都得在这条等待已经入队、
            // 会话已经落盘之后才有东西可改。
            if let (Some(app), Some(pending)) = (app, pending_identity) {
                watch_composer_identity(app, pending);
            }
        }
        "waitCancel" => {
            let payload = frame.get("payload").unwrap_or(&frame);
            let request_id = string_field(payload, "requestId")
                .or_else(|| string_field(payload, "request_id"))
                .ok_or_else(|| "waitCancel missing requestId".to_string())?;
            let session_id = string_field(payload, "sessionId")
                .or_else(|| string_field(payload, "session_id"))
                .unwrap_or_else(|| "default".into());
            wait.cancel(&session_id, &request_id, false);
            emit_state(app, wait);
        }
        // 桥接在 Cursor 的 60 分钟单次调用上限之前把 tools/call 归还给模型、模型同参再调、
        // 桥接把新调用接回**同一条** socket / 同一条队列条目——这一帧就是「接回了」。
        // 保留这条等待和原来的气泡。同一句补交了推荐时，更新队列和气泡上的推荐。
        "waitRenew" => {
            let discarded = app.map_or(0, |app| {
                crate::platforms::chatgpt_wait_turn::discard_stale_waits(&app.state::<crate::store::Store>(), wait)
            });
            let payload = frame.get("payload").unwrap_or(&frame);
            let request_id = string_field(payload, "requestId")
                .or_else(|| string_field(payload, "request_id"))
                .ok_or_else(|| "waitRenew missing requestId".to_string())?;
            let message = string_field(payload, "message");
            let items = crate::wait::followups_from_payload(payload);
            if let Some(renewal) = wait.note_bridge_renew(&request_id, id, message.as_deref(), &items)
            {
                if let (Some(app), Some(message)) = (app, message.as_deref()) {
                    stamp_renewed_followups(
                        &app.state::<crate::store::Store>(),
                        &renewal.session_id,
                        message,
                        Some(renewal.read_since),
                        &renewal.updated_followups,
                    );
                }
                emit_state(app, wait);
            } else if discarded > 0 {
                emit_state(app, wait);
            } else {
                eprintln!("[bridge] renew for unknown wait req={request_id}; ignored");
            }
        }
        "ping" => {
            // pid 与 profile 是给 `probe_bridge` 认人用的：端口会被回收，光「有人应答」
            // 判不出对面到底是不是我们、是不是同一个构建。
            let _ = reply_tx.send(BridgeReply::Frame(json!({
                "type": "pong",
                "payload": {
                    "ts": crate::store::now_ms(),
                    "pid": std::process::id(),
                    "profile": crate::single_instance::PROFILE,
                },
            })));
        }
        // 同 profile 的第二个实例把窗口叫到前面来，然后自己退出（见 `single_instance`）。
        "focusWindow" => {
            focus_main_window(app);
        }
        "resolveComposer" => {
            eprintln!("[bridge] resolveComposer ignored in local-only bridge");
        }
        other => {
            return Err(format!("unknown frame type: {other}"));
        }
    }

    Ok(())
}

/// 每秒把 Settings 里的超时/续期策略刷进 WaitState 并推进一拍。
///
/// 没有这个 ticker 的话，`agentTimeoutMin` / `autoRenew` / `renewBeforeMin` /
/// `forceRenewMin` 四个设置只会被持久化而没有任何消费者：等待既不会超时收束、
/// 也不会续期，前端的「续期次数」永远是 0。
pub fn spawn_wait_ticker(wait: WaitState, app: AppHandle) {
    if let Err(error) = thread::Builder::new()
        .name("linger-wait-ticker".into())
        .spawn(move || loop {
            thread::sleep(WAIT_TICK_INTERVAL);
            let policy = {
                let store = app.state::<crate::store::Store>();
                store.read(|d| {
                    WaitPolicy::from_settings(
                        d.settings.agent_timeout_min,
                        d.settings.auto_renew,
                        d.settings.renew_before_min,
                        d.settings.force_renew_min,
                        d.settings.wait_max_lifetime_min,
                    )
                })
            };
            let policy_changed = wait.set_policy(policy);
            let tick = wait.tick(crate::store::now_ms());
            if cfg!(feature = "standalone") {
                continue;
            }
            let replying_ended = pulse_replying(&app, &wait);
            let cursor_aborted = sweep_cursor_aborted_waits(&app, &wait);
            let seeds_recycled = recycle_idle_seeds(&app, &wait);
            let port_claim_changed = refresh_unclaimed_port(&wait);
            if tick.changed()
                || policy_changed
                || replying_ended
                || cursor_aborted
                || seeds_recycled
                || port_claim_changed
            {
                emit_state(Some(&app), &wait);
            }
        })
    {
        eprintln!("[wait] spawn ticker failed: {error}");
    }
}

// ---------------------------------------------------------------------------
// 从 Cursor 对话流预建会话（agent 第一次调 wait_for_user_input 之前就出现在侧栏）
// ---------------------------------------------------------------------------

/// 预建后一直没等到 agent 的会话，在 Cursor 侧停下来之后空闲多久进回收站。
///
/// 起点**不是**预建时刻：一个深任务的第一轮可以跑四十分钟才第一次调 Linger，按预建时刻
/// 计时会在 agent 还在干活时把会话收掉，随后等待 upsert 出一条没有用户提问的新会话。
/// 所以只在「不在回复中、队列里没它、用户也没正看着它」时才走表；任一条件回到真就归零。
/// 10 分钟比一轮长思考长、比「用户已经忘了它」短；只有推理支撑，改这里一处即可。
const SEED_IDLE_RECYCLE_MS: i64 = 10 * 60 * 1000;

/// 把一条 Linger 还不认识的对话建出来。返回 true = 这一下真的建了。
///
/// 与手机新建共用 `seed_composed_session`（占位标题、盖章、点亮回复中），多打一个
/// `seed_pending` 标——只有从对话流来的会话进空闲回收；手机新建是用户主动动作，不收。
pub(crate) fn seed_if_unknown(
    store: &crate::store::Store,
    wait: &WaitState,
    composer_id: &str,
    text: &str,
    images: &[Value],
    workspace: Option<&str>,
    now: i64,
) -> Result<bool, String> {
    if store.knows_session(composer_id) {
        return Ok(false);
    }
    if !crate::mobile::seed_composed_session(store, wait, composer_id, text, images, workspace)? {
        return Ok(false);
    }
    store.op_mark_seed_pending(composer_id, now)?;
    Ok(true)
}

/// 这些工作区里有没有一个装了 Linger 规则。空列表（空窗口 / 心跳还没到）= 没有。
fn any_workspace_is_linger_managed(paths: &[String]) -> bool {
    paths
        .iter()
        .any(|path| crate::commands::rule_is_installed(path))
}

/// 心跳 / 反查候选里恰好一条已装 Linger 规则的路径。0 或 ≥2 一律不猜。
/// 同一仓库的两种写法（大小写 / 斜杠）算一条。
fn unique_linger_managed_path(paths: &[String]) -> Option<String> {
    let mut found: Option<String> = None;
    for path in paths {
        if !crate::commands::rule_is_installed(path) {
            continue;
        }
        match &found {
            None => found = Some(path.clone()),
            Some(existing) if crate::commands::same_workspace(existing, path) => {}
            Some(_) => return None,
        }
    }
    found
}

/// 预建盖哪条路径：权威反查优先；落空才用唯一托管心跳路径。
/// 同一桥接客户端 2 秒内只对账一遍：hello 可能连打，composer 表约 2s 一拍可再补。
fn should_reconcile_after_reconnect(client_id: &str) -> bool {
    const WINDOW_MS: i64 = 2_000;
    static LAST: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    let now = crate::store::now_ms();
    let Ok(mut last) = LAST.get_or_init(|| Mutex::new(HashMap::new())).lock() else {
        return true;
    };
    if let Some(prev) = last.get(client_id) {
        if now.saturating_sub(*prev) < WINDOW_MS {
            return false;
        }
    }
    last.insert(client_id.to_string(), now);
    true
}

fn request_reconnect_reconcile(app: &AppHandle, client_id: &str) {
    if !should_reconcile_after_reconnect(client_id) {
        return;
    }
    let store = app.state::<crate::store::Store>();
    if crate::commands::reconcile_after_client_reconnect(&store).changed() {
        request_state_push();
    }
}

fn seed_workspace_stamp(lookup: Option<&str>, candidates: &[String]) -> Option<String> {
    if let Some(path) = lookup.map(str::trim).filter(|path| !path.is_empty()) {
        return Some(path.to_string());
    }
    unique_linger_managed_path(candidates)
}

/// `/linger-bridge/conversation` 的接线：这一帧对应的对话若 Linger 还不认识、且来自
/// 一个能装上 Linger 规则的工作区，就把它预建出来（缺规则时先写入再判门禁）。
///
/// 判定顺序按代价排：会话已存在（绝大多数帧）只花一次 store 读锁；门禁的 `is_file` 与
/// 权威反查（`composer_workspace_path`，带缓存）只在真的要建时才做。
///
/// 盖章优先权威反查（全局库 `composerHeaders.workspaceId`）。新对话往往还没写入那一行，
/// 反查空时回退到心跳候选里**恰好一条**已装 Linger 规则的路径——门禁已经用过同一份名单，
/// 第一帧就能进组。0 条或 ≥2 条不猜，等第一条等待再盖。权威命中时不用心跳覆盖。
/// 盖的是权威章：等待落盘只拒「两边都是上报级且对不上」；权威章对上报路径放行。
pub(crate) fn seed_session_from_stream(
    app: &AppHandle,
    bridge: &crate::autochat::LingerBridge,
    candidate: &crate::autochat::linger_bridge::SeedCandidate,
) {
    let store = app.state::<crate::store::Store>();
    if crate::commands::composer_is_subagent(&candidate.composer_id) == Some(true) {
        let wait = app.state::<WaitState>();
        if recycle_unused_subagent_seed(&store, &wait, &candidate.composer_id) {
            request_state_push();
        }
        eprintln!(
            "[bridge] skip subagent session={} from cursor stream",
            candidate.composer_id
        );
        return;
    }
    if store.knows_session(&candidate.composer_id) {
        let body = crate::wait::markdown_body_with_images(&candidate.text, &candidate.images);
        match store.op_insert_turn_user(&candidate.composer_id, body, candidate.created_ms) {
            Ok(true) => {
                eprintln!(
                    "[bridge] turn user session={} from cursor stream",
                    candidate.composer_id
                );
                request_state_push();
            }
            Ok(false) => {}
            Err(error) => eprintln!(
                "[bridge] turn user session={} from cursor stream failed: {error}",
                candidate.composer_id
            ),
        }
        if candidate.images.is_empty() {
            backfill::spawn_image_enrich(app, &candidate.composer_id);
        }
        return;
    }
    let mut candidates = bridge.workspace_paths_of(&candidate.client_id);
    let lookup = crate::commands::composer_workspace_path(&candidate.composer_id);
    if let Some(ws) = lookup.as_deref() {
        if !candidates
            .iter()
            .any(|path| crate::commands::same_workspace(path, ws))
        {
            candidates.push(ws.to_string());
        }
    }
    crate::commands::ensure_rules_for_open_workspaces(&candidates);
    if !any_workspace_is_linger_managed(&candidates) {
        return;
    }
    let workspace = seed_workspace_stamp(lookup.as_deref(), &candidates);
    let wait = app.state::<WaitState>();
    match seed_if_unknown(
        &store,
        &wait,
        &candidate.composer_id,
        &candidate.text,
        &candidate.images,
        workspace.as_deref(),
        crate::store::now_ms(),
    ) {
        Ok(true) => {
            eprintln!(
                "[bridge] seed session={} from cursor stream client={} workspace={}",
                candidate.composer_id,
                candidate.client_id,
                workspace.as_deref().unwrap_or("none")
            );
            request_state_push();
        }
        Ok(false) => {}
        Err(error) => eprintln!(
            "[bridge] seed session={} from cursor stream failed: {error}",
            candidate.composer_id
        ),
    }
    if candidate.images.is_empty() {
        backfill::spawn_image_enrich(app, &candidate.composer_id);
    }
}

/// 预建会话的空闲时钟：谁从什么时候起「停着且没人管」。
///
/// 纯逻辑，方便离线测：给它当前名单、一个「此刻是否忙」的谓词和现在的时刻，它回答
/// 哪些到期该收。名单里消失的 id（已回收 / 已清标）顺手从表里清掉，不泄漏。
#[derive(Default)]
struct SeedIdleClock {
    idle_since: std::collections::HashMap<String, i64>,
}

impl SeedIdleClock {
    fn due(&mut self, pending: &[String], busy: impl Fn(&str) -> bool, now: i64) -> Vec<String> {
        self.idle_since.retain(|id, _| pending.contains(id));
        let mut due = Vec::new();
        for id in pending {
            if busy(id) {
                self.idle_since.remove(id);
                continue;
            }
            let since = *self.idle_since.entry(id.clone()).or_insert(now);
            if now - since >= SEED_IDLE_RECYCLE_MS {
                due.push(id.clone());
                self.idle_since.remove(id);
            }
        }
        due
    }
}

/// 每拍一次：预建后一直没等到 agent、对面也停了满 N 分钟的会话进回收站。返回是否收了。
///
/// 「忙」= 还在回复中（谓词 true / DB 探针发现新气泡都会点亮或续命）、队列里有它的等待、
/// 或它正是用户看着的活动会话。读 store 与 wait 都在各自的锁里瞬时完成，不持锁做别的。
fn recycle_idle_seeds(app: &AppHandle, wait: &WaitState) -> bool {
    static CLOCK: OnceLock<Mutex<SeedIdleClock>> = OnceLock::new();
    let store = app.state::<crate::store::Store>();
    let pending = store.seed_pending_sessions();
    let mut clock = CLOCK
        .get_or_init(|| Mutex::new(SeedIdleClock::default()))
        .lock()
        .expect("seed idle clock poisoned");
    if pending.is_empty() {
        clock.idle_since.clear();
        return false;
    }
    let replying: BTreeSet<String> = wait
        .replying_targets()
        .into_iter()
        .map(|(session_id, _)| session_id)
        .collect();
    let active = store.read(|d| d.sessions.active_session_id.clone());
    let busy = |id: &str| {
        replying.contains(id) || wait.has_pending_for_session(id) || active.as_deref() == Some(id)
    };
    let mut recycled = false;
    for id in clock.due(&pending, busy, crate::store::now_ms()) {
        let Some(_boundary) = crate::session_list::try_removal_boundary() else { continue; };
        if crate::session_list::guard_removal(&store, &[id.clone()]).is_err() { continue; }
        let Ok(_reservation) = crate::session_list::reserve_removal(&store, &[id.clone()]) else { continue };
        match store.op_delete_session(&id) {
            Ok(true) => {
                // 与界面上的删除同一套两步（`commands::data::delete_session`）：store 进回收站，
                // wait 侧连 session_meta 一起清，不留孤儿。
                wait.clear_session(&id, true);
                eprintln!(
                    "[bridge] seed session={id} recycled: idle {}min without a wait",
                    SEED_IDLE_RECYCLE_MS / 60_000
                );
                recycled = true;
            }
            Ok(false) => {}
            Err(error) => eprintln!("[bridge] recycle seed session={id} failed: {error}"),
        }
    }
    recycled
}

/// 探一拍还在「回复中」的会话，并收束已经收工的那些。返回值表示侧栏是否需要重画。
///
/// **读库这一段绝不能压在 wait 锁上。** `SqliteBubbles` 的 `busy_timeout` 是 3 秒，
/// Cursor 正在写的时候一次读可以等满，而那把锁是每一次界面操作都要抢的——
/// 过程镜像第二轮正是栽在这上面（「点一下收起面板，界面僵三秒」）。
/// 所以顺序钉死为：持锁取名单 → 放锁 → 读库 → 再持锁记结果。
fn pulse_replying(app: &AppHandle, wait: &WaitState) -> bool {
    let targets = wait.replying_targets();
    // 定位不到 Cursor 库时探针根本没被 manage，此时全员走盲等兜底。
    let probe = app.try_state::<Arc<LivenessProbe>>();
    if let Some(probe) = probe.as_ref() {
        // 上一拍还在回复中、这一拍不在了的会话，这一轮就算结束了——不管它走的是新等待、
        // 谓词说停、工具中止、手机停止还是天花板。探针里记着的「本轮起的未落定工具」
        // 此后不再是任何证据，必须在**发现路径跑之前**清掉；不清的话，天花板刚把
        // 「回复中」摘掉，下一拍发现路径就拿同一条 loading 残骸再点亮，每 30 分钟一轮
        // （2026-09-06 实测）。放在这里而不是 wait 的每个出口：wait 是核心模块，
        // 不该反过来依赖可缺席的 mirror。
        static PREVIOUS: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
        let current: BTreeSet<String> = targets.iter().filter_map(|(_, c)| c.clone()).collect();
        let mut previous = PREVIOUS
            .get_or_init(|| Mutex::new(BTreeSet::new()))
            .lock()
            .expect("replying composer set poisoned");
        for composer_id in ended_since(&previous, &current) {
            probe.settle(&composer_id);
        }
        *previous = current;
    }
    let discovered = discover_active_sessions(app, wait, probe.as_deref());
    if targets.is_empty() {
        return discovered;
    }
    if let Some(probe) = probe.as_ref() {
        // keep 集合要连**发现候选**一起留：只留回复中目标的话，候选的基线每拍被丢，
        // 下一拍又是「首次见到」，于是永远发现不了任何动静。
        let mut keep: BTreeSet<String> = targets.iter().filter_map(|(_, c)| c.clone()).collect();
        keep.extend(discovery_candidates(app));
        probe.retain(&keep);
    }

    let mut ended = false;
    for (session_id, composer_id) in targets {
        let pulse = match (probe.as_ref(), composer_id.as_deref()) {
            (Some(probe), Some(composer_id))
                if crate::cursor_identity::looks_like_composer_id(composer_id) =>
            {
                probe.pulse(composer_id)
            }
            // 没带 composerId，或带的是 mcp / grok 号：Cursor 库对不上，探了只会误报停。
            _ => Pulse::Unavailable,
        };
        // Quiet / Unavailable 在状态机里是空操作：思考期库里必然静默。
        // Aborted / 谓词 false 当场收掉回复中。
        ended |= wait.note_pulse(&session_id, pulse, crate::store::now_ms());
    }
    ended || !wait.sweep_replying(crate::store::now_ms()).is_empty() || discovered
}

/// 上一拍在、这一拍不在的 composer：刚离开「回复中」的那些。
fn ended_since(previous: &BTreeSet<String>, current: &BTreeSet<String>) -> Vec<String> {
    previous.difference(current).cloned().collect()
}

/// Cursor 点停止之后，把还挂着的 `wait_for_user_input` 撤掉。
///
/// 读库在锁外。没有 IdentityResolver（定位不到 Cursor 库）就不动——那时候本来
/// 也认不出工具气泡。
fn sweep_cursor_aborted_waits(app: &AppHandle, wait: &WaitState) -> bool {
    let Some(resolver) = identity_resolver(app) else {
        return false;
    };
    let queued = wait.queued_waits();
    if queued.is_empty() {
        return false;
    }
    let now = crate::store::now_ms();
    let mut cancelled = false;
    for item in queued {
        // Grok 的工具不在 Cursor 库里。拿正文去对 Cursor 气泡，既慢，也会把还开着的
        // 等待误判成已中止。
        // Grok、Claude、ChatGPT 的工具都不在 Cursor 库里。
        if item.grok {
            continue;
        }
        let composer_id = item.composer_id.as_deref().or_else(|| {
            crate::cursor_identity::looks_like_composer_id(&item.session_id)
                .then_some(item.session_id.as_str())
        });
        let fate = resolver.fate_of_wait_call(composer_id, &item.message);
        if wait.observe_cursor_tool(&item.request_id, fate, now) {
            cancelled = true;
        }
    }
    cancelled
}

/// 一拍最多探几个候选、候选名单本身最多留几个。
///
/// 一次前缀查询实测 1.5 ms，所以每拍 6 个是 9 ms 的上界；24 个候选约四秒轮一圈，
/// 对一个状态指示灯足够。不封的话，侧栏有多少会话就是每秒多少次读库。
const DISCOVER_PER_TICK: usize = 6;
const DISCOVER_CANDIDATES: usize = 24;

fn discovery_candidates(app: &AppHandle) -> Vec<String> {
    app.state::<crate::store::Store>()
        .composer_session_ids(DISCOVER_CANDIDATES)
}

/// 找出「自己动起来了」的会话。
///
/// `replying` 原本只有「用户经 linger 回复过」一个入口，于是用户在 Cursor 里直接
/// 推进对话时，侧栏说离线、过程镜像却在滚。这一遍把镜像早就掌握的事实接进状态：
/// 会话 id 就是 composerId，问一句 Cursor 的库就知道那边动没动。
///
/// 轮转着探，游标是进程级的——每拍换一批，不让前几个候选把配额占死。
fn discover_active_sessions(
    app: &AppHandle,
    wait: &WaitState,
    probe: Option<&Arc<LivenessProbe>>,
) -> bool {
    let Some(probe) = probe else {
        return false;
    };
    let candidates = discovery_candidates(app);
    if candidates.is_empty() {
        return false;
    }
    static CURSOR: AtomicUsize = AtomicUsize::new(0);
    let start = CURSOR.fetch_add(DISCOVER_PER_TICK, Ordering::Relaxed);
    let mut lit = false;
    for offset in 0..DISCOVER_PER_TICK.min(candidates.len()) {
        let session_id = &candidates[(start + offset) % candidates.len()];
        // 首次只建基线：那一刻没有任何证据说明对面在干活，报「在动」就是凭空点亮。
        if probe.pulse_since_baseline(session_id) != Pulse::Moved {
            continue;
        }
        lit |= wait.note_composer_activity(session_id, session_id, crate::store::now_ms());
    }
    lit
}

/// 「回复中」目标的执行谓词轮询间隔。比 wait ticker 松：一次 SSE 往返是 webview
/// 里的一次同步调用，2 秒一轮对一个状态点足够，也给 6s 停止宽限留了几次确认机会。
const REPLYING_STATUS_POLL: Duration = Duration::from_secs(2);
/// 单次 `composer.getStatus` 的超时。hook 侧是 `allComposersData` 的内存读，正常
/// 毫秒级；3 秒兜的是 webview 卡死——超时就当这一轮问不出来，交给别的信号层。
const REPLYING_STATUS_TIMEOUT: Duration = Duration::from_secs(3);

/// 从 `composer.getStatus` 的载荷里读「此刻是否在执行」。
///
/// 口径与补丁 hook 的权威链一致：`lingerIsComposerRunning`（Cursor 内部
/// `isComposerRunning`，最直接）优先，缺了才看 `lingerIsGenerating`（hook 合成的
/// 权威链结果）。都不是 bool（旧版补丁没这些字段、composer 不在册时返回 null）
/// = 不知道——**绝不猜成停**。
pub(crate) fn running_hint(status: &Value) -> Option<bool> {
    if let Some(running) = status
        .get("lingerIsComposerRunning")
        .and_then(Value::as_bool)
    {
        return Some(running);
    }
    status.get("lingerIsGenerating").and_then(Value::as_bool)
}

/// 离线续聊专用：只认权威 `lingerIsComposerRunning`。
///
/// `lingerIsGenerating` 会吃 `data.status==="generating"` 残留和
/// `canComposerSubmit` 反推，第一次离线发送会被它挡住、只点亮不 submit。
/// 缺 running、只有 generating → 当成没在跑（走 kick）。两个键都没有 → 不知道。
pub(crate) fn resume_running_hint(status: &Value) -> Option<bool> {
    if let Some(running) = status
        .get("lingerIsComposerRunning")
        .and_then(Value::as_bool)
    {
        return Some(running);
    }
    if status
        .get("lingerIsGenerating")
        .and_then(Value::as_bool)
        .is_some()
    {
        return Some(false);
    }
    None
}

/// `composer.getStatus` 只问 Cursor 的 composer UUID。
///
/// Grok CLI / Grok Bot 的会话号、以及 `mcp-*` 这种铸号，问过去一定是「没在跑」。
/// 把那个 false 当成停止，会把还在写文件的一轮收成离线，发送就绕过待发队列。
pub(crate) fn replying_status_probe<'a>(
    session_id: &str,
    composer_id: Option<&'a str>,
) -> Option<&'a str> {
    if crate::platforms::is_grok_id(session_id)
        || crate::platforms::is_grok_bot_id(session_id)
        || crate::platforms::is_chatgpt_id(session_id)
        || crate::platforms::is_antigravity_id(session_id)
        || crate::platforms::acp_cli::spec_for_id(session_id).is_some()
        || crate::platforms::grok::global().tracks_mirror(session_id)
    {
        return None;
    }
    let composer_id = composer_id?;
    crate::cursor_identity::looks_like_composer_id(composer_id).then_some(composer_id)
}

/// 拿补丁的权威执行谓词做「回复中」的精确同步。
///
/// DB 探针在纯思考期只看得见静默（思考/正文气泡跑完才落库），内存会话流也只在
/// 内容变化时发帧；`isComposerRunning` 是 Cursor 自己的「这一轮还没跑完」。
/// `true` → 保持回复中；明确 `false` → **立刻**离线；`null` / 问不到 /
/// 没有 SSE 客户端 = 不知道，**不收**（补丁未生效时靠工具 error / 新等待 / 天花板）。
///
/// 独立线程而不是挂在 wait ticker 上：`send_command` 是阻塞的 SSE 往返（最长
/// 3s × 客户端数），压在 ticker 上会拖慢超时/续期判定——与 `pulse_replying`
/// 「读库不持 wait 锁」是同一课。
pub fn spawn_replying_status_poller(app: AppHandle) {
    if let Err(error) = thread::Builder::new()
        .name("linger-replying-status-poller".into())
        .spawn(move || loop {
            thread::sleep(REPLYING_STATUS_POLL);
            let Some(wait) = app.try_state::<WaitState>() else {
                continue;
            };
            let targets: Vec<(String, String)> = wait
                .replying_targets()
                .into_iter()
                .filter_map(|(session_id, composer_id)| {
                    let composer_id = replying_status_probe(&session_id, composer_id.as_deref())?;
                    Some((session_id, composer_id.to_string()))
                })
                .collect();
            if targets.is_empty() {
                continue;
            }
            let Some(bridge) = app.try_state::<crate::autochat::LingerBridge>() else {
                continue;
            };
            let clients = bridge.connected_clients();
            if clients.is_empty() {
                // 有目标却没有一个 hook 在线 = 层 2 整层失明。这行是排障的第一问。
                throttled_status_miss_log("-", "no sse clients");
                continue;
            }
            for (session_id, composer_id) in targets {
                // 谓词是 per-window service，别的窗口 host 的 composer 可能报
                // false/null——任一 client 说 true 就算在执行（短路即停）。
                // 没有一个说 true 时，把每个 client 的答复原样记下来：排障时
                // 「false / 没字段 / 报错」是三种完全不同的病。
                let mut saw_true = false;
                let mut saw_false = false;
                let mut reasons = String::new();
                for client in &clients {
                    let verdict = bridge
                        .send_command(
                            client,
                            "composer.getStatus",
                            json!({ "composerId": composer_id }),
                            Some(REPLYING_STATUS_TIMEOUT),
                        )
                        .map(|status| running_hint(&status));
                    match verdict {
                        Ok(Some(true)) => {
                            saw_true = true;
                            break;
                        }
                        Ok(Some(false)) => {
                            saw_false = true;
                            reasons.push_str(&format!("{client}:false "));
                        }
                        Ok(None) => reasons.push_str(&format!("{client}:none ")),
                        Err(error) => reasons.push_str(&format!("{client}:err({error}) ")),
                    }
                }
                let now = crate::store::now_ms();
                if saw_true {
                    wait.note_running(&session_id, true, now);
                    throttled_status_log(&composer_id);
                    continue;
                }
                if saw_false {
                    // 任一窗口明确说停、且没有别的窗口说还在跑。错窗口的 false
                    // 会被宿主窗口的 true 短路；问不到（none/err）不当停。
                    // 有离线续聊 stash 时先 kick，不要先 end_replying 把字清掉。
                    match crate::autochat::on_replying_probe_false(wait.has_resume(&session_id)) {
                        crate::autochat::ReplyingProbeFalse::Kick => {
                            let store = app.try_state::<crate::store::Store>();
                            match store.and_then(|store| {
                                crate::commands::flush_stashed_resume(
                                    &store,
                                    &wait,
                                    &bridge,
                                    &session_id,
                                )
                                .ok()
                            }) {
                                Some(true) => {
                                    emit_state(Some(&app), &wait);
                                    throttled_status_log(&composer_id);
                                }
                                _ => {
                                    if wait.note_running(&session_id, false, now) {
                                        emit_state(Some(&app), &wait);
                                    }
                                    throttled_status_stop_log(&composer_id, reasons.trim_end());
                                }
                            }
                        }
                        crate::autochat::ReplyingProbeFalse::End => {
                            if wait.note_running(&session_id, false, now) {
                                emit_state(Some(&app), &wait);
                            }
                            throttled_status_stop_log(&composer_id, reasons.trim_end());
                        }
                    }
                    continue;
                }
                throttled_status_miss_log(&composer_id, reasons.trim_end());
            }
        })
    {
        eprintln!("[wait] spawn replying status poller failed: {error}");
    }
}

/// 30 秒一条的节流日志：真机验证「静默执行段靠谓词续命」全靠它，又不刷屏。
fn throttled_status_log(composer_id: &str) {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = crate::store::now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now - last < 30_000 {
        return;
    }
    if LAST
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        eprintln!(
            "[wait] status poll keeps replying alive composer={}",
            &composer_id[..8.min(composer_id.len())]
        );
    }
}

/// 谓词明确说停时的节流日志（15s）。跟 no-evidence 分开：false 会启动宽限，
/// none/err 不会——排障时这两条不能混成一条。
fn throttled_status_stop_log(composer_id: &str, reasons: &str) {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = crate::store::now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now - last < 15_000 {
        return;
    }
    if LAST
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        eprintln!(
            "[wait] status poll composer stopped composer={} {}",
            &composer_id[..8.min(composer_id.len())],
            reasons
        );
    }
}

/// 层 2 问了却没拿到明确 true/false 时的节流日志（15s）。只在存在回复中目标
/// 时才会打，排障时它回答「到底是没客户端、字段缺失、还是报错」。
fn throttled_status_miss_log(composer_id: &str, reasons: &str) {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = crate::store::now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now - last < 15_000 {
        return;
    }
    if LAST
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        eprintln!(
            "[wait] status poll no-evidence composer={} {}",
            &composer_id[..8.min(composer_id.len())],
            reasons
        );
    }
}

/// 把主窗口叫到前面。第二个实例启动时的 `focusWindow` 帧走它，卡片点击也走它。
pub(crate) fn focus_main_window(app: Option<&AppHandle>) {
    let Some(window) = app.and_then(|app| app.get_webview_window(crate::MAIN_WINDOW_LABEL)) else {
        return;
    };
    // 最小化过的窗口 `set_focus` 叫不起来，得先 unminimize。
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

pub(crate) fn emit_state(app: Option<&AppHandle>, wait: &WaitState) {
    let Some(app) = app else {
        return;
    };
    let store = app.state::<crate::store::Store>();
    let live = app
        .try_state::<crate::autochat::LingerBridge>()
        .map(|bridge| bridge.composer_live());
    if let Err(e) = crate::commands::desktop_state::emit_state(app, &store, wait, live.as_ref()) {
        eprintln!("[bridge] emit linger:state failed: {e}");
    }
    // 手机端与桌面共用这同一个出帧口（ticker、bridge 断连、state_emitter 全走这里），
    // 各手机按自己的视角拼帧。没开手机同步时这一步是空转。
    if let Some(mobile) = app.try_state::<crate::mobile::MobileState>() {
        mobile.broadcast_state_with_live(&store, wait, live.as_ref());
    }
}

/// 通知正文最多带这么多个字符。系统通知只给两三行的位置，多带的部分会被系统截掉。
const REPLY_NOTICE_BODY_MAX: usize = 160;

/// 「一条回复刚到」的载荷。
///
/// 标题与归属都取**落定之后**的值：`apply_wait_title` 可能刚给会话改了名、
/// 盖章也可能刚被权威判据纠正过，通知上写的必须和侧栏是同一个。
fn reply_notice(app: Option<&AppHandle>, request: &WaitRequest) -> Option<Value> {
    let store = app?.state::<crate::store::Store>();
    Some(reply_notice_from_store(&store, request))
}

fn reply_notice_from_store(store: &crate::store::Store, request: &WaitRequest) -> Value {
    let (title, message_id) = store
        .read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|session| session.id == request.session_id)
                .map(|session| {
                    let message_id = session
                        .messages
                        .iter()
                        .rev()
                        .find(|message| {
                            message.role == "assistant"
                                && !message.body.trim_start().starts_with('⏳')
                        })
                        .map(|message| message.id.clone());
                    (session.title.clone(), message_id)
                })
        })
        .unwrap_or_else(|| (request.session_id.clone(), None));
    // 与 `persist_wait_request_to_store` 落盘那条消息取同一个字段，通知里的正文
    // 才和点进去看到的第一行对得上。原文是 Markdown，通知里只该是一句读得通的话：
    // 先去记号（`## ` / `**` / `- ` / 链接 / 反引号……）再压行截断，弹框与手机推送共用这一份。
    let body = if request.message.is_empty() {
        &request.prompt
    } else {
        &request.message
    };
    let plain = crate::markdown_plain::markdown_to_plain(body);
    json!({
        "sessionId": request.session_id,
        // 同文重发沿用已落盘的气泡 ID；新的回答即使正文相同也有自己的 ID。
        "messageId": message_id,
        "title": title,
        "workspace": store.session_workspace(&request.session_id),
        "body": one_line(&plain, REPLY_NOTICE_BODY_MAX),
        "ts": crate::store::now_ms(),
    })
}

/// 这一轮第一次把等待挂进队列、并且还在等人时，才点未读、弹提醒、响一声。
///
/// 不看气泡去重。Grok 的文件镜像会先把答复写进聊天，`repeats_last_assistant_bubble`
/// 因此在第一次等待上就是 true；拿它挡通知，侧栏永远不亮未读点。
/// 队列里已经有同一句的续接在 `adopt_renewal` 里直接返回，不会走到这里。
/// 暂存恢复或手机待发队列已经替用户回掉时，这条等待不再等人，也不叫。
fn should_announce_reply(delivered_stash: bool, delivered_from_outbox: bool) -> bool {
    !delivered_stash && !delivered_from_outbox
}

/// 把「一条回复刚到」告诉前端。侧栏据此给那行会话点上未读点。
///
/// 这个事件曾经是应用窗口内那张右下角卡片的数据源，2026-08-13 改走系统通知时一并停发。
/// 现在两者并存，分工不同：**右下角弹框（`reply_toast`，Linger 自己的置顶小窗）负责把人叫回来**
/// （窗口不在前台时应用内什么都看不见），**这个事件负责让人回来之后一眼看出是哪条会话答完了**。
///
/// 未读态刻意留在前端（`AppShell` 的 `lingerUnreadSessions`）而不做成 `Session` 上的字段：
/// 前端 `sessionStore` 的深比较只看 `id/title/pinned/pin_origin/payload/messages`，
/// 「用户点开会话 → 清未读」那一帧什么都没动，会被静默吞掉，圆点就永远不灭。
///
/// 没有单测：断言 `app.emit` 需要一个真的 `AppHandle`。改为由**代码位置**保证——
/// 它和桌面弹框、提示音挤在「等待还等人」那一个 `if` 里，三者要么一起发、要么一起不发。
/// 手机推送不在这个 `if` 里：回复完成就推，只由免打扰和系统限制挡住。
fn emit_reply_notice(app: Option<&AppHandle>, notice: Option<&Value>) {
    let (Some(app), Some(notice)) = (app, notice) else {
        return;
    };
    if let Err(e) = app.emit("linger:reply", notice) {
        eprintln!("[bridge] emit linger:reply failed: {e}");
    }
}

/// 「回复到了」的提示音。弹框不出声（见 `reply_sound` 模块头），声音由这里单独发。
///
/// 响不响、响什么由 [`crate::reply_sound::choose`] 决定（纯函数，有单测）；这里只负责把
/// `Settings` 取出来交过去。播放在另一个线程上，桥接线程不会为它停住。
fn ring_reply_sound(app: Option<&AppHandle>, session_id: &str) {
    let Some(app) = app else {
        return;
    };
    let settings = app
        .state::<crate::store::Store>()
        .read(|d| d.settings.clone());
    crate::reply_sound::ring(&settings, session_id);
}

/// 发一条系统通知。发不出去只记一行就算了：通知是锦上添花，让它把调用方的流程带崩不值当。
/// Windows 上未安装/无 AppUserModelID 的进程发 toast 就会走到失败分支。
///
/// 「回复到了」自 2026-09-07 起不再走它（改成 `reply_toast` 的置顶小窗，只在建窗失败时回落到
/// 这里）；补丁被覆盖的提醒（`auto_chat_hook.rs`）仍走它。
pub(crate) fn notify_system(app: &AppHandle, title: &str, body: &str) {
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        eprintln!("[bridge] system notification failed: {e}");
    }
}

/// 压成一行再截断。通知正文是紧凑的多行省略布局，留着换行只会白占那两三行位置。
fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    // 按 `chars` 切而不是按字节：中文正文按字节切会切出半个字符，`String` 直接 panic。
    flat.chars().take(max).collect::<String>() + "…"
}

#[derive(Default)]
struct StatePushSignal {
    dirty: Mutex<bool>,
    ready: Condvar,
}

fn state_push_signal() -> &'static StatePushSignal {
    static SIGNAL: OnceLock<StatePushSignal> = OnceLock::new();
    SIGNAL.get_or_init(StatePushSignal::default)
}

/// 声明「数据改了，前端该重画了」。合并后由后台线程推一帧 `linger:state`。
///
/// 前端**不轮询**会话状态：`sessionStore` 的 `sessions` / `activeSessionId` 只在收到
/// `linger:state` 走 `applyState` 时才写，而每个改数据的命令在前端都是「invoke 完就算完」，
/// 既不重新拉状态也不本地打补丁。所以后端不推 = 界面不动。
///
/// 之所以合并而不是当场推：批量删除在前端是 `deleteSessions(ids)` 里的**逐条循环**
/// （没有批量命令），删 N 个会话就是 N 次 `delete_session`。而每帧都要把整库
/// （全部会话 + 全部消息）序列化一遍再过 IPC，逐条同步推等于 N 份全量快照，
/// 会话一多删一次就卡住。
pub(crate) fn request_state_push() {
    let signal = state_push_signal();
    let mut dirty = signal.dirty.lock().expect("state push lock poisoned");
    *dirty = true;
    signal.ready.notify_one();
}

/// 合并循环本体。`push` 返回 false 时退出（只有测试会用到）。
///
/// 清脏标记必须排在 `push` 读数据**之前**。反过来先读后清的话，落在「读完」与「清掉」
/// 之间的那次改动既没进这一帧快照、脏标记又被抹掉，于是永远不会被推出去。
/// 现在这个顺序最坏只是多推一帧，不会丢。
fn run_state_emitter(signal: &StatePushSignal, coalesce: Duration, mut push: impl FnMut() -> bool) {
    loop {
        {
            let mut dirty = signal.dirty.lock().expect("state push lock poisoned");
            while !*dirty {
                dirty = signal.ready.wait(dirty).expect("state push lock poisoned");
            }
        }
        thread::sleep(coalesce);
        {
            let mut dirty = signal.dirty.lock().expect("state push lock poisoned");
            *dirty = false;
        }
        if !push() {
            return;
        }
    }
}

pub fn spawn_state_emitter(app: AppHandle) {
    if let Err(error) = thread::Builder::new()
        .name("linger-state-emitter".into())
        .spawn(move || {
            run_state_emitter(state_push_signal(), STATE_PUSH_COALESCE, || {
                let wait = app.state::<WaitState>();
                emit_state(Some(&app), &wait);
                true
            })
        })
    {
        eprintln!("[state] spawn emitter failed: {error}");
    }
}

/// 启动后给存量会话补开场提问。实现在 [`backfill::spawn_retrofill`]：延迟 5 s，
/// 只碰 composerId 形状且第一条不是用户消息的活动会话。
pub fn spawn_retrofill(app: AppHandle) {
    backfill::spawn_retrofill(app);
}

/// 这条等待属于哪个工作区，按可信度取值。
///
/// composerId 优先。装上会话补丁后 `sessionId` 就是 composerId，但两个都试一遍——
/// 补丁把身份注在出参里，而载荷里的 `composerId` 与 `sessionId` 在过渡期未必是同一个
/// （老对话回传的还是 `mcp-<pid>-<n>`）。两条都反查不到才落到连接上报的工作区。
fn heartbeat_workspace_paths(app: Option<&AppHandle>, client_id: &str) -> Vec<String> {
    app.and_then(|app| app.try_state::<crate::autochat::LingerBridge>())
        .map(|bridge| bridge.workspace_paths_of(client_id))
        .unwrap_or_default()
}

/// composer 反查 > 该窗唯一托管心跳路径 > 连接上报 cwd > 未知。
fn rank_workspace_claim(
    composer_path: Option<String>,
    unique_managed: Option<String>,
    reported: Option<String>,
) -> WorkspaceClaim {
    if let Some(path) = composer_path {
        return WorkspaceClaim::Authoritative(path);
    }
    if let Some(path) = unique_managed {
        return WorkspaceClaim::Authoritative(path);
    }
    match reported {
        Some(path) => WorkspaceClaim::Reported(path),
        None => WorkspaceClaim::Unknown,
    }
}

/// Grok 先信 CLI 会话目录里的 cwd。进程 cwd 经常是 `linger.exe` 的 `target/release`。
/// Cursor 仍只信 composer / workspaceFolders。
fn grok_workspace_claim(
    wait: &WaitState,
    client_id: &str,
    request: &WaitRequest,
    claim: WorkspaceClaim,
) -> WorkspaceClaim {
    if request_client_engine(request) != Some("grok") {
        return claim;
    }
    if let Some(cwd) = request
        .grok_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .and_then(crate::platforms::grok_file::session_cwd)
    {
        return crate::commands::claim_from_grok_cli_cwd(&cwd);
    }
    if let Some(path) = claim.value() {
        if crate::commands::is_linger_host_output_dir(path) {
            return WorkspaceClaim::Unknown;
        }
        return WorkspaceClaim::Authoritative(path.to_string());
    }
    let Some(cwd) = wait.connection_cwd(client_id) else {
        return claim;
    };
    if crate::commands::is_linger_host_output_dir(&cwd) {
        return claim;
    }
    match crate::commands::verify_grok_workspace_path(&cwd) {
        Some(path) if !crate::commands::is_linger_host_output_dir(&path) => {
            WorkspaceClaim::Authoritative(path)
        }
        _ => claim,
    }
}

/// Linger 自己的 `grok agent` 从 `src-tauri` 起，cwd 不是用户项目。
fn is_linger_host_toolchain_dir(path: &str) -> bool {
    path.replace('\\', "/")
        .to_ascii_lowercase()
        .ends_with("/linger/src-tauri")
}

/// 内嵌 Grok 在回合结束时也会调 `wait_for_user_input`。它的桥 cwd 是 src-tauri，
/// 再铸一个新号就会多出一组「src-tauri」。正好只有一条会话在生成时，把等待接回那一条。
fn retarget_embedded_grok_wait(wait: &WaitState, client_id: &str, request: &mut WaitRequest) {
    if request_client_engine(request) != Some("grok") {
        return;
    }
    if !crate::cursor_identity::looks_minted(&request.session_id) {
        return;
    }
    let Some(cwd) = wait.connection_cwd(client_id) else {
        return;
    };
    if !is_linger_host_toolchain_dir(&cwd) {
        return;
    }
    let generating = crate::platforms::grok::generating_ids();
    if generating.len() != 1 || generating[0] == request.session_id {
        return;
    }
    eprintln!(
        "[bridge] grok host-cwd wait {} -> {}",
        request.session_id, generating[0]
    );
    request.session_id = generating[0].clone();
}

/// 外部 Grok 不带 sessionId 时会铸一个新号。这条 CLI 会话已经有侧栏行时，
/// 回复和「等待回复」要落在那一行上，而不是再开一个用户没在看的标签。
/// 0 行或不止一行都不猜。
fn retarget_grok_wait_to_bound_session(store: &crate::store::Store, request: &mut WaitRequest) {
    if request_client_engine(request) != Some("grok") {
        return;
    }
    let Some(incoming) = request
        .grok_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return;
    };
    let bound: Vec<String> = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|session| {
                ["grokSessionId", "acpSessionId"].iter().any(|key| {
                    session
                        .extra
                        .get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|id| id.trim() == incoming)
                })
            })
            .map(|session| session.id.clone())
            .collect()
    });
    let [only] = bound.as_slice() else {
        return;
    };
    if request.session_id == *only {
        return;
    }
    eprintln!(
        "[bridge] grok wait {} -> {only} bound to {incoming}",
        request.session_id
    );
    request.session_id = only.clone();
    if crate::cursor_identity::looks_like_composer_id(only) {
        request.composer_id = Some(only.clone());
    } else {
        request.composer_id = None;
    }
}

fn frame_bind_id(frame: &Value) -> Option<String> {
    let payload = frame.get("payload").unwrap_or(frame);
    for key in ["bindId", "bind_id"] {
        if let Some(value) = payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(value.to_string());
        }
    }
    None
}

/// 铸出来的 `mcp-*` 只在绑定号恰好命中一条时收回那条 Claude / ChatGPT 行。
/// 没有绑定号、或多条命中时不猜，等待留在自己的铸号上。
pub(crate) fn pick_owned_retarget(bind_hits: &[String]) -> Option<String> {
    if bind_hits.len() == 1 {
        Some(bind_hits[0].clone())
    } else {
        None
    }
}

fn retarget_owned_wait(
    store: &crate::store::Store,
    engine: &str,
    bind_id: Option<&str>,
    request: &mut WaitRequest,
) {
    if !crate::cursor_identity::looks_minted(&request.session_id) {
        return;
    }
    let bind_hits = store.read(|data| {
        let mut bind_hits = Vec::new();
        for session in &data.sessions.sessions {
            let platform = session
                .extra
                .get("platform")
                .and_then(Value::as_str)
                .unwrap_or("");
            let owned = match engine {
                "claude" => {
                    crate::platforms::is_claude_id(&session.id) || platform == "claude"
                }
                "chatgpt" => {
                    crate::platforms::is_chatgpt_id(&session.id) || platform == "chatgpt"
                }
                "kiro" => {
                    crate::platforms::is_kiro_id(&session.id) || platform == "kiro"
                }
                "kiro-ide" => crate::workflows::adapter::session_engine(session) == Some("kiro-ide"),
                _ => false,
            };
            if !owned || crate::cursor_identity::looks_minted(&session.id) {
                continue;
            }
            if bind_id.is_some_and(|bind| {
                session
                    .extra
                    .get("lingerBindId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id == bind)
            }) {
                bind_hits.push(session.id.clone());
            }
        }
        bind_hits
    });
    let Some(target) = pick_owned_retarget(&bind_hits) else {
        return;
    };
    if request.session_id == target {
        return;
    }
    eprintln!(
        "[bridge] {engine} wait {} -> {target}",
        request.session_id
    );
    request.session_id = target;
    request.composer_id = None;
}

fn resolve_workspace_claim(
    app: Option<&AppHandle>,
    wait: &WaitState,
    client_id: &str,
    request: &WaitRequest,
) -> WorkspaceClaim {
    // External clients do not live in Cursor's composer database. Preserve their
    // per-conversation ownership instead of trusting a shared MCP connection.
    if matches!(request_client_engine(request), Some("chatgpt" | "kiro" | "kiro-ide" | "claude" | "antigravity")) {
        if let Some(app) = app {
            let store = app.state::<crate::store::Store>();
            if store.session_workspace_is_authoritative(&request.session_id) {
                if let Some(path) = store.session_workspace(&request.session_id) {
                    return WorkspaceClaim::Authoritative(path);
                }
            }
        }
        return WorkspaceClaim::Unknown;
    }
    let composer_path = request
        .composer_id
        .as_deref()
        .and_then(crate::commands::composer_workspace_path)
        .or_else(|| crate::commands::composer_workspace_path(&request.session_id));
    let unique_managed = unique_linger_managed_path(&heartbeat_workspace_paths(app, client_id));
    rank_workspace_claim(
        composer_path,
        unique_managed,
        wait.connection_workspace(client_id),
    )
}

fn retarget_chatgpt_wait_to_thread(store: &crate::store::Store, request: &mut WaitRequest, thread: &str) {
    let target = store.read(|data| {
        let sessions = &data.sessions;
        let target = crate::platforms::chatgpt_identity::resolve(sessions, thread)?;
        let row = sessions.sessions.iter().find(|s| s.id == target)?;
        let current = sessions.sessions.iter().find(|s| s.id == request.session_id);
        if let Some(current) = current {
            if !crate::platforms::chatgpt_identity::matches(current, thread) {
                return None;
            }
        } else if !crate::cursor_identity::looks_minted(&request.session_id)
            && !crate::platforms::chatgpt_identity::has_alias(row, &request.session_id)
            && request.session_id != format!("chatgpt-{thread}") {
            return None;
        }
        Some(target)
    });
    if let Some(target) = target {
        // The MCP link keeps its original auto-minted key for renewals and
        // reconnects. Remember that proven key even when no temporary row was
        // ever published, so a restart cannot split the conversation again.
        if target != request.session_id && crate::cursor_identity::looks_minted(&request.session_id) {
            let _ = store.mutate_sessions_if_dirty(|data| {
                let Some(row) = data.sessions.iter_mut().find(|row|
                    row.id == target && crate::platforms::chatgpt_identity::matches(row, thread)) else {
                    return ((), false);
                };
                if crate::platforms::chatgpt_identity::has_alias(row, &request.session_id) {
                    return ((), false);
                }
                let aliases = row.extra.entry("chatgptSessionAliases").or_insert_with(|| json!([]));
                let Some(aliases) = aliases.as_array_mut() else { return ((), false); };
                aliases.push(json!(request.session_id));
                ((), true)
            });
        }
        request.session_id = target;
        request.composer_id = None;
    }
}

/// 补上 Cursor 没交出来的会话身份（同步这一下）。
///
/// 库能唯一认定「这句话的 loading wait」且目标 UUID 没有别人的队头时以库为准；
/// 认不出则铸临时号，起 `watch_composer_identity` 对账。未认定的 UUID 不当落地号。
///
/// 返回 true = 已经认出来了，不必再起后台线程。
fn adopt_composer_identity(
    app: Option<&AppHandle>,
    wait: &WaitState,
    frame: &Value,
    request: &mut WaitRequest,
) -> bool {
    let resolver = app.and_then(identity_resolver);
    let resolved = resolver
        .as_ref()
        .and_then(|resolver| {
            if let Some(id) = request.tool_call_id.as_deref().filter(|id| !id.is_empty()) {
                if let Some(real) = resolver.resolve_now_with("", Some(id)) {
                    return Some(real);
                }
            }
            let by_call = if let Some(claimed) = claimed_composer_id(request) {
                resolver.resolve_claimed(claimed, &request.message)
            } else {
                resolver.resolve_now(&request.message)
            };
            by_call.or_else(|| {
                crate::cursor_identity::reconcile_text_prefix(&request.message)
                    .and_then(|prefix| resolver.composer_for_text_prefix(prefix))
            })
        })
        .filter(|real| !session_has_blocking_queued_wait(wait, real, request));
    let session_auto = frame
        .get("payload")
        .unwrap_or(frame)
        .get("sessionAuto")
        .and_then(Value::as_bool);
    settle_composer_identity(request, resolved, resolver.is_some(), session_auto)
}

fn wait_probe_text(request: &WaitRequest) -> &str {
    if request.message.is_empty() {
        request.prompt.as_str()
    } else {
        request.message.as_str()
    }
}

/// 目标 UUID 上已有另一条不同正文的排队 wait：不能把新 wait 并进旧队头。
/// 同文 = 续接候选，不挡落地，交给 `adopt_renewal`。
fn session_has_blocking_queued_wait(
    wait: &WaitState,
    composer_id: &str,
    request: &WaitRequest,
) -> bool {
    let text = wait_probe_text(request);
    wait.queued_waits()
        .iter()
        .any(|queued| queued.session_id == composer_id && queued.message != text)
}

fn mint_unconfirmed_session_id() -> String {
    static SEQ: AtomicUsize = AtomicUsize::new(1);
    format!(
        "mcp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// 库对账后的身份结论。`has_resolver=false`（测试 / 没挂 IdentityResolver）
/// 时不起 watch，避免空转。
fn settle_composer_identity(
    request: &mut WaitRequest,
    resolved: Option<String>,
    has_resolver: bool,
    session_auto: Option<bool>,
) -> bool {
    if let Some(real) = resolved {
        apply_resolved_composer(request, &real);
        return true;
    }
    if !has_resolver {
        return true;
    }
    if let Some(claimed) = claimed_composer_id(request).map(str::to_string) {
        let minted = mint_unconfirmed_session_id();
        eprintln!("[bridge] unconfirmed composer={claimed}; mint {minted}");
        request.session_id = minted;
        request.composer_id = None;
        return false;
    }
    if !crate::cursor_identity::adoptable(&request.session_id, session_auto) {
        return true;
    }
    false
}

/// 帧上已经带着的 composer UUID（补丁注入或 agent 回传）。临时号不算。
fn claimed_composer_id(request: &WaitRequest) -> Option<&str> {
    request
        .composer_id
        .as_deref()
        .filter(|id| crate::cursor_identity::looks_like_composer_id(id))
        .or_else(|| {
            crate::cursor_identity::looks_like_composer_id(&request.session_id)
                .then_some(request.session_id.as_str())
        })
}

/// 库里唯一认定这句话属于 `real`：帧上没有 id、是临时号、或 id 对不上，都改挂到 `real`。
fn apply_resolved_composer(request: &mut WaitRequest, real: &str) {
    if request.session_id == real && request.composer_id.as_deref() == Some(real) {
        return;
    }
    let claimed = claimed_composer_id(request);
    if claimed == Some(real) {
        request.session_id = real.to_string();
        request.composer_id = Some(real.to_string());
        return;
    }
    if let Some(old) = claimed.filter(|id| *id != real) {
        eprintln!(
            "[bridge] reject stale composer={old} -> {real} req={}",
            request.request_id
        );
    } else {
        eprintln!(
            "[bridge] adopt composer={real} req={} (bridge session was {})",
            request.request_id, request.session_id
        );
    }
    request.session_id = real.to_string();
    request.composer_id = Some(real.to_string());
}

/// 落盘前再等一小段，让侧栏第一帧就是分组后的会话。
///
/// 等不到就返回 false，后面仍铸临时号并交给后台 `watch_composer_identity`。
fn await_first_frame_identity(
    app: Option<&AppHandle>,
    wait: &WaitState,
    request: &mut WaitRequest,
    claimed: Option<&str>,
) -> bool {
    let Some(app) = app else {
        return false;
    };
    let Some(resolver) = identity_resolver(app) else {
        return false;
    };
    let message = request.message.clone();
    let tool_call_id = request.tool_call_id.clone();
    let interval = Duration::from_millis(700);
    let composer_id = if tool_call_id.as_deref().is_some_and(|id| !id.is_empty()) {
        resolver.watch_with(
            &message,
            tool_call_id.as_deref(),
            FIRST_FRAME_IDENTITY_WAIT,
            interval,
        )
    } else if let Some(claimed) = claimed.filter(|id| !id.is_empty()) {
        resolver.watch_claimed_with(claimed, &message, FIRST_FRAME_IDENTITY_WAIT, interval)
    } else {
        resolver.watch_with(&message, None, FIRST_FRAME_IDENTITY_WAIT, interval)
    };
    let Some(composer_id) = composer_id else {
        return false;
    };
    if session_has_blocking_queued_wait(wait, &composer_id, request) {
        return false;
    }
    eprintln!(
        "[bridge] first-frame adopt composer={composer_id} req={}",
        request.request_id
    );
    apply_resolved_composer(request, &composer_id);
    true
}

fn identity_resolver(app: &AppHandle) -> Option<Arc<crate::cursor_identity::IdentityResolver>> {
    app.try_state::<Arc<crate::cursor_identity::IdentityResolver>>()
        .map(|state| state.inner().clone())
}

/// 一条还没认出 composer 身份的等待：后台守到身份出现时要用的全部信息。
struct PendingIdentity {
    request_id: String,
    /// 落盘时用的（桥接自动发的）号。
    session_id: String,
    /// 铸号前帧上的 composer UUID。watch 靠它点查，不能只守全局 200。
    claimed: Option<String>,
    message: String,
    tool_call_id: Option<String>,
    /// 等待带来的标题：只搬一条消息进新会话时，得把它一起带过去。
    title: Option<String>,
    /// 这条等待落成的那条消息的 id；`None` = 没落盘（无 app / 落盘失败）。
    message_id: Option<String>,
}

/// 起一条后台线程守到身份出现，然后把临时标签收编掉。
///
/// 三件事必须一起做，少一件都会留下一个半吊子状态：
/// 1. **队列改键**——不改的话用户在正确的窗口里按发送会得到「当前没有可匹配的等待」；
/// 2. **会话合并**——不并的话临时标签就永远留在侧栏，正是这轮要消灭的东西；
/// 3. **重新盖章**——composerId 是权威归属，顺手把工作区纠正过来。
///
/// 等待在这 6~9 秒里可能已经被用户回复或撤掉了：那时 `rebind_session` 回 false，
/// 但**消息仍然要搬**（它已经落在临时标签上了），所以合并照做。
///
/// 「合并」分两种：临时号上只有这条等待自己的消息 → 整条并入（临时标签消失，回到正确窗口）；
/// 临时号上**还有别的消息** → 那是另一条对话的历史（桥接把空闲号复用给了新对话；2026-09-07
/// 真机就把 A 对话的十条历史并进了 B 的 composer），只能搬这条等待自己的那一条，临时号原地不动。
fn watch_composer_identity(app: &AppHandle, pending: PendingIdentity) {
    let Some(resolver) = identity_resolver(app) else {
        return;
    };
    let app = app.clone();
    if let Err(e) = thread::Builder::new()
        .name("linger-identity".into())
        .spawn(move || {
            let PendingIdentity {
                request_id,
                session_id,
                claimed,
                message,
                tool_call_id,
                title,
                message_id,
            } = pending;
            let composer_id = if tool_call_id.as_deref().is_some_and(|id| !id.is_empty()) {
                resolver.watch_call(&message, tool_call_id.as_deref())
            } else {
                match claimed.as_deref() {
                    Some(claimed) if !claimed.is_empty() => resolver.watch_claimed(claimed, &message),
                    _ => resolver.watch(&message),
                }
            };
            let Some(composer_id) = composer_id else {
                eprintln!("[identity] 认不出 req={request_id}，留在 {session_id}");
                return;
            };
            if composer_id == session_id {
                return;
            }
            let wait = app.state::<WaitState>();
            if wait.queued_waits().iter().any(|queued| {
                queued.session_id == composer_id && queued.request_id != request_id
            }) {
                eprintln!(
                    "[identity] skip late adopt req={request_id} {session_id} -> {composer_id}: target already waiting"
                );
                return;
            }
            eprintln!("[identity] late adopt req={request_id} {session_id} -> {composer_id}");
            let store = app.state::<crate::store::Store>();
            crate::busy_auto::rekey_session(&store, &session_id, &composer_id);
            let workspace = crate::commands::composer_workspace_path(&composer_id);
            wait.rebind_session(&request_id, &composer_id, workspace.clone());
            adopt_into_composer_session(&store, &session_id, &composer_id, message_id.as_deref(), title.as_deref());
            if let Some(workspace) = workspace {
                let _ = store.op_restamp_workspace(&composer_id, &workspace);
            }
            request_state_push();
            // 认出 composerId 的这一刻，库里必然已有这一轮的气泡（身份就是从里面读出来的）：
            // 补丁没加载时（Cursor 3 glass 界面）用户那句只能从这里回来。已在后台线程，直接守。
            backfill::backfill_with_retry(&app, &composer_id);
            backfill::turn_ingest_with_retry(&app, &composer_id);
        })
    {
        eprintln!("[identity] 起不来后台线程: {e}");
    }
}

/// 把落在临时号 `session_id` 上的这条等待收编进 `composer_id`。
///
/// 临时号上只有它自己 → 整条并入；临时号上还有别的对话的历史（或没记下消息 id，无从分辨）→
/// 只搬 `message_id` 这一条，标题按等待带来的 title 补上，临时号留给它原来的对话继续用。
fn adopt_into_composer_session(
    store: &crate::store::Store,
    session_id: &str,
    composer_id: &str,
    message_id: Option<&str>,
    title: Option<&str>,
) {
    let shared_slot =
        message_id.is_some_and(|id| store.session_has_messages_other_than(session_id, id));
    if !shared_slot {
        if let Err(e) = store.op_merge_session(session_id, composer_id) {
            eprintln!("[identity] 合并会话失败 {session_id} -> {composer_id}: {e}");
        }
        return;
    }
    let message_id = message_id.expect("shared_slot implies a message id");
    match store.op_move_message(session_id, composer_id, message_id) {
        Ok(true) => eprintln!(
            "[identity] slot {session_id} carries another conversation; moved only message {message_id} -> {composer_id}"
        ),
        Ok(false) => eprintln!("[identity] message {message_id} no longer on {session_id}; nothing moved"),
        Err(e) => eprintln!("[identity] 搬消息失败 {session_id} -> {composer_id}: {e}"),
    }
    apply_wait_title(store, composer_id, title);
}

/// 回复完成就给手机推一条系统通知（Web Push），不看页面在前台还是后台。
/// 免打扰由 `MobileState::push_targets_for_turn` 排除。投递在它自己的后台线程里做；
/// 没跑 tauri（测试）或没有手机同步状态时什么都不做。
fn push_mobile_turn(app: Option<&AppHandle>, notice: Option<&Value>) {
    let (Some(app), Some(notice)) = (app, notice) else {
        return;
    };
    if let Some(mobile) = app.try_state::<crate::mobile::MobileState>() {
        mobile.push_turn(notice);
    }
}

/// 新等待入队后，把手机 outbox 里该会话的队首消息作为回复投出去。返回是否投出。
/// 没跑 tauri（测试）或没有手机同步状态时什么都不做。
pub(crate) fn deliver_mobile_outbox(app: &AppHandle, session_id: &str) -> bool {
    flush_mobile_outbox(Some(app), session_id)
}

fn flush_mobile_outbox(app: Option<&AppHandle>, session_id: &str) -> bool {
    let Some(app) = app else {
        return false;
    };
    let Some(mobile) = app.try_state::<crate::mobile::MobileState>() else {
        return false;
    };
    if mobile.outbox_len(session_id) == 0 {
        return false;
    }
    let host = crate::mobile::TauriHost(app.clone());
    mobile.flush_outbox(session_id, &host)
}

fn persist_wait_request(
    app: Option<&AppHandle>,
    wait: &WaitState,
    request: &WaitRequest,
    claim: &WorkspaceClaim,
    append_bubble: bool,
) -> Result<Option<String>, String> {
    let Some(app) = app else {
        return Ok(None);
    };
    let store = app.state::<crate::store::Store>();
    let result=persist_wait_request_to_store(&store, wait, request, claim, append_bubble);
    if result.is_ok(){crate::workflows::runtime::native(&request.session_id,crate::workflows::runtime::user_dispatch(&store,&request.session_id).as_deref(),crate::workflows::adapter::EvidenceKind::WaitSettled,&wait_bubble_body(request));}
    result
}

/// 这条等待落成气泡时的正文：与 `persist_wait_request_to_store` 追加的、与重发判定比的，
/// 必须是同一个函数算出来的同一串字，否则「同文」永远比不上。
fn wait_bubble_body(request: &WaitRequest) -> String {
    let text = if request.message.is_empty() {
        request.prompt.as_str()
    } else {
        request.message.as_str()
    };
    // 通知仍用 message/prompt（见 reply_notice_from_store），不把 base64 塞进 toast。
    crate::artifacts::body_with_images(text, &request.images)
}

fn repeats_last_assistant_bubble(app: Option<&AppHandle>, request: &WaitRequest) -> bool {
    let Some(app) = app else {
        return false;
    };
    let store = app.state::<crate::store::Store>();
    repeats_last_assistant_bubble_in_store(&store, request)
}

/// 这条等待的正文与会话**最后一条**消息逐字相同、且那条是 assistant = 模型把上一条回答
/// 又发了一遍。Grok 再严一点：这一轮里已经有助手气泡，或者用户刚发出的那句上方
/// 就是这句答复，都不再另起一条。返回值只决定写不写气泡，未读、提醒、提示音不看它。
fn repeats_last_assistant_bubble_in_store(
    store: &crate::store::Store,
    request: &WaitRequest,
) -> bool {
    let body = wait_bubble_body(request);
    let plain = crate::wait::plain_user_text(&body);
    store.read(|d| {
        let Some(session) = d
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == request.session_id)
        else {
            return false;
        };
        if request_client_engine(request) == Some("chatgpt")
            || session.extra.get("platform").and_then(Value::as_str) == Some("chatgpt")
        {
            return chatgpt_wait_replays_answer(&session.messages, &body);
        }
        if wait_reply_is_grok(request, session) {
            let last_user = session
                .messages
                .iter()
                .rposition(|message| message.role == "user");
            let turn_start = last_user.map(|index| index + 1).unwrap_or(0);
            if session.messages[turn_start..]
                .iter()
                .any(|message| message.role == "assistant")
            {
                return true;
            }
            if let Some(user_at) = last_user {
                if let Some(previous) = session.messages[..user_at]
                    .iter()
                    .rev()
                    .find(|message| message.role == "assistant")
                {
                    if crate::store::message_shows_same_answer(previous, &plain) {
                        return true;
                    }
                }
            }
        }
        session
            .messages
            .last()
            .is_some_and(|last| last.role == "assistant" && last.body == body)
    })
}

/// A renewed ChatGPT wait may arrive after the next user item was imported.
/// Check the current turn and the previous answer's remembered drafts, rather
/// than treating the intervening user item as proof that this is new output.
fn chatgpt_wait_replays_answer(messages: &[crate::store::Message], incoming: &str) -> bool {
    let (plain, images) = crate::wait::split_embedded_images(incoming);
    let same = |message: &crate::store::Message| {
        if message.role != "assistant" {
            return false;
        }
        let (_, shown_images) = crate::wait::split_embedded_images(&message.body);
        images == shown_images
            && if plain.is_empty() {
                message.body.trim() == incoming.trim()
            } else {
                crate::store::message_shows_same_answer(message, &plain)
            }
    };
    let last_user = messages.iter().rposition(|message| message.role == "user");
    let start = last_user.map(|at| at + 1).unwrap_or(0);
    messages[start..].iter().any(same)
        || last_user
            .and_then(|at| messages[..at].iter().rev().find(|m| m.role == "assistant"))
            .is_some_and(same)
}

fn wait_reply_is_grok(request: &WaitRequest, session: &crate::store::Session) -> bool {
    if request_client_engine(request) == Some("grok") {
        return true;
    }
    if request
        .grok_session_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
        || request.session_id.starts_with("grok-")
    {
        return true;
    }
    session
        .extra
        .get("platform")
        .and_then(serde_json::Value::as_str)
        == Some("grok")
}

fn wait_reply_is_grok_store(store: &crate::store::Store, request: &WaitRequest) -> bool {
    if request_client_engine(request) == Some("grok")
        || request
            .grok_session_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        || request.session_id.starts_with("grok-")
    {
        return true;
    }
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == request.session_id)
            .and_then(|session| session.extra.get("platform"))
            .and_then(serde_json::Value::as_str)
            == Some("grok")
    })
}

/// 临时号重发：正文已是同工作区某条 UUID 会话的最后一句 assistant → 把等待改挂到那条上。
///
/// 没有工作区 hint、0 条或 ≥2 条都不改。非临时号（用户钉的、已是 composerId）一律不动。
fn rebase_minted_wait_session_id(
    store: &crate::store::Store,
    request: &WaitRequest,
    claim: &WorkspaceClaim,
) -> Option<String> {
    if request_client_engine(request).is_some() {
        return None;
    }
    if !crate::cursor_identity::looks_minted(&request.session_id) {
        return None;
    }
    let hint = claim.value()?;
    let body = wait_bubble_body(request);
    store.unique_composer_id_with_last_assistant(&body, Some(hint))
}

fn maybe_rebase_minted_wait(
    store: &crate::store::Store,
    request: &mut WaitRequest,
    claim: &WorkspaceClaim,
) -> bool {
    let Some(real) = rebase_minted_wait_session_id(store, request, claim) else {
        return false;
    };
    eprintln!(
        "[bridge] rebase minted {} -> {real} reason=last-assistant-resend",
        request.session_id
    );
    request.session_id = real.clone();
    request.composer_id = Some(real);
    true
}

/// 生产落地：铸号只许在立刻续接成功时改挂到 UUID；否则改回铸号。
fn rebase_minted_wait_if_renewal(
    store: &crate::store::Store,
    wait: &WaitState,
    request: &mut WaitRequest,
    claim: &WorkspaceClaim,
    client_id: &str,
    reply_tx: mpsc::Sender<BridgeReply>,
) -> bool {
    let minted_session = request.session_id.clone();
    let minted_composer = request.composer_id.clone();
    if !maybe_rebase_minted_wait(store, request, claim) {
        return false;
    }
    if let Some(items) = wait.adopt_renewal(request, client_id, reply_tx) {
        stamp_renewed_followups(store, &request.session_id, wait_probe_text(request), None, &items);
        return true;
    }
    request.session_id = minted_session;
    request.composer_id = minted_composer;
    false
}

/// 第一条等待落在新铸的临时号上：若同工作区恰好一条还挂着预建标的会话，
/// 改挂过去，避免 upsert 出一条没有权威章的「未归类」。
///
/// 非临时号、没有工作区 hint、0 条或 ≥2 条预建，一律不改。盘上已经有这条 minted
/// 仍要贴——agent 回传旧临时号时 `knows_session` 为真，放弃就会再闪未归类。
/// 上报路径对不上预建章时不跨库回退：全库唯一预建经常是另一个项目的对话。
fn maybe_attach_wait_to_seed(
    store: &crate::store::Store,
    request: &mut WaitRequest,
    claim: &WorkspaceClaim,
) -> bool {
    if !crate::cursor_identity::looks_minted(&request.session_id) {
        return false;
    }
    let Some(hint) = claim.value() else {
        return false;
    };
    let Some(seed) = store.unique_seed_pending_for_workspace(Some(hint)) else {
        return false;
    };
    retarget_minted_wait(store, request, seed, "seed")
}

/// 临时号按同工作区唯一标题贴回已有 UUID。store 标题优先，其次 composer 表里已认识的那条。
///
/// Authoritative：只在同组里数唯一。Reported：同组对不上再试全库唯一权威标题（窗级
/// cwd 不可信）。claim 空：先 composer 表唯一 id（须已有权威章），再全库恰好一条
/// 权威同标题。空标题、非临时号、0 条或 ≥2 条，一律不改。
fn maybe_remap_minted_wait_by_title(
    store: &crate::store::Store,
    request: &mut WaitRequest,
    table_id: Option<&str>,
    claim: &WorkspaceClaim,
) -> bool {
    if !crate::cursor_identity::looks_minted(&request.session_id) {
        return false;
    }
    let Some(title) = request
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
    else {
        return false;
    };
    let same_group = |hint: &str| {
        store
            .unique_composer_id_with_title(title, Some(hint))
            .or_else(|| {
                table_id
                    .map(str::trim)
                    .filter(|id| crate::cursor_identity::looks_like_composer_id(id))
                    .filter(|id| store.knows_session(id))
                    .filter(|id| {
                        store
                            .session_workspace(id)
                            .is_some_and(|path| crate::commands::same_workspace(&path, hint))
                    })
                    .map(str::to_string)
            })
    };
    let table_authoritative = || {
        table_id
            .map(str::trim)
            .filter(|id| crate::cursor_identity::looks_like_composer_id(id))
            .filter(|id| store.knows_session(id))
            .filter(|id| store.session_workspace_is_authoritative(id))
            .map(str::to_string)
    };
    let mut reason = "unique-title";
    let real = match claim {
        WorkspaceClaim::Authoritative(hint) => same_group(hint),
        WorkspaceClaim::Reported(hint) => same_group(hint).or_else(|| {
            reason = "unique-title-authoritative";
            store.unique_authoritative_composer_id_with_title(title)
        }),
        WorkspaceClaim::Unknown => {
            if let Some(real) = table_authoritative() {
                reason = "unique-title-table";
                Some(real)
            } else {
                reason = "unique-title-authoritative";
                store.unique_authoritative_composer_id_with_title(title)
            }
        }
    };
    let Some(real) = real else {
        return false;
    };
    retarget_minted_wait(store, request, real, reason)
}

/// 回复完成这一刻：临时号贴到当前「回复中」的 composer UUID。
///
/// Authoritative：只在同组里 pick。Reported / 空 claim：同组没有命中时用全库
/// 「回复中」名单（窗级 cwd 不可信）。恰好 1 条就贴；多条只贴用户正在看的那条。
fn maybe_attach_wait_to_replying(
    store: &crate::store::Store,
    wait: &WaitState,
    request: &mut WaitRequest,
    claim: &WorkspaceClaim,
) -> bool {
    if !crate::cursor_identity::looks_minted(&request.session_id) {
        return false;
    }
    let mut ids = wait.attach_replying_composer_ids(crate::store::now_ms());
    if let Some(hint) = claim.value() {
        let same: Vec<String> = ids
            .iter()
            .filter(|id| {
                store
                    .session_workspace(id)
                    .is_some_and(|path| crate::commands::same_workspace(&path, hint))
            })
            .cloned()
            .collect();
        if !same.is_empty() {
            ids = same;
        } else if claim.is_authoritative() {
            return false;
        }
    }
    let active = store.read(|d| d.sessions.active_session_id.clone());
    let Some(real) = WaitState::pick_replying_composer(&ids, active.as_deref()) else {
        return false;
    };
    if wait
        .queued_waits()
        .iter()
        .any(|queued| queued.session_id == real)
    {
        return false;
    }
    let wait_title = request
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty());
    let session_title = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == real)
            .map(|session| session.title.clone())
    });
    let titles_match = match (wait_title, session_title.as_deref()) {
        (Some(want), Some(have)) => want == have.trim(),
        _ => false,
    };
    if wait_title.is_some() && !titles_match {
        return false;
    }
    if !claim.is_authoritative() && !titles_match {
        return false;
    }
    let reason = if ids.len() == 1 {
        "replying"
    } else {
        "active-replying"
    };
    retarget_minted_wait(store, request, real, reason)
}

/// 把 minted 等待改挂到 UUID，并立刻收编盘上还留着的那条临时会话。
fn retarget_minted_wait(
    store: &crate::store::Store,
    request: &mut WaitRequest,
    real: String,
    reason: &str,
) -> bool {
    if real == request.session_id {
        return false;
    }
    let minted = request.session_id.clone();
    eprintln!("[bridge] remap minted {minted} -> {real} reason={reason}");
    request.session_id = real.clone();
    request.composer_id = Some(real.clone());
    adopt_into_composer_session(store, &minted, &real, None, request.title.as_deref());
    true
}

#[allow(dead_code)]
fn minted_wait_fits_seed(
    store: &crate::store::Store,
    minted_id: &str,
    seed_workspace: Option<&str>,
) -> bool {
    match (
        store.session_workspace(minted_id).as_deref(),
        seed_workspace,
    ) {
        (Some(minted), Some(seed)) => crate::commands::same_workspace(minted, seed),
        _ => true,
    }
}

/// 预建晚于等待：队列里恰好一条还没权威分组的临时等待，收进这条预建。
/// 生产停用：`seed_if_unknown` 不再调用；上报 cwd 等于预建路径时仍会收错项目。
#[allow(dead_code)]
fn adopt_minted_waits_into_seed(
    store: &crate::store::Store,
    wait: &WaitState,
    composer_id: &str,
) -> bool {
    let seed_workspace = store.session_workspace(composer_id);
    let mut minted: Vec<_> = wait
        .queued_waits()
        .into_iter()
        .filter(|queued| crate::cursor_identity::looks_minted(&queued.session_id))
        .filter(|queued| !store.session_workspace_is_authoritative(&queued.session_id))
        .filter(|queued| {
            minted_wait_fits_seed(store, &queued.session_id, seed_workspace.as_deref())
        })
        .collect();
    if minted.len() != 1 {
        return false;
    }
    let pending = minted.remove(0);
    eprintln!(
        "[bridge] remap minted {} -> {composer_id} reason=late-seed",
        pending.session_id
    );
    crate::busy_auto::rekey_session(store, &pending.session_id, composer_id);
    wait.rebind_session(&pending.request_id, composer_id, seed_workspace.clone());
    let message_id = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == pending.session_id)
            .and_then(|session| {
                session
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == "assistant")
                    .map(|message| message.id.clone())
            })
    });
    adopt_into_composer_session(
        store,
        &pending.session_id,
        composer_id,
        message_id.as_deref(),
        None,
    );
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComposerStateEntry {
    pub composer_id: String,
    pub name: String,
    pub text: String,
    pub is_subagent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerSeedAction {
    Skipped,
    Seeded,
    TitleFilled,
}

pub(crate) fn parse_composer_state_entries(payload: &Value) -> Vec<ComposerStateEntry> {
    payload
        .get("composers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|composer| {
                    let composer_id = composer
                        .get("composerId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| crate::cursor_identity::looks_like_composer_id(id))?
                        .to_string();
                    let name = composer
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    let text = composer
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    let is_subagent = json_flag_is_true(composer.get("isSubagent"));
                    Some(ComposerStateEntry {
                        composer_id,
                        name,
                        text,
                        is_subagent,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn json_flag_is_true(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(true)) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(1) || n.as_u64() == Some(1),
        _ => false,
    }
}

/// 未置顶、名下没有等待、并且还挂着预建标或没有任何 assistant 气泡。
fn unused_subagent_seed(store: &crate::store::Store, wait: &WaitState, composer_id: &str) -> bool {
    if wait.has_pending_for_session(composer_id) {
        return false;
    }
    store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|session| session.id == composer_id)
            .is_some_and(|session| {
                !session.pinned
                    && (session.seed_pending_since.is_some()
                        || session
                            .messages
                            .iter()
                            .all(|message| message.role != "assistant"))
            })
    })
}

/// 已误建、且从未接到 Linger 等待的子代理行进回收站。返回是否真删了。
fn recycle_unused_subagent_seed(
    store: &crate::store::Store,
    wait: &WaitState,
    composer_id: &str,
) -> bool {
    if !store.knows_session(composer_id) || !unused_subagent_seed(store, wait, composer_id) {
        return false;
    }
    let Some(_boundary) = crate::session_list::try_removal_boundary() else { return false; };
    if crate::session_list::guard_removal(store, &[composer_id.to_owned()]).is_err() { return false; }
    let Ok(_reservation) = crate::session_list::reserve_removal(store, &[composer_id.to_owned()]) else { return false };
    match store.op_delete_session(composer_id) {
        Ok(true) => {
            wait.clear_session(composer_id, true);
            eprintln!("[bridge] recycle subagent session={composer_id}");
            true
        }
        Ok(false) => false,
        Err(error) => {
            eprintln!("[bridge] recycle subagent session={composer_id} failed: {error}");
            false
        }
    }
}

/// 补丁上报的一条对话：未知且工作区已装 Linger 规则就预建；已认识则只补占位标题。
pub(crate) fn apply_composer_state_entry(
    store: &crate::store::Store,
    wait: &WaitState,
    entry: &ComposerStateEntry,
    workspace: Option<&str>,
    linger_managed: bool,
    now: i64,
) -> Result<ComposerSeedAction, String> {
    if !crate::cursor_identity::looks_like_composer_id(&entry.composer_id) {
        return Ok(ComposerSeedAction::Skipped);
    }
    if entry.is_subagent {
        recycle_unused_subagent_seed(store, wait, &entry.composer_id);
        return Ok(ComposerSeedAction::Skipped);
    }
    if store.knows_session(&entry.composer_id) {
        if entry.name.is_empty() {
            return Ok(ComposerSeedAction::Skipped);
        }
        let unnamed = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|session| session.id == entry.composer_id)
                .is_some_and(|session| {
                    if session.title.trim() == entry.name {
                        return false;
                    }
                    session.title.trim().is_empty()
                        || session.title == session.id
                        || session.title_provisional
                })
        });
        if !unnamed {
            return Ok(ComposerSeedAction::Skipped);
        }
        store.op_rename(&entry.composer_id, entry.name.clone())?;
        return Ok(ComposerSeedAction::TitleFilled);
    }
    if !linger_managed {
        return Ok(ComposerSeedAction::Skipped);
    }
    let seed_text = if !entry.name.is_empty() {
        entry.name.as_str()
    } else {
        entry.text.as_str()
    };
    if seed_text.is_empty() {
        return Ok(ComposerSeedAction::Skipped);
    }
    if seed_if_unknown(
        store,
        wait,
        &entry.composer_id,
        seed_text,
        &[],
        workspace,
        now,
    )? {
        return Ok(ComposerSeedAction::Seeded);
    }
    Ok(ComposerSeedAction::Skipped)
}

/// 补丁第一拍 composer 表：把 Linger 还不认识、且属于已托管工作区的对话预建出来。
pub(crate) fn seed_sessions_from_composer_state(
    app: &AppHandle,
    bridge: &crate::autochat::LingerBridge,
    payload: &Value,
) {
    let store = app.state::<crate::store::Store>();
    let wait = app.state::<WaitState>();
    let client_id = payload
        .get("clientId")
        .and_then(Value::as_str)
        .unwrap_or("");
    request_reconnect_reconcile(app, client_id);
    let now = crate::store::now_ms();
    let mut changed = 0usize;
    for entry in parse_composer_state_entries(payload) {
        let lookup = crate::commands::composer_workspace_path(&entry.composer_id);
        let mut candidates = bridge.workspace_paths_of(client_id);
        if let Some(ws) = lookup.as_deref() {
            if !candidates
                .iter()
                .any(|path| crate::commands::same_workspace(path, ws))
            {
                candidates.push(ws.to_string());
            }
        }
        crate::commands::ensure_rules_for_open_workspaces(&candidates);
        let managed = any_workspace_is_linger_managed(&candidates);
        let workspace = seed_workspace_stamp(lookup.as_deref(), &candidates);
        let mut entry = entry;
        if crate::commands::composer_is_subagent(&entry.composer_id) == Some(true) {
            entry.is_subagent = true;
        }
        match apply_composer_state_entry(&store, &wait, &entry, workspace.as_deref(), managed, now)
        {
            Ok(ComposerSeedAction::Seeded) => {
                eprintln!(
                    "[bridge] seed session={} from composer state workspace={}",
                    entry.composer_id,
                    workspace.as_deref().unwrap_or("none")
                );
                changed += 1;
            }
            Ok(ComposerSeedAction::TitleFilled) => {
                eprintln!(
                    "[bridge] title from composer state session={} name={}",
                    entry.composer_id, entry.name
                );
                changed += 1;
            }
            Ok(ComposerSeedAction::Skipped) => {}
            Err(error) => eprintln!(
                "[bridge] composer state session={} failed: {error}",
                entry.composer_id
            ),
        }
    }
    if apply_restore_replying_from_live(&store, &wait, bridge, payload, client_id) {
        changed += 1;
    }
    if changed > 0 {
        request_state_push();
    }
}

/// 重启后 SSE composer 表第一拍：已知 UUID 正在生成、队列没 wait → 点亮「回复中」。
///
/// 窗口内碰撞 / 未知号 / 已有 wait 都不点。调用方负责「每 client 只扫一轮」。
pub(crate) fn restore_replying_from_live(
    known: &BTreeSet<String>,
    generating_ids: &BTreeSet<String>,
    queued: &BTreeSet<String>,
) -> Vec<String> {
    let mut lit: Vec<String> = generating_ids
        .iter()
        .filter(|id| known.contains(*id) && !queued.contains(*id))
        .cloned()
        .collect();
    lit.sort();
    lit
}

fn generating_composer_ids(payload: &Value) -> BTreeSet<String> {
    payload
        .get("composers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|composer| {
                    if !composer
                        .get("generating")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        return None;
                    }
                    composer
                        .get("composerId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| crate::cursor_identity::looks_like_composer_id(id))
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn generating_ids_from_live(live: &Value) -> BTreeSet<String> {
    let Some(map) = live.as_object() else {
        return BTreeSet::new();
    };
    map.iter()
        .filter_map(|(id, row)| {
            if !crate::cursor_identity::looks_like_composer_id(id) {
                return None;
            }
            row.get("generating")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                .then(|| id.clone())
        })
        .collect()
}

/// 每个 client 只扫一轮。`generating` 仍为空时不占名额，避免第一张暖身表把恢复吃掉。
fn claim_restore_replying_for_client(client_id: &str) -> bool {
    static SEEN: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    let Ok(mut seen) = SEEN.get_or_init(|| Mutex::new(BTreeSet::new())).lock() else {
        return false;
    };
    seen.insert(client_id.to_string())
}

/// 空 generating 不占一次性；至少看见一个正在生成的 UUID 才扫。
fn restore_scan_ready(generating: &BTreeSet<String>) -> bool {
    !generating.is_empty()
}

fn apply_restore_replying_from_live(
    store: &crate::store::Store,
    wait: &WaitState,
    bridge: &crate::autochat::LingerBridge,
    payload: &Value,
    client_id: &str,
) -> bool {
    let mut generating = generating_composer_ids(payload);
    generating.extend(generating_ids_from_live(&bridge.composer_live()));
    if !restore_scan_ready(&generating) {
        return false;
    }
    if !claim_restore_replying_for_client(client_id) {
        return false;
    }
    let known: BTreeSet<String> = store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .filter(|session| crate::cursor_identity::looks_like_composer_id(&session.id))
            .map(|session| session.id.clone())
            .collect()
    });
    let queued: BTreeSet<String> = wait
        .queued_waits()
        .into_iter()
        .map(|item| item.session_id)
        .collect();
    let now = crate::store::now_ms();
    let mut lit_any = false;
    for session_id in restore_replying_from_live(&known, &generating, &queued) {
        if wait.note_composer_activity(&session_id, &session_id, now) {
            eprintln!("[bridge] restore replying session={session_id} from composer generating");
            lit_any = true;
        }
    }
    lit_any
}

/// 新等待是否可以把活动会话切到自己名下。
///
/// 无条件 `op_set_active` 会在用户正对着 A 会话时被 B 会话的等待把视图抢走。
/// 更糟的是 MCP 侧 sessionId 缺省绑在进程 pid 上（`linger_mcp_bridge.js` 里的
/// `args.sessionId || "mcp-" + process.pid`）：agent 少传一次 sessionId，就会凭空
/// 多出一个会话、把活动会话拖过去，同一段对话被劈成两半。用户切回原会话再发送时
/// 该会话名下已经没有等待，`resolve_front(activeSessionId)` 匹配不到，前端弹
/// 「发送失败：当前没有可匹配的等待」。
///
/// 只在用户还没有可看的会话时跟过去：没有活动会话，或活动会话已经被删掉。
/// 只要屏幕上还停着一条真实会话，哪怕它名下已经没有待回复等待（刚回完、
/// 正在等模型），也不抢——答完用弹框 / 未读 / 提示音叫人，人自己点进去。
fn should_focus_wait_session(store: &crate::store::Store, session_id: &str) -> bool {
    let (active, active_exists) = store.read(|d| {
        let active = d.sessions.active_session_id.clone();
        let exists = active
            .as_deref()
            .is_some_and(|id| d.sessions.sessions.iter().any(|s| s.id == id));
        (active, exists)
    });
    match active {
        // 还没有活动会话 -> 直接落在这条等待上。
        None => true,
        // 已经是它了，不用动。
        Some(id) if id == session_id => false,
        // 活动会话被删了（回收站里），留在上面没有意义。
        Some(_) if !active_exists => true,
        Some(_) => false,
    }
}

/// 落盘 + 盖章。`Err` = 这条等待不属于目标会话所在的项目，整条拒掉。
/// `Ok(Some(id))` = 这条等待落成的那条消息的 id（身份收编时按它只搬这一条）。
///
/// 盖章点选在这里，是因为它是会话被 upsert 出来的**唯一**入口，且同一次调用必然
/// 追加了一条消息 → `messages` 变了 → 前端深比较返回 false → 界面一定重画。若把盖章
/// 挪进一个只改 workspace 的命令，那一帧会被深比较静默吞掉（它只比 id/title/pinned/
/// pin_origin/payload/messages）。
///
/// `append_bubble = false`：正文与会话最后一条 assistant 气泡相同（模型重发上一条回答），
/// 不再落第二条同文气泡、也不抢活动会话；盖章 / 标题 / 清预建标照做（都幂等）。
fn mcp_client_engine(name: &str) -> Option<&'static str> {
    let trimmed = name.trim();
    // 只认桥接下发的小写引擎 id。显示名 ChatGPT / Claude Code / Kiro 不算。
    if trimmed == "claude" {
        return Some("claude");
    }
    if trimmed == "chatgpt" {
        return Some("chatgpt");
    }
    if trimmed == crate::platforms::KIRO_PLATFORM {
        return Some(crate::platforms::KIRO_PLATFORM);
    }
    if trimmed == crate::platforms::kiro_ide::PLATFORM {
        return Some(crate::platforms::kiro_ide::PLATFORM);
    }
    if trimmed == crate::platforms::ANTIGRAVITY_PLATFORM {
        return Some(crate::platforms::ANTIGRAVITY_PLATFORM);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("grok") {
        return Some("grok");
    }
    None
}

/// 这条等待属于哪个客户端。
/// `GROK_SESSION_ID` 只来自 Grok 进程。Grok 会导入 Claude 的 MCP 配置，
/// 桥上的 `mcpClient` 可能因此是 `claude`。有 Grok 会话号时仍算 Grok。
fn request_client_engine(request: &WaitRequest) -> Option<&'static str> {
    if request
        .grok_session_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        return Some("grok");
    }
    request.mcp_client.as_deref().and_then(mcp_client_engine)
}

fn session_id_engine(session_id: &str) -> Option<&'static str> {
    if crate::platforms::is_grok_bot_id(session_id) {
        return Some("grok-bot");
    }
    if crate::platforms::is_grok_id(session_id) {
        return Some("grok");
    }
    if let Some(spec) = crate::platforms::acp_cli::spec_for_id(session_id) {
        return Some(spec.engine);
    }
    if crate::platforms::is_chatgpt_id(session_id) {
        return Some("chatgpt");
    }
    if crate::platforms::is_antigravity_id(session_id) {
        return Some("antigravity");
    }
    None
}

/// 这条等待可以落在哪个客户端。
/// `Ok(None)` 表示桥上没有引擎身份，不改已有的章。
/// `Err` 表示目标会话属于另一个客户端，调用方不能把气泡写进去。
///
/// `mcp-*` 上已经被 Claude / ChatGPT 环境变量盖错、而这条等待带着 Grok 会话号时，
/// 把章改回 Grok。`claude-` / `chatgpt-` / `grok-` 前缀钉死的会话不改。
fn assign_wait_engine(
    session_id: &str,
    existing_platform: Option<&str>,
    request: &WaitRequest,
) -> Result<Option<&'static str>, String> {
    let incoming = request_client_engine(request);
    if let Some(fixed) = session_id_engine(session_id) {
        if let Some(incoming) = incoming {
            if incoming != fixed {
                return Err(format!(
                    "session {session_id} belongs to {fixed}, but this wait came from {incoming}; \
                     call the tool again without the 'sessionId' argument so this conversation gets its own tab"
                ));
            }
        }
        return Ok(Some(fixed));
    }
    let existing = existing_platform.unwrap_or("").trim();
    let Some(incoming) = incoming else {
        // Cursor uses the composer UUID and the MCP client name rather than
        // a dedicated session prefix.
        let named_cursor = existing == "cursor"
            && crate::cursor_identity::looks_like_composer_id(session_id)
            && request.mcp_client.as_deref().is_some_and(|name| name.to_ascii_lowercase().contains("cursor"));
        if existing.is_empty() || named_cursor {
            return Ok(None);
        }
        return Err(format!(
            "session {session_id} belongs to {existing}, but this wait did not name a client; \
             call the tool again without the 'sessionId' argument so this conversation gets its own tab"
        ));
    };
    if existing.is_empty() || existing == incoming {
        return Ok(Some(incoming));
    }
    // 只有带着 Grok 会话号的等待才能把误盖的 Claude / ChatGPT 章改回来。
    // 仅仅名字是 Grok、却打进一条已经属于 Claude 的会话，仍然拒绝。
    let grok_owned = request
        .grok_session_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty());
    if incoming == "grok" && grok_owned && (existing == "claude" || existing == "chatgpt") {
        return Ok(Some("grok"));
    }
    Err(format!(
        "session {session_id} belongs to {existing}, but this wait came from {incoming}; \
         call the tool again without the 'sessionId' argument so this conversation gets its own tab"
    ))
}

/// 侧栏这条已经钉死的 Grok 会话。先看 `grokSessionId`，没有再看 Linger 自己
/// `session/new` 留下的 `acpSessionId`。空的不算钉死，第一条等待还可以认领。
fn bound_grok_session_id(store: &crate::store::Store, session_id: &str) -> Option<String> {
    store.read(|data| {
        let session = data
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)?;
        for key in ["grokSessionId", "acpSessionId"] {
            if let Some(id) = session
                .extra
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                return Some(id.to_string());
            }
        }
        None
    })
}

/// 续接成功后，只把推荐写回和这句等待同一句、并且还在本轮的助手气泡。
/// 空列表不写。气泡是另一句，或已经排在用户消息前面，都不动。
fn stamp_renewed_followups(
    store: &crate::store::Store,
    session_id: &str,
    message: &str,
    wait_since: Option<i64>,
    items: &[String],
) {
    if let Err(e) = store.op_refresh_turn_followups(session_id, message, wait_since, items) {
        eprintln!("[bridge] renew followups failed session={session_id}: {e}");
    }
}

/// 队首和气泡用同一份推荐。本轮气泡上已有就用它；否则用模型传入的推荐，允许为空。
fn queue_followups(current_turn: Option<&[String]>, incoming: &[String]) -> Vec<String> {
    if let Some(items) = current_turn {
        let items = crate::store::normalize_followups(items);
        if !items.is_empty() {
            return items;
        }
    }
    crate::store::normalize_followups(incoming)
}

/// 把这次等待的推荐写到本轮助手气泡上。
///
/// 新气泡不继承队列里上一轮的推荐。同一轮里后到的空列表也不把已经记下的清掉。
/// 锚点在用户消息前面时不写，模型这次带了推荐也不盖到上一轮那条上。
/// 本轮气泡已经在、队首却是另一句，或队首排在这条用户消息之前时，也不抄队首。
fn apply_wait_followups(
    store: &crate::store::Store,
    wait: &WaitState,
    request: &WaitRequest,
    message_id: Option<&str>,
    fresh_bubble: bool,
) {
    let Some((target, in_turn, existing, body, last_user_ts)) =
        store.followup_anchor(&request.session_id, message_id)
    else {
        return;
    };
    if !in_turn {
        return;
    }
    if message_id.is_none()
        && request_client_engine(request) == Some("chatgpt")
        && !crate::store::bodies_are_same_answer(&body, &wait_bubble_body(request))
    {
        // An old lease must not attach its followups to newer desktop output.
        return;
    }
    let mut already = existing;
    if !fresh_bubble && already.is_empty() {
        already = wait.session_front_followups_for_same_answer(
            &request.session_id,
            &body,
            last_user_ts,
        );
    }
    let resolved = crate::store::resolve_turn_followups(&request.followups, &already);
    if let Err(e) = store.op_set_message_followups(&request.session_id, &target, &resolved) {
        eprintln!(
            "[bridge] persist wait followups failed session={}: {e}",
            request.session_id
        );
    }
}

fn persist_wait_request_to_store(
    store: &crate::store::Store,
    wait: &WaitState,
    request: &WaitRequest,
    claim: &WorkspaceClaim,
    append_bubble: bool,
) -> Result<Option<String>, String> {
    // 只有两边都是「上报级」判据、而且对不上，才拒——那正是号被另一个项目捡走的形状。
    // 权威章对上报路径：进程级 cwd 分不开同一 MCP 进程里的不同仓库，对不上不说明
    // 对话换了项目，放行且不改章。权威到来走下面的 restamp。任一边未知也放行。
    if let (Some(stamped), WorkspaceClaim::Reported(incoming)) =
        (store.session_workspace(&request.session_id), claim)
    {
        if !crate::commands::same_workspace(&stamped, incoming)
            && !store.session_workspace_is_authoritative(&request.session_id)
        {
            // 这句话最终会经 waitCancel 回到模型眼前，所以要说清「怎么办」：
            // 只说「拒绝」的话，agent 会拿着同一个 sessionId 原地重试到死。
            return Err(format!(
                "session {} belongs to workspace {stamped}, but this wait came from {incoming}; \
                 call the tool again without the 'sessionId' argument to get a tab of this project",
                request.session_id
            ));
        }
    }
    // 同一个项目里也可以有多条 Grok 会话。pid 回收后铸号会撞上已有标签，
    // 模型也会把上一次回复里的 sessionId 抄到另一条对话上。工作区相同挡不住这件事。
    // 放进来的话，用户在这条标签上的下一句会送给标签上原来的会话，项目列表里那条
    // 对话收不到，看起来就像今早的回复没出现。
    if let Some(incoming) = request
        .grok_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        if let Some(bound) = bound_grok_session_id(store, &request.session_id) {
            if bound != incoming {
                return Err(format!(
                    "session {} is already bound to Grok session {bound}, but this wait is from \
                     Grok session {incoming}; call the tool again without the 'sessionId' argument \
                     so this conversation gets its own tab",
                    request.session_id
                ));
            }
        }
    }

    let existing_platform = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == request.session_id)
            .and_then(|session| session.extra.get("platform"))
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let engine = assign_wait_engine(
        &request.session_id,
        existing_platform.as_deref(),
        request,
    )?;
    let closed_chatgpt = store.read(|data| data.sessions.sessions.iter()
        .find(|row| row.id == request.session_id).is_some_and(crate::platforms::chatgpt_lifecycle::closed));
    if closed_chatgpt { return Err("原 ChatGPT 会话已归档或删除，等待已结束".into()); }

    // 预建会话（用户在 Cursor 里敲的那句）可能在这条等待到来之前就被空闲清扫收进了回收站
    // （2026-09-07 真机：谓词恒 false 的两小时里收掉 4 条）。不回头看的话，下面的 upsert 会按
    // 同一个 id 建出一条只有 assistant 的新会话，用户那句永远留在回收站。
    match store.op_revive_recycled_seed(&request.session_id) {
        Ok(true) => eprintln!(
            "[bridge] seed session={} revived from recycle bin by its first wait",
            request.session_id
        ),
        Ok(false) => {}
        Err(e) => eprintln!(
            "[bridge] revive seed failed session={}: {e}",
            request.session_id
        ),
    }
    // 记下这条消息的 id：身份晚到、且临时号上还混着别的对话时，只搬它这一条。
    // 外层的 `resend` 是另一把锁里读的。文件线程可能已经把同一句写进去，
    // 所以追加前在这把锁里再用最后一条 assistant 的正文比一次。
    let (message_id, fresh_bubble) = if wait_reply_is_grok_store(store, request) {
        match store.op_settle_turn_assistant(&request.session_id, wait_bubble_body(request)) {
            Ok(crate::store::TurnAssistantWrite::Appended(id)) => (Some(id), true),
            Ok(crate::store::TurnAssistantWrite::Updated(id)) => (Some(id), false),
            Ok(crate::store::TurnAssistantWrite::Unchanged) => (None, false),
            Err(e) => {
                eprintln!(
                    "[bridge] persist wait message failed session={}: {e}",
                    request.session_id
                );
                (None, false)
            }
        }
    } else if append_bubble {
        let body = wait_bubble_body(request);
        match store.op_append_message_unless(
            &request.session_id,
            "assistant".into(),
            body,
            true,
            |messages, incoming| {
                if engine == Some("chatgpt") {
                    return chatgpt_wait_replays_answer(messages, incoming);
                }
                messages
                    .last()
                    .is_some_and(|last| last.role == "assistant" && last.body == incoming)
            },
        ) {
            Ok(Some(id)) => (Some(id), true),
            Ok(None) => (None, false),
            Err(e) => {
                eprintln!(
                    "[bridge] persist wait message failed session={}: {e}",
                    request.session_id
                );
                (None, false)
            }
        }
    } else {
        (None, false)
    };
    if crate::session_autonomy_runtime::cursor_goal_identity_parts(&request.session_id, engine.or(existing_platform.as_deref())).is_some() {
        if let Some(marker) = request.execution_report.as_ref().and_then(crate::session_autonomy_runtime::cursor_result_marker) {
            let id = message_id.clone().or_else(|| {
                // Cursor suppresses repeated wait bubbles. Only reuse the same
                // assistant text at the end of the bound conversation.
                let body = wait_bubble_body(request);
                store.read(|data| data.sessions.sessions.iter().find(|row| row.id == request.session_id)
                    .and_then(|row| row.messages.last())
                    .filter(|message| message.role == "assistant" && message.body == body)
                    .map(|message| message.id.clone()))
            });
            if let Some(id) = id {
                if let Err(error) = store.op_stamp_message(&request.session_id, &id, "autonomyResultReport", marker) {
                    eprintln!("[bridge] persist Cursor delivery identity failed: {error}");
                }
            }
        }
    }
    // agent 到了：这条会话若是从 Cursor 对话流预建的，不再算「没等到 agent」，空闲清扫放过它。
    if let Some(engine) = engine {
        let grok_session = if engine == "grok" {
            request
                .grok_session_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    crate::platforms::grok_file::resolve(
                        claim.value(),
                        &crate::platforms::grok_file::hint_slice(&wait_bubble_body(request)),
                    )
                })
        } else {
            None
        };
        let _ = store.mutate_sessions(|sessions| {
            if let Some(sess) = sessions
                .sessions
                .iter_mut()
                .find(|item| item.id == request.session_id)
            {
                sess.extra
                    .insert("platform".into(), serde_json::json!(engine));
                if let Some(grok_session) = grok_session.as_deref() {
                    sess.extra
                        .insert("grokSessionId".into(), serde_json::json!(grok_session));
                }
            }
        });
        if engine == "grok" {
            if let Some(grok_session) = grok_session.as_deref() {
                crate::platforms::grok::global()
                    .bind_file_mirror(&request.session_id, grok_session);
                backfill::backfill_grok_opener(store, &request.session_id, grok_session);
            } else {
                crate::platforms::grok::global().mark_memory(&request.session_id);
            }
        }
    }
    match store.op_clear_seed_pending(&request.session_id) {
        Ok(true) => eprintln!(
            "[bridge] seed session={} attached by its first wait",
            request.session_id
        ),
        Ok(false) => {}
        Err(e) => eprintln!(
            "[bridge] clear seed mark failed session={}: {e}",
            request.session_id
        ),
    }
    // 权威来源可以纠正盖错的章；上报来源仍走单向门（首次绑定即定终身）。
    let stamped = match claim {
        WorkspaceClaim::Authoritative(workspace) => {
            store.op_restamp_workspace(&request.session_id, workspace)
        }
        WorkspaceClaim::Reported(workspace) => {
            store.op_stamp_workspace(&request.session_id, workspace)
        }
        WorkspaceClaim::Unknown => Ok(false),
    };
    match stamped {
        Ok(true) => eprintln!(
            "[bridge] stamp session={} workspace={:?} src={}",
            request.session_id,
            claim.value(),
            if claim.is_authoritative() {
                "authoritative"
            } else {
                "reported"
            }
        ),
        Ok(false) => {}
        Err(e) => eprintln!(
            "[bridge] stamp workspace failed session={}: {e}",
            request.session_id
        ),
    }
    apply_wait_title(store, &request.session_id, request.title.as_deref());
    apply_wait_followups(store, wait, request, message_id.as_deref(), fresh_bubble);
    // 重发没有新内容可看，不值得把用户正看着的会话抢走。
    if !append_bubble || !should_focus_wait_session(store, &request.session_id) {
        return Ok(message_id);
    }
    if let Err(e) = store.op_set_active(Some(request.session_id.clone())) {
        eprintln!(
            "[bridge] activate wait session failed session={}: {e}",
            request.session_id
        );
    };
    Ok(message_id)
}

/// 把 MCP 侧带来的标题落到会话上。
///
/// 会话是这条 wait 按 sessionId upsert 出来的，标题缺省就等于那串 id
/// （`mcp-<pid>-<n>`）。一个 Cursor 窗口里并排跑几个对话时，侧边栏全是这种号码，
/// 谁也认不出谁。用户自己改过名（标题已经不是 id 了）就不动，免得下一条 wait
/// 把人工命名冲掉。
///
/// 预建会话（手机新建、Cursor 对话流）的标题是从用户首句截的占位（`title_provisional`），
/// 不算用户改过名——它存在的目的就是等这里被顶掉。
fn apply_wait_title(store: &crate::store::Store, session_id: &str, title: Option<&str>) {
    let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) else {
        return;
    };
    let unnamed = store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .is_some_and(|session| {
                session.title.trim().is_empty()
                    || session.title == session_id
                    || session.title_provisional
            })
    });
    if !unnamed {
        return;
    }
    if let Err(e) = store.op_rename(session_id, title.to_string()) {
        eprintln!("[bridge] title wait session failed session={session_id}: {e}");
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

fn default_port_file() -> PathBuf {
    // 发现顺序与桥接脚本的 `readBridgePort` 逐字对齐：显式覆盖优先，其次规范位置。
    // 想让 debug 版与 release 版各用各的端口文件，就把这个变量在两侧同时指过去。
    if let Some(explicit) = std::env::var_os("LINGER_BRIDGE_PORT_FILE") {
        let path = PathBuf::from(explicit);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join(".cursor").join("linger-bridge.port")
}

/// 一次成功的 bridge 身份问询。
pub(crate) struct BridgeProbe {
    pub stream: TcpStream,
    pub pid: Option<i64>,
    pub profile: Option<String>,
}

/// 这个端口上是不是**我们自己**这套 bridge？
///
/// 只判「连得上」远远不够：端口会被回收，一个不相干的本地服务占了旧端口时，
/// 「连得上」就会让我们永远不敢去认领端口文件，MCP 于是永远连不上。ping/pong 是既有帧，
/// 拿它当身份问询不必新增协议；pong 回带 pid 与构建 profile，调用方据此认人。
pub(crate) fn probe_bridge(port: u16) -> Option<BridgeProbe> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let stream = TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).ok()?;
    stream.set_read_timeout(Some(PROBE_TIMEOUT)).ok()?;
    let mut writer = stream.try_clone().ok()?;
    writer.write_all(b"{\"type\":\"ping\"}\n").ok()?;
    writer.flush().ok()?;

    let mut line = String::new();
    BufReader::new(stream.try_clone().ok()?)
        .read_line(&mut line)
        .ok()?;
    let frame: Value = serde_json::from_str(line.trim()).ok()?;
    if frame.get("type").and_then(Value::as_str) != Some("pong") {
        return None;
    }
    let payload = frame.get("payload").unwrap_or(&frame);
    Some(BridgeProbe {
        pid: payload.get("pid").and_then(Value::as_i64),
        profile: payload
            .get("profile")
            .and_then(Value::as_str)
            .map(str::to_string),
        stream,
    })
}

struct PortClaim {
    owned: bool,
    block: Option<crate::wait::BridgePortBlock>,
}

/// 未认领时重读端口文件，让界面上的说明跟着对方退出而变。
/// 这里不写端口文件。
fn refresh_unclaimed_port(wait: &WaitState) -> bool {
    if wait.port_owned() {
        return false;
    }
    let Some(path) = wait.port_file() else {
        return false;
    };
    wait.replace_port_block(observe_port_holder(&path))
}

fn observe_port_holder(path: &Path) -> crate::wait::BridgePortBlock {
    match read_port_file(path).and_then(|port| probe_bridge(port).map(|probe| (port, probe))) {
        Some((port, probe)) => crate::wait::BridgePortBlock {
            port,
            pid: probe.pid,
            profile: probe.profile,
            alive: true,
        },
        None => crate::wait::BridgePortBlock {
            port: read_port_file(path).unwrap_or(0),
            pid: None,
            profile: None,
            alive: false,
        },
    }
}

/// 认领端口文件之前先看看旧主人还在不在。`owned == false` = 让给还活着的那个实例。
///
/// 端口文件全局唯一，MCP 侧只认它。无条件覆写意味着后起的实例把正在服务的那个顶掉：
/// 已经建立的连接还连着旧实例、新连接却去了新实例，同一段对话的连续几条等待于是落在
/// 两个进程里——这正是「一条回复出现在多个标签」的成因之一。探到旧端口还活着就把文件
/// 留给它：本实例照常监听，只是不对外广播自己。
fn claim_port_file(path: &Path, port: u16) -> Result<PortClaim, String> {
    if let Some((live_port, probe)) = read_port_file(path)
        .filter(|live| *live != port)
        .and_then(|live| probe_bridge(live).map(|probe| (live, probe)))
    {
        eprintln!(
            "[bridge] port file {} still points at a live instance (port={live_port} pid={:?} profile={:?}); leaving it alone — this instance will not receive MCP waits",
            path.display(),
            probe.pid,
            probe.profile
        );
        return Ok(PortClaim {
            owned: false,
            block: Some(crate::wait::BridgePortBlock {
                port: live_port,
                pid: probe.pid,
                profile: probe.profile,
                alive: true,
            }),
        });
    }
    write_port_file(path, port)?;
    Ok(PortClaim {
        owned: true,
        block: None,
    })
}

pub(crate) fn read_port_file(path: &Path) -> Option<u16> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn write_port_file(path: &Path, port: u16) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    fs::write(path, port.to_string()).map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn chatgpt_wait_retargets_a_projectless_thread_without_creating_a_temporary_row() {
        let (store, dir) = temp_store("chatgpt-projectless-first-frame");
        let original = "chatgpt-home-thread";
        store.mutate_sessions(|data| {
            data.sessions.push(serde_json::from_value(json!({
                "id":original,"title":"Hello","platform":"chatgpt",
                "chatgptThreadId":"home-thread","messages":[]
            })).unwrap());
        }).unwrap();
        let wait = WaitState::default();
        let mut request = wait_request("mcp-wait-home", "mcp-123-1");
        request.mcp_client = Some("chatgpt".into());
        retarget_chatgpt_wait_to_thread(&store, &mut request, "home-thread");
        assert_eq!(request.session_id, original);
        assert_eq!(crate::platforms::chatgpt_workspaces::wait_owner(&store, &request),
            Some(("home-thread".into(), None)));
        let claim = resolve_workspace_claim(None, &wait, "shared-project-host", &request);
        assert_eq!(claim, WorkspaceClaim::Unknown);
        persist_wait_request_to_store(&store, &wait, &request, &claim, true).unwrap();
        wait.enqueue_in_workspace(request.clone(), None, None, None);
        assert!(!store.knows_session("mcp-123-1"));
        assert!(store.session_workspace(original).is_none());
        assert_eq!(wait.queued_waits()[0].session_id, original);
        drop(store);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_wait_retargets_only_the_exact_thread_and_keeps_first_frame_grouped() {
        let (store, dir) = temp_store("chatgpt-first-frame");
        for (id, thread, cwd) in [("chatgpt-a", "thread-a", "C:/projects/a"), ("chatgpt-b", "thread-b", "C:/projects/b")] {
            store.op_upsert_empty_session(id).unwrap();
            store.op_restamp_workspace(id, cwd).unwrap();
            store.mutate_sessions(|data| {
                let session = data.sessions.iter_mut().find(|s| s.id == id).unwrap();
                session.extra.insert("platform".into(), json!("chatgpt"));
                session.extra.insert("chatgptThreadId".into(), json!(thread));
            }).unwrap();
        }
        let wait = WaitState::default();
        wait.start_replying_from_user("chatgpt-a", "chatgpt-a");
        wait.start_replying_from_user("chatgpt-b", "chatgpt-b");
        let mut request = wait_request("mcp-wait-first", "mcp-123-1");
        request.mcp_client = Some("chatgpt".into());
        retarget_chatgpt_wait_to_thread(&store, &mut request, "thread-b");
        assert_eq!(request.session_id, "chatgpt-b");
        assert_eq!(crate::platforms::chatgpt_identity::resolve_alias(&store, "mcp-123-1").as_deref(), Some("chatgpt-b"));
        let (thread, cwd) = crate::platforms::chatgpt_workspaces::wait_owner(&store, &request).unwrap();
        assert_eq!(thread, "thread-b");
        let claim = WorkspaceClaim::Authoritative(cwd.unwrap());
        persist_wait_request_to_store(&store, &wait, &request, &claim, true).unwrap();
        wait.enqueue_in_workspace(request.clone(), None, None, claim.value().map(str::to_owned));
        assert!(store.session_workspace_is_authoritative("chatgpt-b"));
        assert_eq!(store.session_workspace("chatgpt-b").as_deref(), Some("C:/projects/b"));
        assert!(!store.knows_session("mcp-123-1"));
        assert_eq!(wait.queued_waits()[0].session_id, "chatgpt-b");
        for frame in [
            crate::commands::app_state_json(&store, Some(&wait), None),
            crate::mobile::mobile_state_json(&store, &wait, None),
        ] {
            assert_eq!(frame["sessions"].as_array().unwrap().len(), 2);
            let snapshot = &frame["waitSnapshot"];
            assert_eq!(snapshot["queueLength"], 1);
            assert_eq!(snapshot["sessionFronts"]["chatgpt-b"]["requestId"], "mcp-wait-first");
            let statuses = snapshot["sessionRuntimeStatuses"].as_object().unwrap();
            let unread: Vec<_> = statuses.iter().filter(|(_, state)| state["status"] == "waitingUser").collect();
            assert_eq!(unread.len(), 1);
            assert_eq!(unread[0].0, "chatgpt-b");
            assert_eq!(statuses["chatgpt-a"]["status"], "replying");
            assert!(!statuses.contains_key("mcp-123-1"));
        }
        let mut fresh = wait_request("mcp-wait-new", "mcp-123-2");
        retarget_chatgpt_wait_to_thread(&store, &mut fresh, "missing-thread");
        assert_eq!(fresh.session_id, "mcp-123-2");
        store.op_upsert_empty_session("chatgpt-b-duplicate").unwrap();
        store.mutate_sessions(|data| {
            let duplicate = data.sessions.iter_mut().find(|s| s.id == "chatgpt-b-duplicate").unwrap();
            duplicate.extra.insert("platform".into(), json!("chatgpt"));
            duplicate.extra.insert("chatgptThreadId".into(), json!("thread-b"));
        }).unwrap();
        retarget_chatgpt_wait_to_thread(&store, &mut fresh, "thread-b");
        assert_eq!(fresh.session_id, "mcp-123-2", "ambiguous row bindings are not guessed");
        assert_eq!(resolve_workspace_claim(None, &wait, "shared", &fresh), WorkspaceClaim::Unknown);
        drop(store);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_wait_retargets_existing_minted_and_echoed_aliases_to_the_created_draft() {
        let (store, dir) = temp_store("chatgpt-alias-route");
        let wait = WaitState::default();
        for id in ["chatgpt-draft-route", "chatgpt-thread-route", "mcp-125-1"] {
            store.op_upsert_empty_session(id).unwrap();
            store.op_restamp_workspace(id, "C:/projects/route").unwrap();
            store.mutate_sessions(|data| {
                let row = data.sessions.iter_mut().find(|s| s.id == id).unwrap();
                row.extra.insert("platform".into(), json!("chatgpt"));
                row.extra.insert("chatgptThreadId".into(), json!("thread-route"));
            }).unwrap();
        }
        let mut request = wait_request("mcp-wait-route", "mcp-125-1");
        retarget_chatgpt_wait_to_thread(&store, &mut request, "thread-route");
        assert_eq!(request.session_id, "chatgpt-draft-route", "an existing MCP row must also retarget");
        assert_eq!(crate::platforms::chatgpt_identity::reconcile(&store, &wait).unwrap(), 2);
        for echoed in ["mcp-125-1", "chatgpt-thread-route"] {
            let mut request = wait_request("mcp-wait-route", echoed);
            request.mcp_client = Some("chatgpt".into());
            let owner = crate::platforms::chatgpt_workspaces::wait_owner(&store, &request).unwrap();
            assert_eq!(owner.0, "thread-route");
            retarget_chatgpt_wait_to_thread(&store, &mut request, &owner.0);
            assert_eq!(request.session_id, "chatgpt-draft-route");
            persist_wait_request_to_store(&store, &wait, &request, &WorkspaceClaim::Authoritative(owner.1.unwrap()), true).unwrap();
            assert!(!store.knows_session(echoed));
        }
        store.read(|data| assert_eq!(data.sessions.sessions.len(), 1));
        drop(store);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn owned_retarget_uses_one_bind_and_does_not_guess() {
        assert_eq!(
            pick_owned_retarget(&["claude-a".into()]).as_deref(),
            Some("claude-a")
        );
        assert_eq!(
            pick_owned_retarget(&["claude-a".into(), "claude-b".into()]),
            None
        );
        assert_eq!(pick_owned_retarget(&[]), None);
    }

    #[test]
    fn kiro_wait_uses_its_own_bind_and_external_waits_never_rebase_into_cursor() {
        let (store, dir) = temp_store("kiro-wait-bind");
        let wait = WaitState::default();
        for (id, bind, cwd) in [("kiro-a", "bind-a", "C:/projects/a"), ("kiro-b", "bind-b", "C:/projects/b")] {
            store.op_upsert_empty_session(id).unwrap();
            store.op_restamp_workspace(id, cwd).unwrap();
            store.mutate_sessions(|data| {
                let row = data.sessions.iter_mut().find(|s| s.id == id).unwrap();
                row.extra.insert("platform".into(), json!("kiro"));
                row.extra.insert("lingerBindId".into(), json!(bind));
            }).unwrap();
        }
        let mut request = wait_request("mcp-wait-kiro", "mcp-123-3");
        request.mcp_client = Some("kiro".into());
        retarget_owned_wait(&store, "kiro", Some("bind-b"), &mut request);
        assert_eq!(request.session_id, "kiro-b");
        persist_wait_request_to_store(&store, &wait, &request, &WorkspaceClaim::Reported("C:/shared-process-cwd".into()), true).unwrap();
        assert_eq!(store.session_workspace("kiro-b").as_deref(), Some("C:/projects/b"));
        assert!(store.session_workspace_is_authoritative("kiro-b"));
        let cursor = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store.op_append_message(cursor, "assistant".into(), "相同答复".into(), true).unwrap();
        store.op_restamp_workspace(cursor, "C:/projects/b").unwrap();
        for engine in ["chatgpt", "kiro", "antigravity", "claude", "grok"] {
            let mut request = wait_request("mcp-wait-external", "mcp-123-4");
            request.mcp_client = Some(engine.into());
            request.message = "相同答复".into();
            assert!(rebase_minted_wait_session_id(&store, &request, &WorkspaceClaim::Authoritative("C:/projects/b".into())).is_none());
        }
        assert_eq!(session_id_engine("antigravity-123"), Some("antigravity"));
        assert_eq!(replying_status_probe("antigravity-123", Some(cursor)), None);
        request.mcp_client = Some("chatgpt".into());
        assert!(assign_wait_engine("antigravity-123", None, &request).is_err());
        drop(store);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn replying_status_probe_skips_grok_and_minted_ids() {
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert_eq!(replying_status_probe(uuid, Some(uuid)), Some(uuid));
        assert_eq!(replying_status_probe("mcp-1-1", Some("mcp-1-1")), None);
        assert_eq!(
            replying_status_probe("grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", Some(uuid)),
            None
        );
        assert_eq!(replying_status_probe("grokbot-1", Some(uuid)), None);
        assert_eq!(
            replying_status_probe("chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", Some(uuid)),
            None
        );
        assert_eq!(
            replying_status_probe("claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", Some(uuid)),
            None
        );
        assert_eq!(mcp_client_engine("Grok CLI"), Some("grok"));
        assert_eq!(mcp_client_engine("claude"), Some("claude"));
        assert_eq!(mcp_client_engine("chatgpt"), Some("chatgpt"));
        assert_eq!(mcp_client_engine("kiro"), Some("kiro"));
        assert_eq!(mcp_client_engine("Kiro"), None);
        assert_eq!(mcp_client_engine("kiro-cli"), None);
        assert_eq!(session_id_engine("kiro-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"), Some("kiro"));
        assert_eq!(
            replying_status_probe("kiro-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", Some(uuid)),
            None
        );
        assert_eq!(mcp_client_engine("Claude Code"), None);
        assert_eq!(mcp_client_engine("ChatGPT"), None);
        assert_eq!(mcp_client_engine("Codex"), None);
        assert_eq!(mcp_client_engine("cursor"), None);
        let claude_env_on_grok = WaitRequest {
            execution_report: None,
            decision: None,
            request_id: "r-engine".into(),
            session_id: "mcp-1-1".into(),
            composer_id: None,
            message: String::new(),
            prompt: String::new(),
            title: None,
            followups: Vec::new(),
            images: Vec::new(),
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: Some("claude".into()),
            grok_session_id: Some("01a14c97-cd7f-7493-9ab4-69d21221d676".into()),
            tool_call_id: None,
        };
        assert_eq!(request_client_engine(&claude_env_on_grok), Some("grok"));
        let mut blank_grok_id = claude_env_on_grok.clone();
        blank_grok_id.grok_session_id = Some("  ".into());
        assert_eq!(request_client_engine(&blank_grok_id), Some("claude"));
        let mut named_grok = blank_grok_id.clone();
        named_grok.grok_session_id = None;
        named_grok.mcp_client = Some("Grok CLI".into());
        assert_eq!(request_client_engine(&named_grok), Some("grok"));
        assert_eq!(replying_status_probe(uuid, None), None);
        assert_eq!(replying_status_probe(uuid, Some("composer-r1")), None);
        crate::platforms::grok::global().mark_memory("mcp-echo-probe");
        assert_eq!(
            replying_status_probe("mcp-echo-probe", Some(uuid)),
            None,
            "已经挂上 Grok 文件镜像的会话不能拿去问 Cursor"
        );
    }

    /// 执行谓词的读取口径：`lingerIsComposerRunning` 优先、`lingerIsGenerating` 兜底，
    /// 都不是 bool 就是「不知道」——旧版补丁 / composer 不在册时绝不能猜成在动或没动。
    #[test]
    fn the_running_hint_reads_the_authoritative_predicate_first() {
        assert_eq!(
            running_hint(&json!({ "lingerIsComposerRunning": true })),
            Some(true)
        );
        assert_eq!(
            running_hint(&json!({ "lingerIsComposerRunning": false, "lingerIsGenerating": true })),
            Some(false),
            "running 有值就不看合成链——它才是 Cursor 内部最直接的那一个"
        );
        assert_eq!(
            running_hint(&json!({ "lingerIsGenerating": true })),
            Some(true)
        );
        assert_eq!(
            running_hint(&json!({ "lingerIsGenerating": false })),
            Some(false)
        );
        assert_eq!(
            running_hint(&json!({ "status": "generating" })),
            None,
            "旧版补丁没 linger* 字段 = 不知道，不猜"
        );
        assert_eq!(
            running_hint(&json!({ "lingerIsComposerRunning": "yes" })),
            None,
            "不是 bool 的值不算数"
        );
        assert_eq!(running_hint(&Value::Null), None);
    }

    #[test]
    fn resume_running_hint_only_trusts_composer_running() {
        assert_eq!(
            resume_running_hint(&json!({ "lingerIsComposerRunning": true })),
            Some(true)
        );
        assert_eq!(
            resume_running_hint(
                &json!({ "lingerIsComposerRunning": false, "lingerIsGenerating": true })
            ),
            Some(false)
        );
        assert_eq!(
            resume_running_hint(&json!({ "lingerIsGenerating": true })),
            Some(false),
            "只有合成 generating 不当成在跑，否则离线发送会被残留 status 挡住"
        );
        assert_eq!(
            resume_running_hint(&json!({ "lingerIsGenerating": false })),
            Some(false)
        );
        assert_eq!(
            resume_running_hint(&json!({ "status": "generating" })),
            None
        );
        assert_eq!(resume_running_hint(&Value::Null), None);
    }

    /// 只有「上一拍在、这一拍不在」的 composer 才算离开了回复中——新来的、一直在的都不算。
    /// 每一个离开的都要 `settle`，漏一个就是那条残骸下一轮再把会话续到天花板。
    #[test]
    fn ended_since_reports_only_sessions_that_left() {
        let set = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        assert_eq!(
            ended_since(&set(&["a", "b"]), &set(&["b", "c"])),
            vec!["a".to_string()]
        );
        assert!(
            ended_since(&set(&[]), &set(&["a"])).is_empty(),
            "新点亮的不算离开"
        );
        assert!(
            ended_since(&set(&["a"]), &set(&["a"])).is_empty(),
            "一直在的不算离开"
        );
        assert_eq!(
            ended_since(&set(&["a", "b"]), &set(&[])),
            vec!["a".to_string(), "b".to_string()],
            "全部收掉时每一个都要报出来"
        );
    }

    /// 一串连续改动只推少数几帧，但**最后一次改动一定被推出去**。
    ///
    /// 批量删除在前端是 `deleteSessions(ids)` 里的逐条循环，删 N 个会话就是 N 次
    /// `delete_session`；每帧都要序列化整库，逐条推等于 N 份全量快照。合并解决的是这个。
    /// 而「最后一帧不能丢」是正确性底线：丢了界面就停在删完之前的样子。
    #[test]
    fn state_pushes_coalesce_but_never_drop_the_last_one() {
        let signal = Arc::new(StatePushSignal::default());
        let pushes = Arc::new(AtomicUsize::new(0));
        let coalesce = Duration::from_millis(40);

        let worker = {
            let signal = Arc::clone(&signal);
            let pushes = Arc::clone(&pushes);
            thread::spawn(move || {
                run_state_emitter(&signal, coalesce, || {
                    // 累计到 100 次改动后收工，避免测试线程永远挂着。
                    pushes.fetch_add(1, Ordering::SeqCst) < 100
                })
            })
        };

        let mark_dirty = || {
            let mut dirty = signal.dirty.lock().unwrap();
            *dirty = true;
            signal.ready.notify_one();
        };

        // 50 次紧挨着的改动（模拟批量删 50 个会话）。
        for _ in 0..50 {
            mark_dirty();
        }
        thread::sleep(coalesce * 6);
        let after_burst = pushes.load(Ordering::SeqCst);
        assert!(
            (1..=4).contains(&after_burst),
            "50 次连续改动应合并成个位数帧，实际 {after_burst}"
        );

        // 安静之后再来一次：必须还能推出去，不能被合并逻辑吃掉。
        mark_dirty();
        thread::sleep(coalesce * 6);
        assert!(
            pushes.load(Ordering::SeqCst) > after_burst,
            "静默后的单次改动必须推一帧，否则界面停在旧状态"
        );

        // 收尾：让 push 返回 false 结束循环。
        pushes.store(100, Ordering::SeqCst);
        mark_dirty();
        worker.join().expect("emitter thread panicked");
    }

    #[test]
    fn bridge_enqueues_and_resolves_wait_request() {
        let wait = WaitState::default();
        let port_file = std::env::temp_dir().join(format!(
            "linger-bridge-test-{}-{}.port",
            std::process::id(),
            crate::store::now_ms()
        ));
        let server = start_with_port_file(wait.clone(), port_file.clone(), None).unwrap();
        assert_eq!(
            fs::read_to_string(&port_file).unwrap(),
            server.port.to_string()
        );

        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        writeln!(
            stream,
            "{}",
            json!({
                "type": "bridgeHello",
                "payload": { "pid": 7, "cwd": "C:\\tmp" }
            })
        )
        .unwrap();
        writeln!(
            stream,
            "{}",
            json!({
                "type": "waitRequest",
                "payload": {
                    "requestId": "r1",
                    "sessionId": "s1",
                    "composerId": "c1",
                    "message": "Need input?",
                    "prompt": "Need input?",
                    "followups": ["A"]
                }
            })
        )
        .unwrap();

        for _ in 0..20 {
            if wait.snapshot(Some("s1"))["queueLength"] == 1 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(wait.snapshot(Some("s1"))["front"]["requestId"], "r1");

        wait.resolve_front("s1", "answer".into(), Vec::new());
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["type"], "resolve");
        assert_eq!(frame["requestId"], "r1");
        assert_eq!(frame["payload"]["text"], "answer");

        let _ = fs::remove_file(port_file);
    }

    fn temp_port_file(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "linger-bridge-{tag}-{}-{}.port",
            std::process::id(),
            crate::store::now_ms()
        ))
    }

    /// 兜底层过真 TCP：第二条连接发来**同会话同文**的 waitRequest（老桥接脚本撞了 Cursor 的
    /// 60 分钟上限、模型原样重发），队列不能多一条——接回原条目，旧连接收静默 waitCancel，
    /// 用户回复落到第二条连接、帧上写它自己的 requestId。
    #[test]
    fn a_second_wait_request_with_the_same_text_reuses_the_queued_entry() {
        let wait = WaitState::default();
        let port_file = temp_port_file("resend");
        let server = start_with_port_file(wait.clone(), port_file.clone(), None).unwrap();

        let send_wait = |request_id: &str| -> TcpStream {
            let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            writeln!(
                stream,
                "{}",
                json!({ "type": "bridgeHello", "payload": { "pid": 7, "cwd": "C:\\tmp" } })
            )
            .unwrap();
            writeln!(
                stream,
                "{}",
                json!({
                    "type": "waitRequest",
                    "payload": {
                        "requestId": request_id,
                        "sessionId": "s1",
                        "composerId": "c1",
                        "message": "同一条回答",
                        "prompt": "同一条回答"
                    }
                })
            )
            .unwrap();
            stream
        };
        let await_queue = |wait: &WaitState, expect_len: u64, expect_renew: u64| {
            for _ in 0..100 {
                let snap = wait.snapshot(Some("s1"));
                if snap["queueLength"] == expect_len && snap["front"]["renewCount"] == expect_renew
                {
                    return snap;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("队列没到预期状态: {}", wait.snapshot(Some("s1")));
        };

        let first = send_wait("r1");
        let snap = await_queue(&wait, 1, 0);
        assert_eq!(snap["front"]["requestId"], "r1");

        let second = send_wait("r2");
        // 旧连接被静默撤掉，并说明是被顶替。
        let mut old_reader = BufReader::new(first);
        let mut line = String::new();
        old_reader.read_line(&mut line).unwrap();
        let cancel: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(cancel["type"], "waitCancel", "{cancel}");
        assert_eq!(cancel["requestId"], "r1");
        assert_eq!(cancel["payload"]["silent"], true);
        assert!(cancel["payload"]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("superseded")));

        let snap = await_queue(&wait, 1, 1);
        assert_eq!(
            snap["front"]["requestId"], "r1",
            "app 侧 id 不变，前端不会当成新回复"
        );
        assert_eq!(
            snap["sessionRuntimeStatuses"]["s1"]["status"],
            "waitingUser"
        );

        // 用户回复：落到第二条连接，帧上是它自己的 r2。
        assert_eq!(
            wait.resolve_front("s1", "answer".into(), Vec::new()),
            Some("r1".into())
        );
        let mut new_reader = BufReader::new(second);
        let mut line = String::new();
        new_reader.read_line(&mut line).unwrap();
        let resolve: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(resolve["type"], "resolve");
        assert_eq!(resolve["requestId"], "r2");
        assert_eq!(resolve["payload"]["text"], "answer");
        assert_eq!(wait.snapshot(Some("s1"))["queueLength"], 0);

        let _ = fs::remove_file(port_file);
    }

    /// 上一次是崩掉退出的：端口文件还在，端口早没人监听。必须照常认领，
    /// 否则 MCP 会一直去连一个死端口，报出来还是「app 未启动」这种指向完全错误的话。
    #[test]
    fn a_port_file_left_by_a_dead_instance_is_taken_over() {
        let port_file = temp_port_file("stale");
        // 绑一个端口再立刻放掉，拿到一个几乎肯定没人监听的号。
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);
        fs::write(&port_file, dead_port.to_string()).unwrap();

        let wait = WaitState::default();
        let server = start_with_port_file(wait.clone(), port_file.clone(), None).unwrap();
        assert_eq!(
            fs::read_to_string(&port_file).unwrap(),
            server.port.to_string()
        );
        assert!(wait.port_owned());
        assert!(wait.port_block().is_none());

        let _ = fs::remove_file(port_file);
    }

    /// 旧主人还活着就别抢。抢了的话，已经建立的 MCP 连接留在旧实例、新连接去了新实例，
    /// 同一段对话的连续几条等待落进两个进程 —— 这正是「一条回复出现在多个标签」的成因之一。
    #[test]
    fn a_live_instance_keeps_the_port_file() {
        let port_file = temp_port_file("live");
        let first_wait = WaitState::default();
        let first = start_with_port_file(first_wait.clone(), port_file.clone(), None).unwrap();
        assert_eq!(
            fs::read_to_string(&port_file).unwrap(),
            first.port.to_string()
        );
        assert!(first_wait.port_owned());

        let second_wait = WaitState::default();
        let second = start_with_port_file(second_wait.clone(), port_file.clone(), None).unwrap();
        assert_ne!(second.port, first.port, "第二个实例照常监听自己的端口");
        assert_eq!(
            fs::read_to_string(&port_file).unwrap(),
            first.port.to_string(),
            "端口文件必须还指向第一个实例"
        );
        assert!(!second_wait.port_owned());
        let block = second_wait.port_block().expect("没抢到端口要留下主人");
        assert_eq!(block.port, first.port);
        assert!(block.alive);
        assert_eq!(block.pid, Some(i64::from(std::process::id())));

        drop(first);
        assert!(
            refresh_unclaimed_port(&second_wait),
            "对方退出后说明要变，但不能靠抢端口变"
        );
        let abandoned = second_wait.port_block().expect("退出后仍是未认领");
        assert!(!abandoned.alive);
        assert!(
            !port_file.exists(),
            "重读只能改内存，不能把端口文件写回来"
        );

        drop(second);
    }

    /// 端口回收之后，旧端口上很可能坐着一个不相干的本地服务。只判「连得上」的话，
    /// 我们会永远不敢认领端口文件，MCP 也就永远连不上。
    #[test]
    fn a_stranger_on_the_old_port_does_not_pass_as_our_bridge() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        // 一个只接受连接、什么都不回的服务：连得上，但 ping 换不来 pong。
        let stranger = thread::spawn(move || {
            let _ = listener.accept();
            thread::sleep(Duration::from_millis(600));
        });

        assert!(
            probe_bridge(port).is_none(),
            "对面不说我们的协议，就不该被当成 Linger"
        );
        let _ = stranger.join();
    }

    /// pong 必须带上 pid 与构建 profile：`single_instance` 靠它们分辨
    /// 「同 profile 的自己人」与「碰巧占着这个端口的另一个构建」。
    #[test]
    fn pong_identifies_the_instance_behind_the_port() {
        let port_file = temp_port_file("pong");
        let server = start_with_port_file(WaitState::default(), port_file.clone(), None).unwrap();

        let probe = probe_bridge(server.port).expect("我们自己的 bridge 必须应答");
        assert_eq!(probe.pid, Some(i64::from(std::process::id())));
        assert_eq!(
            probe.profile.as_deref(),
            Some(crate::single_instance::PROFILE)
        );

        let _ = fs::remove_file(port_file);
    }

    #[test]
    fn wait_request_persists_and_activates_missing_session() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-store-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let request = WaitRequest {
            execution_report: None,
            decision: None,
            request_id: "r-store".into(),
            session_id: "new-session".into(),
            composer_id: Some("composer-store".into()),
            message: "Please answer".into(),
            prompt: "Please answer".into(),
            title: None,
            followups: Vec::new(),
            images: Vec::new(),
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: None,
            grok_session_id: None,
            tool_call_id: None,
        };

        // 空库 -> 没有活动会话，这条等待可以落在自己名下。
        persist_wait_request_to_store(
            &store,
            &WaitState::default(),
            &request,
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();

        let snapshot = store.snapshot();
        assert_eq!(
            snapshot.sessions.active_session_id.as_deref(),
            Some("new-session")
        );
        let session = snapshot
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == "new-session")
            .expect("session should be created");
        assert_eq!(session.messages.len(), 1);
        assert_eq!(session.messages[0].role, "assistant");
        assert_eq!(session.messages[0].body, "Please answer");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn wait_request_images_land_in_the_assistant_bubble() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-wait-images-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let request = WaitRequest {
            execution_report: None,
            decision: None,
            request_id: "r-img".into(),
            session_id: "s-img".into(),
            composer_id: None,
            message: "看看这张图".into(),
            prompt: "看看这张图".into(),
            title: None,
            followups: Vec::new(),
            images: vec![json!({
                "name": "shot.png",
                "mimeType": "image/png",
                "data": "QUJD"
            })],
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: None,
            grok_session_id: None,
            tool_call_id: None,
        };

        persist_wait_request_to_store(
            &store,
            &WaitState::default(),
            &request,
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();

        let snapshot = store.snapshot();
        let body = &snapshot
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == "s-img")
            .expect("session")
            .messages[0]
            .body;
        assert_eq!(
            body,
            "![shot.png](data:image/png;base64,QUJD)\n\n看看这张图"
        );

        // 系统通知仍走原文，不把 base64 塞进 toast。
        let notice = reply_notice_from_store(&store, &request);
        assert_eq!(notice["body"], "看看这张图");

        let _ = fs::remove_dir_all(dir);
    }

    /// 兜底二：模型把上一条回答原样再发一遍（硬上限到期后重来、老桥接脚本撞了 Cursor 的
    /// 60 分钟上限），会话里**绝不**连续出现两条同文 assistant 气泡。判据是「与最后一条消息
    /// 同文且那条是 assistant」：中间只要有过用户的话就是新一轮，照常落。
    #[test]
    fn a_resent_answer_does_not_get_a_second_bubble() {
        let (store, dir) = temp_store("resend-bubble");
        let wait = WaitState::default();
        let messages = |store: &crate::store::Store| {
            store
                .read(|d| {
                    d.sessions.sessions.iter().find(|s| s.id == "s-1").map(|s| {
                        s.messages
                            .iter()
                            .map(|m| (m.role.clone(), m.body.clone()))
                            .collect::<Vec<_>>()
                    })
                })
                .unwrap_or_default()
        };

        let first = wait_request("r-1", "s-1");
        assert!(
            !repeats_last_assistant_bubble_in_store(&store, &first),
            "空会话没有什么可重复"
        );
        assert!(persist_wait_request_to_store(
            &store,
            &wait,
            &first,
            &WorkspaceClaim::Unknown,
            true
        )
        .unwrap()
        .is_some());
        assert!(
            persist_wait_request_to_store(&store, &wait, &first, &WorkspaceClaim::Unknown, true)
                .unwrap()
                .is_none(),
            "外层还没看成重发时，锁里已经有同文，不再写第二条"
        );
        assert_eq!(messages(&store).len(), 1);

        // 同文重发：判成重发，调用方据此不追加。
        let resend = wait_request("r-2", "s-1");
        assert!(repeats_last_assistant_bubble_in_store(&store, &resend));
        assert!(
            persist_wait_request_to_store(&store, &wait, &resend, &WorkspaceClaim::Unknown, false)
                .unwrap()
                .is_none(),
            "不追加就没有消息 id"
        );
        assert_eq!(messages(&store).len(), 1, "同文重发不得多出第二条气泡");

        // 用户说了话之后 agent 再答同一句：新一轮，不算重发。
        store
            .op_append_message("s-1", "user".into(), "好".into(), true)
            .unwrap();
        let again = wait_request("r-3", "s-1");
        assert!(!repeats_last_assistant_bubble_in_store(&store, &again));
        persist_wait_request_to_store(&store, &wait, &again, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert_eq!(messages(&store).len(), 3);

        // 文本不同不算重发；带图的正文按落盘时的同一函数比。
        let mut other = wait_request("r-4", "s-1");
        other.message = "别的话".into();
        other.prompt = "别的话".into();
        assert!(!repeats_last_assistant_bubble_in_store(&store, &other));
        let mut with_image = wait_request("r-5", "s-1");
        with_image.images =
            vec![json!({ "name": "a.png", "mimeType": "image/png", "data": "QUJD" })];
        assert!(
            !repeats_last_assistant_bubble_in_store(&store, &with_image),
            "多了一张图就不是同一条"
        );
        persist_wait_request_to_store(&store, &wait, &with_image, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert!(
            repeats_last_assistant_bubble_in_store(&store, &with_image),
            "连图一起相同才算同文"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_renewal_after_offline_send_does_not_reinsert_a_previous_draft() {
        let (store, dir) = temp_store("chatgpt-offline-renewal");
        let wait = WaitState::default();
        let sid = "chatgpt-replay";
        let old = "第六轮复查完成，本轮确认的问题均已修复。";
        store.op_settle_turn_assistant(sid, old.into()).unwrap();
        store.op_settle_turn_assistant(sid, "第六轮复查完成，已修复。".into()).unwrap();
        store.op_append_message(sid, "user".into(), "提交并推送，然后发版".into(), false).unwrap();
        let mut replay = wait_request("renewed-old-lease", sid);
        replay.mcp_client = Some("chatgpt".into());
        replay.message = old.into();
        replay.prompt = old.into();
        replay.followups = vec!["上一轮的建议".into()];
        assert!(repeats_last_assistant_bubble_in_store(&store, &replay));
        // Force the outer check to have raced with ingress: persistence must
        // repeat the check under its own insertion lock.
        assert!(persist_wait_request_to_store(&store, &wait, &replay, &WorkspaceClaim::Unknown, true).unwrap().is_none());
        assert_eq!(store.read(|d| d.sessions.sessions[0].messages.len()), 2);

        store.op_settle_turn_assistant(sid, "正在构建新版。".into()).unwrap();
        assert!(persist_wait_request_to_store(&store, &wait, &replay, &WorkspaceClaim::Unknown, true).unwrap().is_none());
        store.read(|d| {
            let messages = &d.sessions.sessions[0].messages;
            assert_eq!(messages.len(), 3);
            assert_eq!(messages[2].body, "正在构建新版。");
            assert!(!messages[2].extra.contains_key("followups"));
        });

        replay.message = "新版已构建完成。".into();
        replay.prompt = replay.message.clone();
        assert!(!repeats_last_assistant_bubble_in_store(&store, &replay));
        assert!(persist_wait_request_to_store(&store, &wait, &replay, &WorkspaceClaim::Unknown, true).unwrap().is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_replay_detection_keeps_new_short_answers_and_images() {
        let (store, dir) = temp_store("chatgpt-replay-images");
        let wait = WaitState::default();
        let sid = "chatgpt-replay-images";
        store.op_settle_turn_assistant(sid, "端口是 63077。".into()).unwrap();
        store.op_append_message(sid, "user".into(), "只给端口，再给截图".into(), false).unwrap();
        let mut next = wait_request("new-short-answer", sid);
        next.mcp_client = Some("chatgpt".into());
        next.message = "63077".into();
        next.prompt = next.message.clone();
        assert!(!repeats_last_assistant_bubble_in_store(&store, &next));
        assert!(persist_wait_request_to_store(&store, &wait, &next, &WorkspaceClaim::Unknown, true).unwrap().is_some());
        next.images = vec![json!({"name":"new.png","mimeType":"image/png","data":"QUJD"})];
        assert!(!repeats_last_assistant_bubble_in_store(&store, &next));
        assert!(persist_wait_request_to_store(&store, &wait, &next, &WorkspaceClaim::Unknown, true).unwrap().is_some());
        assert!(repeats_last_assistant_bubble_in_store(&store, &next));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_replay_detection_preserves_client_ownership_validation() {
        let (store, dir) = temp_store("chatgpt-replay-platform");
        let wait = WaitState::default();
        let sid = "mcp-old-chatgpt";
        store.op_settle_turn_assistant(sid, "旧结果".into()).unwrap();
        store.mutate_sessions(|d| {
            d.sessions[0].extra.insert("platform".into(), json!("chatgpt"));
        }).unwrap();
        store.op_append_message(sid, "user".into(), "新任务".into(), false).unwrap();
        let mut replay = wait_request("old-bridge", sid);
        replay.message = "旧结果".into();
        replay.prompt = replay.message.clone();
        assert!(repeats_last_assistant_bubble_in_store(&store, &replay));
        let error = persist_wait_request_to_store(&store, &wait, &replay, &WorkspaceClaim::Unknown, true).unwrap_err();
        assert!(error.contains("belongs to chatgpt"));
        assert_eq!(store.read(|d| d.sessions.sessions[0].messages.len()), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn wait_request_followups_land_on_the_assistant_bubble_and_refresh_on_resend() {
        let (store, dir) = temp_store("wait-followups");
        let wait = WaitState::default();
        let followups_of = |store: &crate::store::Store| {
            store.read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == "s-fu")
                    .and_then(|s| s.messages.last())
                    .and_then(|m| m.extra.get("followups").cloned())
            })
        };
        let mut first = wait_request("r-1", "s-fu");
        first.followups = vec!["继续".into(), " 先跑测试 ".into(), "".into()];
        persist_wait_request_to_store(&store, &wait, &first, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert_eq!(followups_of(&store), Some(json!(["继续", "先跑测试"])));
        assert_eq!(
            store.read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == "s-fu")
                    .map(|s| s.messages.len())
            }),
            Some(1)
        );

        let mut resend = wait_request("r-2", "s-fu");
        resend.followups = vec!["换方案".into()];
        persist_wait_request_to_store(&store, &wait, &resend, &WorkspaceClaim::Unknown, false)
            .unwrap();
        assert_eq!(
            store.read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == "s-fu")
                    .map(|s| s.messages.len())
            }),
            Some(1),
            "同文重发不得多出第二条气泡"
        );
        assert_eq!(followups_of(&store), Some(json!(["换方案"])));

        let wipe = wait_request("r-2b", "s-fu");
        persist_wait_request_to_store(&store, &wait, &wipe, &WorkspaceClaim::Unknown, false)
            .unwrap();
        assert_eq!(
            followups_of(&store),
            Some(json!(["换方案"])),
            "同一轮后到的空列表不把已经记下的推荐清掉"
        );

        store
            .op_append_message("s-fu", "user".into(), "下一句".into(), true)
            .unwrap();
        let mut next = wait_request("r-2c", "s-fu");
        next.message = "下一轮".into();
        next.prompt = next.message.clone();
        persist_wait_request_to_store(&store, &wait, &next, &WorkspaceClaim::Unknown, true)
            .unwrap();
        let turn_followups = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "s-fu")
                .unwrap()
                .messages
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| m.extra.get("followups").cloned())
                .collect::<Vec<_>>()
        });
        assert_eq!(
            turn_followups,
            vec![Some(json!(["换方案"])), None],
            "新一轮不继承上一轮的推荐"
        );

        let empty = wait_request("r-3", "s-empty");
        persist_wait_request_to_store(&store, &wait, &empty, &WorkspaceClaim::Unknown, true)
            .unwrap();
        let empty_extra = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "s-empty")
                .and_then(|s| s.messages.last())
                .map(|m| m.extra.get("followups").cloned())
        });
        assert_eq!(
            empty_extra,
            Some(None),
            "没带推荐时不写固定占位"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn grok_unchanged_settle_still_writes_followups_and_a_new_turn_does_not_inherit() {
        let (store, dir) = temp_store("grok-unchanged-followups");
        let wait = WaitState::default();
        store
            .op_append_message("grok-1", "user".into(), "问".into(), true)
            .unwrap();
        store
            .op_append_message("grok-1", "assistant".into(), "答复已经在".into(), true)
            .unwrap();
        let mut queued = wait_request("q", "grok-1");
        queued.mcp_client = Some("grok".into());
        queued.message = "答复已经在".into();
        queued.prompt = queued.message.clone();
        queued.followups = vec!["先这样".into()];
        wait.enqueue_in_workspace(queued, None, None, None);

        let mut request = wait_request("r-1", "grok-1");
        request.mcp_client = Some("grok".into());
        request.message = "答复已经在".into();
        request.prompt = request.message.clone();
        let id = persist_wait_request_to_store(
            &store,
            &wait,
            &request,
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        assert!(id.is_none(), "正文已在这一轮，不再新气泡");
        assert_eq!(
            store.current_turn_assistant_followups("grok-1"),
            Some(vec!["先这样".into()]),
            "文件镜像先写下的气泡，空等待仍要把队首推荐补上"
        );

        store
            .op_append_message("grok-1", "user".into(), "下一句".into(), true)
            .unwrap();
        let mut next = wait_request("r-2", "grok-1");
        next.mcp_client = Some("grok".into());
        next.message = "新答复".into();
        next.prompt = next.message.clone();
        persist_wait_request_to_store(&store, &wait, &next, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert_eq!(
            store.current_turn_assistant_followups("grok-1"),
            Some(Vec::<String>::new()),
            "新一轮的新气泡不抄队列里上一轮的推荐"
        );

        store
            .op_append_message("grok-1", "user".into(), "再下一句".into(), true)
            .unwrap();
        store
            .op_append_message("grok-1", "assistant".into(), "文件先写好".into(), true)
            .unwrap();
        let mut mirrored = wait_request("r-3", "grok-1");
        mirrored.mcp_client = Some("grok".into());
        mirrored.message = "文件先写好".into();
        mirrored.prompt = mirrored.message.clone();
        let mirrored_id = persist_wait_request_to_store(
            &store,
            &wait,
            &mirrored,
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        assert!(mirrored_id.is_none(), "文件已经写下的新答复不再新气泡");
        assert_eq!(
            store.current_turn_assistant_followups("grok-1"),
            Some(Vec::<String>::new()),
            "队首还是上一句时，新一轮不抄它的推荐"
        );
        let saved = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grok-1")
                .unwrap()
                .messages
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| crate::store::followups_of(m))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            saved,
            vec![
                vec!["先这样".into()],
                Vec::<String>::new(),
                Vec::<String>::new(),
            ]
        );

        store
            .op_append_message("grok-1", "user".into(), "同样一句".into(), true)
            .unwrap();
        store
            .op_append_message("grok-1", "assistant".into(), "答复已经在".into(), true)
            .unwrap();
        let mut repeated = wait_request("r-4", "grok-1");
        repeated.mcp_client = Some("grok".into());
        repeated.message = "答复已经在".into();
        repeated.prompt = repeated.message.clone();
        persist_wait_request_to_store(&store, &wait, &repeated, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert_eq!(
            store.current_turn_assistant_followups("grok-1"),
            Some(Vec::<String>::new()),
            "新一轮即使和队首同一句，也不抄它的推荐"
        );

        store
            .op_append_message("grok-1", "user".into(), "还没新答复".into(), true)
            .unwrap();
        let mut late = wait_request("r-5", "grok-1");
        late.mcp_client = Some("grok".into());
        late.message = "答复已经在".into();
        late.prompt = late.message.clone();
        late.followups = vec!["不该盖住".into()];
        persist_wait_request_to_store(&store, &wait, &late, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert!(
            store.current_turn_assistant_followups("grok-1").is_none(),
            "用户消息后面还没有新答复"
        );
        let kept = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grok-1")
                .unwrap()
                .messages
                .iter()
                .filter(|m| m.role == "assistant")
                .map(|m| crate::store::followups_of(m))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            kept,
            vec![
                vec!["先这样".into()],
                Vec::<String>::new(),
                Vec::<String>::new(),
                Vec::<String>::new(),
            ],
            "还没新答复时，不把这句等待的推荐盖到上一轮气泡上"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn renewed_followups_stamp_only_the_same_in_turn_answer() {
        let (store, dir) = temp_store("renew-stamp-followups");
        store
            .op_append_message("s-stamp", "user".into(), "问".into(), true)
            .unwrap();
        let id = store
            .op_append_message_returning_id(
                "s-stamp",
                "assistant".into(),
                "新答复".into(),
                true,
            )
            .unwrap()
            .expect("assistant id");
        store
            .op_set_message_followups("s-stamp", &id, &["继续".into()])
            .unwrap();

        stamp_renewed_followups(&store, "s-stamp", "旧答复", None, &["先这样".into()]);
        assert_eq!(
            store.current_turn_assistant_followups("s-stamp"),
            Some(vec!["继续".into()]),
            "续接的是另一句时，不改本轮气泡上的推荐"
        );

        stamp_renewed_followups(&store, "s-stamp", "新答复", None, &["换方案".into()]);
        assert_eq!(
            store.current_turn_assistant_followups("s-stamp"),
            Some(vec!["换方案".into()]),
            "续接和气泡是同一句时，写上这次的推荐"
        );

        stamp_renewed_followups(&store, "s-stamp", "新答复", None, &[]);
        assert_eq!(
            store.current_turn_assistant_followups("s-stamp"),
            Some(vec!["换方案".into()]),
            "续接带回的空列表不把已经记下的清掉"
        );

        store
            .op_append_message("s-stamp", "user".into(), "下一句".into(), true)
            .unwrap();
        stamp_renewed_followups(&store, "s-stamp", "新答复", None, &["不该盖住".into()]);
        assert!(
            store.current_turn_assistant_followups("s-stamp").is_none(),
            "用户消息后面还没有新答复"
        );
        assert_eq!(
            store.read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == "s-stamp")
                    .unwrap()
                    .messages
                    .iter()
                    .find(|m| m.id == id)
                    .map(crate::store::followups_of)
            }),
            Some(vec!["换方案".into()]),
            "本轮还没有气泡时，不把续接推荐盖到上一轮"
        );

        store
            .op_append_message("s-stamp", "assistant".into(), "新答复".into(), true)
            .unwrap();
        let (_, _, _, _, last_user_at) = store.followup_anchor("s-stamp", None).unwrap();
        let old_wait_at = last_user_at.unwrap() - 1;
        stamp_renewed_followups(
            &store, "s-stamp", "新答复", Some(old_wait_at), &["旧的推荐".into()],
        );
        assert_eq!(store.current_turn_assistant_followups("s-stamp"), Some(vec![]));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn queue_followups_keep_missing_recommendations_empty() {
        assert_eq!(
            queue_followups(Some(&[" 继续 ".into(), "".into()]), &["别的".into()]),
            vec!["继续".to_string()],
            "气泡上已有推荐时，队首用气泡，不用模型这次带的"
        );
        assert_eq!(
            queue_followups(Some(&[]), &["换个做法".into()]),
            vec!["换个做法".to_string()],
            "气泡是空的时，留下模型这次带的"
        );
        assert_eq!(
            queue_followups(Some(&["".into()]), &[]),
            Vec::<String>::new(),
            "气泡和模型都空时，队首保持空"
        );
        assert_eq!(
            queue_followups(None, &["先这样".into()]),
            vec!["先这样".to_string()]
        );
        assert_eq!(queue_followups(None, &[]), Vec::<String>::new());
    }

    #[test]
    fn current_turn_followups_skip_progress_and_keep_chips_stored_there() {
        let (store, dir) = temp_store("followup-skip-progress");
        store
            .op_append_message("s-prog", "user".into(), "问".into(), true)
            .unwrap();
        let prose = store
            .op_append_message_returning_id("s-prog", "assistant".into(), "答复".into(), true)
            .unwrap()
            .expect("prose");
        store
            .op_set_message_followups("s-prog", &prose, &["自定义".into()])
            .unwrap();
        store
            .op_append_message("s-prog", "assistant".into(), "⏳ 还在".into(), true)
            .unwrap();
        assert_eq!(
            store.current_turn_assistant_followups("s-prog"),
            Some(vec!["自定义".into()]),
            "进度行挡在后面时，仍用正文上的推荐"
        );
        let (id, in_turn, existing, body, _) = store.followup_anchor("s-prog", None).unwrap();
        assert_eq!(id, prose);
        assert!(in_turn);
        assert_eq!(existing, vec!["自定义".to_string()]);
        assert_eq!(body, "答复");

        store
            .op_set_message_followups("s-prog", &prose, &[])
            .unwrap();
        let progress = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == "s-prog")
                .unwrap()
                .messages
                .iter()
                .rev()
                .find(|message| message.body.starts_with('⏳'))
                .unwrap()
                .id
                .clone()
        });
        store
            .op_set_message_followups("s-prog", &progress, &["先这样".into()])
            .unwrap();
        assert_eq!(
            store.current_turn_assistant_followups("s-prog"),
            Some(vec!["先这样".into()]),
            "正文是空的时，沿用进度行上已经记下的推荐"
        );
        let (id, _, existing, _, _) = store.followup_anchor("s-prog", None).unwrap();
        assert_eq!(id, prose, "推荐仍写回正文，不写回进度行");
        assert_eq!(existing, vec!["先这样".to_string()]);

        store
            .op_append_message("s-prog", "user".into(), "下一句".into(), true)
            .unwrap();
        store
            .op_append_message("s-prog", "assistant".into(), "⏳ 只剩进度".into(), true)
            .unwrap();
        assert!(
            store.current_turn_assistant_followups("s-prog").is_none(),
            "这一轮只有进度行时，还没有正文"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn wait_persist_then_ingest_puts_the_latest_question_above_the_reply() {
        let (store, dir) = temp_store("wait-turn");
        let wait = WaitState::default();
        let id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(id, "user".into(), "继续".into(), true)
            .unwrap();
        let mut request = wait_request("r-turn", id);
        request.message = "前后端已重新拉起".into();
        request.prompt = "前后端已重新拉起".into();
        persist_wait_request_to_store(&store, &wait, &request, &WorkspaceClaim::Unknown, true)
            .unwrap();

        let source = crate::mirror::store::testing::FakeBubbles::default();
        source.insert(
            id,
            "b1",
            json!({ "type": 1, "createdAt": "2026-09-07T10:00:00.000Z", "text": "继续" }),
        );
        source.insert(
            id,
            "b2",
            json!({
                "type": 1,
                "createdAt": "2026-12-01T12:00:00.000Z",
                "text": "再次启动前后端"
            }),
        );
        assert_eq!(
            super::backfill::ingest_turn_question(&store, &source, id),
            Ok(true)
        );
        let bodies = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(bodies, vec!["继续", "再次启动前后端", "前后端已重新拉起"]);
        let _ = fs::remove_dir_all(dir);
    }

    /// 重启后重发落在新铸的临时号上：正文已是唯一 UUID 的末条 assistant → 改挂到真身，
    /// 不新建标签、不加第二条同文气泡。
    #[test]
    fn a_minted_resend_rebases_onto_the_only_uuid_with_the_same_last_answer() {
        let (store, dir) = temp_store("rebase-minted");
        let wait = WaitState::default();
        let real = "c07259fd-1629-480c-a189-ba3e9ae070de";
        store
            .op_append_message(real, "user".into(), "增加一个规则".into(), true)
            .unwrap();
        store
            .op_append_message(real, "assistant".into(), "Need input?".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        let claim = WorkspaceClaim::Authoritative("C:/ws/linger".into());

        let mut minted = wait_request("r-ghost", "mcp-45824-13");
        assert!(
            !maybe_rebase_minted_wait(&store, &mut minted, &WorkspaceClaim::Unknown),
            "没有工作区 hint 不按全库唯一同文贴"
        );
        assert!(maybe_rebase_minted_wait(&store, &mut minted, &claim));
        assert_eq!(minted.session_id, real);
        assert_eq!(minted.composer_id.as_deref(), Some(real));
        assert!(repeats_last_assistant_bubble_in_store(&store, &minted));
        assert!(persist_wait_request_to_store(
            &store,
            &wait,
            &minted,
            &WorkspaceClaim::Unknown,
            false
        )
        .unwrap()
        .is_none());
        let ids: Vec<String> =
            store.read(|d| d.sessions.sessions.iter().map(|s| s.id.clone()).collect());
        assert_eq!(ids, vec![real.to_string()], "不得为临时号再建一条");
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == real)
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(
            bodies,
            vec!["增加一个规则".to_string(), "Need input?".to_string()]
        );

        let mut already_real = wait_request("r-keep", real);
        assert!(
            !maybe_rebase_minted_wait(&store, &mut already_real, &claim),
            "已经是 UUID 不改"
        );
        assert_eq!(already_real.session_id, real);

        let _ = fs::remove_dir_all(dir);
    }

    /// 用户一发送就预建进组；第一条等待若落在新铸临时号上，贴回那条预建，不另开未归类。
    #[test]
    fn a_minted_first_wait_attaches_to_the_only_seed_pending_session() {
        let (store, dir) = temp_store("attach-seed");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        assert!(seed_if_unknown(
            &store,
            &wait,
            real,
            "为什么对话老是先跳未归类",
            &[],
            Some("C:/ws/linger"),
            1_000
        )
        .unwrap());
        assert_eq!(
            store.session_workspace(real).as_deref(),
            Some("C:/ws/linger")
        );
        assert!(store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .any(|s| s.id == real && s.seed_pending_since.is_some())
        }));

        let mut minted = wait_request("r-first", "mcp-1-1");
        minted.title = Some("对话".into());
        minted.message = "等你一句话".into();
        minted.prompt = "等你一句话".into();
        let claim = WorkspaceClaim::Reported("C:/ws/linger".into());
        assert!(
            maybe_attach_wait_to_seed(&store, &mut minted, &claim),
            "上报路径与预建同组才贴"
        );
        assert_eq!(minted.session_id, real);
        assert_eq!(minted.composer_id.as_deref(), Some(real));

        persist_wait_request_to_store(&store, &wait, &minted, &WorkspaceClaim::Unknown, true)
            .unwrap();
        let ids: Vec<String> =
            store.read(|d| d.sessions.sessions.iter().map(|s| s.id.clone()).collect());
        assert_eq!(ids, vec![real.to_string()], "不得为临时号再建一条");
        let session = store
            .read(|d| d.sessions.sessions.iter().find(|s| s.id == real).cloned())
            .expect("预建还在");
        assert_eq!(session.messages.len(), 2);
        assert_eq!(session.messages[0].role, "user");
        assert_eq!(session.messages[1].role, "assistant");
        assert_eq!(session.messages[1].body, "等你一句话");
        assert_eq!(session.workspace.as_deref(), Some("C:/ws/linger"));
        assert!(session.workspace_is_authoritative());
        assert_eq!(session.seed_pending_since, None);
        assert_eq!(session.title, "对话");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_first_wait_does_not_attach_to_a_seed_in_another_workspace() {
        let (store, dir) = temp_store("attach-seed-cross");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        assert!(seed_if_unknown(
            &store,
            &wait,
            real,
            "linger 预建",
            &[],
            Some("C:/ws/linger"),
            1_000
        )
        .unwrap());
        let mut minted = wait_request("r-xianyu", "mcp-1-1");
        minted.title = Some("对话".into());
        minted.message = "nexora 的完成回复".into();
        minted.prompt = "nexora 的完成回复".into();
        assert!(
            !maybe_attach_wait_to_seed(
                &store,
                &mut minted,
                &WorkspaceClaim::Reported("C:/ws/xianyu".into())
            ),
            "上报 cwd 对不上预建时不跨库贴"
        );
        assert_eq!(minted.session_id, "mcp-1-1");
        assert!(minted.composer_id.is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_does_not_attach_to_the_only_global_seed_across_projects() {
        let (store, dir) = temp_store("attach-seed-hellome");
        let wait = WaitState::default();
        let hellome = "90c4eec9-c79d-4de9-a3b5-797ad8588dfd";
        assert!(seed_if_unknown(
            &store,
            &wait,
            hellome,
            "Cursor session restart issue",
            &[],
            Some("C:/lcc/workspace/hellome"),
            1_000
        )
        .unwrap());
        let mut minted = wait_request("r-nexora", "mcp-2-2");
        minted.title = Some("Account grouping feature".into());
        minted.message = "账号列表已加上自定义分组。".into();
        minted.prompt = "账号列表已加上自定义分组。".into();
        assert!(
            !maybe_attach_wait_to_seed(
                &store,
                &mut minted,
                &WorkspaceClaim::Reported("C:/lcc/workspace/nexora".into())
            ),
            "全库只有一条预建也不能贴到别的项目"
        );
        assert_eq!(minted.session_id, "mcp-2-2");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_first_wait_does_not_guess_when_two_seeds_share_a_workspace() {
        let (store, dir) = temp_store("attach-seed-ambiguous");
        let wait = WaitState::default();
        let a = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let b = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert!(
            seed_if_unknown(&store, &wait, a, "第一问", &[], Some("C:/ws/linger"), 1_000).unwrap()
        );
        assert!(
            seed_if_unknown(&store, &wait, b, "第二问", &[], Some("C:/ws/linger"), 2_000).unwrap()
        );
        let mut minted = wait_request("r-amb", "mcp-1-1");
        assert!(!maybe_attach_wait_to_seed(
            &store,
            &mut minted,
            &WorkspaceClaim::Authoritative("C:/ws/linger".into())
        ));
        assert_eq!(minted.session_id, "mcp-1-1");
        assert!(minted.composer_id.is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_known_minted_wait_still_attaches_to_the_only_seed() {
        let (store, dir) = temp_store("attach-known");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        assert!(seed_if_unknown(
            &store,
            &wait,
            real,
            "在问",
            &[],
            Some("C:/ws/linger"),
            1_000
        )
        .unwrap());
        store
            .op_append_message("mcp-1-1", "assistant".into(), "旧号上的话".into(), true)
            .unwrap();
        let mut known = wait_request("r-known", "mcp-1-1");
        assert!(
            maybe_attach_wait_to_seed(
                &store,
                &mut known,
                &WorkspaceClaim::Authoritative("C:/ws/linger".into())
            ),
            "盘上已有临时号仍要贴回唯一预建，不能因为 knows_session 就放弃"
        );
        assert_eq!(known.session_id, real);
        assert_eq!(known.composer_id.as_deref(), Some(real));
        assert!(
            !store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-1-1")),
            "临时号应立刻并进预建，不要等 late adopt"
        );
        assert!(store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == real)
                .is_some_and(|s| s.messages.iter().any(|m| m.body == "旧号上的话"))
        }));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn composer_state_seeds_unknown_managed_sessions_and_fills_placeholder_titles() {
        let (store, dir) = temp_store("composer-state-seed");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let known = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(known, "user".into(), "旧问".into(), true)
            .unwrap();
        assert!(store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .any(|s| s.id == known && s.title == known)
        }));

        let parsed = parse_composer_state_entries(&json!({
            "composers": [
                { "composerId": real, "name": "对话分组问题", "text": "snippet" },
                { "composerId": known, "name": "Current interrupt" },
                { "composerId": "mcp-1-1", "name": "不是 UUID" },
                { "composerId": "bbbbbbbb-cccc-dddd-eeee-ffffffffffff", "name": "别的仓库" }
            ]
        }));
        assert_eq!(parsed.len(), 3, "临时号不进表");

        assert_eq!(
            apply_composer_state_entry(
                &store,
                &wait,
                &parsed[0],
                Some("C:/ws/linger"),
                true,
                1_000
            )
            .unwrap(),
            ComposerSeedAction::Seeded
        );
        assert!(store.knows_session(real));
        assert_eq!(
            apply_composer_state_entry(
                &store,
                &wait,
                &parsed[0],
                Some("C:/ws/linger"),
                true,
                2_000
            )
            .unwrap(),
            ComposerSeedAction::Skipped,
            "已认识不重复预建"
        );
        assert_eq!(
            apply_composer_state_entry(
                &store,
                &wait,
                &ComposerStateEntry {
                    composer_id: "bbbbbbbb-cccc-dddd-eeee-ffffffffffff".into(),
                    name: "别的仓库".into(),
                    text: String::new(),
                    is_subagent: false,
                },
                Some("C:/ws/other"),
                false,
                1_000
            )
            .unwrap(),
            ComposerSeedAction::Skipped,
            "没装 Linger 规则不拉入"
        );
        assert!(!store.knows_session("bbbbbbbb-cccc-dddd-eeee-ffffffffffff"));
        assert_eq!(
            apply_composer_state_entry(&store, &wait, &parsed[1], None, true, 1_000).unwrap(),
            ComposerSeedAction::TitleFilled
        );
        let filled = store
            .read(|d| d.sessions.sessions.iter().find(|s| s.id == known).cloned())
            .unwrap();
        assert_eq!(filled.title, "Current interrupt");
        assert!(!filled.title_provisional);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn composer_state_skips_and_recycles_unused_subagent_seeds() {
        let (store, dir) = temp_store("composer-state-subagent");
        let wait = WaitState::default();
        let explore = "7e9959a5-2dd7-4b4b-9c91-2cb65c64c493";
        let parent = "de2a9491-720b-4a30-879b-06bc483de6dd";

        let parsed = parse_composer_state_entries(&json!({
            "composers": [
                { "composerId": explore, "name": "Explore cockpit-tools UI", "isSubagent": 1 },
                { "composerId": parent, "name": "Account data formatting tool", "isSubagent": 0, "text": "格式化" }
            ]
        }));
        assert!(parsed[0].is_subagent);
        assert!(!parsed[1].is_subagent);

        assert_eq!(
            apply_composer_state_entry(
                &store,
                &wait,
                &parsed[0],
                Some("C:/ws/nexora"),
                true,
                1_000
            )
            .unwrap(),
            ComposerSeedAction::Skipped
        );
        assert!(!store.knows_session(explore), "子代理不得预建");

        assert!(seed_if_unknown(
            &store,
            &wait,
            explore,
            "Explore F:/cockpit-tools",
            &[],
            Some("C:/ws/nexora"),
            1_000
        )
        .unwrap());
        assert!(store.knows_session(explore));
        assert_eq!(
            apply_composer_state_entry(
                &store,
                &wait,
                &parsed[0],
                Some("C:/ws/nexora"),
                true,
                2_000
            )
            .unwrap(),
            ComposerSeedAction::Skipped
        );
        assert!(
            !store.read(|d| d.sessions.sessions.iter().any(|s| s.id == explore)),
            "未接到等待的子代理预建要进回收站"
        );
        assert!(
            store.knows_session(explore),
            "回收站仍认得这个 id，避免再预建一条"
        );

        assert_eq!(
            apply_composer_state_entry(
                &store,
                &wait,
                &parsed[1],
                Some("C:/ws/nexora"),
                true,
                3_000
            )
            .unwrap(),
            ComposerSeedAction::Seeded
        );
        assert!(store.knows_session(parent));

        let kept = "74f66565-504f-47d7-a6d5-a746955b97ef";
        store
            .op_append_message(kept, "user".into(), "Explore routing".into(), true)
            .unwrap();
        store
            .op_append_message(kept, "assistant".into(), "已扫完".into(), true)
            .unwrap();
        let kept_entry = ComposerStateEntry {
            composer_id: kept.into(),
            name: "Explore nexora routing UI".into(),
            text: String::new(),
            is_subagent: true,
        };
        assert_eq!(
            apply_composer_state_entry(
                &store,
                &wait,
                &kept_entry,
                Some("C:/ws/nexora"),
                true,
                4_000
            )
            .unwrap(),
            ComposerSeedAction::Skipped
        );
        assert!(store.knows_session(kept), "已经有助手句的子代理行不自动删");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_remaps_onto_the_only_uuid_with_the_same_title() {
        let (store, dir) = temp_store("remap-title");
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_rename(real, "对话分组问题".into()).unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        let claim = WorkspaceClaim::Reported("C:/ws/linger".into());

        let mut minted = wait_request("r-title", "mcp-1-1");
        minted.title = Some("对话分组问题".into());
        minted.message = "新措辞".into();
        minted.prompt = "新措辞".into();
        assert!(maybe_remap_minted_wait_by_title(
            &store,
            &mut minted,
            None,
            &claim
        ));
        assert_eq!(minted.session_id, real);
        assert_eq!(minted.composer_id.as_deref(), Some(real));

        let mut already = wait_request("r-keep", real);
        already.title = Some("对话分组问题".into());
        assert!(!maybe_remap_minted_wait_by_title(
            &store,
            &mut already,
            None,
            &claim
        ));

        let twin = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(twin, "user".into(), "另一问".into(), true)
            .unwrap();
        store.op_rename(twin, "对话分组问题".into()).unwrap();
        store.op_restamp_workspace(twin, "C:/ws/linger").unwrap();
        let mut amb = wait_request("r-amb", "mcp-2-2");
        amb.title = Some("对话分组问题".into());
        assert!(!maybe_remap_minted_wait_by_title(
            &store, &mut amb, None, &claim
        ));
        assert_eq!(amb.session_id, "mcp-2-2");

        let table = "cccccccc-dddd-eeee-ffff-000011112222";
        store
            .op_append_message(table, "user".into(), "表里的".into(), true)
            .unwrap();
        store.op_rename(table, "Bridge mode".into()).unwrap();
        store.op_restamp_workspace(table, "C:/ws/linger").unwrap();
        let mut from_table = wait_request("r-table", "mcp-3-3");
        from_table.title = Some("Bridge mode".into());
        assert!(maybe_remap_minted_wait_by_title(
            &store,
            &mut from_table,
            Some(table),
            &claim
        ));
        assert_eq!(from_table.session_id, table);

        let mut unknown_table = wait_request("r-ghost", "mcp-4-4");
        unknown_table.title = Some("没有这条".into());
        assert!(!maybe_remap_minted_wait_by_title(
            &store,
            &mut unknown_table,
            Some("dddddddd-eeee-ffff-0000-111122223333"),
            &claim
        ));

        store
            .op_append_message("mcp-5-5", "assistant".into(), "旧临时气泡".into(), true)
            .unwrap();
        let mut echoed = wait_request("r-echo", "mcp-5-5");
        echoed.title = Some("Bridge mode".into());
        assert!(
            maybe_remap_minted_wait_by_title(&store, &mut echoed, None, &claim),
            "agent 回传已认识的临时号，仍按同组唯一标题贴回"
        );
        assert_eq!(echoed.session_id, table);
        assert!(
            !store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-5-5")),
            "贴回后临时号应立刻并入"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_does_not_remap_the_same_title_in_another_workspace() {
        let (store, dir) = temp_store("remap-title-cross");
        let hellome = "90c4eec9-c79d-4de9-a3b5-797ad8588dfd";
        let linger = "7ec40e55-632d-4007-9739-79f3c578b266";
        store
            .op_append_message(hellome, "user".into(), "hellome 问".into(), true)
            .unwrap();
        store
            .op_rename(hellome, "Cursor session restart issue".into())
            .unwrap();
        store
            .op_restamp_workspace(hellome, "C:/lcc/workspace/hellome")
            .unwrap();
        store
            .op_append_message(linger, "user".into(), "linger 问".into(), true)
            .unwrap();
        store
            .op_rename(linger, "Cursor session restart issue".into())
            .unwrap();
        store
            .op_restamp_workspace(linger, "C:/lcc/workspace/empty/linger")
            .unwrap();

        let mut minted = wait_request("r-nexora-title", "mcp-8-8");
        minted.title = Some("Cursor session restart issue".into());
        minted.message = "账号列表已加上自定义分组。".into();
        assert!(
            !maybe_remap_minted_wait_by_title(
                &store,
                &mut minted,
                None,
                &WorkspaceClaim::Reported("C:/lcc/workspace/nexora".into())
            ),
            "nexora 等待不得按标题贴到 hellome/linger"
        );
        assert_eq!(minted.session_id, "mcp-8-8");

        let mut linger_wait = wait_request("r-linger-title", "mcp-8-9");
        linger_wait.title = Some("Cursor session restart issue".into());
        linger_wait.message = "同组才贴".into();
        assert!(maybe_remap_minted_wait_by_title(
            &store,
            &mut linger_wait,
            None,
            &WorkspaceClaim::Reported("C:/lcc/workspace/empty/linger".into())
        ));
        assert_eq!(linger_wait.session_id, linger);

        let xianyu = "6771e5e8-1111-2222-3333-444455556666";
        store
            .op_append_message(xianyu, "user".into(), "闲鱼问".into(), true)
            .unwrap();
        store.op_rename(xianyu, "模板多店共享".into()).unwrap();
        store
            .op_restamp_workspace(xianyu, "C:/lcc/workspace/xianyu-automatic-delivery")
            .unwrap();
        let mut reported_linger = wait_request("r-reported-linger", "mcp-8-10");
        reported_linger.title = Some("模板多店共享".into());
        assert!(
            maybe_remap_minted_wait_by_title(
                &store,
                &mut reported_linger,
                None,
                &WorkspaceClaim::Reported("C:/lcc/workspace/empty/linger".into())
            ),
            "Reported 窗 cwd 对不上时，全库唯一权威标题仍可贴"
        );
        assert_eq!(reported_linger.session_id, xianyu);

        let mut authoritative_nexora = wait_request("r-auth-nexora", "mcp-8-11");
        authoritative_nexora.title = Some("模板多店共享".into());
        assert!(
            !maybe_remap_minted_wait_by_title(
                &store,
                &mut authoritative_nexora,
                None,
                &WorkspaceClaim::Authoritative("C:/lcc/workspace/nexora".into())
            ),
            "Authoritative 跨库不按标题贴"
        );
        assert_eq!(authoritative_nexora.session_id, "mcp-8-11");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_does_not_remap_title_without_a_workspace_claim() {
        let (store, dir) = temp_store("remap-title-unknown");
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_rename(real, "对话分组问题".into()).unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        let mut minted = wait_request("r-unknown", "mcp-1-1");
        minted.title = Some("对话分组问题".into());
        assert!(
            maybe_remap_minted_wait_by_title(&store, &mut minted, None, &WorkspaceClaim::Unknown),
            "claim 空时店里恰好一条权威同标题仍可贴"
        );
        assert_eq!(minted.session_id, real);

        let mut from_table = wait_request("r-table-unknown", "mcp-1-2");
        from_table.title = Some("对话分组问题".into());
        assert!(
            maybe_remap_minted_wait_by_title(
                &store,
                &mut from_table,
                Some(real),
                &WorkspaceClaim::Unknown
            ),
            "claim 空时 composer 表唯一已认识标题仍可贴"
        );
        assert_eq!(from_table.session_id, real);

        let twin = "7ec40e55-632d-4007-9739-79f3c578b266";
        store
            .op_append_message(twin, "user".into(), "另一窗".into(), true)
            .unwrap();
        store.op_rename(twin, "对话分组问题".into()).unwrap();
        store.op_restamp_workspace(twin, "C:/ws/hellome").unwrap();
        let mut collided = wait_request("r-collide", "mcp-1-4");
        collided.title = Some("对话分组问题".into());
        assert!(
            !maybe_remap_minted_wait_by_title(
                &store,
                &mut collided,
                None,
                &WorkspaceClaim::Unknown
            ),
            "两条权威 UUID 同标题不贴"
        );
        assert_eq!(collided.session_id, "mcp-1-4");

        let reported_only = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(reported_only, "user".into(), "问".into(), true)
            .unwrap();
        store.op_rename(reported_only, "只有上报".into()).unwrap();
        store
            .op_stamp_workspace(reported_only, "C:/ws/linger")
            .unwrap();
        let mut reported = wait_request("r-reported", "mcp-1-3");
        reported.title = Some("只有上报".into());
        assert!(
            !maybe_remap_minted_wait_by_title(
                &store,
                &mut reported,
                Some(reported_only),
                &WorkspaceClaim::Unknown
            ),
            "表里的 UUID 只有 reported 章不贴"
        );
        assert_eq!(reported.session_id, "mcp-1-3");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_attaches_to_the_only_replying_composer() {
        let (store, dir) = temp_store("attach-replying");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        wait.start_replying_from_user(real, real);

        let mut minted = wait_request("r-rep", "mcp-9-1");
        assert!(maybe_attach_wait_to_replying(
            &store,
            &wait,
            &mut minted,
            &WorkspaceClaim::Authoritative("C:/ws/linger".into())
        ));
        assert_eq!(minted.session_id, real);
        assert_eq!(minted.composer_id.as_deref(), Some(real));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn two_replying_sessions_only_attach_when_active_is_one_of_them() {
        let (store, dir) = temp_store("attach-replying-active");
        let wait = WaitState::default();
        let a = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let b = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(a, "user".into(), "A".into(), true)
            .unwrap();
        store
            .op_append_message(b, "user".into(), "B".into(), true)
            .unwrap();
        store.op_restamp_workspace(a, "C:/ws/linger").unwrap();
        store.op_restamp_workspace(b, "C:/ws/linger").unwrap();
        wait.start_replying_from_user(a, a);
        wait.start_replying_from_user(b, b);
        store.op_set_active(None).unwrap();

        let mut minted = wait_request("r-none", "mcp-9-2");
        assert!(
            !maybe_attach_wait_to_replying(
                &store,
                &wait,
                &mut minted,
                &WorkspaceClaim::Authoritative("C:/ws/linger".into())
            ),
            "两条回复中且活动会话不在其中，不猜"
        );
        assert_eq!(minted.session_id, "mcp-9-2");

        store.op_set_active(Some(b.to_string())).unwrap();
        let mut focused = wait_request("r-focus", "mcp-9-3");
        assert!(maybe_attach_wait_to_replying(
            &store,
            &wait,
            &mut focused,
            &WorkspaceClaim::Authoritative("C:/ws/linger".into())
        ));
        assert_eq!(focused.session_id, b);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_does_not_attach_to_the_only_replying_composer_without_a_workspace_claim() {
        let (store, dir) = temp_store("attach-replying-unknown");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        wait.start_replying_from_user(real, real);
        let mut minted = wait_request("r-rep-unknown", "mcp-9-4");
        assert!(
            !maybe_attach_wait_to_replying(&store, &wait, &mut minted, &WorkspaceClaim::Unknown),
            "claim 空不再贴全库唯一回复中"
        );
        assert_eq!(minted.session_id, "mcp-9-4");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reported_cwd_does_not_attach_to_replying_in_another_workspace_without_title() {
        let (store, dir) = temp_store("attach-replying-reported");
        let wait = WaitState::default();
        let real = "6771e5e8-1111-2222-3333-444455556666";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store
            .op_restamp_workspace(real, "C:/lcc/workspace/xianyu-automatic-delivery")
            .unwrap();
        wait.start_replying_from_user(real, real);
        let mut minted = wait_request("r-rep-reported", "mcp-9-5");
        assert!(
            !maybe_attach_wait_to_replying(
                &store,
                &wait,
                &mut minted,
                &WorkspaceClaim::Reported("C:/lcc/workspace/empty/linger".into())
            ),
            "Reported 且标题对不上时不贴回复中"
        );
        assert_eq!(minted.session_id, "mcp-9-5");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_does_not_attach_to_a_replying_session_that_already_has_a_wait() {
        let (store, dir) = temp_store("attach-replying-busy");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        wait.enqueue(wait_request("r-existing", real), None, None);
        wait.start_replying_from_user(real, real);
        let mut minted = wait_request("r-rep-busy", "mcp-9-7");
        assert!(
            !maybe_attach_wait_to_replying(
                &store,
                &wait,
                &mut minted,
                &WorkspaceClaim::Authoritative("C:/ws/linger".into())
            ),
            "目标已有排队等待不贴"
        );
        assert_eq!(minted.session_id, "mcp-9-7");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_does_not_attach_to_replying_when_titles_differ() {
        let (store, dir) = temp_store("attach-replying-title");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store
            .op_rename(real, "Recommended candidates feature".into())
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        wait.start_replying_from_user(real, real);
        let mut minted = wait_request("r-rep-title", "mcp-9-8");
        minted.title = Some("新会话串台".into());
        assert!(
            !maybe_attach_wait_to_replying(
                &store,
                &wait,
                &mut minted,
                &WorkspaceClaim::Authoritative("C:/ws/linger".into())
            ),
            "等待标题和目标会话标题不是同一条不贴"
        );
        assert_eq!(minted.session_id, "mcp-9-8");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_attaches_to_a_composer_that_just_left_replying() {
        let (store, dir) = temp_store("attach-recently-replying");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        wait.start_replying_from_user(real, real);
        wait.end_replying_at(real, crate::store::now_ms());

        let mut minted = wait_request("r-recent", "mcp-9-9");
        assert!(
            maybe_attach_wait_to_replying(
                &store,
                &wait,
                &mut minted,
                &WorkspaceClaim::Authoritative("C:/ws/linger".into())
            ),
            "刚离开回复中、15 秒内、权威 claim、无 title 仍贴"
        );
        assert_eq!(minted.session_id, real);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_wait_does_not_attach_after_recently_replying_expires() {
        let (store, dir) = temp_store("attach-recently-expired");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        wait.start_replying_from_user(real, real);
        wait.end_replying_at(
            real,
            crate::store::now_ms() - crate::wait::RECENTLY_REPLYING_MS,
        );

        let mut minted = wait_request("r-recent-exp", "mcp-9-10");
        assert!(
            !maybe_attach_wait_to_replying(
                &store,
                &wait,
                &mut minted,
                &WorkspaceClaim::Authoritative("C:/ws/linger".into())
            ),
            "满 15 秒不再贴"
        );
        assert_eq!(minted.session_id, "mcp-9-10");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_recently_replying_session_still_rejects_a_different_title() {
        let (store, dir) = temp_store("attach-recently-title");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store
            .op_rename(real, "Recommended candidates feature".into())
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        wait.start_replying_from_user(real, real);
        wait.end_replying_at(real, crate::store::now_ms());
        let mut minted = wait_request("r-recent-title", "mcp-9-11");
        minted.title = Some("新会话串台".into());
        assert!(
            !maybe_attach_wait_to_replying(
                &store,
                &wait,
                &mut minted,
                &WorkspaceClaim::Authoritative("C:/ws/linger".into())
            ),
            "标题不同仍不贴，recently-replying 不放松串台门"
        );
        assert_eq!(minted.session_id, "mcp-9-11");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settle_composer_identity_rejects_a_stale_injected_id() {
        let stale = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let mut request = wait_request("r-stale", stale);
        request.composer_id = Some(stale.into());
        assert!(settle_composer_identity(
            &mut request,
            Some(real.into()),
            true,
            Some(false)
        ));
        assert_eq!(request.session_id, real);
        assert_eq!(request.composer_id.as_deref(), Some(real));
    }

    #[test]
    fn settle_composer_identity_mints_an_unconfirmed_uuid() {
        let claimed = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let mut request = wait_request("r-watch", claimed);
        request.composer_id = Some(claimed.into());
        assert!(
            !settle_composer_identity(&mut request, None, true, Some(false)),
            "库还没有气泡时未认定 UUID 必须铸号并 watch"
        );
        assert!(
            crate::cursor_identity::looks_minted(&request.session_id),
            "未认定不得保留 UUID: {}",
            request.session_id
        );
        assert_ne!(request.session_id, claimed);
        assert!(request.composer_id.is_none());
    }

    #[test]
    fn settle_composer_identity_lands_on_the_unique_loading_composer() {
        let claimed = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let mut request = wait_request("r-hit", claimed);
        request.composer_id = Some(claimed.into());
        assert!(settle_composer_identity(
            &mut request,
            Some(real.into()),
            true,
            Some(false)
        ));
        assert_eq!(request.session_id, real);
        assert_eq!(request.composer_id.as_deref(), Some(real));
    }

    #[test]
    fn settle_composer_identity_keeps_a_confirmed_matching_uuid() {
        let claimed = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let mut request = wait_request("r-same", claimed);
        request.composer_id = Some(claimed.into());
        assert!(settle_composer_identity(
            &mut request,
            Some(claimed.into()),
            true,
            Some(false)
        ));
        assert_eq!(request.session_id, claimed);
        assert_eq!(request.composer_id.as_deref(), Some(claimed));
    }

    #[test]
    fn settle_composer_identity_does_not_guess_when_two_loading_waits_collide() {
        let claimed = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let mut request = wait_request("r-collide", claimed);
        request.composer_id = Some(claimed.into());
        assert!(
            !settle_composer_identity(&mut request, None, true, Some(false)),
            "库认不出（含同文两条）不改挂，铸临时号"
        );
        assert!(crate::cursor_identity::looks_minted(&request.session_id));
        assert_ne!(request.session_id, claimed);
        assert!(request.composer_id.is_none());
    }

    #[test]
    fn settle_composer_identity_mints_when_target_already_has_another_wait() {
        let wait = WaitState::default();
        let claimed = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let mut other = wait_request("r-old", claimed);
        other.message = "另一条还在等".into();
        other.prompt = "另一条还在等".into();
        wait.enqueue(other, None, None);
        let mut request = wait_request("r-new", claimed);
        request.composer_id = Some(claimed.into());
        request.message = "新的一句".into();
        request.prompt = "新的一句".into();
        assert!(
            session_has_blocking_queued_wait(&wait, claimed, &request),
            "目标已有不同正文的排队 wait"
        );
        let resolved = Some(claimed.to_string())
            .filter(|id| !session_has_blocking_queued_wait(&wait, id, &request));
        assert!(
            !settle_composer_identity(&mut request, resolved, true, Some(false)),
            "不是 renewal 不得落进别人的队头"
        );
        assert!(crate::cursor_identity::looks_minted(&request.session_id));
        assert_ne!(request.session_id, claimed);
    }

    #[test]
    fn settle_composer_identity_keeps_a_minted_session_for_watch() {
        let mut request = wait_request("r-minted", "mcp-9-1");
        assert!(
            !settle_composer_identity(&mut request, None, true, Some(true)),
            "已经是铸号，照常 watch"
        );
        assert_eq!(request.session_id, "mcp-9-1");
        assert!(request.composer_id.is_none());
    }

    #[test]
    fn restore_replying_from_live_lights_known_generating_without_a_wait() {
        let known = BTreeSet::from([
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
            "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".into(),
        ]);
        let generating = BTreeSet::from([
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
            "11111111-2222-3333-4444-555555555555".into(),
        ]);
        let queued = BTreeSet::from(["0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".into()]);
        assert_eq!(
            restore_replying_from_live(&known, &generating, &queued),
            vec!["aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string()]
        );
    }

    #[test]
    fn restore_replying_from_live_skips_queued_and_unknown() {
        let known = BTreeSet::from(["aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into()]);
        let generating = BTreeSet::from(["aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into()]);
        let queued = generating.clone();
        assert!(restore_replying_from_live(&known, &generating, &queued).is_empty());
        assert!(restore_replying_from_live(&known, &BTreeSet::new(), &BTreeSet::new()).is_empty());
    }

    #[test]
    fn restore_scan_waits_until_a_generating_id_exists() {
        assert!(
            !restore_scan_ready(&BTreeSet::new()),
            "暖身表 / generating 全 false 不得占一次性"
        );
        assert!(restore_scan_ready(&BTreeSet::from([
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into()
        ])));
    }

    #[test]
    fn generating_composer_ids_only_keeps_true_uuids() {
        let ids = generating_composer_ids(&json!({
            "composers": [
                { "composerId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", "generating": true },
                { "composerId": "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0", "generating": false },
                { "composerId": "mcp-1-1", "generating": true },
                { "composerId": "11111111-2222-3333-4444-555555555555" }
            ]
        }));
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
    }

    #[test]
    fn an_authoritative_claim_does_not_attach_to_replying_in_another_workspace() {
        let (store, dir) = temp_store("attach-replying-auth-cross");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        wait.start_replying_from_user(real, real);
        let mut minted = wait_request("r-rep-auth-cross", "mcp-9-6");
        assert!(
            !maybe_attach_wait_to_replying(
                &store,
                &wait,
                &mut minted,
                &WorkspaceClaim::Authoritative("C:/ws/nexora".into())
            ),
            "Authoritative 跨库不贴回复中"
        );
        assert_eq!(minted.session_id, "mcp-9-6");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_minted_resend_does_not_guess_when_two_uuids_share_the_last_answer() {
        let (store, dir) = temp_store("rebase-ambiguous");
        let a = "c07259fd-1629-480c-a189-ba3e9ae070de";
        let b = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(a, "assistant".into(), "Need input?".into(), true)
            .unwrap();
        store
            .op_append_message(b, "assistant".into(), "Need input?".into(), true)
            .unwrap();
        store.op_restamp_workspace(a, "C:/ws/linger").unwrap();
        store.op_restamp_workspace(b, "C:/ws/linger").unwrap();
        let mut minted = wait_request("r-amb", "mcp-45824-13");
        assert!(!maybe_rebase_minted_wait(
            &store,
            &mut minted,
            &WorkspaceClaim::Authoritative("C:/ws/linger".into())
        ));
        assert_eq!(minted.session_id, "mcp-45824-13");
        assert!(minted.composer_id.is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_rebased_minted_resend_renews_a_wait_already_queued_on_the_uuid() {
        let (store, dir) = temp_store("rebase-then-renew");
        let wait = WaitState::default();
        let real = "c07259fd-1629-480c-a189-ba3e9ae070de";
        store
            .op_append_message(real, "assistant".into(), "Need input?".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        let (tx_old, rx_old) = std::sync::mpsc::channel();
        wait.enqueue(
            wait_request("r-old", real),
            Some("c-old".into()),
            Some(tx_old),
        );
        let mut minted = wait_request("r-new", "mcp-45824-13");
        assert!(maybe_rebase_minted_wait(
            &store,
            &mut minted,
            &WorkspaceClaim::Authoritative("C:/ws/linger".into())
        ));
        let (tx_new, _rx_new) = std::sync::mpsc::channel();
        assert!(
            wait.adopt_renewal(&minted, "c-new", tx_new).is_some(),
            "回贴后应续接真身上已有的同文等待"
        );
        assert_eq!(
            wait.snapshot(Some(real))["queueLength"],
            1,
            "不得再入第二条"
        );
        let cancelled = rx_old.try_recv().expect("旧通道要被撤掉");
        match cancelled {
            crate::wait::BridgeReply::Cancel { session_id, .. } => {
                assert_eq!(session_id, real);
            }
            other => panic!("expected cancel, got {other:?}"),
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn production_wait_does_not_remap_minted_by_seed_title_or_replying() {
        let (store, dir) = temp_store("prod-no-remap");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        assert!(seed_if_unknown(
            &store,
            &wait,
            real,
            "预建问",
            &[],
            Some("C:/ws/linger"),
            1_000
        )
        .unwrap());
        store.op_rename(real, "对话分组问题".into()).unwrap();
        wait.start_replying_from_user(real, real);
        let mut minted = wait_request("r-prod", "mcp-7-7");
        minted.title = Some("对话分组问题".into());
        minted.message = "等你一句话".into();
        minted.prompt = "等你一句话".into();
        persist_wait_request_to_store(&store, &wait, &minted, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert!(
            store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-7-7")),
            "生产落地不跑预建/标题/回复中回贴"
        );
        assert_eq!(minted.session_id, "mcp-7-7");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rebase_without_a_queued_wait_reverts_to_the_minted_id() {
        let (store, dir) = temp_store("rebase-revert");
        let wait = WaitState::default();
        let real = "c07259fd-1629-480c-a189-ba3e9ae070de";
        store
            .op_append_message(real, "assistant".into(), "Need input?".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        let mut minted = wait_request("r-ghost", "mcp-45824-13");
        let (tx, _rx) = std::sync::mpsc::channel();
        assert!(
            !rebase_minted_wait_if_renewal(
                &store,
                &wait,
                &mut minted,
                &WorkspaceClaim::Authoritative("C:/ws/linger".into()),
                "c-new",
                tx
            ),
            "UUID 上没有同文 wait，不得留在 UUID"
        );
        assert_eq!(minted.session_id, "mcp-45824-13");
        assert!(minted.composer_id.is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rebase_plus_renewal_keeps_a_single_queued_wait() {
        let (store, dir) = temp_store("rebase-renew-helper");
        let wait = WaitState::default();
        let real = "c07259fd-1629-480c-a189-ba3e9ae070de";
        store
            .op_append_message(real, "assistant".into(), "Need input?".into(), true)
            .unwrap();
        store.op_restamp_workspace(real, "C:/ws/linger").unwrap();
        let (tx_old, rx_old) = std::sync::mpsc::channel();
        wait.enqueue(
            wait_request("r-old", real),
            Some("c-old".into()),
            Some(tx_old),
        );
        let mut minted = wait_request("r-new", "mcp-45824-13");
        let (tx_new, _rx_new) = std::sync::mpsc::channel();
        assert!(rebase_minted_wait_if_renewal(
            &store,
            &wait,
            &mut minted,
            &WorkspaceClaim::Authoritative("C:/ws/linger".into()),
            "c-new",
            tx_new
        ));
        assert_eq!(minted.session_id, real);
        assert_eq!(wait.snapshot(Some(real))["queueLength"], 1);
        assert!(matches!(
            rx_old.try_recv().expect("旧通道要被撤掉"),
            crate::wait::BridgeReply::Cancel { .. }
        ));
        let _ = fs::remove_dir_all(dir);
    }

    /// 重发没有新内容可看，不该把用户正看着的会话抢走；其它落盘副作用（盖章）照做。
    #[test]
    fn a_deduped_wait_does_not_steal_focus() {
        let (store, dir) = temp_store("resend-focus");
        let wait = WaitState::default();
        store
            .op_append_message("s-b", "assistant".into(), "Need input?".into(), true)
            .unwrap();
        store
            .op_append_message("s-a", "assistant".into(), "看着这条".into(), true)
            .unwrap();
        store.op_set_active(Some("s-a".into())).unwrap();

        // 正看着 s-a（哪怕名下没有等待）：重发不抢，正常等待也不抢。
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-b", "s-b"),
            &WorkspaceClaim::Reported("C:/ws/beta".into()),
            false,
        )
        .unwrap();
        let snapshot = store.snapshot();
        assert_eq!(snapshot.sessions.active_session_id.as_deref(), Some("s-a"));
        assert_eq!(
            store.session_workspace("s-b").as_deref(),
            Some("C:/ws/beta"),
            "盖章这类幂等副作用照做"
        );

        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-b2", "s-b"),
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        assert_eq!(
            store.snapshot().sessions.active_session_id.as_deref(),
            Some("s-a"),
            "对照：正常等待也不抢"
        );

        let _ = fs::remove_dir_all(dir);
    }

    /// 一个 Cursor 窗口里并排几个对话时，侧边栏必须能认出谁是谁：wait 带了标题就
    /// 用它命名会话，用户改过名之后不再被覆盖。
    #[test]
    fn wait_request_titles_the_session_until_the_user_renames_it() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-title-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();

        let mut request = wait_request("r-1", "mcp-42-1");
        request.title = Some("重构订单模块".into());
        persist_wait_request_to_store(&store, &wait, &request, &WorkspaceClaim::Unknown, true)
            .unwrap();
        let title_of = |store: &crate::store::Store| {
            store
                .snapshot()
                .sessions
                .sessions
                .iter()
                .find(|session| session.id == "mcp-42-1")
                .expect("session should exist")
                .title
                .clone()
        };
        assert_eq!(title_of(&store), "重构订单模块");

        // 用户改名之后，后续 wait 不能把人工命名冲掉。
        store.op_rename("mcp-42-1", "我的对话".into()).unwrap();
        let mut next = wait_request("r-2", "mcp-42-1");
        next.title = Some("换个标题".into());
        persist_wait_request_to_store(&store, &wait, &next, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert_eq!(title_of(&store), "我的对话");

        // 没带标题时保持 upsert 的缺省标题（sessionId），不清空。
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-3", "mcp-42-2"),
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        let snapshot = store.snapshot();
        let plain = snapshot
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == "mcp-42-2")
            .expect("session should exist");
        assert_eq!(plain.title, "mcp-42-2");

        let _ = fs::remove_dir_all(dir);
    }

    /// 预建会话的标题只是从用户首句截的占位：agent 第一条等待带来的 title 要能顶掉它，
    /// 之后用户定稿的名字又不能再被下一条等待冲掉；等待落盘同时摘掉「没等到 agent」的标。
    #[test]
    fn a_seeded_provisional_title_yields_to_the_first_waits_title() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-provisional-title-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();
        let id = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        assert!(crate::mobile::seed_composed_session(
            &store,
            &wait,
            id,
            "帮我把登录页改成深色",
            &[],
            None
        )
        .unwrap());
        store.op_mark_seed_pending(id, 1_000).unwrap();
        let session_of = |store: &crate::store::Store| {
            store
                .read(|d| d.sessions.sessions.iter().find(|s| s.id == id).cloned())
                .expect("session should exist")
        };
        assert_eq!(session_of(&store).title, "帮我把登录页改成深色");
        assert!(session_of(&store).title_provisional);

        let mut first = wait_request("r-1", id);
        first.title = Some("登录页深色主题".into());
        persist_wait_request_to_store(&store, &wait, &first, &WorkspaceClaim::Unknown, true)
            .unwrap();
        let attached = session_of(&store);
        assert_eq!(
            attached.title, "登录页深色主题",
            "占位标题让位给 agent 的标题"
        );
        assert!(!attached.title_provisional);
        assert_eq!(attached.seed_pending_since, None, "等待到了，预建标摘掉");
        assert_eq!(attached.messages.len(), 2, "用户那句 + agent 的第一条");
        assert_eq!(attached.messages[0].role, "user");
        assert_eq!(attached.messages[1].role, "assistant");

        // 之后再来一条带标题的等待：标题已定稿，不动。
        let mut second = wait_request("r-2", id);
        second.title = Some("换个标题".into());
        persist_wait_request_to_store(&store, &wait, &second, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert_eq!(session_of(&store).title, "登录页深色主题");

        // 等待没带标题时占位标题保留（比一串 UUID 好），临时性也保留。
        let other = "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
        assert!(crate::mobile::seed_composed_session(
            &store,
            &wait,
            other,
            "另一个问题",
            &[],
            None
        )
        .unwrap());
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-3", other),
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        let kept = store
            .read(|d| d.sessions.sessions.iter().find(|s| s.id == other).cloned())
            .unwrap();
        assert_eq!(kept.title, "另一个问题");
        assert!(kept.title_provisional);

        let _ = fs::remove_dir_all(dir);
    }

    /// 预建会话被空闲清扫收进回收站后 agent 才第一次来（2026-09-07 真机 `e4b1cbe6`：10:17 预建、
    /// 10:37 被收、11:38 等待到达重建成只有 assistant 的空会话）：等待落盘要先把它连用户那句
    /// 一起复活，再接上回答；用户手动删掉的普通会话仍照旧另起一条。
    #[test]
    fn a_wait_landing_on_a_recycled_seed_revives_it_instead_of_starting_blank() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-revive-seed-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();
        let id = "e4b1cbe6-d058-40bb-8c60-4aac0e3fedd1";
        assert!(seed_if_unknown(
            &store,
            &wait,
            id,
            "pc端这个会话状态显示异常",
            &[],
            Some("C:/ws/linger"),
            1_000
        )
        .unwrap());
        // = recycle_idle_seeds 收进回收站的那两步。
        assert!(store.op_delete_session(id).unwrap());
        wait.clear_session(id, true);
        assert!(store.read(|d| d.sessions.sessions.is_empty()));

        let mut first = wait_request("r-1", id);
        first.title = Some("PC 侧栏回复中⇄离线闪烁".into());
        persist_wait_request_to_store(&store, &wait, &first, &WorkspaceClaim::Unknown, true)
            .unwrap();
        let revived = store
            .read(|d| d.sessions.sessions.iter().find(|s| s.id == id).cloned())
            .expect("session should be live again");
        assert_eq!(
            revived
                .messages
                .iter()
                .map(|m| m.role.as_str())
                .collect::<Vec<_>>(),
            ["user", "assistant"],
            "用户那句回来了，回答接在后面"
        );
        assert_eq!(revived.messages[0].body, "pc端这个会话状态显示异常");
        assert_eq!(
            revived.title, "PC 侧栏回复中⇄离线闪烁",
            "占位标题让位给 agent 的 title"
        );
        assert!(!revived.title_provisional);
        assert_eq!(revived.seed_pending_since, None, "等待到了，预建标摘掉");
        assert_eq!(
            revived.workspace.as_deref(),
            Some("C:/ws/linger"),
            "预建时盖的章原样带回"
        );
        assert!(
            store.read(|d| d.sessions.deleted_sessions.is_empty()),
            "回收站里没了"
        );

        // 对照：用户自己删掉的普通会话（标早被等待摘掉）不复活，同 id 的等待另起一条。
        assert!(store.op_delete_session(id).unwrap());
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-2", id),
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        let fresh = store
            .read(|d| d.sessions.sessions.iter().find(|s| s.id == id).cloned())
            .unwrap();
        assert_eq!(fresh.messages.len(), 1);
        assert_eq!(fresh.messages[0].role, "assistant");
        assert_eq!(
            store.read(|d| d.sessions.deleted_sessions.len()),
            1,
            "用户删的那条还在回收站"
        );

        let _ = fs::remove_dir_all(dir);
    }

    /// 会话在第一条等待落盘时就被盖上工作区的章，之后不再改动。
    #[test]
    fn the_first_wait_stamps_the_session_with_its_workspace() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-stamp-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();

        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-1", "mcp-42-1"),
            &WorkspaceClaim::Reported("C:/ws/alpha".into()),
            true,
        )
        .unwrap();
        assert_eq!(
            store.session_workspace("mcp-42-1").as_deref(),
            Some("C:/ws/alpha")
        );

        // 同一个项目的后续等待照常落盘，章不变。
        let mut next = wait_request("r-2", "mcp-42-1");
        next.message = "下一轮不同的答复".into();
        persist_wait_request_to_store(
            &store,
            &wait,
            &next,
            &WorkspaceClaim::Reported("C:/ws/alpha".into()),
            true,
        )
        .unwrap();
        assert_eq!(
            store.session_workspace("mcp-42-1").as_deref(),
            Some("C:/ws/alpha")
        );
        assert_eq!(
            store.snapshot().sessions.sessions[0].messages.len(),
            2,
            "两条等待两条消息"
        );

        // 报不出工作区的连接（cwd 校验没过）不该把已有的章抹掉。
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-3", "mcp-42-1"),
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        assert_eq!(
            store.session_workspace("mcp-42-1").as_deref(),
            Some("C:/ws/alpha")
        );

        let _ = fs::remove_dir_all(dir);
    }

    /// 权威归属（按对话反查，agent 与桥接都碰不到）有资格纠正一个盖错的章，
    /// 而且**不该**触发跨项目拒收——对不上说明章错了，不是等待错了。
    #[test]
    fn an_authoritative_claim_corrects_a_wrong_stamp_instead_of_refusing() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-restamp-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();

        // 先被进程级 cwd 盖错：这个号其实属于 qq-group-digest 的对话。
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-1", "cmp-1"),
            &WorkspaceClaim::Reported("C:/ws/relay".into()),
            true,
        )
        .unwrap();
        assert_eq!(
            store.session_workspace("cmp-1").as_deref(),
            Some("C:/ws/relay")
        );

        let mut next = wait_request("r-2", "cmp-1");
        next.message = "下一轮不同的答复".into();
        persist_wait_request_to_store(
            &store,
            &wait,
            &next,
            &WorkspaceClaim::Authoritative("C:/ws/digest".into()),
            true,
        )
        .expect("权威判据不该被跨项目断言拦下");
        assert_eq!(
            store.session_workspace("cmp-1").as_deref(),
            Some("C:/ws/digest"),
            "章要被纠正到库里记的那个仓库"
        );
        assert_eq!(
            store.snapshot().sessions.sessions[0].messages.len(),
            2,
            "两条等待都该落盘"
        );

        // 纠正之后，进程级 cwd 再报错路径也不能拒、不能改章。
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-3", "cmp-1"),
            &WorkspaceClaim::Reported("C:/ws/relay".into()),
            true,
        )
        .expect("权威章对上报路径不该拒");
        assert_eq!(
            store.session_workspace("cmp-1").as_deref(),
            Some("C:/ws/digest"),
            "上报路径不得改写权威章"
        );

        let _ = fs::remove_dir_all(dir);
    }

    /// 本轮的核心正确性断言：另一个项目的等待落到已归属会话上时，整条拒掉。
    ///
    /// 会话 id 是 `mcp-<pid>-<n>`，pid 被 Windows 回收之后，另一个项目的对话完全可能
    /// 捡到同一个号。旧代码在这里静默 upsert，结果就是标题写着 A 项目、内容是 B 项目的
    /// 回答——用户报的正是这一幕。
    #[test]
    fn a_wait_from_another_workspace_is_refused_instead_of_hijacking_the_tab() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-crossws-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();

        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-1", "mcp-42-1"),
            &WorkspaceClaim::Reported("C:/ws/alpha".into()),
            true,
        )
        .unwrap();

        let refused = persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-2", "mcp-42-1"),
            &WorkspaceClaim::Reported("C:/ws/beta".into()),
            true,
        );
        let reason = refused.expect_err("跨项目投递必须被拒");
        assert!(
            reason.contains("C:/ws/alpha") && reason.contains("C:/ws/beta"),
            "报错要说清两边分别是谁: {reason}"
        );

        let snapshot = store.snapshot();
        let session = &snapshot.sessions.sessions[0];
        assert_eq!(session.messages.len(), 1, "被拒的等待一个字都不该落进来");
        assert_eq!(session.workspace.as_deref(), Some("C:/ws/alpha"));

        // 盘符大小写不同不算跨项目——归一之后只比小写，照抄既有去重约定。
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-3", "mcp-42-1"),
            &WorkspaceClaim::Reported("c:/WS/Alpha".into()),
            true,
        )
        .expect("同一个工作区换个大小写写法不该被拒");

        let _ = fs::remove_dir_all(dir);
    }

    /// 同一个项目里的另一条 Grok 会话不能占已有标签。否则用户第二天在这条标签上
    /// 接着说，会送到标签上原来的会话，项目列表里那条对话收不到。
    #[test]
    fn cli_exit_stops_only_when_the_grok_process_is_gone() {
        assert!(cli_exit_should_stop(true, Some(false)));
        assert!(!cli_exit_should_stop(true, Some(true)));
        assert!(!cli_exit_should_stop(true, None));
        assert!(!cli_exit_should_stop(false, Some(false)));
    }

    #[test]
    fn grok_workspace_claim_rejects_host_output_cli_cwd() {
        let wait = WaitState::default();
        let release = r"C:\lcc\workspace\empty\linger\src-tauri\target\release";
        wait.register_connection("host".into(), Some(release.into()), None);
        let mut request = wait_request("r-host", "mcp-1-1");
        request.mcp_client = Some("cursor".into());
        assert_eq!(
            grok_workspace_claim(
                &wait,
                "host",
                &request,
                WorkspaceClaim::Reported(release.into()),
            ),
            WorkspaceClaim::Reported(release.into()),
            "Cursor 不走 Grok 的目录规则"
        );

        request.mcp_client = Some("grok".into());
        request.grok_session_id = Some("definitely-missing-grok-cli-cwd".into());
        assert_eq!(
            grok_workspace_claim(
                &wait,
                "host",
                &request,
                WorkspaceClaim::Reported(release.into()),
            ),
            WorkspaceClaim::Unknown,
            "编译产物即使已经在主张里也不能升成权威章"
        );
        request.grok_session_id = None;
        assert_eq!(
            grok_workspace_claim(&wait, "host", &request, WorkspaceClaim::Unknown),
            WorkspaceClaim::Unknown,
            "连接 cwd 落在编译产物上时保持未知"
        );

        let project = std::env::temp_dir().join(format!(
            "linger-grok-claim-conn-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&project).unwrap();
        wait.register_connection(
            "proj".into(),
            Some(project.to_string_lossy().into_owned()),
            None,
        );
        let claimed = grok_workspace_claim(&wait, "proj", &request, WorkspaceClaim::Unknown);
        match claimed {
            WorkspaceClaim::Authoritative(path) => {
                assert!(
                    path.to_ascii_lowercase().contains("linger-grok-claim-conn"),
                    "没有 CLI 目录时，验过的进程 cwd 仍可盖章: {path}"
                );
            }
            other => panic!("真项目目录该当权威章: {other:?}"),
        }
        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn a_wait_from_another_grok_session_does_not_hijack_the_tab() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-grok-hijack-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();
        let workspace =
            WorkspaceClaim::Authoritative("C:/lcc/workspace/activation-code-admin".into());

        let mut first = wait_request("r-1", "mcp-36568-1");
        first.mcp_client = Some("grok".into());
        first.grok_session_id = Some("grok-hijack-first-no-local-history".into());
        first.message = "兑换页只展示原始行".into();
        first.prompt = first.message.clone();
        persist_wait_request_to_store(&store, &wait, &first, &workspace, true).unwrap();

        let mut second = wait_request("r-2", "mcp-36568-1");
        second.mcp_client = Some("grok".into());
        second.grok_session_id = Some("grok-hijack-second-no-local-history".into());
        second.message = "多类型账号池方案已定".into();
        second.prompt = second.message.clone();
        let refused = persist_wait_request_to_store(&store, &wait, &second, &workspace, true);
        let reason = refused.expect_err("另一条 Grok 会话必须被拒");
        assert!(
            reason.contains("grok-hijack-first-no-local-history")
                && reason.contains("grok-hijack-second-no-local-history")
                && reason.contains("without the 'sessionId'"),
            "报错要说清两条会话、以及下次别带 sessionId: {reason}"
        );

        let snapshot = store.snapshot();
        let session = &snapshot.sessions.sessions[0];
        assert_eq!(session.messages.len(), 1, "被拒的等待不该写进这条标签");
        assert_eq!(
            session.extra.get("grokSessionId").and_then(Value::as_str),
            Some("grok-hijack-first-no-local-history")
        );

        let mut same = wait_request("r-3", "mcp-36568-1");
        same.mcp_client = Some("grok".into());
        same.grok_session_id = Some("grok-hijack-first-no-local-history".into());
        same.message = "还是这一条".into();
        same.prompt = same.message.clone();
        persist_wait_request_to_store(&store, &wait, &same, &workspace, true)
            .expect("同一条 Grok 会话可以继续用这个标签");
        let snapshot = store.snapshot();
        assert_eq!(snapshot.sessions.sessions[0].messages.len(), 1, "同一回合的 Grok 答复原位更新");
        assert_eq!(snapshot.sessions.sessions[0].messages.last().unwrap().body, "还是这一条");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_grok_wait_stays_out_of_another_clients_session() {
        let (store, dir) = temp_store("client-isolation");
        let wait = WaitState::default();

        let mut claude = wait_request("r-claude", "mcp-9-1");
        claude.mcp_client = Some("claude".into());
        claude.message = "这是 Claude".into();
        claude.prompt = claude.message.clone();
        persist_wait_request_to_store(&store, &wait, &claude, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert_eq!(
            store.snapshot().sessions.sessions[0]
                .extra
                .get("platform")
                .and_then(Value::as_str),
            Some("claude")
        );

        let mut crossed = wait_request("r-cross", "mcp-9-1");
        crossed.mcp_client = Some("grok".into());
        crossed.grok_session_id = None;
        crossed.message = "不该写进 Claude".into();
        crossed.prompt = crossed.message.clone();
        let refused = persist_wait_request_to_store(
            &store,
            &wait,
            &crossed,
            &WorkspaceClaim::Unknown,
            true,
        );
        let reason = refused.expect_err("Grok 等待不能写进 Claude 会话");
        assert!(
            reason.contains("belongs to claude") && reason.contains("from grok"),
            "报错要写明两个客户端: {reason}"
        );
        assert_eq!(
            store.snapshot().sessions.sessions[0].messages.len(),
            1,
            "被拒的等待不写气泡"
        );

        let mut repair = wait_request("r-repair", "mcp-9-1");
        repair.mcp_client = Some("claude".into());
        repair.grok_session_id = Some("01a14c97-cd7f-7493-9ab4-69d21221d676".into());
        repair.message = "其实是 Grok".into();
        repair.prompt = repair.message.clone();
        persist_wait_request_to_store(&store, &wait, &repair, &WorkspaceClaim::Unknown, true)
            .expect("带 Grok 会话号的等待把误盖的 Claude 章改回来");
        let session = &store.snapshot().sessions.sessions[0];
        assert_eq!(
            session.extra.get("platform").and_then(Value::as_str),
            Some("grok")
        );
        assert_eq!(session.messages.len(), 2);

        let mut owned = wait_request("r-owned", "claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        owned.mcp_client = Some("claude".into());
        owned.grok_session_id = Some("01a14c97-cd7f-7493-9ab4-69d21221d676".into());
        owned.message = "不能改 Claude 自己的号".into();
        owned.prompt = owned.message.clone();
        let owned_refused = persist_wait_request_to_store(
            &store,
            &wait,
            &owned,
            &WorkspaceClaim::Unknown,
            true,
        );
        assert!(
            owned_refused.is_err(),
            "claude- 前缀不能被 Grok 会话号改成 Grok"
        );
        assert!(
            store
                .snapshot()
                .sessions
                .sessions
                .iter()
                .all(|session| session.id != "claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"),
            "被拒时不新建这条 Claude 会话"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_grok_wait_lands_on_the_sidebar_row_already_bound_to_that_cli_session() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-grok-retarget-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();
        let workspace = WorkspaceClaim::Authoritative("C:/lcc/workspace/empty/linger".into());
        let mut first = wait_request("r-1", "mcp-40292-1");
        first.mcp_client = Some("grok".into());
        first.grok_session_id = Some("grok-retarget-not-on-disk".into());
        first.message = "已经发到线上".into();
        first.prompt = first.message.clone();
        persist_wait_request_to_store(&store, &wait, &first, &workspace, true).unwrap();

        let mut minted = wait_request("r-2", "mcp-99999-1");
        minted.mcp_client = Some("grok".into());
        minted.grok_session_id = Some("grok-retarget-not-on-disk".into());
        minted.message = "还是这一条会话".into();
        minted.prompt = minted.message.clone();
        retarget_grok_wait_to_bound_session(&store, &mut minted);
        assert_eq!(minted.session_id, "mcp-40292-1");
        assert_eq!(minted.composer_id, None);

        let mut other = wait_request("r-3", "mcp-99999-2");
        other.mcp_client = Some("grok".into());
        other.grok_session_id = Some("01a0-nobody".into());
        retarget_grok_wait_to_bound_session(&store, &mut other);
        assert_eq!(other.session_id, "mcp-99999-2", "没有绑定行时不猜");

        store
            .mutate_sessions(|sessions| {
                let mut clone = sessions.sessions[0].clone();
                clone.id = "mcp-8-8".into();
                sessions.sessions.push(clone);
            })
            .unwrap();
        let mut ambiguous = wait_request("r-4", "mcp-1-1");
        ambiguous.mcp_client = Some("grok".into());
        ambiguous.grok_session_id = Some("grok-retarget-not-on-disk".into());
        retarget_grok_wait_to_bound_session(&store, &mut ambiguous);
        assert_eq!(
            ambiguous.session_id, "mcp-1-1",
            "两行绑同一个 CLI 会话时不猜"
        );

        let _ = fs::remove_dir_all(dir);
    }

    /// 对话已经按 composer 盖了 linger 的权威章：MCP 进程报来闲鱼路径不能拒，也不能改章。
    #[test]
    fn an_authoritative_stamp_accepts_a_mismatched_reported_wait() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-auth-vs-reported-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();

        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-1", "mcp-19756-7"),
            &WorkspaceClaim::Authoritative("C:/lcc/workspace/empty/linger".into()),
            true,
        )
        .unwrap();
        assert!(store.session_workspace_is_authoritative("mcp-19756-7"));

        let mut next = wait_request("r-2", "mcp-19756-7");
        next.message = "下一轮不同的答复".into();
        persist_wait_request_to_store(
            &store,
            &wait,
            &next,
            &WorkspaceClaim::Reported("C:/lcc/workspace/xianyu-automatic-delivery".into()),
            true,
        )
        .expect("权威章对上报路径不该拒");
        assert_eq!(
            store.session_workspace("mcp-19756-7").as_deref(),
            Some("C:/lcc/workspace/empty/linger"),
            "上报路径不得改写权威章"
        );
        let snapshot = store.snapshot();
        assert_eq!(
            snapshot.sessions.sessions[0].messages.len(),
            2,
            "第二条等待要落盘"
        );

        let _ = fs::remove_dir_all(dir);
    }

    /// 右下角那张卡上写的东西，必须和它点进去之后看到的一致：标题取会话**改名之后**
    /// 的那个（`apply_wait_title` 就在同一次调用里改的），归属取盖完章的那个。
    ///
    /// 顺序错了的表现很隐蔽——卡片写着 `mcp-42-1`、点进去侧栏却是「重构订单模块」，
    /// 用户会以为点错了会话。
    #[test]
    fn a_reply_notice_carries_the_settled_title_and_workspace() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-notice-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();

        let mut request = wait_request("r-1", "mcp-42-1");
        request.title = Some("重构订单模块".into());
        request.message = "第一行\n第二行".into();
        persist_wait_request_to_store(
            &store,
            &wait,
            &request,
            &WorkspaceClaim::Reported("C:/ws/alpha".into()),
            true,
        )
        .unwrap();

        let notice = reply_notice_from_store(&store, &request);
        assert_eq!(notice["sessionId"], "mcp-42-1");
        assert_eq!(notice["title"], "重构订单模块", "取的是落定之后的标题");
        assert_eq!(notice["workspace"], "C:/ws/alpha");
        assert_eq!(notice["body"], "第一行 第二行", "换行压成空格");
        assert!(notice["ts"].as_i64().is_some_and(|ts| ts > 0));

        // 正文是 Markdown 原文：通知里要去掉记号（2026-09-08 用户截图里出现过 `## ` 与 `**`）。
        let mut marked = wait_request("r-3", "mcp-42-3");
        marked.message = "## 真浏览器扫码授权已上线\n\n**已完成**\n- 服务器就位".into();
        persist_wait_request_to_store(&store, &wait, &marked, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert_eq!(
            reply_notice_from_store(&store, &marked)["body"],
            "真浏览器扫码授权已上线 已完成 · 服务器就位",
            "弹框与手机推送共用的正文不该带 Markdown 记号"
        );

        // 没盖过章的会话：归属留 null，前端据此不显示副标题，而不是显示 "undefined"。
        let plain = wait_request("r-2", "mcp-42-2");
        persist_wait_request_to_store(&store, &wait, &plain, &WorkspaceClaim::Unknown, true)
            .unwrap();
        let notice = reply_notice_from_store(&store, &plain);
        assert!(notice["workspace"].is_null());
        assert_eq!(notice["title"], "mcp-42-2", "没有标题就退回会话 id");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reply_notice_keeps_message_identity_across_replays() {
        let (store, dir) = temp_store("notice-replay-identity");
        let wait = WaitState::default();
        let first = wait_request("r-first", "s-notice");
        let message_id =
            persist_wait_request_to_store(&store, &wait, &first, &WorkspaceClaim::Unknown, true)
                .unwrap()
                .unwrap();
        let notice = reply_notice_from_store(&store, &first);
        assert_eq!(notice["messageId"], message_id);

        let replay = wait_request("r-replay", "s-notice");
        persist_wait_request_to_store(&store, &wait, &replay, &WorkspaceClaim::Unknown, false)
            .unwrap();
        assert_eq!(reply_notice_from_store(&store, &replay)["messageId"], message_id);
        store
            .op_append_message("s-notice", "assistant".into(), "⏳ 保活进度".into(), true)
            .unwrap();
        assert_eq!(reply_notice_from_store(&store, &replay)["messageId"], message_id);

        // 新一轮回答即使正文相同，也不能被已读去重误吞。
        store
            .op_append_message("s-notice", "user".into(), "再答一遍".into(), true)
            .unwrap();
        let next = wait_request("r-next", "s-notice");
        let next_id =
            persist_wait_request_to_store(&store, &wait, &next, &WorkspaceClaim::Unknown, true)
                .unwrap()
                .unwrap();
        assert_ne!(next_id, message_id);
        assert_eq!(reply_notice_from_store(&store, &next)["messageId"], next_id);
        let _ = fs::remove_dir_all(dir);
    }

    /// 正文压成一行再截断，且按字符切——按字节切中文会切出半个字符，`String` 当场 panic。
    #[test]
    fn a_reply_notice_body_is_flattened_and_cut_by_characters() {
        assert_eq!(
            one_line("  前后留白\n\t中间换行  ", 160),
            "前后留白 中间换行"
        );

        let long = "汉".repeat(REPLY_NOTICE_BODY_MAX + 40);
        let cut = one_line(&long, REPLY_NOTICE_BODY_MAX);
        assert_eq!(
            cut.chars().count(),
            REPLY_NOTICE_BODY_MAX + 1,
            "截断加省略号"
        );
        assert!(cut.ends_with('…'));

        // 正好卡在上限：不加省略号。
        let exact = "汉".repeat(REPLY_NOTICE_BODY_MAX);
        assert_eq!(one_line(&exact, REPLY_NOTICE_BODY_MAX), exact);
    }

    /// 存量会话没有章、连接也可能报不出工作区。任一边未知就必须放行，
    /// 否则升级当天所有老会话集体失灵。
    #[test]
    fn an_unstamped_session_or_an_unknown_workspace_still_goes_through() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-unknownws-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();

        // 老会话：有消息、没有章。
        store
            .op_append_message("legacy", "assistant".into(), "旧的".into(), true)
            .unwrap();
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-1", "legacy"),
            &WorkspaceClaim::Reported("C:/ws/alpha".into()),
            true,
        )
        .expect("没盖过章的会话不该被拒，正好借这条等待补上");
        assert_eq!(
            store.session_workspace("legacy").as_deref(),
            Some("C:/ws/alpha"),
            "顺手补章"
        );

        // 反过来：会话有章，连接报不出工作区。
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-2", "legacy"),
            &WorkspaceClaim::Unknown,
            true,
        )
        .expect("判据缺一半时不能拒真投递");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn grok_one_turn_keeps_the_latest_reply_and_does_not_copy_it_under_the_user() {
        let (store, dir) = temp_store("grok-one-reply");
        let wait = WaitState::default();
        let assistants = |store: &crate::store::Store| {
            store
                .read(|data| {
                    data.sessions
                        .sessions
                        .iter()
                        .find(|session| session.id == "mcp-9-7")
                        .map(|session| {
                            session
                                .messages
                                .iter()
                                .filter(|message| message.role == "assistant")
                                .map(|message| message.body.clone())
                                .collect::<Vec<_>>()
                        })
                })
                .unwrap_or_default()
        };
        let draft = |id: &str, text: &str| {
            let mut request = wait_request(id, "mcp-9-7");
            request.mcp_client = Some("grok".into());
            request.message = text.into();
            request.prompt = text.into();
            request
        };
        let first = draft("r-1", "第一稿");
        assert!(!repeats_last_assistant_bubble_in_store(&store, &first));
        persist_wait_request_to_store(&store, &wait, &first, &WorkspaceClaim::Unknown, true)
            .unwrap();
        let second = draft("r-2", "第二稿");
        assert!(repeats_last_assistant_bubble_in_store(&store, &second));
        persist_wait_request_to_store(&store, &wait, &second, &WorkspaceClaim::Unknown, false)
            .unwrap();
        let again = draft("r-3", "第一稿");
        assert!(repeats_last_assistant_bubble_in_store(&store, &again));
        persist_wait_request_to_store(&store, &wait, &again, &WorkspaceClaim::Unknown, false)
            .unwrap();
        assert_eq!(assistants(&store), vec!["第二稿".to_string()]);
        store
            .op_append_message("mcp-9-7", "user".into(), "新问题".into(), true)
            .unwrap();
        let echo = draft("r-4", "第二稿");
        assert!(repeats_last_assistant_bubble_in_store(&store, &echo));
        persist_wait_request_to_store(&store, &wait, &echo, &WorkspaceClaim::Unknown, false)
            .unwrap();
        assert_eq!(
            assistants(&store),
            vec!["第二稿".to_string()],
            "用户发过之后，上面那条答复不再抄到下面"
        );
        let fresh = draft("r-5", "新的答复");
        assert!(!repeats_last_assistant_bubble_in_store(&store, &fresh));
        persist_wait_request_to_store(&store, &wait, &fresh, &WorkspaceClaim::Unknown, true)
            .unwrap();
        assert_eq!(
            assistants(&store),
            vec!["第二稿".to_string(), "新的答复".to_string()]
        );
        let _ = fs::remove_dir_all(dir);
    }

    /// 文件镜像先把答复写进聊天，随后到来的第一次等待会被判成「不再写第二条气泡」。
    /// 那只挡气泡。未读点、右下角提醒、提示音仍要叫；只有暂存或待发队列已经替用户回掉才不叫。
    #[test]
    fn the_first_wait_is_announced_even_when_the_bubble_was_already_written() {
        let (store, dir) = temp_store("grok-first-wait-announce");
        let mut request = wait_request("r-1", "mcp-9-8");
        request.mcp_client = Some("grok".into());
        request.message = "答复在文件里".into();
        request.prompt = request.message.clone();
        store
            .op_append_message("mcp-9-8", "user".into(), "问".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-9-8", "assistant".into(), "答复在文件里".into(), true)
            .unwrap();
        assert!(
            repeats_last_assistant_bubble_in_store(&store, &request),
            "文件线程先落下的气泡仍然不该再写一条"
        );
        assert!(
            should_announce_reply(false, false),
            "第一次挂上等待仍要点未读、弹提醒、响一声"
        );
        assert!(!should_announce_reply(true, false), "暂存已经替用户回掉");
        assert!(!should_announce_reply(false, true), "待发队列已经替用户回掉");
        let _ = fs::remove_dir_all(dir);
    }

    fn wait_request(request_id: &str, session_id: &str) -> WaitRequest {
        WaitRequest {
            execution_report: None,
            decision: None,
            request_id: request_id.into(),
            session_id: session_id.into(),
            composer_id: None,
            message: "Need input?".into(),
            prompt: "Need input?".into(),
            title: None,
            followups: Vec::new(),
            images: Vec::new(),
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: None,
            grok_session_id: None,
            tool_call_id: None,
        }
    }

    /// 2026-09-07 真机：桥接把 A 对话空闲下来的号 S 复用给 B 对话的首条等待，身份认出 B 的
    /// composer 后整条并入，A 的十条历史与标题一起进了 B 的会话。收编必须分两种：号上只有这条
    /// 等待自己 → 整条并入（临时标签消失）；号上还有别的 → 只搬这一条，A 原地不动。
    #[test]
    fn late_identity_moves_only_its_own_message_when_the_slot_carries_another_conversation() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-shared-slot-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();

        // A 对话在号 S 上已经聊了两轮，有自己的标题。
        for body in ["A 第一轮", "A 第二轮"] {
            store
                .op_append_message("mcp-7-1", "assistant".into(), body.into(), true)
                .unwrap();
        }
        store.op_rename("mcp-7-1", "A 的标题".into()).unwrap();
        // B 对话的首条等待落在了同一个号上（对话流已为 B 的 composer 预建了带首句的会话）。
        store
            .op_append_message("composer-b", "user".into(), "你好".into(), true)
            .unwrap();
        store
            .op_set_provisional_title("composer-b", "你好".into())
            .unwrap();
        store.op_mark_seed_pending("composer-b", 1_000).unwrap();
        let mut request = wait_request("r-b", "mcp-7-1");
        request.message = "你好！我是编码助手".into();
        request.title = Some("你好 · 新会话".into());
        let message_id =
            persist_wait_request_to_store(&store, &wait, &request, &WorkspaceClaim::Unknown, true)
                .unwrap()
                .expect("落盘要交出消息 id");

        adopt_into_composer_session(
            &store,
            "mcp-7-1",
            "composer-b",
            Some(&message_id),
            request.title.as_deref(),
        );

        let b = store
            .read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == "composer-b")
                    .cloned()
            })
            .unwrap();
        assert_eq!(
            b.messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["你好", "你好！我是编码助手"],
            "B 的会话只多了 B 自己这一条"
        );
        assert_eq!(b.title, "你好 · 新会话", "占位标题让位给等待带来的标题");
        assert_eq!(b.seed_pending_since, None, "agent 到过了，预建标摘掉");
        let a = store
            .read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == "mcp-7-1")
                    .cloned()
            })
            .unwrap();
        assert_eq!(a.title, "A 的标题", "A 的标题不动");
        assert_eq!(
            a.messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["A 第一轮", "A 第二轮"],
            "A 的历史原地不动、号也还在"
        );

        // 全新的临时号上只有这条等待自己：仍是整条并入，临时标签消失。
        let mut lone = wait_request("r-c", "mcp-7-2");
        lone.title = Some("C 的标题".into());
        let lone_id =
            persist_wait_request_to_store(&store, &wait, &lone, &WorkspaceClaim::Unknown, true)
                .unwrap()
                .expect("落盘要交出消息 id");
        adopt_into_composer_session(
            &store,
            "mcp-7-2",
            "composer-c",
            Some(&lone_id),
            lone.title.as_deref(),
        );
        assert!(!store.knows_session("mcp-7-2"), "临时标签被整条收编掉");
        let c = store
            .read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == "composer-c")
                    .cloned()
            })
            .unwrap();
        assert_eq!(c.messages.len(), 1);
        assert_eq!(c.title, "C 的标题");

        let _ = fs::remove_dir_all(dir);
    }

    /// 用户正在回复某个会话时，别的会话（含 MCP 换 pid 后凭空多出来的
    /// `mcp-<pid>` 会话）来的等待不得把活动会话抢走——抢走之后用户切回原会话发送，
    /// `resolve_front(activeSessionId)` 就匹配不到，前端会弹
    /// 「发送失败：当前没有可匹配的等待」。
    #[test]
    fn wait_request_does_not_steal_focus_from_a_busy_session() {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-focus-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();

        // s-a 是活动会话，且正等着用户回复。
        store
            .op_append_message("s-a", "assistant".into(), "hi".into(), true)
            .unwrap();
        store.op_set_active(Some("s-a".into())).unwrap();
        wait.enqueue(wait_request("r-a", "s-a"), None, None);

        // s-b 的等待照常落盘建会话，但不能改活动会话。
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-b", "s-b"),
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        let snapshot = store.snapshot();
        assert_eq!(snapshot.sessions.active_session_id.as_deref(), Some("s-a"));
        assert!(snapshot.sessions.sessions.iter().any(|s| s.id == "s-b"));

        // s-a 被回复完（名下没有 pending）也不跟过去——人还停在 A。
        wait.resolve_front("s-a", "answer".into(), Vec::new());
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-b2", "s-b"),
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        assert_eq!(
            store.snapshot().sessions.active_session_id.as_deref(),
            Some("s-a")
        );

        // 活动会话被删进回收站后也不该赖在上面。
        wait.enqueue(wait_request("r-b2", "s-b"), None, None);
        store.op_set_active(Some("gone".into())).unwrap();
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-c", "s-c"),
            &WorkspaceClaim::Unknown,
            true,
        )
        .unwrap();
        assert_eq!(
            store.snapshot().sessions.active_session_id.as_deref(),
            Some("s-c")
        );

        let _ = fs::remove_dir_all(dir);
    }

    fn temp_store(tag: &str) -> (crate::store::Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "linger-bridge-{tag}-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        (crate::store::Store::load(dir.clone()), dir)
    }

    /// Cursor 对话流带来一条 Linger 不认识的对话：预建（用户那句、占位标题、章、回复中、
    /// 预建标）；已认识的（活动列表或回收站里）一律不动。
    #[test]
    fn a_stream_frame_seeds_an_unknown_session_but_leaves_known_and_recycled_ones_alone() {
        let (store, dir) = temp_store("seed-unknown");
        let wait = WaitState::default();
        let id = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

        assert!(seed_if_unknown(
            &store,
            &wait,
            id,
            "帮我把登录页改成深色\n第二行",
            &[],
            Some("C:/w/hellome"),
            5_000
        )
        .unwrap());
        let session = store
            .read(|d| d.sessions.sessions.iter().find(|s| s.id == id).cloned())
            .expect("预建的会话");
        assert_eq!(session.messages.len(), 1);
        assert_eq!(session.messages[0].role, "user");
        assert_eq!(
            session.messages[0].body, "帮我把登录页改成深色\n第二行",
            "原话进消息"
        );
        assert_eq!(session.title, "帮我把登录页改成深色");
        assert!(session.title_provisional);
        assert_eq!(session.workspace.as_deref(), Some("C:/w/hellome"));
        assert_eq!(
            session.seed_pending_since,
            Some(5_000),
            "从流来的才进空闲回收名单"
        );
        assert_eq!(
            wait.snapshot(None)["sessionRuntimeStatuses"][id]["status"],
            "replying"
        );

        // 同一条对话的下一帧：会话已存在，什么都不做。
        assert!(
            !seed_if_unknown(&store, &wait, id, "帮我把登录页改成深色", &[], None, 6_000).unwrap()
        );
        assert_eq!(
            store.read(|d| d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.messages.len())),
            Some(1)
        );

        // 用户删进回收站：对面还在滚也不重建。
        assert!(store.op_delete_session(id).unwrap());
        assert!(
            !seed_if_unknown(&store, &wait, id, "帮我把登录页改成深色", &[], None, 7_000).unwrap()
        );
        assert!(store.read(|d| d.sessions.sessions.iter().all(|s| s.id != id)));

        let _ = fs::remove_dir_all(dir);
    }

    /// 门禁：窗口的工作区里得有一个装了 `.cursor/rules/linger.mdc`；空窗口一律不算。
    #[test]
    fn only_windows_on_a_linger_managed_workspace_pass_the_seed_gate() {
        let root = std::env::temp_dir().join(format!(
            "linger-bridge-seed-gate-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let managed = root.join("managed");
        let plain = root.join("plain");
        fs::create_dir_all(managed.join(".cursor").join("rules")).unwrap();
        fs::create_dir_all(&plain).unwrap();
        fs::write(
            managed.join(".cursor").join("rules").join("linger.mdc"),
            "rule",
        )
        .unwrap();

        let managed_path = managed.to_string_lossy().to_string();
        let plain_path = plain.to_string_lossy().to_string();
        assert!(any_workspace_is_linger_managed(std::slice::from_ref(
            &managed_path
        )));
        assert!(!any_workspace_is_linger_managed(std::slice::from_ref(
            &plain_path
        )));
        assert!(
            any_workspace_is_linger_managed(&[plain_path, managed_path]),
            "多根工作区任一根装了规则即通过"
        );
        assert!(!any_workspace_is_linger_managed(&[]), "空窗口 / 心跳没到");
        assert!(!any_workspace_is_linger_managed(&[
            "Z:/definitely/not/here".to_string()
        ]));

        let _ = fs::remove_dir_all(root);
    }

    fn write_linger_rule(root: &Path) {
        fs::create_dir_all(root.join(".cursor").join("rules")).unwrap();
        fs::write(
            root.join(".cursor").join("rules").join("linger.mdc"),
            "rule",
        )
        .unwrap();
    }

    /// 预建盖章：反查优先；落空时心跳里恰好一条托管路径才盖；0 或 ≥2 不猜。
    #[test]
    fn seed_workspace_stamp_prefers_lookup_and_only_uses_a_unique_managed_heartbeat() {
        let root = std::env::temp_dir().join(format!(
            "linger-bridge-seed-stamp-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let one = root.join("one");
        let two = root.join("two");
        let plain = root.join("plain");
        write_linger_rule(&one);
        write_linger_rule(&two);
        fs::create_dir_all(&plain).unwrap();
        let one_path = crate::commands::normalize_path(&one);
        let two_path = crate::commands::normalize_path(&two);
        let plain_path = crate::commands::normalize_path(&plain);

        assert_eq!(
            seed_workspace_stamp(None, std::slice::from_ref(&one_path)).as_deref(),
            Some(one_path.as_str()),
            "反查空 + 唯一托管 → 盖心跳"
        );
        assert_eq!(
            seed_workspace_stamp(None, &[plain_path.clone(), one_path.clone()]).as_deref(),
            Some(one_path.as_str()),
            "未托管路径不占名额"
        );
        assert_eq!(
            seed_workspace_stamp(None, &[one_path.clone(), two_path.clone()]),
            None,
            "两条托管不猜"
        );
        assert_eq!(
            seed_workspace_stamp(None, std::slice::from_ref(&plain_path)),
            None,
            "没有托管路径不盖"
        );
        assert_eq!(
            seed_workspace_stamp(Some("C:/from/headers"), std::slice::from_ref(&two_path))
                .as_deref(),
            Some("C:/from/headers"),
            "反查命中不用心跳"
        );
        assert_eq!(
            seed_workspace_stamp(Some("  "), std::slice::from_ref(&one_path)).as_deref(),
            Some(one_path.as_str()),
            "反查空白当作落空"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rank_workspace_claim_prefers_composer_then_unique_managed() {
        assert_eq!(
            rank_workspace_claim(
                Some("C:/from/headers".into()),
                Some("C:/heartbeat".into()),
                Some("C:/reported".into())
            ),
            WorkspaceClaim::Authoritative("C:/from/headers".into())
        );
        assert_eq!(
            rank_workspace_claim(
                None,
                Some("C:/ws/linger".into()),
                Some("C:/reported".into())
            ),
            WorkspaceClaim::Authoritative("C:/ws/linger".into())
        );
        assert_eq!(
            rank_workspace_claim(None, None, Some("C:/reported".into())),
            WorkspaceClaim::Reported("C:/reported".into())
        );
        assert_eq!(
            rank_workspace_claim(None, None, None),
            WorkspaceClaim::Unknown
        );
    }

    #[test]
    fn a_unique_managed_claim_stamps_a_minted_wait_authoritatively() {
        let (store, dir) = temp_store("stamp-unique-managed");
        let wait = WaitState::default();
        let claim = rank_workspace_claim(
            None,
            Some("C:/ws/linger".into()),
            Some("C:/reported".into()),
        );
        persist_wait_request_to_store(
            &store,
            &wait,
            &wait_request("r-stamp", "mcp-2-1"),
            &claim,
            true,
        )
        .unwrap();
        assert!(
            store.session_workspace_is_authoritative("mcp-2-1"),
            "唯一托管路径盖权威章，临时号第一帧进组"
        );
        assert_eq!(
            store.session_workspace("mcp-2-1").as_deref(),
            Some("C:/ws/linger")
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn two_managed_heartbeat_paths_do_not_promote_a_reported_claim() {
        let root = std::env::temp_dir().join(format!(
            "linger-bridge-two-managed-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let one = root.join("one");
        let two = root.join("two");
        write_linger_rule(&one);
        write_linger_rule(&two);
        let one_path = crate::commands::normalize_path(&one);
        let two_path = crate::commands::normalize_path(&two);
        assert_eq!(
            unique_linger_managed_path(&[one_path, two_path]),
            None,
            "两条托管不升权威"
        );
        assert_eq!(
            rank_workspace_claim(None, None, Some("C:/reported".into())),
            WorkspaceClaim::Reported("C:/reported".into())
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_late_seed_adopts_the_only_minted_wait() {
        let (store, dir) = temp_store("late-seed-adopt");
        let wait = WaitState::default();
        let real = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let mut minted = wait_request("r-late-seed", "mcp-1-1");
        minted.message = "邮箱凭证接收".into();
        minted.title = Some("邮箱凭证接收".into());
        persist_wait_request_to_store(&store, &wait, &minted, &WorkspaceClaim::Unknown, true)
            .unwrap();
        wait.enqueue(minted, None, None);

        assert!(seed_if_unknown(
            &store,
            &wait,
            real,
            "用户刚问的那句",
            &[],
            Some("C:/ws/linger"),
            2_000
        )
        .unwrap());

        let queued = wait.queued_waits();
        assert_eq!(queued.len(), 1);
        assert_eq!(
            queued[0].session_id, "mcp-1-1",
            "生产停用晚到预建收编 minted，等待仍在原铸号"
        );
        assert!(store.knows_session("mcp-1-1"), "临时号不得被预建吃掉");
        assert!(store.knows_session(real), "预建自己仍在");
        let _ = fs::remove_dir_all(dir);
    }

    /// 桌面新开未托管仓库：预建前补写规则，门禁随后能过。空窗口仍不过。
    #[test]
    fn seed_gate_passes_after_auto_writing_a_plain_workspace() {
        let root = std::env::temp_dir().join(format!(
            "linger-bridge-seed-autowrite-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let plain = root.join("plain");
        fs::create_dir_all(&plain).unwrap();
        let plain_path = crate::commands::normalize_path(&plain);

        assert!(
            !any_workspace_is_linger_managed(std::slice::from_ref(&plain_path)),
            "写入前不算托管"
        );
        assert_eq!(
            crate::commands::ensure_rules_for_open_workspaces(std::slice::from_ref(&plain_path)),
            1
        );
        assert!(
            any_workspace_is_linger_managed(std::slice::from_ref(&plain_path)),
            "补写后预建门禁应放行"
        );
        assert!(!any_workspace_is_linger_managed(&[]), "空窗口仍不预建");

        let _ = fs::remove_dir_all(root);
    }

    /// 空闲时钟：忙着（回复中 / 有等待 / 正被看着）不走表；停下来要满整个窗口才收，
    /// 收过的从表里移除，不会下一拍再收一次。
    #[test]
    fn an_idle_seed_is_recycled_only_after_the_full_window() {
        let mut clock = SeedIdleClock::default();
        let pending = vec!["a".to_string(), "b".to_string()];
        let t0 = 1_000_000;

        // a 在忙、b 停着：b 起表，a 不起。
        assert!(clock.due(&pending, |id| id == "a", t0).is_empty());
        assert!(
            clock
                .due(&pending, |id| id == "a", t0 + SEED_IDLE_RECYCLE_MS - 1)
                .is_empty(),
            "差一毫秒不收"
        );
        assert_eq!(
            clock.due(&pending, |id| id == "a", t0 + SEED_IDLE_RECYCLE_MS),
            vec!["b"]
        );
        // 收掉的会话进了回收站，下一拍的名单里就没有它了。
        let pending = vec!["a".to_string()];
        assert!(
            clock
                .due(&pending, |id| id == "a", t0 + SEED_IDLE_RECYCLE_MS + 1)
                .is_empty(),
            "a 仍在忙"
        );
        assert!(
            clock.idle_since.is_empty(),
            "b 收过、a 在忙：表里谁都不该有"
        );

        // a 停下来：从**这一拍**起数，不沾 b 的时间。
        let stop = t0 + SEED_IDLE_RECYCLE_MS + 5_000;
        assert!(clock.due(&pending, |_| false, stop).is_empty());
        assert!(clock
            .due(&pending, |_| false, stop + SEED_IDLE_RECYCLE_MS - 1)
            .is_empty());
        assert_eq!(
            clock.due(&pending, |_| false, stop + SEED_IDLE_RECYCLE_MS),
            vec!["a"]
        );
    }

    /// 停了一会儿又动起来（用户在 Cursor 里接着聊、DB 探针发现新气泡）→ 时钟归零，
    /// 再停要重新数满；名单里消失的 id（已收 / 已清标）不在表里赖着。
    #[test]
    fn activity_resets_the_idle_clock() {
        let mut clock = SeedIdleClock::default();
        let pending = vec!["a".to_string()];
        let t0 = 1_000_000;
        assert!(clock.due(&pending, |_| false, t0).is_empty());
        let eight_min = 8 * 60 * 1000;
        assert!(clock.due(&pending, |_| false, t0 + eight_min).is_empty());
        // 又动了：归零。
        assert!(clock
            .due(&pending, |_| true, t0 + eight_min + 1_000)
            .is_empty());
        assert!(clock.idle_since.is_empty(), "忙着的会话不该有起表时刻");
        // 再停：要从现在重新数满，光凭之前那 8 分钟不够。
        let again = t0 + eight_min + 2_000;
        assert!(clock.due(&pending, |_| false, again).is_empty());
        assert!(clock
            .due(&pending, |_| false, again + SEED_IDLE_RECYCLE_MS - 1)
            .is_empty());
        assert_eq!(
            clock.due(&pending, |_| false, again + SEED_IDLE_RECYCLE_MS),
            vec!["a"]
        );

        // 名单空了（清标 / 已收）：表里不留残余。
        clock.due(
            &["x".to_string()],
            |_| false,
            again + SEED_IDLE_RECYCLE_MS + 1,
        );
        assert_eq!(clock.idle_since.len(), 1);
        assert!(clock
            .due(&[], |_| false, again + SEED_IDLE_RECYCLE_MS + 2)
            .is_empty());
        assert!(clock.idle_since.is_empty());
    }
}
