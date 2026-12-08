// 中继的公开首页。手机会话（#s=、?k=、?session=）由页面脚本转到 /phone/。
// 下载地址只接受 https。

import { homeLocales } from './home-locales.mjs';

function esc(value) {
  return String(value).replace(/[&<>"']/g, (ch) => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  }[ch]));
}

function safeHttps(url) {
  return typeof url === 'string' && /^https:\/\/[^\s"'<>]+$/.test(url) ? url : '';
}

const mark = `<span class="mark" aria-hidden="true">
  <svg width="17" height="17" viewBox="0 0 16 16"><path d="M8 2.2a5.8 5.8 0 1 0 4.6 2.2" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/></svg>
</span>`;

function publicOrigin(value) {
  if (!value) return '';
  try {
    const url = new URL(value);
    return url.protocol === 'https:' && !url.username && !url.password && url.pathname === '/' &&
      !url.search && !url.hash ? url.origin : '';
  } catch {
    return '';
  }
}

const homeOrigin = publicOrigin(process.env.LINGER_RELAY_PUBLIC_ORIGIN);
const githubUrl = 'https://github.com/movebrickschi/linger';
const desktopPlatforms = new Map([
  ['windows', 'Windows'],
  ['macos', 'macOS'],
  ['linux', 'Linux'],
]);
// GitHub mark from Primer Octicons.
const githubIcon = `<svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true" focusable="false">
  <path d="M6.766 11.328c-2.063-.25-3.516-1.734-3.516-3.656 0-.781.281-1.625.75-2.188-.203-.515-.172-1.609.063-2.062.625-.078 1.468.25 1.968.703.594-.187 1.219-.281 1.985-.281.765 0 1.39.094 1.953.265.484-.437 1.344-.765 1.969-.687.218.422.25 1.515.046 2.047.5.593.766 1.39.766 2.203 0 1.922-1.453 3.375-3.547 3.64.531.344.89 1.094.89 1.954v1.625c0 .468.391.734.86.547C13.781 14.359 16 11.53 16 8.03 16 3.61 12.406 0 7.984 0 3.563 0 0 3.61 0 8.031a7.88 7.88 0 0 0 5.172 7.422c.422.156.828-.125.828-.547v-1.25c-.219.094-.5.156-.75.156-1.031 0-1.64-.562-2.078-1.609-.172-.422-.36-.672-.719-.719-.187-.015-.25-.093-.25-.187 0-.188.313-.328.625-.328.453 0 .844.281 1.25.86.313.452.64.655 1.031.655s.641-.14 1-.5c.266-.265.47-.5.657-.656"/>
</svg>`;

export function homePageHtml(options = {}) {
  const locale = Object.hasOwn(homeLocales, options.locale) ? homeLocales[options.locale] : homeLocales.zh;
  const demo = locale.demo;
  const languages = Object.values(homeLocales);
  const alternates = languages.map((language) =>
    `<link rel="alternate" hreflang="${language.lang}" href="${homeOrigin}${language.path}">`
  ).join('\n');
  const languageOptions = languages.map((language) => {
    const selected = language === locale;
    return `<li><a lang="${language.lang}" hreflang="${language.lang}" href="${language.path}"${selected ? ' aria-current="page"' : ''}>
      ${language.label}${selected ? '<span aria-hidden="true">✓</span>' : ''}
    </a></li>`;
  }).join('\n');
  const version = typeof options.version === 'string' ? options.version.trim() : '';
  const files = Array.isArray(options.files) ? options.files : [{ type: 'windows', download_url: options.downloadUrl }];
  const downloads = new Map();
  for (const file of files) {
    const type = typeof file?.type === 'string' ? file.type.toLowerCase() : '';
    const platform = type === 'darwin' || type === 'mac' ? 'macos' : type;
    const url = safeHttps(file?.download_url);
    if (desktopPlatforms.has(platform) && url && !downloads.has(platform)) downloads.set(platform, url);
  }

  const installerLink = (platform, url, recommended = false) => {
    const icon = platform === 'windows' ? '<span class="windows-icon" aria-hidden="true"></span>' : '';
    const style = recommended ? 'btn primary' : 'btn';
    const state = recommended ? ` data-platform-download="${platform}" hidden` : '';
    return `<a class="${style}" href="${esc(url)}"${state}>${icon}${locale.download[platform]}</a>`;
  };
  const fallbackDownload = downloads.size
    ? `<a class="btn primary" id="download-all" href="#download">${locale.desktopDownloads}</a>`
    : `<a class="btn primary" id="download-all" href="/desktop/version.json">${locale.latest}</a>`;
  const recommendedDownloads = Array.from(downloads, ([platform, url]) => installerLink(platform, url, true)).join('\n');
  const availableDownloads = Array.from(downloads, ([platform, url]) => installerLink(platform, url)).join('\n');
  const unavailableNotes = Array.from(desktopPlatforms)
    .filter(([platform]) => !downloads.has(platform))
    .map(([platform, name]) => `<p class="version" data-platform-unavailable="${platform}" hidden>${locale.unavailable.replace('{platform}', name)}</p>`)
    .join('\n');
  const versionLabel = version ? `${locale.version} v${esc(version)}` : '';

  return `<!doctype html>
<html lang="${locale.lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="description" content="${esc(locale.description)}">
<title>Linger · ${locale.title}</title>
<link rel="canonical" href="${homeOrigin}${locale.path}">
${alternates}
<link rel="alternate" hreflang="x-default" href="${homeOrigin}/">
<link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Crect width='32' height='32' rx='8' fill='%23181818'/%3E%3Cpath d='M16 7.5a8.5 8.5 0 1 0 6.6 3.2' fill='none' stroke='%23ffffff' stroke-width='2.2' stroke-linecap='round'/%3E%3C/svg%3E">
<style>
:root {
  color-scheme: light;
  --page: #fafafa;
  --surface: #fff;
  --ink: #181818;
  --ink-hover: #373737;
  --muted: #575757;
  --line: #dedede;
  --line-strong: #c9c9c9;
  --wash: #f0f0f0;
  --gutter: clamp(16px, 4vw, 42px);
  --section-space: clamp(64px, 8vw, 116px);
  --sans: "Inter", -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
}
* { box-sizing: border-box; }
html { scroll-behavior: smooth; }
body { margin: 0; background: var(--page); color: var(--ink); font: 16px/1.65 var(--sans); }
[hidden] { display: none !important; }
a { color: inherit; }
button { font: inherit; }
:focus-visible { outline: 2px solid var(--ink); outline-offset: 4px; }
h1, h2, h3, p, figure { margin: 0; }

.wrap { width: min(1120px, 100% - var(--gutter) * 2); margin-inline: auto; }
.skip-link {
  position: fixed; inset: 8px auto auto 8px; z-index: 6; padding: 8px 16px;
  background: var(--surface); transform: translateY(calc(-100% - 12px));
}
.skip-link:focus { transform: none; }
.nav {
  position: sticky; top: 0; z-index: 5;
  background: rgba(250, 250, 250, .92);
  border-bottom: 1px solid rgba(0, 0, 0, .08);
  -webkit-backdrop-filter: blur(12px); backdrop-filter: blur(12px);
}
.nav-inner { display: flex; align-items: center; min-height: 64px; gap: 36px; }
.brand {
  display: inline-flex; align-items: center; gap: 9px;
  font-size: 21px; font-weight: 720; letter-spacing: -.035em; text-decoration: none;
}
.mark {
  display: grid; place-items: center; flex: none; width: 27px; height: 27px;
  border-radius: 8px; background: var(--ink); color: var(--surface);
}
.nav-links, .footer-links { display: flex; align-items: center; gap: 26px; }
.nav-tools { display: flex; align-items: center; gap: 20px; margin-left: auto; }
.nav-link, .footer-links a {
  color: var(--muted); font-size: 14px; text-decoration: none; white-space: nowrap;
}
.nav-link { display: inline-flex; align-items: center; min-height: 44px; }
.nav-link:hover, .footer-links a:hover { color: var(--ink); text-decoration: underline; text-underline-offset: 4px; }
.nav-github { gap: 7px; }
.nav-github svg, .language-trigger svg, .btn svg { flex: none; }
.language-picker { position: relative; }
.language-trigger {
  gap: 7px; justify-content: center; min-width: 44px; padding: 0 9px;
  border-radius: 8px; color: var(--ink); cursor: pointer; list-style: none;
}
.language-trigger::-webkit-details-marker { display: none; }
.language-trigger:hover, .language-picker[open] .language-trigger { background: var(--wash); text-decoration: none; }
.language-options {
  position: absolute; top: calc(100% + 5px); right: 0;
  min-width: 176px; margin: 0; padding: 5px; list-style: none;
  background: var(--surface); border: 1px solid var(--line); border-radius: 11px;
  box-shadow: 0 14px 36px -18px rgba(0, 0, 0, .4);
}
.language-picker:not([open]) .language-options { display: none; }
.language-options a {
  display: flex; align-items: center; justify-content: space-between; gap: 14px;
  min-height: 44px; padding: 7px 11px; border-radius: 7px; text-decoration: none; font-size: 15px;
}
.language-options a:hover, .language-options a:focus-visible { background: var(--wash); }
.language-options a:focus-visible { outline-offset: -2px; }
.language-options a[aria-current="page"] { font-weight: 650; }

.hero { padding: clamp(60px, 7.4vw, 106px) 0 clamp(54px, 6.2vw, 90px); }
.hero-copy { text-align: center; }
h1, h2 { font-weight: 720; letter-spacing: -.04em; text-wrap: balance; }
h1 { font-size: clamp(32px, 8.9vw, 72px); line-height: 1.14; }
h2 { font-size: clamp(29px, 3.3vw, 45px); line-height: 1.24; }
.deck { max-width: 32em; margin: 20px auto 0; color: var(--muted); font-size: clamp(16px, 1.5vw, 19px); text-wrap: balance; }
.actions { display: flex; justify-content: center; flex-wrap: wrap; gap: 10px; margin-top: 27px; }
.btn {
  display: inline-flex; align-items: center; justify-content: center; gap: 9px;
  min-height: 46px; padding: 0 17px; border: 1px solid var(--line-strong); border-radius: 8px;
  background: var(--surface); color: var(--ink); text-decoration: none; font-size: 14px; font-weight: 650;
}
.btn:hover { border-color: #aaa; background: var(--wash); }
.primary { border-color: var(--ink); background: var(--ink); color: var(--surface); }
.primary:hover { border-color: var(--ink-hover); background: var(--ink-hover); }
.windows-icon {
  width: 13px; height: 13px; flex: none;
  background:
    linear-gradient(currentColor 0 0) left top / 6px 6px,
    linear-gradient(currentColor 0 0) right top / 6px 6px,
    linear-gradient(currentColor 0 0) left bottom / 6px 6px,
    linear-gradient(currentColor 0 0) right bottom / 6px 6px;
  background-repeat: no-repeat;
}
.version { margin-top: 10px; color: var(--muted); font-size: 12px; }

.demo { margin-top: clamp(30px, 3.5vw, 50px); }
.demo-stage {
  display: grid; grid-template-columns: minmax(0, 1fr) minmax(185px, 23%);
  align-items: center; padding: clamp(22px, 4.2vw, 60px);
  background: #ebebeb; border: 1px solid var(--line); border-radius: 18px;
}
.demo-desktop {
  min-width: 0; margin-right: -26px; overflow: hidden;
  border: 1px solid var(--line-strong); border-radius: 12px; background: #fdfdfd;
  box-shadow: 0 24px 50px -24px rgba(0, 0, 0, .55);
}
.window-bar {
  display: grid; grid-template-columns: 1fr auto 1fr; align-items: center; gap: 8px;
  min-height: 42px; padding: 0 16px; border-bottom: 1px solid var(--line);
  background: var(--wash); font-size: 12px; font-weight: 650;
}
.window-dots { display: flex; gap: 5px; }
.window-dots i { width: 7px; height: 7px; border-radius: 50%; background: #b5b5b5; }
.window-status { justify-self: end; display: inline-flex; align-items: center; gap: 7px; color: var(--ink); }
.window-status::before, .phone-online::before {
  content: ""; flex: none; width: 7px; height: 7px; background: #666; border-radius: 50%;
}
.window-workspace { display: grid; grid-template-columns: 176px minmax(0, 1fr); min-height: 329px; font-size: 13px; }
.window-sidebar { padding: 19px 12px; background: #f6f6f6; border-right: 1px solid var(--line); color: var(--muted); }
.sidebar-title {
  display: flex; align-items: center; justify-content: space-between; padding-inline: 8px;
  margin-bottom: 18px; color: var(--ink); font-size: 13px; font-weight: 700;
}
.sidebar-group { margin: 14px 8px 4px; color: var(--muted); font-size: 11px; }
.sidebar-thread { padding: 6px 8px; }
.sidebar-current {
  display: flex; align-items: center; justify-content: space-between; border-radius: 6px;
  background: #e7e7e7; color: var(--ink); font-weight: 650;
}
.sidebar-current::after { content: ""; flex: none; width: 6px; height: 6px; border-radius: 50%; background: #666; }
.window-chat { display: flex; flex-direction: column; gap: 13px; padding: 20px 53px 20px 22px; }
.thread-heading { display: flex; justify-content: space-between; gap: 8px; margin-bottom: 5px; }
.thread-heading strong { font-size: 15px; }
.thread-heading small { color: var(--muted); font-size: 12px; }
.user-message {
  align-self: end; max-width: 90%; padding: 8px 12px;
  background: var(--wash); color: var(--ink); border-radius: 10px 10px 3px 10px;
}
.assistant-message { align-self: start; max-width: 48ch; padding: 3px 0; }
.agent-name { display: flex; align-items: center; gap: 6px; margin-bottom: 6px; font-size: 12px; font-weight: 700; }
.agent-mark {
  display: grid; place-items: center; width: 18px; height: 18px;
  border-radius: 5px; background: var(--ink); color: var(--surface); font-size: 10px;
}
.work-check { margin-top: 9px; color: var(--muted); font-size: 12px; }
.work-check [aria-hidden] { margin-right: 5px; font-weight: 700; }
.window-composer {
  display: flex; justify-content: space-between; margin-top: auto;
  padding: 8px 11px; background: #f8f8f8; border: 1px solid var(--line); border-radius: 8px; color: var(--muted);
}
.demo-phone {
  position: relative; margin-top: 38px; padding: 20px 13px 16px;
  border: 5px solid var(--ink); border-radius: 26px; background: #fcfcfc;
  box-shadow: 0 16px 36px -14px rgba(0, 0, 0, .55); font-size: 13px;
}
.phone-speaker {
  width: 35px; height: 4px; position: absolute; top: 7px; left: 50%; transform: translateX(-50%);
  border-radius: 999px; background: var(--line-strong);
}
.phone-bar { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.phone-bar strong { font-size: 14px; }
.phone-online { display: inline-flex; align-items: center; gap: 5px; color: var(--muted); font-size: 11px; white-space: nowrap; }
.phone-online::before { width: 5px; height: 5px; }
.phone-thread {
  min-height: 100px; margin-top: 14px; padding: 11px 10px 12px;
  background: var(--wash); border-radius: 10px;
}
.phone-thread strong { display: block; margin-bottom: 5px; font-size: 12px; }
.demo-reply {
  width: 100%; min-height: 44px; margin-top: 10px; padding: 6px 10px; border: 0;
  display: flex; justify-content: space-between; align-items: center; gap: 6px;
  border-radius: 7px; background: var(--ink); color: var(--surface); cursor: pointer; font-size: 12px; font-weight: 650;
}
.demo-reply:hover { background: var(--ink-hover); }
.demo figcaption {
  display: flex; justify-content: space-between; flex-wrap: wrap; gap: 3px 16px;
  padding: 0 2px 10px; color: var(--muted); font-size: 13px;
}
.demo figcaption strong { color: var(--ink); font-weight: 650; }
.demo[data-replied] .demo-waiting,
.demo:not([data-replied]) .demo-replied { display: none; }

.section { padding-block: var(--section-space); border-top: 1px solid var(--line); }
section[id] { scroll-margin-top: 82px; }
.split { display: grid; grid-template-columns: minmax(0, .85fr) minmax(0, 1.25fr); gap: clamp(32px, 6.5vw, 95px); align-items: start; }
.section-intro { max-width: 26em; margin-top: 15px; color: var(--muted); text-wrap: pretty; }
.text-link {
  display: inline-flex; align-items: center; gap: 8px; min-height: 44px; margin-top: 14px;
  color: var(--ink); font-size: 14px; font-weight: 650; text-decoration: none;
}
.text-link:hover { text-decoration: underline; text-underline-offset: 4px; }
.feature-list { margin: 0; border-top: 1px solid var(--line); }
.feature { padding: 17px 0 19px; border-bottom: 1px solid var(--line); }
.feature dt, .setup h3 { font-weight: 690; }
.feature dd, .setup p { margin: 4px 0 0; color: var(--muted); font-size: 15px; }
.setup { background: #f5f5f5; }
.setup-steps {
  display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: clamp(18px, 4vw, 58px);
  margin: 35px 0 0; padding: 0; list-style: none;
}
.setup-steps li { padding-top: 16px; border-top: 1px solid var(--line-strong); }
.step-number { display: block; margin-bottom: 12px; color: var(--muted); font: 600 15px/1.4 ui-monospace, monospace; }
.setup h3 { font-size: 18px; }
.questions { border-top: 1px solid var(--line); }
.questions details { border-bottom: 1px solid var(--line); }
.questions summary {
  display: flex; align-items: center; justify-content: space-between; gap: 16px;
  min-height: 60px; padding: 12px 2px; list-style: none; cursor: pointer; font-weight: 650;
}
.questions summary::-webkit-details-marker { display: none; }
.questions summary::after {
  content: ""; flex: none; width: 8px; height: 8px; margin-right: 5px;
  border-right: 1.5px solid currentColor; border-bottom: 1.5px solid currentColor;
  transform: translateY(-2px) rotate(45deg);
}
.questions details[open] summary::after { transform: translateY(2px) rotate(225deg); }
.questions summary:hover { color: var(--ink-hover); }
.questions p { margin: 0 23px 17px 2px; color: var(--muted); font-size: 15px; }

.download-section { background: var(--wash); }
.download-layout { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: 24px; }
.download-links { display: flex; flex-wrap: wrap; gap: 10px; }

.footer-inner { display: flex; justify-content: space-between; align-items: center; flex-wrap: wrap; gap: 16px 30px; padding-block: 25px; }
.footer-links { flex-wrap: wrap; gap: 12px 22px; }
.footer-links a { display: inline-flex; align-items: center; min-height: 44px; }
html.jump body { visibility: hidden; }
@media (prefers-reduced-motion: reduce) {
  html { scroll-behavior: auto; }
}
@media (max-width: 850px) {
  .window-workspace { grid-template-columns: 130px minmax(0, 1fr); }
  .window-sidebar { padding-inline: 8px; }
  .window-chat { padding-inline: 15px 41px; }
}
@media (max-width: 820px) {
  .nav-links { display: none; }
  .nav-tools { gap: 12px; }
}
@media (max-width: 680px) {
  .nav-inner { gap: 16px; min-height: 60px; }
  .hero-copy .deck { margin-top: 15px; }
  .actions { max-width: 344px; margin-inline: auto; }
  .actions .btn { flex: 1 1 auto; padding-inline: 12px; }
  .demo-stage { display: flex; flex-direction: column; align-items: stretch; padding: 13px; border-radius: 13px; }
  .demo-desktop { margin-right: 0; }
  .window-workspace { display: block; min-height: 0; }
  .window-sidebar, .window-composer { display: none; }
  .window-chat { gap: 10px; padding: 12px 14px; }
  .thread-heading { margin-bottom: 0; }
  .demo-phone { width: min(235px, 100%); align-self: end; margin: 12px 0 0; }
  .phone-thread { min-height: 0; margin-top: 10px; }
  .split, .setup-steps { grid-template-columns: 1fr; }
  .setup-steps { margin-top: 26px; gap: 18px; }
  .step-number { margin-bottom: 5px; }
}
@media (max-width: 355px) {
  .language-label { display: none; }
}
</style>
<script>
(function () {
  var hash = location.hash || '';
  var search = location.search || '';
  var hasAccount = hash.indexOf('#s=') === 0 || /(^#|&)s=/.test(hash);
  var openApp = hasAccount || /(?:^|[?&])(?:k|session)=/.test(search);
  if (!openApp) return;
  document.documentElement.classList.add('jump');
  location.replace('/phone/' + search + hash);
})();
</script>
</head>
<body id="top">
<a class="skip-link" href="#main">${locale.skip}</a>
<header class="nav">
  <div class="wrap nav-inner">
    <a class="brand" href="#top">${mark} Linger</a>
    <nav class="nav-links" aria-label="${esc(locale.navigation)}">
      <a class="nav-link" href="#features">${locale.featuresLink}</a>
      <a class="nav-link" href="#how">${locale.setupLink}</a>
      <a class="nav-link" href="#faq">${locale.faqTitle}</a>
    </nav>
    <div class="nav-tools">
      <details class="language-picker">
        <summary class="nav-link language-trigger" aria-label="${esc(locale.languagePicker)} · ${locale.label}">
          <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true" focusable="false">
            <circle cx="8" cy="8" r="6.4"/><ellipse cx="8" cy="8" rx="2.8" ry="6.4"/><path d="M1.6 8h12.8"/>
          </svg>
          <span class="language-label">${locale.label}</span>
        </summary>
        <ul class="language-options">${languageOptions}</ul>
      </details>
      <a class="nav-link nav-github" href="${githubUrl}">${githubIcon} GitHub</a>
    </div>
  </div>
</header>

<main id="main">
  <section class="hero" aria-labelledby="page-title">
    <div class="wrap hero-copy">
      <h1 id="page-title">${locale.title}</h1>
      <p class="deck">${locale.intro.join('<br>')}</p>
      <div class="actions">
        ${fallbackDownload}
        ${recommendedDownloads}
        <a class="btn" href="${githubUrl}">${githubIcon} GitHub</a>
      </div>
      ${versionLabel ? `<p class="version" id="recommended-version" hidden>${versionLabel}${downloads.size > 1 ? ` · <a href="#download">${locale.desktopDownloads}</a>` : ''}</p>` : ''}
      ${unavailableNotes}
    </div>

    <figure class="wrap demo" id="demo">
      <figcaption><strong>${demo.title}</strong><span>${demo.guide}</span></figcaption>
      <div class="demo-stage">
        <div class="demo-desktop">
          <div class="window-bar">
            <span class="window-dots" aria-hidden="true"><i></i><i></i><i></i></span>
            <span>${demo.desktop}</span>
            <span class="window-status" id="demo-status" role="status" data-waiting="${esc(demo.waiting)}" data-running="${esc(demo.running)}">${demo.waiting}</span>
          </div>
          <div class="window-workspace">
            <div class="window-sidebar" aria-hidden="true">
              <p class="sidebar-title">${demo.sessions}</p>
              <p class="sidebar-group">${demo.workspace}</p>
              <p class="sidebar-thread sidebar-current">${demo.thread}</p>
              <p class="sidebar-thread">${demo.permissions}</p>
              <p class="sidebar-group">${demo.website}</p>
              <p class="sidebar-thread">${demo.homepage}</p>
            </div>
            <div class="window-chat">
              <div class="thread-heading"><strong>${demo.thread}</strong><small>Cursor</small></div>
              <p class="user-message">
                <span class="demo-waiting">${demo.request}</span>
                <span class="demo-replied">${demo.reply}</span>
              </p>
              <div class="assistant-message">
                <div class="agent-name"><span class="agent-mark" aria-hidden="true">C</span> Cursor Agent</div>
                <p>
                  <span class="demo-waiting">${demo.sorted} ${demo.question}</span>
                  <span class="demo-replied">${demo.answer}</span>
                </p>
                <p class="work-check"><span aria-hidden="true">✓</span>
                  <span class="demo-waiting">${demo.oneFile}</span>
                  <span class="demo-replied">${demo.replyReceived}</span>
                </p>
              </div>
              <div class="window-composer" aria-hidden="true">
                <span class="demo-waiting">${demo.waitingForYou}</span>
                <span class="demo-replied">${demo.updating}</span>
                <span>↑</span>
              </div>
            </div>
          </div>
        </div>
        <div class="demo-phone">
          <span class="phone-speaker" aria-hidden="true"></span>
          <div class="phone-bar"><strong>${demo.phone}</strong><span class="phone-online">${demo.online}</span></div>
          <div class="phone-thread">
            <strong>${demo.thread}</strong>
            <p class="demo-waiting">${demo.question}</p>
            <p class="demo-replied">${demo.replySent}</p>
          </div>
          <button class="demo-reply" id="demo-reply" type="button" hidden>
            <span class="demo-waiting">${demo.send}</span>
            <span class="demo-replied">${demo.replay}</span>
            <span aria-hidden="true">↑</span>
          </button>
        </div>
      </div>
    </figure>
  </section>

  <section class="section" id="features">
    <div class="wrap split">
      <div>
        <h2>${locale.featuresTitle}</h2>
        <p class="section-intro">${locale.featuresIntro}</p>
        <a class="text-link" href="#how">${locale.setupAction} <span aria-hidden="true">→</span></a>
      </div>
      <dl class="feature-list">
        ${locale.features.map(([title, description]) => `<div class="feature">
          <dt>${title}</dt>
          <dd>${description}</dd>
        </div>`).join('\n')}
      </dl>
    </div>
  </section>

  <section class="section setup" id="how">
    <div class="wrap">
      <h2>${locale.setupTitle}</h2>
      <ol class="setup-steps" role="list">
        ${locale.setup.map(([title, description], index) => `<li>
          <span class="step-number" aria-hidden="true">${String(index + 1).padStart(2, '0')}</span>
          <h3>${title}</h3>
          <p>${description}</p>
        </li>`).join('\n')}
      </ol>
    </div>
  </section>

  <section class="section" id="faq">
    <div class="wrap split">
      <h2>${locale.faqTitle}</h2>
      <div class="questions">
        ${locale.faq.map(([question, answer]) => `<details name="linger-faq">
          <summary>${question}</summary>
          <p>${answer}</p>
        </details>`).join('\n')}
      </div>
    </div>
  </section>

  <section class="section download-section" id="download">
    <div class="wrap download-layout">
      <div>
        <h2>${locale.getStarted}</h2>
        <p class="section-intro">${locale.getStartedIntro}</p>
      </div>
      <div>
        <div class="download-links">${availableDownloads || `<a class="btn" href="/desktop/version.json">${locale.latest}</a>`}</div>
        ${versionLabel && availableDownloads ? `<p class="version">${versionLabel}</p>` : ''}
      </div>
    </div>
  </section>
</main>

<footer>
  <div class="wrap footer-inner">
    <a class="brand" href="#top">${mark} Linger</a>
    <nav class="footer-links" aria-label="${esc(locale.footerNavigation)}">
      <a href="#features">${locale.featuresLink}</a>
      <a href="#how">${locale.setupLink}</a>
      <a href="#faq">${locale.faqTitle}</a>
    </nav>
  </div>
</footer>
<script>
(function () {
  if (document.documentElement.classList.contains('jump')) return;
  function desktopPlatform() {
    var agent = navigator.userAgent;
    var hints = navigator.userAgentData;
    var platform = hints?.platform || agent;
    if (hints?.mobile || /Android|iPhone|iPad|iPod|CrOS/i.test(agent)) return '';
    if (/Windows/i.test(platform)) return 'windows';
    if (/Macintosh|macOS|Mac OS/i.test(platform) && navigator.maxTouchPoints < 2) return 'macos';
    if (/Linux/i.test(platform)) return 'linux';
    return '';
  }

  var platform = desktopPlatform();
  if (platform) {
    var installer = document.querySelector('[data-platform-download="' + platform + '"]');
    var notice = installer
      ? document.getElementById('recommended-version')
      : document.querySelector('[data-platform-unavailable="' + platform + '"]');
    if (installer) {
      document.getElementById('download-all').hidden = true;
      installer.hidden = false;
    }
    if (notice) notice.hidden = false;
  }

  var demo = document.getElementById('demo');
  var reply = document.getElementById('demo-reply');
  var status = document.getElementById('demo-status');
  reply.hidden = false;
  reply.onclick = function () {
    var replied = demo.toggleAttribute('data-replied');
    status.textContent = replied ? status.dataset.running : status.dataset.waiting;
  };

  var picker = document.querySelector('.language-picker');
  document.addEventListener('pointerdown', function (event) {
    if (picker.open && !picker.contains(event.target)) picker.open = false;
  });
  picker.addEventListener('keydown', function (event) {
    if (event.key !== 'Escape' || !picker.open) return;
    picker.open = false;
    picker.querySelector('summary').focus();
  });
})();
</script>
</body>
</html>`;
}
