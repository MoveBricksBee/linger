// Exercise the production helper with real browser File/ClipboardEvent/image
// decoding, and the production PC/phone user renderers with stored messages.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8')
  .replace('setTimeout(resolve, 100)', 'setTimeout(resolve, 1)');
const image = { name: '图片 (1).png', mimeType: 'image/png',
  data: fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-icon.png')).toString('base64') };

(async () => {
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  const errors = [];
  try {
    const page = await browser.newPage();
    page.on('pageerror', error => errors.push(error.message));
    let cases = 0;
    for (const options of [
      { phone: false }, { phone: true }, { phone: true, text: '' },
      { phone: true, draft: '保留电脑草稿' },
      { phone: true, reject: true }, { phone: true, partial: true },
      { phone: true, cancel: true }, { phone: true, blockSend: true },
      { phone: true, lateDialog: true, draft: '保留被确认框打断的草稿' },
      { phone: true, lateNonmodal: true },
    ]) {
      await page.setContent('<button data-app-action-sidebar-thread-id="thread" data-app-action-sidebar-thread-selected="true">thread</button>' +
        '<main data-codex-history-swipe-page><form data-composer-surface-variant="default">' +
        '<textarea data-codex-composer aria-label="消息"></textarea><button type="button" id="send" disabled>发送</button></form></main>');
      const result = await page.evaluate(async ({ source, image, options }) => {
        const box = document.querySelector('textarea'), surface = box.closest('form'), send = document.querySelector('#send');
        let submitted = [], pasted = false, removed = 0;
        box.value = options.draft || '';
        box.addEventListener('input', () => { send.disabled = !!options.blockSend || !box.value; });
        box.addEventListener('paste', event => {
          event.preventDefault(); pasted = true;
          if (options.lateDialog || options.lateNonmodal) {
            const dialog = document.createElement('div');
            dialog.setAttribute('role','dialog');
            dialog.setAttribute('aria-modal',options.lateNonmodal ? 'false' : 'true');
            dialog.style.cssText = 'width:100px;height:100px';
            document.body.appendChild(dialog);
          }
          if (options.reject) return;
          const tray = document.createElement('div'); tray.setAttribute('data-composer-attachments', ''); surface.appendChild(tray);
          const files = [...event.clipboardData.files];
          for (const file of options.partial ? files.slice(0, 1) : files) {
            const root = document.createElement('div'); root.setAttribute('role', 'button'); root.setAttribute('aria-label', file.name);
            const img = document.createElement('img'); img.src = URL.createObjectURL(file);
            const remove = document.createElement('button'); remove.type = 'button'; remove.setAttribute('aria-label', '移除“' + file.name + '”');
            remove.onclick = () => { removed++; root.remove(); if (!tray.children.length) tray.remove(); };
            root.append(img, remove); tray.append(root);
          }
          send.disabled = !!options.blockSend;
        });
        send.onclick = () => {
          submitted.push({ text: box.value, images: surface.querySelectorAll('[data-composer-attachments] img').length });
          box.value = ''; surface.querySelector('[data-composer-attachments]')?.remove();
        };
        const ui = eval(source);
        const result = await ui.send({ threadId: 'thread', focus: 'thread', phone: options.phone,
          text: options.text ?? '图文内容', images: options.partial ? [image, { ...image, name: 'second.png' }] : [image],
          canSubmit: () => !(options.cancel && pasted) });
        return { result, submitted, draft: box.value, removed, remaining: surface.querySelectorAll('[data-composer-attachments] img').length };
      }, { source, image, options });
      if (options.reject || options.partial || options.cancel || options.blockSend || options.lateDialog) {
        assert.equal(result.result.ok, false, JSON.stringify({ options, result }));
        if (options.lateDialog) assert.equal(result.result.reason,'native-dialog-open');
        assert.equal(result.submitted.length, 0);
        assert.equal(result.remaining, 0, 'Failed sends remove their own native images');
        assert.equal(result.draft, options.draft || '', 'Failed sends restore the original text');
      } else {
        assert.equal(result.result.ok, true, JSON.stringify({ options, result }));
        assert.deepEqual(result.submitted, [{ text: options.text ?? '图文内容', images: 1 }]);
        assert.equal(result.draft, options.draft || '');
      }
      cases++;
    }
    // Use the actual user-bubble renderers; assistant Markdown uses different rules.
    const pc = fs.readFileSync(path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
    const desktop = vm.createContext({ Oa: () => '', _0x4afccb: value => value });
    const normalizer = pc.indexOf('function lingerNormalizeImageUris(');
    vm.runInContext(pc.slice(normalizer, pc.indexOf('\n}', normalizer) + 2), desktop);
    vm.runInContext(pc.slice(pc.indexOf('function Jc('), pc.indexOf('var nl =', pc.indexOf('function Jc('))), desktop);
    const mobile = fs.readFileSync(path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
    const phone = vm.createContext({ markdownit: require(path.join(__dirname, '../src-tauri/src/mobile/web/markdown-it.umd.min.js')) });
    vm.runInContext(mobile.slice(mobile.indexOf('const lingerMobileEscapeHtml'), mobile.indexOf('/** 复制用纯文本')) +
      ';globalThis.renderUser=lingerMobileRenderUserBody;', phone);
    const body = '图文内容\n![photo](data:image/png;base64,' + image.data + ')';
    for (const html of [desktop.tl(body), phone.renderUser(body)]) {
      await page.setContent(html);
      await page.waitForFunction(() => document.querySelector('img')?.naturalWidth > 0);
      assert.equal(await page.$eval('img', img => img.naturalWidth), 256);
    }
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ ok: true, nativeSendCases: cases, pcAndPhonePixelsDecoded: true, pageErrors: 0 }));
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
