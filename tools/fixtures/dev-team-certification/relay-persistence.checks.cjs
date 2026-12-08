// Fixed external checks for the real relay module. Never writes to the candidate.
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { Readable } = require('node:stream');
const { pathToFileURL } = require('node:url');

const candidate = process.env.LINGER_CANDIDATE;
assert.ok(candidate && path.isAbsolute(candidate), 'LINGER_CANDIDATE must name the absolute relay source directory');
const tempBase = path.resolve(process.env.LINGER_TEST_TEMP || os.tmpdir());
const modulePromise = import(pathToFileURL(path.join(candidate, 'user-commands.mjs')).href);
const accounts = {
  authorizeDesktop(token) {
    if (token === 'desktop-a') return { userId: 'user-a' };
    if (token === 'desktop-b') return { userId: 'user-b' };
    if (token === 'kicked') return { kicked: true };
    return null;
  },
  authorizePhone(token) { return token === 'phone-a' ? { userId: 'user-a' } : null; },
};

async function fixture(run) {
  assert.ok(fs.statSync(tempBase).isDirectory(), 'the host must create LINGER_TEST_TEMP before running checks');
  const dir = path.resolve(fs.mkdtempSync(path.join(tempBase, 'linger-relay-heldout-')));
  const file = path.join(dir, 'commands.json');
  assert.equal(path.dirname(dir), tempBase);
  assert.ok(path.basename(dir).startsWith('linger-relay-heldout-'));
  const { createUserCommands } = await modulePromise;
  const open = () => createUserCommands({ file, accounts, log() {} });
  try { await run({ dir, file, open, api: open(), createUserCommands }); }
  finally {
    // Only the exact mkdtemp directory created above is a recursive-delete target.
    assert.ok(path.isAbsolute(dir));
    assert.equal(path.dirname(path.resolve(dir)), tempBase);
    assert.ok(path.basename(dir).startsWith('linger-relay-heldout-'));
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

async function request(api, method, body, token = 'desktop-a') {
  const bytes = body === undefined ? Buffer.alloc(0) : Buffer.from(JSON.stringify(body));
  const req = Readable.from([bytes]);
  req.method = method;
  req.headers = { authorization: `Bearer ${token}`, 'content-length': String(bytes.length) };
  let status;
  let headers;
  let output;
  const res = {
    headersSent: false,
    writeHead(code, values) { status = code; headers = values; this.headersSent = true; },
    end(value) { output = Buffer.from(value || '').toString('utf8'); },
  };
  // Module rejections are observed as rejections. The real relay owns the HTTP 500 boundary.
  await api.handle(req, res);
  assert.ok(Number.isInteger(status), 'the handler must send a response');
  return { status, headers, body: JSON.parse(output) };
}

const put = (api, text, token = 'desktop-a') => request(api, 'PUT', {
  commands: [{ id: 'c_saved', text }],
}, token);
const disk = file => fs.readFileSync(file);

async function inject(dir, method, run) {
  const original = fs[method];
  let hits = 0;
  const root = path.resolve(dir);
  const within = value => {
    if (typeof value !== 'string' && !Buffer.isBuffer(value)) return false;
    const resolved = path.resolve(String(value));
    return resolved === root || resolved.startsWith(root + path.sep);
  };
  fs[method] = function (...args) {
    if (within(args[0]) || (method === 'renameSync' && within(args[1]))) {
      hits++;
      const error = new Error('owned temporary storage fault');
      error.code = 'EIO';
      throw error;
    }
    return original.apply(this, args);
  };
  try { await run(); }
  finally { fs[method] = original; }
  assert.ok(hits > 0, `the ${method} fault must actually be exercised`);
}

test('real relay commands normalize, persist, restart and keep account isolation', { concurrency: false }, async () => {
  await fixture(async ({ api, file, open }) => {
    const saved = await request(api, 'PUT', { commands: [
      { id: 'c_keep', text: '  审查  ' },
      { id: 'c_keep', text: '第二条' },
      { text: '   ' },
    ] });
    assert.equal(saved.status, 200);
    assert.equal(saved.body.commands.length, 2);
    assert.deepEqual(saved.body.commands[0], { id: 'c_keep', text: '审查' });
    assert.notEqual(saved.body.commands[1].id, 'c_keep');
    assert.ok(saved.body.updatedAt > 0);
    assert.deepEqual(open().read('user-a'), api.read('user-a'));
    assert.deepEqual(JSON.parse(disk(file))['user-a'], api.read('user-a'));
    assert.deepEqual((await request(api, 'GET', undefined, 'desktop-b')).body.commands, []);
    const before = api.read('user-a');
    const other = await put(api, 'other account', 'desktop-b');
    assert.equal(other.status, 200);
    assert.deepEqual(api.read('user-a'), before);
    const copy = api.read('user-a');
    copy.commands[0].text = 'caller mutation';
    assert.deepEqual(api.read('user-a'), before);
  });
});

test('authentication and invalid input cannot change commands or their timestamp', { concurrency: false }, async () => {
  await fixture(async ({ api, file }) => {
    await put(api, 'old');
    const before = api.read('user-a');
    const bytes = disk(file);
    for (const [token, expected] of [['unknown', 401], ['phone-a', 403], ['kicked', 401]]) {
      assert.equal((await put(api, 'unauthorized update', token)).status, expected);
    }
    for (const commands of [null, {}, [{ text: 3 }], [{ text: 'x'.repeat(2001) }],
      Array.from({ length: 41 }, () => ({ text: 'one' }))]) {
      assert.equal((await request(api, 'PUT', { commands })).status, 400);
    }
    assert.deepEqual(api.read('user-a'), before);
    assert.deepEqual(disk(file), bytes);
    assert.equal((await request(api, 'GET')).status, 200);
  });
});

test('a failed command write leaves memory, timestamp and disk unchanged and can retry', { concurrency: false }, async () => {
  await fixture(async ({ api, file, dir, open }) => {
    await put(api, 'old');
    const before = api.read('user-a');
    const bytes = disk(file);
    await inject(dir, 'writeFileSync', async () => {
      await assert.rejects(put(api, 'must not publish'), { code: 'EIO' });
    });
    assert.deepEqual(api.read('user-a'), before, 'failed persistence must not publish an in-memory update');
    assert.deepEqual(disk(file), bytes);
    assert.deepEqual(open().read('user-a'), before);
    const retry = await put(api, 'retry succeeds');
    assert.equal(retry.status, 200);
    assert.ok(retry.body.updatedAt > before.updatedAt);
    assert.equal(open().read('user-a').commands[0].text, 'retry succeeds');
  });
});

test('rename failure preserves the previous file and removes staging files before retry', { concurrency: false }, async () => {
  await fixture(async ({ api, file, dir, open }) => {
    await put(api, 'old');
    const before = api.read('user-a');
    const bytes = disk(file);
    await inject(dir, 'renameSync', async () => {
      await assert.rejects(put(api, 'not committed'), { code: 'EIO' });
    });
    assert.deepEqual(disk(file), bytes, 'failed replacement must never unlink the last committed file');
    assert.deepEqual(api.read('user-a'), before);
    assert.deepEqual(open().read('user-a'), before);
    assert.deepEqual(fs.readdirSync(dir), ['commands.json'], 'failed staging files must be removed');
    assert.equal((await put(api, 'after recovery')).status, 200);
    assert.equal(open().read('user-a').commands[0].text, 'after recovery');
  });
});

test('failed removal preserves both accounts and retries without changing the other account', { concurrency: false }, async () => {
  await fixture(async ({ api, file, dir, open }) => {
    await put(api, 'owner');
    await put(api, 'other', 'desktop-b');
    const before = api.read('user-a');
    const other = api.read('user-b');
    const bytes = disk(file);
    await inject(dir, 'writeFileSync', async () => {
      assert.throws(() => api.remove('user-a'), { code: 'EIO' });
    });
    assert.deepEqual(api.read('user-a'), before);
    assert.deepEqual(api.read('user-b'), other);
    assert.deepEqual(disk(file), bytes);
    assert.deepEqual(open().read('user-a'), before);
    api.remove('user-a');
    assert.deepEqual(api.read('user-a'), { updatedAt: 0, commands: [] });
    assert.deepEqual(open().read('user-a'), { updatedAt: 0, commands: [] });
    assert.deepEqual(open().read('user-b'), other);
  });
});

test('failed removal replacement also retains committed bytes and cleans staging files', { concurrency: false }, async () => {
  await fixture(async ({ api, file, dir, open }) => {
    await put(api, 'owner');
    const before = api.read('user-a');
    const bytes = disk(file);
    await inject(dir, 'renameSync', async () => {
      assert.throws(() => api.remove('user-a'), { code: 'EIO' });
    });
    assert.deepEqual(disk(file), bytes);
    assert.deepEqual(api.read('user-a'), before);
    assert.deepEqual(open().read('user-a'), before);
    assert.deepEqual(fs.readdirSync(dir), ['commands.json']);
    api.remove('user-a');
    assert.deepEqual(open().read('user-a'), { updatedAt: 0, commands: [] });
  });
});

test('removing an unknown account performs no write and preserves committed data', { concurrency: false }, async () => {
  await fixture(async ({ api, file, dir }) => {
    await put(api, 'owner');
    const before = api.read('user-a');
    const bytes = disk(file);
    const original = fs.writeFileSync;
    let attempted = false;
    fs.writeFileSync = function (target, ...args) {
      if (typeof target === 'string' && path.resolve(target).startsWith(dir + path.sep)) attempted = true;
      return original.call(this, target, ...args);
    };
    try { api.remove('missing-user'); api.remove(''); }
    finally { fs.writeFileSync = original; }
    assert.equal(attempted, false);
    assert.deepEqual(api.read('user-a'), before);
    assert.deepEqual(disk(file), bytes);
  });
});

test('the documented no-file in-memory mode still saves and removes commands', { concurrency: false }, async () => {
  const { createUserCommands } = await modulePromise;
  const api = createUserCommands({ accounts });
  const first = await put(api, 'one');
  const second = await put(api, 'two');
  assert.equal(first.status, 200);
  assert.equal(second.status, 200);
  assert.ok(second.body.updatedAt > first.body.updatedAt);
  assert.equal(api.read('user-a').commands[0].text, 'two');
  api.remove('user-a');
  assert.deepEqual(api.read('user-a'), { updatedAt: 0, commands: [] });
});
