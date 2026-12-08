// Verify migration and real PC/phone rendering of existing affected messages.
// Never sends a prompt; preserves the native desktop viewport and selection.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const destination = path.resolve(__dirname, '../.linger-recon/combined-envelope-fix');
const profile = path.join(process.env.APPDATA, 'com.linger.app');
const sessions = file => JSON.parse(fs.readFileSync(file, 'utf8')).sessions;
const before = sessions(path.join(destination, 'sessions-before.json'));
const affected = before.filter(s => s.platform === 'chatgpt').flatMap(s => s.messages
  .filter(m => m.role === 'user' && m.chatgptUserItemId
    && m.body.trimStart().startsWith('# Files mentioned by the user:')
    && m.body.includes('<in-app-browser-context source="ambient-ui-state">'))
  .map(m => ({ sessionId: s.id, message: m })));
assert.ok(affected.length, 'Backup includes actual affected prompts');
const expected = old => {
  const match = /<\/in-app-browser-context>\s*## My request:\r?\n/.exec(old);
  assert.ok(match, 'Combined wrapper has a complete request boundary');
  return old.slice(match.index + match[0].length);
};
const images = body => body.split(/\r?\n/).filter(line => /^!\[.*\]\(/.test(line));
(async () => {
  const current = sessions(path.join(profile, 'sessions.json'));
  for (const { sessionId, message: old } of affected) {
    const session = current.find(s => s.id === sessionId);
    const hits = session.messages.filter(m => m.id === old.id);
    assert.equal(hits.length, 1, 'Original message identity remains unique');
    const fixed = hits[0];
    assert.equal(fixed.body, expected(old.body), 'Only the combined prefix is removed');
    assert.deepEqual({ ...fixed, body: '' }, { ...old, body: '' }, 'All metadata stays intact');
    assert.deepEqual(images(fixed.body), images(old.body), 'Original image bytes stay intact');
  }
  const sample = affected.at(-1), message = current.find(s => s.id === sample.sessionId)
    .messages.find(m => m.id === sample.message.id);
  const settings = JSON.parse(fs.readFileSync(path.join(profile, 'settings.json'), 'utf8'));
  const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const stateResponse = await fetch(origin + '/api/state?k=' + encodeURIComponent(settings.mobileSyncToken)
    + '&view=' + encodeURIComponent(sample.sessionId));
  assert.ok(stateResponse.ok);
  const phoneState = await stateResponse.json();
  for (const { message: old } of affected.filter(a => a.sessionId === sample.sessionId)) {
    assert.equal(phoneState.activeSession.messages.find(m => m.id === old.id)?.body, expected(old.body));
  }
  const pc = await puppeteer.connect({ browserURL: 'http://127.0.0.1:9336', defaultViewport: null });
  let phone, page, previousSession, previousFilter;
  try {
    page = (await pc.pages()).find(p => /^https?:\/\/tauri.localhost\//.test(p.url()));
    assert.ok(page);
    previousSession = await page.evaluate(async () => (await window.__TAURI_INTERNALS__.invoke('get_state')).activeSessionId);
    previousFilter = await page.$eval('.linger-ui-sidebar__status-chip--on', el => el.textContent.replace(/\d+/g, ''));
    await page.$$eval('.linger-ui-sidebar__status-chip', nodes => nodes.find(n => n.textContent.startsWith('全部')).click());
    await page.waitForSelector('[data-session-id="' + sample.sessionId + '"]');
    await page.$eval('[data-session-id="' + sample.sessionId + '"]', el => el.click());
    const selector = '[data-linger-message-id="' + message.id + '"] .linger-ui-bubble-body--plain';
    await page.waitForSelector(selector);
    const checkBubble = async (tab, selector) => {
      await tab.waitForFunction(selector => {
        const bubble = document.querySelector(selector);
        return bubble && [...bubble.querySelectorAll('img')].every(img => img.complete && img.naturalWidth > 0);
      }, {}, selector);
      const info = await tab.$eval(selector, node => ({ text: node.textContent.trim(), images: node.querySelectorAll('img').length }));
      const plain = message.body.split(/\r?\n/).filter(line => !/^!\[.*\]\(/.test(line)).join('\n').trim();
      assert.equal(info.text, plain, 'Rendered bubble shows the exact request without internal context');
      assert.equal(info.images, images(message.body).length);
      assert.ok(info.images > 0, 'Screenshot retains the original attachment');
      return info;
    };
    const pcInfo = await checkBubble(page, selector);
    await page.$eval(selector, el => el.scrollIntoView({ block: 'center' }));
    await (await page.$(selector)).screenshot({ path: path.join(destination, 'pc.png') });
    phone = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
    const mobile = await phone.newPage();
    await mobile.setViewport({ width: 390, height: 844, isMobile: true });
    await mobile.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await mobile.goto(origin + '/#k=' + encodeURIComponent(settings.mobileSyncToken), { waitUntil: 'domcontentloaded' });
    await mobile.waitForSelector('.session-item[data-session-id="' + sample.sessionId + '"]');
    await mobile.$eval('.session-item[data-session-id="' + sample.sessionId + '"]', el => el.click());
    const phoneSelector = '[data-msg-id="' + message.id + '"] .bubble';
    await mobile.waitForSelector(phoneSelector);
    const phoneInfo = await checkBubble(mobile, phoneSelector);
    await mobile.$eval(phoneSelector, el => el.scrollIntoView({ block: 'center' }));
    await (await mobile.$(phoneSelector)).screenshot({ path: path.join(destination, 'phone.png') });
    const report = { ok: true, repaired: affected.length, pc: pcInfo, phone: phoneInfo, promptsSent: 0 };
    fs.writeFileSync(path.join(destination, 'live-result.json'), JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report));
  } finally {
    if (page && previousSession) await page.$eval('[data-session-id="' + previousSession + '"]', el => el.click()).catch(() => {});
    if (page && previousFilter) await page.$$eval('.linger-ui-sidebar__status-chip', (nodes, text) =>
      nodes.find(n => n.textContent.replace(/\d+/g, '') === text)?.click(), previousFilter).catch(() => {});
    pc.disconnect();
    if (phone) await phone.close();
  }
})().catch(error => { console.error(error.message.replace(/([?&#]k=)[^&#\s]+/g, '$1[redacted]')); process.exitCode = 1; });
