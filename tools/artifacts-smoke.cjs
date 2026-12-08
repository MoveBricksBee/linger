// Production PC/phone Markdown + shared viewer, using a separate headless browser.
'use strict';
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const assert = require('node:assert/strict'), zlib = require('node:zlib');
const {spawnSync}=require('node:child_process');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.join(__dirname, '..');
const read = p => fs.readFileSync(path.join(root, p), 'utf8');
function zip(entries) {
  const local = [], central = []; let offset = 0;
  for (const [name, text] of Object.entries(entries)) {
    const nameBytes = Buffer.from(name), raw = Buffer.from(text), data = zlib.deflateRawSync(raw);
    let crc = -1; for (const byte of raw) { crc ^= byte; for (let i=0;i<8;i++) crc = (crc >>> 1) ^ ((crc & 1) ? 0xedb88320 : 0); } crc = (crc ^ -1) >>> 0;
    const l = Buffer.alloc(30); l.writeUInt32LE(0x04034b50); l.writeUInt16LE(20,4); l.writeUInt16LE(8,8); l.writeUInt32LE(crc,14);
    l.writeUInt32LE(data.length,18); l.writeUInt32LE(raw.length,22); l.writeUInt16LE(nameBytes.length,26);
    local.push(l,nameBytes,data);
    const c = Buffer.alloc(46); c.writeUInt32LE(0x02014b50); c.writeUInt16LE(20,4); c.writeUInt16LE(20,6); c.writeUInt16LE(8,10);
    c.writeUInt32LE(crc,16); c.writeUInt32LE(data.length,20); c.writeUInt32LE(raw.length,24); c.writeUInt16LE(nameBytes.length,28); c.writeUInt32LE(offset,42);
    central.push(c,nameBytes); offset += l.length + nameBytes.length + data.length;
  }
  const directory = Buffer.concat(central), end = Buffer.alloc(22); end.writeUInt32LE(0x06054b50);
  end.writeUInt16LE(Object.keys(entries).length,8); end.writeUInt16LE(Object.keys(entries).length,10); end.writeUInt32LE(directory.length,12); end.writeUInt32LE(offset,16);
  return Buffer.concat([...local,directory,end]);
}
function wav() {
  const bytes=Buffer.alloc(44+6000); bytes.write('RIFF'); bytes.writeUInt32LE(bytes.length-8,4); bytes.write('WAVEfmt ',8);
  bytes.writeUInt32LE(16,16);bytes.writeUInt16LE(1,20);bytes.writeUInt16LE(1,22);bytes.writeUInt32LE(12000,24);
  bytes.writeUInt32LE(24000,28);bytes.writeUInt16LE(2,32);bytes.writeUInt16LE(16,34);bytes.write('data',36);bytes.writeUInt32LE(6000,40);return bytes;
}
function pdf() {
  const stream='BT /F1 24 Tf 50 700 Td (Artifact PDF) Tj ET';
  const objects=['<</Type/Catalog/Pages 2 0 R>>','<</Type/Pages/Kids[3 0 R]/Count 1>>',
    '<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]/Resources<</Font<</F1 4 0 R>>>>/Contents 5 0 R>>',
    '<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>','<</Length '+stream.length+'>>\nstream\n'+stream+'\nendstream'];
  let text='%PDF-1.4\n';const offsets=[0];objects.forEach((o,i)=>{offsets.push(Buffer.byteLength(text));text+=(i+1)+' 0 obj\n'+o+'\nendobj\n';});
  const xref=Buffer.byteLength(text);text+='xref\n0 6\n0000000000 65535 f \n'+offsets.slice(1).map(n=>String(n).padStart(10,'0')+' 00000 n \n').join('');
  return Buffer.from(text+'trailer\n<</Size 6/Root 1 0 R>>\nstartxref\n'+xref+'\n%%EOF\n');
}
const fixtures = [
  ['图片 (1).png','image/png',fs.readFileSync(path.join(root,'frontend/assets/linger-icon.png'))],
  ['说明.txt','text/plain',Buffer.from('正文 <script>不会执行</script>')],
  ['报告.docx','application/zip',zip({'word/document.xml':'<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>文档正文</w:t></w:r></w:p></w:body></w:document>'})],
  ['数据.xlsx','application/zip',zip({'xl/workbook.xml':'<workbook xmlns:r="r"><sheets><sheet name="销售" r:id="r1"/><sheet name="库存" r:id="r2"/></sheets></workbook>',
    'xl/_rels/workbook.xml.rels':'<Relationships><Relationship Id="r1" Target="worksheets/sheet1.xml"/><Relationship Id="r2" Target="worksheets/sheet2.xml"/></Relationships>',
    'xl/worksheets/sheet1.xml':'<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>销售额</t></is></c><c r="C1"><v>42</v></c></row></sheetData></worksheet>',
    'xl/worksheets/sheet2.xml':'<worksheet><sheetData><row r="1"><c r="A1"><v>99</v></c></row></sheetData></worksheet>'})],
  ['展示.pptx','application/zip',zip({'ppt/slides/slide1.xml':'<p:sld xmlns:p="p" xmlns:a="a"><a:p><a:r><a:t>第一张幻灯片</a:t></a:r></a:p></p:sld>'})],
  ['页面.html','text/html',Buffer.from('<h1>隔离网页预览</h1><script>document.querySelector("h1").textContent="交互正常";try{parent.document.body.dataset.escaped="yes"}catch{}</script>')],
  ['视频.webm','video/webm',Buffer.alloc(0)], ['音频.wav','audio/wav',wav()],
  ['报告.pdf','application/pdf',pdf()],
  ['附件.zip','application/zip',zip({'目录/说明.txt':'内容'})],
  ['产品说明.md','text/markdown',Buffer.from('# 产物预览\n\n## Markdown 展示\n\n这是 **渲染后的文档**，支持列表、引用、表格和代码。\n\n- 直接查看文档\n- 下载原文件\n\n> 保留原始文件，可随时下载。\n\n| 格式 | 展示方式 |\n| --- | --- |\n| Markdown | 文档预览 |\n| CSV | 表格 |\n\n```js\nconst preview = true;\n```\n\n<script>document.body.dataset.markdownEscaped="yes"</script>\n\n[危险链接](javascript:alert(1))\n')],
  ['明细.csv','text/csv',Buffer.from('\uFEFF项目,说明,数量\r\n产品,"含逗号,以及""引号""",42\r\n第二行,"跨\n行",7\r\n')],
  ['记录.tsv','text/tab-separated-values',Buffer.from('列一\t列二\n值一\t值二\n')],
  ['配置.json','application/json',Buffer.from('{"id":900719925474099312345,"enabled":true,"nested":[{"name":"测试"},{}]}')],
  ['无效.json','application/json',Buffer.from('{invalid json}')],
  ['深层.json','application/json',Buffer.from('['.repeat(80)+'0'+']'.repeat(80))],
  ['旧版.doc','application/msword',Buffer.from('legacy Word fixture')],
  ['损坏.docx','application/zip',Buffer.from('invalid ZIP fixture')],
  ['附录.mdx','application/octet-stream',Buffer.from('# MDX 附录\n\n- **阅读正文**\n\n<Example />\n')],
];
const ids = fixtures.map((_,i)=>(i+1).toString(16).padStart(64,'0'));
const values = Object.fromEntries(fixtures.map(([name,mime,bytes],i)=>[ids[i],{name,mime,size:bytes.length,data:bytes.toString('base64')}]));
const pc = read('frontend/assets/AppShell-BD2qs8dX.js');
const pcRenderer = pc.slice(pc.indexOf('var Gc ='),pc.indexOf('var fl =',pc.indexOf('var Gc =')));
const mobile = read('src-tauri/src/mobile/web/app.js');
const phoneRenderer = mobile.slice(mobile.indexOf('const lingerMobileEscapeHtml'),mobile.indexOf('/** 复制用纯文本'));
const server = http.createServer((req,res)=>{
  const pathname = new URL(req.url,'http://localhost').pathname;
  if (pathname === '/') {res.setHeader('content-type','text/html; charset=utf-8'); return res.end('<html><body style="background:#101522;color:white;font-family:system-ui"><main id="messages"></main></body></html>');}
  const file = pathname === '/md.js' ? path.join(root,'src-tauri/src/mobile/web/markdown-it.umd.min.js') : path.join(root,'frontend',pathname);
  if (!file.startsWith(path.join(root,'frontend')) && pathname !== '/md.js') { res.writeHead(404); return res.end(); }
  if (!fs.existsSync(file)) {res.writeHead(404); return res.end();}
  res.setHeader('content-type',file.endsWith('.css')?'text/css': 'text/javascript'); fs.createReadStream(file).pipe(res);
});
(async()=>{
  await new Promise(r=>server.listen(0,'127.0.0.1',r));
  const origin = 'http://127.0.0.1:'+server.address().port;
  const browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,windowsHide:true});
  try {
    const encoded=spawnSync('ffmpeg',['-hide_banner','-loglevel','error','-f','lavfi','-i','color=c=blue:s=160x90:r=10:d=0.4','-an','-c:v','libvpx','-f','webm','pipe:1'],{maxBuffer:1048576,windowsHide:true});
    if(encoded.status!==0)throw Error('ffmpeg fixture: '+encoded.stderr);const video=encoded.stdout;
    fixtures[6][2]=video;values[ids[6]]={name:fixtures[6][0],mime:'video/webm',size:video.length,data:video.toString('base64')};
    let cases = 0;
    for (const mode of ['pc','phone']) {
      const page = await browser.newPage(); await page.setViewport(mode==='phone'?{width:390,height:844}:{width:1100,height:900});
      const errors=[]; page.on('pageerror',e=>errors.push(e.message));
      await page.goto(origin); await page.addScriptTag({url:origin+'/md.js'}); await page.addStyleTag({url:origin+'/assets/linger-artifacts.css'});
      await page.evaluate(async ({pcRenderer,phoneRenderer,mode,values})=>{
        window.lingerReadArtifact = async id => { if(!values[id]) throw Error('产物文件已不可用'); return values[id]; };
        if(mode==='pc') {
          window.wordOpenCalls=[];
          window.revealCalls=[];
          window.__TAURI_INTERNALS__={invoke:async(command,args)=>{
            if(command==='read_artifact')return values[args.id];
            if(command==='open_artifact'){window.wordOpenCalls.push(args.id);return;}
            if(command==='reveal_artifact'){window.revealCalls.push(args.id);return;}
            throw Error('Unexpected IPC '+command);
          }};
          delete window.lingerReadArtifact;
          const vendor = await import('/assets/vendor-D1eonqu4.js'), purifier = await import('/assets/vendor-BydHPaG9.js');
          window._0x11b74b=vendor.t; window._0x4fa50b=purifier.t; window.Oa=()=>''; window._0x4afccb=x=>x;
          window.eval(pcRenderer+';window.renderOutput=dl;');
          window.markdownit=undefined; // Exercise the PC viewer's bundled dynamic import.
        } else window.eval(phoneRenderer+';window.renderOutput=lingerMobileRenderMarkdown;');
      },{pcRenderer,phoneRenderer,mode,values});
      await page.addScriptTag({url:origin+'/assets/linger-artifacts.js'});
      await page.addScriptTag({url:origin+'/assets/linger-chatgpt-mirror.js'});
      const nativeOutput = await page.evaluate(async()=>{
        const step={bubbleId:'codex-output-typed-tool',kind:'text',label:'回复',detail:'产物',facet:{type:'chatgpt',activity:'text'}};
        const feed={openId:{value:'fixture'}};
        const result=lingerChatgptMirror.completeFeed(feed,{composerId:'fixture',steps:[step]},async()=>({steps:[step],cursor:1,totalSteps:1}),()=>{});
        clearTimeout(feed.chatgptComplete.timer);
        return lingerChatgptMirror.native(step)&&result.steps[0]?.bubbleId===step.bubbleId;
      }); assert.equal(nativeOutput,true,'Typed tool outputs survive the production native feed filter');
      await page.evaluate(({ids,fixtures})=>{
        document.querySelector('#messages').innerHTML=window.renderOutput(fixtures.map((f,i)=>'['+f[0]+'](/__linger_artifacts/'+ids[i]+'/'+encodeURIComponent(f[0])+')').join('\n\n'));
      },{ids,fixtures:fixtures.map(f=>[f[0]])});
      await page.waitForFunction(count=>document.querySelectorAll('.linger-artifact-link').length===count,{},fixtures.length);
      await page.waitForFunction(()=>document.querySelector('.linger-artifact-thumb')?.naturalWidth>0);
      const commonComponent = await page.evaluate(() => {
        const root = document.querySelector('#messages'), before = root.innerHTML;
        lingerArtifacts.enhance(null); lingerArtifacts.enhance(root); lingerArtifacts.enhance(root);
        return { idempotent: before === root.innerHTML,
          imageLabels: root.querySelector('.linger-artifact-link:has(.linger-artifact-thumb)').querySelectorAll('.linger-artifact-kind,.linger-artifact-name,.linger-artifact-action').length,
          links: [...root.querySelectorAll('.linger-artifact-link:not(:has(.linger-artifact-thumb))')].map(anchor => ({
            filename: decodeURIComponent(new URL(anchor.href).pathname.split('/').pop()),
            label: anchor.querySelector('.linger-artifact-name')?.textContent,
            icon: !!anchor.querySelector('.linger-artifact-kind svg path'),
            kindText: anchor.querySelector('.linger-artifact-kind')?.textContent,
            action: !!anchor.querySelector('.linger-artifact-action'),
            color: getComputedStyle(anchor).color,
            parentColor: getComputedStyle(anchor.parentElement).color,
          })) };
      });
      assert.equal(commonComponent.idempotent,true,'Every client can mount the shared output component without duplicate UI');
      assert.equal(commonComponent.imageLabels,0);
      for (const link of commonComponent.links) {
        assert.equal(link.label, link.filename, 'File entry shows the real filename');
        assert.ok(link.icon, 'Type is represented by a vector icon');
        assert.equal(link.kindText, ''); assert.equal(link.action, false);
        assert.notEqual(link.color, link.parentColor, 'Clickable filename has a distinct link color');
      }
      const inline = await page.evaluate(id=>{
        const anchor=document.querySelector('.linger-artifact-link[href*="'+id+'"]');
        const line=anchor.parentElement;
        line.style.cssText='font:14px/24px system-ui';
        line.prepend(document.createTextNode('完整说明见：'));line.append(document.createTextNode('。'));
        const style=getComputedStyle(anchor),rect=anchor.getBoundingClientRect();
        return {border:style.borderTopWidth,padding:style.paddingTop,margin:style.marginTop,height:rect.height,lineHeight:line.getBoundingClientRect().height};
      },ids[10]);
      assert.equal(inline.border,'0px');assert.equal(inline.padding,'0px');assert.equal(inline.margin,'0px');
      assert.ok(inline.height<=25 && inline.lineHeight<=25,'File links stay within one text line on PC and phone');
      for (let i=0;i<fixtures.length;i++) {
        await page.$eval('.linger-artifact-link[href*="'+ids[i]+'"]',el=>el.click());
        await page.waitForFunction(()=>document.querySelector('.linger-artifact-dialog button')?.disabled===false);
        const type=path.extname(fixtures[i][0]);
        if(type==='.docx' && !fixtures[i][0].startsWith('损坏')) {
          await page.waitForFunction(()=>document.querySelector('dialog').textContent.includes('文档正文'));
          if(mode==='pc') {
            await page.$$eval('dialog button',ns=>ns.find(n=>n.textContent==='用默认程序打开').click());
            assert.equal(await page.evaluate(id=>window.wordOpenCalls.includes(id),ids[i]),true);
          }
        }
        if(type==='.doc' || fixtures[i][0]==='损坏.docx') {
          await page.waitForFunction(()=>document.querySelector('dialog').textContent.includes('默认程序打开')||document.querySelector('dialog').textContent.includes('下载后使用'));
          if(mode==='pc') {
            await page.waitForFunction(id=>window.wordOpenCalls.includes(id),{},ids[i]);
            // A missing OS association must stay visible and allow retry/download.
            await page.evaluate(()=>{const old=window.__TAURI_INTERNALS__.invoke;window.__TAURI_INTERNALS__.invoke=(cmd,args)=>cmd==='open_artifact'?Promise.reject('没有关联程序'):old(cmd,args);});
            await page.$$eval('dialog button',ns=>ns.find(n=>n.textContent==='用默认程序打开').click());
            await page.waitForFunction(()=>document.querySelector('dialog').textContent.includes('没有关联程序'));
            await page.evaluate(()=>{const old=window.__TAURI_INTERNALS__.invoke;window.__TAURI_INTERNALS__.invoke=(cmd,args)=>cmd==='open_artifact'?(window.wordOpenCalls.push(args.id),Promise.resolve()):old(cmd,args);});
          } else assert.equal(await page.$$eval('dialog button',ns=>ns.filter(n=>n.textContent==='用默认程序打开').length),0);
        }
        if(type==='.xlsx') {
          await page.waitForSelector('dialog td'); assert.match(await page.$eval('dialog',n=>n.textContent),/销售额.*42/s);
          await page.$$eval('.linger-artifact-tabs button',bs=>bs[1].click()); await page.waitForFunction(()=>document.querySelector('dialog td')?.textContent==='99');
        }
        if(type==='.pptx') await page.waitForFunction(()=>document.querySelector('dialog').textContent.includes('第一张幻灯片'));
        if(type==='.html') {
          await page.waitForSelector('dialog iframe'); const frame=await (await page.$('dialog iframe')).contentFrame(); await frame.waitForFunction(()=>document.querySelector('h1')?.textContent==='交互正常');
          assert.equal(await page.$eval('body',b=>b.dataset.escaped),undefined);
        }
        if(type==='.png') await page.waitForFunction(()=>document.querySelector('.linger-artifact-full-image')?.naturalWidth>0);
        if(type==='.wav') await page.waitForFunction(()=>document.querySelector('dialog audio')?.duration>0);
        if(type==='.webm') {
          try { await page.waitForFunction(()=>document.querySelector('dialog video')?.videoWidth===160); }
          catch(error) { const state=await page.$eval('dialog video',v=>({width:v.videoWidth,height:v.videoHeight,ready:v.readyState,network:v.networkState,error:v.error?.message,src:v.currentSrc}));throw Error('Video decode: '+JSON.stringify({mode,bytes:video.length,state})); }
        }
        if(type==='.txt') assert.match(await page.$eval('dialog pre',n=>n.textContent),/<script>不会执行<\/script>/);
        if(type==='.md') {
          await page.waitForSelector('dialog .linger-artifact-markdown h1');
          assert.equal(await page.$eval('dialog h1',n=>n.textContent),'产物预览');
          assert.equal(await page.$$eval('dialog .linger-artifact-markdown td',ns=>ns.length),4);
          assert.equal(await page.$$eval('dialog .linger-artifact-markdown script,dialog a[href^="javascript:"]',ns=>ns.length),0);
          assert.equal(await page.$eval('body',n=>n.dataset.markdownEscaped),undefined);
          fs.mkdirSync(path.join(root,'.linger-recon'),{recursive:true});await page.screenshot({path:path.join(root,'.linger-recon/artifacts-markdown-'+mode+'.png')});
        }
        if(type==='.mdx') {
          const preview='dialog .linger-artifact-markdown';
          await page.waitForSelector(preview+' h1');
          assert.equal(await page.$eval(preview+' h1',n=>n.textContent),'MDX 附录');
          assert.equal(await page.$eval(preview+' li strong',n=>n.textContent),'阅读正文');
          assert.match(await page.$eval(preview,n=>n.textContent),/<Example \/>/);
          assert.equal(await page.$(preview+' example, dialog .linger-format-code'),null);
        }
        if(type==='.csv') {
          await page.waitForSelector('dialog th');
          assert.deepEqual(await page.$$eval('dialog tr:nth-child(2) td',ns=>ns.map(n=>n.textContent)),['产品','含逗号,以及"引号"','42']);
          assert.equal(await page.$eval('dialog tr:nth-child(3) td:nth-child(2)',n=>n.textContent),'跨\n行');
        }
        if(type==='.tsv') {await page.waitForSelector('dialog td');assert.equal(await page.$eval('dialog td:nth-child(2)',n=>n.textContent),'值二');}
        if(type==='.json') {
          if(/^(无效|深层)/.test(fixtures[i][0])) await page.waitForSelector('dialog .linger-artifact-error');
          else {await page.waitForSelector('.linger-artifact-json');assert.match(await page.$eval('.linger-artifact-json',n=>n.textContent),/900719925474099312345/);}
        }
        if(['.md','.mdx','.csv','.tsv','.json','.html'].includes(type)) {
          assert.equal(await page.$$eval('dialog .linger-artifact-preview-modes,dialog [role=tablist],dialog .linger-artifact-source',ns=>ns.length),0);
          assert.equal(await page.$eval('.linger-artifact-rendered',n=>n.hidden),false);
          assert.equal(await page.$eval('dialog .linger-artifact-head button',n=>n.disabled),false);
          assert.doesNotMatch(await page.$eval('dialog',n=>n.textContent),/可切换源码/);
        }
        if(mode==='pc') {
          await page.$$eval('dialog .linger-artifact-head button',async ns=>await ns.find(n=>n.textContent==='用默认程序打开').onclick());
          assert.equal(await page.evaluate(id=>window.wordOpenCalls.includes(id),ids[i]),true,'Every format supports the native default opener');
          assert.equal(await page.$$eval('dialog .linger-artifact-head button',ns=>ns.filter(n=>n.textContent==='下载原文件').length),0);
          await page.$$eval('dialog .linger-artifact-head button',async ns=>await ns.find(n=>n.textContent==='打开文件所在位置').onclick());
          assert.equal(await page.evaluate(id=>window.revealCalls.includes(id),ids[i]),true,'Every format reveals its opaque artifact ID');
          if(type==='.md') {
            await page.evaluate(()=>{const old=window.__TAURI_INTERNALS__.invoke;window.__TAURI_INTERNALS__.invoke=(cmd,args)=>cmd==='reveal_artifact'?Promise.reject('打开资源管理器失败'):old(cmd,args);});
            await page.$$eval('dialog .linger-artifact-head button',async ns=>await ns.find(n=>n.textContent==='打开文件所在位置').onclick());
            assert.match(await page.$eval('dialog',n=>n.textContent),/打开资源管理器失败/);
            assert.equal(await page.$$eval('dialog button',ns=>ns.find(n=>n.textContent==='打开文件所在位置').disabled),false);
            await page.evaluate(()=>{const old=window.__TAURI_INTERNALS__.invoke;window.__TAURI_INTERNALS__.invoke=(cmd,args)=>cmd==='reveal_artifact'?(window.revealCalls.push(args.id),Promise.resolve()):old(cmd,args);});
          }
        } else {
          assert.equal(await page.$$eval('dialog button',ns=>ns.filter(n=>['用默认程序打开','打开文件所在位置'].includes(n.textContent)).length),0);
          assert.equal(await page.$$eval('dialog button',ns=>ns.filter(n=>n.textContent==='下载原文件').length),1);
        }
        await page.keyboard.press('Escape'); await page.waitForFunction(()=>!document.querySelector('dialog')); cases++;
      }
      // A failed read is visible and retryable; malicious foreign marker URLs stay untouched.
      await page.evaluate(()=>{ const a=document.createElement('a');a.href='/__linger_artifacts/'+'f'.repeat(64)+'/missing.txt';a.textContent='缺失文件';document.querySelector('main').append(a); });
      await page.waitForFunction(count=>document.querySelectorAll('.linger-artifact-link').length===count,{},fixtures.length+1);
      await page.$eval('a[href*="'+'f'.repeat(64)+'"]',n=>n.click()); await page.waitForSelector('.linger-artifact-error');
      assert.equal(await page.evaluate(()=>lingerArtifacts.reference('https://foreign.invalid/__linger_artifacts/'+'a'.repeat(64)+'/x')),null);
      const bounds=await page.$eval('dialog',n=>{const r=n.getBoundingClientRect();return {left:r.left,right:r.right,width:innerWidth};}); assert.ok(bounds.left>=0&&bounds.right<=bounds.width+1);
      assert.deepEqual(errors,[]); await page.keyboard.press('Escape');
      fs.mkdirSync(path.join(root,'.linger-recon'),{recursive:true}); await page.screenshot({path:path.join(root,'.linger-recon/artifacts-'+mode+'.png'),fullPage:true});
      await page.close();
    }
    console.log(JSON.stringify({ok:true,sharedComponentMount:true,productionRenderers:2,previewCases:cases,nativeReveal:true,revealFailureRetry:true,phoneDownload:true,markdownPreview:true,directPreview:true,modeToolbarAbsent:true,csvTsvTables:true,jsonPrecisionPreserved:true,multiSheet:true,htmlSandbox:true,realAudioVideoDecoded:true,missingFiles:true,mobileLayout:true}));
  } finally {await browser.close();server.close();}
})().catch(e=>{console.error(e);server.close();process.exitCode=1;});
