//! Rust-side retry driver (M-C step-2): connects the M-A decision engine
//! (`decide::settle_tick`) to the M-C SSE transport (`send_command`).
//!
//! Mirrors the linger `executeComposerRetryLoop` structure, but the loop runs in
//! Rust and drives the workbench composer bridge via discrete RPC commands:
//!   composer.create  (empty shell + submit original text once)
//!   composer.getStatus (poll)
//!   composer.stop + composer.submit(text:"", isResume) (retry attempt)
//! Success is decided ONLY by linger `waitingUser` evidence (no degrade), exactly
//! like v052. The loop is fully unit-testable offline via `RetryTransport`.

use serde_json::{json, Value};

use super::decide::{self, ComposerStatus, RetryCfg, RetryTask, SettleAction, SettleLoopState};

/// Abstracts the SSE transport + linger state + clock so the driver is testable
/// offline. Production impl talks to the live workbench hook; tests script it.
pub trait RetryTransport {
    fn send_command(&self, client_id: &str, cmd: &str, payload: Value) -> Result<Value, String>;
    /// `/linger/state`-shaped snapshot (sessions + waitSnapshot) for success evidence.
    ///
    /// Scoped to one composer on purpose: this runs once per poll per task, and the
    /// evidence check only ever reads that composer's session. Handing back the whole
    /// store would make every tick cost the size of the database.
    fn linger_state(&self, composer_id: &str) -> Value;
    fn now_ms(&self) -> i64;
    fn sleep(&self, ms: u64);
    fn should_stop(&self, task_id: &str) -> bool;
    /// First time this task's composer is actually observed. Timing only — no control flow
    /// depends on it, so fakes can ignore it.
    fn on_composer_seen(&self, _task_id: &str) {}
}

/// 模型参数的一项，例如 `{id:"effort", value:"high"}`。
///
/// 值一律是**字符串**，布尔参数也是 `"true"` / `"false"`——Cursor 的
/// `selectedModels[].parameters` 就是这个形状。换成真布尔会在它那张 variants 表里
/// 对不上任何一档，然后静默退回默认档：发出去不报错，只是没按你选的跑。
///
/// Linger 这一侧不认识任何具体参数名。哪些参数、有哪些取值，全由模型自己的
/// `parameterDefinitions` 说了算（`listModels` 带回来，面板照着画）。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelParam {
    pub id: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct DriveTask {
    pub id: String,
    pub client_id: String,
    pub title: String,
    pub text: String,
    /// Some(id) for sidebar/reuse-existing-chat; None to create a fresh composer.
    pub reuse_composer_id: Option<String>,
    pub linger_assistant_baseline: Option<u32>,
    pub background: bool,
    /// false = 只建会话、不提交提示词。建完即终态，不进重试盯梢循环。
    pub submit: bool,
    /// Cursor 侧的 `unifiedMode`：`agent` 或 `chat`。
    pub session_mode: String,
    /// 会话用哪个模型。空 = 不指定，沿用 Cursor 模型选择器上当前的那一个。
    pub model: String,
    /// 开不开 Max。`model` 为空时 hook 会把 Cursor 当前那个模型名带上，只翻这一位。
    pub max_mode: bool,
    /// 模型自己那几个旋钮（effort / fast / reasoning …）。空 = 一个都不指定，
    /// 走 Cursor 给这个模型定的默认档。
    pub model_params: Vec<ModelParam>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveOutcome {
    Done {
        composer_id: String,
        evidence: String,
    },
    Stopped,
    Failed(String),
}

/// Map the workbench `composer.getStatus` result into a `decide::ComposerStatus`.
/// The linger hook getStatus returns the raw composer object, `lingerIsGenerating`,
/// and a synthesized `status`. linger-ui-style fields (`lastAiText` / `aiBubbleCount`)
/// may be absent; success then falls through to the authoritative linger evidence.
pub fn parse_composer_status(value: &Value) -> ComposerStatus {
    if value.is_null() {
        return ComposerStatus::default();
    }
    let generating = value
        .get("lingerIsGenerating")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut status = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if status.is_empty() && generating {
        status = "generating".into();
    }
    ComposerStatus {
        composer_id: value
            .get("composerId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        found: value.get("composerId").and_then(Value::as_str).is_some(),
        status,
        text: value
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        last_ai_text: value
            .get("lastAiText")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        last_ai_bubble_id: value
            .get("lastAiBubbleId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        ai_bubble_count: value
            .get("aiBubbleCount")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32,
        has_error: value
            .get("hasError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

/// Run a single task to a terminal outcome. Blocking; intended to run on a
/// dedicated thread per task. Cancellation is via `transport.should_stop`.
pub fn run_task<T: RetryTransport>(
    transport: &T,
    cfg: &RetryCfg,
    task: &DriveTask,
) -> DriveOutcome {
    // 1) resolve composer id: reuse or create empty shell + submit text once.
    let composer_id = match &task.reuse_composer_id {
        Some(id) if !id.is_empty() => id.clone(),
        _ => match create_composer(transport, task) {
            Ok(id) if !id.is_empty() => id,
            Ok(_) => return DriveOutcome::Failed("composer_create_no_id".into()),
            Err(e) => return DriveOutcome::Failed(e),
        },
    };

    // 「只创建，不发送」到此为止：没提交过任何东西，就没有「答完了没有」可盯，
    // 进 settle 循环只会空转到超时。会话建出来停在草稿态，等人自己按发送。
    if !task.submit {
        return DriveOutcome::Done {
            composer_id,
            evidence: "create_only".into(),
        };
    }

    // persistent task state (revive streak persists across attempts, like the hook)
    let mut decide_task = RetryTask {
        id: task.id.clone(),
        composer_id: composer_id.clone(),
        text: task.text.clone(),
        retry_baseline_ai_bubble_id: String::new(),
        retry_baseline_ai_bubble_count: 0,
        retry_baseline_locked: true,
        composer_revive_streak: 0,
        linger_assistant_baseline: task.linger_assistant_baseline,
    };

    let mut seen = false;
    loop {
        if transport.should_stop(&task.id) {
            return DriveOutcome::Stopped;
        }
        // one settle attempt (fresh loop-local state), mirrors waitComposerSettled
        let mut loop_state = SettleLoopState {
            progress_since_ms: transport.now_ms(),
            ..Default::default()
        };
        loop {
            let should_stop = transport.should_stop(&task.id);
            let status = read_status(transport, &task.client_id, &composer_id);
            if status.found && !seen {
                seen = true;
                transport.on_composer_seen(&task.id);
            }
            let evidence = decide::linger_session_success_evidence(
                &transport.linger_state(&composer_id),
                &composer_id,
                decide_task.linger_assistant_baseline,
            );
            let action = decide::settle_tick(
                cfg,
                &mut decide_task,
                &mut loop_state,
                &status,
                evidence.as_deref(),
                transport.now_ms(),
                should_stop,
                true,
            );
            match action {
                SettleAction::Done { evidence } => {
                    return DriveOutcome::Done {
                        composer_id,
                        evidence,
                    }
                }
                SettleAction::Stopped => return DriveOutcome::Stopped,
                SettleAction::Continue { sleep_ms, .. } => {
                    transport.sleep(sleep_ms);
                    continue;
                }
                SettleAction::Again { .. } => break,
            }
        }
        // retry attempt: stop if busy, then empty-text resume (never resend prompt)
        let _ = transport.send_command(
            &task.client_id,
            "composer.stop",
            json!({ "composerId": composer_id }),
        );
        let resume = transport.send_command(
            &task.client_id,
            "composer.submit",
            json!({
                "composerId": composer_id,
                "text": "",
                "options": { "isResume": true, "ignoreQueuing": true }
            }),
        );
        if let Err(e) = resume {
            // transport/client gone: give the outer loop a chance to observe stop
            if transport.should_stop(&task.id) {
                return DriveOutcome::Stopped;
            }
            eprintln!("[driver] resume submit failed task={}: {e}", task.id);
        }
        transport.sleep(cfg.retry_idle_ms);
    }
}

fn create_composer<T: RetryTransport>(transport: &T, task: &DriveTask) -> Result<String, String> {
    let result = transport.send_command(
        &task.client_id,
        "composer.create",
        json!({
            "text": task.text,
            "title": task.title,
            // hook 侧 `createAndSubmit` 用 `opts.submit !== false` 决定建完要不要补一次提交，
            // 用 `opts.mode` 决定 `unifiedMode`，用 `opts.model` / `opts.modelParams` 决定
            // `partialState.modelConfig`。旧补丁认不得 mode / model / modelParams，
            // 会照旧建 Agent 会话、用 Cursor 当前模型与它的默认档。
            "options": {
                "background": task.background,
                "submit": task.submit,
                "mode": task.session_mode,
                "model": task.model,
                "maxMode": task.max_mode,
                "modelParams": task.model_params,
            }
        }),
    )?;
    Ok(result
        .get("composerId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

fn read_status<T: RetryTransport>(
    transport: &T,
    client_id: &str,
    composer_id: &str,
) -> ComposerStatus {
    match transport.send_command(
        client_id,
        "composer.getStatus",
        json!({ "composerId": composer_id }),
    ) {
        Ok(value) => parse_composer_status(&value),
        Err(_) => ComposerStatus::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Scripted transport: virtual clock (advanced by sleep), a queue of getStatus
    /// responses, and a linger_state that flips to evidence after `evidence_after_ms`.
    struct FakeTransport {
        now: RefCell<i64>,
        create_result: Value,
        create_err: Option<String>,
        status_script: RefCell<Vec<Value>>,
        default_status: Value,
        evidence_after_ms: Option<i64>,
        composer_id: String,
        stop_after_ms: Option<i64>,
        commands: RefCell<Vec<(String, Value)>>,
    }

    impl FakeTransport {
        fn new(composer_id: &str) -> Self {
            Self {
                now: RefCell::new(0),
                create_result: json!({ "composerId": composer_id }),
                create_err: None,
                status_script: RefCell::new(Vec::new()),
                default_status: json!({ "composerId": composer_id, "status": "generating", "lingerIsGenerating": true }),
                evidence_after_ms: None,
                composer_id: composer_id.to_string(),
                stop_after_ms: None,
                commands: RefCell::new(Vec::new()),
            }
        }
    }

    impl RetryTransport for FakeTransport {
        fn send_command(&self, _client: &str, cmd: &str, payload: Value) -> Result<Value, String> {
            self.commands.borrow_mut().push((cmd.to_string(), payload));
            match cmd {
                "composer.create" => match &self.create_err {
                    Some(e) => Err(e.clone()),
                    None => Ok(self.create_result.clone()),
                },
                "composer.getStatus" => {
                    let mut script = self.status_script.borrow_mut();
                    if script.is_empty() {
                        Ok(self.default_status.clone())
                    } else {
                        Ok(script.remove(0))
                    }
                }
                _ => Ok(json!({ "ok": true })),
            }
        }
        fn linger_state(&self, composer_id: &str) -> Value {
            // Scoped like production: ask for the wrong composer and you get nothing.
            // That makes the driver passing the composer it is actually driving a
            // checked contract rather than a parameter everyone quietly ignores —
            // get it wrong and evidence never arrives, so these tests stop passing.
            if composer_id != self.composer_id {
                return json!({ "sessions": [], "waitSnapshot": Value::Null });
            }
            let now = *self.now.borrow();
            let waiting = self.evidence_after_ms.map(|t| now >= t).unwrap_or(false);
            json!({
                "sessions": [{
                    "id": format!("win:{}", self.composer_id),
                    "messages": [{ "role": "assistant", "body": "reply" }]
                }],
                "waitSnapshot": {
                    "sessionRuntimeStatuses": {
                        format!("win:{}", self.composer_id): {
                            "status": if waiting { "waitingUser" } else { "generating" }
                        }
                    },
                    "sessionQueueCounts": { format!("win:{}", self.composer_id): 0 }
                }
            })
        }
        fn now_ms(&self) -> i64 {
            *self.now.borrow()
        }
        fn sleep(&self, ms: u64) {
            *self.now.borrow_mut() += ms as i64;
        }
        fn should_stop(&self, _task_id: &str) -> bool {
            self.stop_after_ms
                .map(|t| *self.now.borrow() >= t)
                .unwrap_or(false)
        }
    }

    fn task() -> DriveTask {
        DriveTask {
            id: "t1".into(),
            client_id: "c1".into(),
            title: "T".into(),
            text: "do the thing".into(),
            reuse_composer_id: None,
            linger_assistant_baseline: Some(0),
            background: true,
            submit: true,
            session_mode: "agent".into(),
            model: String::new(),
            max_mode: false,
            model_params: Vec::new(),
        }
    }

    fn count_cmd(fake: &FakeTransport, name: &str) -> usize {
        fake.commands
            .borrow()
            .iter()
            .filter(|(c, _)| c == name)
            .count()
    }

    #[test]
    fn creates_shell_submits_once_then_done_on_evidence() {
        let mut fake = FakeTransport::new("cmp-1");
        fake.evidence_after_ms = Some(1500); // evidence appears after a couple polls
        let cfg = RetryCfg::default();
        let outcome = run_task(&fake, &cfg, &task());
        assert_eq!(
            outcome,
            DriveOutcome::Done {
                composer_id: "cmp-1".into(),
                evidence: "lingerSession:WaitingUser:assistantMessages:1:queue:0".into()
            }
        );
        // exactly one composer.create carrying the original text
        assert_eq!(count_cmd(&fake, "composer.create"), 1);
        let create = fake
            .commands
            .borrow()
            .iter()
            .find(|(c, _)| c == "composer.create")
            .unwrap()
            .1
            .clone();
        assert_eq!(create["text"], "do the thing");
        assert_eq!(create["options"]["background"], true);
    }

    #[test]
    fn again_path_sends_stop_then_empty_resume() {
        let mut fake = FakeTransport::new("cmp-2");
        // first attempt: composer not running (found=false) -> settle_tick returns Again
        fake.status_script = RefCell::new(vec![json!(null)]);
        // after the resume + sleep, evidence appears -> Done on the next attempt
        fake.evidence_after_ms = Some(1000);
        let cfg = RetryCfg::default();
        let outcome = run_task(&fake, &cfg, &task());
        match outcome {
            DriveOutcome::Done { composer_id, .. } => assert_eq!(composer_id, "cmp-2"),
            other => panic!("expected Done, got {other:?}"),
        }
        assert!(
            count_cmd(&fake, "composer.stop") >= 1,
            "stop should fire on again"
        );
        // the resume submit must be empty-text isResume (never resends the prompt)
        let submit = fake
            .commands
            .borrow()
            .iter()
            .find(|(c, _)| c == "composer.submit")
            .expect("a resume submit")
            .1
            .clone();
        assert_eq!(submit["text"], "");
        assert_eq!(submit["options"]["isResume"], true);
    }

    #[test]
    fn stop_signal_returns_stopped() {
        let mut fake = FakeTransport::new("cmp-3");
        fake.stop_after_ms = Some(0); // stop immediately
        let cfg = RetryCfg::default();
        assert_eq!(run_task(&fake, &cfg, &task()), DriveOutcome::Stopped);
    }

    #[test]
    fn create_only_stops_after_creating_and_never_polls() {
        let fake = FakeTransport::new("cmp-5");
        let cfg = RetryCfg::default();
        let mut t = task();
        t.submit = false;

        let outcome = run_task(&fake, &cfg, &t);
        assert_eq!(
            outcome,
            DriveOutcome::Done {
                composer_id: "cmp-5".into(),
                evidence: "create_only".into()
            }
        );
        assert_eq!(count_cmd(&fake, "composer.create"), 1);
        // 没提交过任何东西，就没有「答完了没有」可盯——一次状态都不该查。
        assert_eq!(count_cmd(&fake, "composer.getStatus"), 0);
        assert_eq!(count_cmd(&fake, "composer.submit"), 0);

        // 这一位要原样传给 hook：它靠 `opts.submit !== false` 决定建完补不补提交。
        let (_, payload) = fake
            .commands
            .borrow()
            .iter()
            .find(|(c, _)| c == "composer.create")
            .cloned()
            .expect("composer.create should have been sent");
        assert_eq!(payload["options"]["submit"], false);
    }

    #[test]
    fn session_mode_reaches_the_create_payload() {
        let fake = FakeTransport::new("cmp-6");
        let cfg = RetryCfg::default();
        let mut t = task();
        t.submit = false;
        t.session_mode = "chat".into();
        run_task(&fake, &cfg, &t);

        let (_, payload) = fake
            .commands
            .borrow()
            .iter()
            .find(|(c, _)| c == "composer.create")
            .cloned()
            .expect("composer.create should have been sent");
        // hook 侧读的就是 options.mode，键名对不上等于这一维静默失效。
        assert_eq!(payload["options"]["mode"], "chat");
    }

    #[test]
    fn model_reaches_the_create_payload_and_defaults_to_empty() {
        let fake = FakeTransport::new("cmp-7");
        let cfg = RetryCfg::default();
        let mut t = task();
        t.submit = false;
        t.model = "claude-opus-5".into();
        t.max_mode = true;
        t.model_params = vec![
            ModelParam {
                id: "effort".into(),
                value: "high".into(),
            },
            ModelParam {
                id: "fast".into(),
                value: "true".into(),
            },
        ];
        run_task(&fake, &cfg, &t);

        let (_, payload) = fake
            .commands
            .borrow()
            .iter()
            .find(|(c, _)| c == "composer.create")
            .cloned()
            .expect("composer.create should have been sent");
        // hook 侧读的就是 options.model / options.maxMode；键名对不上只会静默用 Cursor
        // 当前那一档，不会报错。
        assert_eq!(payload["options"]["model"], "claude-opus-5");
        assert_eq!(payload["options"]["maxMode"], true);
        // 键名与形状都钉住：hook 那边读的就是 `options.modelParams` 里的 `[{id,value}]`，
        // 而且值必须是字符串——布尔写成真 `true` 会在 Cursor 的 variants 表里对不上任何
        // 一档，静默退回默认档。这两件事错任一都不报错，只是没按选的跑。
        assert_eq!(
            payload["options"]["modelParams"],
            json!([
                { "id": "effort", "value": "high" },
                { "id": "fast", "value": "true" },
            ])
        );

        // 不指定时发空串：hook 那边 `opts.model.trim()` 为空就不写 modelConfig，
        // 也就是「沿用 Cursor 模型选择器上的那一个」——老调用点行为逐字不变。
        let fake = FakeTransport::new("cmp-8");
        let mut t = task();
        t.submit = false;
        run_task(&fake, &cfg, &t);
        let (_, payload) = fake
            .commands
            .borrow()
            .iter()
            .find(|(c, _)| c == "composer.create")
            .cloned()
            .expect("composer.create should have been sent");
        assert_eq!(payload["options"]["model"], "");
        assert_eq!(payload["options"]["maxMode"], false);
        assert_eq!(payload["options"]["modelParams"], json!([]));
    }

    #[test]
    fn create_failure_returns_failed() {
        let mut fake = FakeTransport::new("cmp-4");
        fake.create_err = Some("createComposer not available".into());
        let cfg = RetryCfg::default();
        match run_task(&fake, &cfg, &task()) {
            DriveOutcome::Failed(e) => assert!(e.contains("createComposer")),
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn reuse_existing_composer_skips_create() {
        // linger evidence session must match the reused composer id
        let mut fake = FakeTransport::new("existing-9");
        fake.evidence_after_ms = Some(0); // immediate success
        let cfg = RetryCfg::default();
        let mut t = task();
        t.reuse_composer_id = Some("existing-9".into());
        let outcome = run_task(&fake, &cfg, &t);
        match outcome {
            DriveOutcome::Done { composer_id, .. } => assert_eq!(composer_id, "existing-9"),
            other => panic!("expected Done, got {other:?}"),
        }
        assert_eq!(count_cmd(&fake, "composer.create"), 0);
    }

    #[test]
    fn parse_status_synthesizes_generating_from_linger_flag() {
        let s = parse_composer_status(&json!({
            "composerId": "x",
            "lingerIsGenerating": true
        }));
        assert!(decide::is_composer_busy(&s));
        assert_eq!(s.composer_id, "x");
        assert!(s.found);

        let empty = parse_composer_status(&Value::Null);
        assert!(!empty.found);
    }
}
