'use strict';
// Fixed options reach bare Node subprocesses started by acceptance tests.
// Canonicalizing ancestors otherwise probes denied drive roots on Windows MXC.
process.env.NODE_OPTIONS='--preserve-symlinks --preserve-symlinks-main';
// Node's process-isolated test runner spawns without windowsHide. Configure its
// parent-side spawn before loading node:test, retaining isolated runner events.
if(process.platform==='win32'){
  const childProcess=require('node:child_process');
  const spawn=childProcess.spawn;
  childProcess.spawn=function(file,args,options){return spawn.call(this,file,args,{...options,windowsHide:true});};
}
// The parent consumes native runner events. Child stdout (including fake TAP) is data.
const {run}=require('node:test');
const path=require('node:path');
const {performance}=require('node:perf_hooks');
const file=path.resolve(process.argv[2]);
const started=performance.now();
const duration=value=>Number.isFinite(value)&&value>=0?Math.min(value,86400000):0;
const empty=()=>({version:1,executed:0,passed:0,failed:0,skipped:0,assertionFailures:0,environmentFailures:0,failures:[],testDetails:[],testDetailsOmitted:0,durationMs:0});
(async()=>{
  const result=empty();
  let previousNesting=0;
  const timeout=process.argv[3]===undefined?20000:Number(process.argv[3]);
  if(!Number.isFinite(timeout)||!Number.isInteger(timeout)||timeout<1000||timeout>120000)throw new Error('team_verifier_invalid_timeout');
  for await (const event of run({files:[file],isolation:'process',concurrency:1,timeout})) {
    const d=event.data||{};
    if(event.type==='test:pass'||event.type==='test:fail'){
      // Empty-file/process wrapper successes do not count as actual assertions.
      const real=d.line>0&&d.details?.type!=='suite'&&path.resolve(String(d.name)).toLowerCase()!==file.toLowerCase();
      // Native terminal events are postorder: a parent follows its deeper children.
      const leaf=!(previousNesting>d.nesting);
      previousNesting=d.nesting;
      if(real&&leaf){
        if(result.testDetails.length<200)result.testDetails.push({name:Array.from(String(d.name).toWellFormed().replace(/[\u0000-\u001f\u007f]/g,' ')).slice(0,200).join(''),status:d.todo?'todo':d.skip?'skipped':event.type==='test:pass'?'passed':'failed',durationMs:duration(d.details?.duration_ms)});
        else result.testDetailsOmitted=Math.min(10000,result.testDetailsOmitted+1);
      }
      if(d.skip||d.todo){result.skipped++;continue;}
      if(event.type==='test:fail'){
        const failure=d.details?.error;
        const cause=failure?.cause;
        const message=String(cause||failure||'failed').slice(0,1500);
        if(real && failure?.failureType==='testCodeFailure' && cause?.code==='ERR_ASSERTION'){
          result.assertionFailures++;
        }else if(failure?.failureType!=='subtestsFailed' && (!real || failure?.failureType!=='testCodeFailure' ||
          ['ENOENT','EACCES','EPERM','MODULE_NOT_FOUND','ERR_MODULE_NOT_FOUND'].includes(cause?.code) || typeof cause?.cmd==='string')){
          result.environmentFailures++;
          result.firstEnvironmentError??=message;
        }
        result.failed++;
        if(result.failures.length<20)result.failures.push({name:String(d.name).slice(0,200),error:message,failureType:failure?.failureType});
      }
      if(real){result.executed++;if(event.type==='test:pass')result.passed++;}
    }
  }
  result.durationMs=duration(performance.now()-started);
  console.log(JSON.stringify(result));
  process.exitCode=result.executed>0&&result.failed===0&&result.skipped===0?0:1;
})().catch(error=>{const message=String(error).slice(0,1000);console.log(JSON.stringify({...empty(),failed:1,environmentFailures:1,firstEnvironmentError:message,failures:[message],durationMs:duration(performance.now()-started)}));process.exitCode=1;});
