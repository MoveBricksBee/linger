// ACP handshake, empty creation and same-model setting; submits no AI prompt.
'use strict';
const {spawn,execFile}=require('node:child_process');
const readline=require('node:readline');
const path=require('node:path');
const child=spawn('kiro-cli',['acp','--agent','linger-acp'],{cwd:path.join(__dirname,'..'),windowsHide:true,stdio:['pipe','pipe','pipe']});
const pending=new Map();let next=1,created='';
readline.createInterface({input:child.stdout}).on('line',line=>{let value;try{value=JSON.parse(line)}catch{return}
 if(value.id!=null&&pending.has(value.id)){const slot=pending.get(value.id);pending.delete(value.id);clearTimeout(slot.timer);value.error?slot.reject(Error(value.error.message||'ACP request rejected')):slot.resolve(value.result);}
 else if(value.id!=null&&value.method)child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:value.id,error:{code:-32601,message:'Probe does not execute host operations'}})+'\n');});
child.stderr.resume();
child.on('error',error=>{for(const slot of pending.values()){clearTimeout(slot.timer);slot.reject(error)}pending.clear();});
function rpc(method,params){const id=next++;return new Promise((resolve,reject)=>{const timer=setTimeout(()=>{pending.delete(id);reject(Error(method+' timed out'))},20000);pending.set(id,{resolve,reject,timer});child.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params})+'\n');});}
(async()=>{try{
 await rpc('initialize',{protocolVersion:1,clientCapabilities:{fs:{readTextFile:false,writeTextFile:false},terminal:false},clientInfo:{name:'linger-readonly-probe',version:'1'}});
 const session=await rpc('session/new',{cwd:path.join(__dirname,'..'),mcpServers:[]});created=session.sessionId||'';
 const rows=session.models?.availableModels||[];const model=session.models?.currentModelId||rows[0]?.modelId;
 if(!created||!model)throw Error('ACP did not return a real session and model');
 await rpc('session/set_model',{sessionId:created,modelId:model});
 console.log(JSON.stringify({ok:true,emptySessionCreated:true,models:rows.length,sameModelApplied:true,promptsSent:0}));
}catch(error){console.error(JSON.stringify({ok:false,error:error.message,promptsSent:0}));process.exitCode=1;}
finally{child.stdin.end();child.kill();if(/^[a-f0-9-]{36}$/i.test(created))await new Promise(resolve=>execFile('kiro-cli',['chat','--agent-engine','v2','--delete-session',created,'--session-source','v2'],{windowsHide:true,timeout:10000},()=>resolve()));}})();
