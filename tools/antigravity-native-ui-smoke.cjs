'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm');
const code=fs.readFileSync(require('node:path').join(__dirname,'../src-tauri/src/platforms/antigravity_desktop_ui.js'),'utf8');
const threadA='aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee',threadB='11111111-2222-3333-4444-555555555555';
const location={pathname:'/c/'+threadA,href:'https://fixture/c/'+threadA+'?section=project-one'};
const editor={innerText:'',getBoundingClientRect:()=>({width:400,height:100})};
const props={selectedModel:null,modelOptions:[{value:1,label:'Model A',disabled:false,quotaInfo:{remainingFraction:1,resetTime:{seconds:1793150000n}}},{value:2,label:'Model B',disabled:false,quotaInfo:{remainingFraction:0}},{value:3,label:'Disabled',disabled:true}],setSelectedModel(row){this.selectedModel=row;},userStatus:{userTier:{name:'Test plan'}}};
props.selectedModel=props.modelOptions[0];
const button={__reactFiberFixture:{memoizedProps:props},getBoundingClientRect:()=>({width:100,height:30})};
let busy=false,sidebarBusy=false,quotaCard=null,latestUserMessage=null;
const currentStop={getBoundingClientRect:()=>({width:30,height:30}),closest:()=>null};
const sidebarStop={getBoundingClientRect:()=>({width:30,height:30}),closest:()=>({dataset:{testid:'conversation-row-sidebar'}})};
const link={getAttribute:()=> '/?section=project-one',click(){location.pathname='/';location.href='https://fixture/?section=project-one';busy=false;}};
const otherLink={getAttribute:()=> '/c/'+threadB,click(){location.pathname='/c/'+threadB;location.href='https://fixture/c/'+threadB+'?section=project-two';busy=false;}};
let sendClicks=0;const sendButton={disabled:false,getBoundingClientRect:()=>({width:30,height:30}),click(){sendClicks++}};
const document={body:{innerText:''},querySelector:s=>s==='[data-testid="input-box-notification-card"]'?quotaCard:s==='button[aria-label="Send message"]'?sendButton:s.startsWith('button[aria-label^=')?button:null,querySelectorAll:s=>s==='[contenteditable="true"]'?[editor]:s.startsWith('button[aria-label=')?[...(busy?[currentStop]:[]),...(sidebarBusy?[sidebarStop]:[])]:s==='a[href]'?[link,otherLink]:s==='[data-testid="conversation-view"] [data-testid="user-message-content"]'&&latestUserMessage?[latestUserMessage]:[]};
const ui=vm.runInNewContext(code,{document,location,URL,setTimeout:()=>{throw Error("Native timers must not be used")},Promise});
function registryFixture(projects) {
 let href='https://fixture/c/'+threadA+'?section=other-project';
 const location={get href(){return href},set href(value){href=new URL(value,href).href},get pathname(){return new URL(href).pathname}};
 const store={getState:()=>({sidebarProjects:{enabled:true,projects}})};
 const sidebar={__reactFiberFixture:{dependencies:{firstContext:{memoizedValue:{store}}}}};
 const input={innerText:'',getBoundingClientRect:()=>({width:300,height:80})};
 const document={querySelector:s=>s==='[data-testid="conversation-list-sidebar"]'?sidebar:null,
  querySelectorAll:s=>s==='[contenteditable="true"]'?[input]:[],body:{innerText:''}};
 return {ui:vm.runInNewContext(code,{document,location,URL}),location,input,projects};
}
// Use the actual two selectors and make non-target clicks fail the fixture.
function checkStopControls() {
 const modern='button[data-testid="input-cancel-button"]', legacy='button[aria-label="Stop execution"]';
 let clicks=0, buttons=[], viewCount=1;
 const rect=()=>({width:20,height:20});
 const make=(selectors,{hidden=false,disabled=false,sidebar=false}={})=>({
  selectors,getBoundingClientRect:()=>hidden?{width:0,height:0}:rect(),
  matches:()=>disabled,closest:s=>sidebar&&s.includes('conversation-row-sidebar')?{}:null,
  click(){assert.equal(sidebar,false);clicks++;}
 });
 const pick=s=>buttons.filter(b=>b.selectors.includes(s));
 const view={getBoundingClientRect:rect,querySelectorAll:pick};
 const stopDocument={
  querySelector:s=>s.startsWith('button[aria-label^=')?button:null,
  querySelectorAll:s=>s==='[data-testid="conversation-view"]'?Array(viewCount).fill(view):pick(s)
 };
 const native=vm.runInNewContext(code,{document:stopDocument,location:{pathname:'/c/'+threadA}});
 for(const selectors of [[modern],[legacy],[modern,legacy]]) {
  buttons=[make(selectors)];
  assert.equal(native.status().busy,true);
  assert.equal(native.stopLegacy({threadId:threadA}),true);
 }
 buttons=[make([legacy],{sidebar:true})];
 assert.equal(native.status().busy,false);
 assert.equal(native.stopLegacy({threadId:threadA}),false);
 buttons=[];assert.equal(native.stopLegacy({threadId:threadA}),false);
 buttons=[make([modern],{disabled:true}),make([legacy],{hidden:true})];
 assert.equal(native.stopLegacy({threadId:threadA}),false);
 buttons=[make([modern]),make([legacy])];
 assert.equal(native.stopLegacy({threadId:threadA}),false);
 buttons=[make([modern])];
 assert.equal(native.stopLegacy({threadId:threadB}),false);
 assert.equal(native.stopLegacy({threadId:threadA,expectedClientAccount:'another-account'}),false);
 viewCount=2;assert.equal(native.stopLegacy({threadId:threadA}),false);
 assert.equal(clicks,3);
}
checkStopControls();
(async()=>{
 editor.innerText='preserved image prompt';assert.equal(ui.status().draft,editor.innerText);editor.innerText='';
 document.body.innerText='A previous response quoted Insufficient AI Credits';
 assert.equal(ui.sendFailure(),'','history is not a current send error');
 quotaCard={innerText:'Insufficient AI Credits\nYou need at least 50 AI Credits',getBoundingClientRect:()=>({width:400,height:100})};
 assert.match(ui.sendFailure(),/额度不足.*消息未发送/);
 assert.match(ui.sendFailure({threadId:threadA,text:''}),/额度不足/);
 assert.equal(ui.sendFailure({threadId:threadB,text:''}),'','another thread notification cannot prove rejection');
 assert.equal(ui.sendFailure({threadId:threadA,text:'changed draft'}),'','changed draft cannot prove rejection of the submitted prompt');
 quotaCard.getBoundingClientRect=()=>({width:0,height:0});assert.equal(ui.sendFailure(),'','hidden notification is not authoritative');
 quotaCard=null;document.body.innerText='';
 // Sidebar Stop controls belong to other conversations, including MCP waits.
 // A fresh project home must stay idle even when those controls are visible.
 location.pathname='/';location.href='https://fixture/?section=project-one';sidebarBusy=true;
 assert.equal(ui.status().busy,false,'visible sidebar Stop must not mark a fresh composer busy');
 const idleHome=ui.prepare({projectIds:['project-one'],text:'sidebar regression'});
 assert.equal(ui.prepared(idleHome),true,'sidebar activity must not hold a fresh draft in the outbox');
 assert.equal(ui.models().busy,false);await ui.selectModel('1');
 editor.innerText='sidebar regression';ui.send(idleHome);assert.equal(sendClicks,1);editor.innerText='';sendClicks=0;
 busy=true;assert.equal(ui.status().busy,true,'a real composer Stop must still block while sidebar controls exist');
 assert.equal(ui.prepared(idleHome),false);assert.throws(()=>ui.prepare({projectIds:['project-one']}),/正在回复/);
 assert.throws(()=>ui.selectModel('2'));editor.innerText='sidebar regression';assert.throws(()=>ui.send(idleHome));assert.equal(sendClicks,0);editor.innerText='';
 busy=false;sidebarBusy=false;location.pathname='/c/'+threadA;location.href='https://fixture/c/'+threadA+'?section=project-one';
 busy=true;
 assert.equal(ui.status().threadId,threadA);assert.equal(ui.status().busy,true);
 const savedFiber=button.__reactFiberFixture;delete button.__reactFiberFixture;
 assert.equal(ui.status().busy,true,'runtime liveness must not depend on the model picker mounting');
 button.__reactFiberFixture=savedFiber;busy=false;
 assert.equal(ui.status().busy,false);
 // Another running thread must not block navigation to an independent target.
 busy=true;
 assert.throws(()=>ui.prepare({threadId:threadA,text:'same-thread'}),/正在回复/);
 const independent=ui.prepare({threadId:threadB,text:'other-thread'});
 assert.equal(ui.prepared(independent),false,'source page is not the destination');
 assert.equal(location.pathname,'/c/'+threadA,'preparation must not navigate');
 ui.navigate(independent);
 assert.equal(location.pathname,'/c/'+threadB);
 assert.equal(ui.prepared(independent),true,'idle target can receive while source runs');
 busy=true;assert.equal(ui.prepared(independent),false,'target becoming busy still queues');
 editor.innerText='other-thread';assert.throws(()=>ui.send(independent));assert.equal(sendClicks,0);editor.innerText='';
 // A stale navigation token must not leave the now-running destination.
 assert.throws(()=>ui.navigate({...independent,navigateHref:'/?section=project-one'}),/正在回复/);
 location.pathname='/c/'+threadA;location.href='https://fixture/c/'+threadA+'?section=project-one';
 const newDuringRun=ui.prepare({projectThreads:[threadA],text:'new-thread'});
 ui.navigate(newDuringRun);assert.equal(location.pathname,'/');assert.ok(ui.prepared(newDuringRun));
 location.pathname='/c/'+threadA;location.href='https://fixture/c/'+threadA+'?section=project-one';busy=false;
 const emptyProject={id:'empty-project',name:'activation-code-admin',folderUris:['file:///c%3A/work/activation-code-admin']};
 const empty=registryFixture([emptyProject]);
 const emptyTarget=empty.ui.prepare({workspace:'C:\\work\\ACTIVATION-code-admin\\',projectThreads:[],projectIds:[],text:'first message'});
 assert.equal(emptyTarget.expectedSection,'empty-project','native registry must find a project with no conversation history');
 assert.equal(empty.location.pathname,'/c/'+threadA,'prepare must be read-only');
 assert.equal(empty.ui.prepared(emptyTarget),false);
 empty.input.innerText='new user draft';assert.throws(()=>empty.ui.navigate(emptyTarget),/未发送内容/);assert.equal(empty.location.pathname,'/c/'+threadA);empty.input.innerText='';
 empty.ui.navigate(emptyTarget);assert.equal(empty.location.pathname,'/');assert.equal(new URL(empty.location.href).searchParams.get('section'),'empty-project');assert.ok(empty.ui.prepared(emptyTarget),'hidden project link may load a verified native project route');
 assert.throws(()=>empty.ui.prepare({workspace:'C:/another/activation-code-admin',projectIds:['empty-project']}),/添加此目录/,'same name or stale history cannot select the wrong workspace');
 assert.throws(()=>empty.ui.prepare({workspace:'C:/work/missing',projectThreads:[threadA]}),/C:\/work\/missing/,'missing project includes its exact directory');
 assert.throws(()=>empty.ui.prepare({workspace:'C:/work/activation-code-admin/child'}),/未找到/,'parent project is not an exact directory match');
 const escaped=registryFixture([{id:'encoded-project',folderUris:['file:///C%3A/work/%E9%A1%B9%E7%9B%AE%20%25code']}]);
 assert.equal(escaped.ui.prepare({workspace:'c:/work/项目 %code'}).expectedSection,'encoded-project');
 const posix=registryFixture([{id:'posix',folderUris:['file:///Users/dev/Project/']}]);
 assert.equal(posix.ui.prepare({workspace:'/Users/dev/Project'}).expectedSection,'posix');
 assert.throws(()=>posix.ui.prepare({workspace:'/Users/dev/project'}),/未找到/,'POSIX paths are case sensitive');
 const unc=registryFixture([{id:'unc',folderUris:['file://server/share/project']}]);
 assert.equal(unc.ui.prepare({workspace:'\\\\SERVER\\SHARE\\project\\'}).expectedSection,'unc');
 const duplicates=registryFixture([emptyProject,{...emptyProject,id:'duplicate-project'}]);
 assert.throws(()=>duplicates.ui.prepare({workspace:'C:/work/activation-code-admin'}),/多个 Antigravity 项目/,'ambiguous native projects must not be guessed');
 empty.projects.length=0;
 assert.throws(()=>empty.ui.navigate({...emptyTarget,navigateHref:'/?section=empty-project'}),/已移除/);
 assert.throws(()=>empty.ui.navigate({...emptyTarget,navigateHref:'https://unrelated.invalid/'}),/导航已失效/);
 const sendTarget={threadId:threadA,text:'fixture prompt'};
 assert.throws(()=>ui.send());editor.innerText='fixture prompt';ui.send(sendTarget);assert.equal(sendClicks,1);
 sendButton.disabled=true;assert.throws(()=>ui.send(sendTarget));sendButton.disabled=false;
 // A user can navigate or edit after the host's last target/text check.
 location.pathname='/c/'+threadB;location.href='https://fixture/c/'+threadB+'?section=project-two';editor.innerText='unrelated user draft';
 assert.throws(()=>ui.send(sendTarget));assert.equal(sendClicks,1);assert.equal(editor.innerText,'unrelated user draft');
 location.pathname='/c/'+threadA;location.href='https://fixture/c/'+threadA+'?section=project-one';
 assert.throws(()=>ui.send(sendTarget));assert.equal(sendClicks,1);assert.equal(editor.innerText,'unrelated user draft');editor.innerText='';
 const snapshot=ui.models();assert.equal(snapshot.models[0].usedPercent,0);assert.equal(snapshot.models[1].usedPercent,100);assert.equal(snapshot.models[2].usedPercent,null);assert.equal(snapshot.models[0].resetsAt,1793150000);
 await ui.selectModel('2');assert.equal(ui.models().model,'2');
 assert.throws(()=>ui.selectModel('3'));assert.equal(ui.models().model,'2');
 busy=true;assert.throws(()=>ui.prepare({threadId:threadA}));busy=false;
 editor.innerText='user unsent draft';assert.throws(()=>ui.prepare({projectThreads:[threadA],text:'different'}));assert.equal(location.pathname,'/c/'+threadA);editor.innerText='';
 const prepared=ui.prepare({projectThreads:[threadA]});assert.equal(location.pathname,'/c/'+threadA,'prepare must not navigate before CDP returns');assert.equal(ui.prepared(prepared),false);
 editor.innerText='draft typed during navigation';assert.throws(()=>ui.navigate(prepared));editor.innerText='';
 ui.navigate(prepared);busy=true;assert.equal(ui.prepared(prepared),false,'temporary native busy state is not an uncertain send');busy=false;assert.ok(ui.prepared(prepared));assert.equal(location.pathname,'/');
 const fromHome=ui.prepare({projectThreads:[],projectIds:['project-one']});assert.equal(fromHome.expectedSection,'project-one');assert.equal(fromHome.navigateHref,'','busy retry must reuse the existing fresh native page');ui.navigate(fromHome);assert.ok(ui.prepared(fromHome));
 location.pathname='/c/'+threadB;location.href='https://fixture/c/'+threadB+'?section=project-one';editor.innerText='fixture prompt';
 assert.equal(ui.prepared({...fromHome,text:'fixture prompt'}),false,'another chat in the same project is not a new draft');
 assert.throws(()=>ui.send({...fromHome,text:'fixture prompt'}));assert.equal(sendClicks,1);editor.innerText='';
 location.pathname='/';location.href='https://fixture/?section=project-two';
 assert.throws(()=>ui.send({...fromHome,text:'fixture prompt'}));assert.equal(sendClicks,1);
 location.href='https://fixture/?section=project-one';editor.innerText='fixture prompt';ui.send({...fromHome,text:'fixture prompt'});assert.equal(sendClicks,2);editor.innerText='';
 location.pathname='/c/'+threadB;location.href='https://fixture/c/'+threadB;document.body.innerText='fixture prompt';
 assert.equal(ui.accepted({threadId:threadB,text:'fixture prompt'}).threadId,threadB);
 const receipt={...fromHome,previousThread:threadA,text:'fixture prompt'};
 assert.equal(ui.accepted(receipt),null,'page text alone does not prove a fresh send');
 latestUserMessage={innerText:'fixture prompt with other text'};
 assert.equal(ui.accepted(receipt),null,'a prompt prefix does not match the user message');
 latestUserMessage.innerText='fixture prompt';
 assert.equal(ui.accepted({...receipt,previousThread:threadB}),null,'the source thread cannot be bound as a new draft');
 assert.equal(ui.accepted(receipt).threadId,threadB);
 assert.equal(ui.accepted(receipt).needsProjectConfirmation,true,'a bare thread route requires the native project record');
 location.href='https://fixture/c/'+threadB+'?section=project-two';
 assert.equal(ui.accepted(receipt),null,'an explicit different section still rejects the receipt');
 location.href='https://fixture/c/'+threadB+'?section=project-one';
 assert.equal(ui.accepted(receipt).needsProjectConfirmation,false);
 busy=true;document.body.innerText='different prompt';assert.equal(ui.accepted({threadId:threadB,text:'fixture prompt'}),null,'busy alone cannot establish acceptance');busy=false;
 console.log('Antigravity native UI passed: empty/hidden native projects, exact Windows/POSIX/UNC/encoded paths, missing/ambiguous/deleted project rejection, model/quota checks, busy/draft protection, atomic send and actual thread confirmation.');
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
