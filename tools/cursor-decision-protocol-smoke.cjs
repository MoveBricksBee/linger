// Real injected hook functions, isolated native services. No Cursor process.
'use strict';
const fs=require('node:fs'),vm=require('node:vm'),assert=require('node:assert/strict');
const source=fs.readFileSync('.linger-reference/cursor-patch.ps1','utf8');
const begin=source.indexOf('var __lingerPendingHot={}'),end=source.indexOf('n.__lingerAutoChatComposer=',begin);
assert(begin>0&&end>begin);
const handles=new Map(),calls=[];let reject=false;
const question=(id)=>({bubbleId:id,toolCallId:'native-'+id,clientSideTool:'ASK_QUESTION',params:{questions:[{id:'q',prompt:'Choose',options:['A','B']}]}});
handles.set('background',{data:{},pending:[question('head'),question('later')]});handles.set('subagent',{data:{},pending:[question('child')]});
const context={Date,console,__lingerComposerChatService:{},__lingerComposerDataService:{
 getHandleIfLoaded:id=>handles.get(id),isComposerRunning:()=>false,getPendingUserDecisionGroup:hd=>hd.pending,
 getToolFormer:hd=>({handleToolResult:async(frame,id)=>{if(reject)throw Error('original rejected');calls.push({frame,id,hd});hd.pending=hd.pending.filter(p=>p.bubbleId!==frame.toolCallId.replace('native-',''));}})
}};
vm.runInNewContext(source.slice(begin,end)+'\nglobalThis.fixture={project:__lingerLiveProjection,resolve:__lingerResolveDecision};',context);
(async()=>{
 const api=context.fixture;
 assert.equal(api.project({composerId:'background',lastUpdatedAt:1}).decisions.length,2,'Cold background requests are enumerated');
 assert.equal(api.project({composerId:'subagent',isSubagent:true,lastUpdatedAt:1}).pendingDecision.bubbleId,'child');
 const payload={composerId:'background',bubbleId:'later',kind:'ask_question',action:'accept',answers:[{questionId:'q',selectedOptionIds:['1'],freeformText:''}]};
 reject=true;await assert.rejects(()=>api.resolve(payload),/original rejected/);assert.equal(calls.length,0);
 reject=false;await api.resolve(payload);assert.equal(calls[0].id,'native-later');assert.equal(calls[0].hd,handles.get('background'));
 assert.equal(api.project({composerId:'background'}).pendingDecision.bubbleId,'head','Later request leaves the head intact');
 assert.equal((await api.resolve({...payload,composerId:'subagent'})).skipped,'stale');
 assert.equal(calls.length,1,'No guessed subagent callback');
 console.log('PASS: Cursor cold/background/subagent handles, full queue, exact callback, awaited native rejection and stale isolation (fixture only).');
})().catch(error=>{console.error(error);process.exitCode=1;});
