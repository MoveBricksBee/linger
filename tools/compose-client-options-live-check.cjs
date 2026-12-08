// Read-only parity check. No picker clicks, setters, prompts or viewport changes.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
(async () => {
  const port = Number(process.argv[2] || 9334);
  const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const target = targets.find(item => item.type === 'page' && item.url === 'app://-/index.html');
  if (!target) throw Error('Client main page is unavailable');
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve,reject) => { socket.onopen=resolve;socket.onerror=reject; });
  try {
    const source = fs.readFileSync(path.join(__dirname,'../src-tauri/src/platforms/chatgpt_desktop_ui.js'),'utf8');
    const expression = `(async()=>{
      const trigger=[...document.querySelectorAll('[data-codex-intelligence-trigger]')].find(node=>{
        const r=node.getBoundingClientRect();return r.width&&r.height&&!node.disabled;
      });
      if(!trigger)throw Error('No active model controls');
      const read=()=>{
        let fiber=trigger[Object.keys(trigger).find(key=>key.startsWith('__reactFiber'))],catalog,controls,intl;
        for(let depth=0;fiber&&depth<40;depth++,fiber=fiber.return){
          const props=fiber.memoizedProps;
          if(!catalog&&Array.isArray(props?.modelOptions))catalog=props;
          if(!controls&&Array.isArray(props?.powerSelections)&&typeof props?.onSelectPower==='function')controls=props;
          for(let dep=fiber.dependencies?.firstContext;!intl&&dep;dep=dep.next)if(typeof dep.memoizedValue?.formatMessage==='function')intl=dep.memoizedValue;
        }
        if(!catalog||!controls)throw Error('Client capability props unavailable');
        const text=value=>typeof value==='string'?value:intl?intl.formatMessage(value):value?.defaultMessage||'';
        const labels=Object.fromEntries([...trigger.querySelectorAll('[data-reasoning-effort]')].map(n=>[n.getAttribute('data-reasoning-effort'),n.textContent.trim()]));
        return {model:catalog.model,effort:catalog.reasoningEffort,tier:controls.selectedServiceTier??'standard',
          efforts:controls.powerSelections.filter(row=>row.model===catalog.model&&!row.isLocked&&!row.disabled).map(row=>({id:row.reasoningEffort,label:labels[row.reasoningEffort]||row.reasoningEffort})),
          speeds:(controls.serviceTierOptions||[]).filter(row=>!row.disabled&&!row.isLocked).map(row=>({value:row.value??'standard',label:text(row.label),description:row.description?text(row.description):''}))};
      };
      const before=read();const ui=${source};const catalog=await ui.models({readOnly:true});
      const row=catalog.models?.find(row=>row.id===before.model);
      return {before,after:read(),actual:{ok:catalog.ok,efforts:row?.efforts.map(({id,label})=>({id,label})),
        speeds:row?.params.find(def=>def.id==='serviceTier')?.values.map(({value,label,description})=>({value,label,description:description||''}))||[]}};
    })()`;
    const result = new Promise((resolve,reject) => {
      const timer=setTimeout(()=>reject(Error('Client read timeout')),10000);
      socket.onmessage=event=>{const result=JSON.parse(event.data);if(result.id===1){clearTimeout(timer);resolve(result);}};
    });
    socket.send(JSON.stringify({id:1,method:'Runtime.evaluate',params:{expression,returnByValue:true,awaitPromise:true}}));
    const reply=await result;
    if(reply.error||reply.result?.exceptionDetails)throw Error(JSON.stringify(reply.error||reply.result.exceptionDetails));
    const value=reply.result.result.value;
    assert.equal(value.actual.ok,true);
    assert.deepEqual(value.before,value.after,'Reading capabilities cannot change client selection');
    assert.deepEqual(value.actual.efforts,value.before.efforts,'Effort IDs, order and labels exactly match the client');
    assert.deepEqual(value.actual.speeds,value.before.speeds,'Speed IDs, order, labels and descriptions exactly match the client');
    console.log(JSON.stringify({passed:true,efforts:value.actual.efforts,speeds:value.actual.speeds,promptsSent:0,settingsChanged:0}));
  } finally { socket.close(); }
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
