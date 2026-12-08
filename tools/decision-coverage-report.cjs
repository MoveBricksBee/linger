// Keep native coverage, software fixtures and user-skipped hardware separate.
'use strict';
const fs=require('node:fs'),path=require('node:path');
const root=path.resolve(__dirname,'..'),read=p=>JSON.parse(fs.readFileSync(path.resolve(root,p),'utf8'));
const checksPath=process.argv[2]||'.linger-recon/universal-decisions/checks-final-current/result.json';
const checks=read(checksPath);if(!checks.passed)throw Error('Passing software checks required');
const baseline=read('.linger-recon/decision-p0/coverage.json');
const missing={M06:'Installed hook cannot retrospectively attach the callback of an already displayed independent Claude prompt.',M08:'Installed Kiro TUI uses its own stdio KAS. A separate WebSocket observer does not expose that process callback; no deployed independent adapter.',M10:'No installed-version leader is available for validation. Upstream attach replays requests but also updates MCP/configuration; no verified non-mutating pending subscription.'};
const cases=baseline.cases.map(row=>{
 let reason=missing[row.caseId.split(':')[0]],blocker=reason?'native-interface':null;
 if(['antigravity','grok-bot'].includes(row.source)&&(row.kind==='question'||!row.nativeForeground)){reason='Background native requests and ordinary questions have no verified identity-bound producer/resolver.';blocker='native-interface';}
 const hardware=row.host!=='W'||row.view!=='desktop';
 if(hardware)return {...row,status:'外部阻塞',execution:'skipped-by-user',blocker:'hardware',reason:'User explicitly supplied no Mac/iPhone/Android hardware and requested these tests be skipped.',nativeInterfaceBlocker:reason||null,evidence:[]};
 return {...row,status:reason?'外部阻塞':'待验收',execution:reason?'blocked-interface':'fixture-only',blocker,reason:reason||'Software fixtures passed; this exact installed-client/native-WebView scenario was not triggered.',evidence:[path.resolve(root,checksPath)]};
});
const counts=cases.reduce((a,c)=>(a[c.execution]=(a[c.execution]||0)+1,a),{});
const report={schemaVersion:1,recordedAt:new Date().toISOString(),softwareChecks:{passed:true,count:checks.checks.length,rustTestCount:checks.checks.reduce((n,c)=>n+(c.testCount||0),0),report:path.resolve(root,checksPath),binarySha256:checks.binarySha256},nativeCoverageComplete:false,nativeCasesPassed:0,total:cases.length,counts,cases,productionConnections:0,modelCalls:0};
if(cases.length!==baseline.cases.length||new Set(cases.map(c=>c.caseId)).size!==cases.length)throw Error('Coverage denominator changed');
const out=path.join(root,'.linger-recon/universal-decisions/coverage-status.json');fs.writeFileSync(out,JSON.stringify(report,null,2));console.log(JSON.stringify({out,total:report.total,counts,nativeCoverageComplete:false,rustTests:report.softwareChecks.rustTestCount}));
