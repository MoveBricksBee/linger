// Read-only native WebView sampling. No prompts, navigation or viewport changes.
'use strict';
const fs = require('node:fs'), path = require('node:path'), assert = require('node:assert/strict');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const option = (name, fallback) => { const i = process.argv.indexOf(name); return i < 0 ? fallback : process.argv[i + 1]; };
const duration = Number(option('--duration', 12000));
assert.ok(Number.isFinite(duration) && duration >= 1000 && duration <= 45000, 'Sampling duration must be 1000–45000 ms');
const output = path.resolve(option('--output', '.linger-recon/desktop-performance/live.json'));
(async () => {
  const bridgePort = Number(fs.readFileSync(process.env.LINGER_BRIDGE_PORT_FILE || path.join(process.env.USERPROFILE, '.cursor/linger-bridge.port'), 'utf8').trim());
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + option('--port', 9336), defaultViewport: null });
  let page, client;
  try {
    for (const candidate of await browser.pages()) {
      const url = new URL(candidate.url());
      if (url.origin !== 'http://tauri.localhost' || !['/', '/index.html'].includes(url.pathname)) continue;
      const port = await candidate.evaluate(async () => (await window.__TAURI_INTERNALS__?.invoke('get_state'))?.bridgePort).catch(() => null);
      if (port === bridgePort) { page = candidate; break; }
    }
    assert.ok(page, 'Find the intended main window by bridgePort');
    const inventory = await page.evaluate(async () => {
      const state = await window.__TAURI_INTERNALS__.invoke('get_state');
      return { bridgePort: state.bridgePort, sessions: state.sessions.length,
        messages: state.sessions.reduce((n, row) => n + (row.messages?.length || 0), 0),
        messageChars: state.sessions.reduce((n, row) => n + (row.messages || []).reduce((sum, m) => sum + (m.body?.length || 0), 0), 0),
        domNodes: document.querySelectorAll('*').length, width: innerWidth, height: innerHeight,
        visibility: document.visibilityState };
    });
    await page.evaluate(() => {
      const tasks = [], delays = []; let last = performance.now();
      const observer = new PerformanceObserver(list => { for (const entry of list.getEntries()) tasks.push(entry.duration); });
      observer.observe({ type: 'longtask', buffered: false });
      const timer = setInterval(() => { const now = performance.now(); delays.push(Math.max(0, now - last - 50)); last = now; }, 50);
      window.__lingerPerfProbe = { tasks, delays, observer, timer };
    });
    client = await page.createCDPSession();
    await client.send('Profiler.enable');
    await client.send('Profiler.start');
    await new Promise(resolve => setTimeout(resolve, duration));
    const { profile } = await client.send('Profiler.stop');
    const timing = await page.evaluate(() => {
      const p = window.__lingerPerfProbe; clearInterval(p.timer); p.observer.disconnect(); delete window.__lingerPerfProbe;
      const stats = list => { list.sort((a, b) => a - b); return { count: list.length, totalMs: Math.round(list.reduce((a,b) => a+b, 0)), maxMs: Math.round(list.at(-1) || 0), p95Ms: Math.round(list[Math.floor(list.length * .95)] || 0) }; };
      return { longTasks: stats(p.tasks), eventLoopDelay: stats(p.delays) };
    });
    const nodes = new Map(profile.nodes.map(node => [node.id, node])), totals = new Map();
    for (let i = 0; i < (profile.samples || []).length; i++) {
      const node = nodes.get(profile.samples[i]), frame = node.callFrame;
      const key = JSON.stringify([frame.functionName || '(anonymous)', frame.url, frame.lineNumber + 1]);
      totals.set(key, (totals.get(key) || 0) + (profile.timeDeltas?.[i] || 0));
    }
    const topFunctions = [...totals].sort((a,b) => b[1] - a[1]).slice(0, 30).map(([key, us]) => { const [name,url,line] = JSON.parse(key); return { name, url, line, selfMs: Math.round(us / 1000) }; });
    const report = { checkedAt: new Date().toISOString(), durationMs: duration, inventory, ...timing, topFunctions, promptsSent: 0, nativeViewportChanged: false };
    fs.mkdirSync(path.dirname(output), { recursive: true });
    fs.writeFileSync(output, JSON.stringify(report, null, 2));
    fs.writeFileSync(output.replace(/\.json$/, '') + '.cpuprofile', JSON.stringify(profile));
    console.log(JSON.stringify(report, null, 2));
  } finally {
    if (page) await page.evaluate(() => { const p = window.__lingerPerfProbe; if (p) { clearInterval(p.timer); p.observer.disconnect(); delete window.__lingerPerfProbe; } }).catch(() => {});
    if (client) await client.detach().catch(() => {});
    await browser.disconnect();
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
