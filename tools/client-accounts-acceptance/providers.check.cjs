// No provider/model calls. Exercise real shipped UI with synthetic quota and identity receipts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {test} = require('node:test');
const {openFixture, openPicker, ready} = require('./browser-fixture.cjs');
const assets = path.resolve(__dirname, '../../frontend/assets');

test('Antigravity, Grok CLI and Grok Build accounts query their own quota without routing changes', async () => {
  const fixture = await openFixture({providerQuotaFixture:true, deferPhone:true});
  const {desktop, states, requests} = fixture;
  try {
    for (const [name, id] of [['Antigravity','antigravity'],['Grok CLI','grok'],['Grok Build','cursor']]) {
      const item = await openPicker(desktop, name);
      assert.ok(item, name);
      await item.element.click();
      await ready(desktop);
      await desktop.waitForFunction((id) => {
        const cards = [...document.querySelectorAll('.linger-account-quota')];
        return cards.length === 3 && cards.every(card => id === 'cursor'
          ? card.innerText.includes('Grok Build 与旧 Cursor 套餐独立') && !card.innerText.includes('73%')
          : card.innerText.includes(id + ' fixture pool') && card.innerText.includes('73%'));
      }, {}, id);
      const quota = requests.filter(row => row.clientId === id && row.command.action === 'refreshQuota');
      assert.deepEqual(quota.map(row => row.command.id).sort(), ['A','B','C']);
      assert.equal(states.get(id).revision, 1);
      assert.equal(states.get(id).activeId, 'A');
    }
    assert.ok(!requests.some(row => ['select','auto','register','remove','reorder'].includes(row.command.action)));
  } finally { await fixture.close(); }
});

test('all three desktop titlebar usage controls open, refresh and dismiss with keyboard', async () => {
  const fixture = await openFixture({deferPhone:true});
  const page = await fixture.browser.newPage();
  try {
    await page.goto(fixture.desktop.url());
    await page.setContent('<div class="linger-client-quota"></div>');
    await page.addStyleTag({content:fs.readFileSync(path.join(assets,'linger-quota.css'),'utf8')});
    const q = {grokPercent:31,percent:72,updatedAt:Date.now(),antigravity:{usedPercent:0,models:[{id:'m',label:'Gemini',usedPercent:21}],model:'m'}};
    await page.evaluate(q => {
      window.__providerCalls=[];
      localStorage.setItem('linger:client-engine','grok');
      window.__TAURI_INTERNALS__={invoke:async (name,args)=>{
        window.__providerCalls.push({name,args}); return q;
      }};
    },q);
    await page.addScriptTag({content:fs.readFileSync(path.join(assets,'linger-quota.js'),'utf8')});
    for (const [engine, expected] of [['grok','69%'],['cursor','—'],['antigravity','79%']]) {
      await page.evaluate(engine=>{localStorage.setItem('linger:client-engine',engine); window.dispatchEvent(new Event('linger:quota-refresh'));},engine);
      await page.waitForFunction(expected=>document.querySelector('.linger-quota__summary')?.textContent.includes(expected),{},expected);
      await page.click('.linger-quota__btn');
      await page.waitForSelector('.linger-quota.is-open #linger-provider-quota-panel');
      if (engine === 'cursor') {
        const panel = await page.$eval('#linger-provider-quota-panel', el=>el.innerText);
        assert.ok(panel.includes('旧 Cursor 套餐独立'));
        assert.ok(!panel.includes('72%') && !panel.includes('28%') && !panel.includes('Auto / Composer'));
        assert.ok(panel.includes('打开 Grok 官方 Usage'));
      }
      await page.click('#linger-provider-quota-panel button');
      await page.waitForFunction(engine=>window.__providerCalls.some(x=>x.name==='linger_provider_quota_refresh' && x.args.engine===engine),{},engine);
      await page.waitForFunction(()=>!document.querySelector('#linger-provider-quota-panel button')?.disabled);
      await page.focus('.linger-quota__btn');
      await page.keyboard.press('Escape');
      await page.waitForFunction(()=>document.querySelector('.linger-quota__btn').getAttribute('aria-expanded')==='false');
    }
  } finally { await page.close(); await fixture.close(); }
});
