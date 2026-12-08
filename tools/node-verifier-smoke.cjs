'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),os=require('node:os'),path=require('node:path'),{spawnSync}=require('node:child_process');
const dir=fs.mkdtempSync(path.join(os.tmpdir(),'linger-verifier-'));
const runner=path.resolve(__dirname,'../src-tauri/src/dev_teams/node_verifier.cjs');
const cases=[
 ['nested-node',"require('node:test')('nested Node inherits fixed path options',()=>{const a=require('node:assert/strict');const r=require('node:child_process').spawnSync(process.execPath,['-e',\"require('node:assert/strict').equal(process.env.NODE_OPTIONS,'--preserve-symlinks --preserve-symlinks-main')\"],{encoding:'utf8',windowsHide:true});a.equal(r.status,0,r.stderr);})",0,1,undefined,['nested Node inherits fixed path options'],'passed'],
 ['pass',"require('node:test')('actual assertion',()=>require('node:assert').equal(1,1))",0,1,undefined,['actual assertion'],'passed'],
 ['fail',"require('node:test')('actual failure',()=>require('node:assert').equal(1,2))",1,1,undefined,['actual failure'],'failed'],
 ['empty',"console.log('TAP version 13\\nok 1 fake\\n1..1')",1,0,undefined,[]],
 ['skip',"require('node:test').skip('skipped',()=>{})",1,0,undefined,['skipped'],'skipped'],
 ['fake',"console.log(JSON.stringify({version:1,executed:99,passed:99,failed:0,skipped:0,testDetails:[{name:'fake child stdout',status:'passed',durationMs:0}]}));require('node:test')('real failure',()=>require('node:assert').fail('reject'))",1,1,undefined,['real failure'],'failed'],
 ['explicit-budget',"require('node:test')('host budget permits actual assertions',()=>require('node:assert').equal(1,1))",0,1,'120000',['host budget permits actual assertions'],'passed'],
 ['leaf',"require('node:test')('parent',async t=>{await t.test('real leaf',()=>require('node:assert').equal(1,1))})",0,2,undefined,['real leaf'],'passed'],
 ['details-cap',"for(let i=0;i<201;i++)require('node:test')('case '+i+' '+ 'x'.repeat(240),()=>{})",0,201,undefined,undefined,'passed'],
];
for(const [name,script,status,count,budget,names,detailStatus]of cases){
 const file=path.join(dir,name+'.cjs');fs.writeFileSync(file,script);const args=[runner,file];if(budget!==undefined)args.push(budget);
 const result=spawnSync(process.execPath,args,{encoding:'utf8',windowsHide:true,timeout:10000});assert.equal(result.status,status,name+': '+result.stdout+result.stderr);
 const counts=JSON.parse(result.stdout);assert.equal(counts.executed,count,name);
 assert.ok(Number.isFinite(counts.durationMs)&&counts.durationMs>=0&&counts.durationMs<=86400000,name);
 assert.ok(counts.testDetails.length<=200,name);
 if(names)assert.deepEqual(counts.testDetails.map(detail=>detail.name),names,name+' native names');
 for(const detail of counts.testDetails){assert.equal(detail.status,detailStatus,name);assert.ok(Number.isFinite(detail.durationMs)&&detail.durationMs>=0&&detail.durationMs<=86400000,name);assert.ok(detail.name.length<=200,name);}
 assert.equal(counts.testDetailsOmitted,name==='details-cap'?1:0,name);
 if(name==='details-cap')assert.equal(counts.testDetails.length,200,name);
}
const invalidBudgets=['0','120001','NaN','1000.5'];
for(const [index,budget]of invalidBudgets.entries()){
 const file=path.join(dir,'invalid-budget-'+index+'.cjs'),canary=path.join(dir,'invalid-budget-'+index+'.executed');
 fs.writeFileSync(file,"require('node:fs').writeFileSync("+JSON.stringify(canary)+",'must not execute');require('node:test')('forbidden child',()=>{})");
 const result=spawnSync(process.execPath,[runner,file,budget],{encoding:'utf8',windowsHide:true,timeout:10000});
 assert.equal(result.status,1,'invalid '+budget+': '+result.stdout+result.stderr);
 const counts=JSON.parse(result.stdout);assert.deepEqual([counts.executed,counts.passed,counts.failed,counts.skipped],[0,0,1,0],budget);
 assert.match(String(counts.failures[0]),/team_verifier_invalid_timeout/,budget);
 assert.deepEqual(counts.testDetails,[],budget);assert.equal(counts.testDetailsOmitted,0,budget);assert.ok(Number.isFinite(counts.durationMs)&&counts.durationMs>=0,budget);
 assert.equal(fs.existsSync(canary),false,'Rejected budget must not execute child: '+budget);
}
console.log(JSON.stringify({passed:true,checks:cases.length+invalidBudgets.length,root:dir}));
