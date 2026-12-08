const fs = require('fs');
const path = 'C:/lcc/workspace/empty/linger/frontend/assets/AppShell-BD2qs8dX.js';
let code = fs.readFileSync(path, 'utf8');

// Replace lingerSessionSendsDirectly using RegExp
code = code.replace(
  /function lingerSessionSendsDirectly\(session,\s*id\)\s*\{[\s\S]*?return\s+lingerSessionIsGrok\(session\)[\s\S]*?;\s*\}/,
  `function lingerSessionSendsDirectly(session, id) {
  let text = String(id || (session && session.id) || "");
  if (/^(grok-|grokbot-|chatgpt-|claude-|kiro-|antigravity-)/i.test(text)) return true;
  return lingerSessionIsGrok(session) || lingerSessionIsGrokBot(session) || lingerSessionIsChatgpt(session) || lingerSessionIsAcpCli(session) || lingerSessionIsAntigravity(session);
}`
);

fs.writeFileSync(path, code, 'utf8');
console.log('lingerSessionSendsDirectly patched successfully!');
