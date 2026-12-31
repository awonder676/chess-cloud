// Databases that are neither the reference nor a PGN file: references that a newer one replaced,
// and the broadcast games saved from Lichess. Loaded before app.js.
window.TalonDatabases = (() => {
  const BROADCASTS = 'broadcasts';
  let list = []; // { key, id, title, games, path }
  let reference = null;

  const get = key => list.find(db => db.key === key);
  const has = key => list.some(db => db.key === key);

  // Reads the list for the library. `status` is the current reference.
  async function load(status) {
    const found = await bridgeFetch('/api/db/others').catch(() => ({}));
    list = (found.kept || []).map(db => ({ key: `kept:${db.key}`, id: db.key, title: db.name, twic: db.twic, games: db.games, path: db.path }));
    if (found.broadcast_games) {
      list.push({ key: BROADCASTS, id: 0, title: 'Lichess Broadcasts', games: found.broadcast_games, path: 'Saved by Sync, Lichess Broadcasts' });
    }
    for (const tab of dbmOpenTabs.filter(t => t.kind === 'other' && !has(t.path))) closeDbmTab(tab.id);
    // Game numbers belong to one reference, so nothing remembered about the last one may stay.
    const changed = reference !== null && status?.key !== undefined && status.key !== reference;
    if (status?.key !== undefined) reference = status.key;
    if (changed) {
      snippetCache.clear();
      if (dbmActiveTabId === 'baza') loadBazaPreview();
    }
  }

  function open(key) {
    openOrFocusDbmTab('other', key, get(key)?.title || key);
  }

  async function makeReference(db) {
    try {
      const res = await localApiFetch('/api/import/attach-ref-db', { method: 'POST', body: JSON.stringify({ path: db.path }) });
      toast(`✓ ${db.title} is the reference now (${res.total_games.toLocaleString()} games)`);
      cachedDbCatalog.fetchedAt = 0;
      await loadDatabasesWindow();
      loadDatabase(true);
    } catch (err) {
      toast(err.message);
    }
  }

  function menu(key) {
    const db = get(key);
    const pinned = (cfg.pinnedDbs || []).includes(key);
    const hidden = (cfg.hiddenDbs || []).includes(key);
    return [
      { label: `📂 Open ${db.title}`, action: () => open(key) },
      { label: `🔍 Search in ${db.title} (Ctrl+F)`, action: () => openFilterDialog('', scopeOf(key)) },
      ...(db.id ? [{ label: '👑 Use as Reference Database', action: () => makeReference(db) }] : []),
      'sep',
      { label: pinned ? '✕ Unpin from Library' : '📌 Pin to Library', action: () => togglePinDb(key, db.title) },
      { label: hidden ? '👁 Unhide Database' : '👁 Hide Database', action: () => toggleHideDatabases([key], !hidden) },
    ];
  }

  // The names used by the search window. Broadcasts keep the one they always had there.
  const scopeOf = key => key === BROADCASTS ? 'latest' : key;
  const scopes = () => list.filter(db => db.id)
    .map(db => new Option(`${db.title} (${formatGameCountShort(db.games)})${db.twic ? '' : ', former reference'}`, db.key));

  // Game ids carry the database in their upper half, and saved broadcasts count from 0xF0000000.
  function rowNumber(g) {
    if (g.live) return dbmOtherKey === BROADCASTS ? g.id - 0xF0000000 + 1 : 'New';
    return (g.id ?? 0) % 2 ** 32 + 1;
  }

  // Fills the game list with one of these databases, filtered by the two quick boxes.
  async function preview(key) {
    const seq = ++dbmPreviewSeq;
    const db = get(key);
    const q = new URLSearchParams();
    const player = $('dbmSearchPlayer').value.trim();
    const event = $('dbmSearchEvent').value.trim();
    if (event) q.set('event', event);
    $('dbmPreviewTitle').textContent = `${db.title} (loading…)`;
    try {
      let data;
      if (db.id) {
        q.set('db', db.id);
        q.set('limit', '200');
        if (player) q.set('player', player);
        data = await bridgeFetch(`/api/db/browse?${q}`);
      } else {
        q.set('limit', '10000');
        q.set('official', 'true');
        q.set('sort', 'newest');
        if (player) { q.set('white', player); q.set('ignore_colors', 'true'); }
        data = await bridgeFetch(`/api/db/live/search?${q}`);
      }
      if (seq !== dbmPreviewSeq) return;
      const all = data.total_games.toLocaleString();
      $('dbmPreviewTitle').textContent = player || event
        ? `${db.title} · ${data.matched_games.toLocaleString()} / ${all} games` : `${db.title} · ${all} games`;
      renderPreviewGamesRows(data.games, null, true);
    } catch (err) {
      if (seq === dbmPreviewSeq) $('dbmPreviewTitle').textContent = `${db.title}: ${err.message}`;
    }
  }

  // The panel is empty, but maybe only because of the filters. Then it says so, with a link that
  // shows those games until the next move and leaves the filters as they are.
  async function explainEmpty(fen, isCurrent) {
    const data = await bridgeFetch(`/api/db/lookup?fen=${encodeURIComponent(fen)}`).catch(() => null);
    const box = $('matchingGames').querySelector('.empty');
    if (!data?.matched_games || !box || !isCurrent()) return;
    const show = document.createElement('button');
    show.type = 'button';
    show.className = 'text-link';
    show.textContent = 'Show';
    show.onclick = () => {
      $('dbStatusBadge').textContent = `${data.matched_games.toLocaleString()} without filters`;
      renderDbResults(data.moves, data.games);
    };
    box.replaceChildren(`${data.matched_games.toLocaleString()} game${data.matched_games === 1 ? '' : 's'} hidden by your filters. `, show);
  }

  // Shows a list of games that is not a database, such as what an update added.
  function showList(title, games) {
    ++dbmPreviewSeq;
    switchMainView('databases', true);
    $('dbmSearchPlayer').value = '';
    $('dbmSearchEvent').value = '';
    dbmCurrentMyWorkPath = null;
    dbmOtherKey = null;
    dbmActiveTabId = '__results__';
    openDatabaseFullView();
    renderDbmTabsBar();
    $('dbmPreviewTitle').textContent = title;
    renderPreviewGamesRows(games, null, true);
  }

  return { explainEmpty, showList, load, get, has, open, menu, scopeOf, scopes, preview, rowNumber, all: () => list };
})();
