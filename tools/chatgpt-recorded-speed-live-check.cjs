// Read the exact bound thread's applied settings and compare the running model
// chip on PC and mobile. No prompts, preference writes or viewport overrides.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const { mainPage } = require('./desktop-cdp.cjs');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const output = path.resolve(process.env.LINGER_SPEED_OUTPUT || path.join(__dirname, '../.linger-recon/recorded-speed-live'));
const evaluate = (page, fn, arg) => page.evaluate('(' + fn.toString() + ')(' + JSON.stringify(arg) + ')');
const readEvidence = thread => JSON.parse(execFileSync('python', ['-c', `
import os,json,pathlib,sqlite3,sys
root=pathlib.Path(os.environ.get('CODEX_HOME',str(pathlib.Path.home()/'.codex')))
db=max(root.glob('state_*.sqlite'),key=lambda p:int(p.stem.split('_')[1]))
c=sqlite3.connect(db.as_uri()+'?mode=ro',uri=True)
row=c.execute('select rollout_path from threads where id=?',(sys.argv[1],)).fetchone()
c.close()
assert row,'Exact bound thread exists'
p=pathlib.Path(row[0]).resolve()
assert any(p.is_relative_to((root/d).resolve()) for d in ['sessions','archived_sessions'])
last=None
with p.open('rb') as f:
 for line in f:
  if not line.endswith(b'\\n'): continue
  try:r=json.loads(line)
  except:continue
  pay=r.get('payload',{})
  if r.get('type')=='event_msg' and pay.get('type')=='thread_settings_applied' and pay.get('thread_id')==sys.argv[1]:
   s=pay.get('thread_settings',{})
   if s.get('model') and 'service_tier' in s:
    tier=s['service_tier']
    last={'model':s['model'],'effort':s.get('reasoning_effort',''),'serviceTier':'standard' if tier in [None,'default'] else tier}
assert last,'Thread has explicit applied-speed evidence'
print(json.dumps(last))
`, thread], { encoding: 'utf8', windowsHide: true }));
async function until(page, fn, arg) {
  const deadline = Date.now() + 15000;
  while (Date.now() < deadline) {
    if (await evaluate(page, fn, arg)) return;
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw Error('Recorded speed did not appear in the desktop chip');
}
(async () => {
  fs.mkdirSync(path.dirname(output), { recursive: true });
  const desktop = await mainPage();
  let previous, phone, changed = false, openedMenu = false;
  try {
    const before = await evaluate(desktop, () => window.__TAURI_INTERNALS__.invoke('get_state'));
    previous = before.activeSessionId;
    const sid = process.argv[2] || previous;
    const session = before.sessions.find(row => row.id === sid);
    assert.equal(session?.platform, 'chatgpt');
    assert.ok(!session.preferredModel, 'Exercise recorded settings rather than a saved preference');
    const evidence = readEvidence(session.chatgptThreadId);
    const snapshot = await evaluate(desktop, id => window.__TAURI_INTERNALS__.invoke('linger_get_session_model', { sessionId: id }), sid);
    const report = { sessionId: sid, threadId: session.chatgptThreadId, evidence,
      snapshot: { model: snapshot.model, effort: snapshot.effort, serviceTier: snapshot.serviceTier,
        label: snapshot.serviceTierLabel, source: snapshot.source, applied: snapshot.applied } };
    fs.writeFileSync(output + '.json', JSON.stringify(report, null, 2));
    assert.equal(snapshot.source, 'recorded');
    assert.equal(snapshot.model, evidence.model);
    assert.equal(snapshot.effort, evidence.effort);
    assert.equal(snapshot.serviceTier, evidence.serviceTier, 'The exact thread applied speed must be recovered');
    assert.equal(snapshot.applied, false, 'A log does not confirm the current desktop picker');
    const label = snapshot.serviceTierLabel;
    assert.ok(label && label !== '速度未确认');
    if (previous !== sid) {
      await evaluate(desktop, id => window.__TAURI_INTERNALS__.invoke('set_active_session', { id }), sid);
      changed = true;
    }
    await until(desktop, target => {
      const title = document.querySelector('.linger-ui-main__session-title');
      return title && (title.textContent.trim() === target.title || title.title.includes(target.id));
    }, { title: session.title, id: sid });
    // Re-open to refresh a snapshot loaded before this regression check.
    openedMenu = await evaluate(desktop, () => {
      if (document.querySelector('.linger-ui-composer__model-pop')) return false;
      document.querySelector('.linger-ui-composer__model')?.click();
      return true;
    });
    await until(desktop, text => document.querySelector('.linger-ui-composer__model')?.textContent.includes(text), label);
    report.pcChip = await evaluate(desktop, () => document.querySelector('.linger-ui-composer__model').textContent);
    report.pcTitle = await evaluate(desktop, () => document.querySelector('.linger-ui-main__session-title').textContent);
    const screenshot = await desktop.call('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(output + '-pc.png', Buffer.from(screenshot.data, 'base64'));
    const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
    phone = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
    const page = await phone.newPage(), errors = [], writes = [];
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', req => { if (req.method() === 'POST' && /\/api\/(reply|session-model|chatgpt\/create)$/.test(new URL(req.url()).pathname)) writes.push(new URL(req.url()).pathname); });
    await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await page.goto('http://127.0.0.1:' + settings.mobileSyncPort + '/#k=' + encodeURIComponent(settings.mobileSyncToken), { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(id => !!document.querySelector('.session-item[data-session-id="' + id + '"]'), {}, sid);
    await page.$$eval('.session-item', (rows, id) => rows.find(row => row.dataset.sessionId === id).click(), sid);
    await page.waitForFunction(text => document.getElementById('model-peek')?.textContent.includes(text), {}, label);
    report.phoneChip = await page.$eval('#model-peek', el => el.textContent);
    await page.screenshot({ path: output + '-phone.png' });
    assert.deepEqual(errors, []);
    assert.deepEqual(writes, []);
    const after = await evaluate(desktop, () => window.__TAURI_INTERNALS__.invoke('get_state'));
    const prefs = state => state.sessions.map(row => [row.id, row.preferredModel || '', row.preferredEffort || '', row.preferredServiceTier || '']).sort((a, b) => a[0].localeCompare(b[0]));
    assert.deepEqual(prefs(after), prefs(before));
    Object.assign(report, { ok: true, promptsSent: 0, preferencesChanged: false, pageErrors: 0 });
    fs.writeFileSync(output + '.json', JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report));
  } finally {
    if (phone) await phone.close();
    if (openedMenu) await evaluate(desktop, () => {
      if (document.querySelector('.linger-ui-composer__model-pop')) document.querySelector('.linger-ui-composer__model')?.click();
    }).catch(() => {});
    if (changed) await evaluate(desktop, async restore => {
      const state = await window.__TAURI_INTERNALS__.invoke('get_state');
      if (state.activeSessionId === restore.target) await window.__TAURI_INTERNALS__.invoke('set_active_session', { id: restore.previous });
    }, { target: process.argv[2] || previous, previous }).catch(() => {});
    desktop.close();
  }
})().catch(error => { console.error(error.stack || String(error)); process.exitCode = 1; });
