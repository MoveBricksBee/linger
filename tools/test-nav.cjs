const { evaluate } = require('./antigravity-probe.cjs');

async function main() {
  const result = await evaluate(`(() => {
    const link = document.querySelector('a[href*="509f9961-10e3-46bd-8fe5-88a9e4f7f0e6"]');
    return {
      foundLink: !!link,
      linkText: link ? link.innerText : null,
      currentHref: location.href
    };
  })()`);
  console.log(JSON.stringify(result, null, 2));
}

main().catch(console.error);
