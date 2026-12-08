// Full-feed protocol: history, Unicode bodies, revisions, reconnect and reset.
'use strict';
const fs=require('node:fs'),path=require('node:path'),vm=require('node:vm'),assert=require('node:assert/strict');
const context=vm.createContext({setTimeout,clearTimeout});
vm.runInContext(fs.readFileSync(path.join(__dirname,'../frontend/assets/linger-chatgpt-mirror.js'),'utf8'),context);
const api=context.lingerChatgptMirror;
const wait=async test=>{const end=Date.now()+10000;while(!test()){if(Date.now()>end)throw Error('Completion deadline');await new Promise(r=>setTimeout(r,5));}};
const rows=new Map();let cursor=1,offline=false,changedDuringRead=false,warning='';
function put(n,text){rows.set('codex-item-row-'+n,{text,changed:cursor,step:{bubbleId:'codex-item-row-'+n,kind:'text',label:'回复',
  detail:Array.from(text).slice(0,600).join(''),createdAt:'2026-10-24T00:00:00Z',sequence:n,revision:'revision-'+cursor+'-'+n,
  facet:{type:'chatgpt',activity:'text',totalChars:Array.from(text).length}}});}
for(let n=0;n<601;n++)put(n,n===0?'甲🦅'.repeat(25000)+'ORIGINAL_END':'paragraph-'+n+'\n');
const transport=async q=>{
 if(offline)throw Error('fixture disconnected');
 if(q.kind==='native')return {cursor,reset:q.since>cursor,totalSteps:rows.size,warning,
   steps:Array.from(rows.values()).filter(r=>q.since===0||q.since>cursor||r.changed>q.since).map(r=>structuredClone(r.step)),removed:[]};
 const row=rows.get(q.bubbleId);assert.ok(row);
 if(q.bubbleId==='codex-item-row-0'&&q.offset===16000&&!changedDuringRead){
  changedDuringRead=true;cursor++;put(0,'乙🦅'.repeat(25000)+'REVISED_END');throw Error('content changed');
 }
 if(q.revision&&q.revision!==row.step.revision)throw Error('revision changed');
 const chars=Array.from(row.text),text=chars.slice(q.offset,q.offset+16000).join(''),next=q.offset+Array.from(text).length;
 return {text,nextOffset:next,totalChars:chars.length,revision:row.step.revision,done:next===chars.length};
};
(async()=>{
 const feed={openId:{value:'chatgpt-fixture'}},snap={composerId:feed.openId.value,seq:1,
  steps:Array.from(rows.values()).slice(-200).map(r=>r.step)};
 let latest;const publish=value=>{latest=value;};
 latest=api.completeFeed(feed,snap,transport,publish);
 await wait(()=>latest.steps.length===601&&!latest.completeness.loading&&!latest.completeness.error);
 assert.equal(latest.steps[0].detail,rows.get('codex-item-row-0').text,'A revision change restarts the whole 50,011-character body');
 assert.equal(latest.steps.at(-1).detail,'paragraph-600\n');
 assert.equal(new Set(latest.order).size,601);
 assert.ok(latest.steps.every((s,n)=>s.sequence===n),'Identical timestamps retain source order');
 await wait(()=>!feed.chatgptComplete.busy);
 offline=true;feed.chatgptComplete.wake();
 await wait(()=>!!latest.completeness.error);assert.match(latest.completeness.error,/disconnected/);
 assert.equal(latest.steps.length,601,'Disconnection keeps already verified history');
 offline=false;cursor++;put(0,'Old row corrected after reconnect\n');
 for(let n=601;n<1202;n++)put(n,'burst-'+n+'\n');
 await wait(()=>latest.steps.length===1202&&!latest.completeness.loading&&!latest.completeness.error);
 assert.equal(latest.steps[0].detail,'Old row corrected after reconnect\n');
 assert.equal(latest.steps.at(-1).detail,'burst-1201\n');
 assert.equal(new Set(latest.order).size,1202,'A burst larger than the live window has no hole or duplicate');
 await wait(()=>!feed.chatgptComplete.busy);
 rows.clear();cursor=1;put(0,'Replacement source\n');put(1,'Replacement end🦅');feed.chatgptComplete.wake();
 await wait(()=>latest.steps.length===2&&!latest.completeness.loading&&!latest.completeness.error);
 assert.equal(latest.steps[1].detail,'Replacement end🦅');
 await wait(()=>!feed.chatgptComplete.busy);warning='未识别的客户端事件：FutureVisibleItem';feed.chatgptComplete.wake();
 await wait(()=>latest.completeness.warning.includes('FutureVisibleItem'));
 assert.equal(latest.completeness.error,'','Unsupported events do not masquerade as transport failures');
 assert.equal(latest.completeness.loading,false);
 assert.equal(latest.steps.length,2,'Unsupported source events surface an explicit warning while retaining verified records');
 // Reject a server claiming done before the advertised character count.
 await assert.rejects(api.fullBody(async()=>({text:'short',nextOffset:5,totalChars:100,done:true,revision:'x'}),'x','y'),/完整/);
 // The same body reader is used by expanded command output, without a 32K cap.
 const output='命令输出🦅\n'.repeat(20000)+'OUTPUT_END';
 const result=await api.fullBody(async q=>{const chars=Array.from(output),part=chars.slice(q.offset,q.offset+16000).join('');return {
  text:part,nextOffset:q.offset+Array.from(part).length,totalChars:chars.length,done:q.offset+Array.from(part).length===chars.length,revision:'output-v1'};},'x','command');
 assert.equal(result.text,output);
 feed.openId.value='';clearTimeout(feed.chatgptComplete.timer);
 console.log('PASS: 601-row backfill, 50K+ Unicode text/revision restart, disconnect/reconnect, 601-row burst, old-row update, source reset, truncated-page rejection and 100K+ output.');
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
