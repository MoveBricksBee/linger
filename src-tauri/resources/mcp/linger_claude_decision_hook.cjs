// Claude's native PermissionRequest / AskUserQuestion host. Never auto-approves.
// Official contract: https://code.claude.com/docs/en/hooks
'use strict';
const {spawn}=require('node:child_process');
const path=require('node:path'),crypto=require('node:crypto');
function translate(event){
 const type=event.hook_event_name;
 if(type!=='PermissionRequest'&&!(type==='PreToolUse'&&event.tool_name==='AskUserQuestion'))return null;
 if(typeof event.session_id!=='string'||!event.session_id)throw Error('Hook session identity missing');
 const input=event.tool_input||{},ask=type==='PreToolUse';
 const questions=ask?(input.questions||[]).map((q,i)=>({id:String(i),prompt:q.question,selectionMode:q.multiSelect?'multiple':'single',allowCustomText:true,required:true,
   options:(q.options||[]).map((o,n)=>({id:String(n),label:o.label,description:o.description||''}))})):
   [{id:'permission',prompt:'是否允许这次操作？',selectionMode:'single',allowCustomText:false,required:true,options:[{id:'allow',label:'允许一次'},{id:'deny',label:'拒绝'}]}];
 if(!questions.length)throw Error('Hook questions missing');
 const key=crypto.createHash('sha256').update(JSON.stringify([event.session_id,event.tool_use_id||'',event.tool_name,input])).digest('hex');
 return {message:ask?'Claude 需要你的回答':`Claude 请求授权：${event.tool_name}\n${JSON.stringify(input,null,2)}`,followups:[],sessionId:'claude-hook-'+crypto.createHash('sha256').update(event.session_id).digest('hex'),
   decision:{schemaVersion:1,decisionId:key,title:ask?'Claude 需要你的决策':'Claude 操作授权',allowReject:true,questions}};
}
function nativeAnswer(event,result){
 if(!result||!['accept','reject'].includes(result.action))throw Error('No explicit user decision');
 if(event.hook_event_name==='PermissionRequest'){
   const row=result.answers?.find(a=>a.questionId==='permission');
   const allow=result.action==='accept'&&row?.selectedOptionIds?.length===1&&row.selectedOptionIds[0]==='allow';
   return {hookSpecificOutput:{hookEventName:'PermissionRequest',decision:{behavior:allow?'allow':'deny'}}};
 }
 if(result.action!=='accept')return {hookSpecificOutput:{hookEventName:'PreToolUse',permissionDecision:'deny',permissionDecisionReason:'用户在 Linger 跳过此问题'}};
 const answers={};
 for(const [i,q]of event.tool_input.questions.entries()){
   const row=result.answers?.find(a=>a.questionId===String(i));if(!row)throw Error('Incomplete hook answer');
   const ids=row.selectedOptionIds||[];if(ids.some(id=>!/^[0-9]+$/.test(id)||!q.options?.[Number(id)]))throw Error('Unknown hook option');
   const text=String(row.freeformText||'').trim()||ids.map(id=>q.options[Number(id)].label).join(', ');if(!text)throw Error('Empty hook answer');
   answers[q.question]=text;
 }
 return {hookSpecificOutput:{hookEventName:'PreToolUse',permissionDecision:'allow',updatedInput:{...event.tool_input,answers}}};
}
async function decide(event){
 const args=translate(event);if(!args)return {};
 const bridge=process.env.LINGER_DECISION_BRIDGE||path.join(__dirname,'linger_mcp_bridge.js');
 const child=spawn(process.execPath,[bridge],{cwd:event.cwd||process.cwd(),env:{...process.env,LINGER_CLIENT_ENGINE:'claude'},stdio:['pipe','pipe','pipe'],windowsHide:true});
 let seq=0,buffer='',pending=new Map();
 const call=(method,params)=>new Promise((resolve,reject)=>{const id=++seq;pending.set(id,{resolve,reject});child.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params})+'\n');});
 child.stdout.on('data',data=>{buffer+=data;if(buffer.length>4*1024*1024){child.kill();return;}let at;while((at=buffer.indexOf('\n'))>=0){const line=buffer.slice(0,at);buffer=buffer.slice(at+1);try{const message=JSON.parse(line);const request=pending.get(message.id);if(!request)continue;pending.delete(message.id);message.error?request.reject(Error(message.error.message)):request.resolve(message.result);}catch{}}});
 child.stderr.on('data',()=>{});
 const fail=()=>{for(const p of pending.values())p.reject(Error('Linger hook bridge disconnected'));pending.clear();};child.on('error',fail);child.on('exit',fail);
 const timer=setTimeout(()=>{fail();child.kill();},59*60*1000);
 try{
   await call('initialize',{protocolVersion:'2025-06-18',capabilities:{},clientInfo:{name:'claude-linger-hook',version:'1'}});
   child.stdin.write(JSON.stringify({jsonrpc:'2.0',method:'notifications/initialized'})+'\n');
   for(;;){const result=await call('tools/call',{name:'wait_for_user_input',arguments:args});const data=result.structuredContent;
     if(data?.renew||data?.text?.startsWith('__TIMEOUT_RENEW__'))continue;
     if(result.isError)throw Error('Decision bridge rejected request');
     return nativeAnswer(event,data?.decisionResponse);
   }
 }finally{clearTimeout(timer);child.stdin.end();child.kill();}
}
function runStdin(){let input='';process.stdin.on('data',part=>{input+=part;if(input.length>1024*1024){process.exitCode=1;process.stdin.destroy();}});process.stdin.on('end',async()=>{try{const result=await decide(JSON.parse(input));process.stdout.write(JSON.stringify(result)+'\n');}catch{process.stderr.write('Linger decision unavailable; native prompt remains responsible.\n');process.exitCode=1;}});}

module.exports={translate,nativeAnswer,decide,runStdin};
if(require.main===module)runStdin();
