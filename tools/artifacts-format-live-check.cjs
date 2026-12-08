// Publish a small diagnostic fixture to the output cache, without chat messages.
// Exercise real Tauri IPC, authenticated mobile reads and shipped format viewers.
'use strict';
const fs=require('node:fs'),path=require('node:path'),crypto=require('node:crypto'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const root=path.join(__dirname,'..'),home=path.join(process.env.APPDATA,'com.linger.app');
const settings=JSON.parse(fs.readFileSync(path.join(home,'settings.json'),'utf8'));
const origin='http://127.0.0.1:'+settings.mobileSyncPort,token=settings.mobileSyncToken;
const content='# 按格式查看产物\n\n打开 Markdown 后直接显示**排版后的文档**。\n\n## 支持的展示\n\n| 产物格式 | 展示内容 |\n| --- | --- |\n| Markdown | 标题、列表、表格和代码块 |\n| CSV / TSV | 数据表格 |\n| JSON | 格式化内容 |\n| HTML | 网页预览 |\n\n- 按文件格式直接展示内容\n- 下载保留原始文件\n\n> PC 和手机使用相同的格式查看器。\n\n```js\nconst view = "preview";\n```\n';
const name='Markdown预览演示.md',bytes=Buffer.from(content);
const id=crypto.createHash('sha256').update(name).update(Buffer.from([0])).update(bytes).digest('hex');
const cache=path.join(home,'artifacts');fs.mkdirSync(cache,{recursive:true});
const source=path.join(root,'.linger-recon',name);fs.writeFileSync(source,bytes);
for(const [file,data] of [[id,bytes],[id+'.json',Buffer.from(JSON.stringify({name,mime:'text/markdown',size:bytes.length}))]]) {
  const target=path.join(cache,file);if(!fs.existsSync(target)) {const temporary=target+'.format-check-tmp';fs.writeFileSync(temporary,data);fs.renameSync(temporary,target);}
}
(async()=>{
  for(const ext of ['js','css']) {
    const response=await fetch(origin+'/artifacts.'+ext);assert.equal(response.status,200);
    assert.deepEqual(Buffer.from(await response.arrayBuffer()),fs.readFileSync(path.join(root,'frontend/assets/linger-artifacts.'+ext)),'Running '+ext+' matches the current viewer');
  }
  const read=await fetch(origin+'/api/artifacts/'+id+'?k='+encodeURIComponent(token));assert.equal(read.status,200);
  assert.deepEqual(Buffer.from((await read.json()).data,'base64'),bytes);
  const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  let desktop,pc;const results=[];
  const ref={id,name};
  try {
    const phone=await browser.newPage();await phone.setViewport({width:390,height:844,isMobile:true});
    await phone.goto(origin+'/#k='+encodeURIComponent(token),{waitUntil:'domcontentloaded'});
    await phone.waitForFunction(()=>window.lingerArtifacts&&window.lingerReadArtifact);
    desktop=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});
    pc=(await desktop.pages()).find(p=>/^(?:https?:\/\/tauri\.localhost|tauri:\/\/localhost)\/(?:index\.html)?$/.test(p.url()));assert.ok(pc);
    for(const [mode,page] of [['pc',pc],['phone',phone]]) {
      await page.evaluate(async ref=>{
        window.__artifactFormatPreviousFocus=document.activeElement;
        await window.lingerArtifacts.preview(ref);
        [...document.querySelectorAll('dialog.linger-artifact-dialog')].at(-1).dataset.formatLiveCheck='1';
      },ref);
      const dialog='dialog[data-format-live-check="1"]';
      await page.waitForSelector(dialog+' .linger-artifact-markdown h1');
      assert.equal(await page.$eval(dialog+' h1',n=>n.textContent),'按格式查看产物');
      assert.equal(await page.$$eval(dialog+' .linger-artifact-markdown td',ns=>ns.length),8);
      const screenshot=path.join(root,'.linger-recon/artifacts-format-live-'+mode+'.png');await page.screenshot({path:screenshot});
      assert.equal(await page.$$eval(dialog+' .linger-artifact-preview-modes,'+dialog+' [role=tablist],'+dialog+' .linger-artifact-source',ns=>ns.length),0);
      assert.equal(await page.$eval(dialog+' .linger-artifact-rendered',n=>n.hidden),false);
      assert.equal(await page.$eval(dialog+' .linger-artifact-head button',n=>n.disabled),false);
      await page.$eval(dialog,n=>n.close());
      await page.evaluate(()=>{window.__artifactFormatPreviousFocus?.focus();delete window.__artifactFormatPreviousFocus;});
      await page.evaluate(ref=>{
        const box=document.createElement('div');box.id='artifact-inline-live';
        box.style.cssText='position:fixed;left:12px;bottom:20px;z-index:2147483647;max-width:calc(100vw - 24px);padding:16px;background:#202442;color:#e6ebf5;border-radius:10px;box-sizing:border-box;font:14px/24px system-ui';
        const line=document.createElement('p');line.style.margin='0';
        const link=document.createElement('a');link.href='/__linger_artifacts/'+ref.id+'/'+encodeURIComponent(ref.name);link.textContent='售后知识库文档';
        line.append('完整说明见：',link,'。');box.append(line);document.body.append(box);
      },ref);
      try {
        await page.waitForSelector('#artifact-inline-live .linger-artifact-link');
        const inline=await page.$eval('#artifact-inline-live a',a=>{const s=getComputedStyle(a),reference=a.parentElement.cloneNode(false);reference.textContent='普通正文';a.parentElement.after(reference);const baseline=reference.getBoundingClientRect().height;reference.remove();return {height:a.getBoundingClientRect().height,lineHeight:a.parentElement.getBoundingClientRect().height,baseline,border:s.borderTopWidth,padding:s.paddingTop,margin:s.marginTop};});
        assert.equal(inline.border,'0px');assert.equal(inline.padding,'0px');assert.equal(inline.margin,'0px');assert.ok(inline.height<=inline.baseline+1&&inline.lineHeight<=inline.baseline+1,JSON.stringify(inline));
        const inlineScreenshot=path.join(root,'.linger-recon/artifacts-inline-live-'+mode+'.png');await(await page.$('#artifact-inline-live')).screenshot({path:inlineScreenshot});
        results.push({mode,directPreview:true,modeToolbarAbsent:true,screenshot,inline,inlineScreenshot});
      } finally {await page.$eval('#artifact-inline-live',n=>n.remove());}
    }
    const result={ok:true,source,cacheId:id,results};fs.writeFileSync(path.join(root,'.linger-recon/artifacts-format-live-result.json'),JSON.stringify(result,null,2));console.log(JSON.stringify(result));
  } finally {
    if(pc)await pc.$$eval('dialog[data-format-live-check="1"]',ns=>ns.forEach(n=>n.close())).catch(()=>{});
    if(desktop)desktop.disconnect();await browser.close();
  }
})().catch(error=>{console.error(String(error.message).replaceAll(token,'<redacted>'));process.exitCode=1;});
