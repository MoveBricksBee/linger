// Read-only native IPC verification against exact local rollout FileChange records.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict'),crypto=require('node:crypto');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
(async()=>{
 let browser;const deadline=Date.now()+30000;
 while(!browser&&Date.now()<deadline){
  try{browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});}
  catch{await new Promise(resolve=>setTimeout(resolve,500));}
 }
 assert.ok(browser,'Native debugging transport becomes ready');
 try{
  const page=(await browser.pages()).find(p=>/^https?:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()));
  assert.ok(page,'Native main WebView exists');
  const assets=[];
  for(const asset of ['AppShell-BD2qs8dX.js','linger-chatgpt-mirror.js']){
   const shipped=await page.evaluate(async asset=>(await fetch('/assets/'+asset,{cache:'no-store'})).text(),asset);
   const local=fs.readFileSync(path.join(__dirname,'../frontend/assets',asset),'utf8');
   const hash=s=>crypto.createHash('sha256').update(s).digest('hex');
   assets.push({asset,hash:hash(shipped),matchesWorkspace:hash(shipped)===hash(local)});
   if(asset.startsWith('AppShell')){
    // Other chats may be editing this shared compiled bundle. Require exact
    // equality of every changed region even when an unrelated region differs.
    const region=(source,start,end)=>{const at=source.indexOf(start);assert.ok(at>=0,start);const to=source.indexOf(end,at+start.length);assert.ok(to>at,end);return source.slice(at,to);};
    for(const name of ['lingerMirrorEnsureFileBody','lingerMirrorOpenFile','lingerMirrorHoverKind','lingerMirrorHoverPaint','lingerMirrorFileRender','lingerChatgptMirrorRender'])
      assert.equal(region(shipped,'function '+name+'(','\nfunction '),region(local,'function '+name+'(','\nfunction '),'Native '+name+' matches source');
    assert.equal(region(shipped,'var wp =','\nfunction Tp('),region(local,'var wp =','\nfunction Tp('),'Native file drawer matches source');
   }else assert.equal(hash(shipped),hash(local),'Embedded '+asset+' matches source');
  }
  const sessions=JSON.parse(fs.readFileSync(path.join(process.env.APPDATA,'com.linger.app/sessions.json'),'utf8')).sessions;
  const root=process.env.CODEX_HOME||path.join(process.env.USERPROFILE,'.codex');
  const sources=['sessions','archived_sessions'].flatMap(folder=>{
   const base=path.join(root,folder);return fs.existsSync(base)?fs.readdirSync(base,{recursive:true}).filter(f=>f.endsWith('.jsonl')).map(f=>path.join(base,f)):[];
  });
  const results=[];
  for(const session of sessions.filter(s=>s.id.startsWith('chatgpt-')).reverse()){
   const thread=session.chatgptThreadId||session.extra?.chatgptThreadId;
   const source=thread&&sources.find(f=>f.endsWith(thread+'.jsonl'));if(!source)continue;
   const edits=new Map();let cwd='';
   for(const line of fs.readFileSync(source,'utf8').split('\n')){
    let r;try{r=JSON.parse(line);}catch{continue;}
    if(['session_meta','turn_context'].includes(r.type)&&r.payload.cwd)cwd=r.payload.cwd;
    const item=r.type==='event_msg'&&r.payload?.item;
    if(item?.type==='FileChange')edits.set('codex-item-'+item.id,{item,cwd});
   }
   if(!edits.size)continue;
   const feed=await page.evaluate(id=>window.__TAURI_INTERNALS__.invoke('mirror_archive',{composerId:id,kind:'native',since:0}),session.id);
   let files=0;
   for(const step of feed.steps.filter(s=>s.facet?.activity==='file').slice(-6)){
    const source=edits.get(step.bubbleId);assert.ok(source,'File activity has a source record');
    assert.equal(step.facet.files.length,Object.keys(source.item.changes).length);
    const projected=await page.evaluate(step=>window.lingerChatgptMirror.fileSteps(step),step);
    assert.equal(projected.length,step.facet.files.length);
    for(const file of step.facet.files){
     const change=source.item.changes[file.changePath];assert.ok(change);
     assert.equal(file.path,change.move_path||file.changePath);
     const body=await page.evaluate(p=>window.__TAURI_INTERNALS__.invoke('mirror_archive',p),{
      composerId:session.id,kind:'file',bubbleId:step.bubbleId,path:file.changePath,revision:step.revision});
     assert.equal(body.kind,'diff');assert.equal(body.truncated,false);
     let diff=change.unified_diff;
     if(typeof diff!=='string')diff=(change.content||'').split(/\r?\n/).filter((s,i,a)=>i<a.length-1||s).map(s=>(change.type==='delete'?'-':'+')+s).join('\n');
     let inHunk=false;const expected=[];
     for(const line of diff.split(/\r?\n/)){
      if(line.startsWith('@@')){inHunk=true;continue;}
      if(!inHunk&&/^(?:--- |\+\+\+ |diff --git |index )/.test(line))continue;
      if(/^[+ -]/.test(line))expected.push({t:line[0],s:line.slice(1)});
     }
     assert.deepEqual(body.lines.map(({t,s})=>({t,s})),expected,'Per-file diff exactly matches source, including Unicode and long lines');
     files++;
    }
   }
   assert.ok(files);results.push({session:session.id,files});if(results.length===2)break;
  }
  assert.ok(results.length,'At least one existing bound session contains file changes');
  console.log(JSON.stringify({ok:true,assets,results,promptsSent:0}));
 }finally{browser.disconnect();}
})().catch(e=>{console.error(e.stack);process.exitCode=1;});
