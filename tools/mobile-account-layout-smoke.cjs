// Isolated iPhone WebKit fixture: real account UI and storage, no production writes.
'use strict';
const assert = require('node:assert/strict'), http = require('node:http'), fs = require('node:fs'), path = require('node:path');
const { pathToFileURL } = require('node:url');
const { webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
(async () => {
  const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(process.env.LINGER_PHONE_SHELL || path.resolve(__dirname,'../src-tauri/src/mobile/web')), streams = new Set(), errors = [];
  const savedEmail = 'very.long.personal.account.address@example.com';
  const frame = () => ({ sessions: [{ id: 's1', title: '手机账号布局验证', platform: 'cursor', workspace: 'C:/workspace/linger', lastTs: Date.now(), messageCount: 0 }],
    waitSnapshot: { sessionRuntimeStatuses: {}, sessionFronts: {}, sessionQueueCounts: {} }, composerLive: {}, busyAuto: { sessions: {}, pending: [] }, ts: Date.now() });
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://fixture');
    const json = (status, value) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(value)); };
    if (url.pathname === '/_account/me') {
      const key = String(req.headers.authorization || '').replace('Bearer phone-', '');
      return json(key === 'expired' ? 401 : 200, { ok: true, kind: 'phone', userId: 'user-' + key, email: key === 'b' ? savedEmail : key + '@example.com' });
    }
    if (url.pathname === '/api/devices') return json(200, { ok: true, devices: [{ id: 'machine-fixture', online: true }] });
    if (url.pathname === '/api/connection') {
      const key = url.searchParams.get('s')?.replace('phone-', '') || 'a';
      return json(200, { ok: true, userId: 'user-' + key, workspaceId: 'workspace-' + key, generation: 1, capabilities: ['workspace-guard-v1'] });
    }
    if (url.pathname === '/api/events') {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' }); streams.add(res); res.on('close', () => streams.delete(res));
      return res.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n');
    }
    if (url.pathname.startsWith('/api/')) return json(200, url.pathname === '/api/state' ? frame() : { ok: true, clients: [], commands: [], models: [] });
    const asset = shell.resources.get(url.pathname === '/' || url.pathname === '/phone/' ? '/index.html' : url.pathname);
    if (!asset) return json(404, { ok: false });
    res.writeHead(200, { 'Content-Type': asset.type }); res.end(asset.bytes);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const origin = 'http://127.0.0.1:' + server.address().port;
  const out = path.resolve(process.argv[2] || path.join(__dirname, '../.linger-recon/mobile-account-20261102'));
  fs.mkdirSync(out, { recursive: true });
  let browser;
  const results = [];
  try {
    browser = await webkit.launch({ headless: true });
    for (const [width, height, theme, reduced] of [[390, 844, 'dark', false], [375, 812, 'light', false], [320, 740, 'light', true], [667, 375, 'dark', true]]) {
      const context = await browser.newContext({ ...devices['iPhone 13'], viewport: { width, height }, serviceWorkers: 'block', reducedMotion: reduced ? 'reduce' : 'no-preference' });
      await context.addInitScript(theme => {
        if (!localStorage.getItem('linger.mobile.theme.v1')) localStorage.setItem('linger.mobile.theme.v1', theme);
      }, theme);
      const page = await context.newPage();
      page.on('pageerror', error => errors.push(error.message));
      await page.goto(origin + '/phone/#s=phone-a', { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('.session-item');
      await page.evaluate(async savedEmail => {
        const db = await LingerAccountStore.AccountStore.open();
        await db.identity(null, (_, accounts) => accounts.push(
          { id: 'b', userId: 'user-b', email: savedEmail, token: 'phone-b', label: '个人账号', status: 'saved', lastUsedAt: 1 },
          { id: 'expired', userId: 'user-expired', email: 'expired@example.com', token: 'phone-expired', label: '', status: 'reauth_required', lastUsedAt: 0 }));
      }, savedEmail);
      await page.reload({ waitUntil: 'domcontentloaded' }); await page.waitForSelector('.session-item');
      const entry = page.locator('#mobile-account-entry');
      assert.equal(await entry.evaluate(el => getComputedStyle(el).position), 'relative');
      const bounds = await entry.boundingBox(), compose = await page.locator('#compose-btn').boundingBox();
      assert.ok(bounds.width >= 44 && bounds.height >= 44 && bounds.x + bounds.width <= compose.x, 'Avatar stays in the header and clear of New');
      await page.screenshot({ path: path.join(out, width + '-' + theme + '-header.png') });
      await entry.tap();
      await page.waitForFunction(() => document.getElementById('mobile-account-panel').open);
      await page.evaluate(async () => { await Promise.all(document.getElementById('mobile-account-panel').getAnimations().map(animation => animation.finished)); });
      const panel = page.locator('#mobile-account-panel'), rect = await panel.boundingBox();
      assert.ok(rect.x >= -1 && rect.x + rect.width <= width + 1 && rect.y >= 0 && rect.y + rect.height <= height + 1);
      if (width < 600) assert.ok(Math.abs(rect.y + rect.height - height) <= 1, 'Phone sheet is anchored to the bottom');
      assert.deepEqual(await panel.locator('[data-account-open] span').allTextContents(),
        ['外观', '客户端账号', '提醒设置', '切换账号']);
      assert.equal(await page.locator('#list-tools :is(#theme-btn, #alerts-btn)').count(), 0);
      const sheetBackground = theme === 'light' ? 'rgb(245, 245, 245)' : 'rgb(36, 36, 36)';
      assert.equal(await panel.evaluate(el => getComputedStyle(el).backgroundColor), sheetBackground);
      assert.equal(await panel.evaluate(el => getComputedStyle(el, '::backdrop').backgroundColor), 'rgba(0, 0, 0, 0)');
      assert.equal(await panel.evaluate(el => getComputedStyle(el).boxShadow), 'none');
      assert.equal(await page.evaluate(() => document.activeElement.id), 'mobile-account-title');
      await page.screenshot({ path: path.join(out, width + '-' + theme + '-menu.png') });
      await page.keyboard.press('Tab');
      assert.equal(await page.evaluate(() => document.activeElement.id), 'theme-btn');
      assert.equal(await panel.locator('#theme-btn').evaluate(el => getComputedStyle(el).outlineStyle), 'none');
      assert.equal(await panel.locator('#theme-btn span').evaluate(el => getComputedStyle(el).textDecorationLine), 'underline');
      if (theme === 'light') {
        const dragBy = async distance => {
          const head = await panel.locator('.account-sheet-header h2').boundingBox();
          await page.mouse.move(head.x + 6, head.y + 6);
          await page.mouse.down();
          await page.mouse.move(head.x + 6, head.y + 6 + distance, { steps: 3 });
        };
        const measure = () => panel.evaluate(el => ({ y: new DOMMatrix(getComputedStyle(el).transform).m42,
          backdrop: getComputedStyle(el, '::backdrop').backgroundColor }));
        await dragBy(28);
        const during = await measure();
        assert.ok(during.y >= 27, JSON.stringify(during));
        assert.equal(during.backdrop, 'rgba(0, 0, 0, 0)');
        await page.mouse.up();
        const after = await panel.evaluate(async (el, reduced) => {
          const animation = el.getAnimations().find(animation => animation.effect.getTiming().duration === 180);
          if (animation && !reduced) {
            animation.pause();
            await animation.ready;
            animation.currentTime = 18;
          }
          return { y: new DOMMatrix(getComputedStyle(el).transform).m42, animation: !!animation };
        }, reduced);
        assert.equal(after.animation, !reduced, 'Short drag uses an interruptible return unless motion is reduced');
        if (!reduced) {
          assert.ok(after.y > 0 && after.y < during.y, JSON.stringify(after));
          await page.screenshot({ path: path.join(out, width + '-light-sheet-return.png') });
          const before = await measure();
          await dragBy(20);
          const pulled = await measure();
          await page.mouse.up();
          assert.ok(Math.abs(pulled.y - before.y - 20) <= 2,
            `A new drag picks up where the settling sheet is (${before.y} → ${pulled.y})`);
          await page.waitForFunction(() => !document.getElementById('mobile-account-panel').getAnimations().length);
        } else {
          assert.equal(after.y, 0, 'Reduced motion returns to the resting position immediately');
        }
        assert.equal(await panel.evaluate(el => el.open), true, 'A short drag preserves the open sheet');
      }
      assert.equal(await page.locator('.account-select[aria-current="true"]').isVisible(), false);
      await panel.locator('#theme-btn').tap();
      assert.equal(await panel.locator('#theme-sheet').isVisible(), true);
      assert.equal(await page.locator('html').getAttribute('data-palette'), 'classic');
      const choices = panel.locator('[data-palette-choice]');
      assert.equal(await choices.count(), 4);
      const [firstCard, secondCard] = await Promise.all([choices.nth(0).boundingBox(), choices.nth(1).boundingBox()]);
      assert.ok(firstCard.height >= 44 && secondCard.height >= 44);
      if (width === 320) assert.ok(secondCard.y > firstCard.y, 'Small phones use one preview per row');
      if (width === 390) assert.equal(firstCard.y, secondCard.y, 'Standard phones use two previews per row');
      if (width === 320) {
        await page.evaluate(() => {
          const setItem = Storage.prototype.setItem;
          window.restoreFixtureStorage = () => { Storage.prototype.setItem = setItem; };
          Storage.prototype.setItem = function (key, value) {
            if (key === 'linger.mobile.palette.v1') throw new DOMException('Blocked preference', 'QuotaExceededError');
            return setItem.call(this, key, value);
          };
        });
        const teal = panel.locator('[data-palette-choice="celadon"]');
        await teal.focus();
        await page.keyboard.press('Space');
        assert.equal(await teal.getAttribute('aria-pressed'), 'true');
        assert.equal(await page.evaluate(() => document.activeElement.dataset.paletteChoice), 'celadon');
        assert.equal(await page.locator('html').getAttribute('data-palette'), 'celadon');
        assert.equal(await page.evaluate(() => localStorage.getItem('linger.mobile.palette.v1')), null);
        await page.evaluate(() => window.restoreFixtureStorage());
        await panel.locator('[data-palette-choice="classic"]').tap();
      }
      await panel.locator('[data-theme-pref="system"]').tap();
      assert.equal(await page.locator('html').getAttribute('data-theme-pref'), 'system');
      assert.equal(await panel.locator('[data-theme-pref="system"]').getAttribute('aria-pressed'), 'true');
      if (width === 390) {
        for (const [mode, palettes] of [
          ['light', { classic: '#ffffff', celadon: '#f1f6f3', amber: '#fbf4e8', mulberry: '#faf2f5' }],
          ['dark', { classic: '#141414', celadon: '#102421', amber: '#251d19', mulberry: '#251b29' }],
        ]) {
          await page.emulateMedia({ colorScheme: mode });
          await page.waitForFunction(mode => document.documentElement.dataset.theme === mode, mode);
          for (const [palette, color] of Object.entries(palettes)) {
            const choice = panel.locator('[data-palette-choice="' + palette + '"]');
            await choice.tap();
            const actual = await page.evaluate(() => ({
              palette: document.documentElement.dataset.palette,
              topbar: document.querySelector('meta[name="theme-color"]').content,
              stored: localStorage.getItem('linger.mobile.palette.v1'),
              pref: localStorage.getItem('linger.mobile.theme.v1'),
              preview: getComputedStyle(document.querySelector('[data-palette-choice][aria-pressed="true"] .palette-preview'))
                .getPropertyValue('--palette-bg').trim(),
            }));
            assert.deepEqual(actual, { palette, topbar: color, stored: palette, pref: 'system', preview: color });
            const classic = panel.locator('[data-palette-preview="classic"]');
            const classicPreview = await classic.evaluate(el => ({
              mine: getComputedStyle(el.firstElementChild).backgroundColor,
              assistant: getComputedStyle(el.lastElementChild).backgroundColor,
            }));
            assert.deepEqual(classicPreview, {
              mine: mode === 'light' ? 'rgb(216, 237, 255)' : 'rgb(173, 200, 222)',
              assistant: 'rgba(0, 0, 0, 0)',
            }, 'The Classic preview shows the same conversation colors regardless of the active palette');
            const celadon = panel.locator('[data-palette-preview="celadon"]');
            assert.equal(await celadon.evaluate(el => getComputedStyle(el.firstElementChild).color),
              mode === 'light' ? 'rgb(32, 52, 45)' : 'rgb(224, 240, 233)',
              'Classic bubble text never leaks into another palette preview');
            await page.screenshot({ path: path.join(out, palette + '-' + mode + '-appearance.png') });
          }
        }
        await panel.locator('[data-palette-choice="amber"]').tap();
        await page.emulateMedia({ colorScheme: 'light' });
        await page.waitForFunction(() => document.documentElement.dataset.theme === 'light'
          && document.documentElement.dataset.palette === 'amber');
      }
      await panel.locator('[data-theme-pref="' + theme + '"]').tap();
      await page.keyboard.press('Escape');
      await page.waitForFunction(() => document.activeElement.id === 'theme-btn');
      await panel.locator('#alerts-btn').tap();
      assert.equal(await panel.locator('#alerts-sheet').isVisible(), true);
      assert.match(await panel.locator('#alerts-push-status').textContent(), /锁屏提醒|主屏幕|通知权限/);
      await panel.locator('#account-menu-back').tap();
      assert.equal(await page.evaluate(() => document.activeElement.id), 'alerts-btn');
      await panel.locator('#account-switch-btn').tap();
      assert.equal(await panel.getByRole('button', { name: '选择执行电脑', exact: true }).count(), 0);
      assert.equal(await page.locator('.account-select[aria-current="true"]').isVisible(), true);
      await panel.locator('.account-select[aria-current="true"] [data-presence="online"]').waitFor();
      assert.equal(await panel.locator('.account-select[aria-current="true"]').evaluate(row => {
        const [name, presence, unread] = ['strong', '.account-presence', '.account-unread'].map(selector => row.querySelector(selector).getBoundingClientRect());
        return presence.top >= name.bottom && Math.abs(presence.top - unread.top) <= 1 && presence.left >= unread.right;
      }), true, 'presence shares the unread line and leaves the full name line available');
      assert.equal(await page.locator('.account-row-actions').first().isVisible(), false);
      await page.locator('.account-manage summary').first().tap();
      assert.equal(await page.locator('.account-row-actions').first().isVisible(), true);
      await page.locator('.account-manage summary').first().tap();
      await page.screenshot({ path: path.join(out, width + '-' + theme + '-sheet.png') });
      assert.equal(await panel.locator('[data-close], .account-sheet-close').count(), 0);
      await page.keyboard.press('Escape');
      await page.waitForFunction(() => document.activeElement.id === 'account-switch-btn');
      await page.keyboard.press('Escape');
      await page.waitForFunction(() => document.activeElement.id === 'mobile-account-entry');
      assert.equal(await page.evaluate(() => document.activeElement.id), 'mobile-account-entry');
      await entry.tap(); await page.keyboard.press('Escape');
      await page.waitForFunction(() => !document.getElementById('mobile-account-panel').open);
      assert.equal(await panel.evaluate(el => el.open), false);
      await entry.tap();
      const openBounds = await panel.boundingBox();
      if (openBounds.y > 20) { await page.touchscreen.tap(4, 4); await page.waitForFunction(() => !document.getElementById('mobile-account-panel').open); }
      else await page.keyboard.press('Escape');
      const overflow = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth);
      assert.equal(overflow, false);
      if (width === 390) {
        await page.evaluate(() => {
          window.lingerPush.capability = () => LingerMobileAccounts.notificationContext()?.userId === 'user-a' ? 'subscribed' : 'denied';
          window.lingerPush.test = () => new Promise(resolve => { window.finishOldAlert = resolve; });
        });
        await entry.tap();
        await panel.locator('#alerts-btn').tap();
        await panel.locator('#alerts-test').tap();
        assert.equal(await panel.locator('#alerts-test').isDisabled(), true);
        await panel.locator('#account-menu-back').tap();
        await panel.locator('#account-switch-btn').tap();
        await panel.locator('.account-select').filter({ hasText: '个人账号' }).tap();
        await page.waitForFunction(() => !document.getElementById('mobile-account-panel').open
          && !document.getElementById('list-screen').hidden
          && LingerMobileAccounts.notificationContext()?.userId === 'user-b');
        assert.equal(await page.locator('html').getAttribute('data-palette'), 'amber', 'The palette is shared between accounts');
        await entry.tap();
        await panel.locator('#alerts-btn').tap();
        assert.match(await panel.locator('#alerts-push-status').textContent(), /通知权限已被拒绝/);
        await page.evaluate(async () => {
          window.finishOldAlert({ ok: true, delayMs: 5000 });
          await new Promise(resolve => requestAnimationFrame(resolve));
        });
        assert.equal(await panel.locator('#alerts-test').isVisible(), false);
        assert.match(await panel.locator('#alerts-push-status').textContent(), /通知权限已被拒绝/);
        assert.doesNotMatch(await page.evaluate(() => document.querySelector('.linger-feedback-sr')?.textContent || ''), /推送测试通知/);
        await panel.locator('#account-menu-back').tap();
        await panel.locator('#theme-btn').tap();
        assert.equal(await panel.locator('[data-palette-choice="amber"]').getAttribute('aria-pressed'), 'true');
        await panel.locator('[data-theme-pref="light"]').tap();
        const appAsset = /\/app\.js\?/;
        await page.route(appAsset, route => route.abort());
        await page.reload({ waitUntil: 'domcontentloaded' });
        assert.equal(await page.locator('html').getAttribute('data-palette'), 'amber');
        assert.equal(await page.locator('meta[name="theme-color"]').getAttribute('content'), '#fbf4e8',
          'The head resolves saved appearance before the app script');
        await page.unroute(appAsset);
        await page.reload({ waitUntil: 'domcontentloaded' });
        await page.waitForSelector('.session-item');
        assert.equal(await page.locator('html').getAttribute('data-theme-pref'), 'light');
        assert.equal(await page.locator('html').getAttribute('data-palette'), 'amber');
        await page.evaluate(() => localStorage.setItem('linger.mobile.palette.v1', '__proto__'));
        await page.reload({ waitUntil: 'domcontentloaded' });
        await page.waitForSelector('.session-item');
        assert.equal(await page.locator('html').getAttribute('data-palette'), 'classic');
        assert.equal(await page.locator('html').getAttribute('data-theme-pref'), 'light');
      }
      results.push({ width, height, theme, reducedMotion: reduced, header: bounds, sheet: rect, overflow });
      await context.close();
    }
    assert.deepEqual(errors, []);
    fs.writeFileSync(path.join(out, 'layout-result.json'), JSON.stringify({ ok: true, results, errors }, null, 2));
    console.log(JSON.stringify({ ok: true, results, errors }));
  } finally {
    await browser?.close(); for (const stream of streams) stream.end(); server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
