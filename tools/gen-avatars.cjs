/**
 * 生成随包发的内置用户头像：`frontend/avatars/linger-01.svg … linger-24.svg`。
 *
 * 为什么是生成的而不是找一套图：原版那 76 张 `/avatars/avatar_N.jpeg` 是 Linger 服务端
 * 的资源，这个包里从来没有过；自己画一套 SVG 纯文本、每张不到 1KB、任意 DPI 都清晰，
 * 也没有版权问题。6 个卡通人物 × 4 组糖果渐变 = 24 张，按配色分组排（同一配色的 6 张连着）。
 *
 * 输出是**确定性**的：同样的代码跑一万遍得到逐字节相同的文件，所以冒烟可以拿
 * `--check` 当漂移检查——有人手改了某张 SVG 或漏跑了生成器，当场红。
 *
 * 跑法：
 *   node tools/gen-avatars.cjs            # 写 24 张到 frontend/avatars/
 *   node tools/gen-avatars.cjs --check    # 只比对不落盘；有差异 exit 1
 *   node tools/gen-avatars.cjs --sheet [out.png]
 *                                         # 顺带用无头 Edge 出一张 28 / 48 / 52px 三档对照图，
 *                                         # 看「缩到气泡那么小还认不认得出」
 *
 * 画面约定（三处 `<img>` 都要用）：
 *   - viewBox 64×64，`<rect>` 满铺渐变、**不自带圆角**——气泡 8px、设置预览 4px、
 *     选择框 50%，圆角交给各自的 `border-radius`，图自己带圆角会在 50% 那档露出直角缝。
 *   - 脸是偏上的奶油色大圆，底下渐变当衣服/背景露一圈；28px 靠发型与表情分辨，
 *     不靠细线。配件（帽檐、马尾、镜框）画在脸圆上缘内侧，圆形裁切切不掉。
 *
 * `linger-01`（紫色 · 短发笑）是默认头像，`frontend/assets/linger-avatar.js` 的
 * `lingerAvatarDefault` 与它绑定；改顺序前先改那边。
 */
const fs = require("fs");
const os = require("os");
const path = require("path");
const { spawnSync } = require("child_process");

const ROOT = path.join(__dirname, "..");
const OUT_DIR = path.join(ROOT, "frontend", "avatars");
const PREFIX = "linger-";

/** 四组糖果渐变（左上 → 右下）。浅到中，奶油脸才压得住、也不刺。 */
const PALETTES = [
  { name: "violet", from: "#c4b5fd", to: "#7c6ff7" },
  { name: "ocean", from: "#7dd3fc", to: "#3b82f6" },
  { name: "mint", from: "#6ee7b7", to: "#10b981" },
  { name: "sunset", from: "#fdba74", to: "#f43f5e" },
];

const FACE = "#fff6e8";
const INK = "#2a2438";
const BLUSH = "#ff8aa0";

function faceCircle() {
  return ['<circle cx="32" cy="36" r="18" fill="' + FACE + '"/>'];
}

function blush() {
  return [
    '<circle cx="23.5" cy="40.5" r="3.1" fill="' + BLUSH + '" fill-opacity=".42"/>',
    '<circle cx="40.5" cy="40.5" r="3.1" fill="' + BLUSH + '" fill-opacity=".42"/>',
  ];
}

function eyesOpen() {
  return [
    '<circle cx="25.5" cy="35" r="2.55" fill="' + INK + '"/>',
    '<circle cx="38.5" cy="35" r="2.55" fill="' + INK + '"/>',
    '<circle cx="26.35" cy="34.15" r=".85" fill="#fff"/>',
    '<circle cx="39.35" cy="34.15" r=".85" fill="#fff"/>',
  ];
}

function eyesWink() {
  return [
    '<path d="M22.4 35.2 Q25.5 32.4 28.6 35.2" fill="none" stroke="' + INK + '" stroke-width="1.8" stroke-linecap="round"/>',
    '<circle cx="38.5" cy="35" r="2.55" fill="' + INK + '"/>',
    '<circle cx="39.35" cy="34.15" r=".85" fill="#fff"/>',
  ];
}

function eyesSleepy() {
  return [
    '<path d="M22.6 35.4 Q25.5 33.2 28.4 35.4" fill="none" stroke="' + INK + '" stroke-width="1.8" stroke-linecap="round"/>',
    '<path d="M35.6 35.4 Q38.5 33.2 41.4 35.4" fill="none" stroke="' + INK + '" stroke-width="1.8" stroke-linecap="round"/>',
  ];
}

function smileMouth() {
  return [
    '<path d="M28.2 42.6 Q32 45.4 35.8 42.6" fill="none" stroke="' + INK + '" stroke-width="1.55" stroke-linecap="round"/>',
  ];
}

function smallMouth() {
  return [
    '<path d="M29.6 43 Q32 44.4 34.4 43" fill="none" stroke="' + INK + '" stroke-width="1.4" stroke-linecap="round"/>',
  ];
}

function hairBack(color) {
  return ['<ellipse cx="32" cy="28" rx="18.5" ry="15.5" fill="' + color + '"/>'];
}

function bangs(color) {
  return [
    '<path d="M15.6 32.4 C18 22.5, 46 22.5, 48.4 32.4 C42.5 26.2, 21.5 26.2, 15.6 32.4 Z" fill="' + color + '"/>',
  ];
}

function sideBangs(color) {
  return [
    '<path d="M15.6 31.8 C20 21.8, 48 24.8, 48.2 33.2 C40 27.4, 24 24.6, 15.6 31.8 Z" fill="' + color + '"/>',
  ];
}

function twinTails(color) {
  return [
    '<ellipse cx="16.5" cy="40" rx="6.2" ry="9.5" fill="' + color + '"/>',
    '<ellipse cx="47.5" cy="40" rx="6.2" ry="9.5" fill="' + color + '"/>',
  ];
}

function tuft(color) {
  return [
    '<path d="M30.2 16.2 Q32 10.5 35.8 14.8 Q32.6 16.8 30.2 16.2 Z" fill="' + color + '"/>',
  ];
}

function beanie() {
  return [
    '<ellipse cx="32" cy="21.5" rx="16.5" ry="8.4" fill="#3d4458"/>',
    '<path d="M16 24.2 Q32 28.6 48 24.2" fill="none" stroke="#2a303c" stroke-width="2.2" stroke-linecap="round"/>',
    '<circle cx="32" cy="14.6" r="2.1" fill="#e8edf5"/>',
  ];
}

function glasses() {
  return [
    '<circle cx="25.5" cy="35.2" r="5.1" fill="none" stroke="' + INK + '" stroke-width="1.55"/>',
    '<circle cx="38.5" cy="35.2" r="5.1" fill="none" stroke="' + INK + '" stroke-width="1.55"/>',
    '<path d="M30.6 35.2 H33.4" stroke="' + INK + '" stroke-width="1.4" stroke-linecap="round"/>',
  ];
}

/** 六个卡通人物。每条返回叠在渐变底上的 SVG 片段（先头发后脸再五官）。 */
const MOTIFS = [
  {
    name: "bob-smile",
    body: [...hairBack("#4a3428"), ...faceCircle(), ...bangs("#4a3428"), ...blush(), ...eyesOpen(), ...smileMouth()],
  },
  {
    name: "bangs-wink",
    body: [...hairBack("#2c2438"), ...faceCircle(), ...sideBangs("#2c2438"), ...blush(), ...eyesWink(), ...smileMouth()],
  },
  {
    name: "tuft-sleepy",
    body: [...hairBack("#6b4030"), ...tuft("#6b4030"), ...faceCircle(), ...bangs("#6b4030"), ...blush(), ...eyesSleepy(), ...smallMouth()],
  },
  {
    name: "twin-tails",
    body: [...twinTails("#c45c8a"), ...hairBack("#c45c8a"), ...faceCircle(), ...bangs("#c45c8a"), ...blush(), ...eyesOpen(), ...smileMouth()],
  },
  {
    name: "beanie",
    body: [...hairBack("#5a3d2e"), ...faceCircle(), ...bangs("#5a3d2e"), ...beanie(), ...blush(), ...eyesOpen(), ...smallMouth()],
  },
  {
    name: "glasses",
    body: [...hairBack("#1f2430"), ...faceCircle(), ...bangs("#1f2430"), ...blush(), ...eyesOpen(), ...glasses(), ...smallMouth()],
  },
];

const COUNT = PALETTES.length * MOTIFS.length;

function fileName(index) {
  return PREFIX + String(index).padStart(2, "0") + ".svg";
}

/** 1 起算：按配色分组，组内 6 种图案依次排。 */
function render(index) {
  const palette = PALETTES[Math.floor((index - 1) / MOTIFS.length)];
  const motif = MOTIFS[(index - 1) % MOTIFS.length];
  return [
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64" role="img" aria-label="' +
      palette.name + " " + motif.name + '">',
    "  <defs>",
    '    <linearGradient id="g" x1="0" y1="0" x2="1" y2="1">',
    '      <stop offset="0" stop-color="' + palette.from + '"/>',
    '      <stop offset="1" stop-color="' + palette.to + '"/>',
    "    </linearGradient>",
    "  </defs>",
    '  <rect width="64" height="64" fill="url(#g)"/>',
    ...motif.body.map((line) => "  " + line),
    "</svg>",
    "",
  ].join("\n");
}

function expected() {
  const files = new Map();
  for (let i = 1; i <= COUNT; i++) files.set(fileName(i), render(i));
  return files;
}

function write() {
  fs.mkdirSync(OUT_DIR, { recursive: true });
  for (const [name, svg] of expected()) fs.writeFileSync(path.join(OUT_DIR, name), svg, "utf8");
  console.log(`已写出 ${COUNT} 张到 ${path.relative(ROOT, OUT_DIR)}/`);
}

/**
 * 磁盘与生成结果比对；多出来的 `linger-*.svg` 也算漂移——包里不该有没人引用的头像。
 * 行尾先归一再比：这个仓库 `core.autocrlf=true`，新 clone 出来 SVG 会被翻成 CRLF，
 * 那不是内容漂移，浏览器也不在乎。
 */
function check() {
  const problems = [];
  const want = expected();
  const norm = (s) => s.replace(/\r\n/g, "\n");
  for (const [name, svg] of want) {
    const file = path.join(OUT_DIR, name);
    if (!fs.existsSync(file)) {
      problems.push(`缺文件：${name}`);
      continue;
    }
    if (norm(fs.readFileSync(file, "utf8")) !== svg) problems.push(`内容与生成器不一致：${name}`);
  }
  if (fs.existsSync(OUT_DIR)) {
    for (const name of fs.readdirSync(OUT_DIR)) {
      if (name.startsWith(PREFIX) && name.endsWith(".svg") && !want.has(name)) problems.push(`多出来的文件：${name}`);
    }
  }
  if (problems.length) {
    console.error("内置头像与生成器有漂移：\n- " + problems.join("\n- ") + "\n重跑 `node tools/gen-avatars.cjs` 即可对齐。");
    process.exit(1);
  }
  console.log(`内置头像 ${COUNT} 张与生成器一致。`);
}

/** 对照图：三档尺寸各一排，圆角照三处 `<img>` 的真实取值。 */
function sheet(out) {
  const browsers = [
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
  ];
  const browser = browsers.find((p) => fs.existsSync(p));
  if (!browser) {
    console.error("找不到 Edge 或 Chrome，出不了对照图。");
    process.exit(1);
  }
  const rows = [
    { size: 28, radius: "8px", label: "28px · 对话气泡（linger-shape.css 圆角 8px）" },
    { size: 48, radius: "4px", label: "48px · 设置预览（圆角 4px）" },
    { size: 52, radius: "50%", label: "52px · 选择框（圆形）" },
  ];
  const imgs = (row) =>
    [...expected().entries()]
      .map(([name, svg]) =>
        `<img width="${row.size}" height="${row.size}" style="border-radius:${row.radius};display:block" ` +
        `src="data:image/svg+xml;utf8,${encodeURIComponent(svg)}" title="${name}">`)
      .join("");
  const html =
    '<!doctype html><meta charset="utf-8"><body style="margin:0;padding:20px 24px;background:#1b1b22;color:#c9c9d6;' +
    'font:13px/1.4 Segoe UI,system-ui;width:1020px">' +
    rows.map((row) =>
      `<div style="margin-bottom:18px"><div style="margin-bottom:8px;opacity:.75">${row.label}</div>` +
      `<div style="display:flex;gap:8px;flex-wrap:wrap">${imgs(row)}</div></div>`).join("") +
    '<div style="margin-top:6px;opacity:.55">顺序 = 文件序号 01 → 24；每 6 张一组配色：violet / ocean / mint / sunset · 组内：短发笑 / 刘海眨 / 呆毛困 / 双马尾 / 贝雷帽 / 圆框镜</div></body>';
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "linger-avatars-"));
  const page = path.join(dir, "sheet.html");
  fs.writeFileSync(page, html, "utf8");
  fs.rmSync(out, { force: true });
  const r = spawnSync(browser, [
    "--headless=new",
    "--disable-gpu",
    "--hide-scrollbars",
    "--force-device-scale-factor=2",
    "--window-size=1070,460",
    `--screenshot=${out}`,
    `file:///${page.replace(/\\/g, "/")}`,
  ], { encoding: "utf8", windowsHide: true, timeout: 90_000 });
  fs.rmSync(dir, { recursive: true, force: true });
  if (!fs.existsSync(out)) {
    console.error("截图没出来：" + ((r.stderr || "") + (r.stdout || "")).trim().slice(0, 500));
    process.exit(1);
  }
  console.log(`对照图：${out}`);
}

const args = process.argv.slice(2);
if (args.includes("--check")) {
  check();
} else {
  write();
}
const sheetAt = args.indexOf("--sheet");
if (sheetAt >= 0) {
  sheet(args[sheetAt + 1] && !args[sheetAt + 1].startsWith("--")
    ? args[sheetAt + 1]
    : path.join(os.tmpdir(), "linger-avatars-sheet.png"));
}

module.exports = { COUNT, PALETTES, MOTIFS, fileName, render };
