const { evaluate } = require('./antigravity-probe.cjs');

async function main() {
  const result = await evaluate(`(() => {
    const footer = document.querySelector('[class*="input-footer"]');
    return {
      buttons: footer ? Array.from(footer.querySelectorAll('button')).map(b => ({
        aria: b.getAttribute('aria-label'),
        title: b.getAttribute('title'),
        text: (b.innerText || '').trim(),
        type: b.type,
        disabled: b.disabled,
        html: b.outerHTML.slice(0, 150)
      })) : []
    };
  })()`);
  console.log(JSON.stringify(result, null, 2));
}

main().catch(console.error);
