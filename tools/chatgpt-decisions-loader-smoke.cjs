// Exercise renderer discovery without a desktop window or a live approval.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { webcrypto: crypto } = require('node:crypto');

const adapter = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_decisions_ui.js'), 'utf8')
  .replace(/\bimport\(/g, 'loadModule(');
const base = 'app://-/assets/';
const approval = { id: 71, method: 'item/commandExecution/requestApproval', params: { threadId: 'bound', command: 'fixture' } };

// Optional acceptance against a packaged renderer. Read its ASAR directly so
// the installed app, account and approval callbacks are never opened.
function readPackagedRenderer(archive) {
  const fd = fs.openSync(archive, 'r');
  const read = (length, offset) => {
    const result = Buffer.alloc(length);
    assert.equal(fs.readSync(fd, result, 0, length, offset), length);
    return result;
  };
  try {
    const header = read(16, 0), baseOffset = 8 + header.readUInt32LE(4);
    const web = JSON.parse(read(header.readUInt32LE(12), 16)).files.webview.files;
    const text = file => read(file.size, baseOffset + Number(file.offset)).toString();
    const files = web.assets.files;
    const entries = [...text(web['index.html']).matchAll(/<script type="module" src="\/assets\/([^"]+)"/g)].map(match => match[1]);
    const runtimeEntries = entries.filter(name => /export\s*\{[\w$]+ as __webpack_require__\}/.test(text(files[name])));
    assert.equal(runtimeEntries.length, 1, 'one packaged entry exports the active runtime');
    const stateFactory = source => ['status:"unavailable",client:null', '"request-only"', '"disconnected"'].every(marker => source.includes(marker));
    const factories = new Map();
    for (const [name, file] of Object.entries(files.async.files)) {
      if (!name.endsWith('.js')) continue;
      const source = text(file);
      if (!stateFactory(source)) continue;
      // These chunks register factories; their application code stays dormant.
      const declarations = source.replace(/export const /g, 'const ')
        .replaceAll('import.meta.url', JSON.stringify(base + 'async/' + name));
      const modules = vm.runInNewContext(declarations + '\n__webpack_modules__');
      for (const [id, factory] of Object.entries(modules)) {
        if (stateFactory(String(factory))) factories.set(id, factory);
      }
    }
    assert.equal(factories.size, 1, 'one registered host connection module across packaged chunks');
    return { entries, runtimeEntry:runtimeEntries[0], state:[...factories][0] };
  } finally { fs.closeSync(fd); }
}

function setup({ legacy = false, indirect = false, packaged } = {}) {
  let host = 'local', requests = [approval], active = true, released = 0;
  const callbacks = [], reads = [], imports = [], scope = {id: Symbol('local scope')};
  const freshManager = () => ({
    replyWithUserInputResponse() {},
    async getWorkInProgress() {
      return active ? [{kind:'pending-request',conversationId:'bound'}, {kind:'pending-request',conversationId:'foreign'}] : [];
    },
    async getConversation(id) {
      reads.push(id);
      return id === 'bound' ? {requests, turns:[], [Symbol.dispose]() { released++; }} : null;
    },
    async replyWithCommandExecutionApprovalDecision(...args) { callbacks.push(args); requests = []; active = false; },
  });
  let manager = freshManager();
  const family = {scope, kind:'signal-family', read(node, chain, key) {
    assert.equal(chain.get(scope.id), node);
    assert.equal(key, 'local');
    return legacy ? manager : {status:'ready',client:{hostId:host,rpc:manager}};
  }};
  function stateModule() {
    return [{status:"unavailable",client:null}, "request-only", "disconnected"];
  }
  const [moduleId, factory] = packaged?.state || ['runtime-opaque-id', stateModule];
  const exports = {opaque:family};
  if (packaged) {
    delete exports.opaque;
    // Execute the package's host-state declaration with in-memory signals.
    // Computed selectors are siblings of the live connection family.
    const dependencies = () => ({u:scope, bD:()=>family, i1:()=>({kind:'readable-family',scope})});
    dependencies.d = (target, _getters, values) => Object.assign(target, values);
    factory({}, exports, dependencies);
  }
  const runtime = {c:{[moduleId]:{exports}}, m:{[moduleId]:factory}};
  const urls = packaged?.entries || (legacy ? ['index-test.js'] : ['98123.feed1234.js', '72654.ef0123ab.js']);
  const element = {__reactFiberFixture: {memoizedProps:{value:new Map([[scope.id, {}]])}}};
  const run = vm.runInNewContext(adapter, {
    crypto, TextEncoder, URL, Map, Symbol, window:{},
    document: {scripts:urls.map(file=>({src:base+file})),querySelectorAll:()=>[element]},
    fetch: async url => {
      const source = {
        [base+'index-test.js']: indirect ? 'import("./app-main-test.js")' : 'import("./app-initial-test.js")',
        [base+'app-main-test.js']: 'import("./app-initial-test.js")',
        [base+'app-initial-test.js']: 'f=g(h,(k,{scope:s})=>{if(k!==`local`)return null;let m;return m});export{f as z}',
      }[url];
      assert.ok(source, 'only local bootstrap assets may be fetched');
      return {text:async()=>source};
    },
    loadModule: async url => {
      imports.push(url);
      if (legacy) { assert.equal(url,base+'app-initial-test.js'); return {z:family}; }
      assert.ok(urls.includes(url.slice(base.length)));
      return url === base + (packaged?.runtimeEntry || '72654.ef0123ab.js') ? {__webpack_require__:runtime} : {};
    },
  });
  return { factory:run, reads, callbacks, imports, get released() {return released;},
    rotate() { manager = freshManager(); }, remote() { host = 'remote'; } };
}

(async () => {
  const packaged = process.argv[2] ? readPackagedRenderer(process.argv[2]) : null;
  const f = setup({packaged});
  const args = {threadIds:['bound','idle','bound']};
  const card = (await f.factory(args)).threads[0].decision;
  assert.equal(card.bubbleId,'71');
  assert.deepEqual(f.reads,['bound']);
  assert.equal(f.released,1);
  const entries = packaged?.entries.length || 2;
  assert.equal(f.imports.length,entries);
  const answer = {op:'resolve',threadId:'bound',requestId:'71',kind:'run_terminal',action:'accept',expectedOwner:card.ownerId,expectedRevision:card.sourceRevision};
  f.rotate();
  await assert.rejects(f.factory(answer),/已改变/);
  assert.equal(f.callbacks.length,0);
  const rebound = (await f.factory(args)).threads[0].decision;
  await f.factory({...answer,expectedOwner:rebound.ownerId});
  assert.deepEqual(f.callbacks,[['bound',71,'accept']]);
  const reconciled = (await f.factory(args)).threads[0];
  assert.equal(reconciled.available,true);
  assert.equal(reconciled.decision,null);
  const count = f.reads.length;
  await f.factory(args);
  assert.equal(f.reads.length,count,'idle conversations require no history RPC');
  assert.equal(f.imports.length,entries,'reuse existing module context');
  f.remote();
  await assert.rejects(f.factory(args),/未连接/);
  for (const indirect of [false,true]) {
    const legacy = setup({legacy:true,indirect});
    assert.equal((await legacy.factory(args)).threads[0].decision.bubbleId,'71');
  }
  console.log('ChatGPT renderer discovery passed for numbered RPC modules and direct/indirect legacy entry points.');
  if (packaged) console.log('Verified the installed renderer’s ' + entries + ' entry assets and packaged connection module with fixture RPCs.');
})().catch(error=>{console.error(error);process.exitCode=1;});
