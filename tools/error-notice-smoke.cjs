// Full shipped desktop + native dialog fixture; no native window or model calls.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture=fs.readFileSync(path.join(__dirname,'chatgpt-scroll-smoke.cjs'),'utf8');
const {server}=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async () =>'))+'\nreturn {server};')(require,__dirname);
const output=process.env.LINGER_TEST_OUTPUT ? path.resolve(process.env.LINGER_TEST_OUTPUT) : path.resolve(__dirname,'../output/error-notice-20261116');
const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
(async()=>{
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));let browser;
  const errors=[],checks=[];fs.mkdirSync(output,{recursive:true});
  try{
    browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run']});
    const page=await browser.newPage();page.on('pageerror',error=>errors.push(error.message));
    await page.setViewport({width:1280,height:900});await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
    await page.waitForSelector('.linger-ui-composer__editable');
    const opened=()=>page.waitForSelector('.linger-notice[data-state="open"]',{visible:true});
    const closed=()=>page.waitForFunction(()=>!document.querySelector('.linger-notice'));
    const notify=(text,tone='error',options={})=>page.evaluate(({text,tone,options})=>lingerInteractions.notify(text,tone,options),{text,tone,options});
    await notify('已接收','success');assert.equal(await page.$('.linger-notice'),null);
    await notify('已复制完整路径：C:/error/失败样例.txt','success');assert.equal(await page.$('.linger-notice'),null,'A copied filename is not an operation failure');
    await page.evaluate(()=>lingerInteractions.notify('已删除「未完成的 error 失败报告」','success',{confirmed:true}));
    assert.equal(await page.$('.linger-notice'),null,'Names cannot turn a confirmed operation into an exception');
    assert.equal(await page.$eval('.linger-feedback-signal',el=>el.textContent),'','Routine confirmations have no visible words');
    await page.focus('.linger-ui-composer__editable');
    await notify('连接中断，暂未发送。你的草稿仍已保留。');await opened();
    assert.match(await page.$eval('.linger-notice-message',el=>el.innerText),/连接中断/);
    assert.equal(await page.evaluate(()=>document.activeElement.matches('.linger-ui-composer__editable')),true,'Popup does not steal draft focus');
    await notify('连接中断，暂未发送。你的草稿仍已保留。');await notify('连接中断，暂未发送。你的草稿仍已保留。');
    assert.equal(await page.$$eval('.linger-notice',els=>els.length),1);
    assert.equal(await page.$eval('.linger-notice-count',el=>el.textContent),'× 3');
    await notify('已复制','success');assert.equal(await page.$$eval('.linger-notice',els=>els.length),1,'Success never erases an unresolved exception');
    await notify('这条消息的投递结果还需核对，请先查看原会话。','warning');
    assert.equal(await page.$eval('.linger-notice-count',el=>el.hidden),true);
    assert.equal(await page.$eval('.linger-notice',el=>el.dataset.tone),'warning');
    await page.keyboard.press('Escape');await closed();checks.push('automatic full-text exception; quiet successes; focus preserved; repeat dedup; success preserves errors; Escape');

    await page.evaluate(()=>{
      const dialog=document.createElement('dialog');dialog.id='notice-modal-fixture';dialog.style.cssText='width:460px;padding:28px';
      dialog.innerHTML='<h2>保存项目设置</h2><label>项目目录<input id="notice-modal-input" value="C:/projects/shop-api"></label><button id="notice-modal-save">保存</button>';
      document.body.append(dialog);dialog.showModal();dialog.querySelector('input').focus();
      lingerInteractions.notify('保存失败：目录暂不可写。请检查目录权限后重新保存。','error',{target:dialog.querySelector('button')});
    });
    await opened();
    const inModal=await page.evaluate(()=>{
      const layer=document.querySelector('.linger-notice-layer'),close=layer.querySelector('.linger-notice-close'),r=close.getBoundingClientRect(),hit=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);
      return{parent:layer.parentElement.id,hit:hit===close||close.contains(hit),focus:document.activeElement.id};
    });
    assert.deepEqual(inModal,{parent:'notice-modal-fixture',hit:true,focus:'notice-modal-input'},'Exception is reachable above the active native dialog');
    fs.writeFileSync(path.join(output,'native-dialog-error.png'),await page.screenshot());
    await page.keyboard.press('Escape');await closed();assert.equal(await page.$eval('#notice-modal-fixture',el=>el.open),true,'First Escape dismisses only the exception');
    await notify('弹窗关闭后，这条异常仍可查看。');await opened();
    await page.$eval('#notice-modal-fixture',el=>el.close());
    await page.waitForFunction(()=>document.querySelector('.linger-notice-layer')?.parentElement===document.body);
    assert.equal(await page.$eval('.linger-notice',el=>el.getBoundingClientRect().width>0),true);
    await page.click('.linger-notice-close');
    await notify('关闭中又收到的异常，应保持可见。');await opened();
    assert.match(await page.$eval('.linger-notice-message',el=>el.innerText),/关闭中又收到/);
    assert.equal(await page.$$eval('.linger-notice',els=>els.length),1);checks.push('native dialog top layer; dialog navigation; interrupted exit/reopen; latest exception wins');

    await page.evaluate(()=>{
      window.errorCopyWrites=[];
      window.lingerFormat.copyText=text=>{errorCopyWrites.push(text);return new Promise(resolve=>window.finishErrorCopy=resolve);};
    });
    assert.equal(await page.$eval('.linger-notice-details',el=>el.hidden),true);
    await page.focus('.linger-notice-toggle');await page.keyboard.press('Enter');
    assert.equal(await page.$eval('.linger-notice-toggle',el=>el.getAttribute('aria-expanded')),'true');
    await page.click('.linger-notice-copy');await page.$eval('.linger-notice-copy',el=>{el.click();el.click();});
    assert.equal(await page.evaluate(()=>errorCopyWrites.length),1);
    await page.evaluate(()=>finishErrorCopy());await page.waitForSelector('.linger-notice-copy[data-linger-feedback="success"]');
    assert.equal(await page.evaluate(()=>errorCopyWrites[0]),'关闭中又收到的异常，应保持可见。');
    await page.evaluate(()=>{window.lingerFormat.copyText=async()=>{throw Error('clipboard denied');};});
    await page.click('.linger-notice-copy');await page.waitForSelector('.linger-notice-copy-error:not([hidden])');
    assert.equal(await page.$$eval('.linger-notice',els=>els.length),1,'Clipboard failure does not recurse into another popup');
    await page.evaluate(()=>{window.lingerFormat.copyText=()=>new Promise(resolve=>window.finishStaleCopy=resolve);});
    await page.click('.linger-notice-copy');
    await notify('新的异常内容，不应得到上一条复制的成功状态。');await page.evaluate(()=>finishStaleCopy());
    assert.equal(await page.$eval('.linger-notice-copy',el=>el.dataset.lingerFeedback),undefined);
    assert.equal(await page.$eval('.linger-notice-details',el=>el.hidden),true);
    assert.equal(await page.$eval('.linger-notice-toggle',el=>el===document.activeElement),true);
    checks.push('keyboard disclosure; copy original error only; duplicate guard; clipboard failure visible; stale copy cannot mark a new error');
    await page.click('.linger-notice-close');await closed();

    for(const theme of ['graphite','daylight']){
      await page.evaluate(theme=>{__responses.get_state.settings.colorTheme=theme;__responses.get_local_settings.colorTheme=theme;__emitState();},theme);
      await page.waitForFunction(theme=>document.documentElement.dataset.lingerTheme===theme,{},theme);
      await notify('连接暂时中断，消息尚未发送。\n草稿和附件仍已保留，可在连接恢复后重新操作。');await opened();
      fs.writeFileSync(path.join(output,theme+'-error.png'),await page.screenshot());
      const fit=await page.$eval('.linger-notice',el=>{const r=el.getBoundingClientRect();return{fits:r.left>=0&&r.right<=innerWidth&&r.bottom<=innerHeight,bg:getComputedStyle(el).backgroundImage};});
      assert.equal(fit.fits,true);assert.ok(fit.bg.includes('gradient'));
      await page.click('.linger-notice-close');await closed();
    }
    const longError='连接中断\n' + '本次请求需要检查桌面端连接。\n'.repeat(40);
    await notify(longError);await opened();
    assert.equal(await page.$eval('.linger-notice-message',el=>el.scrollHeight>el.clientHeight),true);
    await page.click('.linger-notice-toggle');
    assert.deepEqual(await page.$eval('.linger-notice-raw',el=>({
      text:el.textContent,scrolls:el.scrollHeight>el.clientHeight,
    })),{text:longError,scrolls:true});
    await page.keyboard.press('Escape');await closed();
    await notify('可以直接重试。','error',{autoDismissMs:650});await opened();
    assert.equal(await page.$eval('.linger-notice',el=>{
      const r=el.getBoundingClientRect();return Math.abs(r.left+r.width/2-innerWidth/2)<=1;
    }),true);
    await page.hover('.linger-notice-toggle');await pause(750);await opened();
    await page.click('.linger-notice-toggle');await page.mouse.move(10,300);
    await pause(750);await opened();
    await page.click('.linger-notice-toggle');await page.mouse.move(10,300);await closed();
    await notify('正在核对发送结果。','warning');await opened();await pause(750);await opened();
    await page.keyboard.press('Escape');await closed();
    checks.push('centered layout; delayed dismissal; pause on hover or expanded details; persistent warning');
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    await notify('减少动画时，异常内容同样自动可见。');await opened();
    assert.equal(await page.$eval('.linger-notice',el=>el.getAnimations({subtree:true}).length),0);
    await page.keyboard.press('Escape');await closed();
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'no-preference'}]);
    await page.evaluate(()=>document.documentElement.dataset.perf='max');
    await notify('最高性能模式保留完整内容和静态状态。');await opened();
    assert.equal(await page.$eval('.linger-notice',el=>el.getAnimations({subtree:true}).length),0);
    await page.keyboard.press('Escape');await closed();await page.evaluate(()=>delete document.documentElement.dataset.perf);
    const motion=await page.createCDPSession();await motion.send('Animation.enable');await motion.send('Animation.setPlaybackRate',{playbackRate:.1});
    await notify('低速回放确认浮层连续进入，不跳变。');await pause(250);
    const opacity=await page.$eval('.linger-notice',el=>parseFloat(getComputedStyle(el).opacity));assert.ok(opacity>0&&opacity<1);
    assert.equal(await page.$eval('.linger-notice',el=>el.getAnimations()[0].effect.getKeyframes()[1].transform),'translateY(2px) scale(1.012)');
    fs.writeFileSync(path.join(output,'slow-motion.png'),await page.screenshot());
    await motion.send('Animation.setPlaybackRate',{playbackRate:1});await motion.detach();await opened();
    await page.keyboard.press('Escape');await closed();
    checks.push('dark/light themes; scrollable long details; reduced motion; max performance; 10% animation replay');
    assert.deepEqual(errors,[]);fs.writeFileSync(path.join(output,'report.json'),JSON.stringify({ok:true,checks},null,2));console.log('PASS '+checks.join('\nPASS ')+'\nScreenshots: '+output);
  }finally{if(browser)await browser.close();await new Promise(resolve=>server.close(resolve));}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
