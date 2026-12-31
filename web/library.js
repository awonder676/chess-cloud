// How the library page looks: its icons, dates and database cards. Loaded before app.js.
window.TalonLibrary = (() => {
  const icon = id => `<svg aria-hidden="true"><use href="#${id}"/></svg>`;

  // Menu labels are written with a leading symbol. Each is shown as a line icon instead.
  const MENU_ICONS = {
    '📂': 'folder', '👑': 'star', '📁': 'folder', '👤': 'person', '👁': 'eye', '🌲': 'tree', '📌': 'pin', '✕ Unpin': 'pin',
    '🗑': 'trash', '📥': 'upload', '🎯': 'target', '☁': 'cloud', '⬇': 'download', '⚙': 'gear', '⭐': 'star',
  };
  function menuHtml(label) {
    const key = Object.keys(MENU_ICONS).find(k => label.startsWith(k));
    if (!key) return escHtml(label);
    return icon(MENU_ICONS[key]) + escHtml(label.replace(/^[^\p{L}\p{N}]+/u, ''));
  }

  function shortDate(ms, now = new Date()) {
    if (!ms) return '—';
    const d = new Date(ms);
    const midnight = daysAgo => new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo);
    if (d >= midnight(0) && d < midnight(-1)) return 'today';
    if (d >= midnight(1) && d < midnight(0)) return 'yesterday';
    const year = d.getFullYear() === now.getFullYear() ? undefined : 'numeric';
    return d.toLocaleDateString('en-US', { month: 'short', day: 'numeric', year });
  }
  const fullDate = ms => ms ? new Date(ms).toLocaleString('en-US', { dateStyle: 'long', timeStyle: 'short' }) : '';
  const dateHtml = ms => `<span title="${fullDate(ms)}">${shortDate(ms)}</span>`;

  function cardHtml(db, isDefaultRef) {
    const name = db.isRef ? getRefDbShortLabel() : db.title;
    return `
      ${renderDbIconHtml(db.key, db.title)}
      <div class="home-dbc-text">
        <div class="home-dbc-head">
          <span class="home-dbc-name" title="${escHtml(db.title)}">${escHtml(name)}</span>
          ${isDefaultRef ? `<span class="home-dbc-mark is-ref" title="Default Reference Database">${icon('star')}</span>` : ''}
          ${db.isPinned ? `<span class="home-dbc-mark" title="Pinned">${icon('pin')}</span>` : ''}
        </div>
        <div class="home-dbc-meta">${escHtml(db.gamesStr)} ${db.gamesStr === '1' ? 'game' : 'games'} · ${db.note || (db.isRef ? 'reference' : dateHtml(db.modMs))}</div>
      </div>
      <div class="home-dbc-actions">
        ${db.isOther ? '' : '<button type="button" data-act-players>Players</button><button type="button" data-act-tree>Tree</button>'}
        <button type="button" data-act-hide title="${db.isHidden ? 'Unhide database' : 'Hide database (find it later under More, Hidden)'}">${icon('eye')}</button>
      </div>`;
  }

  return { icon, menuHtml, shortDate, fullDate, dateHtml, cardHtml };
})();
