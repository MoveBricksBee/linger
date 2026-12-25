/* Shared, event-driven interaction feedback. No polling and no message transport changes. */
(function () {
  if (window.lingerInteractions) return;
  const numbers = new WeakMap(), layouts = new WeakMap(), jobs = new WeakMap();
  const feedbackJobs = new WeakMap();
  const strips = new WeakMap(), panels = new WeakMap(), entrances = new WeakMap();
  const viewKeys = new WeakMap(), viewJobs = new WeakMap(), disclosures = new WeakMap();
  const activeMotion = new Set();
  const layoutCaptures = new WeakMap();
  const groupRows = new WeakMap(), interruptedGroupRows = new WeakMap(), groupContinuations = new WeakMap();
  const mobileGroupSequences = new WeakMap();
  const panelStack = [];
  let panelTitleId = 0;
  const ease = 'cubic-bezier(.16,1,.3,1)';
  const motionPreference = matchMedia('(prefers-reduced-motion: reduce)');
  const reduced = () => motionPreference.matches
    || document.documentElement.dataset.perf === 'max';
  function animate(el, frames, timing, cleanup) {
    if (reduced() || !el.animate) { if (cleanup) cleanup(); return null; }
    const animation = el.animate(frames, timing);
    if (cleanup) animation.finished.then(cleanup, cleanup);
    return animation;
  }
  function trackMotion(animations, done) {
    const finish = () => { if (activeMotion.delete(cancel)) done(); };
    const cancel = () => { animations.forEach(animation => animation.cancel()); finish(); };
    activeMotion.add(cancel);
    Promise.allSettled(animations.map(animation => animation.finished)).then(finish);
  }
  function visualState(el) {
    const style = getComputedStyle(el);
    return { opacity: Number(style.opacity), transform: style.transform };
  }
  function offsetTransform(base, offset) {
    return (base === 'none' ? '' : base + ' ') + offset;
  }
  // User-opened workbenches share an entrance, without delaying their data
  // or changing the owning module's close/navigation lifecycle.
  function reveal(el) {
    if (!el || !el.isConnected) return null;
    const previous = entrances.get(el);
    const start = previous && visualState(el);
    previous?.cancel();
    if (reduced() || !el.getClientRects().length) return null;
    const base = visualState(el);
    const animation = animate(el, [start || { opacity: 0, transform: offsetTransform(base.transform, 'translateY(20px) scale(.98)') },
      { ...base, transform: offsetTransform(base.transform, 'translateY(-2px) scale(1.006)'), offset: .7 },
      base], { duration: 320, easing: ease });
    if (animation) {
      entrances.set(el, animation);
      const clear = () => { if (entrances.get(el) === animation) entrances.delete(el); };
      trackMotion([animation], clear);
    }
    return animation;
  }
  // Page identity, not data refresh, owns transitions. Never clone a transcript
  // or defer its navigation/focus lifecycle. A newer intent cancels the old one.
  function cancelView(el) {
    viewJobs.get(el)?.cancel();
    viewJobs.delete(el);
  }
  function chatJumps(box, { controls, jump, hasOlder = () => false, signal }) {
    if (!box || !controls) return null;
    const edgeTolerance = 2;
    const options = { passive: true, signal };
    const maxTop = () => Math.max(0, box.scrollHeight - box.clientHeight);
    const readTop = () => Math.min(maxTop(), Math.max(0, box.scrollTop));
    let preferredEdge = null, edge = null, intent = null, touch = null, pressed = null, lastTop = readTop();
    let activeJump = null, landing = null;

    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'linger-chat-jump';
    button.setAttribute('aria-controls', box.id);
    const icon = document.createElement('span');
    icon.className = 'linger-chat-jump__icon';
    icon.setAttribute('aria-hidden', 'true');
    button.append(icon);
    function stopNativeScroll() {
      box.scrollTo({ top: readTop(), behavior: 'instant' });
    }
    async function activate(destination) {
      if (!destination || activeJump || signal.aborted) return;
      cancelJump();
      intent = null;
      stopNativeScroll();
      if (document.activeElement === button) box.focus({ preventScroll: true });
      const job = activeJump = { destination, frame: 0, resolve: null };
      button.setAttribute('aria-busy', 'true');
      try { await jump(destination, () => moveToEdge(destination, job)); }
      finally {
        if (activeJump === job) finishJump();
        refresh();
      }
    }
    button.addEventListener('click', () => activate(edge), { signal });
    // A tap can stop a fling without producing a browser click. Use the
    // touch release on this control and suppress the compatibility click.
    const tapOptions = { passive: false, signal };
    function nearPress(point) {
      return pressed && point?.identifier === pressed.point.identifier &&
        Math.hypot(point.clientX - pressed.point.clientX, point.clientY - pressed.point.clientY) <= 10;
    }
    button.addEventListener('touchstart', event => {
      event.preventDefault();
      const point = event.changedTouches[0];
      pressed = edge && event.touches.length === 1 && point ? { edge, point } : null;
      if (pressed && !activeJump) stopNativeScroll();
    }, tapOptions);
    button.addEventListener('touchmove', event => {
      if (pressed && (event.touches.length !== 1 || !nearPress(event.touches[0]))) {
        pressed = null;
        refresh();
      }
    }, options);
    button.addEventListener('touchend', event => {
      event.preventDefault();
      const destination = event.touches.length === 0 && nearPress(event.changedTouches[0]) ? pressed.edge : null;
      pressed = null;
      void activate(destination);
      refresh();
    }, tapOptions);
    button.addEventListener('touchcancel', () => { pressed = null; refresh(); }, options);
    controls.inert = true;
    controls.replaceChildren(button);

    function finishJump() {
      const job = activeJump;
      activeJump = null;
      if (job.frame) cancelAnimationFrame(job.frame);
      job.resolve?.(false);
      button.removeAttribute('aria-busy');
    }
    function cancelJump() {
      if (activeJump) finishJump();
      landing?.cancel();
      landing = null;
    }
    function moveToEdge(edge, job) {
      if (activeJump !== job || signal.aborted || !box.clientHeight) return false;
      const target = edge === 'top' ? () => 0 : maxTop;
      const start = readTop();
      const distance = Math.abs(start - target());
      const far = distance > box.clientHeight * 1.15;
      if (far || reduced() || distance <= edgeTolerance) {
        box.scrollTop = target();
        preferredEdge = null;
        if (far && !reduced()) {
          const opacity = Number(getComputedStyle(box).opacity);
          landing = animate(box, [{ opacity: opacity * .72 }, { opacity }], { duration: 150, easing: ease });
        }
        return true;
      }
      const started = performance.now();
      const duration = Math.min(240, 155 + distance * .16);
      return new Promise(resolve => {
        job.resolve = resolve;
        const tick = () => {
          const progress = reduced() ? 1 : Math.min(1, (performance.now() - started) / duration);
          const end = target();
          if (progress === 1) {
            box.scrollTop = end;
            preferredEdge = null;
            job.frame = 0;
            job.resolve = null;
            resolve(true);
            return;
          }
          const eased = 1 - (1 - progress) ** 3;
          const next = start + (end - start) * eased;
          const current = readTop();
          // The compositor may already have carried the reader past this frame.
          box.scrollTop = edge === 'top' ? Math.min(current, next) : Math.max(current, next);
          job.frame = requestAnimationFrame(tick);
        };
        job.frame = requestAnimationFrame(tick);
      });
    }
    function refresh() {
      if (signal.aborted) return;
      edge = null;
      if (box.clientHeight) {
        const position = readTop();
        const available = preferredEdge === 'top' ? position > edgeTolerance || hasOlder()
          : preferredEdge === 'bottom' && maxTop() - position > edgeTolerance;
        edge = pressed?.edge ?? (available ? preferredEdge : null);
      }
      if (edge && button.dataset.chatEdge !== edge) {
        const label = edge === 'top' ? '回到顶部' : '回到底部';
        button.dataset.chatEdge = edge;
        button.title = label;
        button.setAttribute('aria-label', label);
      }
      if (controls.inert !== !edge) {
        if (!edge && document.activeElement === button) box.focus({ preventScroll: true });
        controls.inert = !edge;
      }
    }
    function reset() {
      cancelJump();
      preferredEdge = null;
      intent = touch = pressed = null;
      lastTop = readTop();
      refresh();
    }
    // Chromium can move the compositor before a passive wheel handler runs.
    function noteInput(direction, start = lastTop) {
      cancelJump();
      const now = performance.now();
      if (intent?.direction === direction && intent.until >= now) start = intent.start;
      intent = { direction, start, until: now + 250 };
      onScroll();
    }
    function onScroll() {
      // Layout changes and automatic jumps can also dispatch scroll events.
      const scrollTop = readTop();
      if (intent) {
        const moved = scrollTop - intent.start;
        if (performance.now() > intent.until) intent = null;
        else if (moved * intent.direction > .5) {
          preferredEdge = moved < 0 ? 'top' : 'bottom';
          intent = null;
        }
      }
      lastTop = scrollTop;
      refresh();
    }
    box.addEventListener('wheel', event => {
      if (event.ctrlKey || Math.abs(event.deltaY) <= Math.abs(event.deltaX)) return;
      const direction = Math.sign(event.deltaY);
      if (activeJump?.destination === (direction < 0 ? 'top' : 'bottom')) {
        // Keep same-direction momentum from cancelling the jump or releasing
        // the transcript's reading anchor. Native scrolling can still advance it.
        event.stopImmediatePropagation();
        return;
      }
      noteInput(direction);
    }, { ...options, capture: true });
    box.addEventListener('pointerdown', cancelJump, options);
    box.addEventListener('touchstart', event => {
      cancelJump();
      const point = event.touches?.length === 1 ? event.touches[0] : null;
      touch = point && { x: point.clientX, y: point.clientY, top: lastTop };
    }, options);
    box.addEventListener('touchmove', event => {
      if (!touch || event.touches?.length !== 1) return;
      const point = event.touches[0], dy = touch.y - point.clientY;
      if (Math.abs(dy) <= Math.max(5, Math.abs(touch.x - point.clientX))) return;
      noteInput(Math.sign(dy), touch.top);
      touch = { x: point.clientX, y: point.clientY, top: lastTop };
    }, options);
    const clearTouch = () => { touch = null; };
    box.addEventListener('touchend', clearTouch, options);
    box.addEventListener('touchcancel', clearTouch, options);
    box.addEventListener('keydown', event => {
      if (event.altKey || event.ctrlKey || event.metaKey || event.isComposing ||
          event.target.closest('input, textarea, select, [contenteditable="true"]')) return;
      if (['ArrowUp', 'PageUp', 'Home'].includes(event.key)) noteInput(-1);
      else if (['ArrowDown', 'PageDown', 'End'].includes(event.key)) noteInput(1);
      else if (event.key === ' ' && !event.target.closest('button, a, summary')) noteInput(event.shiftKey ? -1 : 1);
    }, { signal });
    box.addEventListener('scroll', onScroll, options);
    signal.addEventListener('abort', cancelJump, { once: true });
    return { refresh, reset, get moving() { return !!activeJump?.frame; } };
  }
  function view(el, identity, options = {}) {
    if (!el?.isConnected) return null;
    const known = viewKeys.has(el), previousKey = viewKeys.get(el);
    if (known && previousKey === identity && !options.force) return viewJobs.get(el) || null;
    viewKeys.set(el, identity);
    const start = viewJobs.has(el) && visualState(el);
    cancelView(el);
    if (reduced() || !el.getClientRects().length || (!known && options.initial === false)) return null;
    const base = visualState(el);
    const direction = options.direction < 0 ? -1 : 1;
    const distance = (options.distance ?? 18) * direction;
    const offset = options.axis === 'y' ? 'translateY(' + distance + 'px)' : 'translateX(' + distance + 'px)';
    const entrance = { opacity: base.opacity * (options.startOpacity ?? .35),
      transform: distance ? offsetTransform(base.transform, offset) : base.transform };
    const animation = animate(el, [start || entrance, base], { duration: options.duration || 240, easing: ease });
    if (!animation) return null;
    animation.id = 'linger-view';
    viewJobs.set(el, animation);
    trackMotion([animation], () => { if (viewJobs.get(el) === animation) viewJobs.delete(el); });
    return animation;
  }
  // Native details get a measured expansion only after an explicit summary
  // click. Programmatic restores/SSE updates do not replay disclosure motion.
  document.addEventListener('click', event => {
    if (event.defaultPrevented || reduced()) return;
    const summary = event.target.closest?.('summary'), details = summary?.parentElement;
    // .wf-run-step-detail runs its own non-clipping panel motion and hosts a sticky header.
    if (!details?.matches('details') || details.matches('.wf-run-step-detail')
      || details.querySelector('summary') !== summary
      || event.target.closest('a,button,input,select,textarea')) return;
    const height = details.offsetHeight, wasOpen = details.open;
    requestAnimationFrame(() => {
      if (!details.isConnected || details.open === wasOpen || event.defaultPrevented || reduced()) return;
      disclosures.get(details)?.cancel();
      // Native details hide their content as soon as they close. Shrinking
      // the empty shell leaves a visible gap, so collapse releases it at once.
      if (!details.open) return;
      // Layout height is independent of a parent dialog's animated scale.
      const target = details.offsetHeight, style = getComputedStyle(details);
      if (Math.abs(target - height) < 2) return;
      const inset = style.boxSizing === 'border-box' ? 0 : ['paddingTop','paddingBottom','borderTopWidth','borderBottomWidth']
        .reduce((sum, prop) => sum + (parseFloat(style[prop]) || 0), 0);
      const animation = animate(details, [{ height:Math.max(0,height-inset)+'px', overflow:'clip' },
        { height:Math.max(0,target-inset)+'px', overflow:'clip' }], { duration:220, easing:ease });
      if (animation) {
        animation.id = 'linger-disclosure'; disclosures.set(details, animation);
        trackMotion([animation], () => { if (disclosures.get(details) === animation) disclosures.delete(details); });
      }
    });
  });
  function settleMotion() {
    if (!reduced()) return;
    for (const cancel of activeMotion) cancel();
  }
  if (motionPreference.addEventListener) motionPreference.addEventListener('change', settleMotion);
  else motionPreference.addListener(settleMotion);
  new MutationObserver(settleMotion).observe(document.documentElement, { attributes:true, attributeFilter:['data-perf'] });
  function number(el) {
    if (!el) return;
    const value = el.textContent, previous = numbers.get(el);
    if (previous && previous.value === value) return;
    if (previous && previous.animation) previous.animation.cancel();
    const record = { value, animation: null };
    numbers.set(el, record);
    if (!previous || reduced() || !el.getClientRects().length) return;
    const up = (Number(value.replace('+', '')) || 0) >= (Number(previous.value.replace('+', '')) || 0);
    record.animation = animate(el, [
      { transform: 'translateY(' + (up ? 7 : -7) + 'px)', opacity: .2 },
      { transform: 'translateY(0)', opacity: 1 },
    ], { duration: 240, easing: ease });
  }
  function stripBox(chip) {
    const anchor = chip.querySelector('[data-motion-anchor]');
    return {
      x: chip.offsetLeft + (anchor?.offsetLeft ?? 0), y: chip.offsetTop,
      width: anchor?.offsetWidth ?? chip.offsetWidth, height: chip.offsetHeight,
    };
  }
  function placeStrip(indicator, box) {
    indicator.style.width = box.width + 'px';
    indicator.style.height = box.height + 'px';
    indicator.style.transform = 'translate(' + box.x + 'px,' + box.y + 'px)';
  }
  function strip(el) {
    if (!el || !el.clientWidth) return;
    const selected = el.querySelector('[role=radio][aria-checked="true"]:not(:disabled)');
    if (!selected) return;
    let indicator = el.querySelector('.linger-filter-indicator');
    if (!indicator) {
      indicator = document.createElement('span');
      indicator.className = 'linger-filter-indicator';
      indicator.setAttribute('aria-hidden', 'true');
      el.append(indicator);
      el.dataset.motionStrip = 'true';
      requestAnimationFrame(() => { if (el.isConnected) el.dataset.motionReady = 'true'; });
    }
    let state = strips.get(el);
    if (!state) {
      state = { selected: null, observer: null };
      // Unread animates its width after the render hook has run. Observe every
      // chip, since a sibling can move the selection without resizing the strip.
      state.observer = new ResizeObserver(() => position(true));
      strips.set(el, state);
    }
    function position(layoutChange) {
      const current = el.querySelector('[role=radio][aria-checked="true"]:not(:disabled)');
      const indicator = el.querySelector('.linger-filter-indicator');
      if (!current || !indicator || !el.isConnected || state.drag) return;
      // Layout motion already moves the buttons: track it directly, without
      // adding another easing delay. Explicit selection changes still slide.
      const track = layoutChange && state.selected === current;
      if (track) indicator.style.transition = 'none';
      placeStrip(indicator, stripBox(current));
      if (track) {
        indicator.getBoundingClientRect();
        indicator.style.removeProperty('transition');
      }
      state.selected = current;
    }
    state.observer.observe(el);
    el.querySelectorAll('[role=radio], [data-motion-anchor]').forEach(node => state.observer.observe(node));
    position(false);
  }
  function dragStrip(el) {
    const state = strips.get(el), indicator = el.querySelector('.linger-filter-indicator');
    if (reduced() || !state?.selected || !indicator) return null;
    const targets = new Map([...el.querySelectorAll('[role=radio]:not(:disabled)')].map(chip => [chip, stripBox(chip)]));
    const origin = targets.get(state.selected);
    if (!origin) return null;
    // A fresh gesture can take over a marker that is still sliding from a tap.
    const visual = getComputedStyle(indicator);
    const transform = new DOMMatrixReadOnly(visual.transform === 'none' ? undefined : visual.transform);
    const start = { x: transform.m41, y: transform.m42, width: parseFloat(visual.width), height: origin.height };
    const drag = {};
    state.drag = drag;
    indicator.style.transition = 'none';
    placeStrip(indicator, start);
    return {
      move(chip, progress) {
        if (state.drag !== drag) return;
        const target = targets.get(chip) || origin;
        const mix = (a, b) => a + (b - a) * progress;
        placeStrip(indicator, { x: mix(start.x, target.x), y: mix(start.y, target.y),
          width: mix(start.width, target.width), height: mix(start.height, target.height) });
      },
      release() {
        if (state.drag !== drag) return;
        state.drag = null;
        // Commit the drag position before retargeting the CSS transition.
        indicator.getBoundingClientRect();
        indicator.style.removeProperty('transition');
        strip(el);
      },
    };
  }
  function key(el) {
    const row = el.matches('[data-group-key],[data-session-id]') ? el : el.querySelector('[data-group-key],[data-session-id]');
    return row ? (row.dataset.groupKey ? 'group:' + row.dataset.groupKey : 'row:' + row.dataset.sessionId) : '';
  }
  function capture(container) {
    if (!container) return null;
    const old = layouts.get(container);
    // Cancel the previous sequence even when motion was disabled mid-flight.
    if (old) old.forEach(remove => remove());
    layouts.delete(container);
    layoutCaptures.delete(container);
    if (reduced()) {
      container.querySelectorAll('.linger-ui-sidebar__item').forEach(el => {
        const job = groupRows.get(el);
        groupRowCancel(el); interruptedGroupRows.delete(el); job?.done();
      });
      return null;
    }
    const rows = new Map(), snapshot = { container, rows };
    layoutCaptures.set(container, snapshot);
    // Vue owns the desktop rows, including their in-flow enter/leave lifetime.
    if (container.classList.contains('linger-ui-sidebar__list')) {
      const continuation = new Map();
      container.querySelectorAll('.linger-ui-sidebar__item').forEach(el => {
        if (groupRows.has(el)) continuation.set(el.dataset.sessionId, groupFrame(el));
      });
      groupContinuations.set(container, continuation);
      return snapshot;
    }
    const box = container.getBoundingClientRect();
    for (const el of container.children) {
      const id = key(el), rect = el.getBoundingClientRect();
      if (!id || rect.bottom < box.top || rect.top > box.bottom || rows.size >= 32) continue;
      rows.set(id, { rect, copy: el.cloneNode(true) });
    }
    return snapshot;
  }
  function play(snapshot) {
    if (!snapshot || reduced() || !snapshot.container.isConnected) return;
    const { container, rows } = snapshot, cleanups = [], current = new Map();
    // Vue can batch several toggle handlers into a single render/nextTick.
    if (layoutCaptures.get(container) !== snapshot) return;
    layoutCaptures.delete(container);
    const desktop = container.classList.contains('linger-ui-sidebar__list');
    // Desktop rows use Vue's enter/leave lifecycle so space can fold in place.
    if (desktop) { groupContinuations.delete(container); return; }
    let entered = 0, animated = 0;
    const box = container.getBoundingClientRect();
    for (const el of container.children) {
      const id = key(el);
      if (!id) continue;
      current.set(id, el);
      const before = rows.get(id), rect = el.getBoundingClientRect();
      if (rect.bottom < box.top || rect.top > box.bottom || animated >= 32) continue;
      const delta = before ? before.rect.top - rect.top : -6;
      if (before && Math.abs(delta) < 1) continue;
      animated++;
      const animation = animate(el, [
        { transform: 'translateY(' + delta + 'px)', opacity: before ? 1 : 0 },
        { transform: 'translateY(0)', opacity: 1 },
      ], { duration: before ? 260 : 240,
        delay: before ? 0 : Math.min(entered++ * 18, 72),
        // Hold opacity:0 throughout the stagger delay, then release all styles.
        fill: 'backwards', easing: ease });
      if (animation) {
        const cancel = () => animation.cancel();
        cleanups.push(cancel);
        animation.finished.then(() => {
          const index = cleanups.indexOf(cancel);
          if (index >= 0) cleanups.splice(index, 1);
          if (!cleanups.length && layouts.get(container) === cleanups) layouts.delete(container);
        }, () => {});
      }
    }
    for (const [id, before] of rows) {
      if (current.has(id)) continue;
      const ghost = document.createElement('div');
      ghost.className = container.className + ' linger-group-ghost';
      ghost.inert = true;
      ghost.setAttribute('aria-hidden', 'true');
      Object.assign(ghost.style, { left: before.rect.left + 'px', top: before.rect.top + 'px',
        width: before.rect.width + 'px', height: before.rect.height + 'px' });
      ghost.append(before.copy); document.body.append(ghost);
      animate(ghost, [{ opacity: 1, transform: 'translateY(0)' },
        { opacity: 0, transform: 'translateY(-6px)' }], { duration: 160, easing: ease }, () => ghost.remove());
      cleanups.push(() => ghost.remove());
    }
    layouts.set(container, cleanups);
  }
  const groupStyleProperties = ['box-sizing', 'overflow', 'min-height', 'transition'];
  function groupFrame(el) {
    const style = getComputedStyle(el);
    return { height: el.getBoundingClientRect().height + 'px', paddingTop: style.paddingTop,
      paddingBottom: style.paddingBottom, marginBottom: style.marginBottom,
      borderTopWidth: style.borderTopWidth, borderBottomWidth: style.borderBottomWidth,
      opacity: style.opacity, transform: style.transform === 'none' ? 'translateY(0)' : style.transform };
  }
  function groupRowCancel(el) {
    const job = groupRows.get(el);
    if (!job) return;
    const id = el.dataset.sessionId;
    const frame = el.isConnected ? groupFrame(el) : groupContinuations.get(job.container)?.get(id);
    if (frame) interruptedGroupRows.set(el, frame);
    // TransitionGroup can replace a keyed leaving node on a rapid reopen.
    // Carry its current visual frame into the replacement in this same render.
    let continuation = groupContinuations.get(job.container);
    if (!continuation) groupContinuations.set(job.container, continuation = new Map());
    if (frame) continuation.set(id, frame);
    queueMicrotask(() => { if (continuation.get(id) === frame) continuation.delete(id); });
    job.animations.forEach(animation => animation.cancel());
    job.restore();
    groupRows.delete(el);
  }
  function groupRow(el, done, open, options = {}) {
    const container = options.container || el.closest('.linger-ui-sidebar__list');
    groupRowCancel(el);
    const continuation = container && groupContinuations.get(container);
    const from = options.from || interruptedGroupRows.get(el) || continuation?.get(el.dataset.sessionId);
    continuation?.delete(el.dataset.sessionId);
    interruptedGroupRows.delete(el);
    // Only explicit project toggles animate. Search/filter/state updates stay immediate.
    if (!container || (!options.enabled && !layoutCaptures.has(container)) || reduced() || !el.animate) { done(); return; }
    const natural = groupFrame(el), index = Number(el.dataset.groupRowIndex) || 0;
    const count = Number(el.dataset.groupRowCount) || 1;
    const saved = groupStyleProperties.map(name => [name, el.style.getPropertyValue(name), el.style.getPropertyPriority(name)]);
    const inert = el.inert;
    const job = { animations: [], done, container, restore() {
      saved.forEach(([name, value, priority]) => value ? el.style.setProperty(name, value, priority) : el.style.removeProperty(name));
      el.inert = inert;
    } };
    groupRows.set(el, job);
    el.style.boxSizing = 'border-box'; el.style.overflow = 'clip';
    el.style.minHeight = '0'; el.style.transition = 'none';
    if (!open) {
      if (el.contains(document.activeElement)) {
        let head = el.previousElementSibling;
        while (head && !head.matches('.linger-ui-sidebar__group-head,.group-head')) head = head.previousElementSibling;
        (head?.querySelector('.linger-ui-sidebar__group-toggle,.group-toggle') || head)?.focus({ preventScroll: true });
      }
      el.inert = true;
    }
    const flat = { height: '0px', paddingTop: '0px', paddingBottom: '0px', marginBottom: '0px', borderTopWidth: '0px', borderBottomWidth: '0px' };
    const spaceFrame = frame => Object.fromEntries(Object.keys(flat).map(name => [name, frame[name]]));
    // Unfold space first, then stagger the content. Text never gets scaleY-squashed.
    job.animations.push(el.animate(open ? [spaceFrame(from || flat), spaceFrame(natural)] : [spaceFrame(from || natural), flat],
      { duration: 150, delay: open || (from && Number(from.opacity) < .01) ? 0 : 180, easing: ease, fill: 'both' }));
    job.animations.push(el.animate(open ? [
      { opacity: from?.opacity || 0, transform: from?.transform || 'translateY(-12px)' },
      { opacity: 1, transform: 'translateY(0)' },
    ] : [
      { opacity: from?.opacity || natural.opacity, transform: from?.transform || natural.transform },
      { opacity: 0, transform: 'translateY(-8px)' },
    ], { duration: open ? 180 : 90,
      delay: open ? 150 + Math.min(index * 32, 192)
        : Math.min(Math.max(0, count - index - 1) * 18, 90),
      easing: ease, fill: 'both' }));
    job.animations[0].id = 'linger-group-space';
    job.animations[1].id = 'linger-group-item';
    Promise.all(job.animations.map(animation => animation.finished)).then(() => {
      if (groupRows.get(el) !== job) return;
      job.animations.forEach(animation => animation.cancel());
      job.restore(); groupRows.delete(el); done();
    }, () => {});
    return job;
  }
  // Phone lists are rebuilt on SSE. Retain the real animated/swipe nodes across
  // those updates, then paint the latest data once the short sequence settles.
  function mobileGroupCapture(container) {
    if (!container) return null;
    const rows = new Map();
    for (const el of container.children) if (el.matches('.swipe-wrap[data-session-id]')) {
      rows.set(el.dataset.sessionId, { el, group: el.dataset.groupKey,
        leaving: el.dataset.groupLeaving === 'true', from: groupRows.has(el) ? groupFrame(el) : null });
    }
    mobileGroupSequences.get(container)?.stop(false);
    return { container, rows };
  }
  function mobileGroupFinish(container) { mobileGroupSequences.get(container)?.stop(true); }
  function mobileGroupPrepare(snapshot, nodes) {
    if (!snapshot || reduced()) return nodes;
    const next = nodes.slice(), wanted = new Set(nodes.filter(el => el.matches('.swipe-wrap')).map(el => el.dataset.sessionId));
    for (const head of nodes.filter(el => el.matches('.group-head.collapsed'))) {
      const leaving = [...snapshot.rows].filter(([id, row]) => !wanted.has(id) && row.group === head.dataset.groupKey).map(([, row]) => row.el);
      if (!leaving.length) continue;
      let index = next.indexOf(head) + 1;
      while (index < next.length && !next[index].matches('.group-head,.linger-project-decisions')) index++;
      leaving.forEach(el => { el.dataset.groupLeaving = 'true'; });
      next.splice(index, 0, ...leaving);
    }
    return next;
  }
  function mobileGroupReconcile(container, nodes) {
    const sequence = mobileGroupSequences.get(container);
    if (!sequence) return nodes;
    const wanted = new Map(nodes.filter(el => el.matches('.swipe-wrap')).map(el => [el.dataset.sessionId, el.dataset.groupKey]));
    const heads = new Map(nodes.filter(el => el.matches('.group-head')).map(el => [el.dataset.groupKey, el]));
    for (const [id, record] of sequence.records) {
      const head = heads.get(record.group);
      if (record.leaving ? (!head || !head.classList.contains('collapsed') || wanted.has(id))
        : (!wanted.has(id) || wanted.get(id) !== record.group)) {
        groupRowCancel(record.el); interruptedGroupRows.delete(record.el);
        if (record.leaving) record.el.remove();
        sequence.records.delete(id);
      }
    }
    const next = nodes.map(el => {
      const record = sequence.records.get(el.dataset.sessionId);
      return record && !record.leaving ? record.el : el;
    });
    // Actual leaving nodes remain in flow and inert; no body-level clone layer.
    for (const [group, head] of heads) {
      const leaving = [...sequence.records.values()].filter(r => r.leaving && r.group === group);
      if (!leaving.length) continue;
      let index = next.indexOf(head) + 1;
      while (index < next.length && !next[index].matches('.group-head,.linger-project-decisions')) index++;
      next.splice(index, 0, ...leaving.map(r => r.el));
    }
    sequence.complete();
    return next;
  }
  function mobileGroupPlay(snapshot, options = {}) {
    if (!snapshot || !snapshot.container.isConnected) return;
    const { container, rows } = snapshot;
    if (reduced() || !container.animate) { options.reveal?.(); return; }
    const sequence = { records: new Map(), stopped: false, autoReveal: true,
      stop(refresh) {
        if (this.stopped) return;
        this.stopped = true;
        for (const record of this.records.values()) {
          groupRowCancel(record.el); interruptedGroupRows.delete(record.el);
          if (record.leaving) record.el.remove();
        }
        this.records.clear();
        if (mobileGroupSequences.get(container) === this) mobileGroupSequences.delete(container);
        if (refresh) queueMicrotask(() => options.finished?.());
      },
      complete() {
        if (this.records.size || this.stopped) return;
        this.stopped = true;
        if (mobileGroupSequences.get(container) === this) mobileGroupSequences.delete(container);
        queueMicrotask(() => options.finished?.());
      } };
    mobileGroupSequences.set(container, sequence);
    const nextRows = [...container.children].filter(el => el.matches('.swipe-wrap') && el.dataset.groupLeaving !== 'true');
    const nextIds = new Set(nextRows.map(el => el.dataset.sessionId));
    const tasks = [];
    for (const el of nextRows) {
      const previous = rows.get(el.dataset.sessionId);
      if (!previous || previous.from || previous.leaving) tasks.push({ el, group: el.dataset.groupKey, leaving: false, from: previous?.from });
    }
    for (const [id, previous] of rows) if (!nextIds.has(id)) {
      const head = [...container.querySelectorAll('.group-head')].find(el => el.dataset.groupKey === previous.group);
      if (!head || !head.classList.contains('collapsed')) continue;
      let anchor = head.nextElementSibling;
      while (anchor && !anchor.matches('.group-head,.linger-project-decisions')) anchor = anchor.nextElementSibling;
      if (previous.el.parentElement !== container) container.insertBefore(previous.el, anchor);
      previous.el.dataset.groupLeaving = 'true';
      tasks.push({ el: previous.el, group: previous.group, leaving: true, from: previous.from });
    }
    for (const record of tasks) sequence.records.set(record.el.dataset.sessionId, record);
    const openings = [];
    for (const record of tasks) {
      const job = groupRow(record.el, () => {
        if (sequence.stopped) return;
        sequence.records.delete(record.el.dataset.sessionId);
        delete record.el.dataset.groupLeaving;
        if (record.leaving) record.el.remove();
        sequence.complete();
      }, !record.leaving, { container, mobile: true, enabled: true, from: record.from });
      if (job && !record.leaving) openings.push(job.animations[0].finished);
    }
    Promise.all(openings).then(() => {
      if (!sequence.stopped && sequence.autoReveal && mobileGroupSequences.get(container) === sequence) options.reveal?.();
    }, () => {});
    sequence.complete();
  }
  function mobileGroupCancelReveal(container) {
    const sequence = mobileGroupSequences.get(container);
    if (sequence) sequence.autoReveal = false;
  }
  // The latest intent owns visibility. Closing is inert immediately, then hidden
  // after its finite exit; a new open reverses from the current visual position.
  function panel(el, open, options = {}) {
    if (!el) return;
    for (let i = panelStack.length - 1; i >= 0; i--) if (!panelStack[i].isConnected) panelStack.splice(i, 1);
    const previous = panels.get(el);
    if (previous && previous.open === open && (open ? !el.hidden && !el.inert
      : el.hidden || (el.dataset.panelState === 'closing' && el.inert))) return;
    if (!previous && !open && el.hidden) return;
    const target = options.target ? el.querySelector(options.target) : el;
    if (!target) { el.hidden = !open; el.inert = !open; return; }
    const fullScreen = el.classList.contains('sheet');
    const content = fullScreen ? [...el.children].filter(child => !child.hidden && getComputedStyle(child).display !== 'none') : [];
    const motionTargets = fullScreen ? content : [target];
    const wasHidden = el.hidden;
    const starts = wasHidden ? [] : motionTargets.map(visualState);
    const veil = options.veil && el.querySelector(options.veil);
    const veilStart = !wasHidden && veil ? Number(getComputedStyle(veil).opacity) : 0;
    previous?.animations.forEach(a => a.cancel());
    const focused = document.activeElement;
    const opener = open && wasHidden ? focused : previous?.opener;
    const state = { open, opener, animations: [] };
    panels.set(el, state);
    el.hidden = false;
    el.inert = !open;
    el.dataset.panelState = open ? 'opening' : 'closing';
    const managed = el.matches('.sheet,[role="dialog"],.cmd-pop');
    const stackIndex = panelStack.indexOf(el);
    if (stackIndex >= 0) panelStack.splice(stackIndex, 1);
    if (open && managed) {
      panelStack.push(el);
      if (fullScreen) {
        el.setAttribute('role', 'dialog');
        el.setAttribute('aria-modal', 'true');
        const title = el.querySelector('.sheet-title');
        if (title && !el.hasAttribute('aria-labelledby') && !el.hasAttribute('aria-label')) {
          if (!title.id) title.id = 'linger-panel-title-' + ++panelTitleId;
          el.setAttribute('aria-labelledby', title.id);
        }
        if (wasHidden && !el.contains(document.activeElement)) {
          const first = el.querySelector('.sheet-head button:not(:disabled),[autofocus]');
          first?.focus({preventScroll:true});
        }
      }
    }
    if (!open && el.contains(focused)) {
      if (opener?.isConnected && !opener.closest('[hidden],[inert]')) opener.focus({preventScroll:true});
      else focused.blur();
    }
    const settle = () => {
      if (panels.get(el) !== state) return;
      el.hidden = !open;
      el.inert = !open;
      el.dataset.panelState = open ? 'open' : 'closed';
      state.animations.forEach(animation => animation.cancel());
      state.animations.length = 0;
    };
    if (panels.get(el) !== state) return;
    if (reduced() || !target.animate || (fullScreen && !open)) { settle(); return; }
    const duration = fullScreen ? 260 : open ? 380 : 130;
    // Full-screen backgrounds stay opaque. Only their content moves, so text
    // from the previous screen cannot bleed through during the entrance. Small
    // dialogs get a visible spring after their CSS positioning transform.
    // Reversals start at the actual rendered frame; cancel first to read the
    // natural anchor rather than accumulating the previous animation's scale.
    motionTargets.forEach((child, index) => {
      const base = visualState(child);
      const pose = (y, scale) => offsetTransform(base.transform, `translateY(${y}px) scale(${scale})`);
      const frames = fullScreen ? [
        starts[index] || { opacity: 0, transform: offsetTransform(base.transform, 'translateY(18px)') },
        base,
      ] : open ? [
        { ...(starts[index] || { opacity: 0, transform: pose(18,.9) }), easing: 'cubic-bezier(.2,.75,.3,1)' },
        { ...base, transform: pose(-3,1.025), offset: .6, easing: 'ease-in-out' },
        { ...base, transform: pose(1,.995), offset: .8, easing: 'ease-in-out' },
        base,
      ] : [
        starts[index] || base,
        { opacity: 0, transform: pose(8,.96) },
      ];
      state.animations.push(child.animate(frames, {
        duration, easing: !fullScreen && open ? 'linear' : ease,
        delay: fullScreen ? Math.min(index,3) * 18 : 0, fill: open ? 'backwards' : 'forwards',
      }));
    });
    if (veil) state.animations.push(veil.animate([
      { opacity: veilStart }, { opacity: open ? Number(getComputedStyle(veil).opacity) : 0 },
    ], { duration: open ? 160 : duration, easing: ease, fill: open ? 'none' : 'forwards' }));
    // Keep the closing frame until the panel is hidden, then release all
    // effects. For sheets, the last staggered child owns settlement too.
    trackMotion(state.animations, settle);
  }
  // Full-screen sheets keep keyboard navigation inside the active layer.
  // Closing uses the real close action so draft/history cleanup still runs.
  document.addEventListener('keydown', event => {
    if (event.defaultPrevented || !['Tab', 'Escape'].includes(event.key)) return;
    if (event.target.closest?.('dialog[open]')) return;
    const top = [...panelStack].reverse().find(el => el.isConnected && !el.hidden && !el.inert);
    if (!top) return;
    if (event.key === 'Escape') {
      const close = top.querySelector('.sheet-head button[aria-label="关闭"],[id$="-close"]');
      if (close) { event.preventDefault(); event.stopImmediatePropagation(); close.click(); }
      return;
    }
    if (!top.classList.contains('sheet')) return;
    const buttons = [...top.querySelectorAll('button,input,textarea,select,a[href],[tabindex]')]
      .filter(el => !el.disabled && el.tabIndex >= 0 && !el.closest('[hidden],[inert]') && el.getClientRects().length);
    if (!buttons.length) return;
    const first = buttons[0], last = buttons.at(-1);
    if (!top.contains(document.activeElement) || (event.shiftKey ? document.activeElement === first : document.activeElement === last)) {
      event.preventDefault(); (event.shiftKey ? last : first).focus({preventScroll:true});
    }
  });
  function hold(el, {snapshot, confirm, duration = 900}) {
    if (!el) return;
    let timer = 0, ids = null, pointer = null, suppress = false;
    el.style.setProperty('--linger-hold-duration', duration + 'ms');
    const cancel = () => {
      clearTimeout(timer); timer = 0; ids = null; pointer = null;
      el.removeAttribute('data-holding');
    };
    el.addEventListener('pointerdown', event => {
      if (event.button !== 0 || el.disabled) return;
      // Destructive holds belong to one primary contact. Another finger must
      // cancel rather than restart the confirmation timer on that contact.
      if (event.isPrimary === false || pointer !== null) { cancel(); suppress = true; return; }
      cancel(); ids = snapshot(); pointer = event.pointerId; suppress = true;
      el.dataset.holding = 'true';
      timer = setTimeout(() => {
        const captured = ids;
        cancel();
        if (!el.disabled && !document.hidden && el.isConnected) confirm(captured);
      }, duration);
    });
    document.addEventListener('pointerdown', event => {
      if (pointer !== null && event.pointerType === 'touch' && event.pointerId !== pointer) cancel();
    }, true);
    el.addEventListener('pointermove', event => {
      if (pointer !== event.pointerId) return;
      const r = el.getBoundingClientRect();
      if (event.clientX < r.left || event.clientX > r.right || event.clientY < r.top || event.clientY > r.bottom) cancel();
    });
    for (const type of ['pointerup','pointercancel','lostpointercapture','pointerleave']) el.addEventListener(type, cancel);
    window.addEventListener('pointerup', cancel);
    el.addEventListener('click', event => {
      if (suppress && event.detail > 0) { event.preventDefault(); event.stopImmediatePropagation(); }
      suppress = false;
    }, true);
    window.addEventListener('blur', cancel);
    document.addEventListener('visibilitychange', () => { if (document.hidden) cancel(); });
    document.addEventListener('keydown', event => { if (event.key === 'Escape') cancel(); });
    return cancel;
  }
  function send(el, valid) {
    if (!el) return () => {};
    const previous = jobs.get(el);
    if (previous) previous.cancel();
    const job = { done: false, cancel: () => { if (jobs.get(el) === job) {
      el.removeAttribute('data-linger-send'); el.removeAttribute('data-linger-send-label'); jobs.delete(el);
    } } };
    jobs.set(el, job); el.dataset.lingerSend = 'pending'; el.dataset.lingerSendLabel = '发送中';
    return outcome => {
      if (job.done) return;
      job.done = true;
      if (jobs.get(el) !== job) return;
      if (!outcome || !el.isConnected || (valid && !valid())) { job.cancel(); return; }
      const labels = { accepted: '已接收', queued: '已排队', failed: '未发送', unknown: '待核对' };
      if (!labels[outcome]) { job.cancel(); return; }
      el.dataset.lingerSend = outcome; el.dataset.lingerSendLabel = labels[outcome];
      announce(labels[outcome]);
      setTimeout(job.cancel, 800);
    };
  }
  let liveRegion = null, announceRevision = 0;
  function announce(message) {
    if (!message) return;
    if (!liveRegion?.isConnected) {
      liveRegion = document.createElement('span');
      liveRegion.className = 'linger-feedback-sr';
      liveRegion.setAttribute('role', 'status');
      liveRegion.setAttribute('aria-live', 'polite');
      liveRegion.setAttribute('aria-atomic', 'true');
      document.body.append(liveRegion);
    }
    const revision = ++announceRevision;
    liveRegion.textContent = '';
    requestAnimationFrame(() => { if (revision === announceRevision) liveRegion.textContent = String(message); });
  }
  function feedbackIcon(state) {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    for (const [name, value] of Object.entries({ viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.8', 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' })) svg.setAttribute(name, value);
    const path = document.createElementNS(svg.namespaceURI, 'path');
    path.setAttribute('d', state === 'success' ? 'm5 12 4 4 10-10' : state === 'pending'
      ? 'M20 12a8 8 0 1 1-8-8' : state === 'error' ? 'm7 7 10 10M17 7 7 17'
      : state === 'queued' ? 'M12 4a8 8 0 1 0 0 16 8 8 0 0 0 0-16M12 8v4l3 2'
      : state === 'info' ? 'M12 4a8 8 0 1 0 0 16 8 8 0 0 0 0-16M12 11v6M12 8h.01'
      : state === 'copy' ? 'M9 9h11v11H9zM15 5V3H3v12h2' : 'M12 5v9M12 18h.01');
    svg.append(path); return svg;
  }
  // Paint the originating control only when the caller supplies it. A late,
  // unscoped result must never mark a different, more recently clicked button.
  function feedback(el, state, options = {}) {
    options ||= {};
    if (!el?.isConnected || options.valid && !options.valid()) return () => {};
    feedbackJobs.get(el)?.cancel();
    const position = el.style.position, busyValue = el.getAttribute('aria-busy');
    if (getComputedStyle(el).position === 'static') el.style.position = 'relative';
    const mark = document.createElement('span'); mark.className = 'linger-feedback-mark';
    mark.setAttribute('aria-hidden', 'true'); mark.append(feedbackIcon(state));
    el.dataset.lingerFeedback = state; el.append(mark);
    if (state === 'pending') el.setAttribute('aria-busy', 'true');
    let timer;
    const job = { cancel() {
      if (feedbackJobs.get(el) !== job) return;
      clearTimeout(timer); mark.remove(); delete el.dataset.lingerFeedback;
      el.style.position = position;
      if (state === 'pending' && el.getAttribute('aria-busy') === 'true') {
        if (busyValue === null) el.removeAttribute('aria-busy'); else el.setAttribute('aria-busy', busyValue);
      }
      feedbackJobs.delete(el);
    } };
    feedbackJobs.set(el, job);
    if (options.message) announce(options.message);
    if (state !== 'pending') timer = setTimeout(() => {
      if (feedbackJobs.get(el) !== job) return;
      if (reduced() || !el.isConnected) { job.cancel(); return; }
      delete el.dataset.lingerFeedback;
      mark.classList.add('linger-feedback-leaving');
      timer = setTimeout(job.cancel, 140);
    }, options.duration ?? 1400);
    return job.cancel;
  }
  let errorNotice = null;
  function noticeHost() {
    return [...document.querySelectorAll('dialog[open]')].reverse()
      .find(el => el.isConnected && !el.closest('[hidden],[inert]') && el.getClientRects().length) || document.body;
  }
  function mountNotice(notice) {
    const host = noticeHost();
    if (notice.layer.parentNode !== host) host.append(notice.layer);
    if (typeof notice.layer.showPopover === 'function' && !notice.layer.matches(':popover-open')) {
      try { notice.layer.showPopover(); } catch { notice.layer.removeAttribute('popover'); }
    }
  }
  function scheduleNoticeDismiss(notice) {
    clearTimeout(notice.dismissTimer);
    if (errorNotice !== notice || notice.state !== 'open' || !notice.autoDismissMs ||
        !notice.details.hidden || notice.hovered || notice.card.querySelector(':focus-visible') || document.hidden) return;
    notice.dismissTimer = setTimeout(dismissNotice, notice.autoDismissMs);
  }
  function moveNotice(notice, open) {
    const revision = ++notice.revision;
    const from = notice.state ? visualState(notice.card) : {opacity:0,transform:'translateY(-10px) scale(.97)'};
    notice.animation?.cancel();
    notice.state = open ? 'entering' : 'closing';
    notice.card.dataset.state = notice.state;
    notice.card.inert = !open;
    if (open) notice.card.removeAttribute('aria-hidden'); else notice.card.setAttribute('aria-hidden','true');
    const settle = () => {
      if (errorNotice !== notice || notice.revision !== revision) return;
      if (open) {
        notice.state = 'open'; notice.card.dataset.state = 'open';
        scheduleNoticeDismiss(notice);
        return;
      }
      notice.observer.disconnect(); notice.layer.remove(); errorNotice = null;
      const target = notice.target?.isConnected ? notice.target : notice.returnFocus;
      if (notice.restoreFocus && target?.isConnected && !target.disabled && !target.closest('[hidden],[inert]') && target.getClientRects().length) target.focus({preventScroll:true});
    };
    const frames = open ? [
      {...from,easing:ease},
      {opacity:1,transform:'translateY(2px) scale(1.012)',offset:.62,easing:'ease-out'},
      {opacity:1,transform:'translateY(0) scale(1)'},
    ] : [from,{opacity:0,transform:'translateY(-4px)'}];
    notice.animation = animate(notice.card, frames,
      {duration:open ? 280 : 140,easing:open ? 'linear' : ease,fill:'both'}, settle);
  }
  function dismissNotice() {
    if (!errorNotice || errorNotice.state === 'closing') return;
    clearTimeout(errorNotice.dismissTimer);
    errorNotice.restoreFocus = errorNotice.card.contains(document.activeElement);
    moveNotice(errorNotice,false);
  }
  function setNoticeDetails(notice, open) {
    if (!open && notice.details.contains(document.activeElement)) notice.toggle.focus({preventScroll:true});
    notice.details.hidden = !open;
    notice.toggle.setAttribute('aria-expanded', String(open));
    notice.toggle.textContent = open ? '收起' : '详情';
    scheduleNoticeDismiss(notice);
  }
  function showErrorNotice(message, tone, options) {
    let notice = errorNotice;
    const fresh = !notice;
    if (fresh) {
      const node = (tag, cls, text) => { const el=document.createElement(tag); el.className=cls; if(text)el.textContent=text; return el; };
      const layer=node('div','linger-notice-layer');
      if (typeof layer.showPopover === 'function') layer.setAttribute('popover','manual');
      const card=node('section','linger-notice');
      const mark=node('span','linger-notice-icon'); mark.setAttribute('aria-hidden','true');
      const content=node('div','linger-notice-content');
      content.setAttribute('role','alert'); content.setAttribute('aria-atomic','true');
      const heading=node('div','linger-notice-heading'),title=node('strong','linger-notice-title'),count=node('span','linger-notice-count');
      count.hidden=true; heading.append(title,count);
      const body=node('p','linger-notice-message');
      const actions=node('div','linger-notice-actions');
      const toggle=node('button','linger-notice-toggle','详情'); toggle.type='button';
      toggle.setAttribute('aria-expanded','false'); toggle.setAttribute('aria-controls','linger-notice-details');
      const close=node('button','linger-notice-close'); close.type='button'; close.setAttribute('aria-label','关闭提示'); close.append(feedbackIcon('error')); close.onclick=dismissNotice;
      const details=node('div','linger-notice-details'); details.id='linger-notice-details'; details.hidden=true;
      const raw=node('p','linger-notice-raw'); raw.tabIndex=0;
      raw.setAttribute('role','region'); raw.setAttribute('aria-label','完整提示内容');
      const copyError=node('p','linger-notice-copy-error'); copyError.hidden=true; copyError.setAttribute('role','status');
      const copy=node('button','linger-notice-copy','复制详情'); copy.type='button'; copy.prepend(feedbackIcon('copy'));
      copy.setAttribute('aria-label','复制详情');
      actions.append(toggle,close); content.append(heading,body); details.append(raw,copyError,copy);
      card.append(mark,content,actions,details); layer.append(card);
      notice={layer,card,mark,title,count,body,toggle,details,raw,copy,copyError,revision:0,messageRevision:0,state:'',countValue:0,returnFocus:document.activeElement};
      errorNotice=notice;
      toggle.onclick=()=>setNoticeDetails(notice,notice.details.hidden);
      const updatePointer = event => {
        if (event.pointerType === 'touch') return;
        notice.hovered = event.type === 'pointerenter';
        scheduleNoticeDismiss(notice);
      };
      card.addEventListener('pointerenter',updatePointer);
      card.addEventListener('pointerleave',updatePointer);
      card.addEventListener('focusin',()=>scheduleNoticeDismiss(notice));
      card.addEventListener('focusout',()=>queueMicrotask(()=>scheduleNoticeDismiss(notice)));
      // A popover belongs inside an active native dialog, so it stays reachable
      // above that dialog without making the rest of the application modal.
      notice.observer=new MutationObserver(records=>{
        if (errorNotice===notice && !records.every(record=>notice.layer.contains(record.target))) mountNotice(notice);
      });
      notice.observer.observe(document.documentElement,{childList:true,subtree:true,attributes:true,attributeFilter:['open','inert']});
      copy.onclick=async()=>{
        if(copy.getAttribute('aria-busy')==='true')return;
        notice.copyError.hidden=true;
        const revision=notice.messageRevision;
        const reset=feedback(copy,'pending');
        try{
          if(window.lingerFormat?.copyText)await window.lingerFormat.copyText(notice.message);
          else await navigator.clipboard.writeText(notice.message);
          reset();
          if(errorNotice===notice&&notice.messageRevision===revision)feedback(copy,'success',{message:'异常详情已复制'});
        }catch{
          reset();
          if(errorNotice===notice&&notice.messageRevision===revision){copyError.hidden=false;copyError.textContent='复制失败，可选中文字手动复制。';}
        }
      };
    }
    const key=tone+'\n'+message;
    const repeated=notice.key===key;
    if(!repeated){
      ++notice.messageRevision; feedbackJobs.get(notice.copy)?.cancel();
      notice.key=key;notice.message=String(message);notice.countValue=1;
      notice.raw.textContent=notice.message;notice.copyError.hidden=true;
      setNoticeDetails(notice,false);
      notice.mark.replaceChildren(feedbackIcon('warning'));
    }else notice.countValue++;
    const summary=options.summary || notice.message;
    const title=options.title || (tone==='error'?'操作未完成':'需要留意');
    if(notice.body.textContent!==summary)notice.body.textContent=summary;
    if(notice.title.textContent!==title)notice.title.textContent=title;
    notice.card.dataset.tone=tone;
    notice.count.hidden=notice.countValue<2;notice.count.textContent='× '+notice.countValue;
    notice.count.setAttribute('aria-label','相同异常 '+notice.countValue+' 次');
    notice.target=options.target;
    notice.autoDismissMs=options.autoDismissMs;
    if(!notice.card.contains(document.activeElement)&&document.activeElement!==document.body)notice.returnFocus=document.activeElement;
    mountNotice(notice);
    if(fresh||notice.state==='closing')moveNotice(notice,true);
    else scheduleNoticeDismiss(notice);
  }
  document.addEventListener('visibilitychange',()=>{
    if(errorNotice)scheduleNoticeDismiss(errorNotice);
  });
  document.addEventListener('keydown',event=>{
    if(event.key==='Escape'&&!event.isComposing&&errorNotice&&errorNotice.state!=='closing'){
      event.preventDefault();event.stopImmediatePropagation();dismissNotice();
    }
  },true);
  function feedbackSurface() {
    const layers = [...document.querySelectorAll('dialog[open],.sheet:not([hidden]),.linger-compose-overlay,.linger-ui-settings')]
      .filter(el => !el.inert && el.getClientRects().length && getComputedStyle(el).visibility !== 'hidden');
    return layers.at(-1) || [...document.querySelectorAll('.linger-ui-composer,.composer')]
      .find(el => el.getClientRects().length && !el.closest('[hidden],[inert]')) || document.body;
  }
  let surfaceSignal = null;
  function notify(message, tone = 'success', options = {}) {
    if (!message) return;
    options ||= {};
    // Legacy call sites default to success even for partial/unconfirmed work.
    const copiedPath=/^已复制(?:完整)?路径[：:]/.test(String(message));
    if (tone === 'success' && !options.confirmed && !copiedPath && /失败|错误|异常|未(?:成功|完成|应用|发送|确认)|无法|不能|待核对|\b(?:error|failed|failure|timeout|denied)\b/i.test(String(message))) tone = 'warning';
    if (tone === 'warning' || tone === 'error') {
      surfaceSignal?.cancel();
      showErrorNotice(message,tone,options);
      return;
    }
    const surface = options.surface?.isConnected ? options.surface : feedbackSurface();
    // Navigation can move feedback from body to a composer or sheet. Keep one
    // active notice for this document instead of stranding one on each surface.
    surfaceSignal?.cancel();
    const state = tone === 'success' && /排队|队列/.test(String(message)) ? 'queued' : tone;
    if (options.target?.isConnected) feedback(options.target, state, { message });
    else announce(message);
    // Routine results are graphic-only. They must not dismiss an unresolved error.
    if (options.target?.isConnected) return;
    const signal = document.createElement('span');
    signal.className = 'linger-feedback-signal'; signal.dataset.tone = tone;
    signal.setAttribute('aria-hidden', 'true'); signal.append(feedbackIcon(state));
    const position = surface.style.position;
    if (getComputedStyle(surface).position === 'static') surface.style.position = 'relative';
    surface.append(signal);
    let timer;
    const cancel = () => {
      clearTimeout(timer); signal.remove(); surface.style.position = position;
      if (surfaceSignal?.cancel === cancel) surfaceSignal = null;
    };
    surfaceSignal = { cancel };
    timer = setTimeout(cancel, 1400);
  }
  // The caller owns disabled state and the real operation lifetime. This only
  // paints feedback, so cancellation and late receipts keep their existing rules.
  function busy(el, pending) {
    if (!el) return;
    el.classList.toggle('linger-action-busy', !!pending);
    el.setAttribute('aria-busy', String(!!pending));
  }
  window.lingerInteractions = { number, strip, dragStrip, capture, play, panel, reveal, view, cancelView, chatJumps, hold, send, busy, feedback, notify, announce, reduced,
    groupRowEnter: (el, done) => groupRow(el, done, true),
    groupRowLeave: (el, done) => groupRow(el, done, false), groupRowCancel,
    groupRowFinish: el => { groupRowCancel(el); interruptedGroupRows.delete(el); },
    mobileGroupCapture, mobileGroupPrepare, mobileGroupPlay, mobileGroupReconcile, mobileGroupFinish, mobileGroupCancelReveal,
    mobileGroupActive: container => mobileGroupSequences.has(container) };
  function boot() {
    document.querySelectorAll('.linger-ui-sidebar__status-filter,#status-filter').forEach(el => {
      strip(el);
      el.querySelectorAll('.linger-ui-sidebar__status-chip-count,.status-chip-count').forEach(number);
    });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot, { once: true });
  else boot();
})();
