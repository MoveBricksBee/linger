(function () {
  "use strict";

  const usageUrl = "https://chatgpt.com/codex/settings/usage";
  const waiting = new Set(["queued", "sending"]);
  const messages = {
    queued: "已受理，正在核对账号和卡片",
    sending: "正在使用所选重置卡",
    unknown: "这张卡的使用结果待核实",
    cancelled: "本次确认已失效，请刷新后重新选择",
    noCredit: "所选卡当前不可用，请查看最新卡片",
    nothingToReset: "当前额度无需重置，本次未用卡",
    unavailable: "当前客户端的用卡功能不可用",
  };

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = text;
    return node;
  }

  function button(text, click, main = false) {
    const node = el("button", main ? "linger-reset-button is-primary" : "linger-reset-button", text);
    node.type = "button";
    node.addEventListener("click", click);
    return node;
  }

  function windowName(minutes) {
    if (minutes === 10080) return "每周";
    if (minutes === 300) return "5 小时";
    if (minutes >= 28 * 1440 && minutes <= 31 * 1440) return "每月";
    if (minutes % 1440 === 0) return (minutes / 1440) + " 天";
    if (minutes % 60 === 0) return (minutes / 60) + " 小时";
    return minutes + " 分钟";
  }

  const asDate = new Intl.DateTimeFormat("zh-CN", { dateStyle: "medium", timeStyle: "short", hour12: false });
  const compactDate = new Intl.DateTimeFormat("zh-CN", {
    year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
  });
  function expiry(card, formatter = asDate) {
    const date = new Date(card.expiresAt * 1000);
    return Number.isFinite(card.expiresAt) && Number.isFinite(+date)
      ? formatter.format(date) + " 到期" : "未提供到期时间";
  }

  function cardTitle(card) {
    return card.title === "Full reset" ? "完整重置" : card.title || "重置卡";
  }

  function cardName(card) {
    return cardTitle(card) + (card.id ? " · " + card.id.slice(-6) : "");
  }

  const usageDate = new Intl.DateTimeFormat("zh-CN", {
    month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
  });

  function usageTime(label, milliseconds) {
    if (!Number.isFinite(milliseconds) || milliseconds <= 0) return null;
    const date = new Date(milliseconds);
    if (!Number.isFinite(+date)) return null;
    const time = el("time", "", (date.getFullYear() === new Date().getFullYear() ? usageDate : compactDate).format(date));
    time.dateTime = date.toISOString();
    const line = el("span", "", label + " ");
    line.append(time);
    return line;
  }

  function usagePercent(value) {
    if (value > 0 && value < .05) return "<0.1%";
    return Math.round(value * 10) / 10 + "%";
  }

  // The short and long subscription windows are independent. Preserve their
  // readings, but make a confirmed exhausted window visible in both surfaces.
  function usageNotice(snapshot = {}) {
    if (snapshot.authMode === "apiKey") return null;
    const periods = [snapshot.primary, snapshot.secondary];
    const exhausted = periods.map((period, index) => ({ period, index }))
      .filter(({ period }) => Number.isFinite(period?.usedPercent) && period.usedPercent >= 100);
    if (!exhausted.length && !snapshot.limitReason) return null;
    const labels = exhausted.map(({ period, index }) => period.windowDurationMins > 0
      ? windowName(period.windowDurationMins) : index === 0 ? "当前周期" : "长期周期");
    const credits = snapshot.rawLimits?.codex?.credits;
    const extra = !snapshot.limitReason && !snapshot.error && (credits?.unlimited === true || credits?.hasCredits === true);
    const stale = !!snapshot.error;
    const resetAt = exhausted.length && exhausted.every(({ period }) =>
      Number.isFinite(period.resetsAt) && period.resetsAt > 0)
        ? Math.max(...exhausted.map(({ period }) => period.resetsAt)) : null;
    const detail = labels.length ? labels.join("、") + "额度已耗尽" : "客户端报告额度限制";
    return {
      detail, resetAt, blocked: !stale && !extra, stale, extra,
      summary: stale ? "额度待刷新" : extra ? "订阅额度耗尽" : "额度受限",
      description: stale ? "上次读取：" + detail + "，当前状态待确认。"
        : detail + (extra ? "；检测到额外额度，实际可用性以客户端为准。" : "；其他周期即使仍有余额，也可能无法发送。"),
    };
  }

  function usageAlertIcon(size = 22) {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    for (const [key, value] of Object.entries({ viewBox: "0 0 22 22", width: size, height: size,
      "aria-hidden": "true", class: "linger-usage-alert-icon", fill: "none", stroke: "currentColor",
      "stroke-width": "1.75", "stroke-linecap": "round" })) svg.setAttribute(key, String(value));
    const circle = document.createElementNS(ns, "circle");
    circle.setAttribute("cx", "11"); circle.setAttribute("cy", "11"); circle.setAttribute("r", "8");
    const line = document.createElementNS(ns, "path");
    line.setAttribute("d", "M11 7v5 M11 15h.01");
    svg.appendChild(circle); svg.appendChild(line);
    return svg;
  }

  function renderUsageWindow({ label, usedPercent, detailLeft, resetsAtMs, resetText, restricted = false, ariaLabel }) {
    const used = typeof usedPercent === "number" && Number.isFinite(usedPercent)
      ? Math.max(0, Math.min(100, usedPercent)) : null;
    const remaining = used == null ? null : 100 - used;
    const value = remaining == null ? "—" : usagePercent(remaining);
    const row = el("li", "linger-usage-window");
    row.dataset.tone = used == null ? "unknown" : used >= 100 ? "full" : used >= 80 ? "low" : "normal";
    if (restricted && used != null && used < 100) row.dataset.restricted = "true";

    const headline = el("div", "linger-usage-window-header");
    const amount = el("span", "linger-usage-amount");
    amount.append(el("span", "", "剩余"), el("strong", "", value));
    headline.append(el("strong", "", label), amount);

    const meter = el("div", "linger-usage-meter");
    if (remaining != null) {
      meter.setAttribute("role", "meter");
      meter.setAttribute("aria-label", ariaLabel || (label + "剩余额度"));
      meter.setAttribute("aria-valuemin", "0");
      meter.setAttribute("aria-valuemax", "100");
      meter.setAttribute("aria-valuenow", String(remaining));
      meter.setAttribute("aria-valuetext", value);
      meter.style.setProperty("--usage-remaining", remaining + "%");
    } else {
      meter.setAttribute("aria-hidden", "true");
    }
    const details = el("div", "linger-usage-window-details");
    const leftText = detailLeft != null ? detailLeft
      : used == null ? "暂未取得用量" : "已用 " + usagePercent(used);
    let rightNode = null;
    if (Number.isFinite(resetsAtMs) && resetsAtMs > 0) {
      rightNode = resetsAtMs <= Date.now()
        ? el("span", "", "重置后等待刷新")
        : usageTime("重置于", resetsAtMs);
    }
    if (!rightNode) {
      rightNode = el("span", "", resetText || "暂无重置时间");
    }
    details.append(el("span", "", leftText), rightNode);
    row.append(headline, meter, details);
    return row;
  }

  function usageWindow(period, index, notice) {
    const duration = period.windowDurationMins;
    const label = duration > 0 ? windowName(duration) : index === 0 ? "当前周期" : "长期周期";
    return renderUsageWindow({
      label,
      usedPercent: period.usedPercent,
      resetsAtMs: Number.isFinite(period.resetsAt) && period.resetsAt > 0 ? period.resetsAt * 1000 : null,
      restricted: !!notice?.blocked,
    });
  }

  function renderProviderUsage(panel, spec = {}) {
    panel.classList.add("linger-chatgpt-usage-popover");
    const header = el("div", "linger-usage-header");
    const title = el("div", "linger-usage-title");
    title.append(el("strong", "", spec.title || "额度"));
    if (spec.plan) title.append(el("span", "linger-usage-plan", spec.plan));
    header.append(title);
    if (spec.account) header.append(el("p", "linger-usage-account", spec.account));
    panel.append(header);

    if (spec.alert) {
      const alert = el("div", "linger-usage-alert");
      alert.dataset.tone = spec.alert.tone || "warning";
      const body = el("div", "linger-usage-alert-copy");
      body.append(el("strong", "", spec.alert.summary || "额度受限"));
      if (spec.alert.description) body.append(el("span", "", spec.alert.description));
      if (Number.isFinite(spec.alert.resetAt) && spec.alert.resetAt > 0) {
        const reset = usageTime(spec.alert.resetAt * 1000 > Date.now() ? "预计恢复" : "重置后待刷新", spec.alert.resetAt * 1000);
        if (reset) body.append(reset);
      }
      alert.append(usageAlertIcon(19), body);
      panel.append(alert);
    }

    let renderedWindows = false;
    if (Array.isArray(spec.groups) && spec.groups.length) {
      const groupsWrap = el("div", "linger-usage-groups");
      spec.groups.forEach(group => {
        if (!group || !Array.isArray(group.windows) || !group.windows.length) return;
        const section = el("section", "linger-usage-group");
        if (group.label) section.append(el("h4", "linger-usage-group-title", group.label));
        const list = el("ul", "linger-usage-windows");
        group.windows.forEach(item => {
          list.append(renderUsageWindow({
            ...item,
            ariaLabel: (group.label ? group.label + " " : "") + item.label + "剩余额度",
          }));
        });
        section.append(list);
        groupsWrap.append(section);
      });
      if (groupsWrap.childElementCount) {
        panel.append(groupsWrap);
        renderedWindows = true;
      }
    } else if (Array.isArray(spec.windows) && spec.windows.length) {
      const list = el("ul", "linger-usage-windows");
      spec.windows.forEach(item => {
        if (item) list.append(renderUsageWindow(item));
      });
      if (list.childElementCount) {
        panel.append(list);
        renderedWindows = true;
      }
    }

    if (!renderedWindows) {
      panel.append(el("p", "linger-usage-message", spec.emptyMessage || "暂未取得额度数据"));
    }

    if (Array.isArray(spec.details) && spec.details.length) {
      const detailsWrap = el("div", "linger-usage-details-list");
      spec.details.forEach(([label, value]) => {
        const row = el("div", "linger-usage-detail-row");
        row.append(el("span", "", label), el("span", "", value));
        detailsWrap.append(row);
      });
      panel.append(detailsWrap);
    }

    if (Array.isArray(spec.notes)) {
      spec.notes.filter(Boolean).forEach(note => {
        panel.append(el("p", "linger-usage-note", note));
      });
    }

    if (!spec.hideUpdatedAt || spec.stale) {
      const metadata = el("div", "linger-usage-meta");
      if (!spec.hideUpdatedAt) {
        metadata.append(usageTime("更新于", spec.updatedAt) || el("span", "", "尚未更新"));
      }
      if (spec.stale && panel.querySelector('[role="meter"]')) {
        metadata.append(el("span", "linger-usage-stale", spec.staleText || "上次成功读取的数据"));
      }
      if (metadata.childElementCount) panel.append(metadata);
    }
    if (spec.error) panel.append(el("p", "linger-usage-error", spec.error));
  }

  function renderUsage(panel, snapshot = {}, { preview = false } = {}) {
    panel.classList.add("linger-chatgpt-usage-popover");
    const apiKey = snapshot.authMode === "apiKey";
    const header = el("div", "linger-usage-header");
    const title = el("div", "linger-usage-title");
    title.append(el("strong", "", "ChatGPT 额度"));
    const plan = apiKey ? "API Key" : snapshot.plan?.replace(/^./, first => first.toUpperCase());
    if (plan) title.append(el("span", "linger-usage-plan", plan));
    header.append(title);
    if (snapshot.email && !apiKey) header.append(el("p", "linger-usage-account", snapshot.email));

    const notice = usageNotice(snapshot);
    const periods = el("ul", "linger-usage-windows");
    if (!apiKey) [snapshot.primary, snapshot.secondary].forEach((period, index) => {
      if (period) periods.append(usageWindow(period, index, notice));
    });
    panel.append(header);
    if (notice) {
      const alert = el("div", "linger-usage-alert");
      alert.dataset.tone = notice.blocked ? "danger" : "warning";
      const body = el("div", "linger-usage-alert-copy");
      body.append(el("strong", "", notice.summary), el("span", "", notice.description));
      const reset = !notice.stale && notice.resetAt && usageTime(notice.resetAt * 1000 > Date.now() ? "预计恢复" : "重置后待刷新", notice.resetAt * 1000);
      if (reset) body.append(reset);
      alert.append(usageAlertIcon(19), body);
      panel.append(alert);
    }
    if (periods.childElementCount) panel.append(periods);
    else panel.append(el("p", "linger-usage-message", apiKey
      ? snapshot.quotaNote || "按量计费。客户端未提供订阅额度，请在服务商控制台查看用量。"
      : "暂未取得额度数据"));

    const metadata = el("div", "linger-usage-meta");
    metadata.append(usageTime("更新于", snapshot.updatedAt) || el("span", "", "尚未更新"));
    if (snapshot.error && periods.querySelector('[role="meter"]')) {
      metadata.append(el("span", "linger-usage-stale", "上次成功读取的数据"));
    }
    panel.append(metadata);
    if (snapshot.error) panel.append(el("p", "linger-usage-error", snapshot.error));

    if (preview && snapshot.authMode === "chatgpt") {
      const count = snapshot.rateLimitResetCredits?.availableCount;
      const cards = el("div", "linger-usage-preview-cards");
      cards.append(el("strong", "", "重置卡"),
        el("span", "", Number.isSafeInteger(count) ? count + " 张可用" : "暂无卡片信息"));
      panel.append(cards);
    }
  }

  function create({ request, focus, openUsage }) {
    const section = el("section", "linger-reset-section");
    section.setAttribute("aria-label", "重置卡");
    let snapshot = null;
    let accountKey = "";
    let generation = 0;
    let loaded = false;
    let reading = false;
    let refreshing = false;
    let blocked = false;
    let used = new Set();
    let receipt = null;
    let pendingId = "";
    let requestError = "";
    let dialog = null;
    let pollTimer;
    let viewKey = "";

    function call(action, args) {
      let timer;
      const timeout = new Promise((_, reject) => {
        timer = setTimeout(() => reject(Error("重置卡请求超时")), 12000);
      });
      return Promise.race([Promise.resolve().then(() => request(action, args)), timeout])
        .finally(() => clearTimeout(timer));
    }

    function update(value, binding = "") {
      const next = value?.authMode === "chatgpt" ? value : null;
      const newKey = next?.accountId ? JSON.stringify([binding, next.resetAccountTag, next.accountId, next.email]) : "";
      if (newKey !== accountKey) {
        generation++;
        clearTimeout(pollTimer);
        loaded = reading = refreshing = blocked = false;
        receipt = null;
        used = new Set();
        pendingId = requestError = "";
        dismiss();
      }
      if (next?.resetRevision !== snapshot?.resetRevision && dialog) dismiss();
      snapshot = next;
      accountKey = newKey;
      paint();
    }

    function show(parent) {
      if (!snapshot) return;
      parent.appendChild(section);
      paint();
      if (!loaded && accountKey) readStatus();
    }

    function scheduleStatus(delay = 1800) {
      clearTimeout(pollTimer);
      pollTimer = setTimeout(() => {
        if (accountKey && (section.isConnected || pendingId)) readStatus();
      }, delay);
    }

    async function readStatus() {
      if (!accountKey || reading) return;
      reading = true;
      const current = generation;
      try {
        const body = pendingId ? { requestId: pendingId } : {};
        const value = await call("status", body);
        if (current !== generation) return;
        loaded = true;
        requestError = "";
        blocked = value.blocked === true;
        used = new Set(value.usedCreditIds || []);
        receipt = value.receipt;
        if (receipt && receipt.status !== "prepared") {
          if (!waiting.has(receipt.status)) pendingId = "";
        }
      } catch {
        if (current !== generation) return;
        requestError = pendingId ? "暂时无法查询本次回执" : "暂时无法读取用卡状态";
      } finally {
        if (current === generation) {
          reading = false;
          paint();
          if (pendingId || blocked || (receipt?.status === "redeemed" && !receipt.changes?.length)) {
            scheduleStatus(receipt?.status === "redeemed" ? 5000 : 1800);
          } else if (section.isConnected) {
            scheduleStatus(8000);
          }
        }
      }
    }

    function dismiss() {
      if (!dialog) return;
      const { node, trigger } = dialog;
      dialog = null;
      node.close();
      node.remove();
      if (trigger?.isConnected && !trigger.disabled) trigger.focus({ preventScroll: true });
      else focus?.();
    }

    function cancel() {
      const id = dialog?.receipt?.requestId;
      dismiss();
      if (id && id === pendingId) pendingId = "";
      if (id) call("cancel", { requestId: id }).then(readStatus).catch(() => {});
    }

    function makeDialog(card, trigger) {
      const node = el("dialog", "linger-reset-dialog");
      const title = el("h2", "", "使用这张重置卡？");
      title.id = "linger-reset-confirm-title";
      node.setAttribute("aria-labelledby", title.id);
      const body = el("div", "linger-reset-dialog-body");
      const details = el("div", "linger-reset-review");
      const note = el("p", "linger-reset-impact", "适用额度由 ChatGPT 判定，下次自动重置时间可能变化。");
      note.id = "linger-reset-confirm-impact";
      node.setAttribute("aria-describedby", note.id);
      const feedback = el("p", "linger-reset-feedback");
      feedback.setAttribute("role", "status");
      body.append(title, details, note, feedback);

      const actions = el("div", "linger-reset-actions");
      const cancelButton = button("取消", cancel);
      const confirm = button("确认使用 1 张", () => {
        if (state === dialog && state.node.dataset.phase === "error") {
          verifySelection(state);
        } else if (state === dialog && state.receipt && !confirm.disabled) {
          submit("confirm", state.receipt);
        }
      }, true);
      actions.append(cancelButton, confirm);
      node.append(body, actions);
      const state = { node, details, feedback, cancelButton, confirm, card, trigger, receipt: null };
      setDialogPhase(state, "verifying", "正在核对账号和重置卡…");
      node.addEventListener("cancel", event => {
        event.preventDefault();
        if (!cancelButton.disabled) cancel();
      });
      document.body.appendChild(node);
      dialog = state;
      const windows = [snapshot.primary, snapshot.secondary].filter(Boolean)
        .map(window => ({ durationMinutes: window.windowDurationMins }));
      fillDialog(state, card, snapshot.email, null, windows);
      node.showModal();
      cancelButton.focus();
      return state;
    }

    function setDialogPhase(state, phase, feedback = "") {
      state.node.dataset.phase = phase;
      state.feedback.textContent = feedback;
      state.confirm.textContent = phase === "error" ? "重新核对" : phase === "submitting" ? "正在提交…" : "确认使用 1 张";
      state.confirm.disabled = phase === "verifying" || phase === "submitting";
      state.cancelButton.disabled = phase === "submitting";
    }

    function fillDialog(state, card, account, workspace, windows) {
      const ticket = el("div", "linger-reset-ticket");
      const icon = el("span", "linger-reset-ticket-icon");
      icon.setAttribute("aria-hidden", "true");
      icon.appendChild(el("span"));
      const summary = el("div", "linger-reset-ticket-summary");
      summary.append(el("strong", "", cardTitle(card)), el("span", "", expiry(card, compactDate)));
      ticket.append(icon, summary);
      if (card.id) {
        const serial = el("span", "linger-reset-ticket-serial");
        serial.append(el("span", "", "卡号尾段"), el("strong", "", card.id.slice(-6)));
        ticket.appendChild(serial);
      }
      const review = el("dl", "linger-reset-review-fields");
      const periods = [...new Set((windows || []).map(window => window.durationMinutes)
        .filter(minutes => Number.isFinite(minutes) && minutes > 0).map(windowName))];
      for (const [label, value] of [
        ["登录账号", account || "当前 ChatGPT 账号"],
        ["工作区", workspace],
        ["当前额度", periods.join("、")],
      ]) {
        if (!value) continue;
        const row = el("div", "linger-reset-review-row");
        row.append(el("dt", "", label), el("dd", "", value));
        review.appendChild(row);
      }
      state.details.replaceChildren(ticket);
      if (card.description) {
        state.details.appendChild(el("p", "linger-reset-credit-description", card.description));
      }
      state.details.appendChild(review);
    }

    function choose(card, trigger) {
      if (!snapshot?.resetRevision || blocked || dialog || pendingId) return;
      verifySelection(makeDialog(card, trigger));
    }

    async function verifySelection(state) {
      if (!snapshot?.resetRevision) return;
      setDialogPhase(state, "verifying", "正在核对账号和重置卡…");
      try {
        const draft = await call("prepare", { creditId: state.card.id, revision: snapshot.resetRevision });
        if (dialog !== state) return;
        if (draft.status !== "prepared" || draft.credit?.id !== state.card.id || !draft.requestId) {
          throw Error("重置卡已变化，请刷新");
        }
        state.receipt = draft;
        fillDialog(state, draft.credit, draft.displayName, draft.workspace, draft.windows);
        setDialogPhase(state, "ready");
      } catch (error) {
        if (dialog === state) setDialogPhase(state, "error", error?.message || String(error));
      }
    }

    async function submit(action, selection) {
      const current = generation;
      const id = selection.requestId;
      if (dialog) setDialogPhase(dialog, "submitting", "正在提交这张重置卡。");
      pendingId = id;
      blocked = true;
      requestError = "";
      paint();
      try {
        const result = await call(action, { requestId: id });
        if (generation !== current) return;
        if (result.requestId === id) {
          receipt = result;
          if (!waiting.has(result.status)) pendingId = "";
        }
      } catch {
        if (generation === current) requestError = "正在核对这次提交";
      } finally {
        if (generation === current) {
          dismiss();
          paint();
          readStatus();
          scheduleStatus();
        }
      }
    }

    async function refresh() {
      if (refreshing) return;
      refreshing = true;
      requestError = "";
      const current = generation;
      paint();
      try {
        await call("refresh", receipt?.status === "redeemed" ? { requestId: receipt.requestId } : {});
        if (generation === current) scheduleStatus(1000);
      } catch (error) {
        if (generation === current) requestError = error?.message || String(error);
      } finally {
        if (generation === current) {
          refreshing = false;
          paint();
        }
      }
    }

    function openSettings(event) {
      if (openUsage) {
        event.preventDefault();
        openUsage(usageUrl);
      }
    }

    function paint() {
      const wallet = snapshot?.rateLimitResetCredits;
      const count = wallet?.availableCount;
      const cards = wallet?.credits;
      const context = [accountKey, snapshot?.resetRevision, snapshot?.error, wallet, loaded, blocked,
        [...used], receipt, pendingId, refreshing, requestError];
      const key = JSON.stringify(context);
      if (key === viewKey) return;
      viewKey = key;
      const focused = section.contains(document.activeElement) ? document.activeElement.dataset.resetFocus : "";
      const header = el("div", "linger-reset-heading");
      header.append(el("strong", "", "重置卡"));
      if (Number.isSafeInteger(count)) header.append(el("span", "", count + " 张可用"));
      section.replaceChildren(header);
      const valid = Array.isArray(cards) && new Set(cards.map(card => card.id)).size === cards.length
        && cards.filter(card => card.status === "available").length <= count;
      if (!Number.isSafeInteger(count)) section.append(el("p", "linger-reset-note", "客户端暂未提供卡片信息"));
      else if (count === 0 && valid) section.append(el("p", "linger-reset-note", "暂无可用重置卡"));
      else if (!cards?.length) section.append(el("p", "linger-reset-note", count ? "暂未取得卡片明细" : "暂无可用重置卡"));
      else if (!valid) section.append(el("p", "linger-reset-note", "卡片明细已变化，请刷新"));
      if (snapshot?.error && wallet) section.append(el("p", "linger-reset-note", "上次读取的卡片"));
      if (cards?.length) {
        const list = el("ul", "linger-reset-list");
        for (const card of cards) {
          const done = used.has(card.id) || card.status === "redeemed";
          const expired = Number.isFinite(card.expiresAt) && card.expiresAt * 1000 <= Date.now();
          const available = !done && !expired && card.status === "available" && card.resetType === "codexRateLimits";
          const row = el("li", "linger-reset-row");
          const details = el("div", "linger-reset-card");
          details.append(el("strong", "", cardName(card)), el("span", "", expiry(card)));
          row.appendChild(details);
          if (available) {
            const chooseButton = button("使用", event => choose(card, event.currentTarget));
            chooseButton.setAttribute("aria-label", "使用 " + cardName(card) + "，" + expiry(card));
            chooseButton.dataset.resetFocus = card.id;
            chooseButton.disabled = !loaded || !snapshot?.resetRevision || !!snapshot?.error
              || blocked || !!pendingId || !valid || !count;
            row.appendChild(chooseButton);
          } else {
            row.appendChild(el("span", "linger-reset-note", done ? "已用" : expired ? "已过期"
              : card.status === "redeeming" ? "兑换中" : "暂不可用"));
          }
          list.appendChild(row);
        }
        section.appendChild(list);
      }
      if (receipt || pendingId || requestError || blocked) {
        const status = el("div", "linger-reset-status");
        status.setAttribute("aria-live", "polite");
        let message = messages[receipt?.status];
        if (receipt?.status === "redeemed") {
          message = receipt.changes?.length ? "已使用所选卡" : "已用卡，额度待同步";
        } else if (receipt?.status === "prepared" && pendingId) {
          message = "仍需确认这张卡";
        }
        status.append(el("p", "", message || requestError || "正在核对用卡回执"));
        if (receipt?.credit) status.append(el("p", "linger-reset-note", cardName(receipt.credit)));
        if (receipt?.changes?.length) {
          for (const change of receipt.changes) {
            const percent = value => Number(value.toFixed(1)) + "%";
            status.append(el("p", "", windowName(change.durationMinutes) + "剩余 "
              + percent(change.beforeRemaining) + " → " + percent(change.afterRemaining)));
          }
        }
        if (receipt?.status === "unknown") {
          const retry = button("重试这张卡", () => submit("retry", receipt));
          retry.disabled = !snapshot?.resetRevision || !!pendingId;
          retry.dataset.resetFocus = "retry";
          status.appendChild(retry);
        }
        if (receipt?.status === "prepared" && pendingId && snapshot?.resetRevision) {
          const resume = button("继续确认", event => {
            const state = makeDialog(receipt.credit, event.currentTarget);
            state.receipt = receipt;
            fillDialog(state, receipt.credit, receipt.displayName, receipt.workspace, receipt.windows);
            setDialogPhase(state, "ready");
          });
          resume.dataset.resetFocus = "resume";
          status.appendChild(resume);
        }
        section.appendChild(status);
      }
      const footer = el("div", "linger-reset-footer");
      const refreshButton = button(refreshing ? "正在刷新…" : "刷新", refresh);
      refreshButton.disabled = refreshing;
      refreshButton.dataset.resetFocus = "refresh";
      footer.append(refreshButton);
      const link = el("a", "", "ChatGPT 用量与重置历史");
      link.href = usageUrl;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      link.addEventListener("click", openSettings);
      footer.append(link);
      section.appendChild(footer);
      if (focused) {
        Array.from(section.querySelectorAll("[data-reset-focus]"))
          .find(candidate => candidate.dataset.resetFocus === focused)?.focus({ preventScroll: true });
      }
    }

    return { update, show };
  }

  window.lingerChatgptReset = { create, renderUsage, renderProviderUsage, usageNotice, usageAlertIcon };
})();
