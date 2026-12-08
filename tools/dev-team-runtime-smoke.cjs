// Real private-pipe host + disposable teams.db. No native client or model task.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),os=require('node:os'),path=require('node:path');
const {execFile}=require('node:child_process');
const root=path.resolve(__dirname,'..');
const binary=path.resolve(process.argv[2]||path.join(root,'src-tauri/target/debug/linger.exe'));
const evidence=fs.mkdtempSync(path.join(os.tmpdir(),'linger-team-runtime-'));
const db=path.join(evidence,'teams.db');let sequence=0;
function request(request){
  const requestId='runtime-fixture-'+(++sequence);
  return new Promise((resolve,reject)=>{
    const child=execFile(binary,['--dev-team-host',db],{windowsHide:true,timeout:20000,maxBuffer:9*1024*1024},(error,stdout,stderr)=>{
      if(error)return reject(Error(error.message+' '+stderr));
      try{const response=JSON.parse(stdout);assert.equal(response.protocol,1);assert.equal(response.requestId,requestId);if(response.error)throw Error(response.error);resolve(response.value);}catch(error){reject(error);}
    });
    child.stdin.end(JSON.stringify({protocol:1,requestId,request}));
  });
}
(async()=>{
  const roles=(await request({action:'list'})).roles;
  const members=['backend','test','review'].map(key=>{const r=roles.find(r=>r.roleId==='builtin-'+key);return{memberId:key,name:r.name,roleRef:{roleId:r.roleId,revision:r.revision},client:'chatgpt',modelPreference:'',capabilities:r.capabilities,ownedPaths:['.'],acceptingTasks:true};});
  const team=await request({action:'saveTeam',operationId:'team-create',team:{teamId:'runtime-team',revision:0,name:'串行核心夹具',brief:'',members,archived:false}});
  const plan={runId:'runtime-run',teamId:team.teamId,teamRevision:team.revision,originalRequirement:'明确需求并保留旧行为',requirements:[{id:'AC-01',text:'保留旧行为'}],tasks:[{id:'implement',taskKind:'implement',memberId:'backend',requiredCapabilities:['editCandidate'],ownedPaths:['src'],dependsOn:[],requirementIds:['AC-01'],validationCheckIds:['regression']}],qualityPolicy:{revision:1,checks:[{id:'regression',requirementIds:['AC-01'],verifierHash:'b'.repeat(64),minExecuted:1}],manualAcceptanceIds:[]},baselineHash:'0'.repeat(64),maxAttempts:5,maxReworks:1,maxDurationMs:600000};
  const prepared=await request({action:'prepareRun',operationId:'prepare',plan});assert.equal(prepared.status,'prepared');assert.equal(prepared.deliveryStatus,'unverified');assert.equal(prepared.attemptsUsed,0);assert.equal(prepared.members.length,3);assert.equal(prepared.executionProfileHash,null);
  assert.deepEqual(await request({action:'prepareRun',operationId:'prepare',plan}),prepared,'A lost response can be replayed without a second run');
  await assert.rejects(request({action:'controlRun',operationId:'start',runId:plan.runId,expectedRevision:1,control:'start'}),/team_execution_unverified/);
  await assert.rejects(request({action:'controlRun',operationId:'resume',runId:plan.runId,expectedRevision:1,control:'resume'}),/team_execution_unverified/);
  await request({action:'saveTeam',operationId:'rename-template',team:{...team,name:'后来的模板名称'}});
  const saved=await request({action:'getRun',runId:plan.runId});assert.equal(saved.teamSnapshot.name,'串行核心夹具');assert.equal(saved.revision,1);assert.equal(saved.tasks[0].attempts.length,0);
  const summary=(await request({action:'listRuns'})).runs[0];assert.equal(summary.taskCount,1);assert.equal(summary.plan,undefined);assert.equal(summary.members,undefined);
  await assert.rejects(request({action:'controlRun',operationId:'stale-stop',runId:plan.runId,expectedRevision:0,control:'stop'}),/team_revision_conflict/);
  const stop={action:'controlRun',operationId:'stop',runId:plan.runId,expectedRevision:1,control:'stop'};
  const stopped=await request(stop);assert.equal(stopped.status,'cancelled');assert.equal(stopped.revision,2);assert.deepEqual(await request(stop),stopped);
  const events=await request({action:'runEvents',runId:plan.runId,afterSeq:0});assert.deepEqual(events.events.map(e=>e.seq),[1,2]);assert.deepEqual(events.events.map(e=>e.kind),['prepared','control']);assert.equal(events.nextAfterSeq,null);
  assert.deepEqual((await request({action:'runEvents',runId:plan.runId,afterSeq:1})).events.map(e=>e.seq),[2]);
  const report={passed:true,hostCalls:sequence,evidence,executionEnabled:false,nativeClientTouched:false,scope:'prepared-run-api-only-no-live-dispatch'};fs.writeFileSync(path.join(evidence,'report.json'),JSON.stringify(report,null,2));console.log(JSON.stringify(report));
})().catch(error=>{console.error(error);process.exitCode=1;});
