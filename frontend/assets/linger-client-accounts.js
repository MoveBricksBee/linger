(function () {
  "use strict";

  const clients = [
    ["ChatGPT", "openai", "chatgpt"],
    ["Claude Code", "claude-color", "claude"],
    ["Grok CLI", "grok", "grok"],
    ["Kiro CLI", "kiro-color", "kiro"],
    ["Cursor", "cursor", "cursor"],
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

  function button(text, click, className, glyph) {
    const node = element("button", text, className);
    node.type = "button";
    if (glyph) node.prepend(icon(glyph));
    node.addEventListener("click", click);
    return node;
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

  function animateRows(list, positions) {
    if (!positions) return;
    for (const row of list.children) {
      const from = positions.get(row.dataset.rowId);
      if (from == null) continue;
      const offset = from - row.getBoundingClientRect().top;
      if (Math.abs(offset) >= 1) row.animate(
        [{ transform: `translateY(${offset}px)` }, { transform: "translateY(0)" }],
        { duration: 180, easing: "cubic-bezier(.2, .75, .25, 1)" }
      );
    }
  }

  function mount(surface, { request, desktop, management = false }) {
    const prefix = "linger-client-accounts-" + (++surfaceId) + "-";
    let clientId = "chatgpt";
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
    const autoTitle = element("span", "额度耗尽时自动切换");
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
      add = button("登录并添加账号", () => run({ action: "login" }), "linger-account-primary", "plus");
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

    let picker, scope, settings, detectButton, detectStatus, confirmCurrent;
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
      scope = element("p", "默认账号用于新建 Codex 普通静默会话。", "linger-account-scope");
      content.append(context, scope);

      const accounts = element("section", null, "linger-account-section");
      const listHead = element("header", null, "linger-account-section-head");
      const listHeading = element("h3", "已登记账号", "linger-account-list-heading");
      listHeading.append(count);
      listHead.append(listHeading, retry);
      accounts.append(listHead, desktopStatus);
      if (desktop) {
        const detection = element("div", null, "linger-account-detection");
        detectStatus = element("p", null, "linger-account-scope");
        detectStatus.setAttribute("aria-live", "polite");
        detectButton = button("重新检测", () => detectCurrent(), "linger-account-refresh");
        confirmCurrent = button("", () => {
          if (candidate) run({ action: "registerCurrent", candidateId: candidate.candidateId, confirmed: true });
        }, "linger-account-secondary");
        detectButton.hidden = confirmCurrent.hidden = true;
        detection.append(detectStatus, confirmCurrent);
        const listActions = element("div", null, "linger-account-list-actions");
        listActions.append(retry, detectButton);
        listHead.append(listActions);
        accounts.append(detection);
      }
      accounts.append(list, feedback);
      if (desktop) accounts.append(importPanel);
      content.append(accounts);

      settings = element("section", null, "linger-account-section");
      const preferences = element("div", null, "linger-account-preferences");
      preferences.append(autoLabel, orderPanel);
      settings.append(element("h3", "额度与切换", "linger-account-section-title"), preferences);
      content.append(settings);
      if (!desktop) content.append(element("p", "添加账号请在配对电脑上完成。", "linger-account-desktop-note"));
      surface.append(content);
    } else {
      const scope = element("p", "默认账号用于" + (desktop ? "这台电脑" : "配对电脑") +
        "新建的 Codex 普通静默会话。", "linger-account-scope");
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
    let detecting = false;
    let candidate = null;
    let detectedId = null;
    const alive = () => !disposed && surface.isConnected;
    const backups = () => snapshot?.accounts.filter(account => account.id !== snapshot.activeId) || [];
    const labelOf = account => account.label || account.id;
    const canAuto = () => snapshot?.capabilities?.automatic ?? codex();
    const canOrder = () => snapshot?.capabilities?.reorder ?? codex();
    const canLogin = () => snapshot?.capabilities?.login ?? (codex() || clientId === "claude");
    const canRegister = () => snapshot?.capabilities?.register ?? (codex() || clientId === "claude");
    const canSelect = () => snapshot?.capabilities?.manual !== false;
    const canRemove = () => desktop && management && (snapshot?.capabilities?.remove ?? codex());

    function updateOperations() {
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
      clientId = id;
      readVersion++;
      resetDetection();
      detectedId = null;
      detectionSupported = false;
      detectionQueued = Boolean(detectButton);
      snapshot = null;
      readFailed = false;
      observedLogin = false;
      list.replaceChildren();
      count.textContent = "";
      desktopStatus.hidden = true;
      automatic.checked = false;
      scope.textContent = codex() ? "默认账号用于新建 Codex 普通静默会话。"
        : "默认账号用于新建 " + nameOfClient() + " 会话，已有会话继续使用原账号。";
      if (pathInput) pathInput.value = "";
      updateOperations();
      setPending(false);
      run({ action: "list" });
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
      if (command.action === "select") {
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
        current = matches ? "账号登记已移除。" : "账号登记仍在列表。";
      } else {
        showStatus("电脑连接已恢复，请核对账号状态。", "warning");
        return;
      }
      showStatus([current, matches ? "" : "请核对后重试。", snapshot.exhausted ? snapshot.note : ""].filter(Boolean).join(" "),
        matches && !snapshot.exhausted ? "saved" : "warning");
    }

    function setPending(value) {
      pending = value;
      surface.setAttribute("aria-busy", String(value));
      const blocked = value || Boolean(draft);
      retry.disabled = blocked;
      if (add) add.disabled = blocked || !snapshot || observedLogin || !canLogin();
      if (usePath) usePath.disabled = blocked || !snapshot || !canRegister();
      if (detectButton) {
        detectButton.hidden = !detectionSupported;
        detectButton.disabled = blocked || !snapshot || detecting || observedLogin;
        confirmCurrent.disabled = blocked || !candidate || candidate.revision !== snapshot?.revision;
      }
      picker?.setDisabled(Boolean(draft) || (value && activeWrite));
      automatic.disabled = blocked || !snapshot || !canAuto() || (!snapshot.automatic && snapshot.accounts.length < 2);
      for (const action of list.querySelectorAll("button")) action.disabled = blocked || !canSelect();
      if (management) {
        adjust.disabled = value;
        saveOrder.disabled = value;
        cancelOrder.disabled = value;
        for (const action of orderList.querySelectorAll("button")) {
          action.disabled = value || action.dataset.boundary === "true";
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

    function display(result, animateSelection = false) {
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
      if (typeof result.currentDetection === "boolean") detectionSupported = result.currentDetection;
      if (candidate && candidate.revision !== result.revision) {
        candidate = null;
        confirmCurrent.hidden = true;
        detectStatus.textContent = "账号列表已变化，请重新检测。";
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
      snapshot = result;
      updateOperations();
      const active = result.accounts.find(account => account.id === result.activeId);
      const standby = backups();
      const login = codex() ? result.desktopAccount : null;
      const loggedIn = result.accounts.find(account => account.id === login?.id);
      const accounts = [...new Set([loggedIn, active, ...standby].filter(Boolean))];
      desktopStatus.hidden = !codex() || Boolean(login?.id);
      desktopStatus.textContent = login?.id ? "" : login
        ? (login.label ? "ChatGPT 桌面端当前登录 " + login.label + "（尚未登记）" : "ChatGPT 桌面端当前账号尚未登记")
        : "暂时无法确认 ChatGPT 桌面端当前账号";
      const rows = accounts.map(account => {
        const row = element("li");
        const selected = account.id === result.activeId;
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
        const action = selected ? element("span", codex() ? "静默会话默认" : "当前默认", "is-current")
          : button(codex() ? "设为静默默认" : "设为默认", () => run({ action: "select", id: account.id }), "linger-account-select");
        if (selected) {
          row.dataset.current = "true";
          if (changedSelection) row.classList.add("linger-account-current-enter");
          if (account === loggedIn) action.prepend(icon("check"));
          action.tabIndex = -1;
        } else {
          action.append(icon("next"));
          action.setAttribute("aria-label", (codex() ? "静默会话切换至 " : nameOfClient() + " 切换至 ") + label);
          action.dataset.accountId = account.id;
        }
        if (!selected && canRemove()) {
          const actions = element("div", null, "linger-account-row-actions");
          const remove = button("移除", () => run({ action: "remove", id: account.id }), "linger-account-remove");
          remove.setAttribute("aria-label", "移除账号登记 " + label);
          remove.dataset.removeAccountId = account.id;
          actions.append(action, remove);
          row.append(icon("user"), name, actions);
        } else {
          row.append(icon("user"), name, action);
        }
        return row;
      });
      if (!rows.length) {
        const empty = element("li", desktop ? "尚未添加账号" : "请先在电脑端添加账号", "linger-account-empty");
        empty.prepend(icon("user"));
        rows.push(empty);
      }
      const focus = list.contains(document.activeElement) ? document.activeElement : null;
      const focusKey = focus?.dataset.removeAccountId != null ? "data-remove-account-id" : "data-account-id";
      const focusedId = focus?.getAttribute(focusKey);
      list.replaceChildren(...rows);
      if (focusedId != null) {
        const replacement = list.querySelector('[' + focusKey + '="' + CSS.escape(focusedId) + '"]');
        (replacement || list.querySelector(".is-current") || retry).focus({ preventScroll: true });
      }
      count.textContent = result.accounts.length + " 个";
      automatic.checked = result.automatic === true;
      const waitingForAccount = automatic.checked && !active;
      autoHelp.textContent = waitingForAccount ? "选择默认账号后生效。" : "添加第二个账号后可启用。";
      autoHelp.hidden = !waitingForAccount && (result.accounts.length !== 1 || automatic.checked);
      if (autoHelp.hidden) automatic.removeAttribute("aria-describedby");
      else automatic.setAttribute("aria-describedby", autoHelp.id);
      showSnapshotStatus(result);
      paintOrder();
      setPending(pending);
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

    function resetDetection() {
      detectionVersion++;
      detecting = false;
      candidate = null;
      if (confirmCurrent) {
        confirmCurrent.hidden = true;
        detectStatus.textContent = "";
      }
    }

    async function detectCurrent(canRetry = true) {
      if (!detectButton || !detectionSupported || !snapshot || !alive() ||
          pending || draft || observedLogin || detecting) return;
      detectionQueued = false;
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
      try {
        const result = await requestClient({ action: "detectCurrent", revision });
        if (!fresh()) return;
        if (pending || draft || observedLogin) return;
        if (snapshot?.revision !== revision || result.revision !== revision) {
          clearLoginBadge();
          refreshAndRetry = canRetry;
          detectStatus.textContent = "账号状态已变化，请重新检测。";
          return;
        }
        if (result.status === "available") {
          await run({ action: "registerCurrent", candidateId: result.candidateId });
          return;
        }
        detectedId = result.currentId || null;
        display(snapshot);
        if (result.status === "registered") {
          detectStatus.textContent = "当前登录账号已登记。";
        } else if (result.status === "ignored" || result.status === "confirmBackup") {
          candidate = result;
          const restore = result.status === "ignored";
          const backup = !restore || snapshot.automatic;
          detectStatus.textContent = restore
            ? "「" + result.label + "」此前已移除。"
            : "已检测到「" + result.label + "」。添加后将加入备用顺序。";
          confirmCurrent.textContent = backup ? "添加并加入备用顺序" : "重新添加";
          confirmCurrent.hidden = false;
        } else {
          detectStatus.textContent = result.message || "暂时无法确认当前登录账号。";
        }
      } catch (err) {
        if (fresh()) {
          const message = String(err?.message || err);
          if (!draft && !pending) clearLoginBadge();
          detectStatus.textContent = message;
          refreshAndRetry = canRetry && message.includes("账号列表已改变");
        }
      } finally {
        if (fresh()) {
          detecting = false;
          setPending(pending);
          if (refreshAndRetry && !draft && !pending && !observedLogin) {
            // An expired result must not be registered. Re-read once and probe
            // again using the new revision, never carrying a candidate forward.
            await run({ action: "list" }, true);
            if (fresh() && !readFailed) await detectCurrent(false);
          }
        }
      }
    }

    function scheduleRefresh() {
      clearTimeout(timer);
      if (!alive() || draft) return;
      timer = setTimeout(() => run({ action: "list" }, true), observedLogin ? 1800 : 12000);
    }

    async function run(command, background = false) {
      if (!alive() || pending || (draft && command.action !== "reorder")) return;
      clearTimeout(timer);
      const write = command.action !== "list";
      if (write && !snapshot) return;
      const { action } = command;
      if (detectButton && write) resetDetection();
      const version = ++readVersion;
      const fresh = () => alive() && readVersion === version;
      const focusBefore = document.activeElement;
      // A background read started before editing must not replace the draft's revision.
      const canDisplay = () => fresh() && !draft;
      if (!background) {
        activeWrite = write;
        setPending(true);
        const messages = { select: "正在核对目标账号…", auto: "正在保存设置…",
          register: "正在核对登录身份…", registerCurrent: "正在核对并添加账号…",
          login: "正在打开官方登录…", reorder: "正在保存备用顺序…",
          remove: "正在移除账号登记…" };
        showStatus(messages[action] || "正在读取账号…", "pending");
      }
      try {
        const result = await requestClient(write ? { ...command, revision: snapshot.revision } : command);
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
          detectStatus.textContent = "已添加「" + result.label + "」。" +
            (follows ? "新静默会话将跟随桌面账号。" : "");
        } else {
          if (!background || !snapshot || JSON.stringify(snapshot) !== JSON.stringify(result)) {
            display(result, action === "select");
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
          if (snapshot?.desktopAccount) {
            display({ ...snapshot, desktopAccount: null, activeId: snapshot.silentDefaultId ?? null });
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
        if (fresh()) showStatus(connectionErrors.get(message) || {
          "auth 401": "手机连接已失效，请重新连接电脑。",
          "auth 403": "请先在电脑端开启手机同步。",
          unauthorized: "手机连接已失效，请重新连接电脑。",
          "mobile sync disabled": "请先在电脑端开启手机同步。",
          account_context_stopped: "电脑连接已变化，请重新打开客户端账号。",
        }[message] || message, "warning");
      } finally {
        if (fresh()) {
          setPending(false);
          if (!background && (document.activeElement === document.body || document.activeElement === focusBefore)) {
            if (action === "reorder") (adjust.hidden ? retry : adjust).focus({ preventScroll: true });
            else if (action === "select") (list.querySelector(".is-current") || feedback).focus({ preventScroll: true });
            else if (action === "remove") retry.focus({ preventScroll: true });
            else if (surface.contains(focusBefore)) {
              const target = focusBefore.matches(":disabled") ? feedback : focusBefore;
              if (target !== feedback || feedback.textContent) target.focus({ preventScroll: true });
            }
          }
          scheduleRefresh();
          if (action === "list" && !readFailed && detectionQueued) void detectCurrent();
        }
      }
    }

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
      clearTimeout(timer);
      picker?.dispose();
      surface.replaceChildren();
      surface.removeAttribute("aria-busy");
    };
  }

  function create({ request, desktop = false, focus }) {
    let currentDialog = null;

    function open() {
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
      const dispose = mount(dialog, { request, desktop });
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
      appendButton(panel) {
        panel.append(button("静默会话账号", open, "linger-client-accounts-entry"));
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
