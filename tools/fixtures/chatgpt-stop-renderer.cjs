// Run Linger's CDP expression in a private renderer with the local app-server protocol.
'use strict';
const assert = require('node:assert/strict');
const { randomUUID } = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const vm = require('node:vm');

async function stopRenderer(mode, threadId, root) {
  const requests = [], legacyRequests = [];
  const listeners = new Set();
  const modern = mode.startsWith('renderer-modern');
  const location = { origin: modern ? 'file://' : 'app://-' };
  const unloaded = mode.startsWith('renderer-unloaded-');
  const completed = mode === 'renderer-unloaded-completed';
  let active = mode !== 'renderer-idle' && !completed;
  let turn = 'exact-turn', remainingActiveReads = 0;
  const appServer = {
    async request({ hostId, request }) {
      requests.push(request);
      assert.equal(hostId, 'local');
      assert.equal(request.params.threadId, threadId);
      const message = { id: request.id };
      switch (request.method) {
        case 'thread/read':
          assert.equal(request.params.includeTurns, false);
          if (remainingActiveReads > 0 && --remainingActiveReads === 0) active = false;
          message.result = { thread: { id: mode === 'renderer-wrong-thread' ? 'other' : threadId,
            modelProvider: 'openai', status: { type: unloaded ? 'notLoaded' : active ? 'active' : 'idle' } } };
          break;
        case 'thread/turns/list': {
          assert.equal(request.params.limit, 1);
          assert.equal(request.params.sortDirection, 'desc');
          assert.equal(request.params.itemsView, 'summary');
          const status = active ? 'inProgress' : completed ? 'completed' : 'interrupted';
          message.result = { data: [{ id: turn, status }] };
          break;
        }
        case 'turn/interrupt':
          assert.equal(request.params.turnId, 'exact-turn');
          if (mode.endsWith('-rejected')) {
            message.error = { code: -32000, message: 'Turn no longer matches' };
          } else {
            message.result = {};
            if (mode === 'renderer-newer') turn = 'later-turn';
            else if (mode !== 'renderer-unconfirmed') remainingActiveReads = 2;
          }
          break;
        default: throw Error('Unexpected method ' + request.method);
      }
      const data = { type: 'mcp-response', hostId, message };
      if (modern && request.method === 'thread/turns/list') return data;
      for (const listener of [...listeners]) listener({ source: window, origin: location.origin, data });
    }
  };
  const window = {
    addEventListener: (_, listener) => listeners.add(listener),
    removeEventListener: (_, listener) => listeners.delete(listener),
    electronBridge: { async sendMessageFromView(message) {
      assert.equal(message.type, 'mcp-request');
      if (modern) {
        legacyRequests.push(message.request);
        throw Error('"mcp-request" is not implemented in Electron.');
      }
      await appServer.request(message);
    } }
  };
  const scripts = [];
  let serviceKey;
  if (modern) {
    serviceKey = 'lingerFixture-' + randomUUID();
    const entry = path.join(root, 'desktop-entry.mjs');
    fs.writeFileSync(entry, `export const __webpack_require__ = { c: { services: { exports: {
      setAppServices() {}, appServices: globalThis[${JSON.stringify(serviceKey)}]
    } } } };`);
    globalThis[serviceKey] = { appServer };
    scripts.push({ type: 'module', src: pathToFileURL(entry).href });
  }
  let renderer;
  try {
    renderer = await serveRenderer(window, mode !== 'renderer-no-client', { scripts, location });
  } catch (error) {
    if (serviceKey) delete globalThis[serviceKey];
    throw error;
  }
  return { ...renderer, requests, legacyRequests, async close() {
    if (serviceKey) delete globalThis[serviceKey];
    await renderer.close();
  } };
}

async function serveRenderer(window, listMainPage = true, { scripts = [], location = { origin: 'app://-' } } = {}) {
  const { WebSocketServer } = require(require.resolve('ws', {
    paths: [__dirname, process.env.LINGER_PUPPETEER_PATH, path.join(os.tmpdir(), 'linger-mobile-probe'),
      '/tmp/linger-mobile-probe'].filter(Boolean)
  }));
  const context = vm.createContext({ window, document: { scripts }, location, crypto: { randomUUID }, setTimeout, clearTimeout });
  const server = http.createServer((req, res) => {
    const page = { type: 'page', url: 'app://-/index.html',
      webSocketDebuggerUrl: 'ws://127.0.0.1:' + server.address().port + '/main' };
    res.setHeader('Content-Type', 'application/json');
    res.end(JSON.stringify(req.url === '/json/list' && listMainPage ? [page] : []));
  });
  const sockets = new WebSocketServer({ server });
  sockets.on('connection', socket => socket.on('message', async raw => {
    const { id, method, params } = JSON.parse(raw);
    try {
      assert.equal(method, 'Runtime.evaluate');
      const value = await vm.runInContext(params.expression, context, {
        importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
      });
      socket.send(JSON.stringify({ id, result: { result: { value } } }));
    } catch (error) {
      socket.send(JSON.stringify({ id, error: { code: -32000, message: error.message } }));
    }
  }));
  await new Promise((resolve, reject) => server.once('error', reject).listen(0, '127.0.0.1', resolve));
  return {
    port: server.address().port,
    async close() {
      for (const socket of sockets.clients) socket.terminate();
      await new Promise(resolve => sockets.close(resolve));
      await new Promise(resolve => server.close(resolve));
    }
  };
}

module.exports = stopRenderer;
module.exports.serveRenderer = serveRenderer;
