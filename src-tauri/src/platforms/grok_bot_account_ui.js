async function lingerBotAccount(action, target) {
  const controls = 'button,[role="button"],[role="menuitem"],[role="menuitemradio"],[role="option"]';
  const switchLabels = ['Switch account', '切换账号', '切换账户', '切換帳號'];
  const triggerLabels = ['Account menu', 'Account', '账号菜单', '账户菜单', '帳號選單'];
  const accountLabels = [...switchLabels, 'Sign out', 'Log out', '退出登录', '登出', 'Add account', '添加账号'];
  const text = value => String(value || '').replace(/\s+/g, ' ').trim();
  const visible = element => element.getClientRects().length !== 0 && element.getAttribute('aria-hidden') !== 'true';
  const elements = (root, selector) => Array.from(root.querySelectorAll(selector)).filter(visible);
  const labels = element => [text(element.getAttribute('aria-label')), text(element.getAttribute('title')), text(element.innerText)];
  const labelled = (element, names) => labels(element).some(label => names.includes(label));
  const unique = rows => rows.length === 1 ? rows[0] : null;
  function email(element) {
    const matches = labels(element).join(' ').match(/[^\s<>()[\],;@]+@[a-z0-9.-]+\.[a-z]{2,}/gi) || [];
    const emails = new Set([element.getAttribute('data-account-email'), ...matches]
      .map(value => text(value).toLowerCase()).filter(value => value.includes('@')));
    return emails.size === 1 ? Array.from(emails)[0] : '';
  }
  function accountMenu() {
    return unique(elements(document, '.sand-account-menu,[data-testid="account-menu"],[role="menu"]')
      .filter(menu => elements(menu, controls).some(element => labelled(element, accountLabels))));
  }
  const trigger = unique(elements(document, '.sand-account-menu-trigger,.sand-account-button,[data-testid="account-menu-trigger"],[aria-haspopup]')
    .filter(element => element.matches('.sand-account-menu-trigger,.sand-account-button,[data-testid="account-menu-trigger"]') || labelled(element, triggerLabels)));
  let menu = accountMenu();
  if (action === 'readSilent' && !menu) {
    const label = trigger && email(trigger);
    return label ? { ok: true, label } : { ok: false, reason: 'account-identity-unavailable' };
  }
  const opened = !menu && !!trigger;
  if (opened) {
    trigger.click();
    for (let attempt = 0; attempt < 8 && !menu; attempt++) {
      await new Promise(resolve => setTimeout(resolve, 40));
      menu = accountMenu();
    }
  }
  if (!menu) return { ok: false, reason: 'account-menu-unavailable' };
  const close = () => {
    if (opened && accountMenu() === menu) trigger.click();
  };
  const profile = unique(elements(menu, '.sand-account-menu__identity,[data-current-account-email],[data-account-email][aria-current="true"],[data-account-slot][aria-selected="true"]'));
  const label = (profile && (text(profile.getAttribute('data-current-account-email')).toLowerCase() || email(profile))) ||
    (trigger && email(trigger));
  if (action === 'read' || action === 'readSilent') {
    close();
    return label ? { ok: true, label } : { ok: false, reason: 'account-identity-unavailable' };
  }

  const roster = lingerFindSandServices()?.roster?.snapshots?.get()?.agents?.rows;
  const busy = !Array.isArray(roster) || roster.some(row => (row.isRunningTurn ?? row.isRunning) !== false);
  const switcher = unique(elements(menu, controls).filter(element => labelled(element, switchLabels)));
  if (!switcher || busy) {
    close();
    return { ok: false, reason: busy ? 'busy' : 'account-switch-unavailable' };
  }
  switcher.click();
  function savedRows() {
    const popups = elements(document, '.sand-account-switcher,[data-testid="account-switcher"],[role="menu"],[role="listbox"],[role="dialog"]');
    const choices = new Set(popups.flatMap(popup => elements(popup, controls)));
    return Array.from(choices).filter(element => element.getAttribute('data-account-slot') === target.key || email(element) === target.label);
  }
  let rows = savedRows();
  for (let attempt = 0; attempt < 8 && !rows.length; attempt++) {
    await new Promise(resolve => setTimeout(resolve, 40));
    rows = savedRows();
  }
  const bySlot = rows.filter(element => element.getAttribute('data-account-slot') === target.key);
  const choice = unique(bySlot.length ? bySlot : rows.filter(element => !element.hasAttribute('data-account-slot')));
  if (!choice || choice.disabled || choice.getAttribute('aria-disabled') === 'true') {
    close();
    return { ok: false, reason: 'saved-account-unavailable' };
  }
  choice.click();
  return { ok: true };
}
