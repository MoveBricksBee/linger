// Native-shaped metadata fixture. Model prompts are deliberately unsupported.
'use strict';
const readline=require('node:readline');
const models=[['default','Default (recommended)'],['sonnet','Sonnet 4.6'],['sonnet[1m]','Sonnet 4.6 (1M context)'],['haiku','Haiku 4.5']];
const sessions=new Map();let sequence=0;
function options(state){
  const rows=[{id:'model',name:'Model',category:'model',type:'select',currentValue:state.model,options:models.map(([value,name])=>({value,name}))}];
  if(state.model!=='haiku')rows.push({id:'effort',name:'Effort',category:'thought_level',type:'select',currentValue:state.effort,
    options:(state.model==='default'?['default','low','medium','high','xhigh','max']:['default','low','medium','high','max']).map(value=>({value,name:value[0].toUpperCase()+value.slice(1)}))});
  if(state.model==='default')rows.push({id:'fast',name:'Fast mode',description:'Faster responses on supported models',category:'model_config',type:'select',currentValue:state.fast,options:[{value:'on',name:'On'},{value:'off',name:'Off'}]});
  return rows;
}
readline.createInterface({input:process.stdin}).on('line',line=>{
  let request;try{request=JSON.parse(line)}catch{return;}
  const {id,method,params={}}=request;let result,error;
  if(method==='initialize')result={protocolVersion:1,agentCapabilities:{}};
  else if(method==='session/new'){
    const sessionId='fixture-'+(++sequence),state={model:'default',effort:'default',fast:'off'};sessions.set(sessionId,state);
    result={sessionId,modes:{currentModeId:'default',availableModes:[{id:'default',name:'Manual'},{id:'plan',name:'Plan'}]},configOptions:options(state)};
  }else if(method==='session/set_config_option'){
    const state=sessions.get(params.sessionId),option=state&&options(state).find(row=>row.id===params.configId);
    if(!option?.options.some(row=>row.value===params.value))error={code:-32602,message:'Unsupported native setting'};
    else{state[params.configId]=params.value;if(params.configId==='model'){state.effort='default';state.fast='off';}result={configOptions:options(state)};}
  }else if(method==='session/set_mode')result={};
  else error={code:-32601,message:'Fixture allows metadata and settings only; model prompts are forbidden'};
  if(id!=null)process.stdout.write(JSON.stringify({jsonrpc:'2.0',id,...(error?{error}:{result})})+'\n');
});
