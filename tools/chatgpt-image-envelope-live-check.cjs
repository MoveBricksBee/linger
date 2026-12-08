// Verify existing native image messages after an upgrade. Never send a prompt.
// --before <sessions.json backup> checks every migrated message and its pixels.
// --session <id> also compares the visible native user bubble with PC and phone.
'use strict';
const fs = require('node:fs'), path = require('node:path'), assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const arg = key => process.argv[process.argv.indexOf(key) + 1];
const home = path.join(process.env.APPDATA, 'com.linger.app');
const stored = JSON.parse(fs.readFileSync(path.join(home, 'sessions.json'), 'utf8')).sessions;
const plain = body => body.split(/\r?\n/).filter(line => !/^!\[.*\]\(data:image\//.test(line)).join('\n').trim();
const images = body => body.split(/\r?\n/).filter(line => /^!\[.*\]\(data:image\//.test(line));
const envelope = body => body.trimStart().startsWith('# Files mentioned by the user:') && body.includes('Image attachment: true');
let secret = '';
(async () => {
  let migrated = 0;
  if (process.argv.includes('--before')) {
    const before = JSON.parse(fs.readFileSync(arg('--before'), 'utf8')).sessions;
    for (const session of before.filter(s => s.platform === 'chatgpt')) {
      for (const old of session.messages.filter(m => m.role === 'user' && m.chatgptUserItemId && envelope(m.body))) {
        const current = stored.find(s => s.id === session.id)?.messages.find(m => m.id === old.id);
        assert.ok(current, 'Migrated message keeps its session and ID');
        const delimiter = /(?:^|\r?\n)## My request:\r?\n/.exec(old.body);
        assert.ok(delimiter);
        assert.ok(current.body === old.body.slice(delimiter.index + delimiter[0].length), 'Attachment envelope was removed for message ' + old.id);
        assert.deepEqual({ ...current, body: '' }, { ...old, body: '' }, 'All message metadata stays intact');
        assert.deepEqual(images(current.body), images(old.body), 'Original image bytes stay intact');
        migrated++;
      }
    }
    assert.ok(migrated > 0, 'Backup contains the affected image prompts');
  }
  assert.equal(stored.filter(s => s.platform === 'chatgpt').flatMap(s => s.messages)
    .filter(m => m.role === 'user' && m.chatgptUserItemId && envelope(m.body)).length, 0);
  if (!process.argv.includes('--session')) {
    console.log(JSON.stringify({ ok: true, migrated, remainingEnvelopes: 0 })); return;
  }
  const id = arg('--session'), session = stored.find(s => s.id === id);
  assert.ok(session, 'Requested existing session');
  const user = session.messages.filter(m => m.role === 'user').at(-1);
  assert.ok(user && images(user.body).length, 'Existing image prompt');
  const text = plain(user.body), imageCount = images(user.body).length;
  const native = await evaluate(`(() => {
    const users = [...document.querySelectorAll('[data-markdown-text-tone="user-message"]')];
    const node = users.find(n => n.textContent.trim() === ${JSON.stringify(text)});
    const turn = node?.closest('[data-content-search-turn-key]');
    return { found: !!node, imageCount: [...(turn?.querySelectorAll('img') || [])].filter(i => i.naturalWidth > 0).length };
  })()`);
  assert.equal(native.found, true, 'Open the matching native chat before running this read-only check');
  assert.equal(native.imageCount, imageCount);
  const settings = JSON.parse(fs.readFileSync(path.join(home, 'settings.json'), 'utf8'));
  secret = settings.mobileSyncToken;
  const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const auth = encodeURIComponent(settings.mobileSyncToken);
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  let phone, pc, previousSession, previousFilter, pcPage;
  try {
    phone = await browser.newPage();
    await phone.setViewport({ width: 390, height: 844, isMobile: true });
    await phone.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await phone.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded' });
    await phone.waitForSelector('.session-item[data-session-id="' + id + '"]');
    await phone.$eval('.session-item[data-session-id="' + id + '"]', row => row.click());
    await phone.waitForSelector('[data-msg-id="' + user.id + '"] .bubble');
    await phone.$eval('[data-msg-id="' + user.id + '"] .bubble', node => node.scrollIntoView({ block: 'center' }));
    await phone.waitForFunction(({ text, imageCount }) => [...document.querySelectorAll('#messages .msg-user .bubble')]
      .some(n => n.textContent.trim() === text && [...n.querySelectorAll('img')].filter(i => i.naturalWidth > 0).length === imageCount), {}, { text, imageCount });
    const phoneBubble = await phone.$('[data-msg-id="' + user.id + '"] .bubble');
    await phoneBubble.screenshot({ path: path.join(__dirname, '../.linger-recon/image-envelope-phone.png') });
    pc = await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + (process.env.LINGER_PC_CDP_PORT || '9336'), defaultViewport: null });
    pcPage = (await pc.pages()).find(p => p.url().includes('tauri.localhost'));
    previousSession = await pcPage.evaluate(async () => (await window.__TAURI_INTERNALS__.invoke('get_state')).activeSessionId);
    previousFilter = await pcPage.$eval('.linger-ui-sidebar__status-chip--on', button => button.textContent.replace(/\d+/g, ''));
    await pcPage.$$eval('.linger-ui-sidebar__status-chip', buttons => buttons.find(b => b.textContent.startsWith('全部')).click());
    await pcPage.waitForSelector('[data-session-id="' + id + '"]');
    await pcPage.$eval('[data-session-id="' + id + '"]', row => row.click());
    await pcPage.waitForSelector('[data-linger-message-id="' + user.id + '"] .linger-ui-bubble-body--plain');
    await pcPage.$eval('[data-linger-message-id="' + user.id + '"] .linger-ui-bubble-body--plain', node => node.scrollIntoView({ block: 'center' }));
    // The image and request must belong to the same actual user bubble.
    const match = await pcPage.waitForFunction(({ text, imageCount }) => [...document.querySelectorAll('.linger-ui-user-inline-image')]
      .map(img => img.closest('.linger-ui-bubble-body--plain'))
      .find(n => n && n.textContent.trim() === text && [...n.querySelectorAll('img')].filter(i => i.naturalWidth > 0).length === imageCount), {}, { text, imageCount });
    await match.asElement().screenshot({ path: path.join(__dirname, '../.linger-recon/image-envelope-pc.png') });
    const result = { ok: true, migrated, remainingEnvelopes: 0, nativeTextMatchesPcAndPhone: true, imageCount };
    fs.writeFileSync(path.join(__dirname, '../.linger-recon/image-envelope-live-result.json'), JSON.stringify(result, null, 2));
    console.log(JSON.stringify(result));
  } finally {
    if (pcPage && previousSession) await pcPage.$eval('[data-session-id="' + previousSession + '"]', row => row.click()).catch(() => {});
    if (pcPage && previousFilter) await pcPage.$$eval('.linger-ui-sidebar__status-chip', (buttons, label) =>
      buttons.find(b => b.textContent.replace(/\d+/g, '') === label)?.click(), previousFilter).catch(() => {});
    if (pc) pc.disconnect();
    await browser.close();
  }
})().catch(error => { console.error(secret ? error.message.replaceAll(secret, '<redacted>') : error.message); process.exitCode = 1; });
