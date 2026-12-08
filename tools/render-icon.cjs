/**
 * 把 `src-tauri/icon-source.svg` 光栅化成 1024×1024 的 `src-tauri/app-icon.png`，
 * 顺带出一张多尺寸对照图，用来判断「缩到 16px 还认不认得出」。
 *
 * 用无头 Edge 而不是引一个 SVG 渲染库：`tools/panel-preview.cjs` 已经在用同一条路，
 * 机器上不必多装一份依赖，渲染结果也和 WebView2 同源（都是 Chromium）。
 *
 * 跑法：
 *   node tools/render-icon.cjs             # 出 app-icon.png
 *   node tools/render-icon.cjs --sheet     # 顺带出多尺寸对照图
 *   node tools/render-icon.cjs --favicon   # 顺带出前端那张 linger-icon.png
 *
 * 出完 app-icon.png 之后还要跑 `cargo tauri icon src-tauri/app-icon.png` 才会
 * 铺到 `src-tauri/icons/` 那一堆尺寸上——这一步故意不代劳，因为它会顺手重写
 * android / ios 那 33 个文件，值得由人显式发起。
 */
const fs = require('fs')
const os = require('os')
const path = require('path')
const { spawnSync } = require('child_process')

const ROOT = path.join(__dirname, '..')
const SVG = path.join(ROOT, 'src-tauri', 'icon-source.svg')
const OUT = path.join(ROOT, 'src-tauri', 'app-icon.png')
const SHEET = path.join(ROOT, 'src-tauri', 'icon-preview.png')
const FAVICON = path.join(ROOT, 'frontend', 'assets', 'linger-icon.png')

const BROWSERS = [
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
  'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
  'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe'
]

const browser = BROWSERS.find((p) => fs.existsSync(p))
if (!browser) {
  console.error('找不到 Edge 或 Chrome，没法光栅化。')
  process.exit(1)
}

const svg = fs.readFileSync(SVG, 'utf8').replace(/<\?xml[^>]*\?>\s*/, '')
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-icon-'))

/** 截图页一律零边距、零背景色，透明角才不会被刷成白的。 */
function shoot(html, out, w, h, transparent) {
  const page = path.join(dir, `p${Date.now()}-${w}x${h}.html`)
  fs.writeFileSync(page, html, 'utf8')
  fs.rmSync(out, { force: true })
  const args = [
    '--headless=new',
    '--disable-gpu',
    '--hide-scrollbars',
    '--force-device-scale-factor=1',
    `--window-size=${w},${h}`,
    `--screenshot=${out}`,
    `file:///${page.replace(/\\/g, '/')}`
  ]
  if (transparent) args.splice(3, 0, '--default-background-color=00000000')
  const r = spawnSync(browser, args, { encoding: 'utf8', windowsHide: true, timeout: 90_000 })
  if (!fs.existsSync(out)) {
    console.error('截图没生成。\n' + (r.stderr || r.stdout || '').trim() + '\n页面留在：' + page)
    process.exit(1)
  }
}

const bare = `<!doctype html><html><head><meta charset="utf-8"><style>
  html,body{margin:0;padding:0;background:transparent}
  svg{display:block}
</style></head><body>${svg}</body></html>`

shoot(bare, OUT, 1024, 1024, true)
console.log('母图：' + OUT + '  (1024×1024)')

if (process.argv.includes('--favicon')) {
  // index.html 那一枚。Tauri 的 WebView 不画标签页，所以它其实不出现在界面任何
  // 地方——同步它只是不想让仓库里再留一处 Linger 时代的绿色旧图。256 够用。
  const small = bare.replace('<svg ', '<svg style="width:256px;height:256px" ')
  shoot(small, FAVICON, 256, 256, true)
  console.log('前端图标：' + FAVICON + '  (256×256)')
}

if (process.argv.includes('--sheet')) {
  // 深浅两条底：任务栏和标题栏一深一浅，图标在哪边糊了要看得见。
  const sizes = [16, 24, 32, 48, 64, 128, 256]
  const row = (bg, label) => `
    <div class="row" style="background:${bg}">
      <span class="tag" style="color:${label}">${bg}</span>
      ${sizes.map((s) => `<div class="cell"><div class="box" style="width:${s}px;height:${s}px">${svg}</div><b style="color:${label}">${s}</b></div>`).join('')}
    </div>`
  const sheet = `<!doctype html><html><head><meta charset="utf-8"><style>
    html,body{margin:0;padding:0;font:12px/1.4 "Segoe UI",sans-serif}
    .row{display:flex;align-items:flex-end;gap:22px;padding:20px 24px}
    .tag{width:78px;font-variant-numeric:tabular-nums;opacity:.7}
    .cell{display:flex;flex-direction:column;align-items:center;gap:6px}
    .box svg{display:block;width:100%;height:100%}
    b{font-weight:600;opacity:.75}
  </style></head><body>
    ${row('#111318', '#e6e6f0')}
    ${row('#f3f4f8', '#20222a')}
    ${row('#2b2140', '#e6e6f0')}
  </body></html>`
  shoot(sheet, SHEET, 800, 990, false)
  console.log('对照图：' + SHEET)
}

fs.rmSync(dir, { recursive: true, force: true })
