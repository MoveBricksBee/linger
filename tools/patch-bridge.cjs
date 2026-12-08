const fs = require('fs');

function patch(filePath) {
  if (!fs.existsSync(filePath)) return;
  let text = fs.readFileSync(filePath, 'utf8');
  const target = 'sessionId.startsWith("claude-") || sessionId.startsWith("chatgpt-")';
  const replacement = 'sessionId.startsWith("claude-") || sessionId.startsWith("chatgpt-") || sessionId.startsWith("kiro-") || sessionId.startsWith("antigravity-")';
  if (text.includes(target)) {
    text = text.replace(target, replacement);
    fs.writeFileSync(filePath, text, 'utf8');
    console.log('Patched:', filePath);
  } else if (text.includes(replacement)) {
    console.log('Already patched:', filePath);
  } else {
    console.log('Target not found in:', filePath);
  }
}

patch('C:/lcc/workspace/empty/linger/src-tauri/resources/mcp/linger_mcp_bridge.js');
patch('C:/Users/Administrator/AppData/Roaming/com.linger.app/linger_mcp_bridge.js');
