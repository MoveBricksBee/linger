const { evaluate } = require('./antigravity-probe.cjs');

async function main() {
  const result = await evaluate(`(() => {
    const input = document.querySelector('div[contenteditable="true"]');
    if (!input || !input.__lexicalEditor) return { found: false };
    const ed = input.__lexicalEditor;
    const proto = Object.getPrototypeOf(ed);
    const methods = Object.getOwnPropertyNames(proto).filter(m => typeof ed[m] === 'function');
    return {
      methods: methods
    };
  })()`);
  console.log(JSON.stringify(result, null, 2));
}

main().catch(console.error);
