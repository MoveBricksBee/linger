const { evaluate } = require('./antigravity-probe.cjs');

async function main() {
  const result = await evaluate(`(() => {
    const input = document.querySelector('div[contenteditable="true"]');
    if (!input) return { ok: false };
    const keys = Object.keys(input);
    const lexicalKey = keys.find(k => k.includes('lexical') || k.includes('Lexical') || k.includes('react') || k.includes('React'));
    return {
      hasLexicalEditor: !!input.__lexicalEditor,
      keys: keys.slice(0, 10),
      lexicalKey: lexicalKey
    };
  })()`);
  console.log(JSON.stringify(result, null, 2));
}

main().catch(console.error);
