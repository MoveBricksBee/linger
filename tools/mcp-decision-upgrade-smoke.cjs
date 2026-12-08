// A real existing stdio process survives the disk upgrade, then reconnects.
// No production bridge, native client, credentials or model is contacted.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),os=require('node:os'),path=require('node:path'),cp=require('node:child_process'),readline=require('node:readline');
const dir=fs.mkdtempSync(path.join(os.tmpdir(),'linger-decision-upgrade-')),file=path.join(dir,'bridge.js'),port=path.join(dir,'port');fs.writeFileSync(port,'1');
const old=`const rl=require('node:readline').createInterface({input:process.stdin});let held;const send=(id,result)=>console.log(JSON.stringify({jsonrpc:'2.0',id,result}));rl.on('line',line=>{const r=JSON.parse(line);if(r.method==='initialize')send(r.id,{serverInfo:{version:'0.1.0'}});if(r.method==='tools/list')send(r.id,{tools:[{name:'wait_for_user_input',inputSchema:{properties:{message:{type:'string'}}}}]});if(r.method==='tools/call')held=r.id;if(r.method==='fixture.resolve'){send(held,{content:[{type:'text',text:'existing wait preserved'}]});send(r.id,{});}});`;
function client(){const child=cp.spawn(process.execPath,[file],{cwd:dir,env:{...process.env,LINGER_BRIDGE_PORT_FILE:port},windowsHide:true,stdio:['pipe','pipe','ignore']}),pending=new Map(),notifications=[];let next=0;
 readline.createInterface({input:child.stdout}).on('line',line=>{const r=JSON.parse(line);if(r.id===undefined){notifications.push(r);return;}const p=pending.get(r.id);if(p){clearTimeout(p.timer);pending.delete(r.id);r.error?p.reject(Error(r.error.message)):p.resolve(r.result);}});
 return {child,notifications,notify(method){child.stdin.write(JSON.stringify({jsonrpc:'2.0',method,params:{}})+'\n');},call(method,params={}){return new Promise((resolve,reject)=>{const id=++next,timer=setTimeout(()=>reject(Error('timeout '+method)),10000);pending.set(id,{resolve,reject,timer});child.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params})+'\n');});},async stop(){child.stdin.end();if(child.exitCode===null)await new Promise(resolve=>{child.once('exit',resolve);const t=setTimeout(()=>child.kill(),2000);t.unref();});}};
}
(async()=>{let before,after;try{
 fs.writeFileSync(file,old);before=client();assert.equal((await before.call('initialize')).serverInfo.version,'0.1.0');const held=before.call('tools/call',{name:'wait_for_user_input',arguments:{message:'old text'}});
 const temp=file+'.tmp';fs.copyFileSync('src-tauri/resources/mcp/linger_mcp_bridge.js',temp);fs.renameSync(temp,file);
 assert.equal((await before.call('tools/list')).tools[0].inputSchema.properties.decision,undefined,'On-disk replacement must not be reported as a live process upgrade');
 await before.call('fixture.resolve');assert.equal((await held).content[0].text,'existing wait preserved');await before.stop();before=null;
 after=client();assert.equal((await after.call('initialize',{clientInfo:{name:'cached-host-fixture'}})).serverInfo.version,'0.2.0');after.notify('notifications/initialized');const tools=await after.call('tools/list');assert.ok(tools.tools[0].inputSchema.properties.decision);assert.ok(after.notifications.some(n=>n.method==='notifications/tools/list_changed'));
 console.log('PASS: existing old process/wait survives atomic disk upgrade; reconnect advertises 0.2.0, fresh decision schema and cache refresh notification.');
 }finally{if(before)await before.stop();if(after)await after.stop();const target=fs.realpathSync(dir),tempRoot=fs.realpathSync(os.tmpdir());if(path.dirname(target)!==tempRoot||!path.basename(target).startsWith('linger-decision-upgrade-'))throw Error('Unexpected fixture cleanup path');fs.rmSync(target,{recursive:true,force:true});}
})().catch(error=>{console.error(error);process.exitCode=1});
