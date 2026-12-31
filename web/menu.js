// The File, Edit, View and Help menus. Each item runs a command that exists elsewhere in Talon.
// A menu is built when it opens, so its items always match the current screen.
window.TalonMenu = (() => {
  const bar = $('menuBar');
  const panel = $('menuPanel');
  let open = null;

  const onBoard = () => $('databasesView').hidden;
  const click = id => () => $(id).click();
  const LINKS = {
    guide: 'https://github.com/awonder676/Talon/blob/main/GUIDE.md',
    issues: 'https://github.com/awonder676/Talon/issues',
  };
  // Talon.exe opens these two pages in the normal browser. Its own window never leaves the app.
  const openLink = name => () => {
    if (window.ipc) window.ipc.postMessage(`open-link:${name}`);
    else window.open(LINKS[name], '_blank', 'noopener');
  };

  function deleteVariation() {
    pushUndoState();
    const kept = study.deleteLine(cursor);
    if (!kept) return;
    cursor = kept.length;
    rebuildPosition();
    markBoardDirty(true);
    saveLocalStudy();
    renderAll();
    scheduleAnalyze();
  }

  function pastePgn() {
    navigator.clipboard.readText()
      .then(text => text.trim() ? handlePastedPgnText(text) : toast('Nothing to paste'))
      .catch(() => toast('Press Ctrl+V to paste'));
  }

  // [label, shortcut, action, enabled, checked]. null is a line between groups.
  const MENUS = {
    file: () => [
      ['New Board', 'Ctrl+N', openNewBoard],
      ['New Database…', '', () => { switchMainView('databases'); $('dbmNewDbBtn').click(); }],
      null,
      ['Import Databases or PGN Files…', '', click('dbmImportCenterBtn')],
      ['Load PGN or FEN Text…', '', click('importBtn'), onBoard()],
      ['Sync My Online Games…', '', () => TalonSync.open()],
      ['Get Recent Tournament Games…', '', () => TalonSync.open('broadcasts')],
      null,
      ['Save Game', 'Ctrl+S', () => quickSaveMyWork(), onBoard()],
      ['Save Game As…', 'Ctrl+Shift+S', () => openSaveDialog(), onBoard()],
      ['Export Game as PGN', '', click('downloadPgnBtn'), onBoard()],
      null,
      ['Settings…', '', click('generalSettingsBtn')],
    ],
    edit: () => [
      ['Undo', 'Ctrl+Z', undoStudy, onBoard() && undoStack.length > 0],
      ['Redo', 'Ctrl+Shift+Z', redoStudy, onBoard() && redoStack.length > 0],
      null,
      ['Copy Game', 'Ctrl+C', () => copyText(buildRichPgnDocument(activeGameHeaders), 'Copied PGN to clipboard'), onBoard()],
      ['Copy Position (FEN)', '', click('copyFenBtn'), onBoard()],
      ['Paste PGN or FEN', 'Ctrl+V', pastePgn, onBoard()],
      null,
      ['Game Info…', '', click('boardEditInfoBtn'), onBoard()],
      ['Delete Variation', 'Ctrl+Y', deleteVariation, onBoard() && cursor > 0],
      null,
      ['Find Games…', 'Ctrl+F', () => openFilterDialog()],
    ],
    view: () => [
      ['Databases', '', () => { closeDatabaseFullView(); switchMainView('databases'); }, true, !onBoard()],
      ['Board', '', () => switchMainView('board'), true, onBoard()],
      null,
      ['Database Pane', '', () => togglePane('db'), onBoard(), onBoard() && cfg.showDb],
      ['Notation Pane', '', () => togglePane('notation'), onBoard(), onBoard() && cfg.showNotation],
      ['Engines Pane', '', () => togglePane('engines'), onBoard(), onBoard() && cfg.showEngines],
      ['Switch Layout', '', click('layoutPresetBtn'), onBoard()],
      ['Flip Board', 'F', click('flipBtn'), onBoard()],
      null,
      ['Hide Databases Under 5 Games', '', toggleSmallDbs, !onBoard() && cfg.homeLayout !== 'B', cfg.hideSmallDbs],
      ['Refresh Databases', '', () => loadDatabasesWindow(), !onBoard()],
      null,
      ['Board and Appearance…', '', () => openAppearanceDialog()],
      [cfg.uiTheme === 'light' ? 'Dark Mode' : 'Light Mode', '', click('uiThemeToggle')],
    ],
    help: () => [
      ['Keyboard Shortcuts', '', showShortcuts],
      ['Talon Guide (opens in browser)', '', openLink('guide')],
      ['Report a Problem (opens in browser)', '', openLink('issues')],
      null,
      ['About Talon', '', showAbout],
    ],
  };

  const buttons = () => [...bar.querySelectorAll('[data-menu]')];
  const items = () => [...panel.querySelectorAll('button:not(:disabled)')];

  function close() {
    if (!open) return;
    open.setAttribute('aria-expanded', 'false');
    // Otherwise Space and Enter would press the menu again instead of reaching the board.
    if (bar.contains(document.activeElement)) document.activeElement.blur();
    panel.hidden = true;
    open = null;
  }

  function show(button, focusFirst = false) {
    hideGenericCtx();
    if (open) open.setAttribute('aria-expanded', 'false');
    open = button;
    button.setAttribute('aria-expanded', 'true');
    panel.replaceChildren(...MENUS[button.dataset.menu]().map(item => {
      if (!item) {
        const line = document.createElement('div');
        line.className = 'ctx-sep';
        return line;
      }
      const [label, shortcut, action, enabled = true, checked] = item;
      const b = document.createElement('button');
      b.type = 'button';
      b.disabled = !enabled;
      b.setAttribute('role', checked === undefined ? 'menuitem' : 'menuitemcheckbox');
      if (checked !== undefined) b.setAttribute('aria-checked', String(Boolean(checked)));
      const name = document.createElement('span');
      name.textContent = label;
      const keys = document.createElement('kbd');
      keys.textContent = shortcut;
      b.append(name, keys);
      b.onclick = () => { close(); action(); };
      return b;
    }));
    panel.setAttribute('aria-label', button.textContent);
    panel.hidden = false;
    const at = button.getBoundingClientRect();
    panel.style.top = `${at.bottom + 3}px`;
    panel.style.left = `${Math.max(6, Math.min(at.left, window.innerWidth - panel.offsetWidth - 6))}px`;
    (focusFirst && items()[0] || button).focus();
  }

  for (const button of buttons()) {
    button.onclick = e => open === button ? close() : show(button, e.detail === 0);
    button.onpointerenter = () => { if (open && open !== button) show(button); };
  }

  bar.onkeydown = e => {
    if (!open || e.ctrlKey || e.altKey || e.metaKey) return;
    const all = items();
    const at = all.indexOf(document.activeElement);
    const step = by => all[(at + by + all.length) % all.length].focus();
    const turn = by => {
      const list = buttons();
      show(list[(list.indexOf(open) + by + list.length) % list.length], true);
    };
    const keys = {
      ArrowDown: () => step(1), ArrowUp: () => at < 0 ? all.at(-1).focus() : step(-1),
      ArrowRight: () => turn(1), ArrowLeft: () => turn(-1),
      Home: () => all[0].focus(), End: () => all.at(-1).focus(),
      Escape: close, Tab: close,
    };
    // The board and the game list use the same keys.
    if (e.key !== 'Tab') e.stopPropagation();
    if (keys[e.key]) {
      if (e.key !== 'Tab') e.preventDefault();
      keys[e.key]();
    }
  };
  document.addEventListener('pointerdown', e => { if (open && !bar.contains(e.target)) close(); }, true);
  // Shortcuts such as Ctrl+N still work while a menu is open.
  document.addEventListener('keydown', e => { if (open && e.ctrlKey && e.key !== 'Control') close(); }, true);
  window.addEventListener('blur', close);
  window.addEventListener('resize', close);

  const SHORTCUTS = [
    ['Anywhere', [
      ['Ctrl+N', 'New board'],
      ['Ctrl+F', 'Find games'],
    ]],
    ['Board', [
      ['← →', 'Previous or next move'],
      ['↑ ↓', 'Move on the row above or below in the notation'],
      ['Home, End', 'Start or end of the game'],
      ['Ctrl+S', 'Save the game'],
      ['Ctrl+Shift+S', 'Save the game as'],
      ['Ctrl+Z, Ctrl+Shift+Z', 'Undo, redo'],
      ['Ctrl+C, Ctrl+V', 'Copy the game, paste PGN or FEN'],
      ['Ctrl+Y', 'Delete the variation'],
      ['Alt+↑', 'Promote the variation'],
      [']', 'Remove the moves after this one'],
      ['Ctrl+1 to 6', 'Mark the move ! ? !! ?? !? ?!'],
      ['C', 'Write a comment'],
      ['F', 'Flip the board'],
      ['Space', 'Play the engine’s top move'],
      ['X', 'Show the threat'],
      ['Ctrl+Alt+0', 'Insert a null move'],
      ['Ctrl+PageUp, PageDown', 'Previous or next game in the database'],
    ]],
    ['Databases', [
      ['↑ ↓', 'Select a database or game'],
      ['Enter', 'Open it'],
      ['← →', 'Step through the preview game'],
      ['Delete', 'Move the database to Recently Deleted'],
      ['Esc', 'Back to Home'],
    ]],
  ];

  function dialog(title, ...content) {
    const d = document.createElement('dialog');
    d.className = 'dialog-compact help-dialog';
    const h = document.createElement('h2');
    h.textContent = title;
    const foot = document.createElement('footer');
    const done = document.createElement('button');
    done.type = 'button';
    done.className = 'primary';
    done.textContent = 'Close';
    done.onclick = () => d.close();
    foot.append(done);
    d.append(h, ...content, foot);
    d.onclose = () => d.remove();
    document.body.append(d);
    d.showModal();
    done.focus({ preventScroll: true });
    d.scrollTop = 0;
  }

  function showShortcuts() {
    dialog('Keyboard Shortcuts', ...SHORTCUTS.map(([title, rows]) => {
      const table = document.createElement('table');
      table.createCaption().textContent = title;
      for (const [keys, what] of rows) {
        const row = table.insertRow();
        const kbd = document.createElement('kbd');
        kbd.textContent = keys;
        row.insertCell().append(kbd);
        row.insertCell().textContent = what;
      }
      return table;
    }));
  }

  async function showAbout() {
    const note = document.createElement('p');
    note.className = 'note';
    note.textContent = 'Chess databases, opening preparation and engine analysis.';
    let version = '';
    try {
      version = ` ${(await bridgeFetch('/api/talon/identity')).version}`;
    } catch {}
    dialog(`Talon${version}`, note);
  }

  return { close };
})();
