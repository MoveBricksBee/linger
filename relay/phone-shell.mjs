// Explicit, bounded resource inventory. Never serve arbitrary repository paths.
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const web = path.resolve(here, '../src-tauri/src/mobile/web');
const assets = path.resolve(here, '../frontend/assets');
export function phoneSourceFiles() {
  const files = new Map();
  for (const name of ['index.html', 'app.js', 'app.css', 'secure-channel.js', 'account-store.js', 'accounts.js', 'push.js', 'sw.js', 'manifest.webmanifest', 'qrcodegen.js', 'markdown-it.umd.min.js']) files.set('/' + name, path.join(web, name));
  for (const ext of ['js','css']) files.set('/automation.'+ext,path.join(assets,'linger-automation.'+ext));
  for (const ext of ['js','css']) files.set('/format-assets/linger-session-list.'+ext,path.join(assets,'linger-session-list.'+ext));
  const shared = ['linger-format.js', 'linger-format.css', 'linger-chatgpt-mirror.js', 'linger-antigravity-mirror.js', 'linger-antigravity-send.js', 'linger-interactions.js', 'linger-interactions.css'];
  for (const name of shared) files.set('/format-assets/' + name, path.join(assets, name));
  for (const ext of ['js', 'css']) files.set('/format-assets/linger-chatgpt-resume.' + ext, path.join(assets, 'linger-chatgpt-resume.' + ext));
  files.set('/format-assets/linger-chatgpt-lifecycle.js', path.join(assets, 'linger-chatgpt-lifecycle.js'));
  for (const ext of ['js', 'css']) files.set('/format-assets/linger-chatgpt-reset.' + ext, path.join(assets, 'linger-chatgpt-reset.' + ext));
  for (const ext of ['js', 'css']) files.set('/format-assets/linger-client-accounts.' + ext, path.join(assets, 'linger-client-accounts.' + ext));
  for (const name of ['workflows', 'dev-teams', 'autonomous', 'artifacts', 'session-autonomy', 'session-handoff', 'instructions']) for (const ext of ['js', 'css']) files.set('/' + name + '.' + ext, path.join(assets, 'linger-' + name + '.' + ext));
  files.set('/mirror-history.js', path.join(assets, 'linger-mirror-history.js'));
  files.set('/icon.png', path.join(assets, 'linger-icon.png'));
  return files;
}
const mime = pathname => pathname.endsWith('.woff2') ? 'font/woff2' : pathname.endsWith('.js') ? 'text/javascript; charset=utf-8' : pathname.endsWith('.css') ? 'text/css; charset=utf-8' : pathname.endsWith('.html') ? 'text/html; charset=utf-8' : pathname.endsWith('.png') ? 'image/png' : 'application/manifest+json';
export function loadPhoneShell(directory) {
  // A source checkout may still contain an older generated release. Only use
  // that bundle when selected explicitly or when running outside the checkout.
  const useCheckout = directory === undefined && fs.existsSync(path.join(web, 'index.html'));
  const bundle = directory ?? path.join(here, 'phone-web');
  let resources;
  const manifest = path.join(bundle, 'manifest.json');
  if (!useCheckout && fs.existsSync(manifest)) {
    const document = JSON.parse(fs.readFileSync(manifest, 'utf8'));
    resources = new Map(Object.entries(document.files).map(([url, file]) => {
      if (!phoneSourceFiles().has(url) || file !== url.slice(1)) throw Error('invalid_phone_manifest');
      return [url, path.join(bundle, file)];
    }));
  } else resources = phoneSourceFiles(); // source checkout development only
  const out = new Map(), total = crypto.createHash('sha256');
  for (const [url, file] of resources) {
    const raw = fs.readFileSync(file);
    const bytes = url === '/manifest.webmanifest' ? Buffer.from(raw.toString('utf8').replace('{{START_URL_MEMBER}}', '"start_url": "/phone/",')) : raw;
    const hash = crypto.createHash('sha256').update(bytes).digest('hex');
    total.update(url).update(hash);
    out.set(url, { bytes, type: mime(url), etag: '"' + hash + '"' });
  }
  if (!out.has('/index.html') || !out.has('/accounts.js')) throw Error('phone_shell_incomplete');
  return { resources: out, version: total.digest('hex').slice(0, 16) };
}
export function buildPhoneShell(directory) {
  fs.mkdirSync(directory, { recursive: true });
  const files = {};
  for (const [url, source] of phoneSourceFiles()) {
    const target = path.join(directory, url.slice(1));
    fs.mkdirSync(path.dirname(target), { recursive: true }); fs.copyFileSync(source, target); files[url] = url.slice(1);
  }
  fs.writeFileSync(path.join(directory, 'manifest.json'), JSON.stringify({ schemaVersion: 1, files }, null, 2));
  return loadPhoneShell(directory).version;
}
