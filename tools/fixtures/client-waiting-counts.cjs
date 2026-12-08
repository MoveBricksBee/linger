'use strict';
// Same snapshot on PC and phone: multiple queued waits still count as one session.
const engines = ['cursor', 'grok', 'grok-bot', 'chatgpt', 'claude', 'kiro', 'antigravity'];
const sessions = [], statuses = {}, expected = {};
for (const engine of engines) {
  expected[engine] = 2;
  for (const state of ['waitingUser', 'replying', 'offline', 'idle']) {
    const id = (engine === 'grok-bot' ? 'grokbot' : engine) + '-' + state;
    sessions.push({ id, platform: engine, title: id, messages: [] });
    if (state !== 'offline') statuses[id] = { status: state === 'idle' ? 'waitingUser' : state, idleOnline: state === 'idle' };
  }
  const id = 'mcp-fixture-' + engine;
  sessions.push({ id, extra: { platform: engine }, title: id, messages: [] });
  statuses[id] = { status: 'waitingUser' };
}
for (const [id, runtime] of Object.entries({
  'grokbot-cdp-idle': { status: 'waitingUser', cdpUp: true },
  'grokbot-label-idle': { status: 'waitingUser', label: '在线' },
})) {
  sessions.push({ id, title: id, messages: [] });
  statuses[id] = runtime;
}
statuses['deleted-session'] = { status: 'waitingUser' };
module.exports = { sessions, statuses, expected };
