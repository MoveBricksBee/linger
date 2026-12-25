(function () {
  "use strict";

  const clients = [
    ["ChatGPT", "openai", "chatgpt"],
    ["Claude Code", "claude-color", "claude"],
    ["Grok CLI", "grok", "grok"],
    ["Kiro CLI", "kiro-color", "kiro"],
    ["Grok Build", "cursor", "cursor"],
    ["Antigravity", "antigravity-color", "antigravity"],
    ["Grok Bot", "grok", "grok-bot"],
  ];
  const svgNamespace = "http://www.w3.org/2000/svg";
  const paths = {
    check: "m5 12 4 4L19 6",
    chevron: "m6 9 6 6 6-6",
    close: "m6 6 12 12M18 6 6 18",
    computer: "M3 5h18v12H3zM8 21h8m-4-4v4",
    folder: "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z",
    next: "M4 12h15m-6-6 6 6-6 6",
    plus: "M12 5v14M5 12h14",
    refresh: "M20 4v7h-7m7 0a8 8 0 1 0-2.3 6.7",
    up: "M12 19V5m-5 5 5-5 5 5",
    down: "M12 5v14m-5-5 5 5 5-5",
    user: "M20 21v-2a4 4 0 0 0-4-4H8a4 4 0 0 0-4 4v2m12-13a4 4 0 1 1-8 0 4 4 0 0 1 8 0Z",
  };
  let surfaceId = 0;
  const connectionErrors = new Map([
    ["offline", "电脑已离线，请连接后刷新账号。"],
    ["Failed to fetch", "电脑连接不可用，请连接后刷新账号。"],
    ["Load failed", "电脑连接不可用，请连接后刷新账号。"],
  ]);

  function element(tag, text, className) {
    const node = document.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
  }

  function icon(name) {
    const svg = document.createElementNS(svgNamespace, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("class", "linger-account-icon");
    svg.setAttribute("aria-hidden", "true");
    const path = document.createElementNS(svgNamespace, "path");
    path.setAttribute("d", paths[name]);
    svg.append(path);
    return svg;
  }

  function spinnerIcon() {
    const svg = document.createElementNS(svgNamespace, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("class", "linger-account-spinner");
    svg.setAttribute("aria-hidden", "true");
    const track = document.createElementNS(svgNamespace, "circle");
    track.setAttribute("class", "linger-account-spinner-track");
    track.setAttribute("cx", "12");
    track.setAttribute("cy", "12");
    track.setAttribute("r", "8.5");
    const arc = document.createElementNS(svgNamespace, "circle");
    arc.setAttribute("class", "linger-account-spinner-arc");
    arc.setAttribute("cx", "12");
    arc.setAttribute("cy", "12");
    arc.setAttribute("r", "8.5");
    svg.append(track, arc);
    return svg;
  }

  function button(text, click, className, glyph) {
    const node = element("button", text, className);
    node.type = "button";
    if (glyph) node.prepend(icon(glyph));
    node.addEventListener("click", click);
    return node;
  }

  // Quota is an account-scoped observation, not a routing decision.
  const quotaMaxAge = 300000;
  const quotaFailureDelay = 60000;
  const quotaBusyDelay = 4000;
  function quotaWindows(q) {
    return Array.isArray(q?.windows) ? q.windows : [q?.primary, q?.secondary];
  }
  function quotaPoolKey(w) {
    return typeof w?.pool === "string" && w.pool ? w.pool : "__default__";
  }
  function quotaRestriction(q, entries) {
    const pools = new Map();
    const exhaustedPools = new Set();
    for (const [w] of entries) {
      const key = quotaPoolKey(w);
      let list = pools.get(key);
      if (!list) pools.set(key, list = []);
      list.push(w);
      if (w.remainingPercent === 0) exhaustedPools.add(key);
    }
    const anyExhausted = exhaustedPools.size > 0;
    const hasAvailablePool = Array.from(pools.entries()).some(([key, list]) =>
      !exhaustedPools.has(key) && list.some(w => Number.isFinite(w.remainingPercent) && w.remainingPercent > 0)
    );
    const full = Boolean(q.restricted) || (anyExhausted && !hasAvailablePool);
    const partial = !full && anyExhausted;
    return { full, partial, exhaustedPools };
  }
  function quotaIsStale(q, now = Date.now()) {
    return !Number.isFinite(q?.checkedAt) || now - q.checkedAt >= quotaMaxAge ||
      quotaWindows(q).some(w => Number.isFinite(w?.resetsAt) && w.resetsAt * 1000 <= now);
  }
  function quotaPanel(account, refresh, { observation, failed, busy, queued, revalidating, current = false } = {}) {
    const q = observation || account.quota || {};
    const now = Date.now();
    const panel = element("div", null, "linger-account-quota");
    const head = element("div", null, "linger-account-quota-head");
    const title = element("span", current ? "当前登录额度" : "额度", "linger-account-quota-title");
    const retry = button(current ? "刷新额度" : "刷新", refresh, "linger-account-quota-refresh", "refresh");
    if (current) retry.dataset.currentQuotaRefresh = "true";
    else retry.dataset.quotaAccountId = account.id;
    retry.setAttribute("aria-label", current ? "刷新当前登录额度" : "刷新额度 " + (account.label || account.id));
    retry.setAttribute("aria-busy", String(Boolean(busy)));
    retry.setAttribute("aria-disabled", String(Boolean(busy || queued)));
    retry.title = busy ? "正在读取额度" : queued ? "等待刷新额度" : "刷新额度";
    head.append(title, retry);
    panel.append(head);
    const fmt = time => new Date(time).toLocaleString(undefined, {
      month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit"
    });
    const observed = q.status === "observed";
    const stale = observed && (Boolean(failed || revalidating) || quotaIsStale(q, now));
    panel.dataset.stale = String(stale);
    if (busy) panel.dataset.refreshing = "true";
    if (failed) panel.dataset.failed = "true";
    const state = busy ? "读取中…" : queued ? "等待刷新…" : failed || q.status === "unavailable" ? "暂时无法核验，可重试" : "";
    if (state) head.insertBefore(element("span", state, "linger-account-quota-state"), retry);
    if (!observed) {
      if (!state) panel.append(element("span", "未读取额度", "linger-account-quota-note"));
      if (q.status === "unavailable" && typeof q.reason === "string") panel.append(element("span", q.reason, "linger-account-quota-note"));
      return panel;
    }
    const entries = quotaWindows(q).map((w, index) => [w, index === 0 ? "主要周期" : "次要周期"]).filter(([w]) => w);
    const restriction = quotaRestriction(q, entries);
    if (restriction.full || restriction.partial) {
      const text = restriction.full
        ? (stale ? "上次查询受限" : "额度受限")
        : (stale ? "上次部分受限" : "部分模型受限");
      const warning = element("span", text, "linger-account-quota-warning");
      if (restriction.partial) warning.dataset.tone = "partial";
      head.insertBefore(warning, retry);
    }
    if (Number.isFinite(q.checkedAt) && q.checkedAt > 0 && q.checkedAt < 8.64e15) {
      const updated = element("span", (stale ? "历史数据 · " : "") + fmt(q.checkedAt), "linger-account-quota-updated");
      head.insertBefore(updated, retry);
    }
    const grid = element("div", null, "linger-account-quota-windows");
    for (const [w, fallback] of entries) {
      const valid = Number.isFinite(w.remainingPercent) && w.remainingPercent >= 0 && w.remainingPercent <= 100;
      const label = typeof w.label === "string" && w.label ? w.label : w.durationSeconds === 18000 ? "5 小时" : w.durationSeconds === 604800 ? "周额度"
        : Number.isFinite(w.durationSeconds) && w.durationSeconds > 0
          ? (w.durationSeconds % 3600 === 0 ? w.durationSeconds / 3600 + " 小时" : Math.ceil(w.durationSeconds / 60) + " 分钟") : fallback;
      const cell = element("div", null, "linger-account-quota-window");
      const top = element("div", null, "linger-account-quota-value");
      top.append(element("span", label), element("strong", valid ? Number(w.remainingPercent.toFixed(1)) + "%" : "未知"));
      const bar = element("div", null, "linger-account-quota-track");
      if (valid) {
        bar.setAttribute("role", "meter");
        bar.setAttribute("aria-label", label + "额度余量");
        bar.setAttribute("aria-valuemin", "0");
        bar.setAttribute("aria-valuemax", "100");
        bar.setAttribute("aria-valuenow", String(w.remainingPercent));
      }
      const fill = element("span");
      fill.style.width = (valid ? w.remainingPercent : 0) + "%";
      bar.append(fill);
      const poolExhausted = restriction.full || restriction.exhaustedPools.has(quotaPoolKey(w));
      if (stale || (poolExhausted && w.remainingPercent !== 0)) cell.dataset.muted = "true";
      if (valid && w.remainingPercent === 0) cell.dataset.exhausted = "true";
      else if (valid && w.remainingPercent <= 20) cell.dataset.low = "true";
      const reset = Number.isFinite(w.resetsAt) && w.resetsAt > 0 ? w.resetsAt * 1000 : null;
      const timestamp = reset != null && reset < 8.64e15
        ? (reset <= now ? "待刷新" : fmt(reset) + " 重置") : "重置时间未知";
      cell.append(top, bar, element("span", timestamp, "linger-account-quota-note"));
      grid.append(cell);
    }
    if (entries.length) panel.append(grid);
    else panel.append(element("span", "暂无额度周期", "linger-account-quota-note"));
    if (typeof q.note === "string" && q.note) panel.append(element("span", q.note, "linger-account-quota-note"));
    return panel;
  }

  function clientIcon(icon, desktop) {
    if (desktop) {
      const source = "/assets/client-icons/" + icon + ".svg";
      if (["openai", "grok", "cursor"].includes(icon)) {
        const mark = element("span", null, "linger-client-icon is-mono");
        mark.style.setProperty("--accounts-client-mark", `url("${source}")`);
        mark.setAttribute("aria-hidden", "true");
        return mark;
      }
      const image = element("img", null, "linger-client-icon");
      image.src = source;
      image.alt = "";
      return image;
    }
    const svg = document.createElementNS(svgNamespace, "svg");
    svg.setAttribute("class", "linger-client-icon");
    svg.setAttribute("aria-hidden", "true");
    const use = document.createElementNS(svgNamespace, "use");
    use.setAttribute("href", "#client-icon-" + icon);
    svg.append(use);
    return svg;
  }

  function clientPicker(surface, desktop, prefix, select) {
    const picker = element("div", null, "linger-account-picker");
    const trigger = button(null, () => open ? closeMenu(true) : openMenu(selected), "linger-account-picker-trigger");
    const menu = element("div", null, "linger-account-picker-menu");
    const scrollArea = surface.closest(".account-sheet-body, .linger-ui-drawer__body") || surface;
    let open = false;
    let selected = 0;
    let listeners;

    trigger.id = prefix + "client";
    trigger.setAttribute("aria-haspopup", "menu");
    trigger.setAttribute("aria-controls", prefix + "clients");
    trigger.setAttribute("aria-expanded", "false");
    menu.id = prefix + "clients";
    menu.setAttribute("role", "menu");
    menu.setAttribute("aria-labelledby", trigger.id);
    menu.inert = true;

    const items = clients.map(([name, image, id], index) => {
      const item = button(null, () => {
        closeMenu(true);
        if (selected !== index) {
          selected = index;
          updateSelection();
          select(id);
        }
      }, "linger-account-picker-item");
      item.tabIndex = -1;
      item.setAttribute("role", "menuitemradio");
      item.append(clientIcon(image, desktop), element("span", name));
      const check = icon("check");
      check.classList.add("linger-account-picker-check");
      item.append(check);
      return item;
    });
    menu.append(...items);
    picker.append(trigger, menu);
    updateSelection();

    function updateSelection() {
      const [name, logo] = clients[selected];
      trigger.setAttribute("aria-label", "客户端：" + name);
      trigger.replaceChildren(clientIcon(logo, desktop), element("span", name), icon("chevron"));
      items.forEach((item, index) => {
        item.setAttribute("aria-checked", String(index === selected));
        item.querySelector(".linger-account-picker-check")?.toggleAttribute("hidden", index !== selected);
      });
    }

    function placeMenu() {
      const bounds = scrollArea.getBoundingClientRect();
      const anchor = trigger.getBoundingClientRect();
      const below = Math.min(window.innerHeight, bounds.bottom) - anchor.bottom - 12;
      const above = anchor.top - Math.max(0, bounds.top) - 12;
      const flip = below < menu.scrollHeight && above > below;
      picker.toggleAttribute("data-above", flip);
      menu.style.maxWidth = Math.max(anchor.width, Math.min(window.innerWidth, bounds.right) - anchor.left - 8) + "px";
      menu.style.maxHeight = Math.max(48, flip ? above : below) + "px";
    }

    function focusItem(index) {
      const item = items[index];
      item.focus({ preventScroll: true });
      const top = item.offsetTop;
      const bottom = top + item.offsetHeight;
      if (top < menu.scrollTop) menu.scrollTop = top;
      if (bottom > menu.scrollTop + menu.clientHeight) menu.scrollTop = bottom - menu.clientHeight;
    }

    function openMenu(index) {
      if (open) return;
      open = true;
      listeners = new AbortController();
      picker.setAttribute("data-open", "");
      trigger.setAttribute("aria-expanded", "true");
      menu.inert = false;
      placeMenu();
      focusItem(index);
      const { signal } = listeners;
      document.addEventListener("pointerdown", event => {
        if (!picker.contains(event.target)) closeMenu(false);
      }, { capture: true, signal });
      scrollArea.addEventListener("scroll", () => closeMenu(true), { passive: true, signal });
      window.addEventListener("resize", placeMenu, { signal });
    }

    function closeMenu(returnFocus) {
      if (!open) return;
      open = false;
      listeners.abort();
      trigger.setAttribute("aria-expanded", "false");
      if (returnFocus) trigger.focus({ preventScroll: true });
      menu.inert = true;
      picker.removeAttribute("data-open");
    }

    picker.addEventListener("focusout", event => {
      if (!picker.contains(event.relatedTarget)) closeMenu(false);
    });
    picker.addEventListener("keydown", event => {
      if (event.key === "Escape" && open) {
        event.preventDefault();
        event.stopPropagation();
        closeMenu(true);
      } else if (event.key === "Tab" && open) {
        closeMenu(true);
      } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        if (trigger.disabled) return;
        event.preventDefault();
        const down = event.key === "ArrowDown";
        if (!open) openMenu(down ? 0 : items.length - 1);
        else focusItem((items.indexOf(document.activeElement) + (down ? 1 : -1) + items.length) % items.length);
      } else if (open && (event.key === "Home" || event.key === "End")) {
        event.preventDefault();
        focusItem(event.key === "Home" ? 0 : items.length - 1);
      }
    });
    return { node: picker, setDisabled: disabled => { trigger.disabled = disabled; },
      dispose: () => listeners?.abort() };
  }

  function rowPositions(list) {
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return null;
    return new Map(Array.from(list.children, row => [row.dataset.rowId, row.getBoundingClientRect().top]));
  }

  function animateRows(list, positions, duration = 180) {
    if (!positions) return;
    for (const row of list.children) {
      const from = positions.get(row.dataset.rowId);
      if (from == null) continue;
      const offset = from - row.getBoundingClientRect().top;
      if (Math.abs(offset) >= 1) row.animate(
        [{ transform: `translateY(${offset}px)` }, { transform: "translateY(0)" }],
        { duration, easing: "cubic-bezier(.2, .8, .2, 1)" }
      );
    }
  }

  function mount(surface, { request, desktop, management = false, initialClient = "chatgpt" }) {
    const prefix = "linger-client-accounts-" + (++surfaceId) + "-";
    let clientId = clients.some(([, , id]) => id === initialClient) ? initialClient : "chatgpt";
    const codex = () => clientId === "chatgpt";
    const nameOfClient = () => clients.find(([, , id]) => id === clientId)[0];
    const requestClient = command => request(codex() ? command : { ...command, clientId });
    const content = element("div", null, "linger-account-content");
    const list = element("ul", null, "linger-account-list");
    list.setAttribute("role", "list");
    list.setAttribute("aria-label", "已登记账号");
    const desktopStatus = element("p", null, "linger-account-scope linger-account-desktop-status");
    desktopStatus.hidden = true;
    const count = element("span", null, "linger-account-count");
    const feedback = element("p", "正在读取账号…", "linger-account-feedback");
    feedback.setAttribute("role", "status");
    feedback.tabIndex = -1;
    const automatic = element("input");
    automatic.type = "checkbox";
    automatic.setAttribute("role", "switch");
    const autoLabel = element("label", null, "linger-client-accounts-auto");
    const autoCopy = element("span", null, "linger-account-auto-copy");
    const autoTitle = element("span", "新会话自动切换默认账号");
    const autoHelp = element("span", "添加第二个账号后可启用。", "linger-account-auto-help");
    autoTitle.id = prefix + "auto-label";
    autoHelp.id = prefix + "auto-help";
    autoHelp.hidden = true;
    automatic.setAttribute("aria-labelledby", autoTitle.id);
    const toggle = element("span", null, "linger-account-toggle");
    toggle.append(automatic, element("span", null, "linger-account-switch-track"));
    autoCopy.append(autoTitle, autoHelp);
    autoLabel.append(autoCopy, toggle);
    const retry = button("刷新账号", () => run({ action: "list" }), "linger-account-refresh", "refresh");
    let orderPanel, orderList, orderPreview, orderEditor, adjust, cancelOrder, saveOrder;
    if (management) {
      orderPanel = element("div", null, "linger-account-order");
      orderList = element("ol");
      orderList.setAttribute("role", "list");
      orderList.setAttribute("aria-label", "备用账号顺序");
      adjust = button("调整顺序", () => {
        if (confirmRemoveId) {
          confirmRemoveId = null;
          if (snapshot) display(snapshot);
        }
        draft = backups();
        paintOrder();
        orderList.querySelector("button:enabled")?.focus();
        scheduleRefresh();
      }, "linger-account-adjust");
      cancelOrder = button("取消", () => {
        draft = null;
        paintOrder();
        adjust.focus();
        scheduleRefresh();
      }, "linger-account-secondary");
      saveOrder = button("保存顺序", () => run({
        action: "reorder",
        ids: draft.map(account => account.id),
      }), "linger-account-primary");
      orderPreview = element("p", null, "linger-account-preview");
      orderEditor = element("div");
      const orderActions = element("div", null, "linger-account-order-actions");
      orderActions.append(cancelOrder, saveOrder);
      orderEditor.append(orderList, orderActions);
      const orderHead = element("div", null, "linger-account-order-head");
      orderHead.append(element("h4", "备用顺序"), adjust);
      orderPanel.append(orderHead, orderPreview, orderEditor);
    }

    let pathInput, usePath, add, importPanel, profileLabel, importLabel, profileField;
    if (desktop) {
      add = button("添加账号", () => run({ action: "login" }), "linger-account-primary", "plus");
      add.setAttribute("aria-label", "登录并添加账号");
      importPanel = element("div", null, "linger-account-import");
      const reveal = element("div", null, "linger-account-import-reveal");
      reveal.id = prefix + "import";
      reveal.inert = true;
      const trigger = button(null, () => {
        const expanded = importPanel.toggleAttribute("data-open");
        trigger.setAttribute("aria-expanded", String(expanded));
        reveal.inert = !expanded;
      }, "linger-account-import-trigger", "folder");
      trigger.setAttribute("aria-controls", reveal.id);
      trigger.setAttribute("aria-expanded", "false");
      importLabel = element("span", "使用已登录的配置目录");
      trigger.append(importLabel, icon("chevron"));
      profileField = element("label");
      profileLabel = element("span", "Codex 配置目录（留空使用默认目录）");
      pathInput = element("input");
      pathInput.type = "text";
      pathInput.spellcheck = false;
      pathInput.autocomplete = "off";
      profileField.append(profileLabel, pathInput);
      usePath = element("button", "添加此配置", "linger-account-secondary");
      usePath.type = "submit";
      const form = element("form", null, "linger-account-import-form");
      form.append(profileField, usePath);
      form.addEventListener("submit", event => {
        event.preventDefault();
        run(profileField.hidden ? { action: "register" } : { action: "register", path: pathInput.value.trim() });
      });
      const frame = element("div", null, "linger-account-import-frame");
      frame.append(form);
      reveal.append(frame);
      importPanel.append(trigger, reveal);
    }

    let picker, scope, settings, detectionSection, detectButton, detectIdentity, detectStatus, confirmCurrent, quotaSupportNote, currentQuotaHost;
    let taskResumeSection, taskResumeToggle, taskResumeBody, taskResumeAccountsList, taskResumeWorkspacesChips, taskResumeWorkspacesInput, taskResumeFooter, taskResumeSaveBtn;
    if (management) {
      if (desktop) {
        const header = element("header", null, "linger-account-page-head");
        header.append(element("h2", "客户端账号", "linger-account-page-title"), add);
        content.append(header);
      }
      picker = clientPicker(surface, desktop, prefix, switchClient);
      const context = element("div", null, "linger-account-context");
      const host = element("span", desktop ? "本机" : "配对电脑", "linger-account-host");
      host.prepend(icon("computer"));
      context.append(picker.node, host);
      scope = element("p", "切换账号同步桌面与新会话；已有会话仍绑定原账号。", "linger-account-scope");
      content.append(context, scope);

      const accounts = element("section", null, "linger-account-section");
      const listHead = element("header", null, "linger-account-section-head");
      const listHeading = element("h3", "已登记账号", "linger-account-list-heading");
      listHeading.append(count);
      listHead.append(listHeading, retry);
      accounts.append(listHead, desktopStatus);
      {
        const detection = detectionSection = element("div", null, "linger-account-detection");
        detection.hidden = !desktop;
        detectIdentity = element("p", null, "linger-account-current-identity");
        detectIdentity.hidden = true;
        detectIdentity.setAttribute("aria-live", "polite");
        detectStatus = element("p", null, "linger-account-scope");
        detectStatus.setAttribute("aria-live", "polite");
        detectButton = button(desktop ? "重新检测" : "刷新当前登录", () => detectCurrent(), "linger-account-refresh");
        confirmCurrent = button("", () => {
          if (desktop && candidate) run({ action: "registerCurrent", candidateId: candidate.candidateId, confirmed: true });
        }, "linger-account-secondary");
        currentQuotaHost = element("div", null, "linger-account-current-quota");
        currentQuotaHost.hidden = true;
        detectButton.hidden = confirmCurrent.hidden = true;
        detection.append(detectIdentity, detectStatus);
        if (desktop) detection.append(confirmCurrent);
        detection.append(currentQuotaHost);
        const listActions = element("div", null, "linger-account-list-actions");
        listActions.append(retry, detectButton);
        listHead.append(listActions);
        accounts.append(detection);
      }
      quotaSupportNote = element("p", null, "linger-account-scope");
      quotaSupportNote.hidden = true;
      accounts.append(list, quotaSupportNote, feedback);
      if (desktop) accounts.append(importPanel);
      content.append(accounts);

      settings = element("section", null, "linger-account-section");
      const preferences = element("div", null, "linger-account-preferences");
      taskResumeSection = element("div", null, "linger-account-task-resume");
      taskResumeSection.hidden = true;

      const trLabel = element("label", null, "linger-client-accounts-auto linger-account-task-resume-head");
      const trCopy = element("span", null, "linger-account-auto-copy");
      const trTitle = element("span", "额度耗尽换号续跑当前任务");
      const trHelp = element("span", "仅在已授权账号与项目内接续。", "linger-account-auto-help");
      trCopy.append(trTitle, trHelp);
      taskResumeToggle = element("input");
      taskResumeToggle.type = "checkbox";
      taskResumeToggle.setAttribute("role", "switch");
      taskResumeToggle.dataset.taskResumeToggle = "true";
      taskResumeToggle.addEventListener("change", () => syncTaskResumeExpanded());
      const trTrack = element("span", null, "linger-account-toggle");
      trTrack.append(taskResumeToggle, element("span", null, "linger-account-switch-track"));
      trLabel.append(trCopy, trTrack);

      taskResumeBody = element("div", null, "linger-account-task-resume-body");
      taskResumeBody.hidden = true;

      const trAccountsWrap = element("div", null, "linger-account-task-resume-group");
      const trAccountsHead = element("div", null, "linger-account-field-head");
      trAccountsHead.append(
        element("span", "授权账号", "linger-account-field-label"),
        element("span", "至少选 2 个", "linger-account-field-hint"),
      );
      taskResumeAccountsList = element("div", null, "linger-account-task-resume-accounts");
      trAccountsWrap.append(trAccountsHead, taskResumeAccountsList);

      const wsWrap = element("div", null, "linger-account-task-resume-workspaces");
      const wsHead = element("div", null, "linger-account-field-head");
      wsHead.append(
        element("span", "授权项目", "linger-account-field-label"),
        element("span", desktop ? "每行一个路径" : "请在电脑端维护", "linger-account-field-hint"),
      );
      taskResumeWorkspacesChips = element("div", null, "linger-account-workspace-chips");
      taskResumeWorkspacesInput = element("textarea");
      taskResumeWorkspacesInput.rows = 2;
      taskResumeWorkspacesInput.spellcheck = false;
      taskResumeWorkspacesInput.readOnly = !desktop;
      taskResumeWorkspacesInput.placeholder = desktop ? "/path/to/project" : "暂无已授权项目";
      taskResumeWorkspacesInput.dataset.taskResumeWorkspaces = "true";
      taskResumeWorkspacesInput.addEventListener("input", () => paintWorkspaceChips());
      if (desktop) {
        taskResumeWorkspacesChips.hidden = true;
        wsWrap.append(wsHead, taskResumeWorkspacesInput);
      } else {
        wsWrap.append(wsHead, taskResumeWorkspacesChips, taskResumeWorkspacesInput);
      }

      taskResumeFooter = element("div", null, "linger-account-task-resume-footer");
      taskResumeFooter.hidden = true;
      taskResumeSaveBtn = button("保存", () => saveTaskResumePolicy(), "linger-account-primary linger-account-task-resume-save");
      taskResumeSaveBtn.setAttribute("aria-label", "保存续跑策略");
      taskResumeSaveBtn.dataset.taskResumeSave = "true";
      taskResumeFooter.append(taskResumeSaveBtn);

      taskResumeBody.append(trAccountsWrap, wsWrap);
      taskResumeSection.append(trLabel, taskResumeBody, taskResumeFooter);
      preferences.append(autoLabel, taskResumeSection, orderPanel);
      settings.append(element("h3", "额度与切换", "linger-account-section-title"), preferences);
      content.append(settings);
      if (!desktop) content.append(element("p", "添加账号请在配对电脑上完成。", "linger-account-desktop-note"));
      surface.append(content);
    } else {
      const scope = element("p", "默认账号用于" + (desktop ? "这台电脑" : "配对电脑") +
        (codex() ? "新建的 Codex 普通静默会话；不切换桌面登录" : "新建的 " + nameOfClient() + " 会话") +
        "，已有会话仍绑定原账号。", "linger-account-scope");
      const footer = element("footer", null, "linger-account-footer");
      if (desktop) footer.append(add);
      footer.append(retry);
      surface.append(scope, desktopStatus, list, autoLabel, feedback, footer);
      if (desktop) surface.append(importPanel);
    }

    let snapshot = null;
    let draft = null;
    let pending = false;
    let activeWrite = false;
    let observedLogin = false;
    let readFailed = false;
    let disposed = false;
    let timer = 0;
    let readVersion = 0;
    let detectionVersion = 0;
    let detectionSupported = false;
    let detectionQueued = Boolean(detectButton);
    let nextDetectionAt = 0;
    let lastDetectionAt = 0;
    let lastDetectionKnown = false;
    const identityRefreshDelay = 120000;
    const identityFailureDelay = 300000;
    let detecting = false;
    let currentQuotaSnapshot = null;
    let currentQuotaTimer = 0;
    const currentQuotaFreshMs = 30000;
    const nativeGrok = () => ["grok", "cursor"].includes(clientId);
    let candidate = null;
    let detectedId = null;
    let confirmRemoveId = null;
    let alignment = null;
    let switchingTarget = null;
    let remoteSwitching = null;
    let switchNotice = null;
    let dismissedSwitchOpId = null;
    let justSwitchedId = null;
    let justSwitchedTimer = 0;
    let switchBusy = false;
    let removeError = null;
    const activeSwitching = () => switchingTarget || remoteSwitching;
    let quotaTimer = 0;
    let quotaEpoch = 0;
    let quotaInFlight = null;
    const quotaMemory = new Map();
    const manualQuota = new Set();
    const alive = () => !disposed && surface.isConnected;
    const backups = () => snapshot?.accounts.filter(account => account.id !== snapshot.activeId) || [];
    const labelOf = account => account.label || account.id;
    const boundOf = account => ({
      live: Math.max(0, Number(account?.boundSessions?.live) || 0),
      deleted: Math.max(0, Number(account?.boundSessions?.deleted) || 0),
    });
    const boundSummary = bound => {
      if (bound.live && bound.deleted) return bound.live + " 个活跃会话、" + bound.deleted + " 个回收站会话";
      if (bound.live) return bound.live + " 个活跃会话";
      if (bound.deleted) return bound.deleted + " 个回收站会话";
      return "";
    };
    const canAuto = () => snapshot?.capabilities?.automatic ?? codex();
    const canOrder = () => snapshot?.capabilities?.reorder ?? codex();
    const canLogin = () => snapshot?.capabilities?.login ?? (codex() || clientId === "claude");
    const canRegister = () => snapshot?.capabilities?.register ?? (codex() || clientId === "claude");
    const canSelect = () => snapshot?.capabilities?.manual !== false;
    const canRemove = () => management && (snapshot?.capabilities?.remove ?? codex());

    function updateOperations() {
      if (quotaSupportNote) {
        quotaSupportNote.hidden = !snapshot || snapshot.accountQuotaSupported === true;
        quotaSupportNote.textContent = codex() ? "当前电脑版本尚不支持独立账号额度查询。"
          : snapshot?.currentQuotaSupported ? "当前登录可显示统一共享周额度；已登记的其他账号额度仍独立。"
          : "此客户端暂未接入可核验的逐账号额度及重置时间，不显示其他账号的数据。";
      }
      autoLabel.hidden = !canAuto();
      if (settings) settings.hidden = !canAuto() && !canOrder();
      if (orderPanel) orderPanel.hidden = !canOrder();
      if (add) add.hidden = !canLogin();
      if (importPanel) importPanel.hidden = !canRegister();
      if (importLabel) importLabel.textContent = snapshot?.registrationAction || "使用已登录的配置目录";
      if (profileField) profileField.hidden = snapshot?.registrationInput === false;
      if (usePath) usePath.textContent = profileField.hidden ? "登记当前账号" : "添加此配置";
      if (profileLabel) profileLabel.textContent = snapshot?.registrationLabel ||
        (codex() ? "Codex" : nameOfClient()) + " 配置目录（留空使用默认目录）";
    }

    function switchClient(id) {
      quotaEpoch++;
      clearTimeout(quotaTimer);
      quotaMemory.clear();
      manualQuota.clear();
      clientId = id;
      readVersion++;
      resetDetection();
      detectedId = null;
      detectionSupported = false;
      detectionQueued = Boolean(detectButton);
      nextDetectionAt = lastDetectionAt = 0;
      lastDetectionKnown = false;
      snapshot = null;
      readFailed = false;
      observedLogin = false;
      confirmRemoveId = null;
      alignment = null;
      switchingTarget = null;
      remoteSwitching = null;
      switchNotice = null;
      dismissedSwitchOpId = null;
      clearTimeout(justSwitchedTimer);
      justSwitchedId = null;
      switchBusy = false;
      removeError = null;
      if (taskResumeSection) taskResumeSection.hidden = true;
      list.replaceChildren();
      count.textContent = "";
      desktopStatus.hidden = true;
      automatic.checked = false;
      scope.textContent = codex() ? "切换账号同步桌面与新会话；已有会话仍绑定原账号。"
        : "默认账号用于新建 " + nameOfClient() + " 会话，已有会话继续使用原账号。";
      if (pathInput) pathInput.value = "";
      updateOperations();
      setPending(false);
      run({ action: "list" });
    }

    function accountQuotaEnabled() {
      return snapshot?.accountQuotaSupported === true;
    }
    // The phone's existing API only refreshes registered Codex accounts.
    // For Grok it may display their desktop cached readings, while refreshing
    // the verified current native login separately via readCurrentQuota.
    const canRefreshRegisteredQuota = () => desktop || !nativeGrok();

    function quotaRecord(account) {
      let record = quotaMemory.get(account.id);
      if (!record) {
        record = { observation: null, failedAt: 0, retryAt: 0 };
        quotaMemory.set(account.id, record);
      }
      const q = account.quota;
      if (q?.status === "observed" && (!record.observation ||
          (q.checkedAt || 0) > (record.observation.checkedAt || 0))) {
        record.observation = q;
        if ((q.checkedAt || 0) >= record.failedAt) {
          record.failedAt = 0;
          record.retryAt = 0;
        }
      } else if (q?.status === "unavailable" && Number.isFinite(q.checkedAt) &&
          q.checkedAt > Math.max(record.failedAt, record.observation?.checkedAt || 0)) {
        record.failedAt = q.checkedAt;
        record.retryAt = q.checkedAt + quotaFailureDelay;
      }
      return record;
    }

    function quotaView(account) {
      const record = quotaRecord(account);
      return {
        observation: record.observation || account.quota,
        failed: record.failedAt > 0 || account.quota?.status === "unavailable" && !record.observation,
        busy: quotaInFlight?.epoch === quotaEpoch && quotaInFlight.id === account.id &&
          quotaInFlight.revision === snapshot?.revision,
        queued: manualQuota.has(account.id),
      };
    }

    function createQuotaPanel(account) {
      const panel = quotaPanel(account, () => enqueueQuota(account.id), quotaView(account));
      if (!canRefreshRegisteredQuota()) {
        const refresh = panel.querySelector("button");
        refresh.disabled = true;
        refresh.title = "已登记账号需在电脑端刷新";
        refresh.setAttribute("aria-disabled", "true");
      }
      return panel;
    }

    // Quota reads are independent from list reads and all account actions. Only
    // replace the relevant panel, preserving other controls and their focus.
    function paintQuota(id) {
      if (!accountQuotaEnabled()) return;
      const account = snapshot.accounts.find(row => row.id === id);
      const previous = list.querySelector('[data-quota-account-id="' + CSS.escape(id) + '"]');
      if (!account || !previous) return;
      const focused = document.activeElement === previous;
      const panel = createQuotaPanel(account);
      const current = panel.querySelector("button");
      current.disabled = pending || Boolean(draft) || !canRefreshRegisteredQuota();
      previous.closest(".linger-account-quota").replaceWith(panel);
      if (focused) current.focus({ preventScroll: true });
    }

    function enqueueQuota(id) {
      if (!accountQuotaEnabled() || !canRefreshRegisteredQuota() || pending || draft || !snapshot.accounts.some(row => row.id === id) ||
          manualQuota.has(id) || quotaInFlight?.epoch === quotaEpoch && quotaInFlight.id === id) return;
      manualQuota.add(id);
      const record = quotaMemory.get(id);
      if (record) record.retryAt = 0;
      paintQuota(id);
      void pumpQuota();
    }

    function scheduleQuota(delay = 0) {
      clearTimeout(quotaTimer);
      if (!alive() || !accountQuotaEnabled() || !canRefreshRegisteredQuota() || document.hidden || quotaInFlight) return;
      quotaTimer = setTimeout(() => void pumpQuota(), delay);
    }

    async function pumpQuota() {
      clearTimeout(quotaTimer);
      if (!alive() || !accountQuotaEnabled() || !canRefreshRegisteredQuota() || document.hidden || quotaInFlight ||
          pending || draft || switchBusy || observedLogin || detecting || readFailed) return;
      const now = Date.now();
      const ready = account => quotaRecord(account).retryAt <= now;
      const ids = [...manualQuota];
      const account = ids.map(id => snapshot.accounts.find(row => row.id === id)).find(row => row && ready(row)) ||
        snapshot.accounts.find(row => {
          const record = quotaRecord(row);
          return ready(row) && (record.failedAt > 0 || !record.observation || quotaIsStale(record.observation, now));
        });
      if (!account) return; // The ordinary list timer revisits expired/failed observations.
      const manual = manualQuota.delete(account.id);
      const { id } = account;
      const revision = snapshot.revision;
      const epoch = quotaEpoch;
      // Even an incomplete/out-of-date response must not cause a tight retry loop.
      quotaRecord(account).retryAt = now + quotaFailureDelay;
      quotaInFlight = { id, revision, epoch };
      const fresh = () => alive() && accountQuotaEnabled() && quotaEpoch === epoch &&
        snapshot?.revision === revision && snapshot.accounts.some(row => row.id === id);
      paintQuota(id);
      try {
        const result = await requestClient({ action: "refreshQuota", id, revision });
        if (!fresh() || result?.revision !== revision || result?.clientId != null && result.clientId !== clientId) return;
        const updated = result.accounts?.find(row => row.id === id);
        if (!updated || !updated.quota) throw new Error("电脑未返回目标账号额度");
        // Never replace client identity, ordering or selection from this read.
        const current = snapshot.accounts.find(row => row.id === id);
        const record = quotaRecord(current);
        if (updated.quota.status === "observed") {
          if ((updated.quota.checkedAt || 0) >= (record.observation?.checkedAt || 0)) {
            record.observation = updated.quota;
            record.failedAt = 0;
            record.retryAt = quotaIsStale(updated.quota) ? Date.now() + quotaFailureDelay : 0;
            current.quota = updated.quota;
          }
        } else {
          record.failedAt = Date.now();
          record.retryAt = record.failedAt + quotaFailureDelay;
          current.quota = updated.quota;
        }
      } catch (err) {
        if (!fresh()) return;
        const record = quotaRecord(snapshot.accounts.find(row => row.id === id));
        const message = String(err?.message || err);
        if (message.includes("查询正在进行")) {
          record.retryAt = Date.now() + quotaBusyDelay;
          if (manual) manualQuota.add(id);
        } else {
          record.failedAt = Date.now();
          record.retryAt = record.failedAt + quotaFailureDelay;
        }
      } finally {
        quotaInFlight = null;
        if (fresh()) paintQuota(id);
        // Complete an explicitly queued identity refresh before starting
        // another native quota read. No parallel background account probes.
        if (detectionQueued && !document.hidden) void detectCurrent();
        // Every account is isolated; a failed read must not starve the next.
        scheduleQuota(150);
      }
    }

    function showStatus(text, tone = "") {
      feedback.textContent = text;
      feedback.dataset.tone = tone;
    }

    function showSnapshotStatus(result) {
      readFailed = false;
      showStatus(result.note || "", result.exhausted ? "warning" : result.note ? "saved" : "");
    }

    function showRecoveredWrite(command) {
      let current, matches;
      if (command.action === "alignDesktop") {
        matches = snapshot.silentDefaultId === command.id && snapshot.desktopAccount?.id === command.id;
        current = matches ? "已核对桌面登录和新静默默认（已有会话不变）。"
          : "未能确认桌面登录与新静默默认一致，请重新核对。";
      } else if (command.action === "select") {
        const active = snapshot.accounts.find(account => account.id === snapshot.activeId);
        const scope = codex() ? "新静默会话" : "新 " + nameOfClient() + " 会话";
        current = active ? scope + "默认使用 " + labelOf(active) + "。" : scope + "暂无已确认的默认账号。";
        matches = active?.id === command.id;
      } else if (command.action === "reorder") {
        const accounts = backups();
        const labels = accounts.map(labelOf).join(" → ");
        current = labels ? "当前备用顺序为 " + labels + "。" : "暂无备用账号。";
        matches = accounts.length === command.ids.length && accounts.every((account, i) => account.id === command.ids[i]);
      } else if (command.action === "remove") {
        matches = snapshot.accounts.every(account => account.id !== command.id);
        current = matches ? "账号登记已删除。" : "账号登记仍在列表。";
      } else {
        showStatus("电脑连接已恢复，请核对账号状态。", "warning");
        return;
      }
      showStatus([current, matches ? "" : "请核对后重试。", snapshot.exhausted ? snapshot.note : ""].filter(Boolean).join(" "),
        matches && !snapshot.exhausted ? "saved" : "warning");
    }

    function setPending(value) {
      pending = value;
      surface.setAttribute("aria-busy", String(value || switchBusy));
      const blocked = value || Boolean(draft) || switchBusy;
      retry.disabled = blocked;
      if (add) add.disabled = blocked || !snapshot || observedLogin || !canLogin();
      if (usePath) usePath.disabled = blocked || !snapshot || !canRegister();
      if (detectButton) {
        detectButton.hidden = !detectionSupported;
        if (detectionSection && !desktop) detectionSection.hidden = !detectionSupported;
        detectButton.disabled = blocked || !snapshot || detecting || observedLogin;
        confirmCurrent.disabled = blocked || !candidate || candidate.revision !== snapshot?.revision;
      }
      picker?.setDisabled(Boolean(draft) || switchBusy || (value && activeWrite));
      automatic.disabled = blocked || !snapshot || !canAuto() || (!snapshot.automatic && snapshot.accounts.length < 2);
      if (taskResumeToggle) {
        taskResumeToggle.disabled = blocked || !snapshot || snapshot.accounts.length < 2;
      }
      if (taskResumeSaveBtn) {
        taskResumeSaveBtn.disabled = blocked || !snapshot;
      }
      for (const action of list.querySelectorAll("button")) {
        const isRemove = action.classList.contains("linger-account-remove") ||
          action.classList.contains("linger-account-remove-confirm");
        const isCancel = action.classList.contains("linger-account-remove-cancel");
        const isSwitchInline = Boolean(action.dataset.switchAction);
        action.disabled = isCancel ? (value || switchBusy)
          : isSwitchInline ? blocked
          : action.classList.contains("linger-account-quota-refresh") ? blocked || !canRefreshRegisteredQuota()
          : blocked || (isRemove ? !canRemove() : !canSelect());
      }
      if (management) {
        adjust.disabled = value || switchBusy;
        saveOrder.disabled = value || switchBusy;
        cancelOrder.disabled = value || switchBusy;
        for (const action of orderList.querySelectorAll("button")) {
          action.disabled = value || switchBusy || action.dataset.boundary === "true";
        }
      }
    }

    function paintOrder(focusId, direction, positions) {
      if (!management) return;
      const accounts = backups();
      adjust.hidden = Boolean(draft) || accounts.length < 2;
      orderPreview.hidden = Boolean(draft);
      orderEditor.hidden = !draft;
      orderPreview.textContent = accounts.map(labelOf).join(" → ") || "暂无备用账号";
      let focusTarget = null;
      orderList.replaceChildren(...(draft || []).map((account, index) => {
        const row = element("li");
        row.dataset.rowId = account.id;
        const actions = element("div", null, "linger-account-order-actions");
        for (const [step, label, glyph] of [[-1, "上移", "up"], [1, "下移", "down"]]) {
          const next = index + step;
          const move = button(null, () => {
            const positions = rowPositions(orderList);
            [draft[index], draft[next]] = [draft[next], draft[index]];
            paintOrder(account.id, step, positions);
          }, "linger-account-move", glyph);
          move.setAttribute("aria-label", label + " " + labelOf(account));
          const boundary = next < 0 || next >= draft.length;
          move.dataset.boundary = String(boundary);
          if (account.id === focusId && !boundary && (step === direction || !focusTarget)) focusTarget = move;
          actions.append(move);
        }
        const name = element("span", labelOf(account));
        row.append(name, actions);
        return row;
      }));
      setPending(pending);
      focusTarget?.focus({ preventScroll: true });
      animateRows(orderList, positions);
    }

    function removeConfirmText(account, selected, loggedIn) {
      const label = labelOf(account);
      const bound = boundOf(account);
      const summary = boundSummary(bound);
      const parts = ["确认从 Linger 删除「" + label + "」的登记？"];
      if (summary) {
        parts.push("当前仍有 " + summary + "绑定此账号。确认后将保留历史会话并解除账号绑定" +
          (codex() ? "（未另选时改用默认或桌面登录）" : "（后续改用当前默认账号或实例）") + "，再删除登记。");
      }
      if (codex() && selected && snapshot.silentDefaultId) {
        parts.push(account === loggedIn ? "删除后将清空默认选择，桌面端将显示为尚未登记。" : "删除后未另选默认时将跟随桌面端。");
      } else if (codex() && account === loggedIn) {
        parts.push("删除后桌面端将显示为尚未登记。");
      } else if (selected) {
        parts.push("删除后将清空默认选择。");
      }
      if (snapshot.automatic && snapshot.accounts.length <= 2) {
        parts.push("剩余账号不足 2 个，自动切换将关闭。");
      }
      parts.push("不会删除本机登录目录，且暂不自动添加。");
      return parts.join("");
    }

    function display(result, animateSelection = false, previousPositions = null) {
      if (result?.clientId !== clientId && (!codex() || result?.clientId != null)) {
        snapshot = null;
        list.replaceChildren();
        count.textContent = "";
        updateOperations();
        throw new Error("电脑未返回 " + nameOfClient() + " 的账号，请更新或重新连接电脑。");
      }
      if (!result || !Array.isArray(result.accounts) || result.revision == null) {
        throw new Error("此电脑未返回客户端账号列表");
      }
      if (snapshot && result.revision < snapshot.revision) return;
      if (desktop) {
        if (typeof result.currentDetection === "boolean") detectionSupported = result.currentDetection;
      } else detectionSupported = nativeGrok() && result.currentQuotaSupported === true;
      if (candidate && candidate.revision !== result.revision) {
        candidate = null;
        confirmCurrent.hidden = true;
        detectIdentity.hidden = true;
        detectionQueued = Boolean(detectButton);
        detectStatus.textContent = "账号列表已变化，等待重新检测。";
      }
      const staleAlignment = alignment && (alignment.revision !== result.revision ||
        !result.accounts.some(account => account.id === alignment.id));
      if (staleAlignment) alignment = null;
      if (codex() && result.switchOperation) {
        const op = result.switchOperation;
        if (!switchBusy && ["switching", "verifying", "saving_default"].includes(op.phase)) {
          const stageDetails = {
            switching: "正在切换默认凭证并重启桌面端…",
            verifying: "正在核对账号身份…",
            saving_default: "正在同步新静默默认…",
          };
          remoteSwitching = {
            id: op.targetProfileId,
            stage: op.phase,
            detail: op.message || stageDetails[op.phase] || "正在切换账号…",
          };
        } else {
          remoteSwitching = null;
          if (!switchBusy && ["waiting_idle", "partial", "desktop_unchanged", "unknown"].includes(op.phase)) {
            if (op.operationId !== dismissedSwitchOpId &&
                (op.phase === "waiting_idle" || switchNotice?.operation?.operationId === op.operationId)) {
              switchNotice = {
                id: op.targetProfileId,
                operation: op,
                capabilities: switchNotice?.capabilities,
              };
            }
          } else if (switchNotice?.operation?.operationId === op.operationId && ["completed", "cancelled"].includes(op.phase)) {
            switchNotice = null;
          }
        }
      } else if (!switchBusy) {
        remoteSwitching = null;
      }
      const changedSelection = animateSelection && snapshot?.activeId !== result.activeId;
      if (detectButton && clientId === "grok-bot") {
        // Grok Bot's select changes the native login; other clients only
        // change the default for future sessions. A passive list can show a
        // selection made elsewhere, but is not a fresh native identity check.
        if (animateSelection) detectedId = result.activeId;
        else if (snapshot && snapshot.activeId !== result.activeId) {
          detectedId = null;
          if (!detecting) detectStatus.textContent = "默认账号已变化，请重新检测当前登录。";
        }
      }
      if (snapshot && result.revision !== snapshot.revision) {
        quotaEpoch++;
        quotaMemory.clear();
        manualQuota.clear();
        if (currentQuotaHost && !currentQuotaHost.hidden) {
          clearCurrentQuota();
          detectIdentity.hidden = true;
          detectionQueued = Boolean(detectButton);
          detectStatus.textContent = "账号列表已变化，等待重新检测。";
        }
      }
      snapshot = result;
      if (accountQuotaEnabled()) {
        const ids = new Set(result.accounts.map(account => account.id));
        for (const id of quotaMemory.keys()) if (!ids.has(id)) quotaMemory.delete(id);
        for (const id of manualQuota) if (!ids.has(id)) manualQuota.delete(id);
        for (const account of result.accounts) quotaRecord(account);
      }
      updateOperations();
      if (confirmRemoveId && (!canRemove() || !result.accounts.some(account => account.id === confirmRemoveId))) {
        confirmRemoveId = null;
      }
      if (removeError && !result.accounts.some(account => account.id === removeError.id)) {
        removeError = null;
      }
      if (switchNotice && !result.accounts.some(account => account.id === switchNotice.id)) {
        switchNotice = null;
      }
      const active = result.accounts.find(account => account.id === result.activeId);
      const standby = backups();
      const login = codex() ? result.desktopAccount : null;
      const loggedIn = result.accounts.find(account => account.id === login?.id);
      const accounts = [...new Set([loggedIn, active, ...standby].filter(Boolean))];
      const separate = codex() && loggedIn && active && loggedIn.id !== active.id;
      const currentSwitching = activeSwitching();
      desktopStatus.hidden = !codex() || (Boolean(login?.id) && !separate);
      desktopStatus.textContent = separate
        ? "新静默会话默认：" + labelOf(active) + "；桌面登录仍为：" + labelOf(loggedIn) +
          "。如需更换桌面账号，请在 ChatGPT 中切换后刷新账号。"
        : login?.id ? "" : login
          ? (login.label ? "ChatGPT 桌面端当前登录 " + login.label + "（尚未登记）" : "ChatGPT 桌面端当前账号尚未登记")
          : "暂时无法确认 ChatGPT 桌面端当前账号";
      const rows = accounts.map((account, index) => {
        const row = element("li");
        row.dataset.rowId = account.id;
        const selected = account.id === result.activeId;
        const isSwitchingRow = currentSwitching?.id === account.id;
        const label = labelOf(account);
        const name = element("div", null, "linger-account-identity");
        name.append(element("strong", label));
        if (account === loggedIn) {
          row.dataset.desktopCurrent = "true";
          name.append(element("span", "桌面端使用中", "linger-account-priority"));
        } else if (!codex() && account.id === detectedId) {
          name.append(element("span", "当前登录", "linger-account-priority"));
        }
        if (account !== loggedIn && management && canOrder() && active && !selected) {
          name.append(element("span", "备用 " + (standby.indexOf(account) + 1), "linger-account-priority"));
        }
        if (isSwitchingRow) {
          row.dataset.switching = "true";
          row.dataset.switchStage = currentSwitching.stage || "switching";
        } else if (justSwitchedId === account.id) {
          row.classList.add("linger-account-switch-complete");
        }
        const action = selected ? element("span", codex() ? "新静默默认" : "当前默认", "is-current")
          : button(codex() ? "设为静默默认" : "设为默认", () => run({ action: "select", id: account.id }), "linger-account-select");
        if (selected) {
          row.dataset.current = "true";
          if (changedSelection) row.classList.add("linger-account-current-enter");
          if (codex() || account === loggedIn) action.prepend(icon("check"));
          action.tabIndex = -1;
        } else {
          action.setAttribute("aria-label", (codex() ? "新静默会话默认设为 " : nameOfClient() + " 切换至 ") + label);
          action.dataset.accountId = account.id;
        }
        const switchMode = management && codex() && result.switchSupported === true;
        const needsSwitch = switchMode && (result.silentDefaultId !== account.id || loggedIn?.id !== account.id);
        const switchButton = (needsSwitch || isSwitchingRow) ? button(isSwitchingRow ? null : "切换账号", () => {
          void startDirectSwitch(account.id);
        }, "linger-account-select linger-account-switch-btn") : null;
        if (switchButton) {
          switchButton.setAttribute("aria-label", isSwitchingRow ? "正在切换账号至 " + label : "切换账号至 " + label);
          switchButton.dataset.switchAccountId = account.id;
          if (isSwitchingRow) {
            switchButton.dataset.switching = "true";
            switchButton.setAttribute("aria-busy", "true");
            switchButton.append(spinnerIcon(), element("span", "切换中…"));
          }
        }
        const silentOnlyButton = (switchMode && !selected) ? button("仅设为静默默认", () => {
          run({ action: "select", id: account.id });
        }, "linger-account-secondary linger-account-silent-only") : null;
        if (silentOnlyButton) {
          silentOnlyButton.setAttribute("aria-label", "仅将新静默默认设为 " + label);
          silentOnlyButton.dataset.accountId = account.id;
        }
        const assisted = !switchMode && management && codex() && result.assistedAlignment === true &&
          (result.silentDefaultId !== account.id || loggedIn?.id !== account.id);
        const alignButton = assisted ? button("设为静默默认", () => {
          if (pending || draft || !snapshot) return;
          confirmRemoveId = null;
          alignment = { id: account.id, revision: snapshot.revision };
          display(snapshot);
          list.querySelector('[data-align-confirm="' + CSS.escape(account.id) + '"]')?.focus({ preventScroll: true });
        }, "linger-account-select") : null;
        if (alignButton) {
          alignButton.setAttribute("aria-label", "辅助核对并设置静默默认 " + label);
          alignButton.dataset.alignAccountId = account.id;
          alignButton.setAttribute("aria-expanded", String(alignment?.id === account.id));
        }
        if (isSwitchingRow) {
          const beam = element("div", null, "linger-account-switch-beam");
          beam.setAttribute("aria-hidden", "true");
          row.append(beam);
        }
        if (canRemove()) {
          const actions = element("div", null, "linger-account-row-actions");
          const confirming = confirmRemoveId === account.id;
          const remove = button("删除", () => {
            if (pending || draft || switchBusy || !snapshot || !canRemove()) return;
            alignment = null;
            confirmRemoveId = account.id;
            removeError = null;
            display(snapshot);
            list.querySelector('[data-cancel-remove-id="' + CSS.escape(account.id) + '"]')?.focus({ preventScroll: true });
          }, "linger-account-remove");
          remove.setAttribute("aria-label", "删除账号 " + label);
          remove.setAttribute("aria-expanded", String(confirming));
          remove.dataset.removeAccountId = account.id;
          if (switchMode) {
            if (selected) actions.append(action);
            if (switchButton) actions.append(switchButton);
            if (silentOnlyButton) actions.append(silentOnlyButton);
            actions.append(remove);
          } else if (alignButton && !selected) actions.append(alignButton, remove);
          else {
            actions.append(action);
            if (alignButton) actions.append(alignButton);
            actions.append(remove);
          }
          row.append(icon("user"), name, actions);
          if (isSwitchingRow) {
            row.append(createSwitchingLiveBar(currentSwitching.detail));
          } else if (confirming) {
            const boxId = prefix + "remove-" + index;
            remove.setAttribute("aria-controls", boxId);
            const closeConfirm = () => {
              confirmRemoveId = null;
              if (snapshot) display(snapshot);
              list.querySelector('[data-remove-account-id="' + CSS.escape(account.id) + '"]')?.focus({ preventScroll: true });
            };
            const confirmBox = element("div", null, "linger-account-remove-confirm-box");
            confirmBox.id = boxId;
            confirmBox.setAttribute("role", "region");
            confirmBox.setAttribute("aria-label", "确认删除账号 " + label);
            const copy = element("p", removeConfirmText(account, selected, loggedIn), "linger-account-remove-copy");
            const confirmActions = element("div", null, "linger-account-remove-actions");
            const cancel = button("取消", closeConfirm, "linger-account-secondary linger-account-remove-cancel");
            cancel.dataset.cancelRemoveId = account.id;
            const bound = boundOf(account);
            const hasBound = bound.live > 0 || bound.deleted > 0;
            const confirm = button(hasBound ? "解绑并删除" : "确认删除", () => {
              const command = { action: "remove", id: account.id };
              if (hasBound) {
                command.confirmUnbind = true;
                command.expectedLive = bound.live;
                command.expectedDeleted = bound.deleted;
              }
              run(command);
            }, "linger-account-danger linger-account-remove-confirm");
            confirm.setAttribute("aria-label", (hasBound ? "解绑并删除账号 " : "确认删除账号 ") + label);
            confirm.dataset.confirmRemoveId = account.id;
            confirmActions.append(cancel, confirm);
            confirmBox.append(copy, confirmActions);
            row.addEventListener("keydown", event => {
              if (event.key === "Escape") {
                event.preventDefault();
                event.stopPropagation();
                closeConfirm();
              }
            });
            row.append(confirmBox);
          } else if (switchNotice?.id === account.id && switchMode) {
            const inline = createSwitchInlineNotice(switchNotice);
            if (inline) row.append(inline);
          } else if (alignment?.id === account.id && assisted) {
            const box = element("div", null, "linger-account-remove-confirm-box linger-account-alignment-box");
            box.setAttribute("role", "region");
            box.setAttribute("aria-label", "核对桌面登录 " + label);
            box.append(element("p", "请在 ChatGPT 官方客户端手动切换至「" + label +
              "」，再返回 Linger 重新核对。Linger 不支持直接切换桌面登录；已有会话不变。", "linger-account-remove-copy"));
            const controls = element("div", null, "linger-account-remove-actions");
            const close = () => { alignment = null; display(snapshot); };
            const submit = kind => {
              if (!alignment || alignment.revision !== snapshot.revision) {
                close();
                showStatus("账号列表已变化，请重新选择。", "warning");
                return;
              }
              run({ action: kind, id: account.id, revision: alignment.revision });
            };
            const cancel = button("取消", close, "linger-account-secondary");
            const only = button("仅设为静默默认", () => submit("select"), "linger-account-secondary");
            only.dataset.alignOnly = account.id;
            const verify = button("重新核对并同步", () => submit("alignDesktop"), "linger-account-select");
            verify.dataset.alignConfirm = account.id;
            controls.append(cancel, only, verify);
            box.addEventListener("keydown", event => {
              if (event.key === "Escape") {
                event.preventDefault();
                event.stopPropagation();
                close();
              }
            });
            box.append(controls);
            row.append(box);
          } else if (removeError?.id === account.id) {
            const errorBox = element("p", removeError.message, "linger-account-row-error");
            errorBox.setAttribute("role", "alert");
            errorBox.tabIndex = -1;
            errorBox.dataset.removeErrorId = account.id;
            row.append(errorBox);
          }
        } else {
          row.append(icon("user"), name, action);
          if (isSwitchingRow) row.append(createSwitchingLiveBar(currentSwitching.detail));
        }
        if (accountQuotaEnabled()) {
          const panel = createQuotaPanel(account);
          // Keep the account actions and quota controls independently readable.
          const extra = row.querySelector(".linger-account-switch-inline, .linger-account-remove-confirm-box, .linger-account-row-error");
          row.insertBefore(panel, extra || null);
        }
        return row;
      });
      if (!rows.length) {
        const empty = element("li", desktop ? "暂无已登记账号，已登录账号会自动识别" : "暂无已登记账号，请在电脑端登录对应客户端", "linger-account-empty");
        empty.prepend(icon("user"));
        rows.push(empty);
      }
      const focus = list.contains(document.activeElement) ? document.activeElement : null;
      const focusKey = focus?.dataset.quotaAccountId != null ? "data-quota-account-id"
        : focus?.dataset.switchAccountId != null ? "data-switch-account-id"
        : focus?.dataset.alignConfirm != null ? "data-align-confirm"
        : focus?.dataset.alignOnly != null ? "data-align-only"
        : focus?.dataset.alignAccountId != null ? "data-align-account-id"
        : focus?.dataset.cancelRemoveId != null ? "data-cancel-remove-id"
        : focus?.dataset.confirmRemoveId != null ? "data-confirm-remove-id"
          : focus?.dataset.removeAccountId != null ? "data-remove-account-id"
            : "data-account-id";
      const focusedId = focus?.getAttribute(focusKey);
      list.dataset.switchingActive = String(Boolean(currentSwitching));
      list.replaceChildren(...rows);
      if (previousPositions) animateRows(list, previousPositions, 280);
      if (focusedId != null && !switchBusy) {
        const escaped = CSS.escape(focusedId);
        const replacement = list.querySelector('[' + focusKey + '="' + escaped + '"]') ||
          list.querySelector('[data-remove-account-id="' + escaped + '"]');
        (replacement || list.querySelector(".is-current") || retry).focus({ preventScroll: true });
      }
      count.textContent = result.accounts.length + " 个";
      automatic.checked = result.automatic === true;
      const waitingForAccount = automatic.checked && !active;
      autoTitle.textContent = codex() ? "新会话自动切换默认账号" : "额度耗尽时自动切换";
      autoHelp.textContent = waitingForAccount ? "选择默认账号后生效。"
        : result.accounts.length === 1 && !automatic.checked ? "添加第二个账号后可启用。"
          : "不迁移已有会话，也不自动重发。";
      autoHelp.hidden = !waitingForAccount && (result.accounts.length !== 1 || automatic.checked) && !codex();
      if (autoHelp.hidden) automatic.removeAttribute("aria-describedby");
      else automatic.setAttribute("aria-describedby", autoHelp.id);
      if (!switchBusy) showSnapshotStatus(result);
      if (staleAlignment && !animateSelection) showStatus("账号列表已变化，请重新选择。", "warning");
      if (result.alignmentVerified === false) showStatus(result.note, "warning");
      paintOrder();
      paintTaskResumePolicy(result);
      setPending(pending);
      scheduleQuota();
    }

    function syncTaskResumeExpanded() {
      if (!taskResumeSection || !taskResumeBody || !taskResumeFooter) return;
      const checked = taskResumeToggle.checked === true;
      const savedEnabled = snapshot?.taskResumePolicy?.enabled === true;
      taskResumeSection.dataset.enabled = String(checked);
      taskResumeBody.hidden = !checked;
      taskResumeFooter.hidden = !checked && checked === savedEnabled;
    }

    function paintWorkspaceChips() {
      if (!taskResumeWorkspacesChips || !taskResumeWorkspacesInput) return;
      if (desktop) {
        taskResumeWorkspacesChips.hidden = true;
        return;
      }
      const items = taskResumeWorkspacesInput.value
        .split(/\r?\n/)
        .map(s => s.trim())
        .filter(Boolean);
      taskResumeWorkspacesInput.hidden = items.length > 0;
      if (!items.length) {
        taskResumeWorkspacesChips.hidden = true;
        taskResumeWorkspacesChips.replaceChildren();
        return;
      }
      taskResumeWorkspacesChips.hidden = false;
      taskResumeWorkspacesChips.replaceChildren(...items.map(ws => {
        const chip = element("span", null, "linger-account-workspace-chip");
        chip.append(icon("folder"), element("code", ws));
        return chip;
      }));
    }

    function paintTaskResumePolicy(result) {
      if (!taskResumeSection) return;
      const policy = codex() ? result?.taskResumePolicy : null;
      taskResumeSection.hidden = !policy;
      if (!policy) return;
      taskResumeToggle.checked = policy.enabled === true;
      taskResumeToggle.disabled = pending || Boolean(draft) || result.accounts.length < 2;
      syncTaskResumeExpanded();
      const allowedSet = new Set(Array.isArray(policy.allowedAccountIds) ? policy.allowedAccountIds : []);
      const rows = result.accounts.map(account => {
        const lbl = element("label", null, "linger-account-task-resume-choice");
        const box = element("input");
        box.type = "checkbox";
        box.checked = allowedSet.has(account.id);
        box.value = account.id;
        box.dataset.taskResumeAccount = account.id;
        lbl.dataset.checked = String(box.checked);
        box.addEventListener("change", () => { lbl.dataset.checked = String(box.checked); });
        const mark = element("span", null, "linger-account-choice-check");
        mark.append(icon("check"));
        lbl.append(box, mark, element("span", labelOf(account), "linger-account-choice-label"));
        return lbl;
      });
      taskResumeAccountsList.replaceChildren(...rows);
      if (document.activeElement !== taskResumeWorkspacesInput) {
        taskResumeWorkspacesInput.value = (policy.allowedWorkspaces || []).join("\n");
      }
      paintWorkspaceChips();
      taskResumeSaveBtn.disabled = pending || Boolean(draft);
    }

    function saveTaskResumePolicy() {
      if (!snapshot || pending || draft) return;
      const enabled = taskResumeToggle.checked;
      const allowedAccountIds = Array.from(taskResumeAccountsList.querySelectorAll('input[type="checkbox"]:checked'))
        .map(input => input.value);
      const allowedWorkspaces = taskResumeWorkspacesInput.value
        .split(/\r?\n/)
        .map(s => s.trim())
        .filter(Boolean);
      run({
        action: "taskResumePolicy",
        enabled,
        allowedAccountIds,
        allowedWorkspaces,
      });
    }

    function createSwitchingLiveBar(detail) {
      const bar = element("div", null, "linger-account-switch-live");
      bar.setAttribute("role", "status");
      bar.setAttribute("aria-live", "polite");
      bar.append(spinnerIcon(), element("span", detail || "正在切换账号…", "linger-account-switch-live-text"));
      return bar;
    }

    function updateSwitchingRowInPlace() {
      if (!switchingTarget) return;
      const row = list.querySelector('li[data-switching="true"]');
      if (!row) return;
      row.dataset.switchStage = switchingTarget.stage || "switching";
      const textNode = row.querySelector(".linger-account-switch-live-text");
      if (textNode && switchingTarget.detail) textNode.textContent = switchingTarget.detail;
    }

    function markJustSwitched(targetId) {
      clearTimeout(justSwitchedTimer);
      justSwitchedId = targetId || null;
      if (!justSwitchedId) return;
      justSwitchedTimer = setTimeout(() => {
        justSwitchedId = null;
        for (const node of list.querySelectorAll(".linger-account-switch-complete")) {
          node.classList.remove("linger-account-switch-complete");
        }
      }, 950);
    }

    function dismissSwitchNotice() {
      if (switchNotice?.operation?.operationId) {
        dismissedSwitchOpId = switchNotice.operation.operationId;
      }
      switchNotice = null;
      if (snapshot) display(snapshot);
    }

    function createSwitchInlineNotice(notice) {
      const op = notice?.operation;
      if (!op) return null;
      const box = element("div", null, "linger-account-switch-inline");
      box.setAttribute("role", "region");
      box.setAttribute("aria-label", "切换账号提示 " + (op.targetLabel || op.targetProfileId));
      box.dataset.switchPhase = op.phase;
      if (op.message) box.append(element("p", op.message, "linger-account-remove-copy"));
      const controls = element("div", null, "linger-account-remove-actions");
      const addCtrl = (label, handler, cls, attr) => {
        const b = button(label, handler, cls);
        b.disabled = switchBusy || pending;
        if (attr) b.dataset.switchAction = attr;
        controls.append(b);
      };
      if (op.phase === "preview" && op.busy?.blocked) {
        addCtrl("等待空闲", () => void executeSwitchRecovery({ waitForIdle: true }), "linger-account-primary", "waitForIdle");
        addCtrl("取消", () => void cancelSwitchFlow(), "linger-account-secondary", "cancel");
      } else if (op.phase === "preview" && op.channel === "assisted") {
        addCtrl("重新核对", () => void executeSwitchRecovery({ scope: "desktopAndSilent" }), "linger-account-primary", "recheck");
        addCtrl("仅设为静默默认", () => void executeSwitchRecovery({ scope: "silentOnly" }), "linger-account-secondary", "silentOnly");
        addCtrl("取消", () => void cancelSwitchFlow(), "linger-account-secondary", "cancel");
      } else if (op.phase === "waiting_idle") {
        addCtrl("重新检查", () => void refreshSwitchStatus(), "linger-account-primary", "recheck");
        addCtrl("取消", () => void cancelSwitchFlow(), "linger-account-secondary", "cancel");
      } else if (op.phase === "desktop_unchanged") {
        addCtrl("重试切换", () => void startDirectSwitch(op.targetProfileId), "linger-account-primary", "retry");
        addCtrl("仅设为静默默认", () => {
          dismissSwitchNotice();
          run({ action: "select", id: op.targetProfileId });
        }, "linger-account-secondary", "silentOnly");
        addCtrl("关闭", dismissSwitchNotice, "linger-account-secondary", "close");
      } else if (op.phase === "partial") {
        addCtrl("仅补齐静默默认", () => void completeSilentDefaultFlow(op.targetProfileId), "linger-account-primary", "completeSilentDefault");
        if (op.sourceProfileId) {
          addCtrl("切回原账号", () => void startDirectSwitch(op.sourceProfileId), "linger-account-secondary", "switchBack");
        }
        addCtrl("关闭", dismissSwitchNotice, "linger-account-secondary", "close");
      } else if (op.phase === "unknown") {
        addCtrl("重新核对", () => void refreshSwitchStatus(), "linger-account-primary", "recheck");
        addCtrl("关闭", dismissSwitchNotice, "linger-account-secondary", "close");
      } else {
        return null;
      }
      box.append(controls);
      return box;
    }

    function handleSwitchResult(res, capabilities, fallbackTargetId) {
      const positions = rowPositions(list);
      const op = res?.operation;
      const targetId = op?.targetProfileId || fallbackTargetId;
      switchingTarget = null;
      remoteSwitching = null;
      switchBusy = false;
      if (op?.phase === "completed") {
        switchNotice = null;
        dismissedSwitchOpId = op.operationId || dismissedSwitchOpId;
        markJustSwitched(targetId);
        if (res?.accountsState) display(res.accountsState, true, positions);
        else if (snapshot) display(snapshot);
        showStatus(op.message || "已完成账号切换。", "saved");
        return;
      }
      if (op && ["waiting_idle", "partial", "desktop_unchanged", "unknown"].includes(op.phase)) {
        switchNotice = { id: targetId, operation: op, capabilities };
      } else {
        switchNotice = null;
      }
      if (res?.accountsState) display(res.accountsState, false, positions);
      else if (snapshot) display(snapshot);
      showStatus(op?.message || op?.error || "切换未完成，请核对当前账号状态。", "warning");
    }

    async function startDirectSwitch(targetId) {
      if (!snapshot || pending || draft || switchBusy) return;
      confirmRemoveId = null;
      alignment = null;
      removeError = null;
      switchNotice = null;
      clearTimeout(timer);
      clearTimeout(quotaTimer);
      switchBusy = true;
      switchingTarget = {
        id: targetId,
        stage: "preview",
        detail: "正在检查切换条件…",
      };
      display(snapshot);
      showStatus("");
      try {
        const preview = await requestClient({
          action: "switchPreview",
          id: targetId,
          revision: snapshot.revision,
        });
        if (!alive()) return;
        const op = preview?.operation;
        if (!op) throw new Error("未收到切换预检结果");
        if (op.busy?.blocked || op.channel === "assisted") {
          switchingTarget = null;
          switchBusy = false;
          switchNotice = { id: targetId, operation: op, capabilities: preview?.capabilities };
          display(snapshot);
          showStatus(op.message || "当前无法直接切换，请按提示处理。", "warning");
          return;
        }
        const needsRestart = preview?.capabilities?.requiresRestart === true;
        switchingTarget = {
          id: targetId,
          stage: "switching",
          detail: op.channel === "already_matched"
            ? "正在同步新静默默认…"
            : needsRestart
              ? "正在切换凭证并重启桌面端…"
              : "正在切换凭证并核对身份…",
        };
        updateSwitchingRowInPlace();
        const res = await requestClient({
          action: "switchAccount",
          id: op.targetProfileId || targetId,
          revision: preview?.revision ?? snapshot.revision,
          operationId: op.operationId,
          scope: "desktopAndSilent",
          waitForIdle: false,
          allowRestart: needsRestart,
        });
        if (!alive()) return;
        handleSwitchResult(res, preview?.capabilities, targetId);
      } catch (err) {
        if (!alive()) return;
        switchingTarget = null;
        switchBusy = false;
        if (snapshot) display(snapshot);
        showStatus(String(err?.message || err), "warning");
      } finally {
        if (alive()) {
          switchBusy = false;
          switchingTarget = null;
          setPending(pending);
          scheduleRefresh();
        }
      }
    }

    async function completeSilentDefaultFlow(targetId) {
      if (!snapshot || pending || draft || switchBusy) return;
      clearTimeout(timer);
      clearTimeout(quotaTimer);
      switchBusy = true;
      switchNotice = null;
      switchingTarget = {
        id: targetId,
        stage: "switching",
        detail: "正在补齐新静默默认…",
      };
      display(snapshot);
      showStatus("");
      try {
        const preview = await requestClient({
          action: "switchPreview",
          id: targetId,
          revision: snapshot.revision,
        });
        if (!alive()) return;
        const op = preview?.operation;
        if (!op?.operationId) throw new Error("未收到切换预检结果");
        const res = await requestClient({
          action: "switchAccount",
          id: op.targetProfileId || targetId,
          revision: preview?.revision ?? snapshot.revision,
          operationId: op.operationId,
          scope: "completeSilentDefault",
          waitForIdle: false,
          allowRestart: false,
        });
        if (!alive()) return;
        handleSwitchResult(res, preview?.capabilities, targetId);
      } catch (err) {
        if (!alive()) return;
        switchingTarget = null;
        switchBusy = false;
        if (snapshot) display(snapshot);
        showStatus(String(err?.message || err), "warning");
      } finally {
        if (alive()) {
          switchBusy = false;
          switchingTarget = null;
          setPending(pending);
          scheduleRefresh();
        }
      }
    }

    async function executeSwitchRecovery(overrides = {}) {
      const op = switchNotice?.operation;
      const capabilities = switchNotice?.capabilities;
      if (!snapshot || !op || switchBusy) return;
      const targetId = overrides.id || op.targetProfileId;
      clearTimeout(timer);
      clearTimeout(quotaTimer);
      switchBusy = true;
      switchNotice = null;
      switchingTarget = {
        id: targetId,
        stage: "switching",
        detail: overrides.waitForIdle ? "正在等待任务空闲后切换…"
          : overrides.scope === "silentOnly" ? "正在设为新静默默认…"
          : "正在重新核对并切换账号…",
      };
      display(snapshot);
      showStatus("");
      try {
        const payload = {
          action: "switchAccount",
          id: targetId,
          revision: overrides.revision ?? snapshot.revision,
          operationId: overrides.operationId || op.operationId,
          scope: overrides.scope || "desktopAndSilent",
          waitForIdle: Boolean(overrides.waitForIdle),
          allowRestart: overrides.allowRestart ?? (capabilities?.requiresRestart === true),
        };
        const res = await requestClient(payload);
        if (!alive()) return;
        handleSwitchResult(res, capabilities, targetId);
      } catch (err) {
        if (!alive()) return;
        switchingTarget = null;
        switchBusy = false;
        if (snapshot) display(snapshot);
        showStatus(String(err?.message || err), "warning");
      } finally {
        if (alive()) {
          switchBusy = false;
          switchingTarget = null;
          setPending(pending);
          scheduleRefresh();
        }
      }
    }

    async function refreshSwitchStatus() {
      const op = switchNotice?.operation;
      const capabilities = switchNotice?.capabilities;
      if (!op || switchBusy) return;
      const targetId = op.targetProfileId;
      clearTimeout(timer);
      clearTimeout(quotaTimer);
      switchBusy = true;
      switchingTarget = {
        id: targetId,
        stage: "verifying",
        detail: "正在核对账号切换状态…",
      };
      if (snapshot) display(snapshot);
      try {
        const res = await requestClient({ action: "switchStatus", operationId: op.operationId });
        if (!alive()) return;
        handleSwitchResult(res, capabilities, targetId);
      } catch (err) {
        if (!alive()) return;
        switchingTarget = null;
        switchBusy = false;
        if (snapshot) display(snapshot);
        showStatus(String(err?.message || err), "warning");
      } finally {
        if (alive()) {
          switchBusy = false;
          switchingTarget = null;
          setPending(pending);
          scheduleRefresh();
        }
      }
    }

    async function cancelSwitchFlow() {
      const op = switchNotice?.operation;
      if (!op || switchBusy) {
        dismissSwitchNotice();
        return;
      }
      clearTimeout(timer);
      switchBusy = true;
      setPending(pending);
      try {
        const res = await requestClient({ action: "cancelSwitch", operationId: op.operationId });
        if (!alive()) return;
        dismissedSwitchOpId = op.operationId;
        switchNotice = null;
        switchBusy = false;
        if (res?.accountsState) display(res.accountsState);
        else if (snapshot) display(snapshot);
        showStatus(res?.operation?.message || "已取消本次账号切换。");
      } catch (err) {
        if (!alive()) return;
        switchBusy = false;
        if (snapshot) display(snapshot);
        showStatus(String(err?.message || err), "warning");
      } finally {
        if (alive()) {
          switchBusy = false;
          setPending(pending);
          scheduleRefresh();
        }
      }
    }

    function loginState(result) {
      observedLogin = result?.state === "pending";
      if (observedLogin) showStatus("请在电脑浏览器完成登录。");
      if (result?.state === "failed") {
        showStatus(result.error || "登录失败，请重新添加账号", "warning");
        return false;
      }
      return true;
    }

    async function refreshLoginStatus(canDisplay) {
      const result = await requestClient({ action: "loginStatus" });
      if (!canDisplay()) return;
      if (observedLogin && result?.state === "complete") {
        const added = await requestClient({ action: "list" });
        if (!canDisplay()) return;
        display(added);
      }
      loginState(result);
      return result?.state;
    }

    function clearCurrentQuota() {
      clearTimeout(currentQuotaTimer);
      currentQuotaSnapshot = null;
      if (!currentQuotaHost) return;
      currentQuotaHost.hidden = true;
      currentQuotaHost.replaceChildren();
    }

    function resetDetection(preserveIdentity = false) {
      detectionVersion++;
      detecting = false;
      candidate = null;
      clearCurrentQuota();
      if (confirmCurrent) {
        confirmCurrent.hidden = true;
        if (!preserveIdentity) {
          detectIdentity.textContent = "";
          detectIdentity.hidden = true;
        }
        detectStatus.textContent = preserveIdentity && !detectIdentity.hidden ? "等待重新核验当前登录…" : "";
      }
    }

    function paintCurrentQuota(observation, busy = false, revalidating = false) {
      if (!currentQuotaHost) return;
      currentQuotaHost.replaceChildren(quotaPanel({ label: desktop ? "本机当前登录" : "配对电脑当前登录" },
        () => detectCurrent(true, snapshot?.currentQuotaSupported === true), { current: true, observation, busy, revalidating }));
      currentQuotaHost.hidden = false;
    }

    async function detectCurrent(canRetry = true, nativeOnly = false) {
      if (!detectButton || !detectionSupported || !snapshot || !alive() ||
          pending || draft || observedLogin || detecting || readFailed || document.hidden) return;
      if (quotaInFlight) {
        detectionQueued = true;
        return;
      }
      detectionQueued = false;
      lastDetectionAt = Date.now();
      nextDetectionAt = lastDetectionAt + identityFailureDelay;
      lastDetectionKnown = false;
      // Only the current mounted, authorized selector may keep its own
      // recent verified result while a new check is in progress. Never carry
      // a quota across clients, registry revisions or disconnected sessions.
      const previous = currentQuotaSnapshot;
      const now = Date.now();
      const keepPrevious = nativeGrok() && previous?.clientId === clientId &&
        previous.revision === snapshot.revision &&
        previous.quota?.status === "observed" &&
        Number.isFinite(previous.quota.checkedAt) &&
        previous.quota.checkedAt <= now && now - previous.quota.checkedAt < currentQuotaFreshMs &&
        !quotaIsStale(previous.quota, now);
      resetDetection();
      const version = detectionVersion;
      const revision = snapshot.revision;
      const fresh = () => alive() && detectionVersion === version;
      let refreshAndRetry = false;
      const clearLoginBadge = () => {
        if (!codex() && snapshot && detectedId != null) {
          detectedId = null;
          display(snapshot);
        }
      };
      detecting = true;
      setPending(false);
      detectStatus.textContent = "正在检测当前登录账号…";
      if (nativeGrok()) {
        if (keepPrevious) {
          detectIdentity.textContent = "上次核验登录：" + previous.label;
          detectIdentity.hidden = false;
          paintCurrentQuota(previous.quota, true, true);
          const resetAt = Math.min(...quotaWindows(previous.quota).filter(w => Number.isFinite(w?.resetsAt))
            .map(w => w.resetsAt * 1000));
          currentQuotaTimer = setTimeout(() => {
            if (fresh() && detecting) {
              detectIdentity.hidden = true;
              paintCurrentQuota(null, true);
            }
          }, Math.max(0, Math.min(previous.quota.checkedAt + currentQuotaFreshMs, resetAt) - now));
        } else paintCurrentQuota(null, true);
      }
      try {
        const directQuota = !desktop || nativeOnly && nativeGrok();
        const result = await requestClient({ action: directQuota ? "readCurrentQuota" : "detectCurrent", revision });
        if (!fresh()) return;
        if (pending || draft || observedLogin) return;
        clearCurrentQuota();
        detectIdentity.hidden = true;
        if (directQuota && (result.clientId !== clientId || !["observedOnly", "unavailable"].includes(result.status))) {
          throw new Error("电脑未返回对应客户端的当前登录额度，请重新连接。");
        }
        if (snapshot?.revision !== revision || result.revision !== revision) {
          clearLoginBadge();
          refreshAndRetry = canRetry;
          detectStatus.textContent = "账号状态已变化，请重新检测。";
          return;
        }
        if (result.status !== "unavailable") {
          nextDetectionAt = Date.now() + identityRefreshDelay;
          lastDetectionKnown = true;
        }
        if (desktop && result.status === "available") {
          clearLoginBadge();
          await run({ action: "registerCurrent", candidateId: result.candidateId });
          return;
        }
        detectedId = result.currentId || null;
        display(snapshot);
        if (["registered", "ignored", "confirmBackup", "observedOnly"].includes(result.status) && result.label) {
          detectIdentity.textContent = "当前登录：" + result.label;
          detectIdentity.hidden = false;
        }
        if (result.status === "registered") {
          detectStatus.textContent = "已登记，无需手动添加。";
        } else if (result.status === "ignored" || result.status === "confirmBackup") {
          candidate = result;
          const restore = result.status === "ignored";
          const backup = !restore || snapshot.automatic;
          detectStatus.textContent = restore
            ? "此前已移除，目前仅显示登录身份，不会自动重新添加。"
            : "已自动识别当前登录。仅显示，不会擅自加入自动备用顺序。";
          confirmCurrent.textContent = backup ? "添加并加入备用顺序" : "重新添加";
          confirmCurrent.hidden = false;
        } else if (result.status === "observedOnly") {
          detectStatus.textContent = (result.message || "当前账号暂不可登记") + "；已保存账号和默认路由保持不变。";
          // Current native Grok usage stays outside the registered-account
          // list. It cannot be selected, routed, reordered or registered.
          if (currentQuotaHost && nativeGrok() && result.label &&
              ["observed", "unavailable"].includes(result.currentQuota?.status)) {
            if (result.currentQuota.status === "observed") {
              currentQuotaSnapshot = { clientId, revision, label: result.label, quota: result.currentQuota };
            }
            paintCurrentQuota(result.currentQuota);
          }
        } else {
          detectStatus.textContent = result.message || "暂时无法确认当前登录账号。";
        }
      } catch (err) {
        if (fresh()) {
          clearCurrentQuota();
          detectIdentity.hidden = true;
          const message = String(err?.message || err);
          if (!draft && !pending) clearLoginBadge();
          detectStatus.textContent = message;
          refreshAndRetry = canRetry && message.includes("账号列表已改变");
        }
      } finally {
        if (fresh()) {
          detecting = false;
          setPending(pending);
          scheduleQuota();
          if (refreshAndRetry && !draft && !pending && !observedLogin) {
            // An expired result must not be registered. Re-read once and probe
            // again using the new revision, never carrying a candidate forward.
            await run({ action: "list" }, true);
            if (fresh() && !readFailed) await detectCurrent(false, nativeOnly);
          }
        }
      }
    }

    function scheduleRefresh() {
      clearTimeout(timer);
      if (!alive() || draft || switchBusy) return;
      timer = setTimeout(() => run({ action: "list" }, true), observedLogin ? 1800 : 12000);
      scheduleQuota();
    }

    async function run(command, background = false) {
      if (!alive() || pending || (draft && command.action !== "reorder")) return;
      clearTimeout(timer);
      const write = command.action !== "list";
      if (write && !snapshot) return;
      const { action } = command;
      if (detectButton && action === "list" && !background) detectionQueued = true;
      if (detectButton && write) {
        const changesNativeLogin = action === "login" || clientId === "grok-bot" && action === "select";
        resetDetection(!changesNativeLogin && action !== "registerCurrent");
        if (changesNativeLogin) detectedId = null;
        if (action !== "registerCurrent") detectionQueued = true;
      }
      const version = ++readVersion;
      const fresh = () => alive() && readVersion === version;
      const focusBefore = document.activeElement;
      // A background read started before editing must not replace the draft's revision.
      const canDisplay = () => fresh() && !draft;
      if (!background) {
        if (write) {
          confirmRemoveId = null;
          removeError = null;
        }
        activeWrite = write;
        setPending(true);
        const messages = { alignDesktop: "正在核对桌面登录和目标账号…", select: "正在核对目标账号…", auto: "正在保存设置…",
          register: "正在核对登录身份…", registerCurrent: "正在核对并添加账号…",
          login: "正在打开官方登录…", reorder: "正在保存备用顺序…",
          remove: "正在删除账号登记…" };
        showStatus(messages[action] || "正在读取账号…", "pending");
      }
      try {
        const result = await requestClient(write ? { ...command, revision: command.revision ?? snapshot.revision } : command);
        if (!fresh()) return;
        if (action === "reorder") draft = null;
        if (!canDisplay()) return;
        if (action === "login") {
          if (loginState(result?.state ? result : { state: "pending" }) && !observedLogin) {
            const added = await requestClient({ action: "list" });
            if (canDisplay()) display(added);
          }
        } else if (action === "registerCurrent") {
          const updated = await requestClient({ action: "list" });
          if (!canDisplay()) return;
          detectedId = result.currentId;
          display(updated);
          const follows = codex() && !updated.silentDefaultId && updated.activeId === detectedId;
          detectIdentity.textContent = result.label ? "当前登录：" + result.label : "";
          detectIdentity.hidden = !result.label;
          detectStatus.textContent = "已添加「" + result.label + "」（自动识别）。" +
            (follows ? "新静默会话将跟随桌面账号。" : "");
        } else {
          const ageChanged = accountQuotaEnabled() && result?.revision === snapshot.revision && result?.accounts?.some(account => {
            const state = quotaView(account);
            if (state.observation?.status !== "observed") return false;
            const row = list.querySelector('[data-quota-account-id="' + CSS.escape(account.id) + '"]')?.closest(".linger-account-quota");
            return row?.dataset.stale !== String(state.failed || quotaIsStale(state.observation));
          });
          if (!background || !snapshot || ageChanged || JSON.stringify(snapshot) !== JSON.stringify(result)) {
            if (action === "select" || action === "alignDesktop") alignment = null;
            display(result, action === "select" || action === "alignDesktop");
          }
          else if (readFailed) showSnapshotStatus(result);
          if (desktop && canLogin() && action === "list" && (observedLogin || !background)) {
            await refreshLoginStatus(canDisplay);
          }
          if (action === "register") pathInput.value = "";
          if (action === "remove" && detectedId === command.id) detectedId = null;
          if (action === "reorder" && result.exhausted) showStatus("已保存备用账号顺序。 " + result.note, "warning");
        }
      } catch (err) {
        if (!fresh() || (background && draft)) return;
        let message = String(err?.message || err);
        if (!write) {
          if (detectButton) {
            resetDetection();
            detectedId = null;
            lastDetectionKnown = false;
            detectionQueued = true;
            detectStatus.textContent = "连接不可用，暂时无法核验当前登录。";
          }
          if (snapshot?.desktopAccount) {
            display({ ...snapshot, desktopAccount: null, activeId: snapshot.silentDefaultId ?? null });
          } else if (snapshot && detectButton) {
            display(snapshot);
          }
          readFailed = true;
        }
        if (write) {
          draft = null;
          // An interrupted Grok Bot select may already have reached the native
          // app. A recovery list alone cannot validate the old login badge.
          if (detectButton && clientId === "grok-bot" && action === "select") detectedId = null;
          const connectionFailed = connectionErrors.has(message);
          if (desktop && action === "login" && connectionFailed) {
            // The host may already be running the login. Keep polling if the
            // first attempt to recover its status also loses the connection.
            observedLogin = true;
            try {
              const state = await refreshLoginStatus(canDisplay);
              if (!fresh() || state === "pending" || state === "complete" || state === "failed") return;
            } catch {
              if (fresh()) {
                readFailed = true;
                showStatus(connectionErrors.get(message), "warning");
              }
              return;
            }
          }
          // The host may have saved a write even if its response was lost.
          try {
            const updated = await requestClient({ action: "list" });
            if (!fresh()) return;
            display(updated);
            if (connectionFailed) {
              showRecoveredWrite(command);
              return;
            }
          } catch (readError) {
            if (!fresh()) return;
            if (connectionFailed) message = String(readError?.message || readError);
            readFailed = true;
            confirmRemoveId = null;
            removeError = null;
            snapshot = null;
            list.replaceChildren();
            desktopStatus.hidden = true;
            count.textContent = "";
            automatic.checked = false;
            autoHelp.hidden = true;
            automatic.removeAttribute("aria-describedby");
            updateOperations();
            paintOrder();
          }
        }
        const displayMessage = connectionErrors.get(message) || {
          "auth 401": "手机连接已失效，请重新连接电脑。",
          "auth 403": "请先在电脑端开启手机同步。",
          unauthorized: "手机连接已失效，请重新连接电脑。",
          "mobile sync disabled": "请先在电脑端开启手机同步。",
          account_context_stopped: "电脑连接已变化，请重新打开客户端账号。",
        }[message] || message;
        if (fresh() && action === "remove" && snapshot?.accounts?.some(account => account.id === command.id)) {
          removeError = { id: command.id, message: displayMessage };
          display(snapshot);
        }
        if (fresh()) showStatus(displayMessage, "warning");
      } finally {
        if (fresh()) {
          setPending(false);
          if (!background && (document.activeElement === document.body || document.activeElement === focusBefore)) {
            if (action === "reorder") (adjust.hidden ? retry : adjust).focus({ preventScroll: true });
            else if (action === "select" || action === "alignDesktop") (list.querySelector(".is-current") || feedback).focus({ preventScroll: true });
            else if (action === "remove") {
              const rowAlert = removeError ? list.querySelector('[data-remove-error-id="' + CSS.escape(removeError.id) + '"]') : null;
              if (rowAlert) {
                rowAlert.focus({ preventScroll: true });
                rowAlert.scrollIntoView?.({ block: "nearest" });
              } else {
                (feedback.dataset.tone === "warning" ? feedback : retry).focus({ preventScroll: true });
              }
            }
            else if (surface.contains(focusBefore)) {
              const target = focusBefore.matches(":disabled") ? feedback : focusBefore;
              if (target !== feedback || feedback.textContent) target.focus({ preventScroll: true });
            }
          }
          scheduleRefresh();
          if (action === "list" && !readFailed && !document.hidden &&
              (detectionQueued || Date.now() >= nextDetectionAt)) void detectCurrent();
        }
      }
    }

    const onQuotaVisibility = () => {
      if (document.hidden) clearTimeout(quotaTimer);
      else {
        scheduleQuota();
        if (Date.now() >= nextDetectionAt) void detectCurrent();
      }
    };
    const onWindowFocus = () => {
      // A login may have changed while the user was in the native app. Recheck
      // after returning, with a cooldown to avoid repeated probes on focus churn.
      if (codex() && !switchBusy && switchNotice?.operation && ["unknown", "waiting_idle"].includes(switchNotice.operation.phase)) {
        void refreshSwitchStatus();
      }
      if (Date.now() >= nextDetectionAt || lastDetectionKnown && Date.now() - lastDetectionAt >= 30000) void detectCurrent();
    };
    document.addEventListener("visibilitychange", onQuotaVisibility);
    if (detectButton) window.addEventListener("focus", onWindowFocus);
    automatic.addEventListener("change", () => {
      const enabled = automatic.checked;
      automatic.checked = snapshot?.automatic === true;
      run({ action: "auto", enabled });
    });
    updateOperations();
    if (management) paintOrder();
    run({ action: "list" });
    return () => {
      disposed = true;
      clearCurrentQuota();
      clearTimeout(timer);
      clearTimeout(quotaTimer);
      clearTimeout(justSwitchedTimer);
      document.removeEventListener("visibilitychange", onQuotaVisibility);
      if (detectButton) window.removeEventListener("focus", onWindowFocus);
      picker?.dispose();
      surface.replaceChildren();
      surface.removeAttribute("aria-busy");
    };
  }

  function create({ request, desktop = false, focus }) {
    let currentDialog = null;

    function open(initialClient = "chatgpt") {
      if (currentDialog) return;
      const dialog = element("dialog", null, "linger-client-accounts");
      currentDialog = dialog;
      const title = element("h2", "静默会话账号");
      title.id = "linger-client-accounts-title";
      dialog.setAttribute("aria-labelledby", title.id);
      const header = element("header");
      const close = button(null, () => dialog.close(), "linger-account-close", "close");
      close.setAttribute("aria-label", "关闭");
      header.append(title, close);
      dialog.append(header);
      document.body.append(dialog);
      const dispose = mount(dialog, { request, desktop, initialClient });
      dialog.addEventListener("close", () => {
        dispose();
        dialog.remove();
        if (currentDialog === dialog) {
          currentDialog = null;
          focus?.();
        }
      }, { once: true });
      dialog.showModal();
    }

    return {
      appendButton(panel, clientId = "chatgpt") {
        panel.append(button("静默会话账号", () => open(clientId), "linger-client-accounts-entry"));
      },
      close() {
        if (currentDialog?.open) currentDialog.close();
      }
    };
  }

  window.lingerClientAccounts = {
    create,
    mountManagement(surface, request, desktop = false) {
      return mount(surface, { request, desktop, management: true });
    },
  };
})();
