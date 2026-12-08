// Reproducible P0 coverage manifest. No client connection, prompt or approval.
'use strict';
const fs=require('node:fs'),path=require('node:path'),os=require('node:os'),crypto=require('node:crypto');
const {execFileSync}=require('node:child_process');
const root=path.resolve(__dirname,'..');
const out=path.resolve(process.argv[2]||path.join(root,'.linger-recon/decision-p0'));
fs.mkdirSync(out,{recursive:true});
const sources=[
 ['M01','cursor',['question','plan_mode','execution'],'P3-04'],
 ['M02','chatgpt-renderer',['question','async_question','command','file','permission','mcp_form'],'P3-05'],
 ['M03','chatgpt-owned',['question','async_question','command','file','permission','mcp_form'],'P2-06'],
 ['M04','chatgpt-observed',['question','async_question','command','file','permission','mcp_form'],'P2-05'],
 ['M05','claude-managed',['permission','question_form_to_verify'],'P2-03'],
 ['M06','claude-independent',['permission','question_form_to_verify'],'P2-10'],
 ['M07','kiro-managed',['permission','question_form_to_verify'],'P2-03'],
 ['M08','kiro-independent',['permission','question_form_to_verify'],'P2-11'],
 ['M09','grok-managed',['permission','question_form_to_verify'],'P2-03'],
 ['M10','grok-independent',['permission','question_form_to_verify'],'P2-12'],
 ['M11','antigravity',['permission','question'],'P3-05'],
 ['M12','grok-bot',['permission','question'],'P3-05'],
 ['M13','generic-mcp',['structured_question','legacy_text','installed_upgrade'],'P1-06'],
 ['M14','team',['needs_input'],'P3-01']
];
const hosts=[['W','win32','x64'],['MA','darwin','arm64'],['MI','darwin','x64']];
const views=[['desktop','native','local']];
for(const phone of ['IS','AN'])for(const mode of ['browser','pwa'])for(const route of ['lan','relay'])views.push([phone,mode,route]);
const cases=[];
for(const [id,source,types,task] of sources)for(const [host,platform,arch] of hosts)
for(const [view,mode,route] of views)for(const kind of types)
for(const startupMode of (['M01','M02','M11','M12'].includes(id)?['native-started','linger-driven']:[source]))
for(const nativeForeground of [true,false])for(const lingerForeground of [true,false]){
 const caseId=[id,host,view,mode,route,kind,startupMode,nativeForeground?'native-front':'native-back',lingerForeground?'view-front':'view-other'].join(':');
 cases.push({caseId,source,startupMode,host,platform,arch,view,mode,route,kind,nativeForeground,lingerForeground,task,
  clientVersion:null,systemVersion:null,browserVersion:null,status:'pending',evidence:[],
  steps:['Trigger original request (independent source must not be started by Linger)','Discover exact request on PC and phone, including from another session','Choose answer and submit captured scoped handle','Verify original request received the same answer and no duplicate response'],
  applicability:'Required until evidence proves the native capability or distribution does not exist; missing environment is not N/A'});
}
if(new Set(cases.map(c=>c.caseId)).size!==cases.length)throw Error('duplicate coverage case');
fs.writeFileSync(path.join(out,'coverage.json'),JSON.stringify({schemaVersion:1,sources:14,
 answerVariants:['native single/multiple choices where supported','free text','required/optional','multi-question','secret','reject/cancel'],
 failureVariants:['two devices race','native answered first','stale revision/owner','ACK lost','unanswered nonblocking queue head','A old callback sent through B connection','chat does not consume decision wait','suspend/BFCache with stale OPEN','installed old bridge and old PWA upgrade'],cases},null,2));
function command(program,args){try{return execFileSync(program,args,{encoding:'utf8',timeout:10000,windowsHide:true}).trim()}catch{return null}}
const environment={schemaVersion:1,recordedAt:new Date().toISOString(),platform:process.platform,arch:process.arch,release:os.release(),node:process.version,
 rust:command('rustc',['--version']),installedRustTargets:command('rustup',['target','list','--installed']),
 localAppleBuildTools:process.platform==='darwin'?command('xcrun',['--version']):null,
 androidDevices:command('adb',['devices']),
 realDeviceAvailability:{W:process.platform==='win32'?'local host observed; clients not certified':'not observed in this run',MA:process.platform==='darwin'&&process.arch==='arm64'?'local host observed; clients not certified':'not observed in this run',MI:process.platform==='darwin'&&process.arch==='x64'?'local host observed; clients not certified':'not observed in this run',IS:'not validated by this inventory',AN:'not validated by this inventory'},
 declaredExternalConstraint:'User confirmed no real-device test environment on 2026-11-04; reassess when a target environment is supplied',
 versionBaseline:{windowsObserved:process.platform==='win32'?os.release():null,macosDeclaredFloor:JSON.parse(fs.readFileSync(path.join(root,'src-tauri/tauri.conf.json'),'utf8')).bundle.macOS.minimumSystemVersion,
  macosValidated:false,mobileMinimumVersions:null,note:'Declared app floor is not proof of client/runtime compatibility. Exact Mac/browser baseline remains open until target environment evidence exists.'},
 promptsSent:0,decisionsSubmitted:0};
fs.writeFileSync(path.join(out,'environment.json'),JSON.stringify(environment,null,2));
const evidence=[];
for(const file of ['src-tauri/src/platforms/decisions.rs','src-tauri/src/platforms/chatgpt_native/shared_owner.cjs','src-tauri/src/platforms/chatgpt_decisions_ui.js','src-tauri/src/platforms/desktop_decisions_ui.js','src-tauri/src/platforms/acp_cli.rs','src-tauri/src/platforms/grok.rs','src-tauri/src/commands/auto_chat_hook.rs','src-tauri/src/commands/mcp_install.rs']){
 const bytes=fs.readFileSync(path.join(root,file));
 const markers=bytes.toString('utf8').split(/\r?\n/).flatMap((line,i)=>/request_permission|requestUserInput|requestApproval|pipe\\|ipc.sock|resolveDecision|pwsh|target_os = "macos"/.test(line)?[{line:i+1,text:line.trim().slice(0,240)}]:[]);
 evidence.push({file,sha256:crypto.createHash('sha256').update(bytes).digest('hex'),level:'source-only; not runtime proof',markers});
}
fs.writeFileSync(path.join(out,'interface-source-evidence.json'),JSON.stringify({evidence,runtimeValidation:'P0-05 open: Mac and independent native session probes not performed'},null,2));
console.log(JSON.stringify({ok:true,out,cases:cases.length,uniqueCases:true,sourceRows:sources.length,targets:hosts.length,views:views.length,realCrossPlatformValidation:false}));
