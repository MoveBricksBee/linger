// Private phone shell, desktop receipts, and real browser IndexedDB.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), http = require('node:http'), path = require('node:path');
const { pathToFileURL } = require('node:url');
const childProcess = require('node:child_process');
const spawn = childProcess.spawn;
childProcess.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const { chromium, webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE ||
  (process.platform === 'win32' ? 'D:/Python/Lib/site-packages/playwright/driver/package' : 'playwright'));
const edge = process.env.CHROME_PATH || (process.platform === 'win32' ? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe' : null);
const output = process.env.LINGER_TEST_OUTPUT || path.resolve('.tmp/mobile-receipt-recovery');
const sid = 'chatgpt-receipt-fixture';
const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/lWQAAAAASUVORK5CYII=', 'base64');
// Extra bytes after the PNG end marker keep the preview valid and exercise a large original upload.
const large = Buffer.concat([png, Buffer.alloc(640 * 1024, 65)]);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

(async () => {
  const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(path.resolve(__dirname, '../src-tauri/src/mobile/web'));
  const records = new Map(), modes = new Map(), streams = new Set(), errors = [], reports = [];
  const frame = view => {
    const session = { id: sid, title: '图文发送测试', platform: 'chatgpt', workspace: '/fixture', messageCount: 1, lastTs: 1 };
    return { sessions: [session], viewSessionId: view || null, activeSession: view ? { ...session, messages: [{ id: 'ready', role: 'assistant', ts: 1, body: '开始测试' }] } : null,
      waitSnapshot: { sessionRuntimeStatuses: { [sid]: { status:'waitingUser', since:1 } }, sessionFronts: { [sid]: {front:{requestId:'fixture-wait',text:'ready',since:1}} } },
      composerLive: {}, outbox: [], outboxCounts: {}, busyAuto: { sessions: {}, pending: [] }, ts: Date.now() };
  };
  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, 'http://fixture'), route = url.pathname;
      const send = (code, value) => { res.writeHead(code, { 'Content-Type':'application/json' }); res.end(JSON.stringify(value)); };
      if (route === '/_account/me') return send(200, { ok:true, kind:'phone', userId:'phone-fixture', email:'phone@example.com' });
      if (route === '/api/connection') return send(200, { ok:true, userId:'phone-fixture', workspaceId:'desk-fixture', generation:1, capabilities:['workspace-guard-v1'] });
      if (route === '/api/events') {
        res.writeHead(200, { 'Content-Type':'text/event-stream' });
        streams.add(res); res.on('close', () => streams.delete(res));
        return res.write('event: state\ndata: ' + JSON.stringify(frame(url.searchParams.get('view'))) + '\n\n');
      }
      if (route === '/api/state') return send(200, frame(url.searchParams.get('view')));
      let raw = ''; if (req.method === 'POST') for await (const part of req) raw += part;
      const body = raw ? JSON.parse(raw) : {};
      if (route === '/api/view') return send(200, { ok:true, frame:frame(body.sessionId) });
      if (route === '/api/reply') {
        const id = body.requestId;
        assert.ok(id); assert.equal(body.sessionId, sid);
        let row = records.get(id);
        if (!row) { row = { body, mode:modes.get(body.text) || 'never', posts:0, polls:0, accepted:0 }; records.set(id, row); }
        else assert.deepEqual(body, row.body, 'every retry must preserve the full original intent');
        row.posts++;
        if (row.posts === 1) assert.equal(url.searchParams.has('retryOriginal'), false);
        else assert.equal(url.searchParams.get('retryOriginal'), '1');
        if (row.mode === 'accepted-lost-ack' || row.mode === 'resume-image' && row.posts > 1) {
          row.accepted++; row.mode = 'accepted'; return send(504, { error:'lost response' });
        }
        if (row.mode === 'queued') return send(200, { ok:true, queued:true, requestId:id, id:'queue-' + id });
        return send(504, { ok:false, error:'interrupted upload' });
      }
      if (route === '/api/reply-status') {
        const id = url.searchParams.get('requestId'), row = records.get(id);
        assert.equal(url.searchParams.get('sessionId'), sid);
        if (row) row.polls++;
        if (row?.mode === 'accepted') return send(200, { ok:true, accepted:true, requestId:id });
        if (row?.mode === 'queued') return send(200, { ok:true, queued:true, requestId:id, id:'queue-' + id });
        if (row?.mode === 'never') return send(503, { ok:false, error:'desktop offline' });
        return send(404, { ok:false, deliveryUnknown:true, retryOriginal:true, requestId:id });
      }
      if (route.startsWith('/api/')) return send(200, { ok:true, models:[], clients:[], commands:[] });
      const asset = shell.resources.get(route === '/phone/' ? '/index.html' : route);
      if (!asset) return send(404, {});
      res.writeHead(200, { 'Content-Type':asset.type }); res.end(asset.bytes);
    } catch (error) { errors.push(error.stack); if (!res.headersSent) res.writeHead(500); res.end(); }
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const root = 'http://127.0.0.1:' + server.address().port + '/phone/#s=receipt-test';
  try {
    for (const [engine, type, device] of [['android-chromium', chromium, 'Pixel 5'], ['iphone-webkit', webkit, 'iPhone 13']]) {
      records.clear(); modes.clear();
      const browser = await type.launch({headless:true,...(type === chromium && edge ? {executablePath:edge} : {})});
      try {
        const ctx = await browser.newContext({...devices[device],serviceWorkers:'block'}), page = await ctx.newPage();
        await ctx.addInitScript(() => {
          localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt');
          const now = Date.now; Date.now = () => now() + Number(sessionStorage.getItem('test-clock-offset') || 0);
          let start; Object.defineProperty(window,'lingerStartMobile',{ configurable:true, get:()=>start,
            set:fn=>{start=ctx=>{window.__phone=ctx;return fn(ctx);};} });
        });
        page.on('pageerror', error => errors.push(error.stack));
        const dir = path.join(output, engine); fs.mkdirSync(dir, {recursive:true});
        const open = async () => {
          await page.locator('.session-item[data-session-id="'+sid+'"]').waitFor({state:'attached'});
          if (await page.locator('#chat-screen').isHidden()) await page.locator('.session-item[data-session-id="'+sid+'"]').tap();
          await page.locator('[data-msg-id="ready"]').waitFor();
        };
        const detailReads = new Set();
        let lastDetailRead = 0;
        page.on('request', request => {
          if (/^\/api\/(view|session-model|mirror\/[^/]+)$/.test(new URL(request.url()).pathname)) {
            detailReads.add(request); lastDetailRead = Date.now();
          }
        });
        const finishRead = request => { if (detailReads.delete(request)) lastDetailRead = Date.now(); };
        page.on('requestfinished', finishRead); page.on('requestfailed', finishRead);
        const reload = async () => {
          // WebKit reports navigation-cancelled history hydration as a page error. Keep the interrupted upload live.
          const until = Date.now() + 10000;
          while (detailReads.size || Date.now() - lastDetailRead < 200) {
            assert.ok(Date.now() < until, 'Unrelated history hydration settles before reload');
            await sleep(30);
          }
          await page.reload({waitUntil:'domcontentloaded'}); await open();
        };
        const write = async (text, mode, image) => {
          modes.set(text, mode); await page.locator('#input').fill(text);
          if (image) {
            await page.locator('#attach-input').setInputFiles({name:'original.png',mimeType:'image/png',buffer:image});
            await page.locator('#attach-strip img').waitFor();
          }
          await page.locator('#send-btn').tap();
          const stop = Date.now() + 15000;
          while (Date.now() < stop && ![...records.values()].some(r=>r.body.text === text)) await sleep(25);
          const row = [...records.values()].find(r=>r.body.text === text); assert.ok(row, 'upload started for ' + text); return row;
        };
        const status = (row, state) => page.locator('[data-reply-id="'+row.body.requestId+'"] .msg-delivery[data-state="'+state+'"]').first();
        const jump = async ms => page.evaluate(ms => sessionStorage.setItem('test-clock-offset', Number(sessionStorage.getItem('test-clock-offset') || 0) + ms), ms);
        const waitDraft = async text => {
          try { await page.waitForFunction(t=>document.getElementById('input').value===t,text,{timeout:10000}); }
          catch (error) {
            console.error(await page.evaluate(async sid=>{
              const ctx=window.__phone, {AccountStore,recordKey}=window.LingerAccountStore, store=await AccountStore.open();
              try {const saved=await store.get('drafts',recordKey(ctx.scope,sid));return {visible:document.getElementById('input').value,
                restoredFrom:ctx.initialDrafts.get(sid)?.replyOriginId, persistedFrom:saved?.replyOriginId, persistedText:saved?.text,
                attachments:saved?.attachmentIds?.length, version:saved?.revision};} finally {store.db.close();}
            },sid)); throw error;
          }
        };
        await page.goto(root,{waitUntil:'domcontentloaded'}); await open();
        const img = await write('图片上传中断，刷新后接着发送', 'resume-image', large);
        await status(img,'sending').waitFor(); await reload();
        await status(img,'accepted').waitFor({timeout:25000});
        assert.equal(img.posts,2); assert.equal(img.accepted,1); assert.equal(img.body.images[0].data,large.toString('base64'));
        await reload(); await status(img,'accepted').waitFor();
        assert.equal(await page.locator('[data-reply-id="'+img.body.requestId+'"] img').count(),1);

        const ack = await write('桌面已收到，回程断开','accepted-lost-ack');
        await status(ack,'accepted').waitFor(); assert.equal(ack.posts,1); assert.equal(ack.accepted,1);
        const queued = await write('等会话空闲','queued');
        await status(queued,'queued').waitFor(); assert.match(await status(queued,'queued').innerText(),/等待会话空闲/);
        queued.mode='accepted'; await status(queued,'accepted').waitFor({timeout:20000}); assert.equal(queued.posts,1);

        const offline = await write('原图和文字应恢复','never',png); await status(offline,'sending').waitFor();
        await jump(120001); await status(offline,'failed').waitFor(); await waitDraft(offline.body.text);
        assert.equal(await status(offline,'failed').innerText(),'发送状态待确认 · 未收到桌面回执');
        assert.equal(await page.locator('#attach-strip img').count(),1);
        await page.screenshot({path:path.join(dir,'automatic-draft.png')});
        await reload(); await status(offline,'failed').waitFor(); await waitDraft(offline.body.text);
        assert.equal(await page.locator('#attach-strip img').count(),1);
        offline.mode='accepted'; await jump(61000); await status(offline,'accepted').waitFor({timeout:20000});
        await waitDraft(''); assert.equal(await page.locator('#attach-strip img').count(),0); assert.equal(offline.posts,1);

        const other = await write('旧消息要等回执','never',png); await status(other,'sending').waitFor();
        await page.locator('#input').fill('我后来写的新草稿');
        await page.locator('#attach-input').setInputFiles({name:'new.png',mimeType:'image/png',buffer:png});
        await page.locator('#attach-strip img').waitFor(); await page.evaluate(()=>window.__phone.flush());
        await jump(120001); await status(other,'failed').waitFor(); await reload();
        await waitDraft('我后来写的新草稿'); assert.equal(await page.locator('#attach-strip img').count(),1);
        other.mode='accepted'; await jump(61000); await status(other,'accepted').waitFor({timeout:20000});
        await waitDraft('我后来写的新草稿'); assert.equal(await page.locator('#attach-strip img').count(),1); assert.equal(other.posts,1);

        // A pre-upgrade record has no recovery deadline. The desktop offers a safe retry, but migration only reads.
        await page.evaluate(async sid=>{
          const ctx=window.__phone, id=await ctx.prepareSubmission({sessionId:sid, text:'升级以前的原消息', images:[], requestId:'legacy-verify-only'});
          const {AccountStore,recordKey}=window.LingerAccountStore, store=await AccountStore.open();
          try {const row=await store.get('submissions',recordKey(ctx.scope,id));delete row.recoverUntil;await store.put('submissions',row);} finally {store.db.close();}
        },sid);
        await reload(); await page.locator('[data-reply-id="legacy-verify-only"] .msg-delivery[data-state="failed"]').waitFor();
        assert.equal(records.has('legacy-verify-only'),false);
        assert.equal(await page.getByRole('button',{name:/^(核对状态|恢复内容|已看到回复)$/}).count(),0);
        assert.equal(await page.locator('.linger-notice-message').count(),0); assert.deepEqual(errors,[]);
        reports.push({engine,largeImageBytes:large.length,uploadsDuringInterruptedSend:img.posts,acceptedDeliveries:img.accepted,
          checks:['resume image after reload','lost ACK','queued to sent','timeout restores exact draft','late acceptance clears only original draft','newer draft and image survive reload and late receipt','legacy status-only']});
      } finally { await browser.close(); }
    }
  } finally { for (const stream of streams) stream.destroy(); server.closeAllConnections(); await new Promise(resolve=>server.close(resolve)); }
  fs.writeFileSync(path.join(output,'result.json'), JSON.stringify({ok:true,reports},null,2)); console.log(JSON.stringify({ok:true,reports}));
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
