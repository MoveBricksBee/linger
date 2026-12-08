// A native WebView can retain a debugger's 800x600 viewport after it disconnects.
// Compare physical pixels, so normal browser zoom and Windows DPI stay intact.
(function () {
  'use strict';
  if (window.top !== window || window.lingerViewportGuard) return;
  const label = 'linger-authorized-main';
  let busy = false, stopped = false, mismatch = '', timer, lastRepair = 0;
  const schedule = (delay = 2000) => {
    clearTimeout(timer);
    if (!stopped) timer = setTimeout(check, delay);
  };
  async function check() {
    if (stopped || busy) return;
    busy = true;
    let delay = 2000;
    try {
      const invoke = window.__TAURI_INTERNALS__?.invoke;
      if (!invoke || document.visibilityState === 'hidden') { mismatch = ''; return; }
      const native = await invoke('plugin:window|inner_size', { label });
      const width = window.innerWidth, height = window.innerHeight, dpr = window.devicePixelRatio;
      if (![width, height, dpr, native.width, native.height].every(n => Number.isFinite(n) && n > 0)
          || (Math.abs(width * dpr - native.width) <= 3 && Math.abs(height * dpr - native.height) <= 3)) {
        mismatch = '';
        return;
      }
      const sample = [width, height, dpr, native.width, native.height].join(':');
      // Require two stable observations: native resize and DPI events can land
      // a frame before Chromium updates its viewport.
      if (sample !== mismatch) { mismatch = sample; delay = 250; return; }
      if (Date.now() - lastRepair < 5000) return;
      lastRepair = Date.now();
      await invoke('repair_main_viewport', { width, height, dpr });
      mismatch = '';
    } catch (error) {
      console.warn('[viewport] recovery check failed:', String(error));
      delay = 10000;
    } finally { busy = false; schedule(delay); }
  }
  const wake = () => schedule(250);
  window.addEventListener('resize', wake);
  window.addEventListener('focus', wake);
  document.addEventListener('visibilitychange', wake);
  window.lingerViewportGuard = {
    version: 1, check,
    stop() {
      stopped = true; clearTimeout(timer);
      window.removeEventListener('resize', wake);
      window.removeEventListener('focus', wake);
      document.removeEventListener('visibilitychange', wake);
    }
  };
  schedule(1000);
}());
