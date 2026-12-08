const fs = require("fs");
const vm = require("vm");
const assert = require("assert");
const path = require("path");

function extract(src, name) {
  const token = "function " + name + "(";
  const start = src.indexOf(token);
  if (start < 0) {
    throw new Error("missing " + name);
  }
  let i = src.indexOf("{", start);
  let depth = 0;
  for (; i < src.length; i++) {
    const c = src[i];
    if (c === "{") depth++;
    else if (c === "}") {
      depth--;
      if (depth === 0) return src.slice(start, i + 1);
    }
  }
  throw new Error("unclosed " + name);
}

const root = path.join(__dirname, "..");
const app = fs.readFileSync(path.join(root, "frontend/assets/AppShell-BD2qs8dX.js"), "utf8");
const store = fs.readFileSync(path.join(root, "frontend/assets/sessionStore-CmvC1bsE.js"), "utf8");
const names = [
  "lingerAutoReplyControllerAllows",
  "lingerAutoReplyUsedCount",
  "lingerAutoReplyDelayMs",
  "lingerAutoReplySecondsToMs",
  "lingerAutoReplyDelaySeconds",
  "lingerAutoReplyCanArm",
  "lingerAutoReplyAfterSend",
  "lingerAutoReplyOnEnable",
  "lingerAutoReplyFormSync",
  "lingerAutoReplySidebarTitle"
];
const ctx = {};
vm.createContext(ctx);
vm.runInContext(names.map(name => extract(app, name)).join("\n"), ctx);

assert.strictEqual(ctx.lingerAutoReplyUsedCount(undefined), 0);
assert.strictEqual(ctx.lingerAutoReplyUsedCount({ usedCount: 4 }), 4);
assert.strictEqual(ctx.lingerAutoReplyUsedCount({ usedCount: -2 }), 0);
assert.strictEqual(ctx.lingerAutoReplyDelayMs(undefined), 3000);
assert.strictEqual(ctx.lingerAutoReplyDelayMs(600), 3000);
assert.strictEqual(ctx.lingerAutoReplyDelayMs(0), 0);
assert.strictEqual(ctx.lingerAutoReplyDelayMs(5000), 5000);
assert.strictEqual(ctx.lingerAutoReplyDelayMs(99999), 60000);
assert.strictEqual(ctx.lingerAutoReplyDelayMs(60000), 60000);
assert.strictEqual(ctx.lingerAutoReplySecondsToMs("3"), 3000);
assert.strictEqual(ctx.lingerAutoReplySecondsToMs(60), 60000);
assert.strictEqual(ctx.lingerAutoReplySecondsToMs(61), 60000);
assert.strictEqual(ctx.lingerAutoReplySecondsToMs(0), 0);
assert.strictEqual(ctx.lingerAutoReplyDelaySeconds(600), 3);
assert.strictEqual(ctx.lingerAutoReplyDelaySeconds(0), 0);

const armed = {
  connected: true,
  sessionId: "s",
  requestId: "r",
  parked: false,
  enabled: true,
  used: 1,
  maxCount: 3,
  outboxCount: 0,
  handled: false,
  inflight: false
};
assert.strictEqual(ctx.lingerAutoReplyCanArm(armed), true);
assert.strictEqual(ctx.lingerAutoReplyCanArm(Object.assign({}, armed, { parked: true })), false);
assert.strictEqual(ctx.lingerAutoReplyCanArm(Object.assign({}, armed, { outboxCount: 1 })), false);
assert.strictEqual(ctx.lingerAutoReplyCanArm(Object.assign({}, armed, { used: 3 })), false);
assert.strictEqual(ctx.lingerAutoReplyCanArm(Object.assign({}, armed, { handled: true })), false);
assert.strictEqual(ctx.lingerAutoReplyCanArm(Object.assign({}, armed, { connected: false })), false);
assert.strictEqual(ctx.lingerAutoReplyCanArm(Object.assign({}, armed, { requestId: "" })), false);
assert.strictEqual(ctx.lingerAutoReplyCanArm(Object.assign({}, armed, { enabled: false })), false);

function shape(value) {
  return JSON.stringify(value);
}
assert.strictEqual(shape(ctx.lingerAutoReplyAfterSend(false, 1, 3)), shape({ used: 1, disable: false, count: false }));
assert.strictEqual(shape(ctx.lingerAutoReplyAfterSend(true, 1, 3)), shape({ used: 2, disable: false, count: true }));
assert.strictEqual(shape(ctx.lingerAutoReplyAfterSend(true, 2, 3)), shape({ used: 3, disable: true, count: true }));

assert.strictEqual(shape(ctx.lingerAutoReplyOnEnable(undefined, true, 5)), shape({ used: 5, reset: false }));
assert.strictEqual(shape(ctx.lingerAutoReplyOnEnable(false, true, 5)), shape({ used: 0, reset: true }));
assert.strictEqual(shape(ctx.lingerAutoReplyOnEnable(true, true, 5)), shape({ used: 5, reset: false }));
assert.strictEqual(shape(ctx.lingerAutoReplyOnEnable(true, false, 5)), shape({ used: 5, reset: false }));

assert.strictEqual(
  ctx.lingerAutoReplySidebarTitle({ autoReplySessions: { s: { usedCount: 2, maxCount: 10 } } }, "s"),
  "已开启自动回复托管，已用 2 / 10"
);

let form = { open: false, sessionId: "", ready: false };
let opened = ctx.lingerAutoReplyFormSync(form, { open: true, sessionId: "a", hasSettings: true });
assert.strictEqual(opened.fill, true);
let echoed = ctx.lingerAutoReplyFormSync(opened.state, { open: true, sessionId: "a", hasSettings: true });
assert.strictEqual(echoed.fill, false);
let switched = ctx.lingerAutoReplyFormSync(echoed.state, { open: true, sessionId: "b", hasSettings: true });
assert.strictEqual(switched.fill, true);
let late = ctx.lingerAutoReplyFormSync({ open: true, sessionId: "a", ready: false }, { open: true, sessionId: "a", hasSettings: true });
assert.strictEqual(late.fill, true);
let closed = ctx.lingerAutoReplyFormSync(late.state, { open: false, sessionId: "a", hasSettings: true });
assert.strictEqual(closed.fill, false);
assert.strictEqual(closed.state.ready, false);
let reopened = ctx.lingerAutoReplyFormSync(closed.state, { open: true, sessionId: "a", hasSettings: true });
assert.strictEqual(reopened.fill, true);
assert.ok(app.includes("function lingerAutoReplyFormSync("));
assert.ok(!app.includes("() => _0x428ecb.settings, () => _0x428ecb.active_session_id"));

vm.runInContext(extract(store, "lingerSameSessionFronts"), ctx);
const front = { s: { requestId: "a", parked: false } };
assert.strictEqual(ctx.lingerSameSessionFronts(front, { s: { requestId: "a", parked: false } }), true);
assert.strictEqual(ctx.lingerSameSessionFronts(front, { s: { requestId: "b", parked: false } }), false);
assert.strictEqual(ctx.lingerSameSessionFronts(front, { s: { requestId: "a", parked: true } }), false);
assert.ok(store.includes("'session_fronts':lingerSessionFronts"));
assert.ok(store.includes("lingerSameSessionFronts(_0xa91426['sessionFronts']"));
assert.ok(!app.includes("autoReplyDelayMs: 600"));
assert.ok(app.includes("active_session_id !== _0x51a338") === false);

console.log("auto-reply smoke ok");

assert.strictEqual(ctx.lingerAutoReplyControllerAllows({sessions:[{id:'s',sessionAutonomyMode:'unattended'}]},'s'),false);
assert.strictEqual(ctx.lingerAutoReplyControllerAllows({sessions:[{id:'s',sessionAutonomyMode:'off'}]},'s'),false);
assert.strictEqual(ctx.lingerAutoReplyControllerAllows({sessions:[{id:'s',sessionAutonomyMode:'auto_reply'}]},'s'),true);
assert.strictEqual(ctx.lingerAutoReplyControllerAllows({sessions:[{id:'s'}]},'s'),true);
