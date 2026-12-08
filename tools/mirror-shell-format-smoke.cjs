// Verify the shipped renderer with real syntax grammars, exact commands and output.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), vm = require('node:vm');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.join(__dirname, '..');
const source = fs.readFileSync(path.join(root, 'frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
const helper = vm.createContext({setTimeout, clearTimeout});
vm.runInContext(fs.readFileSync(path.join(root, 'frontend/assets/linger-chatgpt-mirror.js'), 'utf8'), helper);
const api = helper.lingerChatgptMirror;
const marker = source.indexOf('function lingerMirrorShellFormat(');
const format = new Function(source.slice(marker, source.indexOf('function lingerMirrorShellBlock(', marker)) + '\nreturn lingerMirrorShellFormat;')();
for (const [command,shell,language,label] of [
  ['rg needle .','C:\\Program Files\\PowerShell\\7\\pwsh.exe','powershell','PowerShell (.ps1)'],
  ['Get-Content a.ps1',null,'powershell','PowerShell (.ps1)'],
  ['echo Get-Content a.ps1','/bin/bash','bash','Bash (.sh)'],
  ['printf "%s" "$HOME"','/bin/zsh','bash','Zsh (.zsh)'],
  ['@echo off\r\necho %PATH%',null,'dos','CMD (.cmd)'],
  ['tools/run.bat',null,'dos','Batch (.bat)'],
  ['#!/usr/bin/env bash\necho x',null,'bash','Bash (.sh)'],
  ['git status',null,'bash','Shell (.sh)'],
]) {
  assert.equal(format(command,shell).language,language);
  assert.equal(format(command,shell).label,label);
}
const pending = {bubbleId:'codex-call-pending',kind:'tool',label:'exec',status:'loading',facet:{type:'chatgpt',activity:'bridge',
  command:'await tools.exec_command({shell:"C:/Program Files/PowerShell/7/pwsh.exe",cmd:"rg x ."});'}};
assert.equal(api.entries([pending])[0].steps[0].facet.shell,'C:/Program Files/PowerShell/7/pwsh.exe');
const original = '$message = "🦅"\n\nWrite-Output $message';
const output = 'output\n\nGet-Content <script>🦅</script>';
const raw = 'pwsh.exe -Command ' + original, full = raw + '\n\n' + output + '\n\n退出码：7';
const terminal = {commandStart:Array.from('pwsh.exe -Command ').length,commandChars:Array.from(original).length,
  outputStart:Array.from(raw).length+2,outputChars:Array.from(output).length,shell:'pwsh.exe',exitCode:7};
const body = api.terminalBody({text:full,terminal},{});
assert.equal(body.command,original);assert.equal(body.output,output);assert.equal(body.exitCode,7);
assert.throws(()=>api.terminalBody({text:full,terminal:{...terminal,outputChars:full.length*2}},{}),/格式信息/);
assert.equal(api.terminalBody({text:'unknown\n\nbody'},{facet:{command:'different'}}).text,'unknown\n\nbody');

const fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
const {server} = new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async () =>'))+'\nreturn {server};')(require,__dirname);
(async () => {
  const longCommand = '$message = "🦅"\n\n' + '# Long script🦅\n'.repeat(2000) + 'Write-Output $message';
  const longOutput = 'output🦅\n'.repeat(15000) + 'OUTPUT_END';
  const longRaw = 'pwsh.exe -Command ' + longCommand;
  const longText = longRaw + '\n\n' + longOutput + '\n\n退出码：7';
  const longMeta = {...terminal,commandChars:Array.from(longCommand).length,outputStart:Array.from(longRaw).length+2,outputChars:Array.from(longOutput).length};
  const fullBody = await api.fullBody(async q => {
    const chars=Array.from(longText),part=chars.slice(q.offset,q.offset+16000).join(''),next=q.offset+Array.from(part).length;
    return {text:part,nextOffset:next,totalChars:chars.length,revision:'long-v1',done:next===chars.length,...(q.offset===0?{terminal:longMeta}:{})};
  },'shell','long');
  const longBody = api.terminalBody(fullBody,{});
  assert.equal(longBody.command,longCommand);assert.equal(longBody.output,longOutput);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  try {
    const page = await browser.newPage(), errors = [];
    page.on('pageerror',e=>errors.push(e.message));
    await page.setViewport({width:1280,height:1300});
    await page.evaluateOnNewDocument(() => {
      Object.defineProperty(navigator.clipboard,'writeText',{configurable:true,value:async text=>{window.__copied=text;}});
    });
    await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
    await page.waitForSelector('.linger-ui-mirror-live');
    const cases = [
      {id:'ps',shell:'C:/Program Files/PowerShell/7/pwsh.exe',command:original,output,language:'powershell',label:'PowerShell (.ps1)'},
      {id:'bash',shell:'/bin/bash',command:'#!/bin/bash\n\nfor item in "$HOME"; do\n  printf "%s\\n" "$item"\ndone',output:'BASH_OUTPUT',language:'bash',label:'Bash (.sh)'},
      {id:'cmd',shell:'cmd.exe',command:'@echo off\r\nset NAME=world\r\necho %NAME%',output:'CMD_OUTPUT',language:'dos',label:'CMD (.cmd)'},
      {id:'zsh',shell:'/bin/zsh',command:'echo "$HOME" # zsh',output:'ZSH_OUTPUT',language:'bash',label:'Zsh (.zsh)'},
    ];
    await page.evaluate(cases => {
      window.__shellCases=cases;
      const invoke=window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke=async(cmd,payload)=>{
        if(cmd==='mirror_archive') {
          if(payload.kind==='native')return {cursor:window.__mirror.seq,totalSteps:window.__mirror.steps.length,steps:window.__mirror.steps,removed:[]};
          const row=window.__shellCases.find(c=>'codex-item-'+c.id===payload.bubbleId);
          const raw=row.shell+' -Command '+row.command, text=raw+'\n\n'+row.output+'\n\n退出码：0';
          const chars=Array.from(text),offset=payload.offset||0,part=chars.slice(offset,offset+16000).join(''),next=offset+Array.from(part).length;
          return {text:part,nextOffset:next,totalChars:chars.length,done:next===chars.length,revision:'shell-v1',terminal:{
            commandStart:Array.from(row.shell+' -Command ').length,commandChars:Array.from(row.command).length,
            outputStart:Array.from(raw).length+2,outputChars:Array.from(row.output).length,shell:row.shell,exitCode:0}};
        }
        return invoke(cmd,payload);
      };
      const stamp=new Date().toISOString();
      window.__mirror.steps=cases.map(c=>({bubbleId:'codex-item-'+c.id,kind:'tool',label:'run_terminal_command_v2',status:'completed',
        createdAt:stamp,expandable:true,detail:c.command,revision:'shell-v1',facet:{type:'chatgpt',activity:'command',command:c.command,shell:c.shell}}));
      window.__mirror.order=window.__mirror.steps.map(s=>s.bubbleId);window.__emitMirror();
    },cases);
    const selector='.linger-ui-mirror-live--chatgpt';
    await page.waitForSelector(selector+' .linger-ui-chatgpt-activity__head');
    await page.$eval(selector+' .linger-ui-chatgpt-activity__head',el=>el.click());
    await page.waitForFunction(()=>document.querySelectorAll('.linger-ui-mirror-live--chatgpt .linger-ui-mirror__term-out').length===4);
    for(const row of cases) {
      const result=await page.$eval(selector+' [data-step-id="codex-item-'+row.id+'"]',el=>({
        label:el.querySelector('.linger-ui-code-block-lang').textContent,
        command:el.querySelector('code').textContent,language:el.querySelector('code').className,
        output:el.querySelector('.linger-ui-mirror__term-out').textContent,
        tokens:el.querySelectorAll('code [class^="hljs-"]').length,
        overflow:el.scrollWidth>el.clientWidth+1,script:!!el.querySelector('script'),
      }));
      assert.equal(result.label,row.label);assert.equal(result.command,row.command);assert.equal(result.output,row.output);
      assert.ok(result.language.includes('language-'+row.language));assert.ok(result.tokens>0,'Real grammar highlights '+row.id);
      assert.equal(result.overflow,false);assert.equal(result.script,false);
    }
    await page.click(selector+' [data-step-id="codex-item-ps"] .linger-ui-code-block-copy');
    await page.waitForFunction(() => typeof window.__copied === 'string', {timeout:3000});
    assert.equal(await page.evaluate(()=>window.__copied),original,'Copy excludes the shell prompt and process output');
    fs.mkdirSync(path.join(root,'.linger-recon'),{recursive:true});
    await page.$eval('.linger-ui-msgs',el=>{el.style.scrollBehavior='auto';el.scrollTop=el.scrollHeight;});
    await page.screenshot({path:path.join(root,'.linger-recon/mirror-shell-format.png'),fullPage:true});
    assert.deepEqual(errors,[]);
    console.log('PASS: interpreter precedence, script extensions, pending shell metadata, exact Unicode boundaries, PowerShell/Bash/CMD/Zsh grammar, copy, output separation, no HTML execution or page errors.');
  } finally {await browser.close();server.close();server.closeAllConnections();}
})().catch(error=>{console.error(error.stack);server.close();server.closeAllConnections();process.exitCode=1;});
