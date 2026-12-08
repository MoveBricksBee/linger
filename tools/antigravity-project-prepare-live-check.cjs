'use strict';
// Read-only check against the existing native page. Never navigate or send.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const native=require('./antigravity-probe.cjs');
const root=path.resolve(__dirname,'..');
const workspace=process.argv[2]||root;
const output=process.argv[3]||path.join(root,'.linger-recon','antigravity-project-prepare-20261028','result.json');
const missingWorkspace=process.argv[4]||workspace+'/__linger_missing_project__';
(async()=>{
 const code=fs.readFileSync(path.join(root,'src-tauri/src/platforms/antigravity_desktop_ui.js'),'utf8');
 const result=await native.evaluate(`(() => {
  const ui=${code};
  const before={href:location.href,draft:document.querySelector('[contenteditable="true"]')?.innerText||''};
  const workspace=${JSON.stringify(workspace)};
  const registry=ui.projects();
  if(!registry) throw Error('Native project registry unavailable');
  const target=ui.prepare({workspace,projectThreads:[],projectIds:[],text:before.draft});
  let missingError='';
  try{ui.prepare({workspace:${JSON.stringify(missingWorkspace)},projectThreads:[],projectIds:[],text:before.draft});}
  catch(error){missingError=String(error.message);}
  return {ok:true,nativeProjects:registry.length,workspace,expectedSection:target.expectedSection,
   emptyHistoryResolved:!!target.expectedSection,missingError,
   pageUnchanged:location.href===before.href,
   draftUnchanged:(document.querySelector('[contenteditable="true"]')?.innerText||'')===before.draft,
   navigations:0,promptsSent:0};
 })()`);
 assert.equal(result.emptyHistoryResolved,true);
 assert.equal(result.pageUnchanged,true);
 assert.equal(result.draftUnchanged,true);
 assert.match(result.missingError,/添加此目录/);
 assert.ok(!result.missingError.includes('Runtime.evaluate'));
 fs.mkdirSync(path.dirname(output),{recursive:true});
 fs.writeFileSync(output,JSON.stringify(result,null,2)+'\n');
 console.log(JSON.stringify(result,null,2));
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
