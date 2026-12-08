// Actual shipped MCP bridge in a virtual transport; no model or app connection.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),vm=require('node:vm'),{EventEmitter}=require('node:events');
const source=fs.readFileSync(path.join(__dirname,'../src-tauri/resources/mcp/linger_mcp_bridge.js'),'utf8');
function fixture(){
 const stdin=new EventEmitter();stdin.resume=()=>{};const timers=new Set(),frames=[];
 const context=vm.createContext({Buffer,require(name){if(name==='fs')return{readFileSync:()=> '1',statSync:()=>({isDirectory:()=>true})};if(name==='net')return{connect:()=>{const s=new EventEmitter();s.unref=()=>{};return s;}};return require(name);},process:{env:{},pid:123,cwd:()=>'/fixture',stdin,stdout:{write(){}},stderr:{write(){}}},setTimeout(fn,ms){const t={fn,ms};timers.add(t);return t;},clearTimeout(t){timers.delete(t);},setInterval(){},clearInterval(){}});
 vm.runInContext(source,context);vm.runInContext(`handleInitialize({clientInfo:{name:'codex'}});WaitLink.prototype.attachSocket=function(){};
 var report={protocolVersion:1,reportId:'report-1',goalId:'goal',requirementRevision:2,generation:7,stepId:'step',status:'continue',summary:'done',evidence:[]};
 var args={sessionId:'chatgpt-one',followups:[],executionReport:report};var link=WaitLink.open(args,'same text',{rpcId:901});`,context);
 const link=context.link;link.connected=true;link.socket={writable:true,write(){},destroy(){},end(s){frames.push(JSON.parse(s));}};
 return{context,link,frames};
}
(async()=>{
 const f=fixture(),schema=JSON.parse(vm.runInContext('JSON.stringify(TOOL_DEFINITION.inputSchema)',f.context));
 assert.equal(schema.properties.executionReport.properties.protocolVersion.enum[0],1);assert.equal(schema.properties.executionReport.additionalProperties,false);
 assert.deepEqual(schema.properties.executionReport.properties.protocolVersion.enum,[1,2]);
 assert.ok(schema.properties.executionReport.properties.acceptancePlan.required.includes('criteria'));
 assert.equal(f.link.hello.payload.autonomyReportVersion,2);assert.equal(f.link.waitFrame.payload.autonomyReportVersion,2);
 assert.equal(f.link.hello.payload.autonomyProtocolVersion,1);assert.equal(f.link.waitFrame.payload.executionReport.reportId,'report-1');
 const pending=f.link.attach({});const control={protocolVersion:1,kind:'controller',goalId:'goal',requirementRevision:2,generation:7,directive:'continue',text:'advance current step'};
 f.link.onFrame({type:'resolveChecked',payload:{requestId:f.link.requestId,sessionId:'chatgpt-one',receiptId:'receipt',controller:control}});
 const result=await pending;assert.equal(result.kind,'controller');assert.equal(result.controller.directive,'continue');assert.equal(result.text,'');assert.equal(f.frames[0].payload.accepted,true);
 const bad=fixture(),badPending=bad.link.attach({});bad.link.onFrame({type:'resolveChecked',payload:{requestId:bad.link.requestId,sessionId:'chatgpt-one',receiptId:'receipt',controller:{...control,generation:6}}});
 assert.equal(bad.frames[0].payload.accepted,false);assert.match((await badPending).text,/__WAIT_SUPERSEDED__/);
 const renew=fixture(),first=renew.link.attach({});renew.link.handBack();await first;
 assert.equal(vm.runInContext('findRenewableLink(args,"same text")===link',renew.context),true);
 assert.equal(vm.runInContext('findRenewableLink({...args,executionReport:{...report,reportId:"report-2"}},"same text")===null',renew.context),true,'same text with a new report is a new call');
 console.log('PASS: v1 schema, exact typed receipt, stale generation rejected, same-report renewal and new-report separation');
})().catch(e=>{console.error(e);process.exitCode=1;});
