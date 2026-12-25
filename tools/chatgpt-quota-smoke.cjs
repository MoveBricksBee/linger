// Offline regressions for quota display and the read-only desktop adapter.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const root = path.join(__dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');

function node() {
  return { children: [], style: {}, classList: { add() {} },
    appendChild(child) { this.children.push(child); },
    replaceChildren() { this.children = []; },
    setAttribute() {}, addEventListener() {}, querySelector() { return null; } };
}
const context = {
  window: { __lingerQuotaSmoke: true, addEventListener() {} },
  document: { createElement: node, createElementNS: node },
  localStorage: { getItem() { return 'chatgpt'; } },
};
vm.runInNewContext(read('frontend/assets/linger-chatgpt-reset.js'), context);
vm.runInNewContext(read('frontend/assets/linger-quota.js'), context);
const view = q => context.window.__lingerQuotaView('chatgpt', q);
const usage = { primary: { usedPercent: 79, windowDurationMins: 300, resetsAt: 1792588559 },
  secondary: { usedPercent: 12, windowDurationMins: 10080, resetsAt: 1793154522 }, updatedAt: Date.now() };
let rendered = view({ percent: 99, chatgpt: usage });
assert.equal(rendered.percent, 79);
assert.equal(rendered.broken, false);
assert.equal(rendered.rows[0][0], '5 小时已用');
assert.equal(rendered.rows[0][1], '79%');
assert.equal(rendered.rows[2][0], '每周已用');
assert.ok(rendered.rows[1][1].length > 10, 'reset time is displayed');
rendered = view({ chatgpt: { ...usage, primary: { usedPercent: 0 }, secondary: null } });
assert.equal(rendered.percent, 0);
assert.equal(rendered.broken, false);
assert.equal(view({ percent: 99 }).percent, null, 'never borrow Cursor numbers');
assert.equal(view({ chatgpt: { primary: { usedPercent: null } } }).percent, null);
assert.equal(view({ chatgpt: { ...usage, secondary: { usedPercent: 100 } } }).tone, 'linger-quota--full');
assert.equal(view({ chatgpt: { ...usage, error: 'timeout' } }).notes.length, 1, 'stale data marked');
const exhausted = { ...usage, primary: { ...usage.primary, usedPercent: 0 },
  secondary: { ...usage.secondary, usedPercent: 100 } };
const warning = view({ chatgpt: exhausted });
assert.equal(warning.percent, 0, 'preserve true short window used percentage');
assert.equal(warning.summary, '额度受限');
assert.equal(warning.notice.detail, '每周额度已耗尽');
assert.equal(warning.notice.blocked, true);
assert.equal(warning.tone, 'linger-quota--full');
assert.equal(warning.notice.resetAt, exhausted.secondary.resetsAt);
assert.equal(view({ chatgpt: { ...exhausted, error: 'timeout' } }).summary, '额度待刷新');
assert.equal(view({ chatgpt: { ...exhausted, rawLimits: { codex: { credits: { hasCredits: true } } } } }).notice.blocked, false);
assert.equal(view({ chatgpt: { ...exhausted, rateLimitResetCredits: { availableCount: 3 } } }).notice.blocked, true,
  'reset cards must not be represented as already available subscription quota');
assert.equal(view({ chatgpt: { ...exhausted, authMode: 'apiKey' } }).notice, undefined);
assert.equal(view({ chatgpt: { ...usage, secondary: { ...usage.secondary, usedPercent: 99.99 } } }).notice, null);
assert.equal(view({ chatgpt: { ...exhausted, primary: { ...exhausted.primary, usedPercent: 100 } } }).notice.resetAt,
  Math.max(exhausted.primary.resetsAt, exhausted.secondary.resetsAt));
assert.match(view({ chatgpt: { ...usage, limitReason: 'workspaceMemberUsageLimitReached' } }).summary, /额度受限/);

assert.equal(context.window.__lingerQuotaView('cursor', { percent: 42 }).percent, null, 'legacy Cursor numbers are not Grok Build quota');
rendered = view({ chatgpt: { ...usage, authMode: 'apiKey', quotaNote: 'API Key 按量计费' } });
assert.equal(rendered.summary, 'API Key');
assert.equal(rendered.percent, null, 'API keys never show stale subscription usage');
assert.equal(rendered.tone, '');
assert.equal(rendered.error, '');
assert.equal(rendered.rows[0][1], '按量计费');
assert.equal(rendered.rows[1][1], '客户端未提供');
assert.equal(rendered.notes[0], 'API Key 按量计费');
assert.equal(view({ chatgpt: { authMode:'apiKey', error:'timeout' } }).tone, 'linger-quota--error');

// Substitute only the module loader, keeping the actual adapter body intact.
const adapter = read('src-tauri/src/platforms/chatgpt_desktop_quota.js').replace(/\bimport\(/g, 'loadModule(');
async function probe({ status, account = true, clients = 1, bootstrap = false,
  quote = '"', missing = false, fetchError, failAt = 1, numbered = false } = {}) {
  const calls = [], assets = [];
  const client = { defaults: { getAdditionalHeaders() {} }, async safeGet(url, options) {
    calls.push(url);
    assert.equal(options.additionalHeaders['OAI-App-Brand'], 'codex');
    if (status) throw { status, message: 'SECRET_REQUEST_HEADERS' };
    return { account_id: account ? 'account' : null, user_id: 'user', plan_type: 'plus', rate_limit: {}, secret: 'never export' };
  } };
  const bindings = {
    document: { scripts: [{ src: numbered ? 'app://-/assets/123.abc.js' : 'app://-/assets/index-test.js' }] },
    fetch: async (url, options) => {
      assets.push(url);
      assert.ok(options.signal, 'bootstrap fetch shares the request timeout');
      if (fetchError && assets.length === failAt) throw fetchError;
      const chunk = missing ? './unrelated-current.js' : './app-initial-current.js';
      const target = bootstrap && assets.length === 1 ? './app-main-current.js' : chunk;
      return { text: async () => 'import(' + quote + target + quote + ')' };
    },
    loadModule: async url => {
      if (numbered) {
        assert.equal(url, 'app://-/assets/123.abc.js');
        return { __webpack_require__: { c: {
          1: { exports: { CodexRequest: client, unrelated: { ...client } } },
          2: { exports: { CodexRequest: clients === 1 ? client : { ...client } } },
        } } };
      }
      assert.equal(url, 'app://-/assets/app-initial-current.js');
      return clients === 1 ? { changedExport: client, alias: client } : { a: client, b: { ...client } };
    },
    URL, AbortController, setTimeout, clearTimeout,
  };
  const result = await vm.runInNewContext(adapter, bindings);
  assert.deepEqual(calls, ['/wham/usage'], 'only read usage, no reset or purchase');
  assert.deepEqual(assets, numbered ? [] : ['app://-/assets/index-test.js',
    ...(bootstrap ? ['app://-/assets/app-main-current.js'] : [])], 'only read the local bootstrap chain');
  assert.equal(result.secret, undefined);
  return result;
}
(async () => {
  assert.equal((await probe()).account_id, 'account');
  assert.equal((await probe({ numbered: true })).user_id, 'user');
  await assert.rejects(probe({ numbered: true, clients: 2 }), /账户接口不唯一/);
  for (const quote of ['"', "'", '`']) {
    assert.equal((await probe({ bootstrap: true, quote })).account_id, 'account', 'new app-main bootstrap');
  }
  await assert.rejects(probe({ missing: true }), /未找到主模块/);
  await assert.rejects(probe({ bootstrap: true, missing: true }), /未找到主模块/);
  await assert.rejects(probe({ bootstrap: true, failAt: 2, fetchError: { name: 'AbortError' } }), /读取超时/);
  await assert.rejects(probe({ fetchError: Error('SECRET_REQUEST_HEADERS') }), /^Error: ChatGPT 额度读取失败$/);
  await assert.rejects(probe({ status: 401 }), /登录已失效/);
  await assert.rejects(probe({ status: 503 }), /ChatGPT 额度读取失败/);
  await assert.rejects(probe({ account: false }), /未登录/);
  await assert.rejects(probe({ clients: 2 }), /账户接口不唯一/);
  console.log('ChatGPT quota display and desktop adapter regressions passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
