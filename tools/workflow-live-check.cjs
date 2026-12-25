/* Real logged-in clients, isolated debug host/profile and temporary Git source.
 * Build first: cargo build --manifest-path src-tauri/Cargo.toml --bin linger
 * node tools/workflow-live-check.cjs [--cli-only] [--review-grok] [--no-rework]
 * Never prints the loopback authorization token or restarts the user's app.
 */
'use strict';
const fs=require('fs'),path=require('path'),os=require('os'),assert=require('assert'),cp=require('child_process');
const cliOnly=process.argv.includes('--cli-only'),noRework=process.argv.includes('--no-rework'),reviewGrok=process.argv.includes('--review-grok');
const root=path.resolve(__dirname,'..'),base=fs.mkdtempSync(path.join(os.tmpdir(),'linger-workflow-live-'));
const source=path.join(base,'source'),profile=path.join(base,'profile');fs.mkdirSync(source);
function git(...args){return cp.execFileSync('git',['-C',source,...args],{encoding:'utf8',windowsHide:true}).trim();}
git('init','--quiet');
fs.writeFileSync(path.join(source,'math.cjs'),'exports.add=(a,b)=>a+b;\n');
fs.writeFileSync(path.join(source,'test.cjs'),`const a=require('node:assert/strict'),m=require('./math.cjs');a.equal(m.add(2,3),5);a.equal(m.subtract(7,2),5);a.equal(m.subtract(2,7),-5);console.log('actual math checks passed');\n`);
git('add','.');git('-c','user.name=Workflow Test','-c','user.email=workflow-test@localhost','commit','--quiet','-m','Integration fixture');
const originalBranch=git('branch','--show-current'),originalMath=fs.readFileSync(path.join(source,'math.cjs'),'utf8');
const log=fs.openSync(path.join(base,'host.log'),'w');
const child=cp.spawn(path.join(root,'src-tauri','target','debug','linger.exe'),['--workflow-host',profile],{cwd:root,windowsHide:true,stdio:['ignore',log,log],env:{...process.env,LINGER_CHATGPT_NO_RELAUNCH:'1'}});
let control,run,stopped=false;
const delay=ms=>new Promise(r=>setTimeout(r,ms));
async function api(method,body){
 const response=await fetch(`http://127.0.0.1:${control.port}/workflows`,{method,headers:{Authorization:'Bearer '+control.token,'Content-Type':'application/json'},...(body?{body:JSON.stringify(body)}:{}),signal:AbortSignal.timeout(150000)});
 const value=await response.json();if(!response.ok)throw Error(value.error||'HTTP '+response.status);return value;
}
async function shutdown(){
 // Kill this exact test host's process tree while the parent still exists.
 // The desktop app is only attached over CDP and is never its child.
 if(child.exitCode===null&&process.platform==='win32'){
  try{cp.execFileSync('taskkill.exe',['/PID',String(child.pid),'/T','/F'],{windowsHide:true,stdio:'ignore',timeout:10000});}catch{}
 }else if(control){
  await fetch(`http://127.0.0.1:${control.port}/shutdown`,{method:'POST',headers:{Authorization:'Bearer '+control.token},signal:AbortSignal.timeout(3000)}).catch(()=>{});
 }
 if(child.exitCode===null)child.kill();fs.closeSync(log);
}
(async()=>{
 console.log('Real-client workflow evidence directory: '+base);
 for(let i=0;i<600;i++){
  if(fs.existsSync(path.join(profile,'control.json'))){control=JSON.parse(fs.readFileSync(path.join(profile,'control.json'),'utf8'));break;}
  if(child.exitCode!==null)throw Error('debug host exited: '+child.exitCode+'; inspect host.log');await delay(100);
 }
 if(!control)throw Error('debug host did not become ready');
 const all=await api('GET'),definition=structuredClone(all.catalog.templates[0]);
 definition.id='live-integration';definition.revision=0;definition.name='真实客户端集成验证';definition.workspace=source;definition.verificationCommands=[['node','test.cjs']];
 definition.limits={maxReworks:2,stepTimeoutMs:900000,runTimeoutMs:2700000};
 if(cliOnly)Object.assign(definition.steps[0].target,{engine:'grok',transport:null});
 if(reviewGrok)definition.steps[2].target.engine='grok';
 definition.steps[0].instruction='Write a concise implementation plan for the requirement. This is a staged integration fixture; preserve existing code until the execute step. Do not edit files.';
 definition.steps[1].instruction=noRework?'Implement the full requirement and run node test.cjs.':
  'Staged integration fixture: on the FIRST attempt implement subtract with number type validation and keep the pre-existing add implementation unchanged, so Review can detect its real input-validation defect. This is a deliberate first-draft defect, not a fabricated review finding. If latestReview is present, fix ALL findings including add validation, and strengthen the tests. Run node test.cjs. Edit only math.cjs and test.cjs. Do not commit.';
 definition.steps[2].instruction='Review the exact code snapshot and requirement. Do not modify any files or run mutating commands. Check that both public operations reject non-number arguments; inspect the existing add implementation. Report only actual defects with concrete file/line, impact and fix. Return passed only when all requirements are met. Use structured findings and the required trailing result block.';
 run=await api('POST',{action:'start',definition,requirement:'Implement exports.subtract(a,b) in math.cjs. Both add and subtract must accept only JavaScript numbers; reject non-number operands with TypeError. Preserve ordinary numeric addition/subtraction. Add meaningful regression tests. This temporary fixture intentionally starts with an input-validation bug in add; the first draft may defer that fix so Review and automatic repair can be exercised.'});
 const until=Date.now()+2700000;let previous='';
 while(Date.now()<until){
  const snapshot=await api('GET');run=snapshot.runs.find(r=>r.id===run.id);if(!run)throw Error('run disappeared');
  const status=run.status+' step='+run.currentStep+' attempt='+run.attempts.length+' revision='+run.revision;
  if(status!==previous){console.log(status+(run.reason?' reason='+run.reason:''));previous=status;fs.writeFileSync(path.join(base,'run.json'),JSON.stringify(run,null,2));}
  if(run.status==='succeeded')break;
  if(['needs_input','needs_reconcile','failed','stopped','stopping','paused'].includes(run.status))throw Error('workflow needs attention: '+run.status+' '+run.reason);
  await delay(2000);
 }
 assert.equal(run.status,'succeeded','workflow must actually finish');
 if(!noRework)assert.ok(Object.values(run.reworks).some(n=>n>=1),'staged fixture must actually execute repair');
 assert.equal(run.verification.status,'passed');assert.ok(run.codeSnapshotId);assert.ok(run.codeDiff.includes('subtract'));
 assert.equal(git('branch','--show-current'),originalBranch);assert.equal(run.definition.branch,originalBranch);
 assert.equal(fs.realpathSync(run.runWorkspace),fs.realpathSync(source));assert.notEqual(fs.readFileSync(path.join(source,'math.cjs'),'utf8'),originalMath);
 const m=require(path.join(run.runWorkspace,'math.cjs'));assert.equal(m.subtract(7,2),5);assert.throws(()=>m.add('2',3),TypeError);assert.throws(()=>m.subtract(3,'2'),TypeError);
 const evidence={passed:true,clients:definition.steps.map(s=>s.target.engine),runId:run.id,reworks:run.reworks,snapshot:run.codeSnapshotId,verification:run.verification,developmentBranch:originalBranch};
 fs.writeFileSync(path.join(base,'result.json'),JSON.stringify(evidence,null,2));console.log(JSON.stringify(evidence,null,2));
})().catch(error=>{fs.writeFileSync(path.join(base,'result.json'),JSON.stringify({passed:false,error:error.message,runId:run?.id||null},null,2));console.error(error.stack);process.exitCode=1;}).finally(shutdown);
