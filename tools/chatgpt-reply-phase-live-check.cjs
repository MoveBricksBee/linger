// Read-only check of the real desktop DOM. No prompts or message text printed.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');

(async () => {
  const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
  const result = await evaluate(`(async () => {
    const ui = ${source};
    const rows = [];
    const targets = window.__lingerChatgptReplyTargets;
    const owners = window.__lingerChatgptReplyPages;
    for (const main of document.querySelectorAll('[data-codex-history-swipe-page]')) {
      const user = Array.from(main.querySelectorAll("[data-markdown-text-tone='user-message']")).at(-1);
      const turn = user?.closest('[data-content-search-turn-key]');
      if (!turn) continue;
      const nodes = Array.from(turn.querySelectorAll("[data-markdown-text-style='assistant-message']"));
      const phases = nodes.map(node => {
        let fiber = node[Object.keys(node).find(key => key.startsWith('__reactFiber'))];
        for (let depth = 0; fiber && depth < 400; depth++, fiber = fiber.return) {
          const item = fiber.memoizedProps?.item;
          if (item?.type === 'assistant-message' || item?.type === 'AgentMessage') return item.phase || 'unknown';
        }
        return 'unknown';
      });
      const key = 'linger-reply-phase-readonly-' + rows.length;
      const previousTarget = targets.get(key), previousOwner = owners.get(main);
      try {
        const target = { main, previousUser: null };
        targets.set(key, target);
        owners.set(main, target);
        const snapshot = await ui.read({ threadId: key, text: user.textContent });
        const expected = nodes.filter((_, index) => phases[index] === 'final_answer')
          .map(node => String(node.innerText || node.textContent || '').trim()).filter(Boolean).join('\\n\\n');
        rows.push({ phases, excluded: phases.filter(phase => phase !== 'final_answer').length,
          answerChars: snapshot.assistantText?.length || 0, matched: snapshot.matched,
          exactFinalAnswer: snapshot.assistantText === expected });
      } finally {
        if (previousTarget) targets.set(key, previousTarget); else targets.delete(key);
        if (previousOwner) owners.set(main, previousOwner); else owners.delete(main);
      }
    }
    return { pages: rows, sentMessages: 0 };
  })()`);
  assert.ok(result.pages.length, 'At least one native conversation is mounted');
  assert.ok(result.pages.every(row => row.matched && row.exactFinalAnswer), 'Every page returns only its final answer');
  assert.ok(result.pages.some(row => row.excluded > 0), 'Actual commentary was excluded');
  const finalAnswerCovered = result.pages.some(row => row.answerChars > 0);
  // Navigation may evict finished turns while another chat is still running.
  // Keep that coverage gap explicit when checking an ongoing native turn.
  if (!process.argv.includes('--allow-no-final')) {
    assert.ok(finalAnswerCovered, 'No mounted final answer: open a finished native turn or use --allow-no-final');
  }
  const report = { ok: true, finalAnswerCovered, ...result };
  const output = process.argv.slice(2).find(arg => !arg.startsWith('--'));
  if (output) fs.writeFileSync(output, JSON.stringify(report, null, 2));
  console.log(JSON.stringify(report));
})().catch(error => { console.error(error.message); process.exitCode = 1; });
