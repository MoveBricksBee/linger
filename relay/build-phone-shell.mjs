import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { buildPhoneShell } from './phone-shell.mjs';
const target = process.argv[2] || path.join(path.dirname(fileURLToPath(import.meta.url)), 'phone-web');
console.log('phone shell ' + buildPhoneShell(target));
