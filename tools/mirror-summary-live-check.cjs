// Read-only proof: compare only client-published summary_text through both transports.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict'),crypto=require('node:crypto');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const data=path.join(process.env.APPDATA,'com.linger.app');
const settings=JSON.parse(fs.readFileSync(path.join(data,'settings.json'),'utf8'));
const sessions=JSON.parse(fs.readFileSync(path.join(data,'sessions.json'),'utf8')).sessions;
const root=process.env.CODEX_HOME||path.join(process.env.USERPROFILE,'.codex');
const origin='http://127.0.0.1:'+settings.mobileSyncPort;
const token=encodeURIComponent(settings.mobileSyncToken);
function sample(id){
 const s=sessions.find(s=>s.id===id),thread=s?.chatgptThreadId||s?.extra?.chatgptThreadId;assert.ok(thread);
 const files=['sessions','archived_sessions'].flatMap(d=>{const base=path.join(root,d);return fs.existsSync(base)?fs.readdirSync(base,{recursive:true}).filter(p=>p.endsWith(thread+'.jsonl')).map(p=>path.join(base,p)):[];});
 assert.equal(files.length,1);const rows=new Map();
 for(const line of fs.readFileSync(files[0],'utf8').split('\n')){
  let r;try{r=JSON.parse(line)}catch{continue}const i=r.payload?.item;if(i?.type!=='Reasoning'||!i.id)continue;
  const text=typeof i.summary_text==='string'?i.summary_text:Array.isArray(i.summary_text)?i.summary_text.filter(x=>typeof x==='string').join('\n'):'';
  rows.set(i.id,text);
 }
 const chosen=[...rows].filter(([,text])=>Array.from(text).length>200).sort((a,b)=>b[1].length-a[1].length)[0];
 assert.ok(chosen,'A published summary longer than the old cap is available');
 return {composerId:id,bubbleId:'codex-item-'+chosen[0],text:chosen[1]};
}
async function verify(transport,row,mode){
 let text='',offset=0,revision='';
 for(let n=0;n<10000;n++){
  const page=await transport({composerId:row.composerId,kind:'body',bubbleId:row.bubbleId,offset,revision});
  assert.ok(!page.error,page.error);text+=page.text;offset=page.nextOffset;revision=page.revision;if(page.done)break;
 }
 assert.equal(text,row.text,'Published summary must match every source character');
 const result={mode,session:row.composerId,characters:Array.from(text).length,sha256:crypto.createHash('sha256').update(text).digest('hex')};
 console.log(JSON.stringify(result));return result;
}
(async()=>{
 const samples=process.argv.slice(2).map(sample);assert.ok(samples.length);
 const deadline=Date.now()+90000;let browser,page;
 while(Date.now()<deadline){
  // Preserve the native WebView viewport; Puppeteer's 800x600 default leaves white margins.
  try{browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9465',defaultViewport:null});for(const p of await browser.pages())if(await p.evaluate(()=>!!window.__TAURI_INTERNALS__&&!!window.lingerMirrorArchive).catch(()=>false)){page=p;break}if(page)break;browser.disconnect();}catch{}
  await new Promise(resolve=>setTimeout(resolve,1000));
 }
 assert.ok(page,'Native PC IPC is ready');
 try{for(const row of samples)await verify(q=>page.evaluate(q=>window.__TAURI_INTERNALS__.invoke('mirror_archive',q),q),row,'pc-native');}finally{browser.disconnect();}
 for(const row of samples)await verify(async q=>{
  const r=await fetch(origin+'/api/mirror/archive?k='+token,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(q)});assert.ok(r.ok);return r.json();
 },row,'phone-api');
 console.log('Complete published summaries match source on PC and phone; no model prompts sent.');
})().catch(e=>{console.error(e.message.replace(/([?&#]k=)[^&#\s]+/g,'$1[redacted]'));process.exitCode=1;});
