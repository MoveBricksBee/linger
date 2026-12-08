// Real production host IPC and durable SQLite state; intentionally starts no models.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict'),{execFile}=require('node:child_process');
const root=path.resolve(__dirname,'..'),binary=path.resolve(process.argv[2]||path.join(root,'src-tauri/target/debug/linger.exe'));
const out=path.join(root,'.linger-recon/autonomous-m2','host-'+Date.now()),source=path.join(out,'input'),db=path.join(out,'data/teams.db');
fs.mkdirSync(source,{recursive:true});fs.writeFileSync(path.join(source,'calc.cjs'),'exports.add=(a,b)=>a+b;\n');let sequence=0;
function host(request){return new Promise((resolve,reject)=>{
 const requestId='auto-host-'+(++sequence),child=execFile(binary,['--dev-team-host',db],{windowsHide:true,timeout:60000,maxBuffer:8*1024*1024},(error,stdout,stderr)=>{
  if(error)return reject(Error(error.message+' '+stderr));try{const result=JSON.parse(stdout);assert.equal(result.requestId,requestId);assert.equal(result.protocol,1);if(result.error)throw Error(result.error);resolve(result.value);}catch(e){reject(e);}});
 child.stdin.end(JSON.stringify({protocol:1,requestId,request}));
});}
(async()=>{
 const request={action:'submitAutonomousGoal',operationId:'host-one-requirement',sessionId:'owned-conversation',sourcePath:source,requirement:'为 add 增加有限数字校验，不新增依赖。'};
 const accepted=await host(request);assert.equal(accepted.execution.status,'queued');assert.equal(accepted.execution.modelCalls,0);assert.equal(accepted.execution.team.members.length,3);
 assert.deepEqual(await host(request),accepted,'a second host process observes the same accepted intent');
 assert.equal((await host({action:'getAutonomousGoals',sessionId:'another-conversation'})).goals.length,0);
 assert.equal((await host({action:'getAutonomousGoals',sessionId:'owned-conversation'})).goals[0].operationId,request.operationId);
 await assert.rejects(host({...request,requirement:'different intent'}),/team_operation_reused/);
 await assert.rejects(host({action:'controlAutonomousGoal',operationId:'wrong-owner',sessionId:'another-conversation',goalId:accepted.goalId,control:'stop'}),/team_autonomous_session_mismatch/);
 const amendment={action:'amendAutonomousGoal',operationId:'host-supplement',sessionId:'owned-conversation',goalId:accepted.goalId,expectedRequirementRevision:1,supplement:'再新增乘法模块，同时拒绝字符串并保留零。'};
 const revised=await host(amendment);assert.equal(revised.requirementRevision,2);assert.equal(revised.activeRequirementRevision,1);assert.equal(revised.pendingRevision,true);assert.equal(revised.requirementHistory[1].operationId,amendment.operationId);assert.deepEqual(await host(amendment),revised,'supplement replay across host restart');
 await assert.rejects(host({...amendment,operationId:'stale-version'}),/team_requirement_revision_conflict/);
 await assert.rejects(host({...amendment,operationId:'amend-wrong-owner',sessionId:'another-conversation',expectedRequirementRevision:2}),/team_autonomous_session_mismatch/);
 assert.equal((await host({action:'getAutonomousGoals',sessionId:'owned-conversation'})).goals[0].requirementHistory.length,2);
 const stopped=await host({action:'controlAutonomousGoal',operationId:'stop-owned',sessionId:'owned-conversation',goalId:accepted.goalId,control:'stop'});assert.equal(stopped.status,'stopping');
 await assert.rejects(host({...amendment,operationId:'after-stop',expectedRequirementRevision:2}),/team_amendment_not_active/);
 assert.equal(fs.readFileSync(path.join(source,'calc.cjs'),'utf8'),'exports.add=(a,b)=>a+b;\n');
 const report={ok:true,hostRequests:sequence,goalId:accepted.goalId,modelCalls:0,out};fs.writeFileSync(path.join(out,'result.json'),JSON.stringify(report,null,2));console.log(JSON.stringify(report));
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
