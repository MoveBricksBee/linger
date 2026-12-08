'use strict';
// Exercise the actual notification navigation handlers with cross-client frames.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const desktop = fs.readFileSync(path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
const mobile = fs.readFileSync(path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
function extract(source, name) {
  const start = source.indexOf('function ' + name + '(');
  assert.ok(start >= 0, name);
  let depth = 0;
  for (let i = source.indexOf(') {', start) + 2; i < source.length; i++) {
    if (source[i] === '{') depth++;
    if (source[i] === '}' && --depth === 0) return source.slice(start, i + 1);
  }
  throw Error('Unclosed function: ' + name);
}
const fixture = require('./fixtures/client-waiting-counts.cjs');
const engines = Object.keys(fixture.expected);
const groups = require('./fixtures/session-client-catalog.cjs')();
const clientGroup = id => groups.find(group => group.id === id || group.engines.includes(id));
fixture.sessions.push({ id:'kiro-ide-sess_8ad261f8-3bdd-4f9d-8cfc-4e86e14f606f', platform:'kiro-ide',
  title:'IDE notification', messages:[] });
const pc = vm.createContext({
  lingerClientEngine: { value: 'cursor' }, lingerPendingOpenedReply: '', events: [],
  lingerSyncAppMode() {},
  lingerClientEngineSelectOptions: () => engines.map(value => ({ value })),
  lingerClientEngineIsPlaceholder: () => false,
  lingerClientGroup: clientGroup,
  lingerArmToastWaitingList() { pc.events.push('waiting'); },
  lingerActivateSession(store, id) { store.active_session_id = id; pc.events.push('open:' + pc.lingerClientEngine.value); },
  lingerRevealActiveSessionNow() { pc.events.push('reveal'); },
});
for (const name of ['lingerNormalizeClientEngine', 'lingerOnClientEngineChange',
  'lingerSessionIsGrokBot', 'lingerSessionIsGrok', 'lingerSessionPlatform',
  'lingerSessionIsChatgpt', 'lingerSessionIsClaude', 'lingerSessionIsKiro', 'lingerAcpEngineOf',
  'lingerSessionIsAcpCli', 'lingerSessionIsAntigravity', 'lingerSessionMatchesConcreteEngine', 'lingerSessionMatchesClientEngine',
  'lingerSyncOpenedReplyClient', 'lingerInstallOpenedReply']) vm.runInContext(extract(desktop, name), pc);
for (const session of fixture.sessions) {
  const expected = engines.find(engine => pc.lingerSessionMatchesClientEngine(session, engine));
  pc.lingerClientEngine.value = expected === 'cursor' ? 'chatgpt' : 'cursor';
  const store = { sessions: [{ ...session, messages: [] }] };
  pc.events.length = 0;
  pc.lingerInstallOpenedReply(store, { sessionId: session.id, lastMessage: { id: 'reply', body: 'done' } });
  assert.equal(pc.lingerClientEngine.value, expected, session.id);
  assert.equal(store.active_session_id, session.id);
  assert.equal(store.sessions[0].messages[0].body, 'done');
  assert.deepEqual(Array.from(pc.events), ['waiting', 'open:' + expected, 'reveal']);
}
const store = { sessions: [] };
pc.lingerInstallOpenedReply(store, { sessionId: 'late' });
assert.equal(pc.lingerPendingOpenedReply, 'late');
store.sessions = [{ id: 'late', extra: { platform: 'kiro' } }];
pc.lingerSyncOpenedReplyClient(store, pc.lingerPendingOpenedReply);
assert.equal(pc.lingerClientEngine.value, 'kiro');
assert.equal(pc.lingerPendingOpenedReply, '');
assert.ok(desktop.includes('lingerSyncOpenedReplyClient(_0x584f5d, openedId)'));

const phone = vm.createContext({
  pendingOpen: null, frame: null, view: null, clientEngine: 'cursor', statusFilter: 'offline',
  searchQuery: 'hide target', collapsedGroups: [], events: [], Set,
  chatgptLifecycleUi: null, sessionListUi: { matches: () => true }, sessionType: () => 'all',
  localStorage: { setItem() {} },
  LINGER_STATUS_FILTER_STORAGE_KEY: 'status', LINGER_GROUP_COLLAPSED_STORAGE_KEY: 'groups',
  lingerMobileEngineOptions: () => engines.map(value => ({ value })),
  lingerMobileClientGroup: clientGroup,
  lingerMobileSessionStatusKind: status => status?.status || 'offline',
  lingerMobileFilterSessions: sessions => sessions,
  unreadIds: () => new Set(),
  lingerMobileBuildGroups: () => [],
  buildSidebarGroups: () => [],
  lingerMobileParseStatusFilter: value => ['waitingUser','replying','offline'].includes(value) ? value : 'all',
  $: () => ({ value: '', hidden: false }), requestAnimationFrame() {}, renderList() {},
  setClientEngine(engine) { phone.clientEngine = engine; phone.events.push('engine:' + engine); },
  sessionTitleOf: id => id,
  openSession(id) { phone.view = id; phone.events.push('open:' + phone.clientEngine); },
});
for (const name of ['lingerMobileNormalizeEngine', 'lingerMobilePlatform',
  'lingerMobileSessionIsGrokBot', 'lingerMobileSessionIsGrok', 'lingerMobileSessionIsChatgpt',
  'lingerMobileSessionIsClaude', 'lingerMobileSessionIsKiro', 'lingerMobileSessionIsAntigravity',
  'lingerMobileSessionMatchesConcreteEngine', 'lingerMobileSessionMatchesEngine', 'lingerMobileSessionsForEngine', 'lingerMobileListStatusKind',
  'revealTurnSessions', 'openPendingSession']) vm.runInContext(extract(mobile, name), phone);
for (const session of fixture.sessions) {
  const expected = engines.find(engine => phone.lingerMobileSessionMatchesEngine(session, engine));
  for (const alreadyOpen of [false, true]) {
    phone.clientEngine = expected === 'cursor' ? 'chatgpt' : 'cursor';
    phone.view = alreadyOpen ? session.id : null;
    phone.pendingOpen = session.id;
    phone.frame = { sessions: [session], waitSnapshot: { sessionRuntimeStatuses: fixture.statuses } };
    phone.events.length = 0;
    phone.openPendingSession();
    assert.equal(phone.clientEngine, expected, session.id);
    assert.equal(phone.view, session.id);
    assert.equal(phone.pendingOpen, null);
    assert.equal(phone.events.filter(e => e.startsWith('open:')).length, alreadyOpen ? 0 : 1);
    assert.equal(phone.searchQuery, '');
  }
}
phone.pendingOpen = 'delayed'; phone.view = null; phone.frame = null;
phone.openPendingSession();
assert.equal(phone.pendingOpen, 'delayed', 'Cold start waits for first frame');
phone.frame = { sessions: [] };
phone.openPendingSession();
assert.equal(phone.view, 'delayed', 'Detail opens while metadata is in flight');
assert.equal(phone.pendingOpen, 'delayed', 'Missing metadata retains the navigation intent');
phone.frame = { sessions: [{ id: 'delayed', platform: 'chatgpt' }], waitSnapshot: {} };
phone.openPendingSession();
assert.equal(phone.clientEngine, 'chatgpt');
assert.equal(phone.pendingOpen, null);
phone.events.length = 0;
phone.pendingOpen = 'delayed';
phone.openPendingSession();
assert.deepEqual(Array.from(phone.events), ['engine:chatgpt'], 'Same-client click refreshes explicit selection without reopening detail');
assert.ok(!mobile.includes('if (view === sessionId) return;\n          pendingOpen = sessionId;'));
assert.ok(extract(mobile, 'backToList').includes('pendingOpen = null'));
assert.ok(extract(mobile, 'leaveSession').includes('pendingOpen = null'));
assert.ok(extract(mobile, 'openSession').includes('pendingOpen !== id'));
assert.ok(!extract(mobile, 'revealTurnSessions').includes('if (engine !== clientEngine)'));
console.log('PASS: desktop/phone notification navigation across seven clients, platform metadata, same-session clicks, cold start and delayed frames.');
