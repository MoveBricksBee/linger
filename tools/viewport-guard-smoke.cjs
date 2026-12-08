// Behavior checks for DPI/zoom, transient native resize, abandoned debugger
// emulation, hidden windows and recovery throttling. No real chats are touched.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), vm = require('node:vm');
const source = fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-viewport.js'), 'utf8');
function fixture({ width = 800, height = 600, dpr = 1.5, native = {width:1920,height:1230}, framed = false } = {}) {
  let now = 100000, serial = 0, calls = [], timers = new Map(), fail = false;
  const events = new Map();
  const window = { innerWidth:width, innerHeight:height, devicePixelRatio:dpr,
    addEventListener:(key, fn)=>events.set(key, fn), removeEventListener:key=>events.delete(key),
    __TAURI_INTERNALS__:{invoke:async (command, payload)=>{
      calls.push({command,payload});
      if(fail)throw Error('IPC unavailable');
      return command==='plugin:window|inner_size'?native:true;
    }} };
  window.top=framed?{}:window;
  const document = { visibilityState:'visible', addEventListener:window.addEventListener, removeEventListener:window.removeEventListener };
  const context = vm.createContext({window,document,console:{warn(){}},Date:{now:()=>now},
    setTimeout:(fn,ms)=>{const id=++serial;timers.set(id,{fn,ms});return id;},clearTimeout:id=>timers.delete(id)});
  vm.runInContext(source,context);
  return {window,document,events,timers,calls,native,context,
    check:()=>window.lingerViewportGuard.check(),
    repairs:()=>calls.filter(c=>c.command==='repair_main_viewport'),
    advance:ms=>{now+=ms;}, fail:()=>{fail=true;}};
}
(async()=>{
  const abandoned=fixture();await abandoned.check();assert.equal(abandoned.repairs().length,0);
  await abandoned.check();assert.equal(abandoned.repairs().length,1,'Stable 800x600 override is repaired');
  assert.equal(abandoned.repairs()[0].payload.dpr,1.5);
  await abandoned.check();await abandoned.check();assert.equal(abandoned.repairs().length,1,'Recovery is throttled');
  abandoned.advance(5000);await abandoned.check();assert.equal(abandoned.repairs().length,2,'Failed recovery can retry');

  for(const [width,height,dpr] of [[1280,820,1.5],[1024,656,1.875],[1920,1230,1],[1280.5,820,1.5]]){
    const normal=fixture({width,height,dpr});await normal.check();await normal.check();
    assert.equal(normal.repairs().length,0,'Native DPI and browser zoom are preserved');
  }
  const narrow=fixture({width:800,height:600,dpr:1.5,native:{width:1200,height:900}});
  await narrow.check();await narrow.check();assert.equal(narrow.repairs().length,0,'A real 800x600 window stays narrow');
  const resize=fixture();await resize.check();resize.window.innerWidth=1280;resize.window.innerHeight=820;
  await resize.check();assert.equal(resize.repairs().length,0,'One-frame native resize is ignored');
  const hidden=fixture();hidden.document.visibilityState='hidden';await hidden.check();assert.equal(hidden.calls.length,0);
  const zero=fixture({native:{width:0,height:0}});await zero.check();await zero.check();assert.equal(zero.repairs().length,0);
  const missing=fixture();delete missing.window.__TAURI_INTERNALS__;await missing.check();assert.equal(missing.calls.length,0);
  const failed=fixture();failed.fail();await failed.check();assert.equal([...failed.timers.values()][0].ms,10000);
  const stopped=fixture();stopped.window.lingerViewportGuard.stop();await stopped.check();
  assert.equal(stopped.calls.length,0);assert.equal(stopped.timers.size,0);assert.equal(stopped.events.size,0);
  const duplicate=fixture();const instance=duplicate.window.lingerViewportGuard;
  vm.runInContext(source,duplicate.context);assert.equal(duplicate.window.lingerViewportGuard,instance);
  const frame=fixture({framed:true});assert.equal(frame.window.lingerViewportGuard,undefined);assert.equal(frame.timers.size,0);
  const concurrent=fixture();await Promise.all([concurrent.check(),concurrent.check()]);assert.equal(concurrent.calls.length,1);
  const invalid=fixture({dpr:NaN});await invalid.check();await invalid.check();assert.equal(invalid.repairs().length,0);

  // All current native-PC probes must explicitly preserve the viewport. Include
  // local top-level probes, but not historical source snapshots/backups.
  const roots=[__dirname,path.join(__dirname,'../.linger-recon')];let connections=0;
  for(const root of roots.filter(root=>fs.existsSync(root)))for(const name of fs.readdirSync(root).filter(n=>/\.[cm]?js$/.test(n))){
    const code=fs.readFileSync(path.join(root,name),'utf8');
    for(const match of code.matchAll(/\bpuppeteer\.connect\(\s*\{([\s\S]*?)\}\s*\)/g)){
      connections++;assert.match(match[1],/\bdefaultViewport\s*:\s*null\b/,name+' must preserve the native viewport');
    }
  }
  assert.ok(connections>0);console.log('PASS: viewport recovery, DPI/zoom, debounce, hidden/zero/IPC, throttle, teardown; '+connections+' native connections preserve viewport');
})().catch(error=>{console.error(error);process.exitCode=1;});
