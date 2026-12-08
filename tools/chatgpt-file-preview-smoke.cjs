// Exercise the shipped renderer, real Monaco editors and Markdown hover surface.
'use strict';
const fs=require('node:fs'),path=require('node:path'),vm=require('node:vm'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const context=vm.createContext({});vm.runInContext(fs.readFileSync(path.join(__dirname,'../frontend/assets/linger-chatgpt-mirror.js'),'utf8'),context);
const step={bubbleId:'codex-item-files',kind:'tool',label:'edit_file',status:'completed',expandable:true,
  revision:'v1',createdAt:new Date().toISOString(),facet:{type:'chatgpt',activity:'file',files:[
    {path:'src/a.ts',fullPath:'C:/bound/src/a.ts',changePath:'src/a.ts',op:'edit',added:1,removed:1},
    {path:'notes.md',fullPath:'C:/bound/notes.md',changePath:'notes.md',op:'write',added:2,removed:0},
    {path:'worker.py',fullPath:'C:/bound/worker.py',changePath:'worker.py',op:'edit',added:1,removed:1},
  ]}};
const entries=context.lingerChatgptMirror.entries([step]);
assert.equal(entries.length,3);assert.ok(entries.every(e=>e.kind==='file'));
assert.equal(new Set(entries.map(e=>e.key)).size,3);
assert.deepEqual(JSON.parse(JSON.stringify(entries.map(e=>e.step.facet.sourceBubbleId))),Array(3).fill(step.bubbleId));
const fixture=fs.readFileSync(path.join(__dirname,'chatgpt-scroll-smoke.cjs'),'utf8');
const {server}=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async () =>'))+'\nreturn {server};')(require,__dirname);
(async()=>{
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  try{
    const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));
    await page.setViewport({width:1440,height:1000});
    await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
    await page.waitForSelector('.linger-ui-mirror-live');
    await page.evaluate(step=>{
      window.__fileStep=step;window.__fileVersion=1;window.__fileFault=false;window.__slowFile=false;
      const invoke=window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke=async(cmd,p)=>{
        if(cmd==='mirror_archive'&&p.kind==='native')return {cursor:window.__mirror.seq,reset:true,totalSteps:1,steps:[window.__fileStep],removed:[]};
        if(cmd==='mirror_archive'&&p.kind==='file'){
          window.__calls.push([cmd,p]);
          const version=window.__fileVersion;
          if(window.__slowFile)await new Promise(r=>setTimeout(r,500));
          if(window.__fileFault)throw Error('fixture file unavailable');
          if(p.bubbleId!=='codex-item-files')throw Error('Wrong source id');
          const lines=p.path==='notes.md'?[{t:'+',s:'# Preview title'},{t:'+',s:'Markdown **bold** 🦅'}]:
            [{t:'-',s:p.path==='worker.py'?'old_python = 1':'const old_ts = 1;'},
             {t:'+',s:p.path==='worker.py'?'new_python = '+version:'const new_ts = '+version+';'}];
          return {kind:'diff',lines,total:lines.length,partial:true,revision:'v'+version};
        }
        if(cmd==='inspect_path')return {exists:true,is_dir:false,is_image:false,size:200,name:p.path.split('/').pop(),ext:p.path.split('.').pop()};
        return invoke(cmd,p);
      };
      window.__mirror.steps=[step];window.__mirror.order=[step.bubbleId];window.__mirror.totalSteps=1;window.__emitMirror();
    },step);
    const root='.linger-ui-mirror-live--chatgpt';
    await page.waitForFunction(()=>document.querySelectorAll('.linger-ui-mirror-live--chatgpt .linger-ui-mirror__filecard').length===3);
    const card=async name=>(await page.$$(root+' .linger-ui-mirror__filecard'))[(await page.$$eval(root+' .linger-ui-mirror__filecard-path',els=>els.map(e=>e.textContent))).indexOf(name)];
    const hoverFile=async name=>{
      await page.mouse.move(250,50);
      await page.keyboard.press('Escape');
      const anchor=await (await card(name)).$('.linger-ui-mirror__filecard-path');
      await anchor.scrollIntoView();
      await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
      await anchor.hover();
    };
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-live--chatgpt')?.textContent.replace(/\u00a0/g,' ').includes('const new_ts = 1;'));
    await hoverFile('src/a.ts');
    await page.waitForSelector('.linger-ui-mirror-hover.is-on .linger-ui-mirror__diffview').catch(async error=>{
      console.error(JSON.stringify({pageErrors:errors,hover:await page.$eval('.linger-ui-mirror-hover',el=>el.textContent).catch(()=>null)}));throw error;
    });
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-hover')?.textContent.replace(/\u00a0/g,' ').includes('const new_ts = 1;'));
    assert.ok(await page.$('.linger-ui-mirror-hover .linger-ui-mirror__difftext .hljs-keyword'));
    assert.ok(!(await page.$eval('.linger-ui-mirror-hover',el=>el.textContent)).includes('new_python'));
    fs.mkdirSync(path.join(__dirname,'../.linger-recon'),{recursive:true});
    await page.screenshot({path:path.join(__dirname,'../.linger-recon/chatgpt-file-hover-typescript.png')});
    await hoverFile('notes.md');
    await page.waitForSelector('.linger-ui-mirror-hover.is-on.linger-ui-mirror-hover--plan h1',{timeout:5000}).catch(async e=>{
      console.log(await page.$eval('.linger-ui-mirror-hover',el=>({class:el.className,text:el.textContent,html:el.innerHTML.slice(-1500)})));
      console.log(await page.evaluate(()=>window.__calls.filter(([c])=>c==='mirror_archive').slice(-5)));
      await page.screenshot({path:path.join(__dirname,'../.linger-recon/chatgpt-file-hover-failure.png')});throw e;
    });
    assert.equal(await page.$eval('.linger-ui-mirror-hover h1',el=>el.textContent),'Preview title');
    assert.equal(await page.$eval('.linger-ui-mirror-hover strong',el=>el.textContent),'bold');
    await page.screenshot({path:path.join(__dirname,'../.linger-recon/chatgpt-file-hover-markdown.png')});
    await hoverFile('worker.py');
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-hover.is-on')?.textContent.replace(/\u00a0/g,' ').includes('new_python = 1'));
    assert.ok(await page.$('.linger-ui-mirror-hover .linger-ui-mirror__difftext .hljs-number'));
    assert.match(await page.$eval('.linger-ui-mirror-hover .linger-ui-mirror-hover__meta',el=>el.textContent),/python|py/i);
    // An old request finishing after a new native revision must not win the cache.
    await page.evaluate(()=>{window.__slowFile=true;window.__fileVersion=2;window.__fileStep.revision='v2';window.__emitMirror();});
    await page.waitForFunction(()=>window.__calls.some(([c,p])=>c==='mirror_archive'&&p.kind==='file'&&p.revision==='v2'));
    await page.evaluate(()=>{window.__fileVersion=3;window.__fileStep.revision='v3';window.__emitMirror();});
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-hover.is-on')?.textContent.replace(/\u00a0/g,' ').includes('new_python = 3'));
    assert.ok(!(await page.$eval('.linger-ui-mirror-hover',el=>el.textContent)).includes('new_python = 2'));
    // Read failures are visible, and the file action retries the same revision.
    await page.evaluate(()=>{window.__slowFile=false;window.__fileFault=true;window.__fileStep.revision='v4';window.__emitMirror();});
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-hover.is-on')?.textContent.includes('fixture file unavailable'));
    await page.evaluate(()=>{window.__fileFault=false;window.__fileVersion=4;});
    await (await card('worker.py')).$eval('.linger-ui-mirror__file-open',el=>el.click());
    await page.waitForFunction(()=>document.querySelector('.linger-ui-mirror-hover.is-on')?.textContent.replace(/\u00a0/g,' ').includes('new_python = 4'));
    await page.keyboard.press('Escape');
    await (await card('src/a.ts')).$eval('.linger-ui-mirror__filecard-path',el=>el.click());
    await page.waitForSelector('.file-viewer-drawer .monaco-diff-editor');
    await page.waitForFunction(()=>document.querySelector('.file-viewer-drawer')?.textContent.replace(/\u00a0/g,' ').includes('const new_ts = 4;'),{timeout:5000}).catch(async e=>{
      console.log(await page.$$eval('.file-viewer-drawer',els=>els.map(el=>({text:el.textContent,class:el.className,rect:el.getBoundingClientRect().toJSON()}))));
      console.log(await page.$$eval('.file-viewer-drawer [class]',els=>els.slice(0,20).map(el=>({class:el.className,attrs:el.getAttributeNames(),rect:el.getBoundingClientRect().toJSON()}))));
      console.log(await page.evaluate(()=>window.__calls.filter(([c,p])=>c==='mirror_archive'&&p.kind==='file').slice(-4)));
      await page.screenshot({path:path.join(__dirname,'../.linger-recon/chatgpt-file-drawer-failure.png')});throw e;
    });
    assert.ok(await page.evaluate(()=>window.__calls.some(([c,p])=>c==='mirror_archive'&&p.kind==='file'&&p.path==='src/a.ts'&&p.bubbleId==='codex-item-files'&&!p.revision)),
      'Drawer reads the requested file through its original source id');
    assert.ok(!(await page.$eval('.file-viewer-drawer',el=>el.textContent)).includes('new_python'));
    const geometry=await page.$eval('.file-viewer-drawer .monaco-editor-host',el=>({width:el.clientWidth,height:el.clientHeight}));
    assert.ok(geometry.width>400&&geometry.height>400,'Drawer editor has usable geometry');
    await page.screenshot({path:path.join(__dirname,'../.linger-recon/chatgpt-file-drawer-typescript.png')});
    await page.$eval('.file-viewer-drawer .drawer-close-btn',el=>el.click());
    await page.waitForFunction(()=>getComputedStyle(document.querySelector('.file-viewer-drawer')).display==='none');
    await (await card('worker.py')).$eval('.linger-ui-mirror__filecard-path',el=>el.click());
    await page.waitForSelector('.file-viewer-drawer [data-mode-id="python"]');
    await page.waitForFunction(()=>document.querySelector('.file-viewer-drawer')?.textContent.replace(/\u00a0/g,' ').includes('new_python = 4'));
    assert.deepEqual(errors,[]);
    console.log('PASS: per-file keys, TypeScript/Python syntax-highlighted diff hovers, Markdown rendering, stale request isolation, visible failure/retry, correct file drawer; no page errors.');
  }finally{await browser.close();server.close();server.closeAllConnections();}
})().catch(e=>{console.error(e.stack);server.close();server.closeAllConnections();process.exitCode=1;});

