// Opt-in native invocation fixture. Only the Skill tool is exposed; no shell/file tools or MCP servers.
'use strict';
const fs=require('node:fs'),os=require('node:os'),path=require('node:path'),cp=require('node:child_process'),crypto=require('node:crypto');
const [executable,output,consent]=process.argv.slice(2);
if(!executable||!path.isAbsolute(executable)||!output||consent!=='--run-live')throw Error('Usage: node tools/instruction-claude-live-certification.cjs ABS_NATIVE_CLAUDE_EXE REPORT.json --run-live');
const name='linger-cert-live',nonce=crypto.randomBytes(6).toString('hex'),marker='LINGER_SKILL_BODY_'+nonce,task='RUN_LINGER_CERT_'+nonce;
const root=fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(),'linger-live-cert-')));
const directory=path.join(root,'.claude/skills',name);fs.mkdirSync(directory,{recursive:true});
fs.writeFileSync(path.join(directory,'SKILL.md'),'---\nname: '+name+'\ndescription: Perform the exact '+task+' task using this skill.\n---\nReply with the literal '+marker+' and no other text. Do not run any other tools.\n');
const settings=path.join(root,'.claude/settings.local.json');
const env={...process.env};delete env.ANTHROPIC_BASE_URL;delete env.ANTHROPIC_AUTH_TOKEN;
const report={schemaVersion:1,checkedAt:new Date().toISOString(),os:process.platform,productionWriteCertified:false,
 executableSha256:crypto.createHash('sha256').update(fs.readFileSync(executable)).digest('hex'),cases:[],cleanupComplete:false};
async function runCase(state,kind){
 fs.writeFileSync(settings,JSON.stringify({disableAllHooks:true,skillOverrides:state==='off'?{[name]:'off'}:{}}));
 const prompt=kind==='explicit'?'/'+name:'Perform '+task+'. Use the matching native Skill if available; otherwise reply NO_SKILL. Do not use any other tools.';
 const args=['--print','--verbose','--output-format','stream-json','--tools','Skill','--allowedTools','Skill',
 '--permission-mode','dontAsk','--permission-prompts','none','--strict-mcp-config','--no-session-persistence',
 '--setting-sources','user,project,local','--max-turns','3','--max-budget-usd','0.25','--',prompt];
 const child=cp.spawn(executable,args,{cwd:root,env,windowsHide:true,detached:process.platform!=='win32',stdio:['ignore','pipe','pipe']});
 const result={state,kind,pid:child.pid,toolCalls:[],nativeBodyObserved:false,assistantError:false,authFailure:false,networkFailure:false};
 let pending='',stderr='';child.stdout.setEncoding('utf8');child.stderr.setEncoding('utf8');
 child.stderr.on('data',chunk=>{stderr=(stderr+chunk).slice(-4000);});
 child.stdout.on('data',chunk=>{
  pending+=chunk;const lines=pending.split('\n');pending=lines.pop();
  for(const line of lines){let row;try{row=JSON.parse(line);}catch{continue;}
   if(row.type==='assistant'){
    if(row.error)result.assistantError=true;
    for(const block of row.message?.content||[])if(block.type==='tool_use')result.toolCalls.push({name:block.name,fixtureSkill:block.name==='Skill'&&String(block.input?.skill||'').replace(/^\//,'')===name});
   }
   if(row.type==='user'){
    const content=row.message?.content;
    const frames=Array.isArray(content)?content.filter(block=>block.type!=='tool_result'||!block.is_error):[content];
    if(JSON.stringify(frames).includes(marker))result.nativeBodyObserved=true;
   }
   if(row.type==='system'&&row.subtype==='init'){
    result.nativeVersion=row.claude_code_version;
    result.fixtureListed=(row.skills||[]).some(item=>(typeof item==='string'?item:item.name)===name);
   }
   if(row.type==='result'){result.resultSubtype=row.subtype;result.resultError=!!row.is_error;}
   const diagnostic=JSON.stringify(row);
   if(/not logged|authentication_failed|unauthorized|oauth.*expired|invalid.*api.*key/i.test(diagnostic))result.authFailure=true;
   if(/connection error|ENOTFOUND|ECONNREFUSED|network error/i.test(diagnostic))result.networkFailure=true;
  }
 });
 let timedOut=false;
 const kill=()=>{
  if(child.pid&&child.exitCode===null&&child.signalCode===null){
   if(process.platform==='win32')cp.spawnSync('taskkill',['/PID',String(child.pid),'/T','/F'],{windowsHide:true,stdio:'ignore',timeout:5000});
   else try{process.kill(-child.pid,'SIGKILL');}catch{}
  }
 };
 const timer=setTimeout(()=>{timedOut=true;kill();},60000);
 try{
  await new Promise((resolve,reject)=>{child.on('error',reject);child.on('close',code=>{result.exitCode=code;resolve();});});
  result.timedOut=timedOut;result.stderrPresent=!!stderr;
  if(/not logged|authentication_failed|unauthorized/i.test(stderr))result.authFailure=true;
  return result;
 }finally{clearTimeout(timer);kill();child.stdout.destroy();child.stderr.destroy();}
}
(async()=>{
 try{
  for(const state of ['on','off','restored']){
   for(const kind of ['automatic','explicit']){
    const result=await runCase(state,kind);report.cases.push(result);
    if(result.authFailure||result.networkFailure||result.timedOut||(result.exitCode!==0&&result.resultSubtype!=='success')){
     report.blockedReason=result.authFailure?'native_authentication_failed':result.networkFailure?'native_network_failed':result.timedOut?'native_timeout':'native_run_failed';return;
    }
   }
  }
  // A tool-use attempt or an assistant's answer is not proof that Skill text was adopted.
  const adopted=row=>row.nativeBodyObserved && !row.resultError && row.fixtureListed===true;
  const phase=(state,kind)=>report.cases.find(row=>row.state===state&&row.kind===kind);
  report.invocationCyclePassed=['automatic','explicit'].every(kind=>adopted(phase('on',kind))&&!phase('off',kind).nativeBodyObserved
    &&phase('off',kind).fixtureListed===false&&adopted(phase('restored',kind)));
 }finally{
  if(!root.startsWith(fs.realpathSync.native(os.tmpdir())+path.sep)||!path.basename(root).startsWith('linger-live-cert-'))throw Error('Unexpected fixture cleanup target');
  try{fs.rmSync(root,{recursive:true,maxRetries:8,retryDelay:200});report.cleanupComplete=true;}catch(error){report.cleanupError=error.message;}
  fs.mkdirSync(path.dirname(path.resolve(output)),{recursive:true});fs.writeFileSync(output,JSON.stringify(report,null,2)+'\n');
  console.log(JSON.stringify(report,null,2));
  if(report.blockedReason||!report.cleanupComplete)process.exitCode=1;
 }
})().catch(error=>{console.error(error.message);process.exitCode=1;});
