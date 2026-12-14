'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();
const assets = path.join(__dirname, '../frontend/assets');

(async () => {
  const browser = await puppeteer.launch({headless:true, executablePath:runtime.browserPath()});
  try {
    for (const desktop of [true, false]) {
      const surface = desktop ? 'desktop' : 'phone';
      const page = await browser.newPage();
      try {
        await page.setViewport(desktop ? {width:1000,height:680} : {width:320,height:410,isMobile:true,hasTouch:true});
        await page.setContent('<meta name="viewport" content="width=device-width,initial-scale=1"><button id="other">无关按钮</button><main class="linger-ui-main__body"></main><section id="chat-screen"><div class="chat-thread"></div></section>');
        await page.addStyleTag({path:path.join(assets,'linger-session-handoff.css')});
        await page.evaluate(desktop => {
          const some = {id:'fixture-handoff', sourceId:'fixture-source', targetId:'fixture-target',
            sourceEngine:'cursor', targetEngine:'chatgpt', sourceTitle:'来源', targetTitle:'目标',
            statusMessage:'需要核对收到的回执', phase:'delivery_unknown', revision:1};
          const fixture = window.fixture = { row:some, actions:[] };
          const request = req => {
            if(req.op==='status')return {handoffs:[structuredClone(fixture.row), ...(fixture.second ? [{
              ...fixture.row, id:'fixture-second', sourceId:'source-second', targetId:'target-second'
            }] : [])]};
            if(req.op==='preview')return {sourceId:req.sourceId,sourceAvailable:true,groups:[],modes:[]};
            fixture.actions.push(req);
            return new Promise(resolve => fixture.release = () => resolve({handoff:structuredClone(fixture.row)}));
          };
          fixture.request = request;
          if (desktop) window.__TAURI_INTERNALS__ = { invoke: (_,args) => Promise.resolve(request(args.request)) };
        }, desktop);
        await page.addScriptTag({path:path.join(assets,'linger-session-handoff.js')});
        await page.evaluate(async desktop => {
          const app=window.lingerSessionHandoff;
          if(desktop)app.bindDesktop({toast(){}});
          else app.bindPhone({request:window.fixture.request,toast(){}});
          app.setActiveSession('fixture-source');
          await app.refresh();
        }, desktop);
        const control = '.lsh-banner__actions button:first-child';
        await page.waitForSelector(control,{visible:true});
        await page.focus(control);
        await page.evaluate(() => {
          const banner = document.querySelector('.lsh-banner');
          window.fixture.focused = document.activeElement;
          window.fixture.writes = 0;
          new MutationObserver(entries => {window.fixture.writes += entries.length;})
            .observe(banner,{childList:true,subtree:true,attributes:true});
        });
        await page.evaluate(() => window.lingerSessionHandoff.refresh());
        assert.equal(await page.evaluate(() => window.fixture.writes), 0, surface+' skips unchanged status DOM');
        assert.equal(await page.evaluate(() => window.fixture.focused === document.activeElement), true);
        await page.evaluate(async () => {
          window.fixture.row.revision++;
          window.fixture.row.statusMessage='回执状态更新';
          await window.lingerSessionHandoff.refresh();
        });
        assert.equal(await page.$eval(control,n=>n===document.activeElement),true,surface+' same action stays focused after update');
        await page.keyboard.press('Enter');
        await page.waitForFunction(() => typeof window.fixture.release==='function');
        assert.equal(await page.$eval(control,n=>n===document.activeElement && n.getAttribute('aria-disabled')==='true'),true);
        await page.keyboard.press('Enter');
        assert.equal(await page.evaluate(() => window.fixture.actions.length),1,surface+' pending keyboard activation does not duplicate');
        await page.evaluate(() => window.fixture.release());
        await page.waitForFunction(sel => document.querySelector(sel)?.getAttribute('aria-disabled')!=='true',{},control);
        assert.equal(await page.$eval(control,n=>n===document.activeElement),true);
        assert.equal(await page.evaluate(() => window.fixture.actions[0].expectedRevision),2);
        await page.evaluate(async () => {
          window.fixture.second = true;
          await window.lingerSessionHandoff.open('fixture-source');
          [...document.querySelectorAll('.lsh-tab')].find(tab=>tab.textContent.includes('转移进度与记录')).click();
          await window.lingerSessionHandoff.refresh();
        });
        const second = '.lsh-history-card:nth-child(2) .lsh-history-card__actions button:first-child';
        await page.waitForSelector(second,{visible:true});
        await page.focus(second);
        await page.evaluate(() => window.lingerSessionHandoff.refresh());
        assert.equal(await page.$eval(second,n=>n===document.activeElement),true,surface+' history must not focus a different transfer');
        await page.keyboard.press('Enter');
        await page.waitForFunction(() => window.fixture.actions.length===2);
        assert.equal(await page.evaluate(() => window.fixture.actions[1].handoffId),'fixture-second');
        await page.evaluate(() => window.fixture.release());

      } finally { await page.close(); }
    }
    console.log('Handoff recovery banner: desktop and 320px phone focus, stable refresh, current receipt revision, no duplicate action.');
  } finally { await browser.close(); }
})().catch(err => { console.error(err.stack); process.exitCode=1; });
