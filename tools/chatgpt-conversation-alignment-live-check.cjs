// Read-only parity proof for an existing conversation. No prompts or navigation.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const profile=path.join(process.env.APPDATA,'com.linger.app');
const id=process.argv[2];assert.ok(id,'Pass an exact existing Linger session ID');
const sessions=()=>JSON.parse(fs.readFileSync(path.join(profile,'sessions.json'),'utf8')).sessions;
const session=sessions().find(s=>s.id===id);assert.ok(session?.chatgptThreadId);
const root=process.env.CODEX_HOME||path.join(process.env.USERPROFILE,'.codex');
const files=['sessions','archived_sessions'].flatMap(folder=>{
  const base=path.join(root,folder);return fs.existsSync(base)?fs.readdirSync(base,{recursive:true})
    .filter(file=>file.endsWith(session.chatgptThreadId+'.jsonl')).map(file=>path.join(base,file)):[];
});assert.equal(files.length,1);
const records=fs.readFileSync(files[0],'utf8').split('\n').flatMap(line=>{try{return [JSON.parse(line)];}catch{return [];}});
const items=records.filter(r=>r.type==='event_msg'&&r.payload?.type==='item_completed').map(r=>r.payload.item);
const users=items.filter(i=>i?.type==='UserMessage').slice(-3);
const finals=items.filter(i=>i?.type==='AgentMessage'&&i.phase==='final_answer').slice(-2);
function request(text){
  if(text.trimStart().startsWith('<in-app-browser-context source="ambient-ui-state">'))
    text=text.trimStart().split('</in-app-browser-context>')[1]?.trimStart().replace(/^## My request:\r?\n/,'')||text;
  return text.trim();
}
(async()=>{
  let browser;
  const deadline=Date.now()+30000;
  while(!browser&&Date.now()<deadline){
    try{browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});}
    catch{await new Promise(resolve=>setTimeout(resolve,500));}
  }
  assert.ok(browser,'Native desktop debug transport becomes ready');
  try {
    const page=(await browser.pages()).find(p=>/^https?:\/\/tauri.localhost\/$/.test(p.url()));assert.ok(page);
    const complete=await page.evaluate(async id=>{
      const snapshot=await window.__TAURI_INTERNALS__.invoke('mirror_get',{composerId:id});
      const feed={openId:{value:id}};let timer;
      try{return await new Promise((resolve,reject)=>{
        timer=setTimeout(()=>reject(Error('Full mirror failed to finish within 25s')),25000);
        window.lingerChatgptMirror.completeFeed(feed,snapshot,q=>window.__TAURI_INTERNALS__.invoke('mirror_archive',q),value=>{
          if(value.completeness.error)reject(Error(value.completeness.error));
          else if(!value.completeness.loading&&!feed.chatgptComplete.busy)resolve(value);
          else if(!value.completeness.loading)setTimeout(()=>{if(!feed.chatgptComplete.busy)resolve(value);},0);
        });
      });}finally{clearTimeout(timer);feed.openId.value='';clearTimeout(feed.chatgptComplete?.timer);}
    },id);
    const current=sessions().find(s=>s.id===id);
    assert.equal(sessions().filter(s=>s.chatgptThreadId===session.chatgptThreadId).length,1);
    for(const user of users){
      const hits=current.messages.filter(m=>m.chatgptUserItemId===user.id);assert.equal(hits.length,1,'One stored user bubble per native item');
      const text=request(user.content.filter(b=>['text','Text','input_text'].includes(b.type)).map(b=>b.text).join('\n'));
      assert.equal(hits[0].body.trim(),text,'User bubble excludes ambient context and retains the exact request');
    }
    for(const final of finals){
      const hits=current.messages.filter(m=>m.chatgptAssistantItemId===final.id);assert.equal(hits.length,1,'One stored final per native item');
      const step=complete.steps.find(s=>s.bubbleId==='codex-item-'+final.id);assert.ok(step);
      assert.equal(hits[0].body,step.detail,'Stored final and hydrated mirror use the same canonical text');
    }
    const settings=JSON.parse(fs.readFileSync(path.join(profile,'settings.json'),'utf8'));
    const response=await fetch('http://127.0.0.1:'+settings.mobileSyncPort+'/api/state?k='+encodeURIComponent(settings.mobileSyncToken)+'&view='+encodeURIComponent(id));
    assert.ok(response.ok);const phone=await response.json();assert.equal(phone.activeSession.id,id);
    for(const user of users)assert.ok(phone.activeSession.messages.some(m=>m.chatgptUserItemId===user.id),'Phone receives repaired user history');
    for(const final of finals)assert.ok(phone.activeSession.messages.some(m=>m.chatgptAssistantItemId===final.id
      &&m.body===complete.steps.find(s=>s.bubbleId==='codex-item-'+final.id).detail),'Phone final matches the canonical native body');
    const ui=await page.evaluate(({users,finals,current})=>{
      const messages=[...document.querySelectorAll('[data-linger-message-id]')];
      const ids=messages.map(n=>n.dataset.lingerMessageId);
      const live=[...document.querySelectorAll('.linger-ui-mirror-live')].map(n=>n.textContent).join('\n');
      return {visibleUserItems:users.filter(user=>current.messages.some(m=>m.chatgptUserItemId===user.id&&ids.includes(m.id))).length,
        duplicateFinals:finals.filter(item=>live.includes(item.content.map(b=>b.text||'').join('').trim())).length,
        loadingNotices:[...document.querySelectorAll('.linger-ui-mirror__notice')].map(n=>n.textContent)};
    },{users,finals,current:{messages:current.messages.map(m=>({id:m.id,chatgptUserItemId:m.chatgptUserItemId}))}});
    assert.equal(ui.visibleUserItems,users.length,'All sampled user turns render in the current native window');
    assert.equal(ui.duplicateFinals,0,'Previous finals are absent from the current live mirror');
    assert.ok(!ui.loadingNotices.some(t=>/正在补齐|尚未同步|读取超时/.test(t)),'Native mirror is not stuck loading');
    const report={ok:true,sessionId:id,users:users.length,finals:finals.length,nativeSteps:complete.steps.length,
      completeness:complete.completeness,ui,promptsSent:0};
    const destination=path.join(__dirname,'../.linger-recon');fs.mkdirSync(destination,{recursive:true});
    fs.writeFileSync(path.join(destination,'conversation-alignment-live.json'),JSON.stringify(report,null,2));
    await page.screenshot({path:path.join(destination,'conversation-alignment-live.png')});
    console.log(JSON.stringify(report,null,2));
  } finally {browser.disconnect();}
})().catch(error=>{console.error(error.message.replace(/([?&#]k=)[^&#\s]+/g,'$1[redacted]'));process.exitCode=1;});
