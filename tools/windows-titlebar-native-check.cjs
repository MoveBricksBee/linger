// Run only against examples/windows_chrome_check.exe, not the user's live app.
// Usage: node tools/windows-titlebar-native-check.cjs <example-pid> [cdp-port]
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const {execFileSync}=require('node:child_process');
const puppeteer=require(path.join(require('node:os').tmpdir(),'linger-mobile-probe/node_modules/puppeteer-core'));
const examplePid=process.argv[2],port=process.argv[3]||'9348';
assert.match(examplePid||'',/^\d+$/,'Pass the isolated example PID');
const input=(action,...args)=>JSON.parse(execFileSync('python',[
  path.join(__dirname,'windows-titlebar-native-input.py'),examplePid,action,...args.map(String)
],{encoding:'utf8',windowsHide:true}));
const output=path.resolve(__dirname,'../.linger-recon/windows-titlebar');
(async()=>{
  const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:'+port,defaultViewport:null});
  try {
    const target=await browser.waitForTarget(target=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(target.url()),{timeout:15000});
    const page=await target.page();
    assert.ok(page,'Isolated Tauri main WebView');
    await page.waitForSelector('.linger-client-picker__trigger');
    await page.waitForSelector('.linger-windows-controls');
    await page.evaluate(()=>{
      window.__nativePresses=[];
      for(const type of ['mousedown','mouseup','dblclick'])window.addEventListener(type,event=>{
        window.__nativePresses.push({type,detail:event.detail,x:event.screenX,y:event.screenY,
          target:event.target.className,time:event.timeStamp});
      },true);
    });
    const native=()=>page.evaluate(async()=>{
      const label='linger-authorized-main',invoke=window.__TAURI_INTERNALS__.invoke;
      return {maximized:await invoke('plugin:window|is_maximized',{label}),
        minimized:await invoke('plugin:window|is_minimized',{label}),
        decorated:await invoke('plugin:window|is_decorated',{label}),
        width:innerWidth,height:innerHeight,dpr:devicePixelRatio,
        barHeight:document.querySelector('.linger-ui-titlebar').getBoundingClientRect().height,
        maxLabel:document.querySelector('[data-window-action="toggle_maximize"]').getAttribute('aria-label')};
    });
    const osBefore=input('place');
    assert.equal((await native()).decorated,false,'Native Windows decorations removed');
    // Tao retains WS_CAPTION for native snap/resize, but extends the client area
    // over it. The absence of a native title strip is a geometry assertion.
    assert.ok(osBefore.clientTop-osBefore.rect.top<=8,'Client area reaches the top edge');
    assert.equal((await native()).barHeight,44);
    await page.screenshot({path:path.join(output,'native-restored.png')});
    const control=action=>'.linger-windows-controls [data-window-action="'+action+'"]';
    await page.click(control('toggle_maximize'));
    await page.waitForFunction(()=>document.querySelector('.linger-windows-controls').dataset.maximized==='true');
    assert.equal(input('metrics').maximized,true,'Maximize affects the real HWND');
    const maximized=await native();
    assert.equal(maximized.maxLabel,'还原');
    await page.screenshot({path:path.join(output,'native-maximized.png')});
    await page.click(control('toggle_maximize'));
    await page.waitForFunction(()=>document.querySelector('.linger-windows-controls').dataset.maximized==='false');
    // Use actual OS pointer input to exercise the manual titlebar drag route.
    const point=await page.evaluate(()=>{
      const bar=document.querySelector('.linger-ui-titlebar');
      const interactive='button,a,input,select,[role="button"],[data-tauri-no-drag-region],.linger-client-engine,.base-select,.linger-env-status';
      for(let x=innerWidth/2;x<innerWidth-200;x+=20){
        const el=document.elementFromPoint(x,22);
        if(bar.contains(el)&&!el.closest(interactive))return{x:x*devicePixelRatio,y:22*devicePixelRatio};
      }
      throw Error('No blank native drag point');
    });
    const beforeDrag=input('metrics');
    const afterDrag=input('drag',point.x,point.y);
    assert.ok(afterDrag.rect.left-beforeDrag.rect.left>=30,'Real pointer drag moves the HWND: '+JSON.stringify({beforeDrag,afterDrag}));
    const beforeResize=input('metrics');
    const afterResize=input('resize');
    assert.ok(afterResize.rect.right-afterResize.rect.left > beforeResize.rect.right-beforeResize.rect.left+20,
      'Native border resize remains available: '+JSON.stringify({beforeResize,afterResize}));
    input('doubleclick',point.x,point.y);
    await page.waitForFunction(()=>document.querySelector('.linger-windows-controls').dataset.maximized==='true');
    assert.equal(input('metrics').maximized,true,'Real double-click maximizes the HWND');
    input('restore');
    await page.waitForFunction(()=>document.querySelector('.linger-windows-controls').dataset.maximized==='false');
    await page.click(control('minimize'));
    // CDP stays available while minimized; no emulation or viewport overrides.
    await page.waitForFunction(async()=>window.__TAURI_INTERNALS__.invoke('plugin:window|is_minimized',{label:'linger-authorized-main'}),{polling:100,timeout:5000});
    assert.equal(input('metrics').minimized,true,'Minimize affects the real HWND');
    input('restore');
    await page.waitForFunction(async()=>!(await window.__TAURI_INTERNALS__.invoke('plugin:window|is_minimized',{label:'linger-authorized-main'})),{polling:100,timeout:5000});
    await page.evaluate(()=>window.dispatchEvent(new CustomEvent('linger:open-settings')));
    await page.waitForSelector('.settings-drawer');
    await page.waitForFunction(()=>Math.abs(document.querySelector('.settings-drawer').getBoundingClientRect().right-innerWidth)<1);
    const settingsLayout=await page.evaluate(()=>{
      const drawer=document.querySelector('.settings-drawer');
      const close=drawer.querySelector('.linger-ui-drawer__header button');
      const controls=document.querySelector('.linger-windows-controls');
      const box=el=>el.getBoundingClientRect().toJSON();
      const reachable=el=>{
        const r=box(el),hit=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);
        return hit===el||el.contains(hit);
      };
      return {drawer:box(drawer),close:box(close),controls:box(controls),
        footer:box(drawer.querySelector('.linger-ui-drawer__footer')),
        reachable:reachable(close)&&[...controls.children].every(reachable),height:innerHeight};
    });
    assert.ok(settingsLayout.close.top>=settingsLayout.controls.bottom&&settingsLayout.reachable,
      'Settings and window close buttons remain separate and reachable: '+JSON.stringify(settingsLayout));
    assert.ok(settingsLayout.footer.bottom<=settingsLayout.height,'Settings footer remains in the native window');
    await page.click('.settings-drawer .linger-ui-drawer__header button');
    await page.waitForFunction(()=>!document.querySelector('.settings-drawer')?.getBoundingClientRect().width);
    assert.equal(input('metrics').minimized,false,'Settings close leaves the native window open');
    await page.evaluate(()=>window.dispatchEvent(new CustomEvent('linger:open-settings')));
    await page.waitForSelector('.settings-drawer');
    await page.click(control('toggle_maximize'));
    await page.waitForFunction(()=>document.querySelector('.linger-windows-controls').dataset.maximized==='true');
    await page.click(control('toggle_maximize'));
    await page.waitForFunction(()=>document.querySelector('.linger-windows-controls').dataset.maximized==='false');
    const result={ok:true,osBefore,maximized,beforeDrag,afterDrag,beforeResize,afterResize,
      final:await native(),settingsLayout,checks:['caption removed','44px single row','maximize/restore','OS pointer drag','border resize',
        'OS double-click','minimize/restore','settings close separated from window close','settings footer visible','controls above settings','native close'],promptsSent:0};
    await page.screenshot({path:path.join(output,'native-settings.png')});
    const destroyed=new Promise(resolve=>page.once('close',resolve));
    await page.click(control('close')).catch(error=>{
      if(!/Target closed|Session closed/.test(error.message))throw error;
    });
    await Promise.race([destroyed,new Promise((_,reject)=>setTimeout(()=>reject(Error('Native close did not destroy window')),5000))]);
    fs.writeFileSync(path.join(output,'native-result.json'),JSON.stringify(result,null,2));
    console.log(JSON.stringify(result));
  } finally {browser.disconnect();}
})().catch(error=>{console.error(error);process.exitCode=1;});
