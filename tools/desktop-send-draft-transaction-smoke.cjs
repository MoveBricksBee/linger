// Exercise the actual desktop send handler across delayed IPC and session changes.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),vm=require('node:vm');
const source=fs.readFileSync(path.join(__dirname,'../frontend/assets/AppShell-BD2qs8dX.js'),'utf8');
const start=source.indexOf('onSubmit: async (_0x91e0da, _0x262f0a) => {');
const end=source.indexOf('\n        onClearMessages:',start);
assert.ok(start>0&&end>start);
const handler=source.slice(start+'onSubmit: '.length,end).trim().replace(/,$/,'');
(async()=>{
  const failures=[],passed=[];
  for(const result of ['accepted','busy','rejected','unknown'])for(const change of ['switch','edit','empty']){
    let release,reject;const queued=[];
    const original={draft:'original question',images:[{name:'original.png',data:'b2xk'}],html:'original question'};
    const newer={draft:'new draft',images:[{name:'new.png',data:'bmV3'}],html:'new draft'};
    let current=structuredClone(original);
    const store={active_session_id:'A',sessions:[{id:'A',platform:'chatgpt'}],session_runtime_statuses:{},outbox_by_session:{},
      submitReplyPayload:()=>new Promise((ok,no)=>{release=ok;reject=no;})};
    const box={getState:()=>structuredClone(current),setState:s=>{current=structuredClone(s);}};
    const g={_0x81d9c1:store,_0x9a0171:{submitting:{value:false}},_0x10d816:{value:box},
      _0x2eff87:x=>x,_0x5dcb0a(){},document:{querySelector:()=>null},window:{},
      lingerSessionSendsDirectly:()=>true,lingerNewDeliveryId:()=> 'original-delivery',lingerComposerShouldQueue:()=>false,
      lingerFrontForSession:()=>null,lingerSessionIsGrok:()=>false,lingerSessionIsChatgpt:()=>true,
      lingerSessionIsAcpCli:()=>false,lingerSessionIsAntigravity:()=>false,
      lingerDeliveryUnknown:e=>String(e).includes('delivery_unknown'),
      lingerQueueComposerSend:(_store,sessionId,text,images,deliveryId,deliveryUnknown,sendError)=>{
        queued.push({sessionId,text,images,deliveryId,deliveryUnknown,sendError});return true;
      },
    };
    Object.defineProperty(g._0x9a0171,'draft',{get:()=>current.draft,set:value=>{current.draft=value;}});
    vm.createContext(g);const submit=vm.runInContext('('+handler+')',g);
    const pending=submit({text:original.draft,images:original.images},()=>{current={draft:'',images:[],html:''};});
    if(change!=='empty')current=structuredClone(newer);
    if(change==='switch')store.active_session_id='B';
    if(result==='rejected')reject(Error('fixture refusal'));
    else if(result==='unknown')reject(Error('[delivery_unknown] fixture lost response'));
    else release(result==='accepted');
    await pending;
    try{
      assert.deepEqual(current,change==='empty'&&result==='rejected'?original:change==='empty'?{draft:'',images:[],html:''}:newer);
      if(result==='rejected'&&change!=='empty'){assert.equal(queued.length,1);assert.equal(queued[0].sessionId,'A');assert.ok(queued[0].sendError);}
      if(queued.length)assert.equal(queued[0].deliveryId,'original-delivery');
      passed.push(result+':'+change);
    }catch(error){failures.push({result,change,error:error.message});}
  }
  console.log(JSON.stringify({passed,failures}));assert.equal(failures.length,0);
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
