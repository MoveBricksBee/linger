// Exercise shipped desktop/mobile recommendation selection without a live client.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function load(file, names) {
  const source = fs.readFileSync(path.join(__dirname, '..', file), 'utf8');
  const context = vm.createContext({});
  for (const name of names) {
    const start = source.indexOf('function ' + name + '(');
    assert.ok(start >= 0, name);
    const end = source.indexOf('\n}', start);
    assert.ok(end > start, name);
    vm.runInContext(source.slice(start, end + 2), context);
  }
  return context;
}
const desktop = load('frontend/assets/AppShell-BD2qs8dX.js', [
  'lingerFrontForSession', 'lingerFollowupTexts', 'lingerFollowupsForMessage',
]);
const mobile = load('src-tauri/src/mobile/web/app.js', [
  'lingerMobileFollowupTexts', 'lingerMobileIsProgressBody',
  'lingerMobileTrailingProgressFollowups', 'tailFollowsThisTurn', 'lingerMobileFollowupsForView',
]);
const legacy = ['继续', '换个做法', '先这样'];
const specific = ['检查本轮参数', '运行推荐回归测试'];
function result(message, front = null, extra = []) {
  const session = { id: 's1', messages: [{ id: 'u1', role: 'user', body: '排查推荐' }, message, ...extra] };
  const pc = Array.from(desktop.lingerFollowupsForMessage(message, session, front));
  const phone = Array.from(mobile.lingerMobileFollowupsForView(session, front, true));
  assert.deepEqual(pc, phone, 'desktop and phone must agree');
  return pc;
}
const answer = { id: 'a1', role: 'assistant', body: '排查完成' };
assert.deepEqual(result(answer), []);
assert.deepEqual(result(answer, { sessionId: 's1', requestId: 'r1', followups: [] }), []);
assert.deepEqual(result({ ...answer, followups: legacy }), []);
assert.deepEqual(result(answer, { sessionId: 's1', followups: legacy }), []);
assert.deepEqual(result({ ...answer, followups: specific }), specific);
assert.deepEqual(result({ ...answer, followups: legacy }, { sessionId: 's1', followups: specific }), specific);
assert.deepEqual(result(answer, null, [{ id: 'p1', role: 'assistant', body: '⏳ 等待', followups: specific }]), specific);
assert.deepEqual(result({ ...answer, followups: specific }, null, [{ id: 'u2', role: 'user', body: '下一轮' }]), []);
assert.deepEqual(Array.from(mobile.lingerMobileFollowupsForView({ id: 's1', lastMessage: answer }, null, true)), []);
assert.deepEqual(Array.from(mobile.lingerMobileFollowupsForView({ id: 's1', lastMessage: { ...answer, followups: legacy } }, null, true)), []);
assert.deepEqual(Array.from(mobile.lingerMobileFollowupsForView({ id: 's1', lastMessage: { ...answer, followups: specific } }, null, true)), specific);
assert.deepEqual(Array.from(mobile.lingerMobileFollowupsForView({ id: 's1', lastMessage: { ...answer, followups: specific } }, null, false)), []);
console.log('Followup checks passed: contextual commands, empty answers, legacy cache, progress, next-turn isolation, desktop/mobile parity.');
