import { build } from 'esbuild';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
process.chdir(fileURLToPath(new URL('.', import.meta.url)));
await build({ entryPoints: ['account-menu.tsx'], outfile: '../frontend/assets/linger-account-menu.js', bundle: true,
  minify: true, format: 'iife', target: 'es2020', define: { 'process.env.NODE_ENV': '"production"' },
  legalComments: 'linked', alias: { '@': fileURLToPath(new URL('.', import.meta.url)) } });
execFileSync(process.execPath, ['node_modules/tailwindcss/lib/cli.js', '-i', 'styles/account-menu.css', '-o', '../frontend/assets/linger-account-menu.css', '--minify'], { stdio: 'inherit', windowsHide: true });
