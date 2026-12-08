// Real desktop, phone and legacy reader: typed bodies, file routing and safe markup.
'use strict';
const fs=require('node:fs'),path=require('node:path'),vm=require('node:vm'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const root=path.join(__dirname,'..'),read=file=>fs.readFileSync(path.join(root,file),'utf8');
const sandbox=vm.createContext({});vm.runInContext(read('frontend/assets/linger-format.js'),sandbox);
const formats=sandbox.lingerFormat;
for(const [name,language,editor] of [['Dockerfile','dockerfile','dockerfile'],['Makefile','makefile','makefile'],['.bashrc','bash','shell'],
  ['tool.pyw','python','python'],['main.dart','dart','dart'],['tool.lua','lua','lua'],['module.psm1','powershell','powershell'],['module.psd1','powershell','powershell'],['config.nu','nushell','nushell']]){
  assert.equal(formats.fileFormat(name).language,language);assert.equal(formats.fileFormat(name).editorLanguage,editor);
}
assert.equal(formats.shellFormat('echo x','/bin/fish').language,'fish');
assert.equal(formats.shellFormat('echo x','nu.exe').language,'nushell');
assert.equal(formats.shellFormat('echo x','/bin/unknown').language,'plaintext');
assert.ok(formats.prettyJson('{"value":900719925474099312345,"data":"a\\\"b"}').includes('900719925474099312345'));
const artifacts=read('tools/artifacts-smoke.cjs');
const {fixtures,ids,values}=new Function('require','__dirname',artifacts.slice(0,artifacts.indexOf('const pc ='))+'\nreturn {fixtures,ids,values};')(require,__dirname);
values['f'.repeat(64)]={name:'without_extension',mime:'application/octet-stream',size:8,data:Buffer.from([0,1,2,3,0,255,4,5]).toString('base64')};
const desktop=read('tools/chatgpt-scroll-smoke.cjs');
const {server}=new Function('require','__dirname',desktop.slice(0,desktop.indexOf('(async () =>'))+'\nreturn {server};')(require,__dirname);
const mobile=read('tools/chatgpt-mobile-smoke.cjs');
const {server:phoneServer,waiting,sessions}=new Function('require','__dirname',mobile.slice(0,mobile.indexOf('(async () =>'))+'\nreturn {server,waiting,sessions};')(require,__dirname);
sessions[0].messages=[{id:'formats-question',role:'user',body:'检查工具格式',ts:1}];sessions[0].messageCount=1;
const stamp=new Date().toISOString();
const makeStep=(id,label,facet)=>({bubbleId:'codex-item-'+id,kind:'tool',label,status:'completed',createdAt:stamp,expandable:true,revision:'v1',detail:facet.command||facet.path||label,facet:{type:'chatgpt',activity:'tool',...facet}});
const cases=[
  {step:makeStep('json','demo.lookup',{command:'{"query":"🦅"}'}),input:'{"query":"🦅"}',output:'{"ok":true,"note":"<img src=x onerror=alert(1)>"}'},
  {step:makeStep('web','web.search',{command:'{"query":"docs"}'}),input:'{"query":"docs"}',output:JSON.stringify({results:[{title:'Official docs',url:'https://example.com/docs',snippet:'Search result text'}]})},
  {step:makeStep('image','view_image',{view:'image',path:'C:/audit/图片 (1).png',fullPath:'C:/audit/图片 (1).png'}),input:'',output:''},
  {step:makeStep('fish','run_terminal_command_v2',{activity:'command',shell:'/bin/fish',command:'set value 1\n\nif test $value -gt 0\n echo $value\nend'}),output:'FISH_OUTPUT_END🦅'},
  {step:makeStep('nu','run_terminal_command_v2',{activity:'command',shell:'nu.exe',command:'let value = 42\nprint $value'}),output:'NU_OUTPUT_END'},
];
function bodyReply(q){const row=cases.find(row=>row.step.bubbleId===q.bubbleId);assert.ok(row,'Known body');
 const command=row.step.facet.command||'',input=row.input??command,text=input+'\n\n'+row.output,chars=Array.from(text),offset=q.offset||0,next=Math.min(chars.length,offset+16000);
 return {text:chars.slice(offset,next).join(''),nextOffset:next,totalChars:chars.length,done:next===chars.length,revision:'v1',
  ...(row.step.facet.activity==='command'?{terminal:{commandStart:0,commandChars:Array.from(command).length,outputStart:Array.from(command).length+2,outputChars:Array.from(row.output).length,shell:row.step.facet.shell,exitCode:0}}:
  {presentation:{inputChars:Array.from(input).length,outputStart:row.step.facet.view==='image'?chars.length:Array.from(input).length+2,view:row.step.facet.view,path:row.step.facet.fullPath,language:'json'}})};
}
(async()=>{
 await Promise.all([new Promise(resolve=>server.listen(0,'127.0.0.1',resolve)),new Promise(resolve=>phoneServer.listen(0,'127.0.0.1',resolve))]);
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 try{
  const page=await browser.newPage(),errors=[];page.on('pageerror',error=>errors.push(error.message));
  await page.setViewport({width:1280,height:1100});await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
  await page.waitForFunction(()=>!!window.lingerFormat&&!!window.lingerArtifacts);
  await page.waitForSelector('.linger-ui-mirror-live');
  await page.evaluate(({values,cases})=>{
   window.__formatValues=values;window.__typedCases=cases;window.__formatCalls=[];
   const invoke=window.__TAURI_INTERNALS__.invoke;
   window.__TAURI_INTERNALS__.invoke=async(cmd,payload)=>{
    if(cmd==='preview_local_file'){window.__formatCalls.push([cmd,payload]);const entry=Object.entries(values).find(([,v])=>payload.path.endsWith(v.name));if(!entry)throw Error('Unknown local file');return {id:entry[0],name:entry[1].name};}
    if(cmd==='read_artifact')return values[payload.id];
    if(cmd==='read_file_content'){window.__formatCalls.push([cmd,payload]);throw Error('Binary file entered text reader');}
    if(cmd==='inspect_path'&&payload.path.endsWith('without_extension'))return {exists:true,is_file:true,is_image:false,is_binary:true,size:8,ext:''};
    if(cmd==='mirror_archive'){
     if(payload.kind==='native')return {cursor:window.__mirror.seq,totalSteps:cases.length,steps:cases.map(c=>c.step),removed:[]};
     if(payload.kind==='body')return window.__bodyReply(payload);
     if(payload.kind==='preview')return {id:Object.keys(values)[0],name:Object.values(values)[0].name};
    }
    return invoke(cmd,payload);
   };
   window.__mirror.steps=cases.map(c=>c.step);window.__mirror.order=cases.map(c=>c.step.bubbleId);window.__emitMirror();
  },{values,cases});
  await page.exposeFunction('__bodyReply',bodyReply);
  for(const extension of ['docx','xlsx','pptx','pdf','wav','webm']){
   const name=fixtures.find(([name])=>name.endsWith('.'+extension))[0];
   await page.evaluate(name=>window.dispatchEvent(new CustomEvent('linger:view-file',{detail:{path:'C:/audit/'+name,name,is_dir:false}})),name);
   const selector={docx:'.linger-artifact-content .linger-docx',xlsx:'.linger-artifact-content table',pptx:'.linger-artifact-content .linger-pptx',pdf:'.linger-artifact-content iframe',wav:'.linger-artifact-content audio',webm:'.linger-artifact-content video'}[extension];
   // The Office viewer preserves its own document-specific structure.
   if(['docx','pptx'].includes(extension))await page.waitForFunction(ext=>document.querySelector('.linger-artifact-content')?.textContent.includes(ext==='docx'?'文档正文':'第一张幻灯片'),{},extension).catch(async error=>{
    console.error(JSON.stringify({extension,errors,dialog:await page.$$eval('dialog',rows=>rows.map(row=>row.textContent)),calls:await page.evaluate(()=>window.__formatCalls)}));throw error;
   });
   else await page.waitForSelector(selector);
   assert.equal(await page.evaluate(()=>window.__formatCalls.some(([cmd])=>cmd==='read_file_content')),false);
   await page.$eval('.linger-artifact-close',el=>el.click());
   await page.waitForFunction(()=>!document.querySelector('.linger-artifact-close'));
  }
  await page.evaluate(()=>window.dispatchEvent(new CustomEvent('linger:view-file',{detail:{path:'C:/audit/without_extension',name:'without_extension',is_dir:false}})));
  await page.waitForFunction(()=>document.querySelector('.linger-artifact-content')?.textContent.includes('二进制内容预览'));
  assert.equal(await page.evaluate(()=>window.__formatCalls.some(([cmd])=>cmd==='read_file_content')),false);
  await page.$eval('.linger-artifact-close',el=>el.click());await page.waitForFunction(()=>!document.querySelector('.linger-artifact-close'));
  const activity='.linger-ui-mirror-live--chatgpt .linger-ui-chatgpt-activity__head';
  await page.waitForSelector(activity);await page.$$eval(activity,rows=>rows.forEach(row=>row.click()));
  await page.waitForSelector('.linger-ui-mirror-rich .linger-format-web a');
  assert.equal(await page.$eval('.linger-ui-mirror-rich .linger-format-web a',el=>el.href),'https://example.com/docs');
  assert.ok(await page.$('.linger-ui-mirror-rich code.language-json .hljs-attr'));
  assert.equal(await page.$('[data-step-id="codex-item-json"] .linger-ui-mirror-rich img'),null,'Raw tool HTML remains inert');
  assert.ok(await page.$('.linger-ui-mirror__shell code.language-fish .hljs-keyword'));
  assert.ok(await page.$('.linger-ui-mirror__shell code.language-nushell .hljs-keyword'));
  await page.$eval('[data-step-id="codex-item-image"] .linger-format-file-open',el=>el.click());
  await page.waitForSelector('.linger-artifact-full-image').catch(async error=>{
    console.error(JSON.stringify({errors,dialog:await page.$$eval('dialog',rows=>rows.map(row=>row.textContent)),imageRow:await page.$eval('[data-step-id="codex-item-image"]',el=>el.textContent),calls:await page.evaluate(()=>window.__formatCalls)}));throw error;
  });await page.$eval('.linger-artifact-close',el=>el.click());await page.waitForFunction(()=>!document.querySelector('.linger-artifact-close'));
  const highlighted=await page.evaluate(()=>[
   ['Dockerfile','FROM node:22\nRUN echo x'],['Makefile','build:\n\tgo build ./...'],['.bashrc','export PATH="$HOME/bin:$PATH"'],
   ['main.dart','void main() { print("x"); }'],['main.lua','local value = 1\nreturn value'],['tool.pyw','def main():\n return True']
  ].map(([file,source])=>({file,tokens:(lingerFormat.highlight(source,lingerFormat.fileFormat(file).language).match(/class="hljs-/g)||[]).length})));
  assert.ok(highlighted.every(row=>row.tokens>0),JSON.stringify(highlighted));
  await page.evaluate(cases=>window.lingerMirrorArchive.open('audit',async q=>q.kind==='body'?window.__bodyReply(q):{totalSteps:cases.length,hasMore:false,steps:cases.map(c=>c.step)}),cases);
  await page.waitForSelector('.archive-list > details');await page.$$eval('.archive-list > details',rows=>rows.forEach(row=>row.open=true));
  await page.waitForSelector('.archive-formatted code.language-json');
  assert.ok(await page.$('.archive-formatted code.language-fish'));
  assert.equal(await page.$$eval('.archive-formatted script',rows=>rows.length),0);
  await page.$$eval('.linger-archive header button',rows=>rows.at(-1).click());
  assert.deepEqual(errors,[]);

  // Run the shipped mobile app against the same structured records.
  waiting[sessions[0].id]={status:'replying',composerId:sessions[0].id};
  const phone=await browser.newPage(),phoneErrors=[];phone.on('pageerror',e=>phoneErrors.push(e.message));
  await phone.setViewport({width:390,height:844,isMobile:true});
  await phone.evaluateOnNewDocument(()=>localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt'));
  await phone.setRequestInterception(true);
  phone.on('request',request=>{
   const url=new URL(request.url());
   if(/^\/api\/mirror\/(subscribe|get)$/.test(url.pathname))return request.respond({contentType:'application/json',body:JSON.stringify({composerId:sessions[0].id,steps:cases.map(c=>c.step),order:cases.map(c=>c.step.bubbleId),totalSteps:cases.length})});
   if(url.pathname==='/api/mirror/archive'){const q=JSON.parse(request.postData());return request.respond({contentType:'application/json',body:JSON.stringify(q.kind==='native'?{cursor:1,totalSteps:cases.length,sourceGeneration:'formats-fixture',steps:cases.map(c=>c.step),removed:[]}:q.kind==='preview'?{id:ids[0],name:fixtures[0][0]}:bodyReply(q))});}
   if(url.pathname.startsWith('/api/artifacts/'))return request.respond({contentType:'application/json',body:JSON.stringify(values[url.pathname.split('/').pop()])});
   return request.continue();
  });
  await phone.goto('http://127.0.0.1:'+phoneServer.address().port+'/#k=fixture',{waitUntil:'networkidle2'});
  await phone.waitForSelector('[data-session-id="chatgpt-existing"]');
  await phone.click('[data-session-id="chatgpt-existing"]');await phone.waitForFunction(()=>{const head=document.querySelector('#turn-live .turn-live-head');if(head?.getAttribute('aria-expanded')==='false')head.click();return document.querySelectorAll('#turn-live .linger-format-step').length===5;});
  assert.equal(await phone.$('#mirror-btn, #mirror-sheet'),null);await phone.waitForSelector('#turn-live .linger-format-step');
  await phone.$$eval('#turn-live .linger-format-step',rows=>rows.forEach(row=>row.open=true));
  await phone.waitForSelector('#turn-live code.language-fish .hljs-keyword');
  await phone.waitForSelector('#turn-live .linger-format-web a');
  await phone.$eval('#turn-live [data-step-id="codex-item-image"]',el=>el.scrollIntoView()).catch(async()=>{
    await phone.$eval('#turn-live .linger-format-file',el=>el.scrollIntoView());
  });
  await phone.waitForSelector('#turn-live .linger-format-image');
  await phone.$eval('#turn-live .linger-format-image',el=>el.scrollIntoView({block:'center'}));
  await phone.waitForFunction(()=>document.querySelector('#turn-live .linger-format-image')?.naturalWidth>0);
  await phone.$eval('#turn-live .linger-format-file-open',el=>el.click());
  await phone.waitForSelector('.linger-artifact-full-image');await phone.$eval('.linger-artifact-close',el=>el.click());
  assert.ok((await phone.$eval('#turn-live',el=>el.textContent)).includes('NU_OUTPUT_END'));
  assert.equal(await phone.evaluate(()=>document.documentElement.scrollWidth>innerWidth+1),false,'Phone content does not overflow');
  fs.mkdirSync(path.join(root,'.linger-recon'),{recursive:true});
  await phone.screenshot({path:path.join(root,'.linger-recon/mirror-all-formats-phone.png'),fullPage:true});
  assert.deepEqual(phoneErrors,[]);
  console.log('PASS: shared file/editor mappings; actual Dart/Lua/Makefile/shell grammars; six binary preview routes with no text reads; MCP JSON, web links, image cards, legacy typed records and real 390px in-chat execution; no page errors.');
 }finally{await browser.close();server.close();server.closeAllConnections();phoneServer.close();phoneServer.closeAllConnections();}
})().catch(error=>{console.error(error.stack);server.close();server.closeAllConnections();phoneServer.close();phoneServer.closeAllConnections();process.exitCode=1;});
