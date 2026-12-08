const { evaluate } = require('./antigravity-probe.cjs');

async function main() {
  const result = await evaluate(`(() => {
    const btns = Array.from(document.querySelectorAll('button, a')).map(b => ({
      aria: b.getAttribute('aria-label'),
      title: b.getAttribute('title'),
      text: (b.innerText || '').trim().slice(0, 50),
      href: b.getAttribute('href')
    })).filter(b => {
      const s = ((b.aria || '') + (b.title || '') + (b.text || '')).toLowerCase();
      return s.includes('new') || s.includes('chat') || s.includes('conver') || s.includes('create');
    });
    return btns;
  })()`);
  console.log(JSON.stringify(result, null, 2));
}

main().catch(console.error);
