// Exercise the shipped desktop composer in a real browser, without live chats.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(process.env.TEMP || require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = process.env.LINGER_FRONTEND_ROOT || path.resolve(__dirname, '../frontend');
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
const mac = process.argv.includes('--mac') || process.platform === 'darwin';
const platformLabel = mac ? 'Mac keyboard fixture' : 'Windows';
if(mac)responses.get_state.settings.sendShortcut='ctrl_enter';
const sessions = ['input-a', 'input-b'].map(id => ({id, platform: 'chatgpt', title: id,
  workspace: 'C:/input-test', workspace_source: 'authoritative', messages: []}));
sessions[0].messages = Array.from({length: 80}, (_, i) => ({id: 'history-' + i,
  role: i % 2 ? 'assistant' : 'user', ts: Date.now() - (80 - i) * 1000,
  body: ('History ' + i + ': **bold**, `code`, and ordinary text.\n\n').repeat(12)}));
responses.get_state.sessions = sessions;
responses.get_state.activeSessionId = 'input-a';
responses.get_state.bridgeConnected = true;
responses.get_state.waitSnapshot.sessionRuntimeStatuses = {'input-a': {status: 'waitingUser'}, 'input-b': {status: 'waitingUser'}};
responses.cursor_list_skills = [{name: 'demo', description: 'Input regression fixture'}];
const stub = `
localStorage.clear(); localStorage.setItem('linger:client-engine', 'chatgpt');
window.__responses=${JSON.stringify(responses)};
window.__calls=[]; window.__inputStats={serialize:0,markdown:0,historyRows:0};
const listeners=new Map(); let counter=1;
window.__emitState=()=>{for(const [id,row] of listeners)if(row.event==='linger:state')
  window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__TAURI_INTERNALS__={
 invoke:async(cmd,args)=>{
  window.__calls.push([cmd,args]);
  if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,args);return id;}
  if(cmd==='plugin:event|unlisten'){listeners.delete(args.eventId);return null;}
  if(cmd==='set_active_session'){window.__responses.get_state.activeSessionId=args.id;window.__emitState();return null;}
  if(/^submit_reply/.test(cmd))return window.__acceptInput === true;
  return structuredClone(window.__responses[cmd]??null);
 },
 transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id;},
 metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},
 plugins:{path:{sep:'\\\\',delimiter:';'}}
};`;
const server = http.createServer((req,res) => {
  const pathname = new URL(req.url, 'http://localhost').pathname;
  if(pathname==='/fixture.js'){res.setHeader('content-type','text/javascript');return res.end(stub);}
  const file=path.resolve(root, pathname==='/'?'index.html':pathname.slice(1));
  if(!file.startsWith(root+path.sep)||!fs.existsSync(file)){res.statusCode=404;return res.end();}
  res.setHeader('content-type',file.endsWith('.js')?'text/javascript; charset=utf-8':file.endsWith('.css')?'text/css':file.endsWith('.html')?'text/html':'application/octet-stream');
  let content=fs.readFileSync(file);
  if(pathname==='/assets/AppShell-BD2qs8dX.js'&&process.env.LINGER_INPUT_APP_SHELL)content=fs.readFileSync(process.env.LINGER_INPUT_APP_SHELL);
  if(pathname==='/')content=content.toString().replace('<head>','<head><script src="/fixture.js"></script>');
  if(pathname==='/assets/AppShell-BD2qs8dX.js')content=content.toString()
    .replace(/function sf\([^)]*\) \{/, '$& window.__inputStats.serialize++; window.__serializeDraft=sf;')
    .replace('(_0x47ccb2, _0x47cidx) => {', '$& window.__inputStats.historyRows++;')
    .replace('function dl(_0x2b6c45) {','function dl(_0x2b6c45) { window.__inputStats.markdown++;');
  res.end(content);
});
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
(async()=>{
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 const browser=await puppeteer.launch({executablePath:process.env.CHROME_PATH || (process.platform==='darwin'?'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome':'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'),
   headless:true,windowsHide:true,args:['--no-first-run','--disable-gpu']});
 try{
  const page=await browser.newPage(), errors=[];
  page.on('pageerror',error=>errors.push(error.message));
  await page.setUserAgent(mac ? 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_7) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36'
    : 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36');
  await page.setViewport({width:1280,height:820});
  await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
  const selector='.linger-ui-composer__editable';
  await page.waitForSelector(selector);
  if(process.argv.includes('--workflow-repair-draft')){
   await page.waitForFunction(()=>typeof window.lingerOpenWorkflowRepairDraft==='function');
   await page.focus(selector);
   await page.keyboard.type('Existing draft in A');
   const finding={severity:'P1',file:'src/lib.rs',line:42,
     description:'Keep the draft attached to its original session.',impact:'A draft can leak into another chat.',suggestion:'Restore by session id.'};
   const draft={text:'请修复第 4 次评审的问题。',review:{id:'review-4',title:'第 4 次评审 · 1 项问题',
     priorities:'1 个 P1',findings:[finding],summary:'请先核对会话。',background:'开发分支 fixture',
     body:'开发分支 fixture\n\n第 4 次评审\n\nP1 src/lib.rs:42\n'+finding.description+'\n'+finding.impact+'\n'+finding.suggestion}};
   const prepare=id=>page.evaluate((id,draft)=>lingerOpenWorkflowRepairDraft(id,draft),id,draft);
   const checklist='.wf-repair-context';
   assert.equal(await prepare('input-b'),'opened');
   await page.waitForFunction((selector,text)=>__responses.get_state.activeSessionId==='input-b'
     && document.querySelector(selector)?.innerText===text,{},selector,draft.text);
   await page.waitForSelector(checklist,{visible:true});
   assert.equal(await page.$eval(checklist+' > details',el=>el.open),false);
   await page.click(checklist+' > details > summary');
   await page.waitForSelector(checklist+' .wf-review-finding > summary',{visible:true});
   await page.click(checklist+' .wf-review-finding > summary');
   await page.waitForFunction(text=>document.querySelector('.wf-repair-context .wf-review-facts')?.textContent.includes(text),{},finding.suggestion);
   await page.focus(selector);
   await page.keyboard.press('End');
   await page.keyboard.sendCharacter(' 先核对回执。');
   const edited=draft.text+' 先核对回执。';
   assert.equal(await prepare('input-a'),'existing_draft');
   await page.evaluate(()=>lingerOpenListSession('input-a'));
   await page.waitForFunction(selector=>document.querySelector(selector)?.innerText==='Existing draft in A',{},selector);
   await page.waitForSelector(checklist,{hidden:true});
   assert.equal(await prepare('input-b'),'opened','reopening the same review preserves the edited instruction');
   await page.waitForFunction((selector,text)=>document.querySelector(selector)?.innerText===text,{},selector,edited);
   await page.waitForSelector(checklist,{visible:true});
   assert.equal(await page.evaluate(()=>__calls.some(([command])=>/^submit_reply/.test(command))),false);
   await page.evaluate(()=>window.__acceptInput=true);
   await page.click('.linger-ui-composer__send-inline');
   await page.waitForFunction(()=>__calls.some(([command])=>/^submit_reply/.test(command)));
   const sends=await page.evaluate(()=>__calls.filter(([command])=>/^submit_reply/.test(command)));
   assert.equal(sends.length,1);
   assert.equal(sends[0][1].sessionId,'input-b');
   assert.equal(sends[0][1].text,edited+'\n\n'+draft.review.body);
   await page.waitForSelector(checklist,{hidden:true});
   await require('./workflow-chat-repair-smoke.cjs')(page, {
     sessionId:'input-b',reviewSessionId:'input-a',editor:selector,send:'.linger-ui-composer__send-inline',finding,
     ordinaryCount:()=>page.evaluate(()=>__calls.filter(([command])=>/^submit_reply/.test(command)).length),
     publishRuns:rows=>page.evaluate(rows=>{__responses.get_state.sessionWorkflowRuns=rows;__emitState();},rows),
   });
   assert.deepEqual(errors,[]);
   console.log('Desktop repair chat passed: legacy drafts, automatic review, clarification and inline results.');
   return;
  }
  await page.focus(selector);
  const mountedHistoryRows=await page.evaluate(()=>window.__inputStats.historyRows);
  await page.evaluate(()=>{window.__inputStats={serialize:0,markdown:0,historyRows:0};});
  const timings=[];
  for(const key of 'desktop typing probe'){
   const started=performance.now();
   await page.keyboard.type(key);
   await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>resolve())));
   timings.push(Math.round(performance.now()-started));
  }
  await pause(150);
  const stats=await page.evaluate(()=>window.__inputStats);
  console.log(JSON.stringify({typing:{keys:timings.length,maxMs:Math.max(...timings),meanMs:Math.round(timings.reduce((a,b)=>a+b)/timings.length),...stats}}));
  if(process.argv.includes('--measure'))return;
  assert.ok(stats.serialize>0,'The probe observed the active draft serializer');
  assert.ok(stats.serialize<=timings.length+2,'Each keystroke serializes the editor at most once');
  assert.ok(mountedHistoryRows>0,'The probe observed the mounted history row loop');
  const historyEdit=await page.$eval(selector,async editor=>{
    const stats=window.__inputStats;
    await Promise.resolve();
    const start=stats.historyRows;
    await Promise.resolve();
    const stable=stats.historyRows;
    document.execCommand('insertText',false,'!');
    // Drain Vue's queued render, without allowing unrelated interval callbacks to run.
    await Promise.resolve();
    await Promise.resolve();
    return {edited:editor.textContent.endsWith('!'),idle:stable-start,edit:stats.historyRows-stable};
  });
  assert.ok(historyEdit.edited);
  assert.equal(historyEdit.edit,historyEdit.idle,'Editing a draft must not revisit every visible history row');
  const multiline=await page.$eval(selector,editor=>{
    const lines=Array.from({length:500},(_,i)=>'第 '+i+' 行。 An ordinary line of pasted source text.');
    const text=lines.join('\n');
    const selection=getSelection();
    const range=document.createRange();
    range.selectNodeContents(editor);
    selection.removeAllRanges();
    selection.addRange(range);
    const data=new DataTransfer();
    data.setData('text/plain',text);
    const paste=new ClipboardEvent('paste',{bubbles:true,cancelable:true,clipboardData:data});
    editor.dispatchEvent(paste);
    document.execCommand('insertText',false,'!');

    // A newline check on the entire accumulated draft forces V8 to flatten
    // longer and longer strings. Count operand lengths instead of wall time.
    const original=String.prototype.endsWith;
    let checkedChars=0, draft;
    try {
      String.prototype.endsWith=function(suffix,...args){
        if(suffix==='\n')checkedChars+=this.length;
        return original.call(this,suffix,...args);
      };
      draft=window.__serializeDraft(editor,false);
    } finally { String.prototype.endsWith=original; }
    const rich=document.createElement('div');
    rich.innerHTML='one\u200b<div><b>two</b><br><span class="linger-ui-inline-skill-chip" data-name="demo">label</span></div>'
      +'<p><span class="linger-ui-inline-file-chip" data-name="lib" data-path="/src/lib" data-isdir="1">label</span>end</p>';
    return {handled:paste.defaultPrevented,exact:draft===text+'!',blocks:editor.querySelectorAll('div,p,br').length,
      checkedChars,length:draft.length,plain:window.__serializeDraft(rich,false),refs:window.__serializeDraft(rich,true)};
  });
  assert.ok(multiline.handled && multiline.exact && multiline.blocks>400,'The multiline paste is consumed once and remains editable');
  assert.ok(multiline.checkedChars<=multiline.length*2,'Newline checks are bounded by the total draft length');
  assert.equal(multiline.plain,'one\ntwo\n/demo\nend');
  assert.equal(multiline.refs,'one\ntwo\n/demo\n@[lib/](file:///src/lib)end');
  console.log('PASS: draft edits skip history rows; multiline paste, inline chips and linear newline checks.');
  // Real composition DOM events plus native editor mutation; no OS IME required.
  const ime=await page.$eval(selector, async editor=>{
   window.__inputStats.serialize=0;
   editor.dispatchEvent(new CompositionEvent('compositionstart',{bubbles:true,data:''}));
   editor.textContent='中文组字';
   editor.dispatchEvent(new InputEvent('input',{bubbles:true,isComposing:true,inputType:'insertCompositionText',data:'中文组字'}));
   const keys=['Enter','ArrowDown','ArrowUp','Backspace','Delete'];
   const intercepted=[];
   for(const key of keys)for(const flags of [{isComposing:true,keyCode:13},{isComposing:false,keyCode:229},{isComposing:false,keyCode:13}]){
    const event=new KeyboardEvent('keydown',{key,...flags,bubbles:true,cancelable:true});
    editor.dispatchEvent(event);if(event.defaultPrevented)intercepted.push({key,...flags});
   }
   await new Promise(resolve=>setTimeout(resolve,80));
   const during=editor.textContent;
   const compositionSerializations=window.__inputStats.serialize;
   editor.dispatchEvent(new CompositionEvent('compositionend',{bubbles:true,data:'中文组字'}));
   editor.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertText',data:'中文组字'}));
   return {intercepted,during,compositionSerializations,after:editor.textContent};
  });
  assert.deepEqual(ime.intercepted,[],'Windows IME keys belong to the input method');
  assert.equal(ime.during,'中文组字','Composition text must survive reactive updates');
  assert.equal(ime.after,'中文组字');
  assert.equal(ime.compositionSerializations,0,'Uncommitted IME text stays in the DOM');
  assert.equal(await page.evaluate(()=>__calls.filter(([cmd])=>/^submit_reply/.test(cmd)).length),0,'IME Enter must not send');
  console.log('PASS: IME Enter/navigation, stable composition text, no interim serialization or accidental send.');
  await pause(100);
  const selectSession=id=>page.$eval('.linger-ui-sidebar__item[data-session-id="'+id+'"]',node=>node.click());
  await selectSession('input-b');
  await pause(100);
  await page.waitForFunction(selector=>document.querySelector(selector).textContent==='',{},selector);
  await selectSession('input-a');
  await page.waitForFunction(selector=>document.querySelector(selector).textContent==='中文组字',{},selector);
  // Immediate session switches must snapshot the latest DOM before any deferred work.
  await page.$eval(selector,editor=>{
   editor.textContent='rapid switch 草稿';
   editor.dispatchEvent(new InputEvent('input',{bubbles:true,inputType:'insertText',data:'草稿'}));
   document.querySelector('.linger-ui-sidebar__item[data-session-id="input-b"]').click();
  });
  await pause(100);
  await selectSession('input-a');
  await page.waitForFunction(selector=>document.querySelector(selector).textContent==='rapid switch 草稿',{},selector);
  // A state-driven switch reuses the contenteditable without a pointer click to move focus.
  await selectSession('input-b');
  await page.waitForFunction(selector=>document.querySelector(selector).textContent==='',{},selector);
  await page.focus(selector);
  await page.keyboard.type('B: ');
  const cdp=await page.createCDPSession();
  try {
    await cdp.send('Input.imeSetComposition',{text:'pinyin',selectionStart:6,selectionEnd:6});
    const outgoing=await page.$eval(selector,editor=>editor.textContent);
    assert.ok(outgoing.endsWith('pinyin'),'Native composition is present before switching');
    await selectSession('input-a');
    await page.waitForFunction(selector=>document.querySelector(selector).textContent==='rapid switch 草稿',{},selector);
    await cdp.send('Input.insertText',{text:'拼音'});
    assert.equal(await page.$eval(selector,editor=>editor.textContent),'rapid switch 草稿',
      'A late IME commit from B must not edit A');
    await selectSession('input-b');
    await page.waitForFunction((selector,draft)=>document.querySelector(selector).textContent===draft,{},selector,outgoing);
    await page.focus(selector);
    await page.keyboard.press('End');
    await page.keyboard.type('!');
    assert.equal(await page.$eval(selector,editor=>editor.textContent),outgoing+'!',
      'The outgoing draft stays editable after explicit focus');
    await selectSession('input-a');
    await page.waitForFunction(selector=>document.querySelector(selector).textContent==='rapid switch 草稿',{},selector);
  } finally { await cdp.detach(); }
  assert.deepEqual(errors,[],'No uncaught frontend errors');
  if(mac){
    await page.evaluate(()=>window.__acceptInput=true);
    await page.focus(selector);await page.keyboard.down('Meta');await page.keyboard.press('Enter');await page.keyboard.up('Meta');
    await page.waitForFunction(()=>__calls.some(([cmd])=>/^submit_reply/.test(cmd)));
    const sends=await page.evaluate(()=>__calls.filter(([cmd])=>/^submit_reply/.test(cmd)));
    assert.equal(sends.length,1,'Command+Enter dispatches one exact intent');
    assert.equal(sends[0][1].text,'rapid switch 草稿');
    assert.equal(sends[0][1].sessionId,'input-a');
  }
  console.log('PASS: '+platformLabel+' IME keys, composition text, per-session drafts and immediate session switches'+(mac?', Command+Enter':'')+'.');
 }finally{await browser.close();await new Promise(resolve=>server.close(resolve));}
})().catch(error=>{console.error(error);process.exitCode=1;server.close();});
