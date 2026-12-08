// Real Antigravity, three distinct native chats, the actual Rust scheduler.
// LINGER_WORKFLOW_TEST_BINARY=<debug exe> node tools/workflow-antigravity-live-check.cjs --workspace <open native project>
'use strict';
const fs=require('fs'),path=require('path'),os=require('os'),cp=require('child_process'),assert=require('assert/strict'),crypto=require('crypto'),vm=require('vm');
const native=require('./antigravity-probe.cjs');
const workspaceOption=process.argv.indexOf('--workspace');
const root=path.resolve(__dirname,'..'),workspace=path.resolve((workspaceOption>=0?process.argv[workspaceOption+1]:null)||process.cwd());
const base=fs.mkdtempSync(path.join(os.tmpdir(),'linger-antigravity-chain-')),profile=path.join(base,'profile');
const binary=process.env.LINGER_WORKFLOW_TEST_BINARY||path.join(root,'src-tauri','target','debug','linger.exe');
const pause=ms=>new Promise(r=>setTimeout(r,ms));let child,control,run,before,ownedConversations=[];
async function api(method,body){
 const r=await fetch('http://127.0.0.1:'+control.port+'/workflows',{method,headers:{Authorization:'Bearer '+control.token,'Content-Type':'application/json'},...(body?{body:JSON.stringify(body)}:{}),signal:AbortSignal.timeout(60000)});
 const v=await r.json();if(!r.ok)throw Error(v.error||'workflow rejected');return v;
}
function nativeEvidence(session,dispatch){
 const conversation=session.antigravityConversationId;if(!conversation)throw Error('native conversation not bound');
 ownedConversations.push(conversation);
 const file=path.join(process.env.USERPROFILE,'.gemini','antigravity','brain',conversation,'.system_generated','logs','transcript.jsonl');
 const managedIds=run.attempts.filter(a=>a.sessionId===session.id).map(a=>a.dispatchId);
 let matched=false,managed=false,tools=[],nativeDone=false,managedTurns=0;
 for(const line of fs.readFileSync(file,'utf8').split(/\r?\n/)){
  let e;try{e=JSON.parse(line);}catch{continue;}
  if(e.type==='USER_INPUT'){const text=String(e.content||'');matched=text.includes(dispatch);managed=managedIds.some(id=>text.includes(id));if(managed)managedTurns++;nativeDone=false;}
  else if(managed&&e.type==='PLANNER_RESPONSE'){
   tools.push(...(e.tool_calls||[]).map(t=>t.name));
   if(matched&&e.status==='DONE'&&typeof e.content==='string'&&e.content.includes(dispatch))nativeDone=true;
  }
 }
 assert.ok(matched&&nativeDone,'native user/output must correlate to this dispatch');
 assert.deepEqual(tools,[],'text-only integration must not invoke tools or mutate files');
 return {conversation,dispatch,nativeVisibleCompletion:true,managedTurns,toolsUsed:tools};
}
(async()=>{
 const ui=fs.readFileSync(path.join(root,'src-tauri/src/platforms/antigravity_desktop_ui.js'),'utf8');
 assert.ok(fs.readFileSync(binary).includes(Buffer.from('LINGER_WORKFLOW_ANTIGRAVITY_UI')),'use a debug host built with the native workflow helper loader');
 before=await native.evaluate('(()=>{const ui='+ui+';return {href:location.href,catalog:ui.models(),draft:(document.querySelector("[contenteditable=true]")?.innerText||"").length};})()');
 assert.equal(before.draft,0,'preserve existing draft');assert.equal(before.catalog.busy,false,'native client must be idle');
 const model=before.catalog.models.find(m=>m.id===before.catalog.model&&!m.disabled);assert.ok(model,'current native model available');assert.ok(model.usedPercent===null||model.usedPercent<100,'current model needs available quota');
 console.log('Antigravity workflow evidence: '+base);console.log('Current native model: '+model.label);
 const out=fs.openSync(path.join(base,'host.log'),'w');
 child=cp.spawn(binary,['--workflow-host',profile],{cwd:root,windowsHide:true,stdio:['ignore',out,out],env:{...process.env,LINGER_CHATGPT_NO_RELAUNCH:'1',LINGER_WORKFLOW_ANTIGRAVITY_UI:path.join(root,'src-tauri/src/platforms/antigravity_desktop_ui.js')}});fs.closeSync(out);
 for(let i=0;i<600;i++){if(fs.existsSync(path.join(profile,'control.json'))){control=JSON.parse(fs.readFileSync(path.join(profile,'control.json'),'utf8'));break;}if(child.exitCode!==null)throw Error('test host exited');await pause(100);}
 if(!control)throw Error('test host unavailable');
 const catalog=await api('GET'),d=structuredClone(catalog.catalog.templates.find(d=>d.id==='antigravity-text-chain'));assert.ok(d);
 d.workspace=workspace.replace(/\\/g,'/');d.id='antigravity-live-'+Date.now();d.revision=0;d.limits={maxReworks:0,stepTimeoutMs:300000,runTimeoutMs:900000};
 const plan='PLAN-'+crypto.randomUUID(),draft='DRAFT-'+crypto.randomUUID();
 d.steps.forEach(s=>s.target.model=model.id);
 d.steps[0].instruction+=' Deliverable must include the exact marker '+plan+'. Keep the plan concise.';
 d.steps[1].instruction+=' Implement a standalone JavaScript CommonJS module exporting createLedger via module.exports = {createLedger}. Return it in one javascript fenced block. Include the incoming PLAN marker and the marker '+draft+' in surrounding prose. Never repeat the input result blocks.';
 d.steps[2].instruction+=' The visible review must include both incoming PLAN and DRAFT markers, concrete acceptance checks and any actual defect. Never repeat input result blocks. This is text review, not a declaration of executed tests.';
 run=await api('POST',{action:'start',definition:d,requirement:'Design a virtual ledger. createLedger() returns addEntry(amount, category), balance(), and entries(). addEntry accepts only finite numbers and non-empty trimmed string categories; reject invalid arguments with TypeError. Store independent entries; balance is their sum. Adding 10 under A and -3 under B yields 7. Only plan, generate code text, and review that text. Do not inspect or modify files, run commands, or call any tools including Linger waits. The scheduler handles waiting after your native final response.'});
 let last='';const deadline=Date.now()+900000;
 while(Date.now()<deadline){
  const all=await api('GET');run=all.runs.find(r=>r.id===run.id);const key=run.status+' step='+run.currentStep+' attempts='+run.attempts.length+' revision='+run.revision;
  if(key!==last){console.log(key+(run.reason?' reason='+run.reason:''));last=key;fs.writeFileSync(path.join(base,'run.json'),JSON.stringify(run,null,2));}
  if(run.status==='succeeded')break;
  if(!['running'].includes(run.status))throw Error('workflow requires attention: '+run.status+' '+run.reason);
  await pause(1000);
 }
 assert.equal(run.status,'succeeded');assert.equal(new Set(Object.values(run.sessions)).size,3);
 const artifact=id=>run.artifacts.find(a=>a.id===run.outputs[id]);
 const planned=artifact('plan'),code=artifact('execute'),review=artifact('review');
 assert.ok(planned.body.includes(plan));assert.ok(code.body.includes(plan)&&code.body.includes(draft));assert.ok(review.body.includes(plan)&&review.body.includes(draft));
 const block=/\x60\x60\x60(?:javascript|js)\s*\n([\s\S]*?)\x60\x60\x60/.exec(code.body);assert.ok(block,'code artifact must contain JavaScript');
 const context=vm.createContext({module:{exports:{}}});vm.runInContext(block[1],context,{timeout:1000});
 const checks=vm.runInContext(`(()=>{const m=module.exports.createLedger();m.addEntry(10,'A');m.addEntry(-3,'B');if(m.balance()!==7)throw Error('balance');let bad=0;for(const args of [[NaN,'x'],[Infinity,'x'],['10','x'],[3,'   '],[3,null]]){try{m.addEntry(...args);}catch(e){if(e.name==='TypeError')bad++;}}if(bad!==5)throw Error('input guards');return {balance:7,rejectedInputs:bad,passed:true};})()`,context,{timeout:1000});
 const sessions=JSON.parse(fs.readFileSync(path.join(profile,'sessions.json'),'utf8')).sessions;
 const proofs=d.steps.map(s=>{const attempt=[...run.attempts].reverse().find(a=>a.stepIndex===d.steps.indexOf(s));return nativeEvidence(sessions.find(r=>r.id===run.sessions[s.id]),attempt.dispatchId);});
 assert.equal(new Set(proofs.map(p=>p.conversation)).size,3);
 assert.equal(fs.readFileSync(path.join(root,'src-tauri/src/platforms/antigravity_desktop_ui.js'),'utf8'),ui,'native helper must remain unchanged during the live run');
 fs.writeFileSync(path.join(base,'plan.md'),planned.body);fs.writeFileSync(path.join(base,'generated-ledger.cjs'),block[1]);fs.writeFileSync(path.join(base,'review.md'),review.body);
 const evidence={passed:true,scope:'native Antigravity text workflow; not worktree execution or permission-isolated code Review',nativeHelperSha256:crypto.createHash('sha256').update(ui).digest('hex'),model:{id:model.id,label:model.label},runId:run.id,steps:3,distinctNativeConversations:3,exactHandoffs:true,allManagedNativeTurnsChecked:true,textArtifactChecks:checks,artifacts:{plan:'plan.md',code:'generated-ledger.cjs',review:'review.md'},proofs};
 fs.writeFileSync(path.join(base,'result.json'),JSON.stringify(evidence,null,2));console.log(JSON.stringify(evidence,null,2));
})().catch(error=>{fs.writeFileSync(path.join(base,'result.json'),JSON.stringify({passed:false,error:error.message,runId:run?.id||null},null,2));console.error(error.stack);process.exitCode=1;}).finally(async()=>{
 if(control&&run&&!['succeeded','failed','stopped'].includes(run.status)){await api('POST',{action:'stop',runId:run.id,revision:run.revision}).catch(()=>{});await pause(1000);}
 if(child&&child.exitCode===null){try{cp.execFileSync('taskkill.exe',['/PID',String(child.pid),'/T','/F'],{windowsHide:true,stdio:'ignore',timeout:10000});}catch{child.kill();}}
 if(before){try{const current=await native.evaluate('location.href');const id=/\/c\/([a-f0-9-]{36})/i.exec(current)?.[1];if(ownedConversations.includes(id)){await native.evaluate('(()=>{const url=new URL('+JSON.stringify(before.href)+');const link=Array.from(document.querySelectorAll("a[href]")).find(a=>url.pathname==="/"?a.getAttribute("href")===url.pathname+url.search:a.getAttribute("href")?.split("?")[0]===url.pathname);link?.click();return !!link;})()');}}catch{}}
});
