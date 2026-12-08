// --send creates one diagnostic chat and sends one actual native image prompt.
// --resume only verifies the retained diagnostic; never resends a model prompt.
'use strict';
const fs = require('node:fs'), path = require('node:path'), assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const resume = process.argv.includes('--resume');
const nativeOrigin = process.argv.includes('--native-origin');
const proofName = nativeOrigin ? 'image-sync-native-origin' : 'image-sync';
if (!resume && !process.argv.includes('--send')) throw Error('Use --send or --resume');
const home = path.join(process.env.APPDATA, 'com.linger.app');
const settings = JSON.parse(fs.readFileSync(path.join(home, 'settings.json'), 'utf8'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const auth = encodeURIComponent(settings.mobileSyncToken);
const marker = path.join(__dirname, '../.linger-recon/' + proofName + '-live-session.json');
const output = path.join(__dirname, '../.linger-recon');
const api = async (route, body) => {
  const response = await fetch(origin + route + (route.includes('?') ? '&' : '?') + 'k=' + auth,
    { signal: AbortSignal.timeout(60000), headers: { 'content-type': 'application/json' },
      ...(body === undefined ? {} : { method: 'POST', body: JSON.stringify(body) }) });
  const result = await response.json();
  assert.ok(response.ok, 'HTTP ' + response.status + ': ' + (result.error || 'failed'));
  return result;
};
// A minimized Electron page throttles setTimeout. Keep this test's CDP focus
// emulation scoped to its connection; do not change the user's window state.
async function nativeFocusLease() {
  let targets;
  for (const host of ['127.0.0.1', '[::1]']) {
    try { targets = await (await fetch('http://' + host + ':9334/json/list', { signal: AbortSignal.timeout(2000) })).json(); break; } catch {}
  }
  const target = targets?.find(p => p.type === 'page' && p.url === 'app://-/index.html');
  assert.ok(target, 'Native desktop CDP page');
  const socket = new WebSocket(target.webSocketDebuggerUrl), pending = new Map(); let next = 0;
  socket.addEventListener('message', event => {
    const reply = JSON.parse(event.data), handler = pending.get(reply.id);
    if (handler) { pending.delete(reply.id); reply.error ? handler.reject(Error(JSON.stringify(reply.error))) : handler.resolve(reply.result); }
  });
  await new Promise((resolve, reject) => { socket.addEventListener('open', resolve); socket.addEventListener('error', reject); });
  const call = (method, params) => new Promise((resolve, reject) => {
    const id = ++next, timer = setTimeout(() => { pending.delete(id); reject(Error(method + ' timeout')); }, 5000);
    pending.set(id, { resolve: result => { clearTimeout(timer); resolve(result); }, reject: error => { clearTimeout(timer); reject(error); } });
    socket.send(JSON.stringify({ id, method, params }));
  });
  try { await call('Emulation.setFocusEmulationEnabled', { enabled: true }); }
  catch (error) { socket.close(); throw error; }
  return async () => { try { await call('Emulation.setFocusEmulationEnabled', { enabled: false }); } finally { socket.close(); } };
}
let releaseNativeFocus;
(async () => {
  releaseNativeFocus = await nativeFocusLease();
  const image = { name: '双向图片同步验证.png', mimeType: 'image/png',
    data: fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-icon.png')).toString('base64') };
  const text = (nativeOrigin ? '客户端发图回归验证' : '图片同步回归验证') + '：请用一句中文描述所附图片，直接给出最终答复，不调用工具，不修改文件。';
  const helper = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
  let created;
  if (resume) created = JSON.parse(fs.readFileSync(marker, 'utf8'));
  else if (nativeOrigin) {
    fs.writeFileSync(marker, JSON.stringify({ sendStarted: true, at: new Date().toISOString() }, null, 2));
    const sent = await evaluate(`(async()=>{const ui=${helper};return await ui.send({threadId:'native-image-origin-check',focus:'new',phone:false,text:${JSON.stringify(text)},images:${JSON.stringify([image])}});})()`);
    assert.equal(sent.ok, true, JSON.stringify(sent));
    let threadId = sent.threadId;
    for (let n = 0; !/^[a-f0-9-]{36}$/i.test(threadId || '') && n < 40; n++) {
      const bound = await evaluate(`(()=>{const ui=${helper};return ui.resolveThread({threadId:${JSON.stringify(sent.threadId)}});})()`);
      if (bound.ok) threadId = bound.threadId;
      else await new Promise(resolve => setTimeout(resolve, 100));
    }
    assert.match(threadId || '', /^[a-f0-9-]{36}$/i, 'Native draft resolves to a persisted backend thread');
    created = { sessionId: 'chatgpt-' + threadId };
    fs.writeFileSync(marker, JSON.stringify(created, null, 2));
  } else created = await api('/api/chatgpt/create', { cwd: path.resolve(__dirname, '..').replaceAll('\\', '/') });
  assert.ok(created.sessionId, 'No confirmed session; inspect the retained native-send marker before retrying');
  if (!resume && !nativeOrigin) {
    // Persist identity before submission so a timeout can only be resumed.
    fs.writeFileSync(marker, JSON.stringify({ sessionId: created.sessionId }, null, 2));
    const sent = await api('/api/reply', { sessionId: created.sessionId, text, images: [image], queue: true });
    assert.equal(sent.ok, true);
  }
  console.log(JSON.stringify({ sessionId: created.sessionId, resumed: resume }));
  let session;
  for (let n = 0; n < 120; n++) {
    session = (await api('/api/state?view=' + encodeURIComponent(created.sessionId))).activeSession;
    if (session?.messages?.some(m => m.role === 'assistant' && m.body.trim())) break;
    await new Promise(resolve => setTimeout(resolve, 1000));
  }
  const users = session.messages.filter(m => m.role === 'user' && m.body.includes(text));
  assert.equal(users.length, 1, 'Exactly one user message survives native ingress adoption');
  assert.ok(users[0].body.includes(image.data), 'Original image pixels are retained');
  assert.ok(session.messages.some(m => m.role === 'assistant' && m.body.trim()), 'Native image turn has a final answer');
  const stored = JSON.parse(fs.readFileSync(path.join(home, 'sessions.json'), 'utf8')).sessions.find(s => s.id === created.sessionId);
  const thread = stored.chatgptThreadId || stored.pageThreadId;
  assert.ok(thread, 'Exact native thread identity');
  const native = await evaluate(`(async()=>{
    const ui=${helper};const opened=await ui.openThread(${JSON.stringify(thread)});if(!opened.ok)return opened;
    let user;
    for(let n=0;n<40;n++){
      const main=[...document.querySelectorAll('[data-codex-history-swipe-page]')].find(n=>n.getBoundingClientRect().width>0&&
        !n.closest('[inert], [aria-hidden="true"], [data-app-shell-active-page="false"]'));
      user=[...(main?.querySelectorAll('[data-markdown-text-tone="user-message"]')||[])].find(n=>n.textContent.includes(${JSON.stringify(text)}));
      if(user)break;await new Promise(r=>setTimeout(r,100));
    }
    const turn=user?.closest('[data-content-search-turn-key]');
    user?.scrollIntoView({block:'center'});
    for(let n=0;n<40&&!([...turn?.querySelectorAll('img')||[]].some(i=>i.naturalWidth===256));n++)await new Promise(r=>setTimeout(r,100));
    return{ok:true,userFound:!!user,legacyPathNote:!!user?.textContent.includes('[Image #'),images:[...(turn?.querySelectorAll('img')||[])].map(i=>({width:i.naturalWidth,height:i.naturalHeight,alt:i.alt}))};
  })()`);
  assert.equal(native.userFound, true, JSON.stringify(native));
  assert.equal(native.legacyPathNote, false);
  assert.ok(native.images.some(i => i.width === 256 && i.height === 256), 'Native desktop user bubble decodes the image: ' + JSON.stringify(native));
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  const errors = [];
  try {
    const page = await browser.newPage(); page.on('pageerror', e => errors.push(e.message));
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await page.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-item[data-session-id="' + created.sessionId + '"]');
    await page.$eval('.session-item[data-session-id="' + created.sessionId + '"]', row => row.click());
    await page.waitForFunction(() => [...document.querySelectorAll('#messages .msg-user img')].some(i => i.naturalWidth === 256));
    await page.screenshot({ path: path.join(output, proofName + '-phone.png') });
  } finally { await browser.close(); }
  assert.deepEqual(errors, []);
  let pc;
  const pcPorts = process.env.LINGER_PC_CDP_PORT ? [process.env.LINGER_PC_CDP_PORT] : [9465, 9336, 9223];
  for (const port of pcPorts) {
    try {
      const targets = await (await fetch('http://127.0.0.1:' + port + '/json/list', { signal: AbortSignal.timeout(1500) })).json();
      if (targets.some(t => t.type === 'page' && /tauri\.localhost/.test(t.url))) {
        pc = await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + port, defaultViewport: null }); break;
      }
    } catch {}
  }
  assert.ok(pc, 'Linger desktop debug endpoint is available');
  let pcPage, previousSession, previousFilter;
  try {
    pcPage = (await pc.pages()).find(p => p.url().includes('tauri.localhost'));
    assert.ok(pcPage, 'Real Linger desktop webview');
    previousSession = await pcPage.evaluate(async () => (await window.__TAURI_INTERNALS__.invoke('get_state')).activeSessionId);
    previousFilter = await pcPage.$eval('.linger-ui-sidebar__status-chip--on', button => button.textContent.replace(/\d+/g, ''));
    // A completed diagnostic is absent from the user's Waiting filter.
    await pcPage.$$eval('.linger-ui-sidebar__status-chip', buttons => buttons.find(b => b.textContent.startsWith('全部')).click());
    await pcPage.waitForSelector('[data-session-id="' + created.sessionId + '"]');
    await pcPage.$eval('[data-session-id="' + created.sessionId + '"]', row => row.click());
    const src = 'data:image/png;base64,' + image.data;
    await pcPage.waitForFunction(src => [...document.querySelectorAll('img.linger-ui-user-inline-image')]
      .some(i => i.getAttribute('src') === src && i.naturalWidth === 256), { timeout: 15000 }, src);
    const handle = await pcPage.evaluateHandle(src => [...document.querySelectorAll('img.linger-ui-user-inline-image')]
      .find(i => i.getAttribute('src') === src), src);
    await handle.asElement().screenshot({ path: path.join(output, proofName + '-linger-pc.png') });
  } finally {
    if (pcPage && previousSession) await pcPage.$eval('[data-session-id="' + previousSession + '"]', row => row.click()).catch(() => {});
    if (pcPage && previousFilter) await pcPage.$$eval('.linger-ui-sidebar__status-chip', (buttons, label) =>
      buttons.find(b => b.textContent.replace(/\d+/g, '') === label)?.click(), previousFilter).catch(() => {});
    pc.disconnect();
  }
  const result = { ok: true, sessionId: created.sessionId, thread, nativeUserBubbleImages: native.images,
    lingerOriginalPixels: true, userMessages: users.length, phoneImageDecoded: true, actualPcImageDecoded: true, pageErrors: errors.length };
  fs.writeFileSync(path.join(output, proofName + '-live-result.json'), JSON.stringify(result, null, 2));
  console.log(JSON.stringify(result));
})().catch(error => { console.error(error.message.replaceAll(settings.mobileSyncToken, '<redacted>')); process.exitCode = 1; })
  .finally(async () => { if (releaseNativeFocus) await releaseNativeFocus(); });
