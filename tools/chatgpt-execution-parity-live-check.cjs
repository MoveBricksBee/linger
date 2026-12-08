// Read-only: exact bound rollout -> native IPC -> shipped presentation helper.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict'),crypto=require('node:crypto');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const data=path.join(process.env.APPDATA,'com.linger.app');
const sessions=JSON.parse(fs.readFileSync(path.join(data,'sessions.json'),'utf8')).sessions;
const root=process.env.CODEX_HOME||path.join(process.env.USERPROFILE,'.codex');
// Portable file links intentionally differ from the native local destination.
// Verify the cached bytes and provenance before comparing the visible source.
function nativeDestinations(text){
 return text.replace(/\/__linger_artifacts\/([a-f0-9]{64})\/([^\s)<>]+)/g,(url,id,name)=>{
  const folder=path.join(data,'artifacts'),source=path.join(folder,id+'.source.json');
  if(!fs.existsSync(source))return url;
  const bytes=fs.readFileSync(path.join(folder,id)),meta=JSON.parse(fs.readFileSync(path.join(folder,id+'.json'),'utf8'));
  assert.equal(crypto.createHash('sha256').update(meta.name).update(Buffer.from([0])).update(bytes).digest('hex'),id,'Portable artifact has the declared content hash');
  assert.equal(decodeURIComponent(name),meta.name);
  return JSON.parse(fs.readFileSync(source,'utf8')).replace(/^\\\\\?\\/,'').replace(/\\/g,'/');
 }).replace(/!\[([^\]]*)\]\(((?:[A-Za-z]:[\\/]|file:\/\/\/)[^)]*)\)/g,'[$1]($2)');
}
function source(id){
 const session=sessions.find(s=>s.id===id),thread=session?.chatgptThreadId||session?.extra?.chatgptThreadId;
 assert.ok(thread,'Session has an exact backend thread binding');
 const files=['sessions','archived_sessions'].flatMap(folder=>{
  const base=path.join(root,folder);return fs.existsSync(base)?fs.readdirSync(base,{recursive:true}).filter(file=>file.endsWith(thread+'.jsonl')).map(file=>path.join(base,file)):[];
 });
 assert.equal(files.length,1);const rows=new Map();
 for(const line of fs.readFileSync(files[0],'utf8').split('\n')){
  let record;try{record=JSON.parse(line)}catch{continue}
  const item=record.type==='event_msg'&&record.payload?.item;if(!item?.id)continue;
  if(item.type==='AgentMessage')rows.set('codex-item-'+item.id,{kind:'text',text:(item.content||[]).filter(b=>['Text','text','output_text'].includes(b.type)).map(b=>b.text).join('\n').trim()});
  if(item.type==='CommandExecution'){
   let command=typeof item.command==='string'?item.command:(item.command||[]).join(' ');
   const rawCommand=command;
   if(Array.isArray(item.command)){const flag=item.command.findIndex(p=>['-Command','-command','-c','-lc'].includes(p));if(flag>=0)command=item.command[flag+1]||command;}
   rows.set('codex-item-'+item.id,{kind:'command',text:command,rawCommand,output:Array.from(item.aggregated_output||'').slice(0,32000).join(''),
     fullBody:rawCommand+'\n\n'+(item.aggregated_output||'')+(Number.isInteger(item.exit_code)?'\n\n退出码：'+item.exit_code:'')});
  }
 }
 return rows;
}
(async()=>{
 const ids=process.argv.slice(2);assert.ok(ids.length,'Pass existing ChatGPT session IDs');
 let browser;
 const deadline=Date.now()+30000;
 while(!browser&&Date.now()<deadline){
  try{browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});}
  catch{await new Promise(resolve=>setTimeout(resolve,500));}
 }
 assert.ok(browser,'Native desktop debug transport becomes ready');
 try{
  let page;const pageDeadline=Date.now()+20000;
  while(!page&&Date.now()<pageDeadline){page=(await browser.pages()).find(p=>/^https?:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()));if(!page)await new Promise(resolve=>setTimeout(resolve,250));}
  assert.ok(page,'Native main page becomes ready');
  await page.waitForFunction(()=>!!window.lingerChatgptMirror,{timeout:20000});
  for(const asset of ['linger-chatgpt-mirror.js','AppShell-BD2qs8dX.js','linger-panel.css']){
   const shipped=await page.evaluate(async asset=>{const response=await fetch('/assets/'+asset);if(!response.ok)throw Error('Missing native asset');return response.text();},asset);
   const local=fs.readFileSync(path.join(__dirname,'../frontend/assets',asset),'utf8');
   assert.equal(crypto.createHash('sha256').update(shipped).digest('hex'),crypto.createHash('sha256').update(local).digest('hex'),'Bundled '+asset+' matches the checked source');
  }
  const results=[];
  for(const id of ids){
   const expected=source(id),payload={composerId:id,feed:'execution-parity-proof'};
   try{
    await page.evaluate(payload=>window.__TAURI_INTERNALS__.invoke('mirror_subscribe',payload),payload);
    await page.waitForFunction(async payload=>{
     const snapshot=await window.__TAURI_INTERNALS__.invoke('mirror_get',payload);
     return snapshot.steps?.some(step=>step.facet?.type==='chatgpt');
    },{timeout:30000},payload);
    const result=await page.evaluate(async payload=>{
     const snapshot=await window.__TAURI_INTERNALS__.invoke('mirror_get',payload);
     return {snapshot,entries:window.lingerChatgptMirror.entries(snapshot.steps)};
    },payload);
    const nativePage=await page.evaluate(payload=>window.__TAURI_INTERNALS__.invoke('mirror_archive',payload),{composerId:id,kind:'native',since:0});
    assert.equal(nativePage.warning,'','Known native source has no hidden parse/format warnings');
    for(const key of expected.keys())assert.ok(nativePage.steps.some(step=>step.bubbleId===key),'Full native feed includes every source paragraph and command');
    const complete=await page.evaluate(async ({id,snapshot})=>{
     const feed={openId:{value:id}};let deadline;
     try{return await new Promise((resolve,reject)=>{
      deadline=setTimeout(()=>reject(Error('Full native feed did not finish')),20000);
      window.lingerChatgptMirror.completeFeed(feed,snapshot,q=>window.__TAURI_INTERNALS__.invoke('mirror_archive',q),value=>{
       if(value.completeness.error)reject(Error(value.completeness.error));
       else if(!value.completeness.loading)resolve(value);
      });
     });}finally{clearTimeout(deadline);feed.openId.value='';clearTimeout(feed.chatgptComplete?.timer);}
    },{id,snapshot:result.snapshot});
    assert.equal(complete.steps.length,nativePage.steps.length,'Automatic full feed matches all native source records');
    for(const [key,row] of expected)if(row.kind==='text')assert.equal(nativeDestinations(complete.steps.find(step=>step.bubbleId===key)?.detail.trim()||''),nativeDestinations(row.text),'Automatic hydration retains the complete paragraph');
    const sourceSteps=result.snapshot.steps.filter(step=>expected.has(step.bubbleId));assert.ok(sourceSteps.length);
    // The live reader is bounded after restart; the full native feed above is
    // the authority for records outside that retained window.
    if(expected.size<=result.snapshot.steps.length&&result.snapshot.totalSteps<=result.snapshot.steps.length){
     for(const key of expected.keys())assert.ok(sourceSteps.some(step=>step.bubbleId===key),'Every native paragraph and command in this source window is present');
    }
    let paragraphs=0,commands=0;
    for(const step of sourceSteps){const row=expected.get(step.bubbleId);
     if(row.kind==='text'){assert.equal(nativeDestinations(step.detail),nativeDestinations(row.text),'Every visible paragraph character matches the desktop event');assert.equal(step.live,false);paragraphs++;}
     else{assert.equal(step.facet.activity,'command');assert.equal(step.facet.command,row.text,'Command is not shortened as a filesystem path');commands++;}
    }
    const rendered=result.entries.flatMap(entry=>entry.steps||[entry.step]);
    for(const step of rendered)assert.ok(!/^codex-call-/.test(step.bubbleId)||step._sourceId,'Bridge transport is not a second desktop activity');
    for(const step of sourceSteps)assert.ok(rendered.some(row=>row.bubbleId===step.bubbleId),'Native item remains in presentation');
    const outputSample=sourceSteps.filter(step=>expected.get(step.bubbleId).kind==='command').sort((a,b)=>expected.get(b.bubbleId).output.length-expected.get(a.bubbleId).output.length)[0];
    let expandedOutputCharacters=0;
    let fullArchiveBodyCharacters=0;
    if(outputSample){
     const body=await page.evaluate(payload=>window.__TAURI_INTERNALS__.invoke('mirror_step_body',payload),{composerId:id,bubbleId:outputSample.bubbleId});
     assert.equal(body.kind,'term');assert.equal(body.command,expected.get(outputSample.bubbleId).rawCommand);
     assert.equal(body.output,expected.get(outputSample.bubbleId).output,'Expanded command output matches the source');
     expandedOutputCharacters=Array.from(body.output).length;
     const full=await page.evaluate(async ({id,bubbleId})=>window.lingerChatgptMirror.fullBody(q=>window.__TAURI_INTERNALS__.invoke('mirror_archive',q),id,bubbleId),{id,bubbleId:outputSample.bubbleId});
     assert.equal(full.text,expected.get(outputSample.bubbleId).fullBody,'Command body continues beyond preview limits through its final character');
     fullArchiveBodyCharacters=Array.from(full.text).length;
    }
    const digest=crypto.createHash('sha256').update(JSON.stringify(sourceSteps.map(s=>[s.bubbleId,s.detail,s.facet?.command]))).digest('hex');
    results.push({session:id,paragraphs,commands,expandedOutputCharacters,fullArchiveBodyCharacters,nativeRecords:nativePage.steps.length,automaticFullFeedRecords:complete.steps.length,presentationEntries:result.entries.length,rawSteps:result.snapshot.steps.length,sha256:digest});
   }finally{await page.evaluate(payload=>window.__TAURI_INTERNALS__.invoke('mirror_unsubscribe',payload),payload);}
  }
  fs.writeFileSync(path.join(__dirname,'../.linger-recon/chatgpt-execution-parity-proof.json'),JSON.stringify({results,modelPromptsSent:0},null,2));
  console.log(JSON.stringify({ok:true,results,modelPromptsSent:0}));
 }finally{browser.disconnect();}
})().catch(error=>{console.error(error.message);process.exitCode=1;});
