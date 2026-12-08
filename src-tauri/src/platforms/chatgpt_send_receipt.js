// A CDP connection is only a transport. Keep the submission receipt in the
// renderer so losing its response never requires clicking Send a second time.
(({ key, action = "poll", run, timeoutMs = 30000 }) => {
  const receipts = window.__lingerChatgptSendReceipts ||= new Map();
  let entry = receipts.get(key);
  if (!entry && action === "start") {
    // Retain recent completed receipts; never evict an in-flight submission.
    for (const [id, old] of receipts) {
      if (old.done && Date.now() - old.createdAt > 30 * 60 * 1000) receipts.delete(id);
    }
    entry = { createdAt: Date.now(), cancelled: false, done: false, result: null, accepted: null, submitting: false, wake: [] };
    receipts.set(key, entry);
    const current = entry;
    const control = {
      canSubmit: () => !current.cancelled && Date.now() - current.createdAt < timeoutMs,
      onSubmissionStarted: () => { current.submitting = true; },
      onSubmitted: value => {
        const prior = current.accepted?.threadId;
        const next = value?.threadId;
        // A late empty/local acknowledgement cannot replace the confirmed
        // receipt. Identity only progresses from unknown to local to backend.
        const canonical = typeof prior === "string" ? prior.replace(/^local:/, "") : "";
        const confirmed = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(canonical);
        if (prior && (!next || (confirmed && next !== prior && next !== canonical && next !== "local:" + canonical))) return;
        current.accepted = value;
      },
      pause: () => new Promise(resolve => { current.wake.push(resolve); }),
    };
    Promise.resolve().then(() => {
      if (!control.canSubmit()) return { ok: false, reason: "send-expired" };
      return run(control);
    }).then(value => {
      current.result = value;
      current.done = true;
    }, () => {
      current.result = current.accepted || { ok: false, reason: current.submitting ? "delivery-unknown" : "send-interrupted" };
      current.done = true;
    });
  }
  if (!entry) return { state: "missing" };
  // Background reconciliation reads only this exact accepted submission. It
  // neither creates/restarts a task nor advances/cancels its pending UI work.
  if (action === "identity") return { state: entry.done ? "done" : "pending", result: entry.accepted };
  if (action === "cancel") entry.cancelled = true;
  // Each transport poll advances pending UI waits. Unlike renderer timers,
  // these requests keep working when the official window is in the background.
  for (const wake of entry.wake.splice(0)) wake();
  // Cancellation can race with a successful click, so its receipt wins.
  if (entry.done) return { state: "done", result: entry.accepted || entry.result };
  if (action === "cancel") return { state: "done", result: entry.accepted || { ok: false, reason: entry.submitting ? "delivery-unknown" : "send-expired" } };
  return { state: "pending" };
})
