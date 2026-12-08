//! Batch orchestration (M-C step-3): spawns one driver thread per active task,
//! wires the production `RetryTransport` (SSE bridge + live app state), and maps
//! driver outcomes back to `AutoChatState` progress. Cancellation is generation-
//! based: `AutoChatState::bump_generation` invalidates in-flight threads, so
//! pause/stop/start never leave a duplicate driver racing on the same task.

use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use super::decide::RetryCfg;
use super::driver::{run_task, DriveOutcome, DriveTask, ModelParam, RetryTransport};
use super::linger_bridge::LingerBridge;
use super::state::{AutoChatState, BatchPacing};

/// Production transport: SSE `send_command`, live `/linger/state`, real clock,
/// generation-gated stop (chunked sleep so cancellation is observed promptly).
struct LingerTransport {
    bridge: LingerBridge,
    app: AppHandle,
    state: AutoChatState,
    generation: u64,
}

impl RetryTransport for LingerTransport {
    fn send_command(&self, client_id: &str, cmd: &str, payload: Value) -> Result<Value, String> {
        self.bridge.send_command(client_id, cmd, payload, None)
    }

    fn linger_state(&self, composer_id: &str) -> Value {
        let store = self.app.state::<crate::store::Store>();
        let wait = self.app.state::<crate::wait::WaitState>();
        crate::commands::composer_evidence_state(&store, Some(&wait), composer_id)
    }

    fn now_ms(&self) -> i64 {
        crate::store::now_ms()
    }

    fn sleep(&self, ms: u64) {
        let mut left = ms;
        while left > 0 && self.state.current_generation() == self.generation {
            let step = left.min(200);
            thread::sleep(Duration::from_millis(step));
            left -= step;
        }
    }

    fn should_stop(&self, task_id: &str) -> bool {
        self.state.current_generation() != self.generation || !self.state.is_task_active(task_id)
    }

    fn on_composer_seen(&self, task_id: &str) {
        self.state.mark_mounted(task_id);
    }
}

/// Pick the SSE client to target: the task's preferred client if connected,
/// else any connected client, else none.
///
/// 只给「问谁都一样」的只读调用用（例如 `linger_list_models` 要一份模型清单）。
/// 派发走 [`resolve_target_client`]。
///
/// 两个解析器都认 `<clientId>::<workspaceId>` 的项目目标（glass 窗口的一个项目）：在线与否看
/// `::` 之前的窗口，命中时**原样**返回目标——项目那半要留给 `send_command` 塞进 `composer.create`。
pub fn resolve_client(connected: &[String], preferred: &str) -> Option<String> {
    if !preferred.is_empty() && is_connected(connected, preferred) {
        return Some(preferred.to_string());
    }
    connected.first().cloned()
}

fn is_connected(connected: &[String], target: &str) -> bool {
    let (client_id, _) = super::linger_bridge::split_target(target);
    connected.iter().any(|c| c == client_id)
}

/// 派发用的窗口解析：**用户点了哪个窗口，就只发到哪个**。
///
/// 没点（`preferred` 为空）才退回任意一个在线窗口——那是「不限窗口」的批次。
/// 点了却没连上就返回 `None`，让这条任务如实失败：SSE 断线重连最长要 30 秒
/// （见 `cursor-patch.ps1` 的 `sseBackoff`），这期间窗口靠心跳仍列在面板上。
/// 那一刻悄悄改发到别的窗口，用户会在一个他没选的工程里看到会话凭空冒出来，
/// 而面板上什么都不会说。
pub fn resolve_target_client(connected: &[String], preferred: &str) -> Option<String> {
    if preferred.is_empty() {
        return connected.first().cloned();
    }
    is_connected(connected, preferred).then(|| preferred.to_string())
}

/// Map a terminal driver outcome onto task progress and emit. `Stopped`
/// (superseded/cancelled) leaves the task untouched for a later respawn.
pub fn apply_outcome(
    state: &AutoChatState,
    app: Option<&AppHandle>,
    task_id: &str,
    outcome: &DriveOutcome,
) {
    let progress = match outcome {
        DriveOutcome::Done { composer_id, .. } => {
            state.set_task_result(task_id, "done", Some(composer_id), None)
        }
        DriveOutcome::Failed(e) => state.set_task_result(task_id, "failed", None, Some(e)),
        DriveOutcome::Stopped => return,
    };
    if let Some(app) = app {
        let _ = app.emit("auto-chat:progress", progress);
    }
}

/// 预热草稿的标题。关不掉时用户会在标签上看见它，所以得是一眼认得出是谁留下的。
const WARMUP_TITLE: &str = "Linger 预热";

/// 用一个**不提交**的空会话把 Cursor 的渲染链路撑起来，返回「到底热上没有」。
///
/// 原先的热身是让第一个真任务单独跑十秒。那一个任务照样在生成、照样计费，
/// 而它与其余 N-1 个的退款零点还不是同一个。草稿走的是 hook 里
/// `createAndSubmit(text:"", opts.submit:false)` 那条路——建一个 composer 壳子就停，
/// **一次模型调用都不产生**，而「让渲染主线程先撑起一个 composer」这件事一样做到了。
///
/// 建不出来就直接开跑：没有草稿的十秒等待什么都换不到。
///
/// `model` 空 = 不指定。它改变不了成本（草稿从不提交），改变的是「撑起来的是哪条链路」——
/// 想让预热与正式跑同一条，就把正式那个模型与 Max 档也给它。
fn warm_path<S, W>(
    send: S,
    sleep: W,
    ms: u64,
    model: &str,
    max_mode: bool,
    model_params: &[ModelParam],
) -> bool
where
    S: Fn(&str, Value) -> Result<Value, String>,
    W: Fn(u64),
{
    let created = send(
        "composer.create",
        json!({
            "text": "",
            "title": WARMUP_TITLE,
            // `submit:false` 与空 text 是两道保险：hook 只要任一成立就不会发出去。
            "options": {
                "background": true,
                "submit": false,
                "mode": "agent",
                "model": model,
                "maxMode": max_mode,
                "modelParams": model_params,
            },
        }),
    );
    let composer_id = match created {
        Ok(value) => value
            .get("composerId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        Err(e) => {
            eprintln!("[orchestrator] 预热草稿建不出来，直接开跑: {e}");
            return false;
        }
    };
    if composer_id.is_empty() {
        eprintln!("[orchestrator] 预热草稿没回 composerId，直接开跑");
        return false;
    }

    sleep(ms);

    // 关不掉也得往下走：留一个空标签，比把整批卡在这儿强。
    if let Err(e) = send("composer.delete", json!({ "composerId": composer_id })) {
        eprintln!("[orchestrator] 预热草稿没关掉 composer={composer_id}: {e}");
    }
    true
}

/// Hand tasks to `spawn` at the configured rhythm. Pure control flow: the clock, the
/// spawn and the warmup are injected so the pacing can be asserted offline.
/// `still_current` is the generation check — a superseded run must stop dispatching
/// what it hasn't sent yet.
pub fn dispatch_plan<S, W, C, U>(
    tasks: Vec<DriveTask>,
    pacing: BatchPacing,
    mut spawn: S,
    sleep: W,
    still_current: C,
    warm_up: U,
) where
    S: FnMut(DriveTask),
    W: Fn(u64),
    C: Fn() -> bool,
    U: Fn(u64),
{
    // 热身只在有人排在后面时才买得到东西：就一个任务的话，撑不撑得顺都只影响它自己，
    // 白等十秒还把它自己往后推。
    if pacing.warmup_ms > 0 && !pacing.burst && tasks.len() > 1 {
        warm_up(pacing.warmup_ms);
        if !still_current() {
            return;
        }
    }

    let last = tasks.len().saturating_sub(1);
    for (i, task) in tasks.into_iter().enumerate() {
        if !still_current() {
            return;
        }
        spawn(task);
        // 热身挪到草稿上之后，真任务之间就是清一色的等距间隔了。
        if pacing.burst || i == last {
            continue;
        }
        if pacing.launch_delay_ms > 0 {
            sleep(pacing.launch_delay_ms);
        }
    }
}

/// Spawn all active tasks of the current run as driver threads, paced per `BatchPacing`.
pub fn spawn_batch(state: &AutoChatState, bridge: &LingerBridge, app: &AppHandle, cfg: RetryCfg) {
    let generation = state.current_generation();
    let connected = bridge.connected_clients();
    let pacing = state.pacing();
    let tasks = state.drive_tasks();
    if tasks.is_empty() {
        return;
    }

    if is_instant(pacing) {
        for task in tasks {
            spawn_task(state, bridge, app, cfg, generation, &connected, task);
        }
        return;
    }

    // 预热草稿要发到**这批任务将要落地的那个窗口**：要撑的就是它的渲染主线程，
    // 发错窗口等于没热。
    let warmup_client = tasks
        .first()
        .and_then(|task| resolve_target_client(&connected, &task.client_id));
    let (warmup_model, warmup_max_mode, warmup_model_params) = state.warmup_model();

    // Anything else would hold the Tauri command open until the whole batch is out
    // (count=20 at 800 ms is 16 s), so the dispatch loop gets its own thread.
    let state_c = state.clone();
    let bridge_c = bridge.clone();
    let app_c = app.clone();
    let spawned = thread::Builder::new()
        .name("linger-dispatch".to_string())
        .spawn(move || {
            dispatch_plan(
                tasks,
                pacing,
                |task| {
                    spawn_task(
                        &state_c, &bridge_c, &app_c, cfg, generation, &connected, task,
                    )
                },
                |ms| sleep_until_superseded(&state_c, generation, ms),
                || state_c.current_generation() == generation,
                |ms| {
                    let Some(client_id) = warmup_client.as_deref() else {
                        // 一个客户端都没连上时整批本来就会失败，热身不必再报一次。
                        return;
                    };
                    warm_path(
                        |cmd, payload| bridge_c.send_command(client_id, cmd, payload, None),
                        |ms| sleep_until_superseded(&state_c, generation, ms),
                        ms,
                        &warmup_model,
                        warmup_max_mode,
                        &warmup_model_params,
                    );
                },
            );
        });
    if let Err(e) = spawned {
        eprintln!("[orchestrator] spawn dispatcher failed: {e}");
    }
}

fn is_instant(pacing: BatchPacing) -> bool {
    pacing.burst || (pacing.launch_delay_ms == 0 && pacing.warmup_ms == 0)
}

/// Chunked so a pause/stop mid-gap is noticed within 200 ms instead of a full delay.
fn sleep_until_superseded(state: &AutoChatState, generation: u64, ms: u64) {
    let mut left = ms;
    while left > 0 && state.current_generation() == generation {
        let step = left.min(200);
        thread::sleep(Duration::from_millis(step));
        left -= step;
    }
}

/// Respawn a single task (e.g. manual retry) at the current generation without
/// disturbing sibling driver threads.
pub fn respawn_task(
    state: &AutoChatState,
    bridge: &LingerBridge,
    app: &AppHandle,
    cfg: RetryCfg,
    task_id: &str,
) {
    let generation = state.current_generation();
    let connected = bridge.connected_clients();
    if let Some(task) = state.drive_tasks().into_iter().find(|t| t.id == task_id) {
        spawn_task(state, bridge, app, cfg, generation, &connected, task);
    }
}

fn spawn_task(
    state: &AutoChatState,
    bridge: &LingerBridge,
    app: &AppHandle,
    cfg: RetryCfg,
    generation: u64,
    connected: &[String],
    task: DriveTask,
) {
    let Some(client_id) = resolve_target_client(connected, &task.client_id) else {
        let reason = if task.client_id.is_empty() {
            "no_connected_client".to_string()
        } else {
            "选中的 Cursor 窗口已离线，请重新勾选目标窗口".to_string()
        };
        apply_outcome(state, Some(app), &task.id, &DriveOutcome::Failed(reason));
        return;
    };

    state.mark_dispatched(&task.id);
    let progress = state.set_task_result(&task.id, "in_progress", None, None);
    let _ = app.emit("auto-chat:progress", progress);

    let state_c = state.clone();
    let bridge_c = bridge.clone();
    let app_c = app.clone();
    let mut task_c = task;
    task_c.client_id = client_id;
    let task_id = task_c.id.clone();

    let spawned = thread::Builder::new()
        .name(format!("linger-driver-{task_id}"))
        .spawn(move || {
            let transport = LingerTransport {
                bridge: bridge_c,
                app: app_c.clone(),
                state: state_c.clone(),
                generation,
            };
            let outcome = run_task(&transport, &cfg, &task_c);
            // only record if this run is still current (else a newer run owns the task)
            if state_c.current_generation() == generation {
                apply_outcome(&state_c, Some(&app_c), &task_c.id, &outcome);
            }
        });
    if let Err(e) = spawned {
        eprintln!("[orchestrator] spawn driver failed task={task_id}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autochat::state::StartArgs;

    #[test]
    fn resolve_client_prefers_connected_preferred_then_first() {
        let connected = vec!["a".to_string(), "b".to_string()];
        assert_eq!(resolve_client(&connected, "b"), Some("b".into()));
        // preferred not connected -> first connected
        assert_eq!(resolve_client(&connected, "z"), Some("a".into()));
        // no preference -> first
        assert_eq!(resolve_client(&connected, ""), Some("a".into()));
        // nothing connected -> none
        assert_eq!(resolve_client(&[], "b"), None);
    }

    /// 派发不能「将就」：用户勾了 b 就必须落在 b 上。
    ///
    /// 面板靠心跳把窗口列出来，而 SSE 重连最长 30 秒——这期间窗口看得见、却收不了命令。
    /// 那时退回 `connected.first()` 就是把一整批会话建到另一个工程里，且面板不会报错。
    #[test]
    fn dispatch_never_silently_retargets_the_window_the_user_picked() {
        let connected = vec!["a".to_string(), "b".to_string()];
        assert_eq!(resolve_target_client(&connected, "b"), Some("b".into()));
        assert_eq!(resolve_target_client(&connected, "z"), None);
        // 没勾窗口的批次仍是「哪个都行」，老行为不变。
        assert_eq!(resolve_target_client(&connected, ""), Some("a".into()));
        assert_eq!(resolve_target_client(&[], ""), None);
    }

    /// glass 窗口的项目目标 `a::ws1`：在线看窗口 a，命中时原样返回（项目那半要留给 send_command）。
    #[test]
    fn project_targets_resolve_by_their_window_and_keep_the_project_half() {
        let connected = vec!["a".to_string()];
        assert_eq!(
            resolve_target_client(&connected, "a::ws1"),
            Some("a::ws1".into())
        );
        assert_eq!(
            resolve_target_client(&connected, "b::ws1"),
            None,
            "窗口 b 没连"
        );
        assert_eq!(resolve_client(&connected, "a::ws1"), Some("a::ws1".into()));
        assert_eq!(
            resolve_client(&connected, "b::ws1"),
            Some("a".into()),
            "只读调用退回任一在线窗口"
        );
    }

    fn fake_tasks(n: usize) -> Vec<DriveTask> {
        (0..n)
            .map(|i| DriveTask {
                id: format!("t{i}"),
                client_id: "c1".into(),
                title: format!("#{i}"),
                text: "go".into(),
                reuse_composer_id: None,
                linger_assistant_baseline: None,
                background: true,
                submit: true,
                session_mode: "agent".into(),
                model: String::new(),
                max_mode: false,
                model_params: Vec::new(),
            })
            .collect()
    }

    /// Records the interleaving of spawns and sleeps so the rhythm itself can be asserted.
    fn run_plan(
        n: usize,
        pacing: BatchPacing,
        stop_after: Option<usize>,
    ) -> (Vec<String>, Vec<u64>) {
        let (spawned, slept, _) = run_plan_full(n, pacing, stop_after);
        (spawned, slept)
    }

    /// 同上，外加「热身被调了几次、每次多久」。热身要发生在第一个真任务**之前**，
    /// 所以它进的是同一条 `spawned` 序列（记作 `warmup`），顺序本身就是断言。
    fn run_plan_full(
        n: usize,
        pacing: BatchPacing,
        stop_after: Option<usize>,
    ) -> (Vec<String>, Vec<u64>, Vec<u64>) {
        let spawned = std::cell::RefCell::new(Vec::new());
        let slept = std::cell::RefCell::new(Vec::new());
        let warmed = std::cell::RefCell::new(Vec::new());
        dispatch_plan(
            fake_tasks(n),
            pacing,
            |task| spawned.borrow_mut().push(task.id),
            |ms| slept.borrow_mut().push(ms),
            || match stop_after {
                Some(k) => spawned.borrow().len() < k,
                None => true,
            },
            |ms| {
                warmed.borrow_mut().push(ms);
                spawned.borrow_mut().push("warmup".to_string());
            },
        );
        (
            spawned.into_inner(),
            slept.into_inner(),
            warmed.into_inner(),
        )
    }

    #[test]
    fn dispatch_paces_tasks_and_skips_the_trailing_gap() {
        let pacing = BatchPacing {
            launch_delay_ms: 800,
            warmup_ms: 0,
            burst: false,
        };
        let (spawned, slept) = run_plan(3, pacing, None);
        assert_eq!(spawned, ["t0", "t1", "t2"]);
        // Two gaps for three tasks: nothing waits behind the last one.
        assert_eq!(slept, [800, 800]);
    }

    #[test]
    fn warmup_runs_before_the_first_real_task_and_leaves_the_gaps_even() {
        // 热身从「让第一个真任务单独跑十秒」改成了「先开一个不提交的草稿」。
        // 于是真任务一个都不在热身期里跑，它们之间也就是清一色的等距间隔。
        let pacing = BatchPacing {
            launch_delay_ms: 800,
            warmup_ms: 10_000,
            burst: false,
        };
        let (spawned, slept, warmed) = run_plan_full(3, pacing, None);
        assert_eq!(
            spawned,
            ["warmup", "t0", "t1", "t2"],
            "热身必须发生在第一个真任务之前，否则那个任务照样在冷链路上起"
        );
        assert_eq!(warmed, [10_000]);
        assert_eq!(slept, [800, 800], "热身挪走之后不该再有一个特殊的首间隔");
    }

    #[test]
    fn a_lone_task_is_not_made_to_wait_for_a_warmup() {
        // 就一个任务时热身撑不顺给谁看——白等十秒还把它自己往后推十秒。
        let pacing = BatchPacing {
            launch_delay_ms: 800,
            warmup_ms: 10_000,
            burst: false,
        };
        let (spawned, slept, warmed) = run_plan_full(1, pacing, None);
        assert_eq!(spawned, ["t0"]);
        assert!(warmed.is_empty(), "单任务不该热身，实际 {warmed:?}");
        assert!(slept.is_empty());
    }

    #[test]
    fn dispatch_burst_fires_everything_without_waiting() {
        let pacing = BatchPacing {
            launch_delay_ms: 800,
            warmup_ms: 10_000,
            burst: true,
        };
        let (spawned, slept, warmed) = run_plan_full(4, pacing, None);
        assert_eq!(spawned.len(), 4);
        assert!(slept.is_empty(), "burst must not sleep, got {slept:?}");
        // 齐发就是「一个都不等」，热身也在内——退款锚点那边同样按 0 算，两处得一致。
        assert!(warmed.is_empty(), "齐发不该热身，实际 {warmed:?}");
    }

    #[test]
    fn a_superseded_run_stops_right_after_the_warmup() {
        // 热身要等十秒，用户在这十秒里按停是常态。停了就一个真任务都不该再发出去。
        let pacing = BatchPacing {
            launch_delay_ms: 800,
            warmup_ms: 10_000,
            burst: false,
        };
        let spawned = std::cell::RefCell::new(Vec::new());
        let warmed = std::cell::RefCell::new(false);
        dispatch_plan(
            fake_tasks(3),
            pacing,
            |task| spawned.borrow_mut().push(task.id),
            |_| {},
            || !*warmed.borrow(),
            |_| *warmed.borrow_mut() = true,
        );
        assert!(*warmed.borrow(), "热身本身还是要发生");
        assert!(
            spawned.borrow().is_empty(),
            "热身期间被顶掉了，真任务一个都不该发，实际 {:?}",
            spawned.borrow()
        );
    }

    /// 记下 `warm_path` 发出去的命令与创建载荷，并让创建成不成功可编排。
    fn warm_with(create: Result<Value, String>) -> (Vec<String>, Vec<u64>, bool, Value) {
        warm_with_model(create, "", false, &[])
    }

    fn warm_with_model(
        create: Result<Value, String>,
        model: &str,
        max_mode: bool,
        model_params: &[ModelParam],
    ) -> (Vec<String>, Vec<u64>, bool, Value) {
        let sent = std::cell::RefCell::new(Vec::new());
        let slept = std::cell::RefCell::new(Vec::new());
        let create_payload = std::cell::RefCell::new(Value::Null);
        let warmed = warm_path(
            |cmd, payload| {
                sent.borrow_mut().push(cmd.to_string());
                match cmd {
                    "composer.create" => {
                        *create_payload.borrow_mut() = payload;
                        create.clone()
                    }
                    _ => {
                        // delete 得带上建出来的那个 id，否则关的是别人。
                        assert_eq!(payload["composerId"], json!("warm-1"));
                        Ok(json!({ "ok": true }))
                    }
                }
            },
            |ms| slept.borrow_mut().push(ms),
            10_000,
            model,
            max_mode,
            model_params,
        );
        (
            sent.into_inner(),
            slept.into_inner(),
            warmed,
            create_payload.into_inner(),
        )
    }

    #[test]
    fn the_warmup_draft_is_created_never_submitted_and_closed_again() {
        let (sent, slept, warmed, _) = warm_with(Ok(json!({ "composerId": "warm-1" })));
        assert!(warmed);
        assert_eq!(sent, ["composer.create", "composer.delete"]);
        assert_eq!(slept, [10_000]);
        // 一次 submit 都没有——这正是「热身不花钱」的全部理由。
        assert!(!sent.iter().any(|c| c == "composer.submit"));
    }

    #[test]
    fn the_warmup_draft_is_created_on_the_model_it_was_given() {
        // 预热的意义是把待会真要走的那条链路先撑起来，模型不一致就热错了链路。
        // 模型参数同理：effort 一档一条链路，热的档不对就等于没热。
        let (_, _, warmed, payload) = warm_with_model(
            Ok(json!({ "composerId": "warm-1" })),
            "claude-opus-5",
            true,
            &[ModelParam {
                id: "effort".into(),
                value: "high".into(),
            }],
        );
        assert!(warmed);
        assert_eq!(payload["options"]["model"], "claude-opus-5");
        assert_eq!(payload["options"]["maxMode"], true);
        assert_eq!(
            payload["options"]["modelParams"],
            json!([{ "id": "effort", "value": "high" }])
        );
        // 草稿永远不提交，所以选哪个模型、开不开 Max 都不产生调用；这几位只影响热的是谁。
        assert_eq!(payload["options"]["submit"], false);

        let (_, _, _, payload) = warm_with(Ok(json!({ "composerId": "warm-1" })));
        assert_eq!(payload["options"]["model"], "");
        assert_eq!(payload["options"]["maxMode"], false);
        assert_eq!(payload["options"]["modelParams"], json!([]));
    }

    #[test]
    fn a_draft_that_cant_be_created_doesnt_buy_a_ten_second_wait() {
        // 没有草稿就没有链路被撑起来，那十秒纯属让用户干等。
        let (sent, slept, warmed, _) = warm_with(Err("createComposer not available".into()));
        assert!(!warmed);
        assert_eq!(sent, ["composer.create"]);
        assert!(slept.is_empty(), "建不出来还等，实际 {slept:?}");
    }

    #[test]
    fn a_draft_without_a_composer_id_is_treated_as_not_created() {
        // hook 老版本可能什么都不回。没有 id 就关不掉它，等于白留一个标签。
        let (sent, slept, warmed, _) = warm_with(Ok(json!({ "ok": true })));
        assert!(!warmed);
        assert_eq!(sent, ["composer.create"]);
        assert!(slept.is_empty());
    }

    #[test]
    fn dispatch_stops_when_the_run_is_superseded() {
        let pacing = BatchPacing {
            launch_delay_ms: 800,
            warmup_ms: 0,
            burst: false,
        };
        // Generation bumps after two tasks are out; the remaining three never dispatch.
        let (spawned, _) = run_plan(5, pacing, Some(2));
        assert_eq!(spawned, ["t0", "t1"]);
    }

    #[test]
    fn instant_only_when_burst_or_no_delays() {
        assert!(is_instant(BatchPacing {
            launch_delay_ms: 0,
            warmup_ms: 0,
            burst: false
        }));
        assert!(is_instant(BatchPacing {
            launch_delay_ms: 800,
            warmup_ms: 0,
            burst: true
        }));
        assert!(!is_instant(BatchPacing::default()));
    }

    fn state_with_one_task() -> (AutoChatState, String) {
        let state = AutoChatState::default();
        let progress = state.start_batch(StartArgs {
            count: 1,
            selected_client_ids: vec!["c1".into()],
            command_template: Some("go".into()),
            with_retry: true,
            ..Default::default()
        });
        let id = progress["tasks"][0]["id"].as_str().unwrap().to_string();
        (state, id)
    }

    #[test]
    fn apply_outcome_done_sets_status_and_composer() {
        let (state, id) = state_with_one_task();
        apply_outcome(
            &state,
            None,
            &id,
            &DriveOutcome::Done {
                composer_id: "cmp-9".into(),
                evidence: "ev".into(),
            },
        );
        let prog = state.progress();
        assert_eq!(prog["tasks"][0]["status"], "done");
        assert_eq!(prog["tasks"][0]["composerId"], "cmp-9");
        assert_eq!(prog["status"], "done");
    }

    #[test]
    fn apply_outcome_failed_records_error() {
        let (state, id) = state_with_one_task();
        apply_outcome(&state, None, &id, &DriveOutcome::Failed("boom".into()));
        let prog = state.progress();
        assert_eq!(prog["tasks"][0]["status"], "failed");
        assert_eq!(prog["tasks"][0]["error"], "boom");
        assert_eq!(prog["failed"], 1);
    }

    #[test]
    fn apply_outcome_stopped_leaves_task_untouched() {
        let (state, id) = state_with_one_task();
        apply_outcome(&state, None, &id, &DriveOutcome::Stopped);
        assert_eq!(state.progress()["tasks"][0]["status"], "pending");
    }

    #[test]
    fn drive_tasks_reflects_active_and_generation_gates_stop() {
        let (state, id) = state_with_one_task();
        assert_eq!(state.drive_tasks().len(), 1);
        assert!(state.is_task_active(&id));

        let g0 = state.current_generation();
        let g1 = state.bump_generation();
        assert!(g1 > g0);

        // once done, no longer an active drive target
        state.set_task_result(&id, "done", Some("c"), None);
        assert!(!state.is_task_active(&id));
        assert!(state.drive_tasks().is_empty());
    }
}
