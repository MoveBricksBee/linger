'use strict';

// Exercise the same disclosure controls a user opens before editing a goal or switching modes.
async function revealControl(page, selector) {
  await page.$eval(selector, node => {
    const closed = [];
    for (let parent = node.parentElement; parent; parent = parent.parentElement) {
      if (parent.tagName !== 'DETAILS' || parent.open) continue;
      const summary = parent.querySelector(':scope > summary');
      if (summary && !summary.contains(node)) closed.unshift(summary);
    }
    for (const summary of closed) summary.click();
  });
}

async function clickControl(page, selector) {
  await revealControl(page, selector);
  await page.$eval(selector, async node => {
    const surface = node.closest('dialog');
    const entering = surface.getAnimations().filter(animation => animation.playState === 'running');
    await Promise.allSettled(entering.map(animation => animation.finished));
    node.scrollIntoView({ block: 'center', behavior: 'instant' });
  });
  await page.click(selector);
}

module.exports = { revealControl, clickControl };
