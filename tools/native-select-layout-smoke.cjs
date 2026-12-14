// Standalone visual regression using real styles and long option labels.
// Run with the same local Chromium and Puppeteer as the handoff browser tests.
'use strict';
const fs=require('fs'),path=require('path'),assert=require('node:assert/strict');
const runtime=require('./decision-test-runtime.cjs');
const root=path.resolve(__dirname,'..'),r=p=>fs.readFileSync(path.join(root,p),'utf8');
const css=(name)=>r('frontend/assets/linger-'+name+'.css');
const phoneStyles=r('src-tauri/src/mobile/web/app.css');
const appearance=':root{--linger-ui-text:#e9edf5;--linger-ui-bg:#171923;--linger-ui-accent:#9d91ff;--linger-ui-surface:#242b38;--linger-ui-border:#5b6375}';
const opt='<option>默认</option><option value="long">'+'非常长的选择名称'.repeat(22)+'</option>';
const pick=cl=>'<select class="'+cl+'">'+opt+'</select>';
const cases=[
 ['团队字段','.dt-field select','<div class="dt-overlay" data-dt-client="phone"><div class="dt-panel"><main class="dt-body"><label class="dt-field">输入项目'+pick('')+'</label></main></div></div>'],
 ['团队角色','.dt-actions select','<div class="dt-overlay" data-dt-client="phone"><div class="dt-panel"><main class="dt-body"><div class="dt-actions">'+pick('dt-button')+'<button class="dt-button">添加成员</button></div></main></div></div>'],
 ['会话返修','.wf-chat-repair select','<div id="workflow-chat-repair"><div class="wf-chat-repair"><label class="wf-field">编码步骤'+pick('wf-repair-select')+'</label></div></div>'],
 ['工作流返修','.wf-overlay select','<div class="wf-overlay" data-wf-client="phone"><div class="wf-panel"><main class="wf-body"><label class="wf-field">编码步骤'+pick('wf-repair-select')+'</label></main></div></div>'],
 ['提醒音','.alerts-sound-profile select','<div class="alerts-body"><div class="alerts-actions alerts-sound-profile"><label>提醒音'+pick('')+'</label><button>试听</button></div></div>'],
 ['待处理决策','.decision-queue-select','<section class="decision-card">'+pick('decision-queue-select')+'</section>'],
];
(async()=>{
 const browser=await runtime.puppeteer().launch({executablePath:runtime.browserPath(),headless:true});let count=0;try{
 for(const [width,height] of [[320,568],[568,320],[420,600]]){
 const page=await browser.newPage();
 await page.setViewport({width,height,isMobile:true,hasTouch:true});
 for(const [name,sel,html] of cases){
 await page.setContent('<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><style>'+phoneStyles+css('dev-teams')+css('workflows')+appearance+'</style><body><div id="app">'+html+'</div>');
 await page.select(sel,'long');
 const answer=await page.$eval(sel,n=>{const b=n.getBoundingClientRect(),p=n.parentElement.getBoundingClientRect(),s=getComputedStyle(n);return {h:b.height,x:b.x,right:b.right,pr:p.right,fs:s.fontSize,c:s.color,bg:s.backgroundColor,a:s.appearance,v:n.value};});
 const label=width+' '+name;
 assert.ok(answer.h>=44&&answer.h<=48,label+' height '+answer.h);
 assert.ok(answer.x>=0&&answer.right<=Math.min(width,answer.pr)+1,label+' width '+answer.right);
 assert.ok(parseFloat(answer.fs)>=16,label+' font');
 assert.equal(answer.v,'long',label+' selected value');
 assert.equal(answer.a,'none',label+' native sizing');
 assert.notEqual(answer.c,answer.bg,label+' visible label');
 count++;
 }
 await page.close();
 }
 console.log(count+' phone selector layout and value checks passed');
 }finally{await browser.close();}
})().catch(e=>{console.error(e);process.exitCode=1});
