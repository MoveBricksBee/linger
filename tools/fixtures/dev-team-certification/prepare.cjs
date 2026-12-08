'use strict';
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { execFileSync } = require('node:child_process');
const { createHash } = require('node:crypto');

const options = {};
for (let index = 2; index < process.argv.length; index += 2) {
  const key = process.argv[index];
  const value = process.argv[index + 1];
  if (key !== '--target' || !['chatgpt', 'claude'].includes(value) || options.target) throw new Error('usage: prepare.cjs [--target chatgpt|claude]');
  options.target = value;
}
const selection = JSON.parse(fs.readFileSync(path.join(__dirname, 'selection.json'), 'utf8'));
const profiles = { chatgpt: 'profiles/chatgpt-desktop.json', claude: 'target.json' };
const selectedProfile = options.target ? profiles[options.target] : selection.selectedProfile;
if (!Object.values(profiles).includes(selectedProfile)) throw new Error('unknown_certification_profile');
const targetSource = path.join(__dirname, selectedProfile);
const target = JSON.parse(fs.readFileSync(targetSource, 'utf8'));
if (!['chatgpt', 'claude'].includes(target.client?.engine) || target.status !== 'selected_not_certified') throw new Error('invalid_certification_target');

// Creates an independent temporary Git repository; never initializes the Linger repository.
const base = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-team-cert-target-'));
const project = path.join(base, 'project');
const emptyTemplate = path.join(base, 'empty-template');
fs.mkdirSync(emptyTemplate);
fs.cpSync(path.join(__dirname, 'project'), project, { recursive: true, filter: source => !['.data', '.git', 'node_modules'].includes(path.basename(source)) });
fs.cpSync(path.join(__dirname, 'verification'), path.join(base, 'verification'), { recursive: true });
fs.copyFileSync(path.join(__dirname, 'REQUIREMENTS.md'), path.join(base, 'REQUIREMENTS.md'));
fs.copyFileSync(targetSource, path.join(base, 'target.json'));
function git(...args) {
  return execFileSync('git', ['-C', project, '-c', 'core.hooksPath=' + emptyTemplate, '-c', 'core.autocrlf=false', ...args], {
    encoding: 'utf8', windowsHide: true,
    env: { ...process.env, GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: process.platform === 'win32' ? 'NUL' : '/dev/null' }
  }).trim();
}
git('init', '--quiet', '--template=' + emptyTemplate);
git('add', '.');
git('-c', 'user.name=Team Certification Fixture', '-c', 'user.email=team-fixture@localhost', '-c', 'commit.gpgsign=false', 'commit', '--quiet', '-m', 'Task board certification input baseline');
const hashes = {};
function record(directory, prefix) {
  for (const entry of fs.readdirSync(directory, { withFileTypes: true }).sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0)) {
    if (['.git', '.data', 'node_modules'].includes(entry.name)) continue;
    const file = path.join(directory, entry.name);
    const relative = prefix ? prefix + '/' + entry.name : entry.name;
    if (entry.isDirectory()) record(file, relative);
    else if (entry.isFile()) hashes[relative] = createHash('sha256').update(fs.readFileSync(file)).digest('hex');
  }
}
record(project, 'project');
record(path.join(base, 'verification'), 'verification');
for (const file of ['REQUIREMENTS.md', 'target.json']) hashes[file] = createHash('sha256').update(fs.readFileSync(path.join(base, file))).digest('hex');
const result = {
  status: 'prepared_not_certified', root: base, project, verification: path.join(base, 'verification'),
  selectedProfile, targetId: target.id, clientEngine: target.client.engine,
  baselineHead: git('rev-parse', 'HEAD'),
  manifestHash: createHash('sha256').update(JSON.stringify(hashes)).digest('hex'), files: hashes
};
fs.writeFileSync(path.join(base, 'preparation.json'), JSON.stringify(result, null, 2) + '\n');
console.log(JSON.stringify(result, null, 2));
