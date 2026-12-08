// 手机 UI 交互冒烟：puppeteer-core 驱动本机 Edge（手机视口），对着 mobile-ui-mock 走一遍
// 分组列表 → 折叠/持久化 → 搜索塌平 → 聊天（项目名副标题）→ followup → 发送 → 镜像 → 切会话，
// 逐步截图并收集 console 错误；分组断言不成立也算失败。
// 跑法：先 `node tools/mobile-ui-mock.cjs`，再 `node tools/mobile-ui-smoke.cjs <截图目录>`。
//
// mock **不用**每次重启：开跑第一件事就是 POST /mock/reset 把它恢复成刚启动的样子（见下）。
// 以前这里写的是「每次冒烟前重启它」——那是个会被忘的口头约定，忘了就得到一条
// 「`.followup` 找不到」的红（第一遍跑时回复过 s1，`replied` 置真、等待消失、芯片不再渲染），
// 看起来像 bug、其实是脏状态。约定已经变成代码。
'use strict';
const path = require('path');
const fs = require('fs');
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();

const OUT = process.argv[2] || path.join(require('node:os').tmpdir(), 'linger-mobile-shots');
fs.mkdirSync(OUT, { recursive: true });

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

(async () => {
  // 桌面 Chromium 会把页面上的横向触摸拖动当成「后退」（overscroll history navigation）；手势用例要测的是
  // 页面自己的边缘右滑，关掉它，免得非边缘横拖被浏览器自己 back 掉。History 层另有显式 history.back() 用例。
  const browser = await puppeteer.launch({
    executablePath: runtime.browserPath(), windowsHide: true,
    headless: 'new',
    args: ['--no-first-run', '--disable-gpu', '--disable-features=OverscrollHistoryNavigation'],
  });
  const page = await browser.newPage();
  // hasTouch 会让 Chromium 吞掉合成的鼠标点击（app 监听的是 click），关掉它。
  await page.setViewport({ width: 390, height: 844, deviceScaleFactor: 2, isMobile: true, hasTouch: false });

  const problems = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error' || msg.type() === 'warning') problems.push(msg.type() + ': ' + msg.text());
  });
  page.on('pageerror', (err) => problems.push('pageerror: ' + err.message));
  page.on('requestfailed', (req) => problems.push('requestfailed: ' + req.url() + ' ' + (req.failure() || {}).errorText));

  const shot = async (name) => {
    await sleep(350);
    await page.screenshot({ path: path.join(OUT, name + '.png') });
    console.log('shot', name);
  };
  const text = async (sel) => page.$eval(sel, (el) => el.textContent).catch(() => null);
  // 断言失败记成 pageerror 级别：冒烟的退出码只看它。
  const check = (cond, label, detail) => {
    console.log((cond ? 'ok   ' : 'FAIL ') + label + (detail === undefined ? '' : ' = ' + JSON.stringify(detail)));
    if (!cond) problems.push('pageerror: 断言失败 ' + label + ' ' + JSON.stringify(detail));
  };
  const borderSides = (sel) => page.$eval(sel, (el) => {
    const cs = getComputedStyle(el);
    return {
      top: cs.borderTopWidth,
      right: cs.borderRightWidth,
      bottom: cs.borderBottomWidth,
      left: cs.borderLeftWidth,
    };
  });
  const noBoxBorder = async (sel) => {
    const b = await borderSides(sel);
    return ['top', 'right', 'bottom', 'left'].every((k) => parseFloat(b[k]) === 0);
  };
  const groupHeads = () => page.$$eval('.group-head', (els) => els.map((el) => ({
    key: el.dataset.groupKey,
    name: el.querySelector('.group-name').textContent,
    count: el.querySelector('.group-count').textContent,
    wait: (el.querySelector('.group-wait') || {}).textContent || '',
    busy: (el.querySelector('.group-busy') || {}).textContent || '',
    collapsed: el.classList.contains('collapsed'),
  })));
  const visibleSessionIds = () => page.$$eval('#session-list .session-item', (els) => els.map((el) => el.dataset.sessionId));
  // 列表随每一帧 state 整体重画（replaceChildren），puppeteer 的元素句柄可能在「查到 → 点」
  // 之间失效；改在页面里同步查找并点击，不留竞态窗口。
  const tap = async (sel) => {
    await page.$eval(sel, (el) => el.click());
    // Creation scenarios continue through the ordinary-conversation branch.
    // The chooser itself is exercised with physical taps in mobile-create-modes-smoke.
    if (sel === '#compose-btn') {
      await page.waitForSelector('#create-mode-sheet:not([hidden])');
      await page.$eval('#create-conversation', el => el.click());
    }
  };
  // 空闲客户端不在这一排上，要点「更多」才找得到。
  const tapEngine = async (engine) => {
    const visible = await page.$('#engine-filter [data-engine="' + engine + '"]');
    if (visible) {
      await tap('#engine-filter [data-engine="' + engine + '"]');
      return;
    }
    const open = await page.$eval('#engine-more-menu', (el) => !el.hidden).catch(() => false);
    if (!open) {
      await tap('#engine-more');
      await page.waitForSelector('#engine-more-menu:not([hidden]) [data-engine="' + engine + '"]', { timeout: 3000 });
    }
    await tap('#engine-more-menu [data-engine="' + engine + '"]');
  };
  // 页脚加号和组头加号共用 560ms 忙锁。忙的是被点的那一颗，另一颗看起来还能点，其实会被吃掉。
  const waitComposeIdle = () => page.waitForFunction(() => {
    const btn = document.getElementById('compose-btn');
    const adds = Array.from(document.querySelectorAll('.group-add'));
    const addBusy = adds.some((el) => el.disabled || el.getAttribute('aria-busy') === 'true');
    return btn && !btn.disabled && btn.getAttribute('aria-busy') !== 'true' && !addBusy;
  }, { timeout: 3000 });
  const tapButton = (sel, label) => page.$$eval(sel, (els, label) => {
    const el = els.find((node) => (node.textContent || '').trim() === label);
    if (!el) throw new Error('missing button ' + label);
    el.click();
  }, label);
  const waitComposeModelReady = () => page.waitForFunction(() => {
    const el = document.getElementById('compose-model-trigger');
    const name = document.getElementById('compose-model-name');
    return el && !el.disabled && name && name.textContent !== '加载中…';
  }, { timeout: 5000 });
  const composeModelValue = () => page.$eval('#compose-model-trigger', (el) => el.dataset.model || '');
  const pickComposeModel = async (name) => {
    await tap('#compose-model-trigger');
    await page.waitForSelector('#compose-model-sheet:not([hidden])', { timeout: 5000 });
    await tap('#compose-model-list [data-model="' + name + '"]');
    await page.waitForFunction(() => document.getElementById('compose-model-sheet').hidden, { timeout: 3000 });
  };

  // 先把 mock 恢复成刚启动的样子（见文件头）。用 fetch 而不是 page.evaluate：此刻页面还没加载。
  // 连不上就直接停——后面几十条断言全靠这个 mock，让它们各自超时只会把真正的原因埋掉。
  const reset = await fetch('http://127.0.0.1:8931/mock/reset', { method: 'POST', body: '{}' })
    .then((r) => r.ok)
    .catch(() => false);
  if (!reset) {
    console.error('冒烟失败：连不上 mock（先跑 node tools/mobile-ui-mock.cjs）');
    await browser.close();
    process.exit(1);
  }

  await page.goto('http://127.0.0.1:8931/#k=mock', { waitUntil: 'networkidle2', timeout: 15000 }).catch(() => {});
  await page.waitForSelector('.session-item', { timeout: 8000 });
  await shot('1-list');
  const listItemBorder = await page.$eval('.session-item', (el) => getComputedStyle(el).borderBottomWidth);
  check(parseFloat(listItemBorder) > 0, '列表行有底部分隔线', listItemBorder);
  const busyCount = await page.$eval('.session-item[data-session-id="s1"] .busy-count', (el) => el.textContent).catch(() => '');
  check(busyCount === '代回 1', '列表标出已代回次数', busyCount);
  check(await page.$('#list-screen #busy-btn') === null, '列表上没有全局自动回复按钮');
  await tap('.session-item[data-session-id="s1"]');
  await page.waitForSelector('#chat-screen:not([hidden])', { timeout: 3000 });
  await tap('#busy-btn');
  await page.waitForSelector('#busy-sheet:not([hidden])', { timeout: 2000 });
  const busyClose = await page.$eval('#busy-close', (el) => {
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    return { w: Math.round(r.width), h: Math.round(r.height), hidden: el.hidden, display: cs.display };
  });
  check(busyClose.w >= 32 && busyClose.h >= 32 && !busyClose.hidden && busyClose.display !== 'none', '自动回复页标题栏有关闭按钮', busyClose);
  const busyChoices = await page.$$eval('#busy-sheet [data-minutes]', (els) => els.map((el) => el.textContent));
  check(busyChoices.join(',') === '直到关掉,30 分钟,1 小时,2 小时', '忙碌时长四档', busyChoices);
  check((await page.$eval('#busy-note', (el) => el.maxLength)) === 80, '代回那句话最多 80 字');
  const busyCopy = await page.$eval('#busy-sheet .field-note', (el) => el.textContent);
  check(busyCopy.includes('当前这场') && !busyCopy.includes('同一个开关'), '自动回复说明只作用于这场', busyCopy);
  check((await page.$eval('#busy-max', (el) => el.value)) === '3', '代回次数缺省 3');
  await page.$eval('#busy-max', (el) => {
    el.value = '8';
    el.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await page.waitForFunction(() => {
    const el = document.getElementById('busy-status');
    return el && el.textContent.includes('上限 8');
  }, { timeout: 2000 });
  await tap('#busy-max-none');
  await page.waitForFunction(() => {
    const el = document.getElementById('busy-status');
    const none = document.getElementById('busy-max-none');
    return el && el.textContent.includes('不限') && none && none.classList.contains('on');
  }, { timeout: 2000 });
  check((await page.$eval('#busy-max', (el) => el.value)) === '', '不限时代回次数输入为空');
  await page.$eval('#busy-max', (el) => {
    el.value = '8';
    el.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await page.waitForFunction(() => {
    const el = document.getElementById('busy-status');
    return el && el.textContent.includes('上限 8');
  }, { timeout: 2000 });
  await tapButton('#busy-sheet [data-minutes]', '30 分钟');
  await page.waitForFunction(() => {
    const el = document.getElementById('busy-status');
    return el && /还剩/.test(el.textContent) && /结束/.test(el.textContent);
  }, { timeout: 2000 });
  const busyStatus = await page.$eval('#busy-status', (el) => el.textContent);
  check(/还剩 \d+ 分/.test(busyStatus) && /结束/.test(busyStatus), '定时自动回复显示剩余时间和结束时刻', busyStatus);
  const busyBtnTimed = await page.$eval('#busy-btn', (el) => el.textContent.trim());
  check(/^自动回复 \d+:\d{2}$/.test(busyBtnTimed), '聊天顶栏按钮显示剩余倒计时', busyBtnTimed);
  const s1Timed = await page.$eval('.session-item[data-session-id="s1"] .busy-count', (el) => el.textContent);
  check(/自动回复 \d+:\d{2}/.test(s1Timed), '列表标出剩余时间', s1Timed);
  await tapButton('#busy-sheet [data-minutes]', '直到关掉');
  await page.waitForFunction(() => {
    const el = document.getElementById('busy-status');
    return el && el.textContent.indexOf('直到关掉') >= 0;
  }, { timeout: 2000 });
  const busyManual = await page.$eval('#busy-status', (el) => el.textContent);
  check(busyManual.indexOf('直到关掉') >= 0 && busyManual.indexOf('还剩') < 0, '直到关掉不显示结束倒计时', busyManual);
  const busyBtnManual = await page.$eval('#busy-btn', (el) => el.textContent.trim());
  check(busyBtnManual === '自动回复', '直到关掉后按钮不带倒计时', busyBtnManual);
  await page.waitForFunction(() => document.getElementById('busy-btn').classList.contains('is-on'), { timeout: 2000 });
  const busyMetrics = await page.evaluate(() => {
    const box = (el) => {
      const r = el.getBoundingClientRect();
      const cs = getComputedStyle(el);
      return { h: Math.round(r.height), w: Math.round(r.width), font: parseFloat(cs.fontSize) };
    };
    return {
      dur: box(document.querySelector('#busy-sheet [data-minutes="60"]')),
      step: box(document.querySelector('#busy-sheet [data-step="1"]')),
      input: box(document.getElementById('busy-delay')),
      off: box(document.getElementById('busy-off')),
      offHidden: document.getElementById('busy-off').hidden,
    };
  });
  check(!busyMetrics.offHidden && busyMetrics.dur.h === 32 && busyMetrics.off.h === 32 && busyMetrics.step.h === 32 && busyMetrics.input.h === 32, '自动回复时长、加减、秒数和关闭按钮一样高', busyMetrics);
  const busyType = await page.evaluate(() => {
    const px = (sel) => parseFloat(getComputedStyle(document.querySelector(sel)).fontSize);
    return {
      note: px('#busy-sheet .field-note'),
      dur: px('#busy-sheet [data-minutes="60"]'),
      status: px('#busy-status'),
      delay: px('#busy-sheet .busy-delay'),
      delayNote: px('#busy-sheet .busy-delay-note'),
      label: px('#busy-sheet .busy-note-label'),
      close: px('#busy-close'),
    };
  });
  check(busyType.note === 14 && busyType.status === 14 && busyType.delay === 14 && busyType.delayNote === 14 && busyType.label === 14 && busyType.dur === 13 && busyType.close === 18, '自动回复说明 14、芯片 13、关闭钮 18', busyType);
  await tap('#busy-close');
  await page.waitForFunction(() => document.getElementById('busy-sheet').hidden, { timeout: 2000 });
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 3000 });
  const s1Busy = await page.$eval('.session-item[data-session-id="s1"] .busy-count', (el) => el.textContent).catch(() => '');
  const s2Busy = await page.$eval('.session-item[data-session-id="s2"] .busy-count', (el) => el.textContent).catch(() => '');
  check(String(s1Busy).includes('自动回复'), '打开的那场列表标出自动回复', s1Busy);
  check(!String(s2Busy).includes('自动回复'), '别的会话不跟着开', s2Busy);
  check(await noBoxBorder('#groups-toggle'), '折叠按钮无描边', await borderSides('#groups-toggle'));
  // 凭据：扫码进来的 #k= 存好后地址栏改写成 ?k=（iOS「添加到主屏幕」存的是当前页面地址）；
  // 通用 manifest 不写 start_url，带 token 的才写。
  check(await page.evaluate(() => location.search === '?k=mock' && location.hash === ''), '地址栏保持 ?k=token、抹掉 fragment', await page.evaluate(() => location.href));
  const manifests = await page.evaluate(async () => ({
    plain: await fetch('/manifest.webmanifest').then((r) => r.json()),
    mine: await fetch('/manifest.webmanifest?k=mock').then((r) => r.json()),
  }));
  check(!('start_url' in manifests.plain) && manifests.mine.start_url === '/?k=mock', '通用 manifest 无 start_url，带 token 版 start_url=/?k=', manifests);

  // ---- 分组：三个组头，有等待的 shop-api 在前，linger 其次，未归类恒最后 ----
  let heads = await groupHeads();
  check(heads.length === 2, '未归类合入最近项目后只有两个组头', heads.length);
  check(heads.map((h) => h.name).join(',') === 'shop-api,linger', '组顺序（有等待 → 最近活动）', heads.map((h) => h.name));
  const shellMerge = await page.evaluate(() => {
    const known = lingerMobileCollectKnownWorkspacePaths([
      { id: 'g1', workspace: 'C:/only-grok', workspace_source: 'authoritative', platform: 'grok' },
      { id: 'mcp-1-1', workspace: 'C:/reported', workspace_source: 'reported' },
    ]);
    const merged = lingerMobileMergeShellGroups(
      [{ key: 'c:/a', name: 'a', path: 'C:/a', head: true, count: 1, waiting: 0, replying: 0, lastTs: 5, sessions: [{ id: '1' }] }],
      ['C:/a', 'C:/b'],
      [],
    );
    return {
      known,
      keys: merged.map((g) => g.key),
      empty: merged.find((g) => g.key === 'c:/b'),
    };
  });
  check(shellMerge.known.join(',') === 'C:/only-grok', '空组头收集别的客户端的权威项目，上报章不算', shellMerge.known);
  check(shellMerge.keys.join(',') === 'c:/a,c:/b' && shellMerge.empty && shellMerge.empty.count === 0 && shellMerge.empty.head,
    '缺的项目补成空组头，已有的不重复', shellMerge);
  check(heads[0].count === '2', 'shop-api 组把反斜杠/尾斜杠拼法的同一路径合成一组', heads[0]);
  check((await page.$$('.group-check')).length === 0, '还没进选择时组头没有整组勾选');
  check(heads[0].wait === '1 等待中', 'shop-api 组头带等待数', heads[0].wait);
  check((await visibleSessionIds()).join(',') === 's1,s2,s3,s4', '组内顺序：置顶 → 最近', await visibleSessionIds());

  // ---- 阶段 A：回复中可见、组头层级压过会话标题 ----
  check(heads[1].busy === '1 回复中', 'linger 组头带「回复中」数（没有等待时才显示）', heads[1]);
  const busyFlag = await page.$eval('.session-item[data-session-id="s3"] .busy-flag', (el) => el.textContent).catch(() => null);
  check(!!busyFlag && busyFlag.startsWith('回复中'), 's3 条目带「回复中」徽标（含已用时长）', busyFlag);
  const hierarchy = await page.evaluate(() => {
    const px = (sel, prop) => parseFloat(getComputedStyle(document.querySelector(sel))[prop]);
    return {
      groupSize: px('.group-name', 'fontSize'), groupWeight: px('.group-name', 'fontWeight'),
      titleSize: px('.session-title', 'fontSize'), titleWeight: px('.session-title', 'fontWeight'),
      swatches: document.querySelectorAll('.group-swatch').length,
    };
  });
  check(hierarchy.groupSize > hierarchy.titleSize && hierarchy.groupWeight >= hierarchy.titleWeight,
    '组头字号/字重压过会话标题', hierarchy);
  check(hierarchy.swatches === 3, '每个组头带一枚项目色标', hierarchy.swatches);
  const swatchCheck = await page.evaluate(() => {
    const keys = ['c:/projects/shop-api', 'c:/lcc/workspace/empty/linger', '__ungrouped__'];
    const assigned = lingerMobileAssignSwatches(keys);
    const slots = keys.slice(0, 2).map((k) => assigned.get(k));
    const domClasses = [...document.querySelectorAll('.group-swatch')].map((el) => el.className);
    return { slots, distinct: new Set(slots).size === 2, untagged: assigned.get('__ungrouped__'), domClasses };
  });
  check(swatchCheck.distinct && swatchCheck.untagged === 'none', '同屏项目色标互不相同，未归类无色', swatchCheck);

  // 纯函数直接断言：搜索时塌成一个无头组；只剩未归类时不画组头。
  const pure = await page.evaluate(() => {
    const only = lingerMobileBuildGroups([{ id: 'a', workspace: null, lastTs: 1 }], {}, [], false);
    const flat = lingerMobileBuildGroups(
      [{ id: 'a', workspace: 'C:/x', lastTs: 1 }, { id: 'b', workspace: 'C:/y', lastTs: 2 }], {}, [], true);
    // 两个组都折着、其中一个有等待：有等待的也得听折叠键（以前它被强制展开，排最前的那组永远折不起来）。
    const waitingCollapsed = lingerMobileBuildGroups(
      [{ id: 'a', workspace: 'C:/x', lastTs: 1 }, { id: 'b', workspace: 'C:/y', lastTs: 2 }],
      { a: { status: 'waitingUser' } }, ['c:/x', 'c:/y'], false);
    return {
      onlyHead: only[0].head, onlyName: only[0].name,
      flatCount: flat.length, flatHead: flat[0].head, flatOrder: flat[0].sessions.map((s) => s.id),
      waitingCollapsed: waitingCollapsed.map((g) => ({ name: g.name, waiting: g.waiting, collapsed: g.collapsed, rows: g.sessions.length })),
      key: lingerMobileNormalizeGroupKey('\\\\?\\C:\\Proj\\Api\\'),
      name: lingerMobileGroupDisplayName('C:\\Proj\\Api\\'),
    };
  });
  check(pure.onlyHead === false && pure.onlyName === '未归类', '只剩未归类 → 不画组头', pure);
  check(pure.flatCount === 1 && pure.flatHead === false && pure.flatOrder.join(',') === 'b,a', '搜索中 → 单个无头组、按最近排', pure);
  check(pure.waitingCollapsed[0].name === 'x' && pure.waitingCollapsed[0].waiting === 1
    && pure.waitingCollapsed.every((g) => g.collapsed && g.rows === 0),
    '折叠的组有等待时保持折叠、组头带等待数（不再强制展开）', pure.waitingCollapsed);
  check(pure.key === 'c:/proj/api' && pure.name === 'Api', '分组键归一与组名', pure);
  const mintedGroup = await page.evaluate(() => {
    const groups = lingerMobileBuildGroups([
      { id: 'mcp-1-1', workspace: 'C:/lcc/workspace/xianyu-automatic-delivery', lastTs: 1 },
      { id: '36a61b69-fd92-47e4-b1a6-b2e5004a30e5', workspace: 'C:/lcc/workspace/empty/linger', lastTs: 2 },
      { id: 'mcp-1-2', workspace: 'C:/lcc/workspace/empty/linger', workspace_source: 'authoritative', lastTs: 3 },
    ], {}, [], false);
    return groups.map((g) => ({ name: g.name, ids: g.sessions.map((s) => s.id) }));
  });
  check(!mintedGroup.some((g) => /xianyu/i.test(g.name)), 'mcp 临时号带着闲鱼路径不进闲鱼组', mintedGroup);
  check(mintedGroup.some((g) => g.name === 'linger' && g.ids.includes('mcp-1-1')), '无权威路径的 mcp 临时号合入最近项目', mintedGroup);
  check(mintedGroup.some((g) => g.name === 'linger' && g.ids.includes('36a61b69-fd92-47e4-b1a6-b2e5004a30e5') && g.ids.includes('mcp-1-2')),
    'UUID 与权威 mcp 进 linger 组', mintedGroup);

  // ---- 第一个组（有等待、排最前）点一下就折叠：会话收起、组头仍带「1 等待中」；再点展开 ----
  await tap('.group-head[data-group-key="c:/projects/shop-api"]');
  heads = await groupHeads();
  check(heads[0].key === 'c:/projects/shop-api' && heads[0].collapsed === true && heads[0].wait === '1 等待中'
    && !(await visibleSessionIds()).includes('s1'),
    '第一个（有等待的）组点一下就折叠，组头仍带等待数', { head: heads[0], visible: await visibleSessionIds() });
  await tap('.group-head[data-group-key="c:/projects/shop-api"]');
  check((await visibleSessionIds()).join(',') === 's1,s2,s3,s4', '再点一下展开回原样', await visibleSessionIds());

  // ---- 折叠 linger 组 → 它的会话消失；刷新后仍折叠（localStorage）；再点展开 ----
  await tap('.group-head[data-group-key="c:/lcc/workspace/empty/linger"]');
  check(!(await visibleSessionIds()).includes('s3'), '折叠后 s3 不再显示', await visibleSessionIds());
  await shot('1b-collapsed');
  await page.reload({ waitUntil: 'networkidle2' }).catch(() => {});
  await page.waitForSelector('.session-item', { timeout: 8000 });
  heads = await groupHeads();
  check(heads.find((h) => h.name === 'linger').collapsed === true, '刷新后折叠态保持', heads);
  await tap('.group-head[data-group-key="c:/lcc/workspace/empty/linger"]');
  check((await visibleSessionIds()).includes('s3'), '再点一下展开', await visibleSessionIds());

  const toggleAllPure = await page.evaluate(() => {
    const groups = lingerMobileBuildGroups([
      { id: 'a', workspace: 'C:/x', lastTs: 2 },
      { id: 'b', workspace: 'C:/y', lastTs: 1 },
    ], {}, [], false);
    const shutKeys = lingerMobileToggleAllCollapsedKeys(['ghost'], groups);
    const shut = lingerMobileBuildGroups([
      { id: 'a', workspace: 'C:/x', lastTs: 2 },
      { id: 'b', workspace: 'C:/y', lastTs: 1 },
    ], {}, shutKeys, false);
    const opened = lingerMobileToggleAllCollapsedKeys(shutKeys, shut);
    const flat = lingerMobileBuildGroups([
      { id: 'a', workspace: 'C:/x', lastTs: 2 },
    ], {}, [], true);
    return {
      firstCollapsed: lingerMobileAllHeadedGroupsCollapsed(groups),
      shutHasGhost: shutKeys.includes('ghost') && shutKeys.length === 3,
      allShut: lingerMobileAllHeadedGroupsCollapsed(shut),
      opened: opened.join(','),
      flatNoop: lingerMobileToggleAllCollapsedKeys(['x'], flat).join(','),
    };
  });
  check(toggleAllPure.firstCollapsed === false && toggleAllPure.allShut === true
    && toggleAllPure.opened === 'ghost' && toggleAllPure.flatNoop === 'x'
    && toggleAllPure.shutHasGhost,
    '手机一键折叠纯函数：全收 / 全开 / 脏键留下 / 搜索不动', toggleAllPure);

  await tap('#list-tools-trigger');
  check(await page.$eval('#list-tools[open] #groups-toggle', (el) => !el.hidden && el.textContent.trim() === '全部折叠分组'),
    '有多个组头时菜单显示「全部折叠分组」', await text('#groups-toggle-label'));
  await tap('#groups-toggle');
  heads = await groupHeads();
  check(heads.length === 2 && heads.every((h) => h.collapsed) && (await visibleSessionIds()).length === 0,
    '一键折叠收下全部组', { heads, visible: await visibleSessionIds() });
  await tap('#list-tools-trigger');
  check(await page.$eval('#list-tools[open] #groups-toggle', (el) => el.textContent.trim() === '全部展开分组'),
    '全折后菜单显示「全部展开分组」', await text('#groups-toggle-label'));
  await tap('#groups-toggle');
  check((await visibleSessionIds()).join(',') === 's1,s2,s3,s4',
    '再点一键展开回原样', await visibleSessionIds());

  // ---- 搜索：塌成平铺、无组头；清空恢复 ----
  await page.type('#search', '订单');
  check((await page.$$('.group-head')).length === 0, '搜索时不画组头');
  check(await page.$eval('#groups-toggle', (el) => el.hidden), '搜索时隐藏一键折叠');
  check((await visibleSessionIds()).join(',') === 's1', '搜索「订单」只剩 s1', await visibleSessionIds());
  await page.$eval('#search', (el) => { el.value = 'shop'; el.dispatchEvent(new Event('input')); });
  check((await visibleSessionIds()).join(',') === 's1,s2', '按项目名搜索命中整组', await visibleSessionIds());
  await page.$eval('#search', (el) => { el.value = '不存在的'; el.dispatchEvent(new Event('input')); });
  check(await page.$eval('#list-empty', (el) => !el.hidden), '无命中时显示空态');
  check((await text('#empty-title')) === '没有匹配的会话', '空态文案切到搜索版', await text('#empty-title'));
  await shot('1c-search');
  await page.$eval('#search', (el) => { el.value = ''; el.dispatchEvent(new Event('input')); });
  check((await page.$$('.group-head')).length === 2, '清空搜索恢复分组');

  // ---- 状态过滤 + 离线整行置灰 ----
  const statusKinds = await page.evaluate(() => ({
    waiting: lingerMobileSessionStatusKind({ status: 'waitingUser' }),
    replying: lingerMobileSessionStatusKind({ status: 'replying' }),
    none: lingerMobileSessionStatusKind(null),
    parse: lingerMobileParseStatusFilter('nope'),
    matchAll: lingerMobileSessionMatchesStatusFilter('offline', 'all'),
    empty: lingerMobileStatusFilterEmptyText('offline'),
    key: LINGER_STATUS_FILTER_STORAGE_KEY,
    jump: lingerMobileShouldReturnToWaitingList('replying', 's', 's', 'waitingUser'),
    jumpAll: lingerMobileShouldReturnToWaitingList('all', 's', 's', 'waitingUser'),
    jumpOther: lingerMobileShouldReturnToWaitingList('replying', 's', 'other', 'waitingUser'),
    jumpOffline: lingerMobileShouldReturnToWaitingList('replying', 's', 's', 'offline'),
  }));
  check(statusKinds.waiting === 'waitingUser', '手机 waitingUser 种类', statusKinds);
  check(statusKinds.jump === true, '手机回复中这条答完才回等待列表', statusKinds);
  check(statusKinds.jumpAll === false, '手机不在回复中列表时不回跳', statusKinds);
  check(statusKinds.jumpOther === false, '手机旁边那条答完不带走当前详情', statusKinds);
  check(statusKinds.jumpOffline === false, '手机停成离线不回等待列表', statusKinds);
  check(statusKinds.replying === 'replying', '手机 replying 种类', statusKinds);
  check(statusKinds.none === 'offline', '手机无条目是离线', statusKinds);
  check(statusKinds.parse === 'all', '手机非法过滤回全部', statusKinds);
  check(statusKinds.matchAll === true, '手机全部放行', statusKinds);
  check(statusKinds.empty === '没有离线会话', '手机空态离线文案', statusKinds);
  check(statusKinds.key === 'linger.mobile.statusFilter.v1', '手机过滤落盘键', statusKinds);

  const separateFilters = await page.evaluate(() => {
    const rows = [{ id: 'wait', title: '等待' }, { id: 'off', title: '离线' }, { id: 'busy', title: '回复' }];
    const statuses = { wait: { status: 'waitingUser' }, busy: { status: 'replying' } };
    const unread = ['wait', 'off', 'busy'];
    const ids = (filter, read = unread, query = '') => lingerMobileFilterSessions(rows, statuses, query, filter, read).map(s => s.id).join();
    return { unread: ids('unread'), waiting: ids('waitingUser'), readWaiting: ids('waitingUser', []),
      readUnread: ids('unread', []), offline: ids('offline'), search: ids('unread', unread, '离线'),
      counts: lingerMobileStatusFilterCounts(rows, statuses, unread),
      saved: lingerMobileParseStatusFilter('unread'), empty: lingerMobileStatusFilterEmptyText('unread') };
  });
  check(separateFilters.unread === 'wait,off,busy' && separateFilters.waiting === 'wait'
    && separateFilters.readWaiting === 'wait' && separateFilters.readUnread === ''
    && separateFilters.offline === 'off' && separateFilters.search === 'off'
    && separateFilters.counts.unread === 3 && separateFilters.counts.waitingUser === 1
    && separateFilters.counts.offline === 1 && separateFilters.counts.replying === 1
    && separateFilters.saved === 'unread' && separateFilters.empty === '没有未读会话',
    '手机未读与等待独立，阅读不清真实等待，搜索和计数一致', separateFilters);


  // ---- top-bar connection chip: Cursor/Grok -> MCP; Grok Bot -> CDP ----
  const bridgeChipPure = await page.evaluate(() => {
    const mcpUp = lingerMobileBridgeChipState('cursor', { bridgeConnected: true, cdpConnected: false }, null);
    const mcpDown = lingerMobileBridgeChipState('grok', { bridgeConnected: false, cdpConnected: true }, null);
    const cdpUp = lingerMobileBridgeChipState('grok-bot', { bridgeConnected: false, cdpConnected: true }, null);
    const cdpDown = lingerMobileBridgeChipState('grok-bot', { bridgeConnected: true, cdpConnected: false }, null);
    const cdpFromStatus = lingerMobileBridgeChipState('grok-bot', { bridgeConnected: true }, { cdpUp: false });
    const derived = lingerMobileFrameCdpConnected({
      waitSnapshot: { sessionRuntimeStatuses: { 'grokbot-1': { status: 'waitingUser', cdpUp: true } } },
    });
    return { mcpUp, mcpDown, cdpUp, cdpDown, cdpFromStatus, derived };
  });
  check(bridgeChipPure.mcpUp.hidden === true && bridgeChipPure.mcpUp.text === 'MCP 未连接', 'Cursor MCP up hides chip', bridgeChipPure.mcpUp);
  check(bridgeChipPure.mcpDown.hidden === false && bridgeChipPure.mcpDown.text === 'MCP 未连接', 'Grok MCP down shows chip', bridgeChipPure.mcpDown);
  check(bridgeChipPure.cdpUp.hidden === true && bridgeChipPure.cdpUp.text === 'CDP 未连接', 'Bot CDP up hides chip', bridgeChipPure.cdpUp);
  check(bridgeChipPure.cdpDown.hidden === false && bridgeChipPure.cdpDown.text === 'CDP 未连接', 'Bot CDP down shows chip', bridgeChipPure.cdpDown);
  check(bridgeChipPure.cdpFromStatus.hidden === false, 'fallback grokBotStatus.cdpUp', bridgeChipPure.cdpFromStatus);
  check(bridgeChipPure.derived === true, 'derive CDP from sessionRuntimeStatuses', bridgeChipPure.derived);
  const sendGate = await page.evaluate(() => ({
    frameUp: lingerMobileGrokBotSendBlocked({ cdpConnected: true }, { running: false, cdpUp: false }, false),
    frameDown: lingerMobileGrokBotSendBlocked({ cdpConnected: false }, { running: true, cdpUp: true }, false),
    front: lingerMobileGrokBotSendBlocked({ cdpConnected: false }, { running: false, cdpUp: false }, true),
  }));
  check(sendGate.frameUp === false, 'frame CDP up does not block send', sendGate);
  check(sendGate.frameDown === false, 'frame CDP down still allows send', sendGate);
  check(sendGate.front === false, 'open wait does not block on CDP', sendGate);

  const draftSettle = await page.evaluate(() => ({
    stale: lingerMobileAcceptBusyDraftReport(2, 1, true, false),
    same: lingerMobileAcceptBusyDraftReport(2, 2, true, true),
    flipped: lingerMobileAcceptBusyDraftReport(2, 2, true, false),
    closed: lingerMobileClaimComposeAgent('agent-shop', 4, 5),
    kept: lingerMobileClaimComposeAgent('agent-shop', 6, 6),
    empty: lingerMobileClaimComposeAgent('', 6, 6),
  }));
  check(draftSettle.stale === null, '过期的忙碌草稿回包丢掉', draftSettle.stale);
  check(draftSettle.same && draftSettle.same.reported === true && draftSettle.same.reportAgain === false,
    '这一代草稿没变就认下', draftSettle.same);
  check(draftSettle.flipped && draftSettle.flipped.reportAgain === true,
    '回包时草稿已经变了要再报', draftSettle.flipped);
  check(draftSettle.closed === null, '关掉 Bot 组头后不再沿用那个 Agent', draftSettle.closed);
  check(draftSettle.kept === 'agent-shop', '还开着的 Bot 组头沿用这个 Agent', draftSettle.kept);
  check(draftSettle.empty === '', '右上角打开不带组头 Agent', draftSettle.empty);

  check(await page.$eval('#bridge-chip', (el) => el.hidden), 'default MCP connected: chip hidden');
  await page.evaluate(() => fetch('/mock/connection', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ bridgeConnected: false }) }));
  await page.waitForFunction(() => {
    const el = document.getElementById('bridge-chip');
    return el && !el.hidden && el.textContent.indexOf('MCP') === 0;
  }, { timeout: 5000 });
  check((await text('#bridge-chip')).indexOf('MCP') === 0, 'Cursor MCP down shows MCP chip', await text('#bridge-chip'));

  const engineSplit = await page.evaluate(() => lingerMobileEngineRowSplit('claude', {
    cursor: 0, grok: 2, 'grok-bot': 0, chatgpt: 1, claude: 0,
  }));
  check(engineSplit.visible.map((row) => row.value).join(',') === 'grok,chatgpt,claude',
    '当前项和进行中留在这一排', engineSplit.visible);
  check(engineSplit.overflow.map((row) => row.value + ':' + row.count).join(',') === 'cursor:0,grok-bot:0,antigravity:0,kiro:0',
    '数量是 0 的进更多', engineSplit.overflow);
  check(engineSplit.overflow.map((row) => row.vendor).join(',') === 'cursor,xai,google,kiro',
    '更多里的项没带厂商', engineSplit.overflow);
  const engineVendors = await page.evaluate(() => ({
    options: lingerMobileEngineOptions().map((opt) => opt.value + '@' + opt.vendor).join(','),
    placeholder: lingerMobileNormalizeEngine('kiro-ide'),
    kiro: lingerMobileNormalizeEngine('kiro'),
    kiroOwn: lingerMobileSessionMatchesEngine({ id: 'kiro-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee' }, 'kiro'),
    kiroExt: lingerMobileSessionMatchesEngine({ id: 'mcp-7-1', platform: 'kiro' }, 'kiro'),
    kiroInCursor: lingerMobileSessionMatchesEngine({ id: 'kiro-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee' }, 'cursor'),
    kiroInClaude: lingerMobileSessionMatchesEngine({ id: 'kiro-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee' }, 'claude'),
    kiroCount: lingerMobileEngineWaitingCounts(
      [{ id: 'kiro-a' }, { id: 'mcp-7-2', platform: 'kiro' }],
      { 'kiro-a': { status: 'replying' }, 'mcp-7-2': { status: 'waitingUser' } },
    ).kiro,
    kiroChip: lingerMobileBridgeChipState('kiro', { bridgeConnected: false }, null).text,
  }));
  check(engineVendors.options === 'cursor@cursor,grok@xai,grok-bot@xai,antigravity@google,chatgpt@openai,claude@anthropic,kiro@kiro',
    '手机引擎没按厂商目录排', engineVendors.options);
  check(engineVendors.placeholder === 'cursor', '占位 kiro-ide 没落回 Cursor', engineVendors.placeholder);
  check(engineVendors.kiro === 'kiro', 'Kiro CLI 被收成别的引擎', engineVendors.kiro);
  check(engineVendors.kiroOwn && engineVendors.kiroExt, 'Kiro 会话没进 Kiro 列表', engineVendors);
  check(!engineVendors.kiroInCursor && !engineVendors.kiroInClaude, 'Kiro 会话漏进了 Cursor / Claude 列表', engineVendors);
  check(engineVendors.kiroCount === 1, 'Kiro 待回复数量混入了回复中', engineVendors.kiroCount);
  check(engineVendors.kiroChip === 'MCP 未连接', 'Kiro 连接芯片不对', engineVendors.kiroChip);
  const engineChips = await page.$$eval('#engine-filter [data-engine]', (els) => els.map((el) => el.dataset.engine));
  check(engineChips.join(',') === 'cursor', '默认只露出有进行中的当前客户端', engineChips);
  const moreBox = await page.$eval('#engine-more', (el) => {
    const r = el.getBoundingClientRect();
    return { hidden: el.hidden, right: r.right, top: r.top, width: r.width };
  });
  check(!moreBox.hidden && moreBox.width > 0 && moreBox.right <= 390, '更多钉在这一屏右侧', moreBox);
  await tap('#engine-more');
  await page.waitForSelector('#engine-more-menu:not([hidden]) .engine-more-item', { timeout: 3000 });
  const engineMenu = await page.$$eval('#engine-more-menu .engine-more-item', (els) => els.map((el) => ({
    engine: el.dataset.engine,
    count: (el.querySelector('.engine-more-count') || {}).textContent || '',
  })));
  check(engineMenu.map((row) => row.engine + ':' + row.count).join(',') === 'cursor:待回复 1,grok:待回复 0,grok-bot:待回复 0,antigravity:待回复 0,chatgpt:待回复 0,claude:待回复 0,kiro:待回复 0,kiro-ide:',
    '客户端卡片含当前项，显示待回复数量', engineMenu);
  const engineMenuVendors = await page.$$eval('#engine-more-menu .engine-more-meta', (els) => els.map((el) => el.textContent));
  check(engineMenuVendors.join(',') === 'Cursor · 桌面端,xAI · CLI,xAI · 桌面端,Google · 桌面端,OpenAI · 桌面端,Anthropic · CLI,Kiro · CLI,Kiro · 桌面端', '厂商与终端类型显示在卡片副标题', engineMenuVendors);
  const engineMenuPlaceholder = await page.$eval('#engine-more-menu [data-engine="kiro-ide"]', el => el.disabled);
  check(engineMenuPlaceholder, '占位 Kiro IDE 卡片不可选', engineMenuPlaceholder);
  const menuBox = await page.$eval('#engine-more-menu', (el) => {
    const r = el.getBoundingClientRect();
    return { top: r.top, bottom: r.bottom, left: r.left, right: r.right, height: r.height };
  });
  check(menuBox.height > 40 && menuBox.right <= 390 && menuBox.left >= 0 && menuBox.top < 844,
    '更多菜单落在屏幕里', menuBox);
  await shot('1c-engine-more');
  await page.click('#search');
  await page.waitForFunction(() => document.getElementById('engine-more-menu').hidden, { timeout: 2000 });
  check(await page.$eval('#engine-more-menu', (el) => el.hidden), '点外面收起更多');

  await tapEngine('grok-bot');
  check(await page.$eval('#engine-filter [data-engine="grok-bot"]', (el) => el.classList.contains('on')),
    '从更多点开的客户端留在这一排');
  check(await page.$eval('#engine-more-menu', (el) => el.hidden), '选中后更多菜单收起');
  await page.evaluate(() => fetch('/mock/connection', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ cdpConnected: false, bridgeConnected: true }) }));
  await page.waitForFunction(() => {
    const el = document.getElementById('bridge-chip');
    return el && !el.hidden && el.textContent.indexOf('CDP') === 0;
  }, { timeout: 5000 });
  check((await text('#bridge-chip')).indexOf('CDP') === 0, 'Bot CDP down shows CDP chip', await text('#bridge-chip'));

  await page.evaluate(() => fetch('/mock/connection', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ cdpConnected: true }) }));
  await page.waitForFunction(() => document.getElementById('bridge-chip').hidden, { timeout: 5000 });
  check(await page.$eval('#bridge-chip', (el) => el.hidden), 'Bot CDP up hides chip');

  await tapEngine('cursor');
  await page.evaluate(() => fetch('/mock/connection', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ bridgeConnected: true, cdpConnected: true }) }));
  await page.waitForFunction(() => document.getElementById('bridge-chip').hidden, { timeout: 5000 });


  const rowKinds = await page.evaluate(() => {
    const cls = (id) => {
      const el = document.querySelector('.session-item[data-session-id="' + id + '"]');
      return el ? [...el.classList] : [];
    };
    return { s1: cls('s1'), s2: cls('s2'), s3: cls('s3') };
  });
  check(rowKinds.s2.includes('is-offline'), 's2 离线行带 is-offline', rowKinds.s2);
  check(rowKinds.s1.includes('is-waiting') && !rowKinds.s1.includes('is-offline'), 's1 等待行不置灰', rowKinds.s1);
  check(rowKinds.s3.includes('is-replying') && !rowKinds.s3.includes('is-offline'), 's3 回复中不置灰', rowKinds.s3);
  check((await page.$$('#status-filter .status-chip:not(:disabled)')).length === 4, '没有未读时只显示四个可用筛选');
  check(await page.$eval('#status-filter [data-status="unread"]', btn => btn.disabled && btn.getAttribute('aria-hidden') === 'true' && btn.tabIndex === -1), '空未读入口不占键盘与无障碍导航');
  for (const width of [320, 390]) {
    await page.setViewport({ width, height: 844, deviceScaleFactor: 2, isMobile: true, hasTouch: false });
    const geometry = await page.$eval('#status-filter', el => ({
      rows: new Set([...el.children].filter(btn => !btn.disabled).map(btn => Math.round(btn.getBoundingClientRect().top))).size,
      height: el.getBoundingClientRect().height,
      fits: el.getBoundingClientRect().right <= innerWidth,
    }));
    check(geometry.rows === 1 && geometry.height <= 44 && geometry.fits,
      '手机筛选固定单行，不挤占列表 ' + width, geometry);
    await page.focus('#status-filter [aria-checked="true"]');
    await page.keyboard.press('End');
    const selected = await page.$eval('#status-filter [aria-checked="true"]', btn => {
      const box = btn.parentElement.getBoundingClientRect(), chip = btn.getBoundingClientRect();
      return { status: btn.dataset.status, visible: chip.left >= box.left && chip.right <= box.right, focused: btn === document.activeElement };
    });
    check(selected.status === 'offline' && selected.visible && selected.focused, '键盘切换后末项完整可见 ' + width, selected);
    await page.keyboard.press('End');
    check(await page.$eval('#status-filter [aria-checked="true"]', btn => btn.dataset.status === 'offline'), '重复 End 不切回全部 ' + width);
    await page.keyboard.press('Home');
    await shot('1e-filters-' + width);
  }

  await tap('.status-chip[data-status="offline"]');
  check((await visibleSessionIds()).slice().sort().join(',') === 's2,s4', '滤离线只剩 s2/s4', await visibleSessionIds());
  check((await page.$$('.group-head')).length >= 1, '只滤状态时仍分组');
  await shot('1d-filter-offline');

  await tap('#select-btn');
  await tap('#select-all');
  check(
    (await page.$$eval('.session-item.selected', (els) => els.map((el) => el.dataset.sessionId).sort().join(','))) === 's2,s4',
    '滤离线后再全选只勾看得见的',
    await page.$$eval('.session-item.selected', (els) => els.map((el) => el.dataset.sessionId)),
  );
  await tap('#select-cancel');

  await tap('.status-chip[data-status="waitingUser"]');
  check((await visibleSessionIds()).join(',') === 's1', '滤等待回复只剩 s1', await visibleSessionIds());
  check(!(await page.$eval('#list-stop-all', (el) => el.hidden)), '滤等待回复时菜单中保留停止全部');
  await tap('.group-head[data-group-key="c:/projects/shop-api"]');
  heads = await groupHeads();
  check(heads.length === 1 && heads[0].collapsed === true && heads[0].wait === '1 等待中'
    && (await visibleSessionIds()).length === 0,
    '等待回复列表点组头能收起，组头仍带等待数', { heads, visible: await visibleSessionIds() });
  check(await page.$eval('#groups-toggle', (el) => el.hidden), '等待回复只有一个项目时隐藏一键折叠');
  await tap('.group-head[data-group-key="c:/projects/shop-api"] .group-toggle');
  check((await visibleSessionIds()).join(',') === 's1',
    '直接展开项目回到 s1', await visibleSessionIds());
  await tap('.status-chip[data-status="replying"]');
  check((await visibleSessionIds()).join(',') === 's3', '滤回复中只剩 s3', await visibleSessionIds());

  await tap('.status-chip[data-status="waitingUser"]');
  await page.$eval('#search', (el) => { el.value = 's2'; el.dispatchEvent(new Event('input')); });
  check(await page.$eval('#list-empty', (el) => !el.hidden), '搜索 ∩ 状态为空时出空态');
  check((await text('#empty-title')) === '没有匹配的会话', '交集空优先走搜索空态', await text('#empty-title'));
  await page.$eval('#search', (el) => { el.value = ''; el.dispatchEvent(new Event('input')); });

  await tap('.status-chip[data-status="offline"]');
  await tap('.status-chip[data-status="offline"]');
  check((await visibleSessionIds()).join(',') === 's1,s2,s3,s4', '再点已选芯片回到全部', await visibleSessionIds());

  const openAccountSettings = async selector => {
    await tap('#mobile-account-entry');
    await tap(selector);
  };
  const closeAccountSettings = async () => {
    await tap('#account-menu-back');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.getElementById('mobile-account-panel').open);
  };

  // ---- 外观：深色默认、浅色可切、刷新仍浅色（内联脚本防闪）----
  check(await page.evaluate(() => document.documentElement.dataset.theme) === 'dark', '默认主题深色');
  const darkBg = await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--bg').trim());
  check(darkBg === '#141414', '默认 --bg 深色', darkBg);
  check(await page.evaluate(() => lingerMobileNormalizeThemePref('nope') === 'dark'
    && lingerMobileResolveTheme('system', true) === 'light'
    && lingerMobileResolveTheme('system', false) === 'dark'), '主题归一/解析');
  await openAccountSettings('#theme-btn');
  await page.waitForSelector('#theme-sheet:not([hidden])', { timeout: 3000 });
  await tap('#theme-sheet [data-theme-pref="light"]');
  check(await page.evaluate(() => document.documentElement.dataset.theme) === 'light', '点浅色后 data-theme=light');
  check(await page.evaluate(() => localStorage.getItem('linger.mobile.theme.v1')) === 'light', '浅色持久化');
  const lightBg = await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--bg').trim());
  check(lightBg === '#ffffff', '经典浅色 --bg', lightBg);
  check(await page.evaluate(() => document.querySelector('meta[name="theme-color"]').content) === '#ffffff', '经典浅色 theme-color');
  await closeAccountSettings();
  await page.waitForFunction(() => document.getElementById('theme-sheet').hidden);
  check(await page.$eval('#theme-sheet', (el) => el.hidden), '主题抽屉可关闭');
  await shot('1b-theme-light-list');
  const lightItemBorder = await page.$eval('.session-item', (el) => getComputedStyle(el).borderBottomWidth);
  check(parseFloat(lightItemBorder) > 0, '浅色列表行仍有底线', lightItemBorder);
  await openAccountSettings('#theme-btn');
  await page.waitForSelector('#theme-sheet:not([hidden])', { timeout: 3000 });
  await tap('#theme-sheet [data-theme-pref="system"]');
  check(await page.evaluate(() => localStorage.getItem('linger.mobile.theme.v1')) === 'system', '跟随系统持久化');
  await tap('#theme-sheet [data-theme-pref="dark"]');
  check(await page.evaluate(() => document.documentElement.dataset.theme) === 'dark', '收回到深色');
  await closeAccountSettings();
  await page.waitForFunction(() => document.getElementById('theme-sheet').hidden);
  check(await page.$eval('#theme-sheet', (el) => el.hidden), '关抽屉后仍关着');
  await page.evaluate(() => localStorage.setItem('linger.mobile.theme.v1', 'light'));
  await page.reload({ waitUntil: 'networkidle2', timeout: 15000 }).catch(() => {});
  await page.waitForSelector('.session-item', { timeout: 8000 });
  check(await page.evaluate(() => document.documentElement.dataset.theme) === 'light', '刷新后内联脚本仍是浅色');
  await page.evaluate(() => lingerMobileApplyTheme('dark'));
  check(await page.evaluate(() => document.documentElement.dataset.theme === 'dark'
    && localStorage.getItem('linger.mobile.theme.v1') === 'dark'), '冒烟收回到深色以免后面截图漂');

  check(await page.evaluate(() => {
    const bottom = lingerMobileLatestMessageScrollTop({
      clientHeight: 400, scrollHeight: 2000, top: 1700, height: 200,
    });
    const head = lingerMobileLatestMessageScrollTop({
      clientHeight: 400, scrollHeight: 2000, top: 900, height: 1000,
    });
    const withQuestion = lingerMobileLatestMessageScrollTop({
      clientHeight: 400, scrollHeight: 3000, top: 1800, height: 1100, prevTop: 1700, prevHeight: 80,
    });
    const tallQuestion = lingerMobileLatestMessageScrollTop({
      clientHeight: 400, scrollHeight: 3000, top: 1800, height: 1100, prevTop: 200, prevHeight: 1500,
    });
    const noView = lingerMobileLatestMessageScrollTop(null);
    return bottom === 1600 && head === 1600 && withQuestion === 2600 && tallQuestion === 2600 && noView === 0;
  }), '进会话滚动：短回复、长回复和长提问均定位到最新内容末尾');

  check(await page.evaluate(() => {
    const session = {
      id: 's1',
      messages: [
        { id: 'u', role: 'user', body: '问' },
        { id: 'a', role: 'assistant', body: '答', followups: ['继续', '换个做法'] },
      ],
    };
    const fromMessage = lingerMobileFollowupsForView(session, { followups: [] }, true).join(',');
    const fromFront = lingerMobileFollowupsForView(
      { id: 's1', messages: [{ id: 'a', role: 'assistant', body: '答' }] },
      { followups: ['先这样'] },
      true,
    ).join(',');
    const fromTail = lingerMobileFollowupsForView(
      { id: 's1', lastMessage: { id: 'a', role: 'assistant', followups: ['继续'] } },
      null,
      true,
    ).join(',');
    const off = lingerMobileFollowupsForView(session, { followups: ['继续'] }, false).join(',');
    const userTail = lingerMobileFollowupsForView(
      {
        id: 's1',
        messages: [{ id: 'a', role: 'assistant', body: '旧' }, { id: 'u', role: 'user', body: '问' }],
        lastMessage: { role: 'user', followups: ['不该用'] },
      },
      { followups: ['先这样'] },
      true,
    ).join(',');
    const merged = lingerMobileSessionWithLatest(
      { id: 's1', messages: [{ id: 'a', role: 'assistant', body: '答' }] },
      { id: 's1', lastMessage: { id: 'a', role: 'assistant', body: '答', followups: ['继续'] } },
    );
    const kept = merged && merged.messages[0].followups && merged.messages[0].followups[0] === '继续';
    const staleTail = lingerMobileFollowupsForView(
      {
        id: 's1',
        messages: [
          { id: 'a0', role: 'assistant', followups: ['换方案'] },
          { id: 'u2', role: 'user', body: '问' },
          { id: 'a1', role: 'assistant', body: '新' },
        ],
        lastMessage: { id: 'a0', role: 'assistant', followups: ['换方案'] },
      },
      { followups: ['继续', '换个做法', '先这样'] },
      true,
    ).join(',');
    const sameTail = lingerMobileFollowupsForView(
      {
        id: 's1',
        messages: [
          { id: 'u3', role: 'user', body: '问' },
          { id: 'a2', role: 'assistant', body: '答' },
        ],
        lastMessage: { id: 'a2', role: 'assistant', followups: ['继续'] },
      },
      { followups: [] },
      true,
    ).join(',');
    const userAfterTail = lingerMobileFollowupsForView(
      {
        id: 's1',
        messages: [
          { id: 'a0', role: 'assistant', followups: ['换方案'] },
          { id: 'u4', role: 'user', body: '问' },
        ],
        lastMessage: { id: 'a0', role: 'assistant', followups: ['换方案'] },
      },
      { followups: ['继续', '换个做法', '先这样'] },
      true,
    ).join(',');
    const emptyAssistant = lingerMobileFollowupsForView(
      {
        id: 's1',
        messages: [
          { id: 'u', role: 'user', body: '问' },
          { id: 'a', role: 'assistant', body: '答' },
        ],
      },
      null,
      true,
    ).join(',');
    const progressKeepsProse = lingerMobileFollowupsForView(
      {
        id: 's1',
        messages: [
          { id: 'u', role: 'user', body: '问' },
          { id: 'a', role: 'assistant', body: '答', followups: ['继续'] },
          { id: 'p', role: 'assistant', body: '⏳ 还在' },
        ],
      },
      null,
      true,
    ).join(',');
    const onlyProgress = lingerMobileFollowupsForView(
      {
        id: 's1',
        messages: [
          { id: 'u', role: 'user', body: '问' },
          { id: 'p', role: 'assistant', body: '⏳ 还在' },
        ],
      },
      null,
      true,
    ).join(',');
    const bareFront = lingerMobileFollowupsForView(
      { id: 's1', messages: [{ id: 'u', role: 'user', body: '问' }] },
      { requestId: 'r1', followups: [] },
      true,
    ).join(',');
    const syntheticFront = lingerMobileFollowupsForView(
      { id: 's1', messages: [{ id: 'u', role: 'user', body: '问' }] },
      { followups: [] },
      true,
    ).join(',');
    const progressStored = lingerMobileFollowupsForView(
      {
        id: 's1',
        messages: [
          { id: 'u', role: 'user', body: '问' },
          { id: 'a', role: 'assistant', body: '答' },
          { id: 'p', role: 'assistant', body: '⏳ 还在', followups: ['自定义'] },
        ],
      },
      { followups: ['继续', '换个做法', '先这样'] },
      true,
    ).join(',');
    const tailDefaults = lingerMobileFollowupsForView(
      { id: 's1', lastMessage: { id: 'a', role: 'assistant', body: '答' } },
      null,
      true,
    ).join(',');
    const defaults = ''; // 没有模型推荐时保持空，旧版固定三条也不再展示。
    return fromMessage === '继续,换个做法' && fromFront === '先这样' && fromTail === '继续' && off === '' && userTail === '先这样' && kept && staleTail === defaults && sameTail === '继续' && userAfterTail === defaults && emptyAssistant === defaults && progressKeepsProse === '继续' && onlyProgress === '' && bareFront === defaults && syntheticFront === '' && tailDefaults === defaults && progressStored === '自定义';
  }), '推荐：气泡优先，空等待不盖掉，关掉就没有，缺少推荐时保持空');

  check(await page.evaluate(() => {
    const rel = (input) => lingerMobileFollowupHideRelease(input);
    const stuck = rel({ sending: true, replying: false, armLive: false, sig: 'assistant:b', hideSig: null });
    const stillReplying = rel({ sending: true, replying: true, armLive: false, sig: 'assistant:b', hideSig: null });
    const armHolding = rel({ sending: true, replying: false, armLive: true, sig: 'assistant:a', hideSig: null });
    const landed = rel({ sending: true, replying: false, armLive: true, sig: 'assistant:b', hideSig: 'assistant:a' });
    const waitingBubble = rel({ sending: true, replying: false, armLive: false, sig: 'assistant:a', hideSig: 'assistant:a' });
    const pendingHold = rel({
      sending: true, replying: false, armLive: false, pendingSend: true,
      sig: 'assistant:a', hideSig: 'assistant:a',
    });
    const sameFront = rel({
      sending: true, replying: false, armLive: false,
      sig: 'assistant:a', hideSig: 'assistant:a', frontId: 'old', hideFrontId: 'old',
    });
    const newFront = rel({
      sending: true, replying: true, armLive: true,
      sig: 'assistant:a', hideSig: 'assistant:a', frontId: 'new', hideFrontId: '',
    });
    const idle = rel({ sending: false, replying: false, armLive: false, sig: 'assistant:b', hideSig: null });
    const otherSession = rel({
      sending: true, replying: false, armLive: false,
      sig: 'assistant:b', hideSig: 'assistant:a', hideSession: 'A', view: 'B',
    });
    const sameSession = rel({
      sending: true, replying: false, armLive: false,
      sig: 'assistant:b', hideSig: 'assistant:a', hideSession: 'A', view: 'A',
    });
    const otherApplies = lingerMobileFollowupHideApplies({
      sending: true, hideSession: 'A', view: 'B',
    });
    const sameApplies = lingerMobileFollowupHideApplies({
      sending: true, hideSession: 'A', view: 'A',
    });
    return stuck.release && !stuck.clearArm
      && !stillReplying.release
      && !armHolding.release
      && landed.release && landed.clearArm
      && waitingBubble.release && !waitingBubble.clearArm
      && !pendingHold.release
      && sameFront.release
      && newFront.release && newFront.clearArm
      && !idle.release
      && !otherSession.release
      && sameSession.release && sameSession.clearArm
      && !otherApplies
      && sameApplies;
  }), '手打发出去后，回复中先藏推荐，答复落地再放出来');

  // ---- 进入等待中的会话：标题下带项目名 ----
  // 全量历史故意晚回。列表帧里已有 sessionFronts，点进去必须马上是「正在等待你的回复」，
  // 不能先闪「没有等待，发送后开始下一轮」。
  await page.evaluate(() => fetch('/mock/view-delay', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ ms: 1600 }),
  }));
  await tap('.session-item[data-session-id="s1"]');
  await page.waitForFunction(() => {
    const bar = document.getElementById('wait-bar');
    const input = document.getElementById('input');
    const live = document.getElementById('turn-live');
    const chips = document.querySelectorAll('#followups .followup');
    return !!(bar && !bar.hidden
      && input && input.placeholder === '回复 agent…'
      && live && live.hidden
      && chips.length >= 1);
  }, { timeout: 800 });
  check(
    (await page.$eval('#input', (el) => el.placeholder)).indexOf('没有等待') < 0,
    '从等待列表进入，历史帧回来前就是等待回复',
    await page.$eval('#input', (el) => el.placeholder),
  );
  const openingLoad = await page.evaluate(() => {
    const load = document.getElementById('chat-loading');
    const box = document.getElementById('messages');
    const ring = load && load.querySelector('.chat-load-ring');
    const skel = load && load.querySelector('.chat-load-skel .skel');
    const reduce = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    return {
      cover: !!(load && !load.hidden && load.classList.contains('is-cover')),
      msgs: box ? box.querySelectorAll('.msg').length : -1,
      text: load ? (load.textContent || '').replace(/\s+/g, ' ').trim() : '',
      ring: !!ring,
      headerSpinner: getComputedStyle(document.querySelector('#chat-screen .net-spin')).display,
      statusOnly: !!load.querySelector('.sr-only') && !load.querySelector('.motion-loader'),
      wave: skel ? getComputedStyle(skel, '::after').animationName : '',
      busy: box ? box.getAttribute('aria-busy') : '',
      reduce,
    };
  });
  check(
    openingLoad.cover && openingLoad.msgs === 0 && openingLoad.text.indexOf('正在加载会话') >= 0
      && !openingLoad.ring && openingLoad.headerSpinner === 'none' && openingLoad.statusOnly
      && openingLoad.busy === 'true'
      && (openingLoad.reduce || openingLoad.wave === 'skel-wave'),
    '从等待列表进入，全量帧回来前是动态加载',
    openingLoad,
  );
  await page.waitForSelector('#chat-screen:not([hidden])', { timeout: 5000 });
  await page.waitForSelector('.msg', { timeout: 5000 });
  check(await page.$eval('#chat-loading', (el) => el.hidden === true && !el.classList.contains('is-cover')),
    '全量帧到了就收起动态加载');
  await page.waitForFunction(() => {
    const box = document.getElementById('messages');
    const last = box && [...box.querySelectorAll('.msg-user, .msg-assistant')].pop();
    if (!box || !last || box.clientHeight < 40) return false;
    if ([...box.querySelectorAll('img')].some((img) => !img.complete)) return false;
    const br = box.getBoundingClientRect();
    const lr = last.getBoundingClientRect();
    const below = box.scrollHeight - box.scrollTop - box.clientHeight;
    const gap = br.bottom - lr.bottom;
    return below < 36 && gap >= -1 && gap < 48;
  }, { timeout: 4000 }).catch(() => {});
  const landed = await page.evaluate(() => {
    const box = document.getElementById('messages');
    const last = [...box.querySelectorAll('.msg-user, .msg-assistant')].pop();
    const br = box.getBoundingClientRect();
    const lr = last.getBoundingClientRect();
    return {
      role: last.classList.contains('msg-user') ? 'user' : 'assistant',
      taller: lr.height > box.clientHeight + 1,
      topDelta: Math.round(lr.top - br.top),
      bottomGap: Math.round(br.bottom - lr.bottom),
      below: Math.round(box.scrollHeight - box.scrollTop - box.clientHeight),
      text: (last.textContent || '').slice(0, 24),
    };
  });
  check(landed.below < 36 && landed.bottomGap >= -1 && landed.bottomGap < 48,
    '从列表进入后定位到最新一条提问或回答', landed);
  check(await page.$eval('#mode-row', (el) => el.hidden)
    && await page.$eval('#mode-peek', (el) => !el.hidden && el.textContent === 'Agent'),
    '默认收起：模式行走掉、输入栏留 Agent');
  await tap('#mode-peek');
  check(await page.$eval('#mode-row', (el) => !el.hidden), '聊天页显示模式芯片');
  check(await page.$eval('#mode-row [data-mode="agent"]', (el) => el.classList.contains('on')), '默认 Agent 亮');
  await tap('#mode-row [data-mode="chat"]');
  await page.waitForFunction(() => {
    const btn = document.querySelector('#mode-row [data-mode="chat"]');
    return btn && btn.classList.contains('on');
  }, { timeout: 3000 });
  const liveAfterAsk = await page.evaluate(() => fetch('/api/state?k=mock&view=s1').then((r) => r.json()));
  check(liveAfterAsk.composerLive && liveAfterAsk.composerLive.s1 && liveAfterAsk.composerLive.s1.unifiedMode === 'chat',
    '点 Ask 后 mock 侧该会话是 chat', liveAfterAsk.composerLive && liveAfterAsk.composerLive.s1);
  await page.waitForFunction(() => {
    const t = document.querySelector('#mode-peek');
    const row = document.querySelector('#mode-row');
    return t && !t.hidden && t.textContent === 'Ask' && row && row.hidden;
  }, { timeout: 3000 });
  check(await page.$eval('#mode-peek', (el) => !el.hidden && el.textContent === 'Ask')
    && await page.$eval('#mode-row', (el) => el.hidden), '选完收起整行走输入栏');
  await tap('#mode-peek');
  check(await page.$eval('#mode-row', (el) => !el.hidden)
    && await page.$eval('#mode-chips', (el) => !el.hidden), '点输入栏档再展开');

  // ---- 气泡正文：与桌面同一套渲染（markdown-it 全集 + 用户消息原文/chip）----
  // 图片：mock 的 m2b 首行是 data URL 图，要真的解码成 <img>，而不是一串 base64 文字。
  await page.waitForFunction(() => {
    const el = document.querySelector('.msg-assistant .bubble img.md-image');
    return !!el && el.complete && el.naturalWidth > 0;
  }, { timeout: 5000 }).catch(() => {});
  const img = await page.$eval('.msg-assistant .bubble img.md-image', (el) => ({
    decoded: el.complete && el.naturalWidth > 0,
    src: el.getAttribute('src').slice(0, 22),
    alt: el.alt,
    width: el.getBoundingClientRect().width,
    bubbleWidth: el.closest('.bubble').getBoundingClientRect().width,
  })).catch(() => null);
  check(img && img.decoded && img.src === 'data:image/png;base64,' && img.alt === 'shot.png',
    '助手气泡的 data URL 图片渲染成 <img> 且解码成功', img);
  check(img && img.width > 100 && img.width <= img.bubbleWidth, '图片可见且不超出气泡宽度', img);
  await tap('.msg-assistant .bubble img.md-image');
  await page.waitForFunction(() => {
    const el = document.getElementById('image-lightbox');
    return el && !el.hidden;
  }, { timeout: 3000 }).catch(() => {});
  const lightbox = await page.$eval('#image-lightbox', (el) => {
    const pic = el.querySelector('img');
    return {
      open: !el.hidden,
      src: (pic && pic.getAttribute('src') || '').slice(0, 22),
      decoded: !!(pic && pic.complete && pic.naturalWidth > 0),
    };
  }).catch(() => null);
  check(lightbox && lightbox.open && lightbox.src === 'data:image/png;base64,' && lightbox.decoded,
    '点助手气泡图打开全屏灯箱且同源解码', lightbox);
  const lightboxFit = await page.$eval('#image-lightbox img', (pic) => {
    const r = pic.getBoundingClientRect();
    return {
      w: Math.round(r.width), h: Math.round(r.height),
      vw: window.innerWidth, vh: window.innerHeight,
      fit: r.width <= window.innerWidth + 1 && r.height <= window.innerHeight + 1,
    };
  }).catch(() => null);
  check(lightboxFit && lightboxFit.fit, '灯箱图不超出视口', lightboxFit);
  const beforeZoom = await page.$eval('#image-lightbox-img', (img) => {
    const r = img.getBoundingClientRect();
    return { w: r.width, h: r.height };
  });
  await page.$eval('#image-lightbox', (el) => {
    for (let i = 0; i < 8; i++) {
      el.dispatchEvent(new WheelEvent('wheel', { deltaY: -180, clientX: 195, clientY: 400, bubbles: true, cancelable: true }));
    }
  });
  const zoomed = await page.$eval('#image-lightbox-img', (img) => /scale\(/.test(img.style.transform || ''));
  check(zoomed, '滚轮能放大灯箱图');
  const clipped = await page.$eval('#image-lightbox', (box) => {
    const stage = box.querySelector('.image-lightbox-stage');
    const img = box.querySelector('img');
    if (!stage || !img) return null;
    const sr = stage.getBoundingClientRect();
    const ir = img.getBoundingClientRect();
    return {
      overflowHidden: getComputedStyle(stage).overflow === 'hidden',
      stageW: Math.round(sr.width),
      stageH: Math.round(sr.height),
      stageFills: sr.width >= box.clientWidth - 2 && sr.height >= box.clientHeight - 2,
      imgW: Math.round(ir.width),
      imgH: Math.round(ir.height),
    };
  }).catch(() => null);
  check(zoomed && clipped && clipped.overflowHidden && clipped.stageFills && clipped.imgW > beforeZoom.w,
    '图能放大、画布仍是整屏、溢出裁在屏幕边框内', { beforeZoom, clipped });
  await shot('2b-image-lightbox');
  await tap('#image-lightbox-img');
  const resetZoom = await page.$eval('#image-lightbox-img', (img) => !img.style.transform && !document.getElementById('image-lightbox').hidden);
  check(resetZoom, '放大后点一下先回到 1 倍、灯箱还在');
  await tap('#image-lightbox');
  await page.waitForFunction(() => {
    const el = document.getElementById('image-lightbox');
    return el && el.hidden;
  }, { timeout: 3000 }).catch(() => {});
  const lightboxClosed = await page.$eval('#image-lightbox', (el) => el.hidden).catch(() => null);
  const stillInChat = await page.$eval('#chat-screen', (el) => !el.hidden).catch(() => false);
  check(lightboxClosed === true && stillInChat, '点灯箱关闭后仍留在会话页', { lightboxClosed, stillInChat });
  const messagesText = await text('#messages');
  check(!messagesText.includes('base64,') && !messagesText.includes('!['), '气泡里不再把图片 markdown 当文字画出来');
  // 其余类型逐项落到对应元素。
  const rendered = await page.evaluate(() => {
    const box = document.getElementById('messages');
    const q = (sel) => box.querySelector(sel);
    const raw = [...box.querySelectorAll('.msg-assistant .bubble p')].find((p) => p.textContent.includes('raw'));
    return {
      table: !!q('.msg-assistant .table-wrap table td'),
      nestedList: !!q('.msg-assistant ol > li > ul > li'),
      // markdown-it 的删除线出 <s>（不是 <del>）。
      del: !!q('.msg-assistant s'), em: !!q('.msg-assistant em'), hr: !!q('.msg-assistant hr'),
      h4: !!q('.msg-assistant h4'),
      codeLang: (q('.msg-assistant .code-block .code-lang') || {}).textContent,
      autolink: !!q('.msg-assistant a[href="https://example.com/x"]'),
      blank: [...box.querySelectorAll('.msg-assistant a')].every((a) => a.target === '_blank'),
      rawEscaped: !!raw && raw.textContent.includes('<b>raw</b>') && !raw.querySelector('b'),
      jsLink: !!q('a[href^="javascript:"]'),
      // 现有 m1（# 标题 + 粗体 + 列表 + rust 代码块）仍按 markdown 出。
      m1: !!q('.msg-assistant h1') && !!q('.msg-assistant strong') && !!q('.msg-assistant ul li'),
    };
  });
  check(rendered.table && rendered.nestedList && rendered.del && rendered.em && rendered.hr && rendered.h4,
    '表格 / 嵌套有序列表 / 删除线 / 斜体 / 分割线 / h4 各落到对应元素', rendered);
  check(rendered.codeLang === 'rust' && rendered.autolink && rendered.blank, '代码块带语言标签、裸 URL 自动成链、链接新窗口', rendered);
  check(rendered.rawEscaped && !rendered.jsLink, '原生 HTML 被转义显示、javascript: 链接不出 href', rendered);
  check(rendered.m1, '原有 m1 消息（标题/粗体/列表）仍正常', rendered);
  // 用户消息：不是 markdown——chip 出来、`# ` 与 `**` 原样、换行保留。
  const user = await page.evaluate(() => {
    const bubbles = [...document.querySelectorAll('.msg-user .bubble')];
    const b = bubbles.find((el) => el.textContent.includes('过一遍'));
    if (!b) return null;
    return {
      fileChip: (b.querySelector('.md-chip-file') || {}).textContent,
      fileTitle: (b.querySelector('.md-chip-file') || {}).title,
      skillChip: (b.querySelector('.md-chip-skill') || {}).textContent,
      noHeading: !b.querySelector('h1') && !b.querySelector('strong') && b.textContent.includes('# 不是标题 **不是粗体**'),
      preWrap: getComputedStyle(b).whiteSpace === 'pre-wrap' && b.textContent.includes('\n'),
    };
  });
  check(user && user.fileChip === 'src/wait/mod.rs' && user.fileTitle === '/C:/Projects/shop-api/src/wait/mod.rs' && user.skillChip === 'Code Audit',
    '用户气泡：@文件 与 /技能 变 chip', user);
  check(user && user.noHeading && user.preWrap, '用户气泡：不按 markdown 渲染、换行保留', user);
  const userActions = await page.evaluate(() => {
    const users = [...document.querySelectorAll('.msg-user')];
    const assistants = [...document.querySelectorAll('.msg-assistant')];
    return {
      userOk: users.length > 0 && users.every((el) => el.querySelector('.msg-copy') && el.querySelector('.msg-resend')),
      assistantClean: assistants.every((el) => !el.querySelector('.msg-copy') && !el.querySelector('.msg-resend')),
      copyText: lingerMobilePlainCopyText('hello ![x](data:image/png;base64,AAA) world'),
      payload: lingerMobileMessageCopyPayload('hello ![x](data:image/png;base64,AAA) world'),
      onlyImg: lingerMobileMessageCopyPayload('![x](data:image/png;base64,AAA)'),
    };
  });
  check(userActions.userOk && userActions.assistantClean, '用户气泡有复制/重发，助手气泡没有', userActions);
  check(userActions.copyText === 'hello  world', '复制正文剥掉 data URL 图', userActions.copyText);
  check(userActions.payload && userActions.payload.images.length === 1
    && userActions.payload.images[0].src === 'data:image/png;base64,AAA'
    && userActions.payload.html.indexOf('<img src="data:image/png;base64,AAA"') >= 0
    && userActions.payload.plain === 'hello  world',
    '复制载荷同时带纯文本和图', userActions.payload);
  check(userActions.onlyImg && userActions.onlyImg.images.length === 1
    && userActions.onlyImg.html.indexOf('data:image/png;base64,AAA') >= 0,
    '只有图的消息也能复制', userActions.onlyImg);
  check((await text('.msg-user[data-msg-id="m2"] .busy-mark')) === '代回', '代回发出的那句标在气泡上');
  await tap('.msg-user[data-msg-id="m2"] .msg-copy');
  await page.waitForFunction(
    () => /已复制/.test((document.querySelector('.linger-feedback-sr') || {}).textContent || ''),
    { timeout: 5000 });
  check(await page.$eval('#toast', el => el.hidden), '点复制原位确认，不弹文字');
  await page.$eval('#toast', (el) => { el.hidden = true; });

  await shot('2-chat');
  check((await text('#chat-sub')) === 'shop-api · main', '聊天页副标题 = 项目名和分支', await text('#chat-sub'));
  check(await page.$eval('#chat-sub', (el) => el.title) === 'C:/Projects/shop-api · main',
    '副标题长按提示带完整路径和分支');
  check(await page.evaluate(() => {
    const grok = lingerMobileChatSubtitle({
      id: 'grok-1', platform: 'grok',
      workspace: 'C:/lcc/workspace/empty/linger',
      workspaceSource: 'authoritative',
      gitBranch: 'feat/phone-sub',
    });
    const bare = lingerMobileChatSubtitle({ id: 'grok-2', platform: 'grok' });
    const bot = lingerMobileChatSubtitle({
      id: 'grokbot-1', platform: 'grok-bot',
      botAgentName: 'Demo', botAgentId: 'a1',
      workspace: 'C:/repo', workspaceSource: 'authoritative',
      gitBranch: 'main',
    });
    const dirty = lingerMobileChatSubtitle({
      id: 's', workspace: 'C:/Projects/shop-api',
      workspaceSource: 'authoritative',
      gitBranch: 'bad\nname',
    });
    const plain = lingerMobileChatSubtitle({
      id: 's', workspace: 'C:/lcc/workspace/empty/linger',
      workspaceSource: 'authoritative',
    });
    return grok.text === 'linger · feat/phone-sub'
      && grok.title === 'C:/lcc/workspace/empty/linger · feat/phone-sub'
      && bare.text === 'Grok CLI'
      && bot.text === 'Grok Bot · Demo'
      && dirty.text === 'shop-api'
      && plain.text === 'linger';
  }), '副标题：项目名加分支，脏分支和没项目的 Grok 不乱写');
  console.log('wait-bar hidden =', await page.$eval('#wait-bar', (el) => el.hidden));
  console.log('followups =', await text('#followups'));

  // 当前回合过程属于聊天流，完成后保留摘要。
  await page.waitForSelector('#wait-bar:not([hidden])', { timeout: 5000 });
  check(await noBoxBorder('.msg-assistant .bubble'), '助手气泡无描边', await borderSides('.msg-assistant .bubble'));
  check(await noBoxBorder('#wait-bar'), '等待条无描边', await borderSides('#wait-bar'));
  check(await noBoxBorder('.followup'), 'followup 无描边', await borderSides('.followup'));
  const turnPos = await page.evaluate(() => {
    const live = document.getElementById('turn-live');
    const msgs = document.getElementById('messages');
    return {
      hidden: !!(live && live.hidden),
      inMessages: !!(msgs && msgs.querySelector('#turn-live')),
      parent: live && live.parentElement && live.parentElement.id,
      settled: !!live?.classList.contains('settled'),
      beforeMessages: !!(live && live.nextElementSibling && (
        live.nextElementSibling.id === 'messages'
        || !!live.nextElementSibling.querySelector('#messages')
      )),
    };
  });
  check(turnPos.inMessages && turnPos.parent === 'messages' && (turnPos.hidden || turnPos.settled),
    '等待时过程留在所属聊天回合，展示已结束摘要', turnPos);
  check(await page.evaluate(() => {
    const turn = lingerMobileCurrentTurn([
      { kind: 'user', label: '你' },
      { kind: 'think', detail: '上回合' },
      { kind: 'user', label: '你' },
      { kind: 'think', detail: '本回合' },
      { kind: 'tool', label: 'wait_for_user_input' },
    ]);
    return turn.length === 1 && turn[0].detail === '本回合';
  }), '当前回合切在最后一条用户步之后并滤掉 wait 工具');
  check(await page.evaluate(() =>
    !lingerMobileTurnActivity([
      { kind: 'think', detail: '上回合', durationMs: 10 },
      { kind: 'tool', label: 'read_file', status: 'completed' },
    ]).active.length && lingerMobileTurnActivity([
      { kind: 'tool', label: 'run', status: 'loading' },
    ]).active.length === 1
  ), '已完成的回合不算还在执行，loading 的工具算');
  check(await page.evaluate(() =>
    lingerMobileMirrorKindTitle({ kind: 'think', label: '思考', durationMs: 12400 }) === '思考 · 12.4s'
    && lingerMobileMirrorKindTitle({ kind: 'text', label: '回复' }) === '回复'
    && lingerMobileMirrorKindTitle({ kind: 'tool', label: 'read_file_v2' }) === '工具 · read_file_v2'
  ), '镜像步标题不该把思考/回复写两遍');

  // 点一个 followup → 直接发出（不必再点发送）
  await page.click('.followup');
  await page.waitForFunction(() => {
    const msgs = document.querySelectorAll('.msg-user');
    return msgs.length >= 3; // 原有 2 条 user（m2、m2a）+ 芯片发出的 1 条
  }, { timeout: 5000 });
  const inputValue = await page.$eval('#input', (el) => el.value);
  console.log('input after followup =', inputValue);
  check(await page.$eval('#turn-live', (el) => !el.hidden && !el.querySelector('#stop-btn').hidden), '发出推荐后立刻显示统一执行状态');
  check(await page.$eval('#followups', (el) => el.hidden || el.childElementCount === 0), '发出推荐后芯片收起');
  await shot('3-followup');
  await shot('4-sent');
  console.log('wait-bar hidden after send =', await page.$eval('#wait-bar', (el) => el.hidden));
  console.log('send disabled after send =', await page.$eval('#send-btn', (el) => el.disabled));
  console.log('placeholder =', await page.$eval('#input', (el) => el.placeholder));
  // 回复之后等待条消失，卡片标题切到「正在执行」（mock 最后一步是 loading 的工具）。
  console.log('turn title (running) =', await text('.turn-live-title'));
  check((await page.$$('#turn-live .turn-step')).length === 2, '跑着该留下最后一段思考和正在跑的工具',
    String((await page.$$('#turn-live .turn-step')).length));
  check((await text('#turn-live .turn-done-more')) === '查看全部 3 步', '跑着仍能展开全部步骤', await text('#turn-live'));
  await page.$eval('#input', (el) => { el.value = 'keep-me'; });
  await tap('.msg-user[data-msg-id="m2"] .msg-resend');
  await page.waitForSelector('#outbox:not([hidden]) .outbox-item', { timeout: 5000 });
  check((await text('.linger-feedback-sr') || '').includes('已排队'), '重发无等待时排队', await text('.linger-feedback-sr'));
  check((await text('.outbox-item .outbox-text')) === '方向可以，注意别动 snapshot 的形状',
    '重发排队正文是原消息', await text('.outbox-item .outbox-text'));
  check((await page.$eval('#input', (el) => el.value)) === 'keep-me', '重发不清输入框');
  await tapButton('#outbox button', '撤回');
  await page.waitForFunction(() => document.getElementById('outbox').hidden, { timeout: 5000 });
  await page.$eval('#input', (el) => { el.value = ''; });
  await page.$eval('#toast', (el) => { el.hidden = true; });

  check(await page.$('#mirror-btn, #mirror-sheet') === null, '执行记录统一放在聊天中');
  await shot('5-chat-execution');

  // ---- 阶段 A：进入运行中的会话 → 统一执行标题 + 镜像可订 ----
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  await tap('.session-item[data-session-id="s3"]');
  await page.waitForFunction(
    () => document.getElementById('messages').textContent.includes('分组函数'),
    { timeout: 5000 });
  check(await page.$eval('#turn-live', (el) => !el.hidden && !el.querySelector('#stop-btn').hidden), '回复中的会话显示统一执行标题');
  check((await text('.turn-live-label')).startsWith('正在'), '执行阶段文案', await text('.turn-live-label'));
  check(await page.$eval('#wait-bar', (el) => el.hidden), '等待条与正在回复条互斥');
  await page.waitForSelector('#turn-live:not([hidden])', { timeout: 5000 }).catch(() => {});
  check(await page.$('#mirror-btn, #mirror-sheet') === null, '回复中继续在聊天里查看执行过程');
  check(!!(await page.$('#turn-dock > #turn-live:not([hidden])')), '运行中的执行过程固定在输入区上方');
  // 消息区被撑过视口时，推荐芯片曾经被压成大约 8px 的一条字。
  // 回复条亮着时芯片上内边距被收掉，这一排就是 24px 的芯片本身。
  // 只在测量时抬高消息区，测完立刻还回去，避免后面的截图和提醒卡片跟着错位。
  const followupFit = await page.evaluate(() => {
    const row = document.getElementById('followups');
    const chip = row && row.querySelector('.followup');
    const thread = document.querySelector('#chat-screen .chat-thread');
    const bar = document.querySelector('#turn-live .turn-live-header');
    const composer = document.querySelector('#chat-screen .composer');
    const input = document.getElementById('input');
    if (!row || row.hidden || !chip || !thread || !bar || !composer || !input) return { shown: false };
    const prev = thread.style.minHeight;
    thread.style.minHeight = '4000px';
    const rr = row.getBoundingClientRect();
    const cr = chip.getBoundingClientRect();
    const squeezed = {
      rowH: Math.round(rr.height),
      chipH: Math.round(cr.height),
      fits: cr.height >= 22 && cr.top >= rr.top - 1 && cr.bottom <= rr.bottom + 1,
    };
    thread.style.minHeight = prev;
    const vh = window.innerHeight;
    const inside = (el) => {
      const r = el.getBoundingClientRect();
      return r.height > 8 && r.top >= -1 && r.bottom <= vh + 1;
    };
    return {
      shown: true,
      squeezed,
      onScreen: inside(row) && inside(chip) && inside(bar) && inside(composer) && inside(input),
      barH: Math.round(bar.getBoundingClientRect().height),
      text: (chip.textContent || '').slice(0, 16),
    };
  });
  check(followupFit.shown && followupFit.squeezed && followupFit.squeezed.fits
      && followupFit.squeezed.rowH >= 24 && followupFit.onScreen && followupFit.barH >= 40,
    '消息区被撑满时推荐芯片仍完整，松开后输入条还在屏幕里', followupFit);
  await shot('8-replying');

  // ---- 阶段 B：别的会话回来 → 右上角小卡片（贴顶栏下、靠右、不占底部）、角标；首帧不提醒；点卡片跳过去 ----
  const noticeShown = () => page.$eval('#turn-notice', (el) => el.classList.contains('show'));
  check(!(await noticeShown()), '首帧全量快照不触发提醒（此刻没有卡片）');
  const turnPure = await page.evaluate(() => lingerMobileTurnedSessions(
    { a: { status: 'replying' }, b: { status: 'waitingUser' } },
    { a: { status: 'waitingUser' }, b: { status: 'waitingUser' }, c: { status: 'waitingUser' } }));
  check(turnPure.join(',') === 'a,c', '跃迁检测：回复中→等待 与 新出现的等待 都算「回来了」，一直在等的不算', turnPure);
  // 正在看 s3；让 s4 回来。
  await page.evaluate(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's4' }) }));
  await page.waitForSelector('#turn-notice.show', { timeout: 5000 });
  check((await text('#turn-notice-title')) === 'mcp-28752-1' && (await text('#turn-notice-sub')).includes('回来了'),
    '卡片带会话标题', [await text('#turn-notice-title'), await text('#turn-notice-sub')]);
  check(await page.$eval('#toast', (el) => el.hidden), '完成提醒不再走底部 toast');
  // 等入场过渡（0.28s）走完再量几何：贴在当前顶栏正下方、靠右、小卡片、只占上半屏一角。
  await sleep(400);
  const noticeBox = await page.evaluate(() => {
    const el = document.getElementById('turn-notice');
    const r = el.getBoundingClientRect();
    const bar = document.querySelector('.screen:not([hidden]) > .topbar:not([hidden])').getBoundingClientRect();
    const composer = document.querySelector('#chat-screen .composer').getBoundingClientRect();
    const cs = getComputedStyle(el);
    return {
      top: r.top, right: r.right, bottom: r.bottom, width: r.width,
      barBottom: bar.bottom, composerTop: composer.top, vw: innerWidth, vh: innerHeight,
      visibility: cs.visibility, opacity: parseFloat(cs.opacity),
    };
  });
  check(noticeBox.visibility === 'visible' && noticeBox.opacity === 1, '卡片可见且过渡到位', noticeBox);
  check(Math.abs(noticeBox.top - (noticeBox.barBottom + 8)) <= 1, '卡片贴在顶栏正下方（不压顶栏、不居中）', noticeBox);
  check(noticeBox.vw - noticeBox.right === 10, '卡片靠右', noticeBox);
  check(noticeBox.width <= noticeBox.vw * 0.8 && noticeBox.bottom < noticeBox.vh / 2 && noticeBox.bottom < noticeBox.composerTop - 200,
    '小卡片、只占上半屏一角，离底部对话与输入框远', noticeBox);
  await shot('8b-turn-notice-in-chat');
  check((await text('#turn-badge')) === '1 个会话等你', '列表角标计数', await text('#turn-badge'));
  check((await page.title()) === '(1) Linger', '页面标题带未读数', await page.title());

  // 未读态摊到行上：角标只说「有 1 条」，行上的标记才说得出是哪一条。
  // 这一段全在列表 DOM 上查（此刻被聊天页盖着，但 DOM 在），不看截图。
  const unreadRows = () => page.$$eval('.session-item.is-unread', (els) => els.map((el) => el.dataset.sessionId));
  check((await unreadRows()).join(',') === 's4', '回来的那一行带未读标记，别的行不带', await unreadRows());
  // 没未读的行不该有圆点（这一条在隐藏的 DOM 上也成立，就地查）。
  check(await page.$eval('.session-item[data-session-id="s2"]', (el) => !el.querySelector('.unread-dot')),
    '没未读的行不出圆点');

  // 回列表把圆点**量一遍真实几何**。必须在列表可见时量：`#list-screen` 带 hidden 时
  // `[hidden]{display:none!important}` 会让所有后代的 getBoundingClientRect 全是 0，
  // 在那种状态下量到的 0 说明不了任何事（这个坑刚踩过）。
  //
  // 这一组是补实现漏掉的洞：上一版把圆点写成「未读**且不在**等待态才出」，而
  // detectTurns 的清理循环保证了未读 ⊆ 在等待——那个分支永远进不去，圆点一次没露过面。
  // 只查 `.is-unread` 这个 class 抓不到（class 确实挂上了），必须量到渲染结果。
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  const s4Dot = await page.evaluate(() => {
    const el = document.querySelector('.session-item[data-session-id="s4"]');
    const dot = el && el.querySelector('.unread-dot');
    if (!dot) return { present: false };
    const cs = getComputedStyle(dot);
    const box = dot.getBoundingClientRect();
    const title = dot.parentElement.querySelector('.session-title');
    return {
      present: true,
      waiting: el.classList.contains('is-waiting'),
      w: Math.round(box.width), h: Math.round(box.height),
      opacity: parseFloat(cs.opacity),
      // 用 --accent 比色而不是硬编码：主题换色时这条断言仍然成立。
      // background 是「高光渐变 + accent」两层简写，颜色落在最后一层，计算出的 backgroundColor 仍是 accent。
      accent: cs.backgroundColor === 'rgb(124, 111, 247)',
      beforeTitle: !!title && (dot.compareDocumentPosition(title) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0,
      // 气泡的两个部件：::before 用 clip-path 切出的尾巴、::after 用 box-shadow 复制出的三个点。
      tail: getComputedStyle(dot, '::before').clipPath !== 'none',
      dots: getComputedStyle(dot, '::after').boxShadow !== 'none',
    };
  });
  check(s4Dot.present && s4Dot.w >= 6 && s4Dot.h >= 6 && s4Dot.opacity > 0,
    '未读标记真的占了地方、真的可见（上一版那个分支永远进不去，圆点一次没露面）', s4Dot);
  check(s4Dot.waiting && s4Dot.present,
    '未读与「等待回复」同时成立时标记仍在（两者判据同源，几乎总是同时出现）', s4Dot);
  await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
  check(await page.$eval('#status-filter [data-status="unread"]', btn => getComputedStyle(btn).transitionProperty === 'none' && btn.getAnimations().length === 0), '手机减少动态效果模式关闭空间动效');
  await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);
  await tap('.status-chip[data-status="unread"]');
  check((await visibleSessionIds()).join(',') === 's4', '独立未读筛选只显示未读会话', await visibleSessionIds());
  check((await groupHeads()).every(head => Number(head.count) > 0), '未读列表不混入空项目');
  await shot('9a-unread-filter');
  check(s4Dot.accent && s4Dot.beforeTitle, '未读标记走 accent 色且排在标题前', s4Dot);
  // 它是一枚对话气泡，不是圆点：宽过 16px、有尾巴、有三个点，少一样就是一块紫色圆角块。
  check(s4Dot.w >= 16 && s4Dot.tail && s4Dot.dots, '未读标记是对话气泡（有尾巴、有三个点），不是圆点', s4Dot);

  // 回列表卡片不收起（列表正是处理它的地方），只重新贴到列表顶栏下。
  check(await noticeShown(), '回到列表卡片还在');
  const noticeOnList = await page.evaluate(() => {
    const r = document.getElementById('turn-notice').getBoundingClientRect();
    const bar = document.querySelector('.screen:not([hidden]) > .topbar:not([hidden])').getBoundingClientRect();
    return { top: r.top, barBottom: bar.bottom };
  });
  check(Math.abs(noticeOnList.top - (noticeOnList.barBottom + 8)) <= 1, '回列表后卡片贴到列表顶栏下', noticeOnList);
  await shot('9-turn-notice');
  await tap('.session-item[data-session-id="s4"]');
  await page.waitForFunction(
    () => document.getElementById('chat-title').textContent === 'mcp-28752-1', { timeout: 5000 });
  check(!(await noticeShown()), '点未读会话进入详情，卡片随即收起');
  check(await page.$eval('#wait-bar', (el) => !el.hidden), '进入回来的会话，等待条亮起');
  check((await text('#wait-stop-btn')) === '停止', '等待回复可见停止');
  const waitStopPad = await page.$eval('#wait-bar', (bar) => {
    const btn = bar.querySelector('#wait-stop-btn').getBoundingClientRect();
    const r = bar.getBoundingClientRect();
    return { pad: r.right - btn.right, barW: r.width, btnX: btn.left - r.left };
  });
  check(waitStopPad.pad >= 10 && waitStopPad.pad <= 16, '停止贴在等待条右端', waitStopPad);
  check((await page.title()) === 'Linger', '进入后未读清零', await page.title());
  // 进会话即转已读，且列表那份 DOM 要跟着重画——返回时是直接露出原来那份，
  // 不重画的话未读标记会赖在上面。
  await page.waitForFunction(() => !document.querySelector('.session-item.is-unread'), { timeout: 5000 });
  check((await unreadRows()).length === 0, '全量帧到达后列表未读标记也跟着消失', await unreadRows());
  check(await page.$eval('#status-filter [aria-checked="true"]', btn => btn.dataset.status === 'waitingUser'), '最后一条等待未读打开后定位等待回复');
  check(await page.evaluate(() => localStorage.getItem('linger.mobile.statusFilter.v1')) === 'waitingUser', '最后未读的状态落点持久化');
  await page.waitForFunction(() => document.querySelector('#status-filter [data-status="unread"]').getBoundingClientRect().width < 1);
  check(await page.$eval('#status-filter [data-status="unread"]', btn => getComputedStyle(btn).visibility === 'hidden'), '未读清零后动画收起入口');
  check((await visibleSessionIds()).includes('s4'), '读过的真实等待仍在等待回复列表', await visibleSessionIds());
  await tap('.status-chip[data-status="all"]');
  if (process.env.LINGER_MOBILE_FILTERS_ONLY === '1') {
    const failures = problems.filter(p => p.startsWith('pageerror'));
    console.log('Mobile filter checks complete: unread/waiting/offline, counts, search, selection, reading, persistence and rendered chips.');
    console.log(failures.length ? failures.join('\n') : 'No page errors or assertion failures.');
    await browser.close();
    process.exitCode = failures.length ? 1 : 0;
    return;
  }
  // 正在看的会话自己回来不提醒（前台）。后台则连这场也进系统通知名单。
  await page.evaluate(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's4' }) }));
  await sleep(600);
  check(!(await noticeShown()), '正在看的会话不再重复提醒');
  check(await page.evaluate(() => {
    const bg = lingerMobileAlertIds(['s4', 's2'], 's4', true).join(',');
    const fg = lingerMobileAlertIds(['s4', 's2'], 's4', false).join(',');
    return bg === 's4,s2' && fg === 's2';
  }), '后台连正在看的会话也进通知名单，前台仍跳过正在看的');

  // ---- 阶段 C：回复中也能发（排队）、撤回、停止（两步确认） ----
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  await tap('.session-item[data-session-id="s3"]');
  await page.waitForSelector('#turn-dock #stop-btn:not([hidden])', { timeout: 5000 });
  check((await page.$eval('#input', (el) => el.placeholder)).includes('排队'), '回复中的输入框提示会排队', await page.$eval('#input', (el) => el.placeholder));
  await page.type('#input', '排队的话');
  check(!(await page.$eval('#send-btn', (el) => el.disabled)), '没有等待时发送按钮也可用');
  await page.click('#send-btn');
  await page.waitForSelector('#outbox:not([hidden]) .outbox-item', { timeout: 5000 });
  check((await text('.linger-feedback-sr') || '').includes('已排队'), '发送后提示已排队', await text('.linger-feedback-sr'));
  check((await text('.outbox-item .outbox-text')) === '排队的话', '排队列表显示这条消息', await text('.outbox-item .outbox-text'));
  check((await page.$eval('#input', (el) => el.value)) === '', '排队后输入框清空');
  await shot('10-queued');
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  check((await text('.session-item[data-session-id="s3"] .queue-flag')) === '排队 1', '列表条目带排队数', await text('.session-item[data-session-id="s3"] .queue-flag'));
  await tap('.session-item[data-session-id="s3"]');
  await page.waitForSelector('#outbox:not([hidden]) .outbox-remove', { timeout: 5000 });
  await tapButton('#outbox button', '撤回');
  await page.waitForFunction(() => document.getElementById('outbox').hidden, { timeout: 5000 });
  check(true, '撤回后排队列表收起');
  // 停止：第一下只是武装，第二下才发。
  await tap('#stop-btn');
  check((await text('#stop-btn')) === '确认停止？', '第一次点「停止」进入确认态', await text('#stop-btn'));
  check(await page.$eval('#turn-live', (el) => !el.hidden && el.getAttribute('aria-busy') === 'true'), '确认态下执行仍在继续');
  await tap('#stop-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  check(await page.$eval('#chat-screen', el => el.hidden), '停止成功后关闭当前会话');
  check(!!(await page.$('.session-item[data-session-id="s3"]')), '停止后保留会话记录');
  check((await text('.linger-feedback-sr') || '').includes('停下'), '停止成功提示', await text('.linger-feedback-sr'));
  await shot('11-stopped');

  // 角标只数「还在等 ∧ 你没看过这一轮」的：s2 回来 → 角标 +1；「桌面」把它回掉 → 掉出角标。
  //
  // 此刻 s4 也在角标里：:381 那次 /mock/turn 给了它**新的一轮**（since 更新），而你看过的是
  // 上一轮——按「未读 = 在等 ∧ 没看过这一轮」的定义，它确实又该算未读。所以这里等 2 不是 1。
  // （这条以前等 1，因为旧判据是「跨帧跃迁」：正在看的会话被 filter 掉，压根不进集合。
  //  换成现算之后，「正在看」不再是豁免——退出会话后它就是一条你没看过的新等待。）
  const badgeText = () => page.$eval('#turn-badge', (el) => el.textContent);
  await page.waitForFunction(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's2' }) }).then(() => true), { timeout: 5000 });
  await page.waitForFunction(() => document.getElementById('turn-badge').textContent === '2 个会话等你', { timeout: 5000 })
    .catch(async () => { check(false, '角标没数到 s2 与 s4 这两条未读', await badgeText()); });
  check(true, '角标计数：s2 新回来 + s4 那一轮没看过', await badgeText());
  // 「桌面」把 s2 回掉 → 它不再在等 → 掉出角标；s4 还在等，角标回到 1。
  await page.evaluate(() => fetch('/api/reply?k=mock&client=x', { method: 'POST', body: JSON.stringify({ sessionId: 's2', text: '桌面答的' }) }));
  await page.waitForFunction(() => document.getElementById('turn-badge').textContent === '1 个会话等你', { timeout: 5000 })
    .catch(async () => { check(false, '别处回掉的等待没掉出角标', await badgeText()); });
  check((await page.title()) === '(1) Linger', '别处回掉的等待不再计入角标（s4 那条仍在）', await page.title());
  await page.$eval('#toast', (el) => { el.hidden = true; });

  // ---- 「回来了」卡片：到点自己收起；可见期间又有别的会话回来就并成一条 ----
  // 自动消失：卡片只是提醒，不是未读的载体——它走了，角标不变（此刻 s2 新回来 + s4 那轮没看过 = 2）。
  await page.evaluate(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's2' }) }));
  await page.waitForSelector('#turn-notice.show', { timeout: 5000 });
  check((await text('#turn-notice-title')) === 'mcp-4132-2', '单条卡片标题是那个会话', await text('#turn-notice-title'));
  await page.waitForFunction(() => !document.getElementById('turn-notice').classList.contains('show'), { timeout: 8000 })
    .catch(() => check(false, '卡片没有到点自己收起'));
  check(!(await noticeShown()), '卡片到点自己收起');
  check((await badgeText()) === '2 个会话等你', '卡片消失后未读角标不变', await badgeText());
  // 合并：桌面先把 s2 / s4 都回掉（它们才能再「回来」），然后先后回来 → 同一张卡片写 2 条，点它回列表。
  await page.evaluate(() => fetch('/api/reply?k=mock&client=x', { method: 'POST', body: JSON.stringify({ sessionId: 's2', text: '桌面答的' }) }));
  await page.evaluate(() => fetch('/api/reply?k=mock&client=x', { method: 'POST', body: JSON.stringify({ sessionId: 's4', text: '桌面答的' }) }));
  await page.waitForFunction(() => document.getElementById('turn-badge').hidden, { timeout: 5000 });
  await page.evaluate(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's2' }) }));
  await page.waitForFunction(() => document.getElementById('turn-notice-title').textContent === 'mcp-4132-2', { timeout: 5000 });
  // 气泡的弹入（`.pop`）只给这一帧刚变成未读的那一条。列表每帧整张重画，不这么做的话
  // 每来一帧所有气泡就重弹一次。mock 只在动作时推帧，所以这里每一步恰好一帧，能精确到帧查。
  const popRows = () => page.$$eval('.session-item .unread-dot.pop', (els) => els.map((el) => el.closest('.session-item').dataset.sessionId));
  check((await popRows()).join(',') === 's2', 's2 刚回来的这一帧，只有 s2 的气泡带弹入', await popRows());
  await page.evaluate(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's4' }) }));
  await page.waitForFunction(() => document.getElementById('turn-notice-title').textContent === '2 个会话回来了', { timeout: 5000 })
    .catch(async () => check(false, '第二条回来没并进卡片', await text('#turn-notice-title')));
  check((await popRows()).join(',') === 's4', '下一帧 s4 刚回来：s4 弹入、s2 的气泡不再重弹', await popRows());
  check((await unreadRows()).slice().sort().join(',') === 's2,s4', '不弹了不等于没了：s2 的气泡还在', await unreadRows());
  check((await text('#turn-notice-sub')).includes('回列表'), '合并后的卡片说明点了回列表', await text('#turn-notice-sub'));
  check(await noticeShown(), '合并后仍是同一张卡片在显示');
  await tap('#turn-notice');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  check(!(await noticeShown()), '多条合并时点卡片回列表，卡片收起');
  check((await unreadRows()).slice().sort().join(',') === 's2,s4', '列表上两条都带未读标记', await unreadRows());
  // 桌面把两条都回掉，角标归零。后面的阶段不依赖 s4 在等（只在选择模式里删它）。
  await page.evaluate(() => fetch('/api/reply?k=mock&client=x', { method: 'POST', body: JSON.stringify({ sessionId: 's2', text: '桌面答的' }) }));
  await page.evaluate(() => fetch('/api/reply?k=mock&client=x', { method: 'POST', body: JSON.stringify({ sessionId: 's4', text: '桌面答的' }) }));
  await page.waitForFunction(() => document.getElementById('turn-badge').hidden, { timeout: 5000 });

  // ---- 阶段 D：新建会话——选窗口 → 选模型（记住上次）→ 第一句 → 直接进入新会话 ----
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  await tap('#compose-btn');
  await page.waitForSelector('#compose-sheet:not([hidden]) #compose-clients-trigger:not([hidden])', { timeout: 5000 });
  check(await page.$eval('#compose-clients', (el) => el.hidden), '窗口下拉默认收起');
  const clientTriggerH = await page.$eval('#compose-clients-trigger', (el) => el.getBoundingClientRect().height);
  check(clientTriggerH > 0 && clientTriggerH < 88, '窗口选择收成一行', clientTriggerH);
  await tap('#compose-clients-trigger');
  await page.waitForSelector('#compose-clients:not([hidden]) .pick-item', { timeout: 5000 });
  const picks = await page.$$eval('#compose-clients .pick-item', (els) => els.map((el) => ({
    id: el.dataset.clientId, name: el.querySelector('.pick-name').textContent, sub: el.querySelector('.pick-sub').textContent,
    selected: el.classList.contains('selected'), tag: (el.querySelector('.pick-tag') || {}).textContent || '',
  })));
  // glass（Cursor Agents）窗口展开成两个项目：目标 id 带 `::`，当前项目默认选中、标「当前项目」。
  check(picks.length === 2 && picks[0].selected && picks[0].tag === '当前项目', '默认选中当前项目', picks);
  check(picks.map((p) => p.id).join(',') === 'win-agents::ws-shop,win-agents::ws-linger', '目标 id 是「窗口::项目」', picks.map((p) => p.id));
  check(picks.map((p) => p.name).join(',') === 'shop-api · main,linger', '按项目名显示，有分支的跟在名字后面', picks.map((p) => p.name));
  check(picks[0].sub === 'Cursor Agents · 未装 Linger，发送时会写入规则' && picks[1].sub === 'Cursor Agents · movebrickschi/goofish-linger · 未加载，首次会慢几秒',
    '副标题：窗口名；未托管标写入规则；仓库名不同时带上；没加载过的项目提示会慢', picks.map((p) => p.sub));
  await waitComposeModelReady();
  // 默认 = 该窗口上一个对话的设置（mock 的 last：GPT-5 / effort=high / context=1m → 由 1m 推出 maxMode）。
  const knobs = () => page.$$eval('#compose-params .param-row', (els) => els.map((el) => {
    const chip = el.querySelector('.status-chip.on');
    const input = el.querySelector('input[type="checkbox"]');
    return {
      id: el.dataset.paramId,
      value: chip ? chip.getAttribute('data-value') : (input && input.checked ? 'true' : 'false'),
    };
  }));
  check((await composeModelValue()) === 'gpt-5', '默认模型 = 窗口上一个对话的模型', await composeModelValue());
  check((await text('#compose-model-name')) === 'GPT-5', '触发行主行是模型名', await text('#compose-model-name'));
  const modelSub = await text('#compose-model-sub');
  check(!!modelSub && (modelSub.includes('1M') || modelSub.includes('High')), '触发行副行带档位摘要', modelSub);
  check(!(await page.$('#compose-max')), '没有 Max 开关');
  let k = await knobs();
  check(JSON.stringify(k) === JSON.stringify([{ id: 'effort', value: 'high' }, { id: 'fast', value: 'false' }, { id: 'context', value: '1m' }]),
    '旋钮默认 = 上一个对话的参数（effort/fast/context）', k);
  check((await text('#compose-model-note')).includes('上一个对话'), '说明文案指出默认来自上一个对话', await text('#compose-model-note'));
  await tap('#compose-model-trigger');
  await page.waitForSelector('#compose-model-sheet:not([hidden])', { timeout: 5000 });
  const firstModel = await page.$eval('#compose-model-list .pick-item', (el) => el.textContent);
  check(!!firstModel && firstModel.includes('不指定'), '打开清单后第一项是「不指定」', firstModel);
  await tap('#compose-model-close');
  await page.waitForFunction(() => document.getElementById('compose-model-sheet').hidden, { timeout: 3000 });
  check(await page.$eval('#compose-mode-row [data-mode="agent"]', (el) => el.classList.contains('on')), '新建默认 Agent');
  check(await page.$eval('#compose-send', (el) => el.disabled), '没输入第一句不能发');
  // last 的 1m 组合应推出 maxMode=true；先发一条钉住，再回去测切模型。
  await tap('#compose-mode-row [data-mode="plan"]');
  check(await page.$eval('#compose-mode-row [data-mode="plan"]', (el) => el.classList.contains('on')), '新建改选 Plan');
  await page.type('#compose-text', '验 max 推导');
  await page.click('#compose-send');
  await page.waitForFunction(() => document.getElementById('chat-title').textContent === '验 max 推导', { timeout: 5000 });
  await page.waitForFunction(() => {
    const sheet = document.getElementById('compose-sheet');
    const button = document.getElementById('compose-send');
    return sheet && sheet.hidden && button && button.getAttribute('aria-busy') === 'false';
  }, { timeout: 5000 });
  const firstComposed = await page.evaluate(() => fetch('/mock/composed').then((r) => r.json()));
  check(firstComposed[0].model === 'gpt-5' && firstComposed[0].maxMode === true, 'last 的 1m 组合发出 maxMode=true', firstComposed[0]);
  check(firstComposed[0].mode === 'plan', '新建选 Plan 后发出 mode=plan', firstComposed[0].mode);
  check(JSON.stringify(firstComposed[0].modelParams) === JSON.stringify([{ id: 'effort', value: 'high' }, { id: 'fast', value: 'false' }, { id: 'context', value: '1m' }]),
    'last 的旋钮原样发出', firstComposed[0].modelParams);
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  await tap('#compose-btn');
  await page.waitForSelector('#compose-sheet:not([hidden]) #compose-clients-trigger:not([hidden])', { timeout: 5000 });
  await waitComposeModelReady();
  // 换到 linger 项目（会重新拉清单并复位；等那一趟回来。`::` 在 URL 里编码成 %3A%3A，模型清单按整个目标 id 问）。
  const modelsReloaded = page.waitForResponse((r) => r.url().includes('/api/models') && r.url().includes('win-agents%3A%3Aws-linger'), { timeout: 5000 });
  await tap('#compose-clients-trigger');
  await page.waitForSelector('#compose-clients:not([hidden]) .pick-item[data-client-id="win-agents::ws-linger"]', { timeout: 5000 });
  await tap('#compose-clients .pick-item[data-client-id="win-agents::ws-linger"]');
  await modelsReloaded;
  await sleep(150);
  await page.waitForFunction(() => document.querySelector('#compose-clients .pick-item[data-client-id="win-agents::ws-linger"]').classList.contains('selected'), { timeout: 3000 });
  await waitComposeModelReady();
  // 切到 Claude：旋钮只剩 thinking（不支持 fast 的模型就没有 fast）。
  await pickComposeModel('claude-4-sonnet');
  k = await knobs();
  check(k.length === 1 && k[0].id === 'thinking' && k[0].value === 'true', 'Claude 只有 thinking 旋钮且取默认档', k);
  // 切回 GPT-5：没有 Max 提示，参数吸附到非 Max 默认档（low / off / 200k）。
  await pickComposeModel('gpt-5');
  k = await knobs();
  check(JSON.stringify(k) === JSON.stringify([{ id: 'effort', value: 'low' }, { id: 'fast', value: 'false' }, { id: 'context', value: '200k' }]), '切回后吸附到 Cursor 非 Max 默认档', k);
  // 翻旋钮吸附：先 effort=high 再开 fast（合法）；再把 effort 翻成 max → fast 被吸附回 false（Cursor 没有 max+fast 这一档）。
  await tap('#compose-params [data-param-id="effort"] .status-chip[data-value="high"]');
  await page.click('#compose-params [data-param-id="fast"] input');
  k = await knobs();
  check(k[0].value === 'high' && k[1].value === 'true', 'effort=high + fast=on 是合法组合，两者都留住', k);
  await tap('#compose-params [data-param-id="effort"] .status-chip[data-value="max"]');
  k = await knobs();
  check(k[0].value === 'max' && k[1].value === 'false', 'effort=max 时 fast 吸附回 off（刚翻的 effort 留住）', k);
  await page.type('#compose-text', '把登录页改成深色\n第二行说明');
  check(!(await page.$eval('#compose-send', (el) => el.disabled)), '有第一句后可发');
  await shot('12-compose');
  await page.click('#compose-send');
  await page.waitForFunction(() => document.getElementById('chat-title').textContent === '把登录页改成深色', { timeout: 5000 });
  await page.waitForFunction(() => {
    const sheet = document.getElementById('compose-sheet');
    const button = document.getElementById('compose-send');
    return sheet && sheet.hidden && button && button.getAttribute('aria-busy') === 'false';
  }, { timeout: 5000 });
  check(await page.$eval('#compose-sheet', (el) => el.hidden), '发出后弹层关闭');
  check((await text('#chat-sub')) === 'linger', '新会话落在所选窗口的项目下', await text('#chat-sub'));
  await page.waitForFunction(() => document.getElementById('messages').textContent.includes('把登录页改成深色'), { timeout: 5000 });
  check(await page.$eval('#turn-live', (el) => !el.hidden && !el.querySelector('#stop-btn').hidden), '新会话立刻显示统一执行状态');
  const composedReq = await page.evaluate(() => fetch('/mock/composed').then((r) => r.json()));
  check(composedReq[1].clientId === 'win-agents::ws-linger', '所选项目的目标 id 原样发给后端（后端据此把对话建到该项目）', composedReq[1].clientId);
  check(composedReq[1].model === 'gpt-5' && composedReq[1].maxMode === false, '切模型后非 Max 默认档发出 maxMode=false', composedReq[1]);
  check(JSON.stringify(composedReq[1].modelParams) === JSON.stringify([{ id: 'effort', value: 'max' }, { id: 'fast', value: 'false' }, { id: 'context', value: '200k' }]),
    '旋钮取值作为 modelParams 透传到后端', composedReq[1].modelParams);
  await shot('13-composed-chat');
  // 再开弹层：窗口的上一个对话仍是 mock 的 last → 默认又回到 GPT-5 / effort=high / context=1m（不是手机上次选的）。
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  check((await visibleSessionIds()).includes('cmp-new-1'), '列表里出现新会话', await visibleSessionIds());
  await tap('#compose-btn');
  await waitComposeModelReady();
  check((await composeModelValue()) === 'gpt-5', '窗口上一个对话的配置优先于手机记住的');
  k = await knobs();
  check(k[0].value === 'high' && k[2] && k[2].value === '1m', '参数同样优先取上一个对话的', k);
  // 纯函数：没有 last 时才用手机记住的；这里直接验记忆内容已含参数。
  const remembered = await page.evaluate(() => JSON.parse(localStorage.getItem('linger.mobile.lastModel.v2')));
  check(remembered && remembered.model === 'gpt-5' && remembered.params && remembered.params.effort === 'max', '手机记住上次发送的模型与参数', remembered);
  await tap('#compose-close');

  // Grok 项目也是下拉。Bot Agent 列表仍是卡片，这里不测。测完切回 Cursor，后面的列表还是 Cursor 会话。
  await waitComposeIdle();
  await tapEngine('grok');
  await tap('#compose-btn');
  await page.waitForSelector('#compose-sheet:not([hidden]) #compose-grok-block:not([hidden]) #compose-grok-workspace-trigger:not([hidden])', { timeout: 5000 });
  check(await page.$eval('#compose-grok-workspaces', (el) => el.hidden), '项目下拉默认收起');
  const grokTriggerH = await page.$eval('#compose-grok-workspace-trigger', (el) => el.getBoundingClientRect().height);
  check(grokTriggerH > 0 && grokTriggerH < 88, '项目选择收成一行', grokTriggerH);
  const grokClosed = await page.$eval('#compose-grok-workspace-name', (el) => el.textContent);
  const folderOf = (text) => String(text || '').split(' · ')[0];
  check(folderOf(grokClosed) === 'linger' || folderOf(grokClosed) === 'shop-api', '收起时显示当前项目名', grokClosed);
  await tap('#compose-grok-workspace-trigger');
  await page.waitForSelector('#compose-grok-workspaces:not([hidden]) .pick-item', { timeout: 3000 });
  const grokPicks = await page.$$eval('#compose-grok-workspaces .pick-item', (els) => els.map((el) => el.querySelector('.pick-name').textContent));
  check(grokPicks.indexOf('linger') >= 0 && grokPicks.indexOf('shop-api · main') >= 0,
    '项目菜单列出目录，有分支的名字后面带上分支', grokPicks);
  const grokOther = folderOf(grokClosed) === 'linger' ? 'shop-api' : 'linger';
  await page.$$eval('#compose-grok-workspaces .pick-item', (els, name) => {
    const el = els.find((node) => {
      const text = (node.querySelector('.pick-name') || {}).textContent || '';
      return text === name || text.startsWith(name + ' · ');
    });
    if (!el) throw new Error('missing project ' + name);
    el.click();
  }, grokOther);
  await page.waitForFunction((name) => {
    const menu = document.getElementById('compose-grok-workspaces');
    const label = document.getElementById('compose-grok-workspace-name');
    const text = label && label.textContent || '';
    return menu && menu.hidden && (text === name || text.startsWith(name + ' · '));
  }, { timeout: 3000 }, grokOther);
  check(!(await page.$eval('#compose-send', (el) => el.disabled)), '选中项目后可以创建会话');
  await tap('#compose-close');
  // Kiro CLI 走工作区新建页，保留项目和首句入口。
  await waitComposeIdle();
  await tapEngine('kiro');
  await tap('#compose-btn');
  await page.waitForSelector('#compose-sheet:not([hidden]) #compose-grok-block:not([hidden])', { timeout: 5000 });
  const kiroSheet = await page.evaluate(() => ({
    cursorHidden: document.getElementById('compose-cursor-block').hidden,
    workspaceVisible: !document.getElementById('compose-grok-workspace-trigger').hidden,
    firstMessageVisible: document.getElementById('compose-grok-text').getClientRects().length > 0,
    modeHidden: document.getElementById('compose-grok-mode-peek').hidden,
    modeRowHidden: document.getElementById('compose-grok-mode-row').hidden,
    modelVisible: !document.getElementById('compose-grok-model-peek').hidden,
  }));
  check(kiroSheet.cursorHidden && kiroSheet.workspaceVisible && kiroSheet.firstMessageVisible,
    'Kiro 新建页显示项目和首句入口', kiroSheet);
  check(kiroSheet.modeHidden && kiroSheet.modeRowHidden && kiroSheet.modelVisible,
    'Kiro 新建页保留自己的模型入口、隐藏不支持的模式', kiroSheet);
  await tap('#compose-close');
  await tapEngine('cursor');

  // Cursor 项目组加号与 Grok 一样能新建。没写第一句走空草稿，写了仍走 /api/compose。
  const cursorAdds = await page.$$eval('.group-head', (els) => els.map((el) => ({
    key: el.dataset.groupKey,
    label: el.querySelector('.group-add') ? el.querySelector('.group-add').getAttribute('aria-label') : '',
  })));
  check(cursorAdds.filter((h) => h.key !== '__ungrouped__').every((h) => h.label.indexOf('新建会话') >= 0),
    'Cursor 项目组头可以新建会话', cursorAdds);
  check(!cursorAdds.some((h) => h.key === '__ungrouped__' && h.label), '未归类没有新建', cursorAdds);
  await waitComposeIdle();
  await tap('.group-head[data-group-key="c:/projects/shop-api"] .group-add');
  await page.waitForSelector('#compose-sheet:not([hidden]) #compose-clients-name', { timeout: 5000 });
  await waitComposeModelReady();
  check((await text('#compose-clients-name')) === 'shop-api · main', '组头新建预选这个项目，名字后面带分支', await text('#compose-clients-name'));
  check((await text('#compose-send')) === '创建会话', '没写第一句是创建会话', await text('#compose-send'));
  check(!(await page.$eval('#compose-send', (el) => el.disabled)), '项目已选中就可以创建空会话');
  await page.click('#compose-send');
  await page.waitForFunction(() => document.getElementById('chat-title').textContent === 'shop-api', { timeout: 5000 });
  await page.waitForFunction(() => {
    const sheet = document.getElementById('compose-sheet');
    const button = document.getElementById('compose-send');
    return sheet && sheet.hidden && button && button.getAttribute('aria-busy') === 'false';
  }, { timeout: 5000 });
  const drafted = await page.evaluate(() => fetch('/mock/composed').then((r) => r.json()));
  const drafts = drafted.filter((c) => c.draft);
  check(drafts.some((c) => c.draft && String(c.workspace).replace(/\\/g, '/').toLowerCase() === 'c:/projects/shop-api' && c.clientId === 'win-agents::ws-shop'),
    '空会话走项目草稿，并带上选中的窗口', drafts);
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  await waitComposeIdle();
  await tap('.group-head[data-group-key="c:/projects/shop-api"] .group-add');
  await page.waitForSelector('#compose-sheet:not([hidden]) #compose-text', { timeout: 5000 });
  await waitComposeModelReady();
  await page.type('#compose-text', '从组头发出');
  check((await text('#compose-send')) === '创建并发送', '写了第一句改成创建并发送', await text('#compose-send'));
  const composeCalls = [];
  const onCompose = (req) => {
    if (req.url().includes('/api/compose')) composeCalls.push(req.url());
  };
  page.on('request', onCompose);
  await page.click('#compose-send');
  await page.waitForFunction(() => document.getElementById('chat-title').textContent === '从组头发出', { timeout: 5000 });
  page.off('request', onCompose);
  const sentFromGroup = await page.evaluate(() => fetch('/mock/composed').then((r) => r.json()));
  const sent = sentFromGroup[sentFromGroup.length - 1];
  check(sent && !sent.draft && sent.text === '从组头发出' && sent.clientId === 'win-agents::ws-shop' && composeCalls.length === 1,
    '有正文仍走 compose', sent);
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });

  // 组头弹层关掉后，右上角新建必须回到「先写第一句」，不能沿用上一次的空草稿。
  await waitComposeIdle();
  await tap('.group-head[data-group-key="c:/projects/shop-api"] .group-add');
  await page.waitForSelector('#compose-sheet:not([hidden]) #compose-send', { timeout: 5000 });
  await waitComposeModelReady();
  check((await text('#compose-send')) === '创建会话', '组头打开时仍是创建会话', await text('#compose-send'));
  await tap('#compose-close');
  await page.waitForFunction(() => {
    const sheet = document.getElementById('compose-sheet');
    return sheet && sheet.hidden;
  }, { timeout: 3000 });
  await waitComposeIdle();
  await sleep(620);
  const groupPosts = [];
  const onGroupDraft = (req) => {
    if (req.url().includes('/api/cursor/group-session')) groupPosts.push(req.url());
  };
  page.on('request', onGroupDraft);
  await tap('#compose-btn');
  await page.waitForSelector('#compose-sheet:not([hidden]) #compose-send', { timeout: 5000 });
  check((await text('#compose-send')) === '发出并开始', '关掉组头后再从右上角打开，要先写第一句', await text('#compose-send'));
  await waitComposeModelReady();
  check((await text('#compose-send')) === '发出并开始', '窗口列表回来后仍是发出并开始', await text('#compose-send'));
  check(await page.$eval('#compose-send', (el) => el.disabled), '没有第一句时发送按钮不可用');
  await page.$eval('#compose-send', (el) => el.click());
  await sleep(250);
  check(groupPosts.length === 0, '空点不走项目草稿', groupPosts);
  page.off('request', onGroupDraft);
  await tap('#compose-close');
  await page.waitForFunction(() => {
    const sheet = document.getElementById('compose-sheet');
    return sheet && sheet.hidden;
  }, { timeout: 3000 });

  // ---- 镜像自动同步：不再提供开关，清理旧偏好，钉号会话按 id 兜底订镜像 ----
  let subscribeCalls = 0;
  page.on('request', (req) => { if (req.url().includes('/api/mirror/subscribe')) subscribeCalls += 1; });
  await tap('.session-item[data-session-id="s3"]');
  await page.waitForSelector('#turn-live:not([hidden])', { timeout: 5000 });
  check(await page.$('#mirror-toggle') === null, '镜像只保留自动同步');
  check(await page.$('#mirror-btn, #mirror-sheet') === null, '聊天不再显示独立镜像入口');
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  const legacyMirrorKey = await page.evaluate(() => 'linger.partition.' + JSON.stringify([location.origin, 'mock-user', 'mock-workspace']) + '.linger.mobile.mirrorEnabled.v1');
  await page.evaluate(key => localStorage.setItem(key, 'off'), legacyMirrorKey);
  await page.reload({ waitUntil: 'networkidle2' }).catch(() => {});
  await page.waitForSelector('.session-item', { timeout: 8000 });
  check(await page.evaluate(key => localStorage.getItem(key) === null, legacyMirrorKey), '清理旧关闭偏好');
  // 钉号会话（statuses 里 composerId 为 null、id 本身是 UUID）：进入后自动兜底订阅。
  await page.evaluate(() => fetch('/mock/pinned', { method: 'POST', body: '{}' }));
  await page.waitForSelector('.session-item[data-session-id="0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"]', { timeout: 5000 });
  const beforePinned = subscribeCalls;
  await tap('.session-item[data-session-id="0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"]');
  await page.waitForFunction(() => document.getElementById('chat-title').textContent === '钉号会话', { timeout: 5000 });
  check(await page.$('#mirror-btn, #mirror-sheet') === null, '钉号会话也直接使用聊天内执行区');
  check(await page.$('#mirror-toggle') === null, '新会话也不显示镜像开关');
  check(subscribeCalls > beforePinned, '进入钉号会话自动订阅', { beforePinned, now: subscribeCalls });
  await page.waitForSelector('#turn-live:not([hidden])', { timeout: 5000 });
  check(await page.$('#turn-live') !== null, '聊天内执行区保持可用');
  await shot('14-mirror-auto-sync');

  // ---- 锁屏提醒（Web Push）+ 前台提示音 ----
  // 127.0.0.1 在 Chromium 里是安全上下文：SW 能注册、Notification/PushManager 都在。
  const swState = await page.evaluate(() => Promise.race([
    navigator.serviceWorker.ready.then((reg) => (reg.active ? reg.active.state : 'no-active')),
    new Promise((resolve) => setTimeout(() => resolve('timeout'), 5000)),
  ]));
  check(swState === 'activated', 'Service Worker 已注册并激活', swState);
  // SW 不带 fetch 处理器：受控页面上 API 与 SSE 照旧（前面所有断言都是在 SW 激活后过的，这里再点一次名）。
  const controlled = await page.evaluate(async () => {
    const res = await fetch('/api/state?k=mock&client=probe');
    return { controller: !!navigator.serviceWorker.controller, status: res.status, json: !!(await res.json()).sessions };
  });
  check(controlled.status === 200 && controlled.json, 'SW 生效后 /api/state 不受影响', controlled);
  const wav = await page.evaluate(() => {
    const buf = lingerMobileChimeWav();
    const v = new DataView(buf);
    const tag = (o) => String.fromCharCode(v.getUint8(o), v.getUint8(o + 1), v.getUint8(o + 2), v.getUint8(o + 3));
    return { riff: tag(0), wave: tag(8), fmt: tag(12), data: tag(36), bytes: buf.byteLength, declared: v.getUint32(40, true) + 44 };
  });
  check(wav.riff === 'RIFF' && wav.wave === 'WAVE' && wav.fmt === 'fmt ' && wav.data === 'data' && wav.bytes === wav.declared, '提示音 WAV 头合法', wav);

  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  check(!(await page.$eval('#alerts-btn', (el) => el.classList.contains('is-on'))), '未订阅时铃铛不亮点');
  await openAccountSettings('#alerts-btn');
  await page.waitForSelector('#alerts-sheet:not([hidden])', { timeout: 3000 });
  const capability = await page.evaluate(() => window.lingerPush.capability());
  check(capability === 'ready', 'Chromium + 127.0.0.1 → 可以开启', capability);
  check(!(await page.$eval('#alerts-enable', (el) => el.hidden)), '「开启锁屏提醒」按钮可见');
  check((await text('#alerts-push-status')).includes('开启后'), '状态文案说明开启后的效果', await text('#alerts-push-status'));
  await shot('15-alerts-sheet');
  // 前台提示音开关：持久化；无音频设备时 play() 被拒也只是 toast，不算错。
  await tap('#alerts-sound');
  check(await page.evaluate(() => localStorage.getItem('linger.mobile.sound.v1') === '1'), '提示音开关持久化');

  // ---- 免打扰：一个开关静掉页面内全部出口、门同步到桌面（mock 记 muted）；未读照常。最后必须关回去——
  //      后面 :337 / :665 等阶段都期待 toast 出现。计划：docs/plans/2026-09-07-mobile-do-not-disturb.md ----
  const dndClientId = await page.evaluate(() => localStorage.getItem('linger.mobile.client'));
  const mockMuted = async () => (await page.evaluate(() => fetch('/mock/push').then((r) => r.json()))).muted || {};
  const badgeNumber = () => page.evaluate(() => {
    const el = document.getElementById('turn-badge');
    return el.hidden ? 0 : parseInt(el.textContent, 10) || 0;
  });
  const dndToast = (re) => page.waitForFunction((src) => new RegExp(src).test((document.querySelector('.linger-feedback-sr') || {}).textContent || ''), { timeout: 5000 }, re.source);
  await tap('#alerts-dnd');
  check(await page.evaluate(() => localStorage.getItem('linger.mobile.dnd.v1') === '1'), '免打扰开关持久化');
  check(await page.$eval('#alerts-btn', (el) => el.classList.contains('is-dnd')), '免打扰时铃铛划线');
  await dndToast(/已开启免打扰/);
  check((await mockMuted())[dndClientId] === true, '免打扰同步到桌面（mock 记 muted:true）', await mockMuted());
  await shot('15b-alerts-dnd');
  await closeAccountSettings();
  await page.$eval('#toast', (el) => { el.hidden = true; });
  await shot('15c-dnd-bell');
  // s3 在整条冒烟里此前从没被 turn 过：让它回来 → 行上出未读、角标 +1，但 toast 不出。
  const badgeBeforeDnd = await badgeNumber();
  await page.evaluate(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's3' }) }));
  await page.waitForSelector('.session-item[data-session-id="s3"].is-unread', { timeout: 5000 })
    .catch(() => check(false, '免打扰下帧没到：s3 行没有未读标记'));
  const badgeAfterDnd = await badgeNumber();
  check(badgeAfterDnd === badgeBeforeDnd + 1, '免打扰下未读角标照常 +1', { badgeBeforeDnd, badgeAfterDnd });
  await sleep(800);
  // 「回来了」的提示如今是右上角卡片（#turn-notice），不再走 toast：两处都要静。
  check(!(await noticeShown()) && (await page.$eval('#toast', (el) => el.hidden)), '免打扰下「回来了」不弹卡片、不弹 toast');
  // 把 s3 回掉：mock 会从 turned 里删掉它，s3 回到原状，不影响后面滑动阶段看到的几何。
  await page.evaluate(() => fetch('/api/reply?k=mock&client=x', { method: 'POST', body: JSON.stringify({ sessionId: 's3', text: '桌面答的' }) }));
  await page.waitForFunction(() => !document.querySelector('.session-item[data-session-id="s3"].is-unread'), { timeout: 5000 })
    .catch(() => check(false, '回掉 s3 后未读标记没消失'));
  // 关回去。
  await openAccountSettings('#alerts-btn');
  await page.waitForSelector('#alerts-sheet:not([hidden])', { timeout: 3000 });
  await tap('#alerts-dnd');
  check(await page.evaluate(() => localStorage.getItem('linger.mobile.dnd.v1') === '0'), '免打扰关回去并持久化');
  check(!(await page.$eval('#alerts-btn', (el) => el.classList.contains('is-dnd'))), '关掉后铃铛不再划线');
  await dndToast(/已关闭免打扰/);
  check((await mockMuted())[dndClientId] === false, '关掉后桌面同步为 muted:false', await mockMuted());
  await page.$eval('#toast', (el) => { el.hidden = true; });

  // 开启推送：授权给到；headless 里 subscribe 可能因为没有推送服务而失败——两种结果都合法，只要不是脚本错误。
  await browser.defaultBrowserContext().overridePermissions('http://127.0.0.1:8931', ['notifications']);
  await tap('#alerts-enable');
  await page.waitForFunction(() => {
    const t = document.querySelector('.linger-notice-message') || document.querySelector('.linger-feedback-sr');
    return t && /锁屏提醒|没开成/.test(t.textContent);
  }, { timeout: 15000 });
  const enableToast = await page.evaluate(() => (document.querySelector('.linger-notice-message') || document.querySelector('.linger-feedback-sr'))?.textContent || '');
  const pushMock = await page.evaluate(() => fetch('/mock/push').then((r) => r.json()));
  const clientId = await page.evaluate(() => localStorage.getItem('linger.mobile.client'));
  if (enableToast.includes('已开启')) {
    check(pushMock.subscriptions.includes(clientId), '订阅已上报到桌面（mock）', pushMock);
    check(await page.evaluate(() => window.lingerPush.capability()) === 'subscribed', '开启后能力变为 subscribed');
    check(await page.$eval('#alerts-btn', (el) => el.classList.contains('is-on')), '订阅后铃铛亮点');
    check(!(await page.$eval('#alerts-test', (el) => el.hidden)), '订阅后出现「推一条测试」');
    await tap('#alerts-test');
    await page.waitForFunction(() => /秒后推送测试通知/.test((document.querySelector('.linger-notice-message') || document.querySelector('.linger-feedback-sr') || {}).textContent || ''), { timeout: 5000 });
    const tests = await page.evaluate(() => fetch('/mock/push').then((r) => r.json()));
    check(tests.tests.includes(clientId), '测试推送请求到达桌面（mock）', tests.tests);
    await shot('16-alerts-subscribed');
    await tap('#alerts-disable');
    await page.waitForFunction(() => /已关闭锁屏提醒/.test((document.querySelector('.linger-feedback-sr') || {}).textContent || ''), { timeout: 5000 });
    const after = await page.evaluate(() => fetch('/mock/push').then((r) => r.json()));
    check(!after.subscriptions.includes(clientId), '关闭后订阅从桌面（mock）移除', after.subscriptions);
  } else {
    console.log('note  headless 里 pushManager.subscribe 未成功（无推送服务），只验证失败提示：', enableToast);
    check(enableToast.includes('没开成'), '订阅失败给出可读原因', enableToast);
    await tap('.linger-notice-close');
    await page.waitForFunction(() => !document.querySelector('.linger-notice'));
  }
  await closeAccountSettings();
  await page.waitForFunction(() => document.getElementById('alerts-sheet').hidden);
  check(await page.$eval('#alerts-sheet', (el) => el.hidden), '弹层可关闭');

  // 可见性上报：切后台 → 桌面收到 hidden:true（sendBeacon）；回前台 → false。
  await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await page.waitForFunction(async (id) => (await fetch('/mock/push').then((r) => r.json())).visibility[id] === true, { timeout: 5000 }, clientId);
  check(true, '切后台上报 hidden:true');
  await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await page.waitForFunction(async (id) => (await fetch('/mock/push').then((r) => r.json())).visibility[id] === false, { timeout: 5000 }, clientId);
  check(true, '回前台上报 hidden:false');

  // ---- 断线重连：中继 503 把 EventSource 打成 CLOSED 后，页面自己连回来；指示器在左上角软件名旁 ----
  check((await page.$('#conn-banner')) === null, '居中胶囊已去掉');
  check(!(await page.$eval('#conn-inline', (el) => el.classList.contains('show'))), '连着时左上角不显示指示器');
  await page.evaluate(() => fetch('/mock/offline', { method: 'POST', body: JSON.stringify({ ms: 2500 }) }));
  await page.waitForSelector('#conn-inline.show', { timeout: 5000 });
  check((await text('#conn-inline .conn-text')) === '正在重连…', '断线后显示「正在重连…」', await text('#conn-inline .conn-text'));
  check(await page.$eval('#conn-inline', (el) => !!el.closest('.brand')), '指示器位于软件名旁（.brand 内）');
  check(await page.$eval('#app', (el) => el.classList.contains('is-offline')), '断线时内容压淡');
  await shot('18-reconnecting');
  // 期间 EventSource 会因 503 进入 CLOSED；不刷新页面，等页面自己按退避重建并连上。
  await page.waitForResponse((r) => r.url().includes('/api/events') && r.status() === 200, { timeout: 15000 });
  await page.waitForFunction(() => !document.getElementById('conn-inline').classList.contains('show'), { timeout: 5000 });
  check(!(await page.$eval('#app', (el) => el.classList.contains('is-offline'))), '503 恢复后不刷新页面自动连回，压淡解除');
  // 连回后帧仍在流：让 s2 回来 → 角标数字 +1，证明新连接活着。
  //
  // 这里比「变化」而不是钉死具体数字：未读是「在等 ∧ 没看过这一轮」现算的，此刻角标里
  // 还挂着前面几轮留下的未读（s4 那条），钉死数字等于把整条冒烟的历史耦合进这一句。
  const badgeCount = () => page.evaluate(() => {
    const el = document.getElementById('turn-badge');
    return el.hidden ? 0 : parseInt(el.textContent, 10) || 0;
  });
  const beforeTurn = await badgeCount();
  await page.evaluate(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's2' }) }));
  await page.waitForFunction((n) => {
    const el = document.getElementById('turn-badge');
    return !el.hidden && (parseInt(el.textContent, 10) || 0) === n + 1;
  }, { timeout: 5000 }, beforeTurn)
    .catch(async () => { check(false, '重连后的连接没收到新帧（角标没跟着 +1）', { beforeTurn, now: await badgeCount() }); });
  check(true, '重连后的连接能收到新帧', { beforeTurn, afterTurn: await badgeCount() });
  await page.evaluate(() => fetch('/api/reply?k=mock&client=x', { method: 'POST', body: JSON.stringify({ sessionId: 's2', text: '桌面答的' }) }));
  await page.waitForFunction((n) => {
    const el = document.getElementById('turn-badge');
    return (el.hidden ? 0 : parseInt(el.textContent, 10) || 0) === n;
  }, { timeout: 5000 }, beforeTurn)
    .catch(async () => { check(false, '别处回掉的等待没掉出角标', await badgeCount()); });
  // 列表上 s2 回来时弹过卡片；下一步进 s1 会把它收起（进任何会话都收起）。
  await tap('.session-item[data-session-id="s1"]');
  await page.waitForSelector('#chat-screen:not([hidden])', { timeout: 5000 });
  await page.evaluate(() => fetch('/mock/offline', { method: 'POST', body: JSON.stringify({ ms: 2000 }) }));
  await page.waitForSelector('#conn-inline-chat.show', { timeout: 5000 });
  check(await page.$eval('#conn-inline-chat', (el) => !!el.closest('.chat-heading')), '聊天页指示器在会话标题旁');
  await shot('19-reconnecting-chat');
  await page.waitForFunction(() => !document.getElementById('conn-inline-chat').classList.contains('show'), { timeout: 15000 });
  check(true, '聊天页断线也自动连回');
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });

  // 通知点进来的深链：/?session=s2 → 直接进入 s2；session 参数消费掉，?k= 留着。
  await page.goto('http://127.0.0.1:8931/?session=s2#k=mock', { waitUntil: 'networkidle2', timeout: 15000 }).catch(() => {});
  await page.waitForFunction(() => document.getElementById('chat-title').textContent === 'mcp-4132-2', { timeout: 8000 });
  check(await page.evaluate(() => location.search === '?k=mock'), '深链参数消费后只剩 ?k=', await page.evaluate(() => location.href));
  await shot('17-deeplink');

  // 通知点击的另一条路：SW 发 open-session 给页面。页面启动已经问过一次 pending-open?（SW 手里没有 → 不回）；
  // 这里再问一次确认安静，然后用合成的 message 事件走一遍页面侧接线：进 s3、重复送达不重进、ack 不报错。
  const pendingRoundTrip = await page.evaluate(() => new Promise((resolve) => {
    const got = [];
    const onMsg = (ev) => got.push(ev.data && ev.data.type);
    navigator.serviceWorker.addEventListener('message', onMsg);
    navigator.serviceWorker.ready.then((reg) => reg.active.postMessage({ type: 'pending-open?' }));
    setTimeout(() => { navigator.serviceWorker.removeEventListener('message', onMsg); resolve(got); }, 600);
  }));
  check(pendingRoundTrip.length === 0, '没有待打开的会话时 pending-open? 不回消息', pendingRoundTrip);
  check((await text('#chat-title')) === 'mcp-4132-2', '问过之后仍停在深链会话');
  const swOpen = (sessionId) => page.evaluate((sid) => {
    navigator.serviceWorker.dispatchEvent(new MessageEvent('message', { data: { type: 'open-session', sessionId: sid } }));
  }, sessionId);
  // 进会话必发一次 POST /api/view：用它数「进了几次」。
  let viewPosts = 0;
  const countView = (req) => { if (req.method() === 'POST' && req.url().includes('/api/view')) viewPosts += 1; };
  const swErrors = [];
  const onPageError = (e) => swErrors.push(String(e));
  page.on('request', countView);
  page.on('pageerror', onPageError);
  await swOpen('s3');
  await page.waitForFunction(() => document.getElementById('chat-title').textContent === '手机端分组', { timeout: 5000 });
  await new Promise((r) => setTimeout(r, 300));
  const afterFirst = viewPosts;
  check(afterFirst >= 1, 'SW 的 open-session 让页面切到那个会话（并上报 /api/view）', afterFirst);
  await swOpen('s3');
  await new Promise((r) => setTimeout(r, 400));
  page.off('request', countView);
  page.off('pageerror', onPageError);
  check(viewPosts === afterFirst && (await text('#chat-title')) === '手机端分组', '同一会话重复送达不重进（没有再发 /api/view）', { afterFirst, viewPosts });
  check(swErrors.length === 0, 'open-session 处理与回 ack 没有页面错误', swErrors);

  // ---- 连接状态（网络层断流）：正常无状态点；流被掐断 600ms 后左上角亮「正在重连…」，浏览器自己重连后收起 ----
  // 与上面的 503 场景互补：这里服务端只是断流，EventSource 处于 CONNECTING 自己重试，页面不该叠着再连。
  check((await page.$('#conn-dot')) === null && (await page.$('.bell-dot')) === null, '顶栏不再有状态绿点');
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  check(!(await page.$eval('#conn-inline', (el) => el.classList.contains('show'))), '连着时没有重连指示');
  await page.evaluate(() => fetch('/mock/drop', { method: 'POST', body: '{}' }));
  await page.waitForFunction(() => document.getElementById('conn-inline').classList.contains('show'), { timeout: 4000 });
  check((await text('#conn-inline .conn-text')) === '正在重连…', '断流后指示文案', await text('#conn-inline .conn-text'));
  check(await page.$eval('#app', (el) => el.classList.contains('is-offline')), '断流期间内容压淡');
  await shot('20-reconnecting-drop');
  await page.waitForFunction(() => !document.getElementById('conn-inline').classList.contains('show'), { timeout: 10000 });
  check(!(await page.$eval('#app', (el) => el.classList.contains('is-offline'))), '浏览器自动重连后恢复');

  // ---- 快捷指令：打开才拉、pending 不是空文案、发送不带图、填入、编辑、删除确认、409 换列表 ----
  const quickState = () => page.evaluate(() => fetch('/mock/quick').then((r) => r.json()));
  const postQuick = (body) => page.evaluate((body) => fetch('/mock/quick', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  }), body);
  await postQuick({
    pending: true,
    clearLog: true,
    mode: 'ok',
    updatedAt: 10,
    commands: [{ id: 'c_1', text: '审查这段代码' }],
  });
  check((await quickState()).log.length === 0, '没打开抽屉之前不去拉快捷指令', (await quickState()).log);
  await tap('.session-item[data-session-id="s1"]');
  await page.waitForSelector('#chat-screen:not([hidden]) #cmd-btn', { timeout: 5000 });
  check((await quickState()).log.length === 0, '进了会话仍不拉快捷指令', (await quickState()).log);
  await tap('#cmd-btn');
  await page.waitForFunction(() => {
    const el = document.querySelector('#cmd-body .cmd-pending');
    return el && el.textContent.includes('正在读取');
  }, { timeout: 5000 });
  const pendingCopy = await text('#cmd-body');
  check(pendingCopy.includes('正在读取') && !pendingCopy.includes('还没有快捷指令'), 'pending 时不是空文案', pendingCopy);
  const openedLog = (await quickState()).log;
  check(openedLog.length === 1 && openedLog[0].method === 'GET', '打开抽屉才去拉列表', openedLog);
  await postQuick({ pending: false, rev: 'bump' });
  await page.waitForFunction(() => {
    const el = document.querySelector('#cmd-body .cmd-send');
    return el && el.textContent.includes('审查这段代码');
  }, { timeout: 5000 });
  check((await quickState()).log.filter((item) => item.method === 'GET').length >= 2, 'rev 变了会再拉一次');
  await page.$eval('#input', (el) => { el.value = '草稿'; });
  await tap('#cmd-body [data-act="fill"]');
  check(await page.$eval('#input', (el) => el.value) === '草稿\n审查这段代码', '填入只改输入框', await page.$eval('#input', (el) => el.value));
  const replyWait = page.waitForRequest((req) => req.method() === 'POST' && req.url().includes('/api/reply'), { timeout: 5000 });
  await tap('#cmd-body .cmd-send');
  const replyBody = JSON.parse((await replyWait).postData() || '{}');
  check(replyBody.text === '审查这段代码' && Array.isArray(replyBody.images) && replyBody.images.length === 0,
    '点正文调用 sendText 且不带图片', replyBody);
  await tap('#cmd-btn');
  await page.waitForSelector('#cmd-body [data-act="edit"]', { timeout: 5000 });
  await tap('#cmd-body [data-act="edit"]');
  await page.waitForSelector('#cmd-editor:not([hidden]) #cmd-text', { timeout: 3000 });
  check(await page.$eval('#cmd-sheet', (el) => !el.hidden), '编辑时抽屉还在，没有误触发送');
  await page.$eval('#cmd-text', (el) => { el.value = '改过的指令'; });
  await tap('#cmd-save');
  await page.waitForFunction(() => {
    const el = document.querySelector('#cmd-body .cmd-send');
    return el && el.textContent.includes('改过的指令');
  }, { timeout: 5000 });
  const edited = (await quickState()).log.filter((item) => item.method === 'POST').pop();
  check(edited && edited.baseUpdatedAt === 10 && edited.commands.some((item) => item.text === '改过的指令'),
    '改文字走 POST 并带上 baseUpdatedAt', edited);
  await tap('#cmd-add');
  await page.waitForSelector('#cmd-editor:not([hidden]) #cmd-text', { timeout: 3000 });
  await page.$eval('#cmd-text', (el) => { el.value = '新指令'; });
  await tap('#cmd-save');
  await page.waitForFunction(() => document.getElementById('cmd-body').textContent.includes('新指令'), { timeout: 5000 });
  const added = (await quickState()).log.filter((item) => item.method === 'POST').pop();
  check(added && typeof added.baseUpdatedAt === 'number' && added.commands[0].text === '新指令',
    '新增走 POST 并带上 baseUpdatedAt', added);
  const postsBeforeCancel = (await quickState()).log.filter((item) => item.method === 'POST').length;
  await tap('#cmd-body [data-act="del"]');
  await page.waitForSelector('#cmd-body [data-act="confirm-del"]', { timeout: 3000 });
  await tap('#cmd-body [data-act="cancel-del"]');
  check((await quickState()).log.filter((item) => item.method === 'POST').length === postsBeforeCancel, '取消删除不提交');
  await tap('#cmd-body [data-act="del"]');
  await page.waitForSelector('#cmd-body [data-act="confirm-del"]', { timeout: 3000 });
  await tap('#cmd-body [data-act="confirm-del"]');
  await page.waitForFunction(() => !document.getElementById('cmd-body').textContent.includes('新指令'), { timeout: 5000 });
  check((await quickState()).log.filter((item) => item.method === 'POST').length === postsBeforeCancel + 1, '确认后才删除');
  await postQuick({
    mode: 'conflict',
    updatedAt: 99,
    commands: [{ id: 'c_server', text: '账号上的新列表' }],
  });
  await tap('#cmd-body [data-act="edit"]');
  await page.waitForSelector('#cmd-editor:not([hidden]) #cmd-text', { timeout: 3000 });
  await page.$eval('#cmd-text', (el) => { el.value = '这次不该留下'; });
  await tap('#cmd-save');
  await page.waitForFunction(() => document.getElementById('cmd-body').textContent.includes('账号上的新列表'), { timeout: 5000 });
  const afterConflict = await text('#cmd-body');
  check(afterConflict.includes('账号上的新列表') && !afterConflict.includes('这次不该留下'),
    '409 时编辑被丢掉并换成返回的列表', afterConflict);
  check((await text('.linger-notice-message') || '').includes('指令已更新'), '409 自动弹框提示再改', await text('.linger-notice-message'));
  await tap('#cmd-close');
  await tap('#back-btn');
  await page.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });

  // ---- 会话页边缘右滑返回 + History 接管 ----
  // 要真触摸事件；主页面是 hasTouch:false（改它会整页重载丢状态），另开一页专门做手势。
  const tp = await browser.newPage();
  await tp.setViewport({ width: 390, height: 844, deviceScaleFactor: 2, isMobile: true, hasTouch: true });
  tp.on('console', (msg) => {
    if (msg.type() === 'error' || msg.type() === 'warning') problems.push('touch-page ' + msg.type() + ': ' + msg.text());
  });
  tp.on('pageerror', (err) => problems.push('pageerror: touch-page ' + err.message));
  const tapOn = (sel) => tp.$eval(sel, (el) => el.click());
  const swipeState = () => tp.evaluate(() => ({
    chatHidden: document.getElementById('chat-screen').hidden,
    listHidden: document.getElementById('list-screen').hidden,
    chatClass: document.getElementById('chat-screen').className,
    listClass: document.getElementById('list-screen').className,
    chatTransform: document.getElementById('chat-screen').style.transform,
    swipeP: document.getElementById('list-screen').style.getPropertyValue('--swipe-p'),
    historyView: (history.state && history.state.view) || null,
    url: location.href,
  }));
  const settled = (s) => s.chatClass === 'screen' && s.listClass === 'screen' && s.chatTransform === '' && s.swipeP === '';
  const enterS1 = async () => {
    await tapOn('.session-item[data-session-id="s1"]');
    await tp.waitForSelector('#chat-screen:not([hidden])', { timeout: 5000 });
  };
  await tp.goto('http://127.0.0.1:8931/#k=mock', { waitUntil: 'networkidle2', timeout: 15000 }).catch(() => {});
  await tp.waitForSelector('.session-item', { timeout: 8000 });
  await enterS1();
  let st = await swipeState();
  check(st.historyView === 's1' && st.url === 'http://127.0.0.1:8931/?k=mock', '进会话压一条历史（state.view），地址栏不变', st);

  // 长拖：半途聊天页应叠在列表上跟手；松手 138px > 390 × 30%，回列表并退掉那条历史。
  await tp.touchscreen.touchStart(12, 500);
  await tp.touchscreen.touchMove(60, 502);
  await tp.touchscreen.touchMove(150, 504);
  await sleep(80);
  st = await swipeState();
  check(st.chatClass.includes('swiping') && st.chatTransform === 'translateX(138px)' && !st.listHidden && st.listClass.includes('under-swipe'),
    '拖动中：聊天页跟手位移 138px、列表露出并压暗', st);
  await sleep(300);
  // 目视：半途左列表、右聊天，中间不应再有一条可辨认的灰带（列表不再左移 20% 视差）。
  await tp.screenshot({ path: path.join(OUT, '21-swipe-back.png') });
  console.log('shot', '21-swipe-back');
  await tp.touchscreen.touchEnd();
  await tp.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  await sleep(400);
  st = await swipeState();
  check(st.chatHidden && st.historyView === null && settled(st), '松手过 30%：回到列表、历史退掉、无残留类 / 内联样式', st);

  // 短拖回弹：70 − 12 = 58px < 117px，留在会话里。两次 move 之间隔 120ms——合成事件挨着发会算成
  // 每毫秒几像素的甩动，触发「甩得够快也返回」；慢慢拖 30px/120ms = 0.25px/ms 才是这里要测的回弹。
  await enterS1();
  await tp.touchscreen.touchStart(12, 500);
  await sleep(60);
  await tp.touchscreen.touchMove(40, 502);
  await sleep(120);
  await tp.touchscreen.touchMove(70, 503);
  await sleep(120);
  await tp.touchscreen.touchEnd();
  await sleep(400);
  st = await swipeState();
  check(!st.chatHidden && st.listHidden && st.historyView === 's1' && settled(st), '短拖松手回弹，仍在会话里', st);

  // 边缘竖拖 / 非边缘横拖都不该进入手势：用 MutationObserver 记过程里 class 有没有动过。
  await tp.evaluate(() => {
    window.__swipeClasses = [];
    const el = document.getElementById('chat-screen');
    new MutationObserver(() => window.__swipeClasses.push(el.className))
      .observe(el, { attributes: true, attributeFilter: ['class'] });
  });
  await tp.touchscreen.touchStart(12, 500);
  await tp.touchscreen.touchMove(14, 440);
  await tp.touchscreen.touchMove(15, 380);
  await tp.touchscreen.touchEnd();
  await sleep(300);
  st = await swipeState();
  check(!st.chatHidden && (await tp.evaluate(() => window.__swipeClasses.length)) === 0, '边缘竖拖不触发返回', st);
  await tp.touchscreen.touchStart(200, 500);
  await tp.touchscreen.touchMove(300, 500);
  await tp.touchscreen.touchEnd();
  await sleep(300);
  st = await swipeState();
  check(!st.chatHidden && (await tp.evaluate(() => window.__swipeClasses.length)) === 0, '非边缘横拖不触发返回', st);

  // History 路径：Android 系统返回 / Safari 边缘返回到页面就是 history.back()；前进键回会话。
  await tp.evaluate(() => history.back());
  await tp.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  st = await swipeState();
  check(st.chatHidden && st.historyView === null, 'history.back() 回到列表（系统返回 / Safari 边缘返回路径）', st);
  await tp.evaluate(() => history.forward());
  await tp.waitForSelector('#chat-screen:not([hidden])', { timeout: 5000 });
  st = await swipeState();
  check(!st.chatHidden && st.historyView === 's1' && (await tp.$eval('#chat-title', (el) => el.textContent)) !== '', 'history.forward() 回到会话', st);
  // 返回键：画面立刻切；列表页上再点一次不能再退一级把页面退出去。
  await tapOn('#back-btn');
  await tp.waitForSelector('#list-screen:not([hidden])', { timeout: 5000 });
  await tapOn('#back-btn');
  await sleep(400);
  st = await swipeState();
  check(st.chatHidden && !st.listHidden && st.url === 'http://127.0.0.1:8931/?k=mock', '列表页重复点返回不会退出页面', st);

  // ---- 列表条目左滑删除（主页面：鼠标拖动 → Pointer Events；触摸页：手指同一套）----
  // 两页同一个浏览器配置：① 后台标签页的帧被节流，CDP 鼠标事件等不到回执会挂死——给谁发事件先把谁
  // 提到前台；② 两页共用 localStorage 里的 client id，mock 按 client 记 SSE，后连的 tp 顶掉了主页面的
  // 推帧——主页面只能验自己动作后的乐观更新，「别处删掉」这类靠推帧的断言放到 tp 上做。
  await page.bringToFront();
  const rowBox = (p, id) => p.$eval('.swipe-wrap[data-session-id="' + id + '"]', (el) => {
    el.scrollIntoView({ block: 'center', behavior: 'instant' });
    const r = el.getBoundingClientRect();
    return { x: r.left + r.width * 0.7, y: r.top + r.height / 2 };
  });
  const rowOpen = (p, id) => p.$eval('.swipe-wrap[data-session-id="' + id + '"]', (el) => el.classList.contains('open')).catch(() => null);
  const rowTouch = await page.createCDPSession();
  const swipeRow = async (id, dx) => {
    const b = await rowBox(page, id);
    await rowTouch.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [b] });
    for (const fraction of [.25, .5, .75, 1]) {
      await rowTouch.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: b.x + dx * fraction, y: b.y + 3 * fraction }] });
      await sleep(18);
    }
    await rowTouch.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await sleep(310);
  };
  await swipeRow('s2', -130);
  check(await rowOpen(page, 's2') === true, '左滑后该行露出「删除」（.open）');
  check(await page.$eval('#list-screen', (el) => !el.hidden), '滑动不会误触进入会话');
  const revealed = await page.$eval('.swipe-wrap[data-session-id="s2"]', (el) => {
    const item = el.querySelector('.session-item').getBoundingClientRect();
    const stop = el.querySelector('.swipe-stop').getBoundingClientRect();
    const del = el.querySelector('.swipe-delete').getBoundingClientRect();
    return {
      stopW: stop.width, delW: del.width,
      itemRight: item.right, stopLeft: stop.left, delLeft: del.left,
      stopText: el.querySelector('.swipe-stop').textContent,
      delText: el.querySelector('.swipe-delete').textContent,
    };
  });
  check(revealed.stopW === 80 && revealed.delW === 80 && revealed.stopText === '中断' && revealed.delText === '删除'
    && revealed.itemRight <= revealed.stopLeft + 1 && revealed.stopLeft + 80 <= revealed.delLeft + 1,
    '条目左移 160px，中断与删除并排露出', revealed);
  await shot('22-swipe-open');
  await tap('.session-item[data-session-id="s2"]');
  await sleep(250);
  check(await rowOpen(page, 's2') === false && await page.$eval('#list-screen', (el) => !el.hidden), '开着时点条目只收起，不进会话');
  await swipeRow('s2', -25);
  check(await rowOpen(page, 's2') === false, '没滑过一半（25px）→ 回弹');
  await swipeRow('s2', -130);
  await swipeRow('s3', -130);
  check(await rowOpen(page, 's2') === false && await rowOpen(page, 's3') === true, '同时只开一行：滑开 s3 时 s2 收起');
  check((await page.$eval('.swipe-wrap[data-session-id="s3"] .swipe-stop', (el) => el.textContent)) === '中断', '回复中行左滑可见中断');
  await tap('.session-item[data-session-id="s3"]');
  await sleep(250);
  await swipeRow('s2', -130);
  await tap('.swipe-wrap[data-session-id="s2"] .swipe-delete');
  await page.waitForFunction(() => !document.querySelector('.session-item[data-session-id="s2"]'), { timeout: 5000 });
  check(true, '点「删除」后 s2 从列表消失');
  check((await text('.linger-feedback-sr') || '').includes('已删除「mcp-4132-2」'), '单删无障碍反馈带标题', await text('.linger-feedback-sr'));
  const deletedMock = await page.evaluate(() => fetch('/mock/deleted').then((r) => r.json()));
  check(deletedMock.includes('s2'), '删除请求到达后端（mock）', deletedMock);
  await shot('23-swipe-deleted');

  // 触摸页：手指左滑同样开行；竖向拖动交给滚动、不开行。
  await tp.bringToFront();
  await tp.waitForSelector('.session-item[data-session-id="s3"]', { timeout: 5000 });
  const tb = await rowBox(tp, 's3');
  await tp.touchscreen.touchStart(tb.x, tb.y);
  await tp.touchscreen.touchMove(tb.x - 50, tb.y + 1);
  await tp.touchscreen.touchMove(tb.x - 120, tb.y + 2);
  await tp.touchscreen.touchEnd();
  await sleep(300);
  check(await rowOpen(tp, 's3') === true, '触摸左滑同样露出「删除」');
  await tp.$eval('.session-item[data-session-id="s3"]', (el) => el.click());
  await sleep(250);
  check(await rowOpen(tp, 's3') === false, '触摸页点条目收起');
  const tb1 = await rowBox(tp, 's1');
  await tp.touchscreen.touchStart(tb1.x, tb1.y);
  await tp.touchscreen.touchMove(tb1.x - 3, tb1.y + 40);
  await tp.touchscreen.touchMove(tb1.x - 6, tb1.y + 90);
  await tp.touchscreen.touchEnd();
  await sleep(300);
  check(await rowOpen(tp, 's1') === false && !(await tp.$eval('#list-screen', (el) => el.hidden)), '竖向拖动不开行、不进会话（交给滚动）');

  // 红按钮平时不画：快速竖向滚动时行的合成层与滚动层错帧，底下若一直画着红就会闪出来。
  const delVisibility = (id) => tp.$eval('.swipe-wrap[data-session-id="' + id + '"] .swipe-delete', (el) => getComputedStyle(el).visibility);
  check(await delVisibility('s1') === 'hidden', '没滑开的行「删除」不可见（visibility: hidden）', await delVisibility('s1'));
  const tb3 = await rowBox(tp, 's3');
  await tp.touchscreen.touchStart(tb3.x, tb3.y);
  await tp.touchscreen.touchMove(tb3.x - 50, tb3.y + 1);
  await tp.touchscreen.touchMove(tb3.x - 120, tb3.y + 2);
  await tp.touchscreen.touchEnd();
  await sleep(300);
  check(await rowOpen(tp, 's3') === true && await delVisibility('s3') === 'visible', '滑开的行「删除」可见', await delVisibility('s3'));
  // 收起：条目按 0.22s 滑回，按钮要等它滑回后再隐藏（同步读到的还是 visible，400ms 后 hidden）。
  const justClosed = await tp.$eval('.swipe-wrap[data-session-id="s3"] .swipe-delete', (el) => {
    el.closest('.swipe-wrap').querySelector('.session-item').click();
    return getComputedStyle(el).visibility;
  });
  await sleep(400);
  check(justClosed === 'visible' && await rowOpen(tp, 's3') === false && await delVisibility('s3') === 'hidden',
    '收起时红按钮等条目滑回后再隐藏', { justClosed, after: await delVisibility('s3') });

  // 起手方向只判一次并锁死：先竖后横（拇指弧线）不接管。用页内合成的 PointerEvent 直接打 JS 逻辑，
  // 不经浏览器手势识别——否则浏览器一旦判成滚动就 pointercancel，老代码也「碰巧」通过。
  // 每个 pointermove 之后同步记一次 class + 内联 transform（事件处理是同步的，记下来的就是那一步之后的状态）。
  const synthSwipe = (id, moves) => tp.$eval('.swipe-wrap[data-session-id="' + id + '"]', async (el, moves) => {
    const r = el.getBoundingClientRect();
    const x0 = r.left + r.width * 0.7, y0 = r.top + r.height / 2;
    const fire = (type, dx, dy) => el.dispatchEvent(new PointerEvent(type, {
      bubbles: true, pointerId: 7, pointerType: 'mouse', isPrimary: true, button: 0,
      clientX: x0 + dx, clientY: y0 + dy,
    }));
    const trace = [];
    fire('pointerdown', 0, 0);
    for (const [dx, dy] of moves) {
      fire('pointermove', dx, dy);
      await new Promise(requestAnimationFrame);
      trace.push(el.className + ' | ' + el.firstElementChild.style.transform);
    }
    const last = moves[moves.length - 1];
    fire('pointerup', last[0], last[1]);
    return { trace, transform: el.firstElementChild.style.transform, open: el.classList.contains('open') };
  }, moves);
  let syn = await synthSwipe('s1', [[-5, 12], [-45, 20], [-90, 24]]);
  check(!syn.trace.some((t) => t.includes('dragging') || t.includes('translateX')) && syn.transform === '' && !syn.open,
    '先竖后横：起手判成滚动后本次触摸不再接管', syn);
  syn = await synthSwipe('s1', [[-12, 2], [-100, 3]]);
  check(syn.trace.some((t) => t.includes('dragging') && /translate(?:X|3d)\(/.test(t)) && syn.open, '同一套合成事件横向起手仍能滑开（对照）', syn);
  await tp.$eval('.session-item[data-session-id="s1"]', (el) => el.click());
  await sleep(300);
  check(await rowOpen(tp, 's1') === false, '对照行已收起');

  // ---- 多选删除 ----
  await page.bringToFront();
  const selState = () => page.evaluate(() => ({
    selecting: document.getElementById('list-screen').classList.contains('is-selecting'),
    topbarHidden: document.getElementById('list-topbar').hidden,
    barHidden: document.getElementById('select-bar').hidden,
    actionsHidden: document.getElementById('select-actions').hidden,
    checks: document.querySelectorAll('.session-check').length,
    items: document.querySelectorAll('.session-item').length,
    count: document.getElementById('select-count').textContent,
    allLabel: document.getElementById('select-all').textContent,
    delText: document.getElementById('select-delete').textContent,
    delDisabled: document.getElementById('select-delete').disabled,
    delConfirm: document.getElementById('select-delete').classList.contains('confirm'),
    stopText: document.getElementById('select-stop') && document.getElementById('select-stop').textContent,
    stopDisabled: document.getElementById('select-stop') && document.getElementById('select-stop').disabled,
    stopHidden: !document.getElementById('select-stop') || document.getElementById('select-actions').hidden,
    selectBtnHidden: document.getElementById('select-btn').hidden,
    listHidden: document.getElementById('list-screen').hidden,
  }));
  check(!(await page.$eval('#select-btn', (el) => el.hidden)), '列表非空时有「选择」入口');
  await tap('#list-tools-trigger');
  await tap('#select-btn');
  await sleep(150);
  let ss = await selState();
  check(ss.selecting && ss.topbarHidden && !ss.barHidden && !ss.actionsHidden && ss.selectBtnHidden, '进入选择模式：顶栏换成选择栏、底部出删除栏', ss);
  await tap('#list-tools-trigger');
  check(await page.$$eval('#list-tools:not([hidden])[open] .list-tools-menu button', (buttons) =>
    buttons.filter((button) => !button.closest('[hidden]')).map((button) => button.id).join(',') === 'groups-toggle'),
    '选择模式的列表菜单保留分组操作');
  await tap('#list-tools-trigger');
  check(!ss.stopHidden && ss.stopDisabled && ss.stopText === '停止', '选择态可见停止、未勾选不可用', ss);
  check(ss.checks === ss.items && ss.items > 0, '每条会话前有勾选圈', ss);
  check(ss.count === '已选 0' && ss.delDisabled, '未勾选时删除不可用', ss);
  await swipeRow('s1', -130);
  check(await rowOpen(page, 's1') === false && (await selState()).count === '已选 0', '选择模式下不响应左滑，拖完那下也不算点选');
  await tap('.session-item[data-session-id="s4"]');
  await tap('.session-item[data-session-id="cmp-new-1"]');
  ss = await selState();
  check(ss.count === '已选 2' && !ss.delDisabled && ss.delText === '删除 (2)' && !ss.listHidden, '勾选两条：计数 2、删除可用、没进会话', ss);
  check(!ss.stopDisabled && ss.stopText === '停止 (2)', '勾选后停止可用', ss);
  check((await page.$$eval('.session-item.selected', (els) => els.map((el) => el.dataset.sessionId).sort().join(','))) === 'cmp-new-1,s4', '选中态落在对应条目上');
  await shot('24-select-mode');
  await tap('#select-all');
  ss = await selState();
  const visibleCount = (await visibleSessionIds()).length;
  check(ss.count === '已选 ' + visibleCount && ss.allLabel === '取消全选', '全选 → 全部勾上、按钮变「取消全选」', ss);
  await tap('#select-all');
  ss = await selState();
  check(ss.count === '已选 0' && ss.allLabel === '全选' && ss.delDisabled, '取消全选 → 归零', ss);
  check((await page.$$('.group-check')).length >= 1, '选择模式下项目组头有整组勾选');
  const groupPick = await page.evaluate(() => {
    const headOf = (key) => document.querySelector('.group-head[data-group-key="' + CSS.escape(key) + '"]');
    const rowsOf = (head) => {
      const ids = [];
      for (let el = head.nextElementSibling; el && !el.classList.contains('group-head'); el = el.nextElementSibling) {
        const item = el.matches('.session-item') ? el : el.querySelector('.session-item');
        if (item && item.dataset.sessionId) ids.push(item.dataset.sessionId);
      }
      return ids;
    };
    const heads = [...document.querySelectorAll('.group-head')].filter((el) => el.querySelector('.group-check'));
    if (!heads.length) return { missing: true };
    let head = heads.find((el) => !el.classList.contains('collapsed')) || heads[0];
    const wasCollapsed = head.classList.contains('collapsed');
    if (wasCollapsed) head.querySelector('.group-name').click();
    head = headOf(head.dataset.groupKey);
    const key = head.dataset.groupKey;
    const ids = rowsOf(head);
    head.querySelector('.group-name').click();
    head = headOf(key);
    const hidden = rowsOf(head).length === 0 && head.classList.contains('collapsed');
    head.querySelector('.group-check').click();
    head = headOf(key);
    const countWhileHidden = document.getElementById('select-count').textContent;
    const stayedCollapsed = head.classList.contains('collapsed');
    const label = head.querySelector('.group-check').getAttribute('aria-label');
    const checkOn = head.querySelector('.group-check').classList.contains('is-on');
    head.querySelector('.group-name').click();
    head = headOf(key);
    const selected = [...document.querySelectorAll('.session-item.selected')].map((el) => el.dataset.sessionId);
    head.querySelector('.group-check').click();
    if (wasCollapsed) headOf(key).querySelector('.group-name').click();
    return {
      key,
      ids,
      hidden,
      stayedCollapsed,
      countWhileHidden,
      checkOn,
      label,
      selected,
      cleared: document.getElementById('select-count').textContent,
      checkOff: !headOf(key).querySelector('.group-check').classList.contains('is-on'),
    };
  });
  check(!groupPick.missing && groupPick.ids.length > 0 && groupPick.hidden && groupPick.stayedCollapsed
    && groupPick.checkOn && groupPick.countWhileHidden === '已选 ' + groupPick.ids.length
    && groupPick.selected.length === groupPick.ids.length
    && groupPick.ids.every((id) => groupPick.selected.includes(id))
    && groupPick.label && groupPick.label.startsWith('取消选择「')
    && groupPick.cleared === '已选 0' && groupPick.checkOff,
    '折着点组头也勾上这一组的全部会话，再点取消', groupPick);
  await tap('.session-item[data-session-id="s4"]');
  await tap('.session-item[data-session-id="cmp-new-1"]');
  await tap('#select-delete');
  ss = await selState();
  check(ss.delConfirm && ss.delText === '确认删除 2 个？', '第一下进入确认态', ss);
  check((await visibleSessionIds()).includes('s4'), '确认态下什么都还没删');
  await tap('#select-delete');
  await page.waitForFunction(() => !document.querySelector('.session-item[data-session-id="s4"]')
    && !document.querySelector('.session-item[data-session-id="cmp-new-1"]'), { timeout: 5000 });
  ss = await selState();
  check(!ss.selecting && ss.barHidden && ss.actionsHidden && !ss.topbarHidden && !ss.selectBtnHidden, '删完自动退出选择模式', ss);
  check((await text('.linger-feedback-sr') || '').includes('已删除 2 个会话'), '批量无障碍反馈报个数', await text('.linger-feedback-sr'));
  const deletedAll = await page.evaluate(() => fetch('/mock/deleted').then((r) => r.json()));
  check(deletedAll.includes('s4') && deletedAll.includes('cmp-new-1') && deletedAll.includes('s2'), '三条都到了后端（mock）', deletedAll);
  await shot('25-batch-deleted');
  // 桌面（别处）删掉已勾选的会话 → 下一帧从选择集剔除；「取消」退出。靠推帧，所以在 tp（活着的 SSE）上做。
  await tp.bringToFront();
  await tp.waitForSelector('.session-item[data-session-id="s3"]', { timeout: 5000 });
  const tpSel = () => tp.evaluate(() => ({
    selecting: document.getElementById('list-screen').classList.contains('is-selecting'),
    topbarHidden: document.getElementById('list-topbar').hidden,
    barHidden: document.getElementById('select-bar').hidden,
    count: document.getElementById('select-count').textContent,
  }));
  await tapOn('#select-btn');
  await tapOn('.session-item[data-session-id="s3"]');
  check((await tpSel()).count === '已选 1', '触摸页进选择模式勾一条', await tpSel());
  await tp.evaluate(() => fetch('/api/sessions/delete?k=mock&client=x', { method: 'POST', body: JSON.stringify({ sessionIds: ['s3'] }) }));
  await tp.waitForFunction(() => !document.querySelector('.session-item[data-session-id="s3"]'), { timeout: 5000 });
  let ts = await tpSel();
  check(ts.selecting && ts.count === '已选 0', '别处删掉已勾选的会话 → 从选择集剔除', ts);
  await tapOn('#select-cancel');
  ts = await tpSel();
  check(!ts.selecting && !ts.topbarHidden && ts.barHidden, '「取消」退出选择模式', ts);

  // ---- 展开最后一组时把它滚进视野（用户报的场景：组头贴在屏幕最下方，展开后新行全在折线以下）----
  // 塞一批会话让列表长过一屏：alpha 14 条排最前，「尾组」3 条恒最后。靠推帧，所以在 tp 上做。
  await tp.evaluate(() => fetch('/mock/bulk', { method: 'POST', body: JSON.stringify({tailWorkspace:'C:/projects/tail'}) }));
  await tp.waitForSelector('.session-item[data-session-id="bulk-u2"]', { timeout: 5000 });
  // 某一组相对列表容器的几何：组头 top、整组末元素 bottom（都以容器边为 0），以及 scrollTop。
  const groupGeom = (key) => tp.evaluate((key) => {
    const list = document.getElementById('session-list');
    const box = list.getBoundingClientRect();
    const head = [...list.querySelectorAll('.group-head')].find((el) => el.dataset.groupKey === key);
    let last = head;
    for (let el = head.nextElementSibling; el && !el.classList.contains('group-head'); el = el.nextElementSibling) last = el;
    return {
      scrollTop: Math.round(list.scrollTop), scrollable: list.scrollHeight > list.clientHeight + 1,
      headTop: Math.round(head.getBoundingClientRect().top - box.top),
      lastBottom: Math.round(last.getBoundingClientRect().bottom - box.bottom),
      rows: last === head ? 0 : undefined, collapsed: head.classList.contains('collapsed'),
    };
  }, key);
  const setScroll = (top) => tp.evaluate((top) => {
    const list = document.getElementById('session-list');
    list.scrollTop = top < 0 ? list.scrollHeight : top;
  }, top);
  // 铺垫：折叠尾组、滚到底——它的组头贴在容器底边。
  await tapOn('.group-head[data-group-key="c:/projects/tail"]');
  await setScroll(-1);
  const g0 = await groupGeom('c:/projects/tail');
  check(g0.scrollable && g0.collapsed && g0.rows === 0 && g0.headTop > 0 && g0.lastBottom <= 1,
    '铺垫：列表可滚、尾组已折叠并贴在底部', g0);
  // 展开 → 列表自己滚到整组可见（smooth 是异步的，等最终位置而不看过程）。
  await tapOn('.group-head[data-group-key="c:/projects/tail"]');
  await tp.waitForFunction(() => {
    const list = document.getElementById('session-list');
    const box = list.getBoundingClientRect();
    const head = [...list.querySelectorAll('.group-head')].find((el) => el.dataset.groupKey === 'c:/projects/tail');
    let last = head;
    for (let el = head.nextElementSibling; el && !el.classList.contains('group-head'); el = el.nextElementSibling) last = el;
    return last !== head && last.getBoundingClientRect().bottom <= box.bottom + 1 && head.getBoundingClientRect().top >= box.top - 1;
  }, { timeout: 4000 }).catch(() => {});
  const g1 = await groupGeom('c:/projects/tail');
  check(!g1.collapsed && g1.rows === undefined && g1.scrollTop > g0.scrollTop && g1.lastBottom <= 1 && g1.headTop >= -1,
    '展开最后一组后列表滚到整组可见、组头不被顶出去', { before: g0, after: g1 });
  await tp.screenshot({ path: path.join(OUT, '26-expand-last-group.png') });
  console.log('shot', '26-expand-last-group');
  // 反例 1：折叠不滚——把尾组再折起来，scrollTop 只会被内容变短夹住，不会主动滚。
  const beforeCollapse = (await groupGeom('c:/projects/tail')).scrollTop;
  await tapOn('.group-head[data-group-key="c:/projects/tail"]');
  await sleep(300);
  const afterCollapse = (await groupGeom('c:/projects/tail')).scrollTop;
  check(afterCollapse <= beforeCollapse, '折叠不会主动滚动', { beforeCollapse, afterCollapse });
  await tapOn('.group-head[data-group-key="c:/projects/tail"]');
  // 反例 2：组头已在顶部（alpha 排第一、14 行比一屏高）：展开时组头 top 为 0，min 取到 0，不滚。
  await setScroll(0);
  await tapOn('.group-head[data-group-key="c:/projects/alpha"]');
  await tapOn('.group-head[data-group-key="c:/projects/alpha"]');
  await sleep(500);
  const gTop = await groupGeom('c:/projects/alpha');
  check(!gTop.collapsed && gTop.scrollTop < 8 && gTop.headTop === 0 && gTop.lastBottom > 0,
    '组头已在顶部时展开不滚（整组比一屏高也只让组头到顶）', gTop);

  console.log('---- console problems ----');
  console.log(problems.length ? problems.join('\n') : '（无）');
  await browser.close();
  process.exit(problems.some((p) => p.startsWith('pageerror')) ? 1 : 0);
})().catch((e) => { console.error('SMOKE FAIL:', e); process.exit(1); });
