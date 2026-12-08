// Shared interaction engine in a real, isolated browser. No native app or model requests.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();
const assets = path.join(__dirname, '../frontend/assets');
const styles = ['linger-interactions.css', 'linger-motion.css', 'linger-automation.css', 'linger-instructions.css'];
const server = http.createServer((req, res) => {
  const file = new URL(req.url, 'http://fixture').pathname.slice(1);
  if (['linger-interactions.js', ...styles].includes(file)) {
    res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : 'text/css');
    return res.end(fs.readFileSync(path.join(assets, file)));
  }
  res.setHeader('content-type', 'text/html; charset=utf-8');
  res.end(`<!doctype html><meta charset="utf-8">${styles.map(file => `<link rel="stylesheet" href="/${file}">`).join('')}<style>
  :root{--accent:#7865ed;--accent-soft:#7865ed20;--surface-2:#20283b;--text:#eee;--border:#414a62}body{background:#101624;color:#eee;font:14px system-ui;padding:30px}
  #strip{display:flex;gap:3px;padding:3px;width:280px;height:32px}button{height:32px;padding:0 14px;border:0;border-radius:6px;color:inherit;background:transparent}#send-btn{margin-top:40px;background:#7865ed;width:60px}#list{width:280px;height:250px;overflow:auto;margin-top:50px}#list>div{height:42px;background:#252d41;margin:4px;padding:5px}
  </style><div id="strip"><button role="radio" aria-checked="true">全部</button><button role="radio" aria-checked="false">等待回复</button><button role="radio" aria-checked="false">离线</button></div>
  <button id="send-btn">发送</button><span id="count">1</span><div id="list"><div data-group-key="one">项目一</div><div data-session-id="a">会话 A</div><div data-session-id="b">会话 B</div><div data-group-key="two">项目二</div></div><script src="/linger-interactions.js"></script>`);
});
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({ executablePath: runtime.browserPath(), headless: true, args: ['--no-first-run'] });
  try {
    const page = await browser.newPage(), errors = []; page.on('pageerror', err => errors.push(err.message));
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    // Exercise intent reversal, focus return and hold cancellation with real input.
    await page.evaluate(() => {
      const trigger = document.createElement('button'); trigger.id = 'panel-trigger'; trigger.textContent = 'Open';
      const panel = document.createElement('div'); panel.id = 'panel'; panel.hidden = true;
      panel.style.cssText = 'position:fixed;top:100px;left:50%;transform:translateX(-50%);width:280px;background:#20283b;padding:20px';
      const close = document.createElement('button'); close.textContent = 'Close'; panel.append(close);
      document.body.append(trigger, panel); trigger.focus();
      lingerInteractions.panel(panel, true);
    });
    assert.equal(await page.$eval('#panel', el => el.hidden || el.inert), false);
    const spring = await page.$eval('#panel', el => {
      const animation = el.getAnimations()[0]; animation.pause();
      const sample = time => {
        animation.currentTime = time;
        const style = getComputedStyle(el), rect = el.getBoundingClientRect();
        return { scale: new DOMMatrix(style.transform).a, opacity: Number(style.opacity), center: rect.x + rect.width / 2 };
      };
      return { start: sample(0), peak: sample(228), rebound: sample(304), width: innerWidth };
    });
    assert.ok(spring.start.scale <= .91 && spring.start.opacity === 0, 'Popup visibly starts small and transparent');
    assert.ok(spring.peak.scale > 1.02 && spring.rebound.scale < 1, 'Popup overshoots and rebounds before settling');
    assert.ok(Math.abs(spring.peak.center - spring.width / 2) < 1, 'Spring preserves the CSS centering transform');
    const beforeClose = await page.$eval('#panel', el => [getComputedStyle(el).transform, getComputedStyle(el).opacity]);
    await page.evaluate(() => { const panel = document.getElementById('panel'); panel.querySelector('button').focus(); lingerInteractions.panel(panel, false); });
    const reverseStart = await page.$eval('#panel', el => {
      const a = el.getAnimations()[0]; a.pause(); a.currentTime = 0;
      const style = getComputedStyle(el); return [style.transform, style.opacity];
    });
    assert.deepEqual(reverseStart, beforeClose, 'Closing midway starts from the visible spring frame');
    assert.equal(await page.$eval('#panel', el => el.inert && !el.hidden), true, 'Exit disables interaction before removing the panel');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'panel-trigger');
    await page.evaluate(() => lingerInteractions.panel(document.getElementById('panel'), true));
    await page.waitForFunction(() => document.getElementById('panel').dataset.panelState === 'open');
    assert.equal(await page.$eval('#panel', el => el.hidden || el.inert), false, 'Reopening cancels the stale close');
    assert.equal(await page.$eval('#panel', el => el.getAnimations().length), 0, 'Settled spring releases all animation effects');
    await page.evaluate(() => lingerInteractions.panel(document.getElementById('panel'), false));
    await page.waitForFunction(() => document.getElementById('panel').hidden);
    const wrapper = await page.evaluate(async () => {
      const el = document.createElement('div'); el.hidden = true;
      el.innerHTML = '<div class="veil" style="opacity:.65"></div><div class="card" style="opacity:.8">Popup</div>';
      document.body.append(el);
      const options = { target: '.card', veil: '.veil' };
      lingerInteractions.panel(el, true, options);
      await Promise.all(el.getAnimations({ subtree: true }).map(a => a.finished));
      const resting = [...el.children].map(child => Number(getComputedStyle(child).opacity));
      lingerInteractions.panel(el, false, options);
      const closing = el.getAnimations({ subtree: true });
      for (const animation of closing) { animation.pause(); animation.currentTime = 115; }
      const dimmed = Number(getComputedStyle(el.firstElementChild).opacity);
      closing.forEach(animation => animation.finish());
      await Promise.all(closing.map(animation => animation.finished));
      const hidden = el.hidden && el.getAnimations({ subtree: true }).length === 0;
      el.remove(); return { resting, dimmed, hidden };
    });
    assert.deepEqual(wrapper.resting, [.65, .8]);
    assert.ok(wrapper.dimmed < .05 && wrapper.hidden, 'Veil remains faded until the popup is hidden and both effects are released');
    const cssSprings = await page.evaluate(() => {
      const results = [];
      for (const className of ['linger-ui-modal', 'chat-automation desktop-automation', 'linger-artifact-dialog', 'linger-relay-settings', 'group-delete-dialog', 'account-devices']) {
        const el = document.createElement(className === 'linger-ui-modal' ? 'div' : 'dialog');
        el.className = className; el.style.setProperty('width', '280px'); document.body.append(el);
        if (el.showModal) el.showModal();
        const a = el.getAnimations()[0]; a.pause(); a.currentTime = 228;
        const style = getComputedStyle(el), rect = el.getBoundingClientRect();
        results.push({ className, scale: new DOMMatrix(style.transform).a,
          centered: !el.showModal || Math.abs(rect.x + rect.width / 2 - innerWidth / 2) < 1 });
        el.remove();
      }
      const shell = document.createElement('dialog'); shell.className = 'linger-instructions'; shell.hidden = true;
      document.body.append(shell); shell.hidden = false; shell.dataset.state = 'opening'; shell.showModal();
      shell.getBoundingClientRect(); shell.dataset.state = 'open';
      const transition = shell.getAnimations().find(a => a.transitionProperty === 'transform');
      if (!transition) throw Error('Instruction dialog must animate on its first opening');
      transition.pause(); transition.currentTime = 210;
      results.push({ className: 'linger-instructions', scale: new DOMMatrix(getComputedStyle(shell).transform).a, centered: true });
      shell.remove(); return results;
    });
    for (const result of cssSprings) {
      assert.ok(result.scale > 1.01 && result.centered, 'CSS popup visibly springs in place: ' + JSON.stringify(result));
    }
    const fullScreen = await page.evaluate(async () => {
      const sheet = document.createElement('div'); sheet.className = 'sheet'; sheet.hidden = true;
      sheet.style.cssText = 'position:fixed;inset:0;background:#20283b';
      sheet.innerHTML = '<div class="sheet-head"><button>Close</button></div><div>Content</div>';
      document.body.append(sheet); lingerInteractions.panel(sheet, true);
      const result = { opacity: getComputedStyle(sheet).opacity, scale: getComputedStyle(sheet).scale,
        selfAnimations: sheet.getAnimations().length, childAnimations: sheet.getAnimations({subtree:true}).length };
      const [first, second] = sheet.getAnimations({ subtree: true });
      second.pause(); first.finish();
      await new Promise(requestAnimationFrame);
      result.waitedForLast = sheet.dataset.panelState === 'opening';
      lingerInteractions.panel(sheet, false); result.hidden = sheet.hidden; sheet.remove(); return result;
    });
    assert.deepEqual(fullScreen, { opacity:'1', scale:'none', selfAnimations:0, childAnimations:2, waitedForLast:true, hidden:true },
      'Full-screen sheets keep their opaque background and content-only entrance');
    await page.evaluate(() => {
      const sheet = document.createElement('div'); sheet.className = 'sheet'; sheet.id = 'underlying-sheet'; sheet.hidden = true;
      sheet.innerHTML = '<div class="sheet-head"><button aria-label="关闭">Close</button></div>';
      sheet.querySelector('button').onclick = () => lingerInteractions.panel(sheet, false);
      const dialog = document.createElement('dialog'); dialog.id = 'top-dialog'; dialog.innerHTML = '<button>Confirm</button>';
      document.body.append(sheet, dialog); lingerInteractions.panel(sheet, true); dialog.showModal();
    });
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.getElementById('top-dialog').open);
    assert.equal(await page.$eval('#underlying-sheet', sheet => sheet.hidden), false, 'Escape dismisses the top native dialog only');
    await page.evaluate(() => document.querySelectorAll('#top-dialog, #underlying-sheet').forEach(el => el.remove()));
    const viewMotion = await page.evaluate(async () => {
      const el = document.createElement('div'); el.style.cssText = 'height:80px;overflow:auto;transform:translateX(4px)';
      el.innerHTML = '<button>Keep focus</button><div style="height:400px">Page A</div>'; document.body.append(el);
      el.scrollTop = 50; el.querySelector('button').focus({preventScroll:true});
      const a = lingerInteractions.view(el, 'A'); a.pause(); a.currentTime = 100;
      el.lastElementChild.textContent = 'Refreshed page A';
      const same = lingerInteractions.view(el, 'A') === a;
      const before = getComputedStyle(el).transform;
      const b = lingerInteractions.view(el, 'B', {direction:-1}); b.pause(); b.currentTime = 0;
      const continuous = getComputedStyle(el).transform === before;
      b.finish(); await b.finished;
      const result = {same,continuous,scroll:el.scrollTop,focus:el.contains(document.activeElement),
        effects:el.getAnimations().length,transform:getComputedStyle(el).transform};
      el.remove(); return result;
    });
    assert.deepEqual(viewMotion, {same:true,continuous:true,scroll:50,focus:true,effects:0,transform:'matrix(1, 0, 0, 1, 4, 0)'},
      'View changes preserve focus/scroll, reverse smoothly, release transforms and never replay on data refresh');
    const menuMotion = await page.evaluate(() => {
      const menu = document.createElement('div'); menu.className = 'chat-actions-menu'; menu.hidden = true;
      menu.innerHTML = '<button class="instructions-menu-entry">Rules</button>'; document.body.append(menu);
      const hidden = menu.getAnimations().length; menu.hidden = false;
      const a = menu.getAnimations()[0]; a.pause(); a.currentTime = 100; menu.replaceChildren(menu.firstElementChild.cloneNode(true));
      const result = {hidden,name:a.animationName,same:menu.getAnimations()[0]===a}; menu.remove(); return result;
    });
    assert.deepEqual(menuMotion,{hidden:0,name:'linger-menu-enter',same:true},'Menus unfold once and retain their animation across content refresh');
    assert.deepEqual(await page.evaluate(()=>{
      const overlay=document.createElement('div');overlay.className='linger-ui-drawer-overlay fade-enter-active';
      overlay.innerHTML='<div class="linger-ui-drawer"></div>';document.body.append(overlay);
      const panel=overlay.firstElementChild;
      const result=[getComputedStyle(overlay).transitionDuration,getComputedStyle(panel).transitionDuration,getComputedStyle(overlay).animationName];
      overlay.classList.replace('fade-enter-active','fade-leave-active');
      result.push(getComputedStyle(overlay).transitionDuration,getComputedStyle(panel).transitionDuration);
      overlay.classList.remove('fade-leave-active');
      result.push(getComputedStyle(overlay).animationName);overlay.remove();return result;
    }),['0.38s','0.38s','none','0.18s','0.18s','none'],'Vue overlay and drawer share one lifetime without restarting a fade');
    await page.evaluate(() => {
      const details = document.createElement('details'); details.id = 'disclosure';
      details.style.cssText = 'border:1px solid;padding:8px;transform:scale(.8)';
      details.innerHTML = '<summary>Details</summary><div style="height:100px">Expanded content</div>'; document.body.append(details);
    });
    await page.click('#disclosure summary');
    await page.waitForFunction(()=>document.getElementById('disclosure').getAnimations().some(a=>a.id==='linger-disclosure'));
    assert.equal(await page.$eval('#disclosure', el => {
      const animation = el.getAnimations().find(a => a.id === 'linger-disclosure');
      const expanded = el.querySelector('summary').offsetHeight + el.lastElementChild.offsetHeight;
      return el.open && Math.abs(parseFloat(animation.effect.getKeyframes().at(-1).height) - expanded) <= 1;
    }), true, 'Expansion measures the layout box, even when the disclosure is scaled');
    await page.click('#disclosure summary');
    assert.equal(await page.$eval('#disclosure', async el => {
      await new Promise(requestAnimationFrame);
      return !el.open && el.getAnimations().length === 0;
    }), true, 'Closing native details releases the hidden content space without an empty gap');
    await page.$eval('#disclosure',el=>el.remove());
    await page.evaluate(() => {
      const hold = document.createElement('button'); hold.id = 'hold'; hold.textContent = 'Hold';
      hold.style.cssText = 'position:fixed;left:500px;top:50px;width:180px;height:44px'; document.body.append(hold);
      window.holdCalls = []; window.holdIds = ['original'];
      lingerInteractions.hold(hold, {snapshot: () => holdIds.slice(), confirm: ids => holdCalls.push(ids)});
    });
    await page.mouse.move(560, 70); await page.mouse.down(); await new Promise(r => setTimeout(r, 70)); await page.mouse.up();
    await new Promise(r => setTimeout(r, 950));
    assert.equal(await page.evaluate(() => holdCalls.length), 0, 'Early release cannot confirm');
    await page.mouse.down(); await page.mouse.move(750, 70); await new Promise(r => setTimeout(r, 950)); await page.mouse.up();
    assert.equal(await page.evaluate(() => holdCalls.length), 0, 'Leaving the target cancels the hold');
    await page.mouse.move(560, 70); await page.mouse.down();
    await page.evaluate(() => { holdIds = ['newly-started']; });
    await page.waitForFunction(() => holdCalls.length === 1);
    await page.mouse.up();
    assert.deepEqual(await page.evaluate(() => holdCalls), [['original']], 'Hold acts on the captured scope once');
    await page.mouse.down(); await page.evaluate(() => document.getElementById('hold').dispatchEvent(new PointerEvent('pointercancel')));
    await new Promise(r => setTimeout(r, 950)); await page.mouse.up();
    assert.equal(await page.evaluate(() => holdCalls.length), 1, 'Pointer cancellation cannot confirm');
    await page.evaluate(() => {
      const send = document.createElement('button'); send.id = 'pc-send';
      send.className = 'linger-ui-composer__send-inline'; send.textContent = 'Send';
      send.style.cssText = 'position:absolute;right:12px;bottom:12px;width:32px;height:32px'; document.body.append(send);
      window.pcFinish = lingerInteractions.send(send);
    });
    assert.equal(await page.$eval('#pc-send', el => getComputedStyle(el).position), 'absolute', 'Feedback preserves the PC send anchor');
    await page.$eval('#pc-send', el => el.classList.add('linger-ui-composer__send-inline--busy'));
    await page.evaluate(() => pcFinish('accepted'));
    assert.equal(await page.$eval('#pc-send', el => getComputedStyle(el, '::after').content), 'none', 'A receipt cannot cover the PC stop icon');
    await page.evaluate(() => { document.querySelector('.linger-send-note')?.remove(); });
    await page.waitForFunction(() => !document.querySelector('.linger-send-particle'));
    await page.evaluate(() => {
      const ui = lingerInteractions, el = document.getElementById('send-btn');
      window.finish = ui.send(el, () => true);
    });
    assert.equal(await page.$eval('#send-btn', el => el.dataset.lingerSend), 'pending');
    assert.equal(await page.$eval('#send-btn', el => el.dataset.lingerSendLabel), '发送中');
    assert.equal(await page.$('.linger-send-note'), null, 'No success feedback before a result');
    await page.evaluate(() => finish('queued'));
    assert.equal(await page.$('.linger-send-note'), null, 'Queue feedback stays inside the button');
    assert.equal(await page.$eval('#send-btn', el => el.dataset.lingerSendLabel), '已排队');
    assert.equal(await page.$('.linger-send-particle'), null, 'Queued is not celebrated as received');
    await page.evaluate(() => { finish = lingerInteractions.send(document.getElementById('send-btn'), () => true); finish('accepted'); finish('accepted'); });
    assert.equal(await page.$('.linger-send-note'), null, 'Repeated settlement cannot add a floating message');
    assert.equal(await page.$('.linger-send-particle'), null, 'Routine sends do not create particles');
    assert.equal(await page.$eval('#send-btn', el => el.dataset.lingerSend), 'accepted');
    assert.equal(await page.$eval('#send-btn', el => getComputedStyle(el, '::after').pointerEvents), 'none', 'Feedback cannot block the stop button');
    assert.equal(await page.$eval('#send-btn', el => getComputedStyle(el, '::after').content), '""', 'Phone completion uses an icon, not generated text');
    for (const outcome of ['failed', 'unknown']) {
      await page.evaluate(outcome => { const end = lingerInteractions.send(document.getElementById('send-btn')); end(outcome); }, outcome);
      assert.equal(await page.$eval('#send-btn', el => el.dataset.lingerSend), outcome);
      assert.equal(await page.$('.linger-send-particle'), null);
    }
    await page.evaluate(() => {
      const el = document.getElementById('send-btn');
      const stale = lingerInteractions.send(el, () => false);
      const current = lingerInteractions.send(el, () => true);
      stale('accepted'); window.current = current;
    });
    assert.equal(await page.$('.linger-send-note'), null, 'A late or wrong-chat receipt cannot paint feedback');
    assert.equal(await page.$eval('#send-btn', el => el.dataset.lingerSend), 'pending', 'A stale settlement cannot clear a newer pending send');
    await page.evaluate(() => current());
    await page.evaluate(() => {
      const el = document.getElementById('count'); lingerInteractions.number(el); el.textContent = '2'; lingerInteractions.number(el);
      window.numericAnimation = el.getAnimations()[0]; lingerInteractions.number(el);
    });
    assert.equal(await page.$eval('#count', el => el.getAnimations()[0] === numericAnimation), true, 'Identical state pushes do not replay the number');
    await page.evaluate(() => {
      const strip = document.getElementById('strip'); lingerInteractions.strip(strip);
      strip.children[0].setAttribute('aria-checked', 'false'); strip.children[2].setAttribute('aria-checked', 'true'); lingerInteractions.strip(strip);
    });
    await page.waitForFunction(() => {
      const strip = document.getElementById('strip'), selected = strip.querySelector('[aria-checked=true]'), indicator = strip.querySelector('.linger-filter-indicator');
      return Math.abs(new DOMMatrix(getComputedStyle(indicator).transform).m41 - selected.offsetLeft) < 1;
    });
    const indicatorAligned = () => page.waitForFunction(() => {
      const strip = document.getElementById('strip');
      const selected = strip.querySelector('[aria-checked=true]').getBoundingClientRect();
      const indicator = strip.querySelector('.linger-filter-indicator').getBoundingClientRect();
      return ['left', 'top', 'width', 'height'].every(key => Math.abs(selected[key] - indicator[key]) < 1);
    }, { timeout: 2000 });
    // Reproduce unread entering/exiting after the framework's strip hook. The
    // container size does not change and no further state push repairs it.
    await page.evaluate(() => {
      const strip = document.getElementById('strip'), unread = document.createElement('button');
      unread.id = 'unread'; unread.textContent = '未读 1'; unread.setAttribute('role', 'radio');
      unread.setAttribute('aria-checked', 'false');
      unread.style.cssText = 'flex:none;width:0;padding:0;overflow:hidden;white-space:nowrap;transition:width 240ms ease';
      strip.insertBefore(unread, strip.children[1]);
      strip.style.cssText = 'overflow-x:auto;flex:none';
      strip.querySelectorAll('button').forEach(el => el.style.flexShrink = '0');
      lingerInteractions.strip(strip);
    });
    await indicatorAligned();
    for (const width of [72, 0, 72]) {
      await page.$eval('#unread', (el, width) => el.style.width = width + 'px', width);
      await page.waitForFunction(width => Math.abs(document.getElementById('unread').getBoundingClientRect().width - width) < .1, {}, width);
      await indicatorAligned();
    }
    await page.$eval('#strip', el => { el.style.width = '160px'; el.scrollLeft = 80; });
    await indicatorAligned();
    await page.evaluate(() => {
      lingerInteractions.view(document.getElementById('list'), 'new-page').pause();
      const panel = document.getElementById('panel');
      lingerInteractions.panel(panel, true);
      lingerInteractions.panel(panel, false);
      panel.getAnimations().forEach(animation => animation.pause());
    });
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await page.waitForFunction(()=>document.getElementById('list').getAnimations().length===0);
    assert.equal(await page.$eval('#list',el=>el.getAnimations().length),0,'Changing reduced motion cancels an active page transition');
    assert.equal(await page.$eval('#panel', el => el.hidden && el.dataset.panelState === 'closed' && el.getAnimations().length === 0), true,
      'Changing reduced motion settles an active panel exit');
    await page.evaluate(() => { const panel = document.getElementById('panel'); lingerInteractions.panel(panel, true); lingerInteractions.panel(panel, false); });
    assert.equal(await page.$eval('#panel', el => el.hidden && el.getAnimations().length === 0), true, 'Reduced motion settles panels immediately');
    assert.equal(await page.evaluate(() => {
      const el = document.createElement('dialog'); el.className = 'chat-automation desktop-automation'; document.body.append(el); el.showModal();
      const count = el.getAnimations().length; el.remove(); return count;
    }), 0, 'Native popup also respects reduced motion');
    assert.equal(await page.evaluate(() => {
      const drawer = document.createElement('div'); drawer.className = 'tutorial-drawer visible';
      drawer.innerHTML = '<div class="drawer-panel"></div>'; document.body.append(drawer);
      const duration = getComputedStyle(drawer.firstElementChild).transitionDuration;
      drawer.remove(); return duration;
    }), '0s', 'Visible drawers also skip motion when requested');
    await indicatorAligned();
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);
    await page.evaluate(() => document.documentElement.dataset.perf = 'max');
    await indicatorAligned();
    await page.evaluate(() => delete document.documentElement.dataset.perf);
    await page.evaluate(() => {
      const list = document.getElementById('list'), snap = lingerInteractions.capture(list);
      list.querySelector('[data-session-id=a]').remove(); lingerInteractions.play(snap);
    });
    assert.ok(await page.$('.linger-group-ghost'), 'Collapse has a finite visual exit');
    assert.equal(await page.$eval('.linger-group-ghost', el => el.inert && el.getAttribute('aria-hidden') === 'true'), true);
    await page.waitForFunction(() => !document.querySelector('.linger-group-ghost'));
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await page.evaluate(() => { const end = lingerInteractions.send(document.getElementById('send-btn')); end('accepted'); });
    assert.equal(await page.$('.linger-send-particle'), null, 'Reduced motion retains status without particles');
    assert.equal(await page.$('.linger-send-note'), null);
    assert.equal(await page.$eval('#send-btn', el => getComputedStyle(el, '::after').animationName), 'none');
    assert.equal(await page.evaluate(() => lingerInteractions.capture(document.getElementById('list'))), null);
    assert.deepEqual(errors, []);
    console.log('PASS: popup/menu/disclosure/page motion, refresh stability, focus/scroll/centering, reversals, clean settlement, cancelled holds, send state isolation, counters, groups and reduced motion.');
  } finally { await browser.close(); await new Promise(resolve => server.close(resolve)); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; server.close(); });
