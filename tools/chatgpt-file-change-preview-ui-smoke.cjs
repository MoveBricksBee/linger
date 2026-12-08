// Actual shipped desktop/phone decision UIs; private IPC/SSE, no model or native app.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),http=require('node:http');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const repo=path.resolve(__dirname,'..'),desktopRoot=path.join(repo,'frontend'),mobileRoot=path.join(repo,'src-tauri/src/mobile/web');
const output=path.join(repo,'.linger-recon/dual-transport-implementation/file-change-preview-ui-tests','run-'+Date.now());fs.mkdirSync(output,{recursive:true});
const settings=fs.readFileSync(path.join(__dirname,'settings-smoke.cjs'),'utf8');
const responses=new Function(settings.slice(settings.indexOf('const settingsJson ='),settings.indexOf('const stubJs ='))+'\nreturn responses;')();
const sid='chatgpt-file-preview-fixture',session={id:sid,platform:'chatgpt',chatgptTransport:'silent',title:'File preview fixture',workspace:'C:/fixture',messages:[],lastTs:Date.now(),messageCount:0};
Object.assign(responses.get_state,{sessions:[session],activeSessionId:sid,bridgeConnected:true,composerLive:{}});
const stub=`localStorage.clear();localStorage.setItem('linger:client-engine','chatgpt');window.__responses=${JSON.stringify(responses)};window.__calls=[];let counter=1;const listeners=new Map();
window.__emitState=()=>{for(const[id,row]of listeners)if(row.event==='linger:state')window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(__responses.get_state)})};
window.__TAURI_INTERNALS__={invoke:async(cmd,args)=>{if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,args);return id}if(cmd==='plugin:event|unlisten'){listeners.delete(args.eventId);return null}if(cmd==='linger_resolve_composer_decision'){__calls.push(structuredClone(args));return {ok:true}}return structuredClone(__responses[cmd]??null)},transformCallback:fn=>{const id=counter++;window['_cb'+id]=fn;return id},metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},plugins:{path:{sep:'\\\\',delimiter:';'}}};`;
let decision=null;const phoneCalls=[],streams=new Map();
const frame=view=>({sessions:[session],viewSessionId:view,activeSession:view?session:null,composerLive:{[sid]:{pendingDecision:decision}},bridgeConnected:true,chatgptPortUp:false,busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]},waitSnapshot:{queueLength:0,sessionQueueCounts:{},sessionFronts:{},sessionRuntimeStatuses:{[sid]:{status:'waitingUser'}}},ts:Date.now()});
const push=()=>{for(const row of streams.values())row.res.write('event: state\ndata: '+JSON.stringify(frame(row.view))+'\n\n')};
function file(res,target,inject){if(!fs.existsSync(target)||!fs.statSync(target).isFile()){res.statusCode=404;return res.end()}res.setHeader('content-type',target.endsWith('.js')?'text/javascript; charset=utf-8':target.endsWith('.css')?'text/css':target.endsWith('.html')?'text/html; charset=utf-8':'application/octet-stream');let data=fs.readFileSync(target);if(inject)data=data.toString().replace('<head>','<head><script>'+inject+'</script>');res.end(data)}
const server=http.createServer(async(req,res)=>{
 const route=new URL(req.url,'http://fixture').pathname;let raw='';for await(const part of req)raw+=part;const body=raw?JSON.parse(raw):{};const json=value=>{res.setHeader('content-type','application/json');res.end(JSON.stringify(value))};
 if(route==='/api/events'){res.writeHead(200,{'content-type':'text/event-stream'});const key=new URL(req.url,'http://fixture').searchParams.get('client');streams.set(key,{res,view:null});res.on('close',()=>streams.delete(key));push();return}
 if(route==='/api/state')return json(frame(new URL(req.url,'http://fixture').searchParams.get('view')));
 if(route==='/api/view'){const row=streams.get(new URL(req.url,'http://fixture').searchParams.get('client'));if(row)row.view=body.sessionId;return json({ok:true,frame:frame(body.sessionId)})}
 if(route==='/api/decision'){phoneCalls.push(body);decision=null;push();return json({ok:true})}
 if(route.startsWith('/api/'))return json({ok:true,models:[],commands:[],steps:[],order:[],totalSteps:0});
 if(route==='/')return file(res,path.join(desktopRoot,'index.html'),stub);
 if(route==='/phone')return file(res,path.join(mobileRoot,'index.html'));
 if(route.startsWith('/assets/'))return file(res,path.join(desktopRoot,route.slice(1)));
 if(route.startsWith('/format-assets/'))return file(res,path.join(desktopRoot,'assets',path.basename(route)));
 if(['/workflows.js','/workflows.css','/dev-teams.js','/dev-teams.css','/mirror-history.js','/artifacts.js','/artifacts.css'].includes(route))return file(res,path.join(desktopRoot,'assets','linger-'+route.slice(1)));
 const target=path.resolve(mobileRoot,route.slice(1));if(target.startsWith(mobileRoot+path.sep))return file(res,target);res.statusCode=404;res.end();
});
const revision='a'.repeat(64),nextRevision='b'.repeat(64);
const diff='--- C:/fixture/old-name.txt\n+++ C:/fixture/new-name.txt\n@@ -1,2 +1,3 @@\n-old\n+new\n+<img src=x onerror=window.__unexpected=true>\n'+Array.from({length:180},(_,i)=>'+complete-diff-line-'+i).join('\n')+'\n+END_FULL_DIFF';
const command='Path: C:/fixture/old-name.txt\nKind: update\nMove to: C:/fixture/new-name.txt\n'+diff;
const card=overrides=>({source:'chatgpt',chatgptTransport:'silent',kind:'file_change',title:'允许修改文件？',bubbleId:'file-approval:fixture:'+revision,threadId:'thread-exact',turnId:'turn-exact',itemId:'item-exact',previewComplete:true,previewError:'',previewRevision:revision,allowAccept:true,allowReject:true,command,changes:[{path:'C:/fixture/old-name.txt',kind:{type:'update',move_path:'C:/fixture/new-name.txt'},diff}],...overrides});
const checks=[];let browser,current;
async function checked(name,fn){console.log('BEGIN: '+name);await fn();checks.push({name,passed:true});console.log('PASS: '+name)}
async function main(){
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));const origin='http://127.0.0.1:'+server.address().port;
 browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,protocolTimeout:15000,args:['--no-first-run','--disable-gpu']});
 const errors=[];
 try{
  const pc=await browser.newPage();current=pc;pc.setDefaultTimeout(8000);pc.on('pageerror',e=>errors.push('pc:'+e.message));await pc.goto(origin,{waitUntil:'networkidle2'});
  const phone=await browser.newPage();phone.setDefaultTimeout(8000);phone.on('pageerror',e=>errors.push('phone:'+e.message));await phone.setViewport({width:390,height:844,isMobile:true});await phone.evaluateOnNewDocument(()=>localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt'));await phone.goto(origin+'/phone#k=fixture',{waitUntil:'domcontentloaded'});await phone.waitForSelector('.session-item[data-session-id="'+sid+'"]');await phone.$eval('.session-item[data-session-id="'+sid+'"]',n=>n.click());await phone.waitForSelector('#chat-screen:not([hidden])');
  const surfaces=[
   {name:'desktop',page:pc,root:'.linger-ui-decision-overlay',pre:'.linger-ui-decision-overlay__cmd',accept:'.linger-ui-decision-overlay__btn--ok',reject:'.linger-ui-decision-overlay__btn:not(.linger-ui-decision-overlay__btn--ok)',set:async value=>{await pc.evaluate((sid,value)=>{__responses.get_state.composerLive={[sid]:{pendingDecision:value}};__emitState()},sid,value)},calls:()=>pc.evaluate(()=>__calls),capture:()=>pc.evaluate(()=>{const b=document.querySelector('.linger-ui-decision-overlay__btn--ok');let fn=b.__vnode?.props?.onClick;for(const key of Reflect.ownKeys(b)){const value=b[key];if(!fn&&value&&typeof value==='object'&&value.onClick?.value)fn=value.onClick.value}if(typeof fn!=='function')throw Error('fixture cannot capture Vue native click handler');window.__oldFileApproval=fn}),stale:()=>pc.evaluate(()=>__oldFileApproval(new MouseEvent('click')))},
   {name:'phone',page:phone,root:'#decision-card:not([hidden])',pre:'#decision-card pre',accept:'.decision-button--accept',reject:'.decision-button--reject',set:async value=>{decision=value;push()},calls:async()=>phoneCalls,capture:()=>phone.evaluate(()=>window.__oldFileApproval=document.querySelector('.decision-button--accept')),stale:()=>phone.evaluate(()=>__oldFileApproval.click())},
  ];
  for(const s of surfaces){current=s.page;await s.page.bringToFront();
   await checked(s.name+' displays full path/kind/move/diff and approves the shown revision',async()=>{
    await s.set(card());await s.page.waitForSelector(s.pre);assert.equal(await s.page.$eval(s.pre,n=>n.textContent),command);assert.match(await s.page.$eval(s.root,n=>n.textContent),/待修改文件/);assert.equal(await s.page.evaluate(()=>!!window.__unexpected),false);
    const layout=await s.page.evaluate((button,card)=>({button:document.querySelector(button).getBoundingClientRect().toJSON(),card:document.querySelector(card).getBoundingClientRect().toJSON(),height:innerHeight}),s.accept,s.name==='desktop'?'.linger-ui-decision-overlay__card':s.root);
    fs.writeFileSync(path.join(output,s.name+'-layout.json'),JSON.stringify(layout,null,2));assert.ok(layout.button.top>=layout.card.top&&layout.button.bottom<=layout.card.bottom+1&&layout.button.bottom<=layout.height,s.name+' approval actions must remain reachable beside a long diff: '+JSON.stringify(layout));
    await s.page.click(s.accept);await s.page.waitForSelector(s.root,{hidden:true});const sent=(await s.calls()).at(-1);assert.equal(sent.action,'accept');assert.equal(sent.previewRevision,revision);assert.equal(sent.sessionId,sid);assert.equal(sent.bubbleId,card().bubbleId);
   });
   for(const sample of [{label:'empty',previewComplete:true,command:''},{label:'truncated',previewComplete:false,command:command.slice(0,70),previewError:'fixture diff exceeds preview limit'}])await checked(s.name+' '+sample.label+' details block approval but retain rejection',async()=>{
    await s.set(card({...sample,bubbleId:'blocked-'+sample.label}));await s.page.waitForSelector(s.root);assert.equal(await s.page.$eval(s.accept,n=>n.disabled),true);assert.equal(await s.page.$eval(s.reject,n=>n.disabled),false);assert.match(await s.page.$eval(s.root,n=>n.textContent),/文件修改详情不完整/);const before=(await s.calls()).length;await s.page.$eval(s.accept,n=>n.click());assert.equal((await s.calls()).length,before);await s.page.click(s.reject);await s.page.waitForSelector(s.root,{hidden:true});assert.equal((await s.calls()).at(-1).action,'reject');
   });
   for(const [field,value]of [['previewRevision',nextRevision],['threadId','other-thread'],['turnId','other-turn'],['itemId','other-item']])await checked(s.name+' stale '+field+' snapshot cannot approve a replacement card',async()=>{
    const baseBubble='stale-'+field+':'+revision;await s.set(card({bubbleId:baseBubble}));await s.page.waitForSelector(s.root);await s.capture();const before=(await s.calls()).length;
    const changed=card({[field]:value,bubbleId:baseBubble+':updated',command:command+'\n+UPDATED_'+field});await s.set(changed);await s.page.waitForFunction((selector,field)=>document.querySelector(selector)?.textContent.endsWith('+UPDATED_'+field),{},s.pre,field);await s.stale();await new Promise(resolve=>setTimeout(resolve,30));assert.equal((await s.calls()).length,before,'old handler must not submit the new card');
    await s.page.$eval(s.accept,n=>n.click());await s.page.waitForSelector(s.root,{hidden:true});const sent=(await s.calls()).at(-1);assert.equal(sent.previewRevision,changed.previewRevision);assert.equal(sent.bubbleId,changed.bubbleId);
   });
   await checked(s.name+' legacy desktop file decision without silent fields remains compatible',async()=>{
    await s.set({source:'chatgpt',kind:'file_change',bubbleId:'legacy-file',title:'Legacy file approval',allowAccept:true,allowReject:true,command:''});await s.page.waitForSelector(s.root);assert.equal(await s.page.$eval(s.accept,n=>n.disabled),false);await s.page.click(s.accept);await s.page.waitForSelector(s.root,{hidden:true});assert.equal((await s.calls()).at(-1).previewRevision,undefined);
   });
   await s.set(card({previewComplete:false,previewError:'Waiting for the exact SDK file change event'}));await s.page.waitForSelector(s.root);await s.page.screenshot({path:path.join(output,s.name+'.png')});await s.set(null);
  }
  assert.deepEqual(errors,[]);fs.writeFileSync(path.join(output,'result.json'),JSON.stringify({passed:true,checks,modelTurnsStarted:0,productionConnections:0},null,2));console.log(JSON.stringify({passed:true,count:checks.length,output}));
 }catch(error){if(current){try{await current.screenshot({path:path.join(output,'failure.png')});fs.writeFileSync(path.join(output,'failure-dom.txt'),await current.$eval('body',n=>n.innerText))}catch{}}fs.writeFileSync(path.join(output,'result.json'),JSON.stringify({passed:false,checks,error:String(error.stack||error),modelTurnsStarted:0,productionConnections:0},null,2));throw error}
 finally{await browser.close();for(const row of streams.values())row.res.end();server.close();server.closeAllConnections()}
}
main().catch(error=>{console.error(error);process.exitCode=1;server.close()});
