// Shared CDP expression helpers. This factory is also exercised offline.
(() => {
  let pause = () => new Promise(resolve => setTimeout(resolve, 100));
  let teamOwner = '';
  const ownsWindow = () => !globalThis.__lingerTeamWindowLease?.owner || globalThis.__lingerTeamWindowLease.owner === teamOwner;
  let canChangeModel = () => ownsWindow();
  // Background/minimized Chromium windows can throttle timers to one minute.
  // A send's short CDP polls provide the clock without focusing that window.
  const setScheduler = control => {
    if (typeof control?.teamOwner === "string") teamOwner = control.teamOwner;
    if (typeof control?.pause === "function") pause = control.pause;
    if (typeof control?.canSubmit === "function") canChangeModel = () => ownsWindow() && control.canSubmit();
  };
  const deadline = Date.now() + 12000;
  const isVisible = (node, covered = false) => {
    if (!node || node.closest(covered ? "[data-app-shell-active-page='false']" : "[inert], [aria-hidden='true'], [data-app-shell-active-page='false']")) return false;
    const style = typeof getComputedStyle === "function" ? getComputedStyle(node) : null;
    if (style?.visibility === "hidden" || style?.visibility === "collapse") return false;
    const rect = node.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  };
  const visible = node => isVisible(node);
  const editable = node => visible(node) && !node.disabled && !node.readOnly &&
    (node.tagName === "TEXTAREA" || node.tagName === "INPUT" || node.isContentEditable);
  const textOf = node => {
    if (!node) return "";
    if (node.value != null) return String(node.value);
    if (node.classList?.contains("ProseMirror")) {
      // Decorations (including placeholder text) are DOM-only. The native
      // document is the authoritative draft and submission acknowledgement.
      const doc = node.pmViewDesc?.node;
      if (typeof doc?.textBetween === "function") return doc.textBetween(0, doc.content.size, "\n");
      // Chromium innerText inserts extra blank lines between <p> blocks. Read
      // the editor's actual lines, preserving intentional empty paragraphs and
      // hard breaks, so multiline prompts compare exactly without collapsing
      // meaningful whitespace or accepting a truncated insertion.
      const inline = child => {
        if (child.nodeType === 3) return child.nodeValue || "";
        if (child.tagName === "BR") return child.classList?.contains("ProseMirror-trailingBreak") ? "" : "\n";
        return Array.from(child.childNodes || [], inline).join("");
      };
      return Array.from(node.childNodes, inline).join("\n");
    }
    return String(node.innerText || "");
  };
  const labelOf = node => String(node.getAttribute("aria-label") || node.getAttribute("title") || node.innerText || "").trim();
  // Sidebar previews and onboarding coachmarks both use role=dialog without
  // aria-modal. The latter uses the same popover-content slot as other controls.
  const blockingDialogs = () => Array.from(document.querySelectorAll("[role='dialog'], [role='alertdialog']"))
    .filter(node => {
      if (!visible(node)) return false;
      const modality = node.getAttribute("aria-modal");
      if (modality === "false") return false;
      if (modality === "true" || node.getAttribute("role") !== "dialog") return true;
      const coachmark = node.getAttribute("data-slot") === "popover-content" && node.classList?.contains("bg-coachmark");
      return node.getAttribute("popover") !== "hint" && !coachmark;
    });
  const dialogOpen = () => blockingDialogs().length > 0;
  const findComposer = () => {
    for (const root of document.querySelectorAll("[data-codex-composer]")) {
      if (editable(root)) return root;
      const child = Array.from(root.querySelectorAll("textarea, [contenteditable='true']")).find(editable);
      if (child) return child;
    }
    return Array.from(document.querySelectorAll("textarea, [contenteditable='true']")).find(node =>
      editable(node) && /message|prompt|chat|ask|消息|询问|输入|提问/.test(
        (labelOf(node) + " " + (node.getAttribute("placeholder") || "") + " " + (node.getAttribute("data-testid") || "")).toLowerCase()));
  };
  const selectedRow = (covered = false) => Array.from(document.querySelectorAll("[data-app-action-sidebar-thread-selected='true']")).find(node => isVisible(node, covered));
  function* ancestors(node) {
    let fiber = node?.[Object.keys(node).find(key => key.startsWith("__reactFiber"))];
    for (let depth = 0; fiber && depth < 400; depth++, fiber = fiber.return) yield fiber.memoizedProps;
  }
  const conversationOf = row => {
    if (!row) return "";
    let fiber = row[Object.keys(row).find(key => key.startsWith("__reactFiber"))];
    for (let depth = 0; fiber && depth < 16; depth++, fiber = fiber.return) {
      const id = fiber.memoizedProps?.conversationId;
      if (typeof id === "string" && id) return id;
    }
    return "";
  };
  const matchesThread = (row, id) => {
    if (!row) return false;
    const local = row.getAttribute("data-app-action-sidebar-thread-id");
    return local === id || local === "local:" + id || local === "local:client-new-thread:" + id || conversationOf(row) === id;
  };
  const resolveThread = ({ threadId: requested }) => {
    const row = Array.from(document.querySelectorAll("[data-app-action-sidebar-thread-id]")).find(node => visible(node) && matchesThread(node, requested));
    const id = conversationOf(row) || (activeThreadMatches(requested) ? pageContext()?.conversationId : "");
    return id ? { ok: true, threadId: id } : { ok: false, reason: "thread-not-bound" };
  };
  const threadId = () => {
    const context = pageContext();
    if (context) return context.conversationId || context.clientThreadId || "";
    const row = selectedRow();
    return row ? conversationOf(row) || row.getAttribute("data-app-action-sidebar-thread-id") || "" : "";
  };
  const activeMain = (covered = false) => {
    const pages = Array.from(document.querySelectorAll("[data-codex-history-swipe-page], main")).filter(node => isVisible(node, covered));
    // The app has a full-window empty <main> before the conversation pages.
    // Selector unions retain document order, so find(visible) picks that shell.
    return pages.find(node => node.hasAttribute?.("data-codex-history-swipe-page")) || pages[0];
  };
  // The sidebar is paginated and can retain a stale highlight on the home
  // page. The mounted page's route context identifies the actual conversation,
  // including older threads whose rows have never been loaded in this window.
  const pageContext = (covered = false) => {
    for (const props of ancestors(activeMain(covered))) {
      if (typeof props?.value?.routeKind === "string") return props.value;
    }
    return null;
  };
  const sameThreadId = (actual, requested) => !!actual && !!requested &&
    (actual === requested || actual === "local:" + requested || requested === "local:" + actual ||
      actual === "local:client-new-thread:" + requested || requested === "local:client-new-thread:" + actual);
  const activeThreadMatches = (requested, covered = false) => {
    const context = pageContext(covered);
    if (!context) return matchesThread(selectedRow(covered), requested);
    if (!["local-thread", "client-local-thread"].includes(context.routeKind)) return false;
    const ids = [context.conversationId, context.clientThreadId].filter(Boolean);
    if (ids.some(id => sameThreadId(id, requested))) return true;
    const row = selectedRow(covered);
    return matchesThread(row, requested) && ids.some(id => matchesThread(row, id));
  };
  const usersOf = main => Array.from(main.querySelectorAll("[data-markdown-text-tone='user-message']"));
  const sourceItemId = item => {
    for (const id of [item?.searchItemId, item?.id]) if (typeof id === "string" && id) return id;
    return "";
  };
  const userItemId = node => {
    for (const props of ancestors(node)) {
      const item = props?.item;
      if (item?.type === "user-message" || item?.type === "UserMessage") return sourceItemId(item);
    }
    return "";
  };
  const finalAssistantItem = node => {
    // Commentary shares both the assistant Markdown style and, while live,
    // the final-assistant DOM wrapper. Read the message's own phase instead
    // of treating its position, text or generation state as an answer signal.
    for (const props of ancestors(node)) {
      const item = props?.item;
      if (item?.type === "assistant-message" || item?.type === "AgentMessage") {
        return item.phase === "final_answer" ? item : null;
      }
    }
    // Missing metadata can occur while React mounts. Wait for a typed answer;
    // importing unknown text here would persist progress as a chat reply.
    return null;
  };
  const normalized = text => String(text || "").replace(/\s+/g, " ").trim();
  // Keep the actual page, even when another chat becomes active. The desktop
  // retains hidden pages; document.querySelector('main') reads stale history.
  const targets = window.__lingerChatgptReplyTargets ||= new Map();
  const pageOwners = window.__lingerChatgptReplyPages ||= new WeakMap();
  const replyBoundary = previousUser => ({
    previousUserId: userItemId(previousUser),
    previousAssistantIds: new Set(Array.from(previousUser?.closest("[data-content-search-turn-key]")
      ?.querySelectorAll("[data-markdown-text-style='assistant-message']") || [])
      .map(node => sourceItemId(finalAssistantItem(node))).filter(Boolean)),
  });
  const bind = (ids, main, previousUser = null, boundary = replyBoundary(previousUser)) => {
    if (!main) return;
    const target = { main, previousUser, ...boundary };
    pageOwners.set(main, target);
    for (const id of ids) if (id) targets.set(id, target);
  };
  const targetOf = id => {
    const cached = targets.get(id);
    // React can reuse a connected page for a different conversation. An old
    // watcher must not read its answer, even if both prompts have identical text.
    if (cached?.main.isConnected && usersOf(cached.main).length &&
        (!pageOwners.has(cached.main) || pageOwners.get(cached.main) === cached)) return cached;
    if (id && !activeThreadMatches(id)) return null;
    const main = activeMain();
    // A renderer remount must retain the pre-send identity boundary, even
    // though its old DOM node no longer belongs to the mounted page.
    return main ? { ...cached, main, previousUser: cached?.previousUser || null } : null;
  };
  const until = async (read, attempts = 30) => {
    // Share a budget across navigation, input and binding so a slow new-chat
    // mount can take longer without exceeding the CDP 15-second timeout.
    for (let attempt = 0; attempt < attempts && Date.now() < deadline; attempt++) {
      const value = read();
      if (value) return value;
      await pause();
    }
    return null;
  };
  const fail = reason => {
    const result = { ok: false, reason };
    if (reason !== "native-dialog-open") return result;
    const dialogs = blockingDialogs();
    if (dialogs.length !== 1) return result;
    const dialog = dialogs[0];
    const labels = dialog.getAttribute("aria-labelledby")?.match(/\S+/g);
    const title = labels?.map(id => document.getElementById(id)?.textContent).join(" ").trim() ||
      dialog.getAttribute("aria-label") || dialog.querySelector?.("h1, h2, h3, [role='heading']")?.innerText;
    if (title) result.dialogTitle = normalized(title).slice(0, 96);
    return result;
  };
  // Selecting Ultra in Linger also selects the native Full access branch.
  // Only this exact dialog on the operation's own page is eligible. A covered
  // route may be read for identity; covered controls are never clicked.
  const resolveUltraAccess = async (effort, targetMatches, canProceed = () => true) => {
    if (!dialogOpen()) return "";
    if (effort !== "ultra") return "native-dialog-open";
    const guard = () => !canChangeModel() || !canProceed() ? "model-change-expired" :
      !targetMatches() ? "thread-not-active" : "";
    let reason = guard();
    if (reason) return reason;
    const dialogs = blockingDialogs();
    if (dialogs.length !== 1) return "native-dialog-open";
    const dialog = dialogs[0];
    const heading = dialog.querySelector?.("h1, h2, [role='heading']");
    const title = normalized(heading?.innerText || heading?.textContent);
    if (!/^(是否启用 Ultra 搭配完整访问权限[？?]|Enable Ultra (?:with|and) (?:Full|full) access\??)$/i.test(title)) return "native-dialog-open";
    const buttons = Array.from(dialog.querySelectorAll("button")).filter(node => visible(node) &&
      !node.disabled && node.getAttribute("aria-disabled") !== "true" &&
      /^(使用完整访问权限|Use full access)$/i.test(labelOf(node)));
    if (buttons.length !== 1) return "native-dialog-open";
    reason = guard();
    if (reason) return reason;
    buttons[0].click();
    await until(() => guard() || !dialogOpen());
    return guard() || (dialogOpen() ? "native-dialog-open" : "");
  };
  const homeComposer = box => !!box?.closest("[data-composer-placement='home'], [data-composer-utility-bar-variant='home']");
  const hasComposerAttachments = composer => !!composer?.closest("[data-composer-surface-variant], [data-codex-composer-root], form")
    ?.querySelector?.("[data-composer-attachments]")?.children.length;
  const imageEntries = surface => Array.from(surface.querySelectorAll("[data-composer-attachments] img"))
    .map(img => ({ img, node: img.closest("[role='button'][aria-label]") })).filter(entry => entry.node);
  const removeImages = entries => {
    for (const { node } of entries) {
      if (!node.isConnected) continue;
      const remove = Array.from(node.querySelectorAll("button")).find(button => /移除|删除|remove/i.test(labelOf(button)));
      if (remove) remove.click();
    }
  };
  const openThread = async requested => {
    if (!ownsWindow()) return fail("team-window-owned");
    if (!requested) return fail("no-thread");
    if (dialogOpen()) return fail("native-dialog-open");
    const ready = () => activeThreadMatches(requested) && findComposer() && !homeComposer(findComposer());
    const row = Array.from(document.querySelectorAll("[data-app-action-sidebar-thread-id]")).find(node =>
      visible(node) && matchesThread(node, requested));
    if (ready()) return { ok: true };
    let navigationError = false;
    if (row) row.click();
    else {
      // Only an exact persisted backend UUID can use the native local route.
      // Titles, prompt text and synthetic MCP/draft IDs are never destinations.
      const id = requested.replace(/^local:/, "");
      if (!/^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/i.test(id)) return fail("no-thread");
      let router;
      for (const props of ancestors(activeMain())) {
        const candidate = props?.value?.router || props?.router;
        if (typeof candidate?.navigate === "function") { router = candidate; break; }
      }
      if (!router) return fail("thread-navigation-unavailable");
      try {
        Promise.resolve(router.navigate("/local/" + id)).catch(() => { navigationError = true; });
      } catch (_) { return fail("thread-navigation-failed"); }
    }
    await pause();
    const opened = await until(() => navigationError || dialogOpen() || ready(), 80);
    if (dialogOpen()) return fail("native-dialog-open");
    if (!opened || navigationError) {
      return fail(activeThreadMatches(requested) && homeComposer(findComposer()) ? "thread-not-active" : "thread-not-ready");
    }
    return { ok: true };
  };
  // Use the editor's input path, including React's native value setter. Never
  // assign innerHTML: that would only change the DOM, not the saved draft.
  const writeComposer = (composer, text, html = null) => {
    composer.focus();
    if (composer.tagName === "TEXTAREA" || composer.tagName === "INPUT") {
      const prototype = composer.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      const setter = Object.getOwnPropertyDescriptor(prototype, "value")?.set;
      if (!setter) return false;
      setter.call(composer, text);
      composer.dispatchEvent(new Event("input", { bubbles: true }));
      return true;
    }
    const range = document.createRange();
    range.selectNodeContents(composer);
    const selection = window.getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    const command = html != null && text ? "insertHTML" : text ? "insertText" : "delete";
    if (!document.execCommand(command, false, command === "insertHTML" ? html : text)) return false;
    composer.dispatchEvent(new InputEvent("input", { bubbles: true, data: text, inputType: "insertReplacementText" }));
    return true;
  };
  const projectPath = value => {
    const raw = String(value || "").trim().replace(/\\/g, "/");
    const path = raw.replace(/\/+$/, "") || (raw.startsWith("/") ? "/" : "");
    return /^[a-z]:/i.test(path) || path.startsWith("//") ? path.toLowerCase() : path;
  };
  const projectOf = row => {
    const id = row.getAttribute("data-app-action-sidebar-project-id");
    for (const props of ancestors(row)) {
      const project = props?.project;
      const group = project?.group;
      if (project?.source === "codex" && group?.projectId === id && group.projectKind === "local") {
        return { id, cwd: group.path };
      }
    }
    return null;
  };
  const selectedProject = composer => {
    // The editor can live in a React portal; project selection belongs to its
    // native composer root, not to the editor's own Fiber ancestors.
    const root = composer?.closest("[data-codex-composer-root]");
    for (const props of ancestors(root)) {
      if (props?.selectedProject) return props.selectedProject;
    }
    return null;
  };
  const projectMatches = (composer, project) => {
    const selected = selectedProject(composer);
    if (selected?.type !== "local" || selected.projectId !== project.id) return false;
    // Also re-read the exact path in case the project was edited mid-send.
    return Array.from(document.querySelectorAll("[data-app-action-sidebar-project-row]"))
      .some(row => {
        const current = projectOf(row);
        return current?.id === project.id && projectPath(current.cwd) === projectPath(project.cwd);
      });
  };
  const create = async ({ allowDraft = false, cwd = "", canSubmit = () => true } = {}) => {
    const guard = () => !ownsWindow() ? "team-window-owned" :
      !canSubmit() ? "send-expired" : dialogOpen() ? "native-dialog-open" : "";
    let reason = guard();
    if (reason) return fail(reason);
    const api = window.__lingerChatgpt;
    if (!cwd && api && typeof api.create === "function") {
      const result = await api.create();
      if (!result || result.ok === false) return result || fail("create-rejected");
      // An API must explicitly identify a thread or acknowledge a ready draft.
      if (!result.threadId && !result.id && !(result.ok === true && result.draft === true)) return fail("create-unconfirmed");
      return { ...result, ok: true };
    }
    const previous = threadId();
    let project = null, projectButton = null;
    if (cwd) {
      const matches = Array.from(document.querySelectorAll("[data-app-action-sidebar-project-row]"))
        .filter(visible).map(row => ({ row, project: projectOf(row) }))
        .filter(entry => entry.project && projectPath(entry.project.cwd) === projectPath(cwd));
      // Never guess from a folder label: different roots can share its name.
      if (matches.length !== 1) return fail(matches.length ? "project-ambiguous" : "project-not-found");
      const entry = matches[0];
      project = entry.project;
      const label = entry.row.getAttribute("data-app-action-sidebar-project-label");
      projectButton = Array.from(entry.row.querySelectorAll("button")).find(node => visible(node) &&
        !node.disabled && node.getAttribute("aria-disabled") !== "true" &&
        ["在 " + label + " 中开始新聊天", "Start new chat in " + label].includes(labelOf(node)));
      if (!projectButton) return fail("project-create-unavailable");
    }
    const button = projectButton || Array.from(document.querySelectorAll("button, a, [role='button']")).find(node =>
      visible(node) && !node.disabled && node.getAttribute("aria-disabled") !== "true" &&
      /^(新聊天|新建聊天|新对话|新建对话|new chat|new conversation)$/i.test(labelOf(node)));
    if (!button) return fail("no-new-chat");
    button.click();
    // Let the navigation commit before observing the old editor.
    await pause();
    let composer = null, sawComposer = false;
    // Leave two seconds of the shared budget for input and submission.
    await until(() => {
      if (guard()) return true;
      const box = findComposer();
      const selected = threadId();
      // A mounted home composer is an explicit draft surface. The sidebar can
      // still highlight the previous conversation while the route commits.
      if (!box || !(homeComposer(box) || !selected || selected !== previous)) return false;
      sawComposer = true;
      // Project selection may replace the editor. Re-read the active editor
      // each poll instead of waiting on a detached instance from the first mount.
      if (project && (!homeComposer(box) || !projectMatches(box, project))) return false;
      composer = box;
      return true;
    }, 100);
    reason = guard();
    if (reason) return fail(reason);
    if (!composer && project && sawComposer) return fail("project-not-selected");
    if (!composer) return fail("new-chat-not-ready");
    if (!allowDraft && textOf(composer).trim()) return fail("composer-not-empty");
    const id = homeComposer(composer) ? "" : threadId();
    return { ok: true, threadId: id, draft: !id, title: "", ...(project ? { project } : {}) };
  };
  // Read the signed-in client's actual picker. Labels are the transport keys;
  // no hard-coded model list or account credentials leave the renderer.
  const modelChangeGuard = requested => {
    if (!canChangeModel()) return "model-change-expired";
    if (dialogOpen()) return "native-dialog-open";
    if (requested && !activeThreadMatches(requested)) return "thread-not-active";
    const composer = findComposer();
    if (!composer) return "no-control";
    if (requested && homeComposer(composer)) return "thread-not-active";
    if (textOf(composer).trim()) return "composer-not-empty";
    const stopping = Array.from(activeMain()?.querySelectorAll("button") || []).some(node =>
      visible(node) && !node.disabled && /^(停止|stop|停止生成|停止回复|stop generating|stop response)$/i.test(labelOf(node)));
    return stopping ? "thread-busy" : "";
  };
  const models = async ({ model = "", effort = "", serviceTier = "", readOnly = false, threadId: requested = "",
    composer: targetComposer = null, canApply = () => "", canProceed = () => true } = {}) => {
    if (!readOnly && !ownsWindow()) return fail("team-window-owned");
    if (readOnly && (model || effort || serviceTier)) return fail("read-only-picker");
    const guard = () => (!readOnly && dialogOpen() ? "native-dialog-open" : "") || canApply() || (requested ? modelChangeGuard(requested) : "");
    const targetPage = effort === "ultra" && !readOnly ? activeMain() : null;
    const targetMatches = () => requested ? activeThreadMatches(requested, true) :
      !!targetPage && activeMain(true) === targetPage && (!targetComposer || targetComposer.isConnected !== false);
    const waitApplied = async (check, failure) => {
      for (let attempt = 0; attempt < 30 && Date.now() < deadline; attempt++) {
        const reason = await resolveUltraAccess(effort, targetMatches, canProceed) || guard();
        if (reason) return reason;
        if (check()) return "";
        await pause();
      }
      return guard() || failure;
    };
    const root = targetComposer?.closest("[data-codex-composer-root]");
    const findTrigger = () => Array.from(document.querySelectorAll("[data-codex-intelligence-trigger], [data-composer-navigation-target='reasoning']"))
      .find(node => visible(node) && !node.disabled && (!root || node.closest("[data-codex-composer-root]") === root));
    let reason = guard();
    if (reason) return fail(reason);
    let trigger = findTrigger();
    // A project home editor mounts before its model controls. Wait within the
    // send's existing deadline, using the CDP scheduler even when minimized.
    if (!trigger && !readOnly) await until(() => guard() || (trigger = findTrigger()), 80);
    reason = guard();
    if (reason) return fail(reason);
    if (!trigger) return fail("no-model-picker");
    // Read only the picker component's public props, never the surrounding
    // conversation/store. Re-read after every commit because React replaces them.
    const pickerProps = () => {
      // React can replace the button while initializing the new project.
      trigger = findTrigger();
      if (!trigger) return null;
      let fiber = trigger[Object.keys(trigger).find(key => key.startsWith("__reactFiber"))];
      let catalog, controls, intl;
      // New native menus wrap the picker in additional tooltip/menu providers
      // (controls at depth 41, catalog at 42). Stay on this trigger's ancestry.
      for (let depth = 0; fiber && depth < 80; depth++, fiber = fiber.return) {
        const props = fiber.memoizedProps;
        if (!catalog && Array.isArray(props?.models) && Array.isArray(props?.modelOptions)) catalog = props;
        if (!controls && Array.isArray(props?.powerSelections) && typeof props?.onSelectPower === "function") controls = props;
        for (let context = fiber.dependencies?.firstContext; !intl && context; context = context.next) {
          if (typeof context.memoizedValue?.formatMessage === "function") intl = context.memoizedValue;
        }
      }
      return catalog && controls ? { catalog, controls, intl } : null;
    };
    const effortLabels = () => Object.fromEntries(Array.from(trigger.querySelectorAll("[data-reasoning-effort]"))
      .map(node => [node.getAttribute("data-reasoning-effort"), node.textContent.trim()]));
    const tierId = value => value == null ? "standard" : value;
    const messageText = (value, intl, depth = 0) => {
      if (typeof value === "string") return value;
      if (!value || depth > 3) return "";
      if (Array.isArray(value)) return value.map(item => messageText(item, intl, depth + 1)).join("");
      if (typeof value.defaultMessage === "string" || typeof value.id === "string") {
        try { if (intl) return intl.formatMessage(value); } catch {}
        return value.defaultMessage || "";
      }
      return value.props ? messageText(value.props.displayName || value.props.children ||
        (value.props.defaultMessage ? value.props : null), intl, depth + 1) : "";
    };
    const unavailable = option => option.disabled || option.isDisabled || option.isLocked || option.disabledReason;
    const sameLabel = (a, b) => a.replace(/[\s-]+/g, "").toLowerCase() === b.replace(/[\s-]+/g, "").toLowerCase();
    const metadata = () => {
      const props = pickerProps();
      if (!props) return null;
      const { catalog, controls, intl } = props;
      const labels = effortLabels();
      const standard = controls.serviceTierOptions?.find(tier => tierId(tier.value) === "standard" && !unavailable(tier));
      const nativeTierLabel = tier => {
        const native = controls.serviceTierOptions?.find(option => tierId(option.value) === tier.id);
        if (native) return messageText(native.label, intl) || tier.name || tier.id;
        // Only use message IDs actually present in this client's locale table.
        const id = typeof tier.name === "string" ? `serviceTier.${tier.name.toLowerCase()}.label` : "";
        return id && intl?.messages && Object.hasOwn(intl.messages, id)
          ? intl.formatMessage({ id }) : messageText(tier.name, intl) || tier.id;
      };
      const rows = catalog.modelOptions.filter(option => {
        const access = controls.modelListConfig?.options?.find(item => item.id === option.model?.id);
        return option.model && !option.disabledReason && !option.model.hidden && !access?.isLocked && !access?.disabled;
      }).map(option => {
        const item = option.model;
        const selections = controls.powerSelections.filter(selection => selection.model === item.id);
        const supported = item.supportedReasoningEfforts || [];
        const ordered = selections.length ? selections.map(selection => supported.find(entry => entry.reasoningEffort === selection.reasoningEffort)).filter(Boolean) : supported;
        const efforts = ordered.filter(entry =>
          !unavailable(entry) && (item.id !== catalog.model || !controls.powerSelectionDisabled) &&
          (!selections.length || selections.some(selection => selection.reasoningEffort === entry.reasoningEffort && !unavailable(selection))))
          .map(entry => ({
          id: entry.reasoningEffort, label: labels[entry.reasoningEffort] || messageText(entry.label || entry.name, intl) || entry.reasoningEffort,
          description: messageText(entry.description, intl),
          default: entry.reasoningEffort === item.defaultReasoningEffort,
        }));
        // Catalog tier descriptions can describe a stale usage multiplier. The
        // current model's live picker owns speedMultiplier and its UI messages.
        // Other models have no observed speed until their picker is selected.
        const liveTiers = item.id === catalog.model && Array.isArray(controls.serviceTierOptions);
        const tiers = liveTiers ? (controls.serviceTierOptionsLoading || controls.serviceTierSelectionDisabled || controls.serviceTierDisabled ? [] :
          controls.serviceTierOptions.filter(tier => !unavailable(tier)).map(tier => {
            const speed = Number(tier.speedMultiplier);
            return { value: tierId(tier.value),
              label: messageText(tier.label, intl) || tierId(tier.value),
              description: messageText(tier.description, intl),
              default: tierId(tier.value) === tierId(item.defaultServiceTier),
              ...(Number.isFinite(speed) && speed > 0 ? { speedMultiplier: speed } : {}) };
          })) : [...(Object.hasOwn(item, "defaultServiceTier") && standard
            ? [{ value: "standard", label: messageText(standard.label, intl) || "standard", default: item.defaultServiceTier == null }] : []),
            ...(item.serviceTiers || []).filter(tier => !unavailable(tier)).map(tier => ({
            value: tier.id, label: nativeTierLabel(tier), default: tier.id === item.defaultServiceTier,
          }))];
        const access = controls.modelListConfig?.options?.find(access => access.id === item.id);
        return { id: item.id, label: messageText(access?.label, intl) || item.displayName || item.id, efforts,
          params: tiers.length ? [{ id: "serviceTier", name: "速度", values: tiers }] : [] };
      });
      if (typeof catalog.onSelectDefault === "function" && !controls.modelListConfig?.defaultOption?.disabled) {
        rows.unshift({ id: "default", label: messageText(controls.modelListConfig?.defaultOption?.label, intl) || "default", efforts: [], params: [] });
      }
      // Preserve legacy label keys in saved preferences and accept them on send.
      return { props, rows, labels, current: controls.isExplicitModelSelection === false ? "default" : catalog.model, effort: catalog.reasoningEffort || "",
        serviceTier: tierId(controls.selectedServiceTier) };
    };
    let state = metadata();
    if (!state && targetComposer && !readOnly) {
      await until(() => guard() || (state = metadata()));
      reason = guard();
      if (reason) return fail(reason);
    }
    if (state) {
      const row = model ? state.rows.find(row => row.id === model || row.label === model ||
        sameLabel(row.label, model)) : state.rows.find(row => row.id === state.current);
      if (!row && (model || effort || serviceTier)) return fail("unknown-model");
      if (model && row.id !== state.current) {
        const reason = guard();
        if (reason) return fail(reason);
        if (state.props.catalog.modelOptionsDisabled || state.props.controls.modelSelectionDisabled) return fail("model-controls-unavailable");
        if (row.id === "default") state.props.catalog.onSelectDefault();
        else {
          if (typeof state.props.catalog.onSelectModel !== "function") return fail("model-controls-unavailable");
          state.props.catalog.onSelectModel(row.id);
        }
        const error = await waitApplied(() => metadata()?.current === row.id, "model-not-applied");
        if (error) return fail(error);
      }
      if (effort) {
        const fresh = metadata();
        if (!fresh) return fail("model-controls-unavailable");
        const selection = fresh.props.controls.powerSelections.find(item => item.model === row.id && item.reasoningEffort === effort && !unavailable(item));
        if (!selection || fresh.props.controls.powerSelectionDisabled) return fail("unknown-effort");
        const reason = guard();
        if (reason) return fail(reason);
        if (fresh.effort !== effort || effort === "ultra") {
          fresh.props.controls.onSelectPower(selection);
          await pause();
        }
        const error = await waitApplied(() => metadata()?.effort === effort, "effort-not-applied");
        if (error) return fail(error);
      }
      if (serviceTier) {
        // Power/model commits rehydrate the speed options asynchronously. A
        // committed effort is not proof the next control has finished loading.
        const ready = await waitApplied(() => {
          const next = metadata();
          return next && !next.props.controls.serviceTierOptionsLoading;
        }, "unknown-service-tier");
        if (ready) return fail(ready);
        const fresh = metadata();
        if (!fresh) return fail("model-controls-unavailable");
        const option = fresh.props.controls.serviceTierOptions?.find(item => tierId(item.value) === serviceTier);
        if (!option || unavailable(option) || fresh.props.controls.serviceTierOptionsLoading ||
            fresh.props.controls.serviceTierSelectionDisabled || fresh.props.controls.serviceTierDisabled ||
            typeof fresh.props.controls.onSelectServiceTier !== "function") return fail("unknown-service-tier");
        const reason = guard();
        if (reason) return fail(reason);
        if (fresh.serviceTier !== serviceTier) fresh.props.controls.onSelectServiceTier(option.value);
        const error = await waitApplied(() => metadata()?.serviceTier === serviceTier, "service-tier-not-applied");
        if (error) return fail(error);
      }
      const next = metadata();
      if (!next) return fail("model-controls-unavailable");
      const reason = guard();
      if (reason) return fail(reason);
      // A later setting can coerce an earlier one (for example fast + maximum
      // power). Never submit unless the complete requested combination survived.
      if ((model && next.current !== row.id) || (effort && next.effort !== effort) ||
          (serviceTier && next.serviceTier !== serviceTier)) return fail("model-options-not-applied");
      const composer = findComposer();
      const active = !homeComposer(composer);
      return { ok: true, engine: "chatgpt", model: next.current, effort: next.effort,
        serviceTier: next.serviceTier, models: next.rows, source: "desktop", sourceRevision: 2,
        effortLabels: next.labels,
        observedAt: Date.now(), threadId: active ? threadId() : "",
        localThreadId: active ? selectedRow()?.getAttribute("data-app-action-sidebar-thread-id") || "" : "",
        modelSelectionDisabled: !!(next.props.catalog.modelOptionsDisabled || next.props.controls.modelSelectionDisabled) };
    }
    if (!trigger) return fail("no-model-picker");
    if (readOnly || effort || serviceTier) return fail("model-controls-unavailable");
    const menuOf = () => Array.from(document.querySelectorAll("[role='menu']"))
      .find(node => visible(node) && node.getAttribute("aria-labelledby") === trigger.id);
    const open = async () => {
      if (!menuOf()) trigger.click();
      const menu = await until(menuOf);
      if (!menu) return null;
      const toggle = menu.querySelector("[data-model-picker-view-toggle]");
      if (toggle && visible(toggle)) {
        toggle.click();
        await pause();
      }
      return menu;
    };
    const rowsOf = menu => Array.from(menu.querySelectorAll("[role='menuitemradio']"))
      .filter(node => visible(node) && node.getAttribute("aria-disabled") !== "true" &&
        !node.hasAttribute("aria-describedby"));
    const nameOf = node => String(node.innerText || node.textContent || "").trim().split("\n")[0].trim();
    try {
      let menu = await open();
      if (!menu) return fail("model-picker-not-ready");
      let rows = rowsOf(menu);
      if (model) {
        const target = rows.find(node => nameOf(node) === model);
        if (!target) return fail("unknown-model");
        if (target.getAttribute("aria-checked") !== "true") {
          const reason = guard();
          if (reason) return fail(reason);
          target.click();
          await pause();
          menu = await open();
          if (!menu) return fail("model-picker-not-ready");
          rows = await until(() => {
            const next = rowsOf(menu);
            return next.some(node => nameOf(node) === model && node.getAttribute("aria-checked") === "true") ? next : null;
          });
          if (!rows) return fail("model-not-applied");
        }
      }
      const current = rows.find(node => node.getAttribute("aria-checked") === "true");
      return { ok: true, engine: "chatgpt", model: current ? nameOf(current) : "",
        models: rows.map(node => ({ id: nameOf(node), label: nameOf(node), efforts: [] })) };
    } finally {
      const menu = menuOf();
      if (menu) menu.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", code: "Escape", bubbles: true }));
    }
  };
  const applyModelOptions = async ({ threadId: requested, model = "", effort = "", serviceTier = "" }) => {
    if (!ownsWindow()) return fail("team-window-owned");
    if (!requested) return fail("no-thread");
    const permissionReason = await resolveUltraAccess(effort, () => activeThreadMatches(requested, true));
    if (permissionReason) return fail(permissionReason);
    // A settings request must never stop a reply or consume a typed draft.
    const reason = modelChangeGuard("");
    if (reason) return fail(reason);
    const opened = await openThread(requested);
    if (!opened.ok) return opened;
    const targetReason = modelChangeGuard(requested);
    if (targetReason) return fail(targetReason);
    return models({ model, effort, serviceTier, threadId: requested, composer: findComposer() });
  };
  const prepareModelChange = async ({ threadId: requested, effort = "", canSubmit = () => true }) => {
    if (!ownsWindow()) return fail("team-window-owned");
    if (!requested) return fail("no-thread");
    const permissionReason = await resolveUltraAccess(effort, () => activeThreadMatches(requested, true), canSubmit);
    if (permissionReason) return fail(permissionReason);
    const opened = await openThread(requested);
    if (!opened.ok) return opened;
    // Stopping this exact turn does not consume its draft. send() preserves
    // that draft while applying the new model and submitting the next prompt.
    if (hasComposerAttachments(findComposer())) return fail("composer-has-attachments");
    const stopButton = () => {
      if (!activeThreadMatches(requested)) return null;
      return Array.from(activeMain()?.querySelectorAll("button") || []).find(node =>
        !node.disabled && /^(停止|stop|停止生成|停止回复|stop generating|stop response)$/i.test(labelOf(node)));
    };
    const button = stopButton();
    if (!canSubmit()) return fail("send-expired");
    if (button) button.click();
    if (!await until(() => activeThreadMatches(requested) && findComposer() && !stopButton())) return fail("model-change-not-stopped");
    return { ok: true };
  };
  const send = async ({ threadId: requested, text, images = [], phone, focus, cwd = "", model = "", effort = "", serviceTier = "", canSubmit = () => true, onSubmissionStarted = () => {}, onSubmitted = () => {} }) => {
    if (!ownsWindow()) return fail("team-window-owned");
    const originalCanSubmit = canSubmit; canSubmit = () => ownsWindow() && originalCanSubmit();
    if (!canSubmit()) return fail("send-expired");
    const permissionReason = await resolveUltraAccess(effort,
      () => focus === "thread" && !!requested && activeThreadMatches(requested, true), canSubmit);
    if (permissionReason) return fail(permissionReason);
    if (!canSubmit()) return fail("send-expired");
    if (dialogOpen()) return fail("native-dialog-open");
    text = String(text || "").replace(/\r\n?/g, "\n");
    const lifecycle = window.__lingerLifecycle;
    const lifecycleStart = lifecycle?.seq || 0;
    const closedDuringSend = () => focus === "thread" && (lifecycle?.closed.get(requested) || 0) > lifecycleStart;
    const api = window.__lingerChatgpt;
    if (!(focus === "new" && cwd) && !images.length && api && typeof api.send === "function") {
      const previousMain = targetOf(requested)?.main;
      const previousUser = previousMain ? usersOf(previousMain).at(-1) : null;
      const boundary = replyBoundary(previousUser);
      try {
        // This call can outlive CDP cancellation. Until its explicit receipt
        // arrives, neither success nor a definitely unsent failure is known.
        onSubmissionStarted();
        const result = await api.send({ threadId: requested, text, phone, model, effort, serviceTier });
        if (result && result.ok === false) return result;
        if (result?.ok !== true) return fail("delivery-unknown");
        const accepted = { ok: true, how: "by-id", threadId: result?.threadId || result?.id || requested };
        if (typeof accepted.threadId !== "string" || !accepted.threadId) return fail("delivery-unknown");
        // By-id acceptance can precede the new user item mounting. Capture
        // the old item before dispatch, just as the composer path does.
        bind([requested, accepted.threadId], previousMain, previousUser, boundary);
        onSubmitted(accepted);
        return accepted;
      } catch (_) {
        return fail("delivery-unknown");
      }
    }
    // Phone sends must identify a fresh draft or an exact native thread.
    // They use the same serialized, validated navigation as desktop sends.
    if (phone && (!requested || !["new", "thread"].includes(focus))) return fail("no-by-id");
    const previousThread = threadId();
    let project = null;
    if (focus === "new") {
      const created = await create({ allowDraft: true, cwd, canSubmit });
      if (!created.ok) return created;
      project = created.project || null;
    } else if (focus === "thread" && requested) {
      const opened = await openThread(requested);
      if (!opened.ok) return opened;
    }
    const composer = await until(findComposer);
    if (!composer) return fail("no-control");
    if (!canSubmit()) return fail("send-expired");
    if (focus === "thread" && (!activeThreadMatches(requested) || homeComposer(composer))) return fail("thread-not-active");
    const original = { text: textOf(composer), html: composer.innerHTML ?? null };
    const preserve = !!original.text.trim() && original.text !== text;
    const surface = composer.closest("[data-composer-surface-variant], [data-codex-composer-root], form");
    if (!surface) return fail("no-composer-surface");
    // The native composer replaces Send with Stop/Queue while its owner is
    // running. That is a busy thread, not a missing editor. Queue is not an
    // acceptance receipt: retain the message in Linger's durable outbox.
    const composerBusy = () => Array.from(surface.querySelectorAll("button")).some(node =>
      visible(node) && !node.disabled && node.getAttribute("aria-disabled") !== "true" &&
      (/^(停止|stop|停止生成|停止回复|stop generating|stop response)$/i.test(labelOf(node)) ||
       /排队|队列|queue|enqueue/i.test(labelOf(node))));
    if (composerBusy()) return fail("thread-busy");
    // Attachments belong to native composer state outside the text editor.
    // Never accidentally submit them with a different phone/desktop prompt.
    if (hasComposerAttachments(composer)) return fail("composer-has-attachments");
    const draftKey = focus === "new" ? "home" : requested || previousThread;
    const backups = window.__lingerChatgptDraftBackups ||= new Map();
    if (preserve) backups.set(draftKey, original);
    let staged = null, submitted = false, bound = "", stagedImages = [], pastedImages = false;
    const ownImages = () => imageEntries(surface).filter(({ node }) => images.some(image =>
      node.getAttribute("aria-label") === (image.name || "image.png")));
    const sameTarget = (box = composer) => findComposer() === box && (focus === "thread"
      ? activeThreadMatches(requested) && !homeComposer(box)
      : focus === "new" ? submitted ? !!bound && activeThreadMatches(bound) : homeComposer(box) || !threadId()
      : threadId() === previousThread);
    // A modal can open after input, image decoding, or a button-readiness wait.
    // Latch the first invalid state so a transient overlay cannot authorize a
    // button returned by an earlier wait. These checks end before submission.
    let blocked = "", reason;
    const guard = () => blocked ||= closedDuringSend() ? "thread-lifecycle-changed" :
      !canSubmit() ? "send-expired" : dialogOpen() ? "native-dialog-open" :
      !sameTarget() ? "thread-not-active" : "";
    const untilSendReady = (read, attempts) => until(() => guard() || read(), attempts);
    try {
    if (reason = guard()) return fail(reason);
    if (preserve) {
      if (!writeComposer(composer, "")) return fail("no-control");
      staged = textOf(composer);
      const cleared = await untilSendReady(() => textOf(composer) === "");
      if (reason = guard()) return fail(reason);
      if (!cleared) return fail("input-not-accepted");
    }
    if (model || effort || serviceTier) {
      const selected = await models({ model, effort, serviceTier, composer,
        threadId: focus === "thread" ? requested : "",
        canProceed: canSubmit,
        canApply: () => !canSubmit() ? "send-expired" : !sameTarget() ? "thread-not-active" : "" });
      if (!selected.ok) return selected;
    }
    if (reason = guard()) return fail(reason);
    if (textOf(composer) !== (preserve ? "" : original.text)) return fail("input-changed");
    if (textOf(composer) !== text) {
      const written = writeComposer(composer, text);
      staged = textOf(composer);
      if (!written) return fail("no-control");
    }
    // ProseMirror normalizes browser-created empty blocks on its next commit.
    const written = await untilSendReady(() => textOf(composer) === text);
    if (reason = guard()) return fail(reason);
    if (!written) return fail("input-not-accepted");
    if (images.length) {
      // The native clipboard handler creates actual attachment state and files.
      if (typeof DataTransfer !== "function" || typeof ClipboardEvent !== "function") return fail("image-attachment-unavailable");
      try {
        const clipboard = new DataTransfer();
        for (const image of images) {
          const bytes = Uint8Array.from(atob(image.data), ch => ch.charCodeAt(0));
          clipboard.items.add(new File([bytes], image.name || "image.png", { type: image.mimeType }));
        }
        pastedImages = true;
        composer.dispatchEvent(new ClipboardEvent("paste", { clipboardData: clipboard, bubbles: true, cancelable: true }));
      } catch (_) { return fail("image-attachment-unavailable"); }
      const ready = await untilSendReady(() => {
        stagedImages = ownImages();
        return stagedImages.length === images.length && stagedImages.every(({ img }) => img.complete && img.naturalWidth > 0);
      }, 80);
      if (reason = guard()) return fail(reason);
      if (!ready) return fail("image-not-accepted");
    }
    const button = await untilSendReady(() => composerBusy() || Array.from(surface.querySelectorAll("button")).find(node =>
      visible(node) && !node.disabled && node.getAttribute("aria-disabled") !== "true" &&
      /发送|send/i.test(labelOf(node)) && !/停止|stop|排队|队列|queue|enqueue/i.test(labelOf(node))));
    if (reason = guard()) return fail(reason);
    if (composerBusy()) return fail("thread-busy");
    if (!button) return fail("send-not-ready");
    if (textOf(composer) !== text) return fail("input-changed");
    const main = activeMain();
    const previousUser = main ? usersOf(main).at(-1) : null;
    const boundary = replyBoundary(previousUser);
    if (project && !projectMatches(composer, project)) return fail("project-not-selected");
    button.click();
    submitted = true;
    onSubmitted({ ok: true, how: "composer", threadId: focus === "thread" ? requested : "" });
    bound = await until(() => {
      const id = threadId();
      if (focus === "new" && (homeComposer(findComposer()) || id === previousThread)) return null;
      return id && (focus !== "thread" || activeThreadMatches(requested)) ? id : null;
    });
    // React may clear the editor on the next commit, after the thread binding
    // already exists. Wait for that commit before restoring a saved draft.
    if (preserve) await until(() => !sameTarget(findComposer()) || textOf(findComposer()) !== text);
    // Sending a home draft can replace the entire page. Capture the new
    // conversation instead of retaining the empty home/previous page forever.
    const sentMain = activeMain();
    bind([requested, bound], sentMain, sentMain === main ? previousUser : null,
      sentMain === main ? boundary : replyBoundary(null));
    const accepted = { ok: true, how: "composer", threadId: bound || "" };
    onSubmitted(accepted);
    return accepted;
    } finally {
      if (!submitted && pastedImages) removeImages(ownImages());
      // A failed attempt owns only the text it injected. A newer user edit or
      // navigation must never be cleared or replaced by this cleanup.
      const target = submitted ? findComposer() : composer;
      const current = textOf(target);
      const owned = submitted ? current === "" : staged != null && (current === staged || current === text);
      if (owned && sameTarget(target) && (!project || submitted || projectMatches(target, project)) && (!submitted || preserve)) {
        if (writeComposer(target, original.text, original.html) &&
            (textOf(target) === original.text || await until(() => textOf(target) === original.text))) {
          if (backups.get(draftKey) === original) backups.delete(draftKey);
        }
      }
    }
  };
  const threadStateOf = requested => {
    const states = new Set();
    for (const row of document.querySelectorAll("[data-app-action-sidebar-thread-id]")) {
      const host = row.getAttribute("data-app-action-sidebar-thread-host-id");
      if ((host && host !== "local") || !matchesThread(row, requested)) continue;
      let depth = 0;
      for (const props of ancestors(row)) {
        if (depth++ >= 20) break;
        if (typeof props?.statusState?.type === "string") {
          states.add(props.statusState.type);
          break;
        }
      }
    }
    return states.size === 1 ? Array.from(states)[0] : "";
  };
  const nativeStatusText = (timeline, user) => {
    if (!timeline || !user?.compareDocumentPosition) return "";
    // Only native chrome following this user can end its turn. Prompt text,
    // quoted answers, code output and an earlier turn's pause are not status.
    return Array.from(timeline.querySelectorAll("span, p, div")).filter(node =>
      node.childElementCount === 0 && (user.compareDocumentPosition(node) & 5) === 4 &&
      !node.closest("[data-markdown-text-tone], [data-markdown-text-style], pre, code"))
      .map(node => String(node.textContent || "").trim()).filter(Boolean).join("\n");
  };
  const read = async ({ threadId: requested, text, aliasThreadId = "" }) => {
    // Rust supplies the original send key after recovering its exact backend
    // identity. Keep observing its captured page after navigation; targetOf
    // still rejects pages reused by another send.
    const threadState = threadStateOf(requested);
    const target = targetOf(requested) || (aliasThreadId ? targetOf(aliasThreadId) : null);
    if (!target) return { matched: false, reason: "thread-not-active", threadState };
    const { main, previousUser, previousUserId, previousAssistantIds } = target;
    const user = usersOf(main).at(-1);
    const currentUserId = userItemId(user);
    const sameUser = previousUserId && currentUserId ? previousUserId === currentUserId : user === previousUser;
    if (!user || sameUser || normalized(user.textContent) !== normalized(text)) {
      return { matched: false, reason: "turn-not-ready", threadState };
    }
    const turn = user.closest("[data-content-search-turn-key]");
    if (!turn) return { matched: false, reason: "no-turn", threadState };
    const paragraphs = Array.from(turn.querySelectorAll("[data-markdown-text-style='assistant-message']"))
      .map(node => ({ node, item: finalAssistantItem(node) }))
      .filter(row => row.item && !previousAssistantIds?.has(sourceItemId(row.item)));
    const lastItem = paragraphs.at(-1)?.item;
    const lastItemId = sourceItemId(lastItem);
    const assistantText = paragraphs
      .filter(({ item }) => !lastItemId || sourceItemId(item) === lastItemId)
      .map(({ node }) => String(node.innerText || node.textContent || "").trim()).filter(Boolean).join("\n\n");
    // Hidden cached pages have zero-sized buttons but still own a live stop
    // control. Scope to this page instead of observing another chat's activity.
    const stop = Array.from(main.querySelectorAll("button")).some(node =>
      !node.disabled && /^(停止|stop|停止生成|停止回复|stop generating|stop response)$/i.test(labelOf(node)));
    const timeline = main.querySelector("[data-thread-user-message-navigation-content]");
    const statusText = nativeStatusText(timeline, user);
    let steps = null;
    if (matchesThread(selectedRow(), requested) && typeof window.__lingerChatgpt?.steps === "function") {
      try { steps = await window.__lingerChatgpt.steps(); } catch (_) {}
    }
    // Only trust the failed native turn that contains this exact new user item.
    // Many desktop versions expose no typed error. Never infer one from DOM text.
    let quotaFailure = null;
    if (!stop && currentUserId && !assistantText) {
      for (const props of ancestors(user)) {
        const native = props?.turn;
        if (native?.status !== 'failed' || !Array.isArray(native.items)) continue;
        if (!native.items.some(item => ['user-message', 'UserMessage', 'userMessage'].includes(item?.type)
          && sourceItemId(item) === currentUserId)) continue;
        const code = native.error?.codexErrorInfo;
        if (code === 'usageLimitExceeded' || code === 'UsageLimitExceeded') {
          quotaFailure = { codexErrorInfo:code, userItemId:currentUserId };
        }
        break;
      }
    }
    return { matched: true, assistantText, quotaFailure, userItemId: currentUserId, assistantItemId: lastItemId,
      stop, steps, threadId: requested, threadState,
      reconnecting: /Reconnecting|waiting for network|正在重连/i.test(statusText),
      stopped: /后(?:停止|暂停)了|^(?:已暂停|已中断)(?:[\s。.!]|$)|^(?:Stopped|Paused|Interrupted)(?:\b|$)/im.test(statusText) };
  };
  // Recovery attaches to an already submitted turn. It never submits it again.
  const recover = async ({ threadId: requested, text, navigate = true }) => {
    if (!ownsWindow()) return fail("team-window-owned");
    if (!requested) return fail("no-thread");
    if (!navigate) {
      const main = targetOf(requested)?.main;
      if (!main) return fail("thread-not-active");
      if (normalized(usersOf(main).at(-1)?.textContent) !== normalized(text)) return fail("turn-not-ready");
      bind([requested], main);
      return { ok: true };
    }
    if (!targetOf(requested)) {
      const opened = await openThread(requested);
      if (!opened.ok) return opened;
    }
    const main = await until(() => {
      const candidate = targetOf(requested)?.main;
      return candidate && normalized(usersOf(candidate).at(-1)?.textContent) === normalized(text) ? candidate : null;
    });
    if (!main) return fail("turn-not-ready");
    bind([requested], main);
    return { ok: true };
  };
  const stop = async ({ threadId: requested }) => {
    if (!ownsWindow()) return fail("team-window-owned");
    const target = targetOf(requested);
    if (!target) return fail("no-stop");
    const button = Array.from(target.main.querySelectorAll("button")).find(node =>
      !node.disabled && /^(停止|stop|停止生成|停止回复|stop generating|stop response)$/i.test(labelOf(node)));
    if (!button) return fail("no-stop");
    button.click();
    return { ok: true };
  };
  return { create, openThread, send, read, recover, stop, models, resolveThread, prepareModelChange, applyModelOptions, setScheduler };
})()
