// Phone project creation against real assets and isolated HTTP/SSE fixtures.
// No signed-in desktop navigation, stored user data, or real model submissions.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const os = require('node:os');
const { pathToFileURL } = require('node:url');
if (process.platform === 'win32') {
  const childProcess = require('node:child_process');
  const { spawn } = childProcess;
  childProcess.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
  require('node:module').syncBuiltinESMExports();
}
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE || path.join(os.tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const sourcePath = process.env.LINGER_MOBILE_PROJECT_SOURCE;
const fixtureUser = 'fixture-user', fixtureWorkspace = 'project-routing-fixture';
const projectA = 'C:/fixture/alpha', projectB = 'C:/fixture/beta', oldProjectA = 'C:/old/alpha';
const sessions = [
  { id: 'chatgpt-alpha', platform: 'chatgpt', workspace: projectA, workspaceSource: 'authoritative', lastTs: 200, messages: [] },
  { id: 'chatgpt-beta', platform: 'chatgpt', workspace: projectB, workspaceSource: 'authoritative', lastTs: 100, messages: [] },
  { id: 'chatgpt-old-alpha', platform: 'chatgpt', workspace: oldProjectA, workspaceSource: 'authoritative', lastTs: 50, messages: [] },
];
const streams = new Map(), requests = [], errors = [];
let unavailableWorkspaces = [oldProjectA];
let phoneAssets;
let revision = 0;
const frame = view => ({ sessions, viewSessionId: view || null,
  activeSession: sessions.find(s => s.id === view) || null,
  bridgeConnected: true, chatgptPortUp: true,
  waitSnapshot: { queueLength: 0, sessionQueueCounts: {}, sessionFronts: {}, sessionRuntimeStatuses: {} },
  composerLive: {}, busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] }, ts: ++revision,
});
const push = () => { for (const { res, view } of streams.values()) res.write('event: state\ndata: ' + JSON.stringify(frame(view)) + '\n\n'); };
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://localhost'), route = url.pathname;
  const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
  let raw = ''; for await (const chunk of req) raw += chunk;
  const body = raw ? JSON.parse(raw) : {};
  if (route.startsWith('/api/')) requests.push({ route, method: req.method, body });
  if (route === '/api/connection') return json({ ok: true, userId: fixtureUser, workspaceId: fixtureWorkspace,
    generation: 1, capabilities: ['workspace-guard-v1'] });
  if (route === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    const client = url.searchParams.get('client');
    const entry = { res, view: null };
    streams.set(client, entry);
    res.on('close', () => { if (streams.get(client) === entry) streams.delete(client); }); return push();
  }
  if (route === '/api/state') return json(frame(url.searchParams.get('view')));
  if (route === '/api/view') {
    const entry = streams.get(url.searchParams.get('client'));
    if (entry) entry.view = body.sessionId;
    return json({ ok: true, frame: frame(body.sessionId) });
  }
  if (route === '/api/chatgpt/models' || route === '/api/session-model') return json({
    ok: true, engine: 'chatgpt', model: 'default', models: [{ id: 'default', label: '默认' }],
  });
  if (route === '/api/compose/workspace-availability') return json({ ok: true, unavailableWorkspaces });
  if (route === '/api/chatgpt/create') {
    const id = 'chatgpt-created-' + sessions.length;
    sessions.push({ id, platform: 'chatgpt', title: id, workspace: body.cwd,
      workspaceSource: 'authoritative', lastTs: Date.now(), messageCount: 0, messages: [] });
    json({ ok: true, sessionId: id, draft: true, threadId: '' }); return push();
  }
  if (route.startsWith('/api/')) return json({ ok: true, models: [], clients: [], commands: [], steps: [] });
  if (route === '/app.js' && sourcePath) {
    res.setHeader('content-type', 'text/javascript'); return res.end(fs.readFileSync(sourcePath));
  }
  const asset = phoneAssets.get(route === '/' ? '/index.html' : route);
  if (!asset) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', asset.type);
  res.end(asset.bytes);
});

(async () => {
  let browser;
  try {
    const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href);
    phoneAssets = loadPhoneShell().resources;
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    const origin = 'http://127.0.0.1:' + server.address().port;
    browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.evaluateOnNewDocument(({ paths, user, workspace }) => {
      const scope = 'linger.partition.' + JSON.stringify([location.origin, user, workspace]) + '.';
      localStorage.setItem(scope + 'linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem(scope + 'linger.mobile.groupCollapsed.v1', JSON.stringify(paths.map(cwd => cwd.toLowerCase())));
      window.__stateFrames = 0;
      const NativeEventSource = window.EventSource;
      window.EventSource = class extends NativeEventSource {
        constructor(...args) { super(...args); this.addEventListener('state', () => window.__stateFrames++); }
      };
    }, { paths: [projectA, projectB, oldProjectA], user: fixtureUser, workspace: fixtureWorkspace });
    const head = cwd => '.group-head[data-group-key="' + cwd.toLowerCase() + '"]';
    const plus = cwd => head(cwd) + ' .group-add';
    const tap = selector => page.$eval(selector, element => element.click());
    const pointFor = async selector => {
      const point = await page.waitForFunction(selector => {
        const button = document.querySelector(selector);
        if (!button || button.disabled) return false;
        const rect = button.getBoundingClientRect();
        const x = rect.left + rect.width / 2, y = rect.top + rect.height / 2;
        return button.contains(document.elementFromPoint(x, y)) && { x, y };
      }, {}, selector);
      try { return await point.jsonValue(); } finally { await point.dispose(); }
    };
    const ready = () => page.waitForFunction(() => !document.getElementById('compose-btn').disabled &&
      document.querySelectorAll('.group-add').length >= 2 &&
      [...document.querySelectorAll('.group-add')].every(button => !button.disabled));
    const opened = async cwd => {
      await page.waitForSelector('#compose-sheet:not([hidden])');
      assert.equal(await page.$eval('#compose-grok-workspace-path', element => element.textContent), cwd,
        'The compose sheet must retain the project whose + was pressed');
      await page.waitForFunction(() => !document.getElementById('compose-send').disabled);
    };
    const sync = async () => {
      const before = await page.evaluate(() => window.__stateFrames);
      push(); await page.waitForFunction(before => window.__stateFrames > before, {}, before);
    };
    await page.goto(origin + '/#k=fixture', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector(plus(projectB));

    await ready(); await tap(plus(oldProjectA));
    await page.waitForSelector('#compose-grok-workspace-unavailable:not([hidden])');
    assert.equal(await page.$eval('#compose-grok-workspace-path', element => element.textContent), oldProjectA);
    await tap('#compose-grok-workspace-trigger');
    const option = cwd => `#compose-grok-workspaces [data-workspace="${cwd}"]`;
    assert.equal(await page.$eval(option(oldProjectA), element => element.disabled), true);
    assert.equal(await page.$eval(option(oldProjectA) + ' .pick-tag-unavailable:not([hidden])', element => element.textContent), '目录不可用');
    assert.equal(await page.$eval(option(projectA), element => element.disabled), false);
    assert.equal(await page.$eval('#compose-send', element => element.disabled), true);
    await tap('#compose-send');
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').length, 0);
    await tap(option(projectA)); await opened(projectA); await tap('#compose-close');

    unavailableWorkspaces = [];
    await ready(); await tap(plus(oldProjectA)); await opened(oldProjectA);
    assert.ok(await page.$eval('#compose-grok-workspace-unavailable', element => element.hidden));
    await tap('#compose-close');
    console.log('PASS: missing project is marked and disabled; its active namesake and restored directory remain selectable');

    // Remember A, then choose B from its group. A must not leak into B.
    await ready(); await tap(plus(projectA)); await opened(projectA); await tap('#compose-close');
    await ready(); await tap(plus(projectB)); await opened(projectB); await tap('#compose-close');
    console.log('PASS: ordinary project switches override the previously selected workspace');

    // A state frame can reorder groups while the finger is on the + control.
    // Use real touch dispatch: DOM .click() cannot reproduce a retargeted tap.
    await ready();
    const cdp = await page.createCDPSession();
    const point = await pointFor(plus(projectA));
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] });
    sessions[1].lastTs = 300;
    await sync();
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await opened(projectA);
    await tap('#compose-close');

    // A cancelled touch must release deferred updates and must not open/create.
    await ready();
    sessions[0].lastTs = 400; await sync();
    const cancelledPoint = await pointFor(plus(projectA));
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [cancelledPoint] });
    sessions[1].lastTs = 500; await sync();
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] });
    await page.waitForFunction(key => document.querySelector('.group-head')?.dataset.groupKey === key, {}, projectB.toLowerCase());
    assert.ok(await page.$eval('#compose-sheet', element => element.hidden), 'Cancel does not open the compose sheet');
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').length, 0);
    await cdp.detach();
    console.log('PASS: cancelled touch releases the pending list update without opening or creating a session');

    // Send both mouse and touch input in the same viewport so reloading the
    // fixture cannot move the list while the mouse is held down.
    await ready();
    await page.evaluate(() => document.addEventListener('pointerdown', event => {
      window.fixturePointerType = event.pointerType;
    }, { capture: true, once: true }));
    const pointerPoint = await pointFor(plus(projectA));
    await page.mouse.move(pointerPoint.x, pointerPoint.y); await page.mouse.down();
    sessions[0].lastTs = 600; await sync();
    await page.mouse.up();
    assert.equal(await page.evaluate(() => window.fixturePointerType), 'mouse');
    await opened(projectA);
    await tap('#compose-close');
    await page.waitForFunction(key => document.querySelector('.group-head')?.dataset.groupKey === key, {}, projectA.toLowerCase());
    console.log('PASS: mid-pointer SSE reorder keeps its original project and applies the deferred frame afterwards');

    // The next native touch uses the new order normally; it must not inherit A.
    await ready();
    const nextPoint = await pointFor(plus(projectB));
    await page.touchscreen.tap(nextPoint.x, nextPoint.y); await opened(projectB);
    const responsePending = page.waitForResponse(response => new URL(response.url()).pathname === '/api/chatgpt/create');
    await page.$eval('#compose-send', button => { button.click(); button.click(); });
    const response = await responsePending, result = await response.json();
    assert.equal(JSON.parse(response.request().postData()).cwd, projectB);
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').length, 1, 'Double submit creates exactly one draft');
    assert.equal(sessions.find(s => s.id === result.sessionId).workspace, projectB);
    assert.equal(requests.filter(r => r.route === '/api/reply').length, 0);
    assert.deepEqual(errors, []);
    console.log('PASS: mid-touch SSE reorder keeps the pressed project; one correctly grouped draft; no model prompts');
  } finally {
    if (browser) await browser.close();
    for (const { res } of streams.values()) res.end();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
