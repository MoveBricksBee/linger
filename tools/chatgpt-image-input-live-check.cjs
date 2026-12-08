// Native desktop input verification with the submit action removed. No prompts.
'use strict';
const fs = require('node:fs');
const assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const original = fs.readFileSync(require('node:path').join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
const marker = '    button.click();\n    submitted = true;';
assert.equal(original.split(marker).length, 2);
const source = original.replace(marker,
  '    return {ok:true,images:stagedImages.map(({img})=>({width:img.naturalWidth,height:img.naturalHeight}))};\n    submitted=true;');
const image = { name: 'native-image-check.png', mimeType: 'image/png',
  data: fs.readFileSync(require('node:path').join(__dirname, '../frontend/assets/linger-icon.png')).toString('base64') };
(async () => {
  let cases = 0;
  for (const options of [{ phone: false, text: '电脑图文附件' }, { phone: true, text: '手机两张图片', two: true }, { phone: true, text: '' }]) {
    const images = options.two ? [image, { ...image, name: 'native-image-check-2.png' }] : [image];
    const result = await evaluate(`(async()=>{
      const ui=${source};
      const old=[...document.querySelectorAll('[data-app-action-sidebar-thread-selected=true]')].find(e=>e.getBoundingClientRect().width>0)?.getAttribute('data-app-action-sidebar-thread-id');
      try{return await ui.send({threadId:'image-input-check',focus:'new',text:${JSON.stringify(options.text)},phone:${options.phone},images:${JSON.stringify(images)}});}
      finally{if(old)await ui.openThread(old);}
    })()`);
    assert.equal(result.ok, true, JSON.stringify(result));
    assert.equal(result.images.length, images.length);
    assert.ok(result.images.every(i => i.width === 256 && i.height === 256));
    cases++;
  }
  console.log(JSON.stringify({ ok: true, cases, pc: true, phone: true, multipleImages: true, imageOnly: true, promptsSent: 0 }));
})().catch(error => { console.error(error.message); process.exitCode = 1; });
