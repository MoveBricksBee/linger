// Inspect real shipped desktop/phone UI, CSS inheritance, icon fonts and font preferences.
// This does not install fonts, touch native windows or issue model requests.
'use strict';
const fs=require('node:fs'),path=require('node:path'),os=require('node:os'),assert=require('node:assert/strict');
const {spawn}=require('node:child_process');
const puppeteer=require(path.join(os.tmpdir(),'linger-mobile-probe/node_modules/puppeteer-core'));
const project=path.resolve(__dirname,'..'),out=path.join(project,'.linger-recon/pingfang-global-20261106');fs.mkdirSync(out,{recursive:true});
const fixture=fs.readFileSync(path.join(__dirname,'chatgpt-scroll-smoke.cjs'),'utf8');
const {server}=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async () =>'))+'\nreturn {server};')(require,__dirname);
let browser,mock;
const report=[];
const systemFontReport=[];
async function platformFonts(page,selector){
  await page.waitForSelector(selector);const cdp=await page.createCDPSession();await cdp.send('DOM.enable');await cdp.send('CSS.enable');const {root}=await cdp.send('DOM.getDocument');const {nodeId}=await cdp.send('DOM.querySelector',{nodeId:root.nodeId,selector});return (await cdp.send('CSS.getPlatformFontsForNode',{nodeId})).fonts;
}
async function sample(page,label,selector){
  const row=await page.$eval(selector,node=>({text:node.textContent.slice(0,70),family:getComputedStyle(node).fontFamily}));
  assert.match(row.family,/^"?PingFang SC"?\s*,/,label+' prefers PingFang');report.push({label,selector,...row});
}
async function verifySystemFonts(page, client) {
  await page.evaluate(() => {
    const sample = document.createElement('div');
    sample.id = 'system-font-probe';
    sample.style.cssText = 'position:fixed;inset:20px auto auto 20px;font:14px/1.5 var(--linger-ui-font,"PingFang SC",sans-serif)';
    sample.textContent = '工作流 ABC123';
    document.body.append(sample);
  });
  const fonts = await platformFonts(page, '#system-font-probe');
  assert.ok(fonts.length && fonts.every(font => !font.isCustomFont), client + ' renders a sample with system fonts');
  systemFontReport.push({client, fonts});
  await page.$eval('#system-font-probe', node => node.remove());
}
async function startMobile(){
  mock=spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe']});
  return new Promise((resolve,reject)=>{let log='';const timer=setTimeout(()=>reject(Error('Mobile startup '+log)),10000);mock.once('error',error=>{clearTimeout(timer);reject(error);});mock.stdout.on('data',chunk=>{log+=chunk;const match=log.match(/http:\/\/127\.0\.0\.1:\d+/);if(match){clearTimeout(timer);resolve(match[0]);}});mock.stderr.on('data',chunk=>log+=chunk);});
}
(async()=>{
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));const desktopOrigin='http://127.0.0.1:'+server.address().port;
  const mobileOrigin=await startMobile();
  browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run','--disable-gpu']});
  const desktop=await browser.newPage();desktop.setDefaultTimeout(10000);await desktop.setViewport({width:1440,height:960});await desktop.goto(desktopOrigin,{waitUntil:'networkidle2'});await desktop.waitForSelector('.linger-ui-app-shell');
  if(process.argv.includes('--glyph-only')){const actualDesktopFonts=await platformFonts(desktop,'.linger-ui-sidebar__new-session');fs.writeFileSync(path.join(out,'glyphs.json'),JSON.stringify(actualDesktopFonts,null,2));console.log(JSON.stringify({actualDesktopFonts,out}));return;}
  await sample(desktop,'desktop shell','.linger-ui-app-shell');await sample(desktop,'desktop sidebar','.linger-ui-sidebar');await sample(desktop,'desktop control','.linger-ui-sidebar button');
  const settings=await desktop.evaluate(async()=>{
    const fonts=await import('/assets/fontSettings-6eECRMzT.js');
    return {defaults:fonts.o('system','','default','medium'),custom:fonts.o('custom','Arial','default','medium'),song:fonts.o('songti','','default','medium'),label:fonts.t[0]};
  });
  assert.match(settings.defaults.fontFamily,/^"PingFang SC"/);assert.match(settings.custom.fontFamily,/^"Arial"/);assert.match(settings.song.fontFamily,/Songti|SimSun/);assert.equal(settings.defaults.fontSize,'14px');
  const icon=await desktop.$eval('.bx',node=>getComputedStyle(node).fontFamily);assert.match(icon,/boxicons/i,'glyph icons keep their font');
  const mono=await desktop.evaluate(()=>getComputedStyle(document.querySelector('.linger-ui-app-shell')).getPropertyValue('--linger-ui-mono'));assert.match(mono,/Consolas|Mono|monospace/);
  await verifySystemFonts(desktop,'desktop');
  await desktop.screenshot({path:path.join(out,'desktop.png')});
  await desktop.evaluate(async()=>{
    const definition={schemaVersion:1,id:'font-fixture',revision:0,name:'字体检查',workspace:null,limits:{maxReworks:2,stepTimeoutMs:1800000,runTimeoutMs:7200000},steps:[{id:'text',name:'文本处理',role:'text',target:{engine:'chatgpt',transport:'desktop'},instruction:'处理文本',inputs:[],confirmAfter:false}],runtimeFiles:[],verificationCommands:[]};
    __responses.workflow_catalog={templates:[definition],executionEnabled:true};__responses.workflow_list=[];__responses.workflow_runs=[];await lingerWorkflows.open();
  });
  await desktop.waitForSelector('.wf-template-picker');await sample(desktop,'desktop workflow dialog','.wf-template-picker');await sample(desktop,'desktop workflow control','.wf-template-use');await desktop.screenshot({path:path.join(out,'desktop-workflow.png')});
  await desktop.keyboard.press('Escape');await desktop.evaluate(()=>lingerWorkflows.close());
  const phone=await browser.newPage();phone.setDefaultTimeout(10000);await phone.setViewport({width:390,height:844,isMobile:true,hasTouch:true});await phone.goto(mobileOrigin+'/#k=mock',{waitUntil:'domcontentloaded'});await phone.waitForSelector('.session-item');
  await verifySystemFonts(phone,'phone');
  await sample(phone,'phone body','body');await sample(phone,'phone session','.session-item');await sample(phone,'phone control','#compose-btn');
  await phone.click('#compose-btn');await phone.waitForSelector('#create-mode-sheet:not([hidden])');await sample(phone,'phone creation sheet','.create-mode-panel');await sample(phone,'phone creation control','#create-conversation');
  await phone.screenshot({path:path.join(out,'phone-create.png')});await phone.click('#create-mode-cancel');await phone.waitForFunction(()=>!lingerCreateModes.handlesHistory);
  await phone.evaluate(()=>lingerWorkflows.open());await phone.waitForFunction(()=>!lingerWorkflows.state.loading);await sample(phone,'phone workflow','.wf-panel');await sample(phone,'phone workflow control','.wf-toolbar button');
  await phone.screenshot({path:path.join(out,'phone-workflow.png')});
  const actualDesktopFonts=await platformFonts(desktop,'.linger-ui-sidebar__new-session');
  const result={passed:true,samples:report,settings,icon,mono,actualDesktopFonts,systemFontReport,modelCalls:0};fs.writeFileSync(path.join(out,'report.json'),JSON.stringify(result,null,2));console.log(JSON.stringify({passed:true,samples:report.length,actualDesktopFonts,systemFontSamples:systemFontReport.length,modelCalls:0,out}));
})().catch(error=>{console.error(error);process.exitCode=1;}).finally(async()=>{if(browser)await browser.close();mock?.kill();server.close();});
