// Page changes: a game crossfades in, a database grows out of its card on Home and shrinks back into it.
// The app switches pages at once. This only keeps the old page on screen, without input, until the new one is up.
(() => {
  const view = $('databasesView');
  const board = $('workspace');
  const home = [$('dbmSidebar'), view.querySelector('.dbm-top')];
  const database = [$('dbmBottom'), $('dossier')];
  const EASE = 'cubic-bezier(.2,0,0,1)';
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');

  let opener = null; // The card or row of the last click, if it was on one.
  let undo = [];     // What puts the page back to normal once the change is over.
  let running = [];
  let timer = 0;

  const read = () => ({ board: view.hidden, opened: view.classList.contains('db-opened') });
  const name = s => s.board ? 'board' : s.opened ? 'database' : 'home';
  const apply = s => {
    view.hidden = s.board;
    board.hidden = !s.board;
    view.classList.toggle('db-opened', s.opened);
  };
  let state = read();

  function finish() {
    clearTimeout(timer);
    for (const animation of running) animation.cancel();
    for (const step of undo.reverse()) step();
    running = [];
    undo = [];
  }

  function style(el, props) {
    for (const [prop, value] of Object.entries(props)) {
      const old = [el.style.getPropertyValue(prop), el.style.getPropertyPriority(prop)];
      el.style.setProperty(prop, value, 'important');
      undo.push(() => old[0] ? el.style.setProperty(prop, ...old) : el.style.removeProperty(prop));
    }
  }

  function measure(els) {
    return els.map(el => ({ el, rect: el.getBoundingClientRect(), display: getComputedStyle(el).display }))
      .filter(m => m.display !== 'none');
  }

  // Keeps an element that was just hidden where it was.
  function hold({ el, rect, display }, layer) {
    style(el, {
      display, position: 'fixed', margin: '0', left: `${rect.left}px`, top: `${rect.top}px`,
      width: `${rect.width}px`, height: `${rect.height}px`, 'z-index': layer, 'pointer-events': 'none',
    });
    if (!el.inert) {
      el.inert = true;
      undo.push(() => { el.inert = false; });
    }
  }

  // The rectangle of a card or row, if it can be seen.
  function visibleRect(el) {
    if (!el?.isConnected) return null;
    const r = el.getBoundingClientRect();
    const area = home[1].getBoundingClientRect();
    const middle = r.top + r.height / 2;
    return r.width && middle > area.top && middle < area.bottom ? r : null;
  }

  function cardOf(key) {
    const item = [...home[1].querySelectorAll('[data-db-key]')].find(el => el.dataset.dbKey === key && el.getClientRects().length);
    return item?.closest('.home-db-card, tr');
  }

  function clip(page, card) {
    const px = [card.top - page.top, page.right - card.right, page.bottom - card.bottom, card.left - page.left];
    return `inset(${px.map(v => `${Math.max(0, v)}px`).join(' ')} round 10px)`;
  }

  function play(el, frames, duration, easing = 'linear') {
    running.push(el.animate(frames, { duration, easing, fill: 'both' }));
  }

  function change() {
    const from = state;
    const to = state = read();
    if (name(from) === name(to)) return;
    finish();
    if (reduced.matches || document.hidden || document.body.inert) return;

    // Nothing has been drawn since the switch, so the old page can still be measured.
    apply(from);
    const leaving = measure(from.board ? [board] : to.board ? [view] : from.opened ? database : home);
    let card = name(from) === 'home' && name(to) === 'database' ? visibleRect(opener) : null;
    apply(to);
    watcher.takeRecords();

    const closing = name(from) === 'database' && name(to) === 'home';
    for (const m of leaving) hold(m, closing ? '1' : '0');
    if (from.opened && !to.opened) style($('dbmBackBtn'), { display: 'inline-flex' });
    if (to.board && from.opened !== to.opened) {
      // The databases page went back to Home as it was hidden. Show it as it was.
      for (const el of home) style(el, { display: from.opened ? 'none' : 'flex' });
      const shown = view.classList.contains('is-dossier') ? $('dossier') : $('dbmBottom');
      for (const el of database) style(el, { display: from.opened && el === shown ? 'flex' : 'none' });
    }

    let duration = 160;
    const whole = 'inset(0px 0px 0px 0px round 0px)';
    if (card) {
      const [page] = measure(database);
      style(page.el, { 'z-index': '1' });
      play(page.el, [{ clipPath: clip(page.rect, card) }, { clipPath: whole }], duration, EASE);
      play(page.el, [{ opacity: 0 }, { opacity: 1, offset: 0.45 }, { opacity: 1 }], duration);
    } else if (closing && leaving.length && (card = visibleRect(cardOf(view.dataset.openDb)))) {
      const page = leaving[0];
      play(page.el, [{ clipPath: whole }, { clipPath: clip(page.rect, card) }], duration, EASE);
      play(page.el, [{ opacity: 1 }, { opacity: 1, offset: 0.55 }, { opacity: 0 }], duration);
    } else {
      duration = 200;
      for (const { el } of leaving) play(el, [{ opacity: 1 }, { opacity: 0 }], duration, EASE);
      const entering = to.board ? [board] : from.board ? [view] : to.opened ? database : home;
      for (const { el } of measure(entering)) play(el, [{ opacity: 0 }, { opacity: 1 }], duration, EASE);
    }
    const mine = running;
    Promise.all(mine.map(a => a.finished)).then(() => { if (running === mine) finish(); }, () => {});
    timer = setTimeout(finish, duration + 150); // In case the window stops drawing.
  }

  const watcher = new MutationObserver(change);
  watcher.observe(view, { attributeFilter: ['hidden', 'class'] });
  for (const type of ['click', 'keydown']) {
    document.addEventListener(type, e => {
      opener = type === 'click' ? e.target.closest?.('.home-db-card, #dbmDbList tr') : null;
    }, true);
  }
})();
