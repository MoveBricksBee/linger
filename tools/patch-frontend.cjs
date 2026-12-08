const fs = require('fs');

const p = 'C:/lcc/workspace/empty/linger/frontend/assets/AppShell-BD2qs8dX.js';
let text = fs.readFileSync(p, 'utf8');

// 1. Group add +
const r1 = `} else if (lingerIsAntigravityClient()) {
        let created = await lingerCreateAntigravitySession({
          cwd: path,
          workspace: path
        });
        lingerOpenCreatedSession(created && (created.sessionId || created.session_id), false);
      } else if (lingerIsChatgptClient()) {`;

text = text.replace(/\} else if \(lingerIsAntigravityClient\(\)\) \{\s*lingerCreateAntigravitySession\(\{ workspace: _0xgroup\.path \}\)\.catch\(\(\) => \{\}\);\s*return;\s*\}\s*if \(lingerIsChatgptClient\(\)\) \{/, r1);

// 2. Empty client session create
const r2 = `if (lingerIsAcpCliClient()) {
      lingerOpenDirectCompose(lingerIsKiroClient() ? window.lingerOpenKiroCompose : window.lingerOpenClaudeCompose);
      return;
    }
    if (lingerIsAntigravityClient()) {
      lingerOpenDirectCompose(window.lingerOpenAntigravityCompose);
      return;
    }
    if (lingerCursorOwnsAppModes()) {`;

text = text.replace(/if \(lingerIsAcpCliClient\(\)\) \{\s*lingerOpenDirectCompose\(lingerIsKiroClient\(\) \? window\.lingerOpenKiroCompose : window\.lingerOpenClaudeCompose\);\s*return;\s*\}\s*if \(lingerCursorOwnsAppModes\(\)\) \{/, r2);

fs.writeFileSync(p, text, 'utf8');
console.log('Regex patch applied to AppShell-BD2qs8dX.js');
