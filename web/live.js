// Latest games, in the Find games and Sync windows: the update button, its note, what to download,
// and the search of the saved games. Searching reads local data only. Nothing here runs until one of
// them is opened.
window.TalonLive = (() => {
  const STALE_SECONDS = 120;
  const notes = [$('liveNote'), $('syncLiveNote')];
  const buttons = [$('liveUpdateBtn'), $('syncLiveBtn')];
  let polling = false;
  let running = false;

  const say = text => { for (const note of notes) note.textContent = text; };
  // In the Sync window the same button stops a running download.
  function allowUpdate(on) {
    running = !on;
    buttons[0].disabled = !on;
    buttons[1].textContent = on ? 'Get games' : 'Stop';
    for (const id of ['liveEvent', 'liveMax']) $(id).disabled = !on;
  }

  const count = (n, word) => `${n.toLocaleString()} ${word}${n === 1 ? '' : 's'}`;

  const duration = seconds => seconds < 10 ? 'a few seconds' : seconds < 90
    ? `about ${Math.ceil(seconds / 5) * 5} seconds` : `about ${Math.round(seconds / 60)} minutes`;

  // A picked event comes whole unless a number is chosen. Lichess only says how many games each
  // player has played, so the number of games is an estimate.
  async function eventPicked() {
    const event = $('liveEvent').value;
    $('liveMax').options[0].text = event ? 'Whole tournament' : 'All new games';
    $('liveMax').value = event ? '' : cfg.liveMax || '';
    if (!event) return show(await bridgeFetch('/api/db/live'));
    $('syncLiveNote').textContent = 'Counting games…';
    const found = await bridgeFetch(`/api/db/live/estimate?event=${encodeURIComponent(event)}`).catch(() => null);
    if ($('liveEvent').value !== event || running) return;
    $('syncLiveNote').textContent = !found ? 'Lichess does not say how many games this event has.'
      : found.games ? `About ${count(found.games, 'new game')}, ${duration(found.seconds)}.` : 'All its games so far are saved.';
  }

  function updatedAt(seconds) {
    const d = new Date(seconds * 1000);
    const time = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
    return d.toDateString() === new Date().toDateString()
      ? time : `${d.toLocaleDateString([], { month: 'short', day: 'numeric' })}, ${time}`;
  }

  function noteText(s) {
    if (s.running) {
      if (s.waiting) return `Lichess asked for a one-minute pause. ${count(s.games, 'game')} ready to search.`;
      const step = s.events_total ? ` · event ${Math.min(s.events_done + 1, s.events_total)} of ${s.events_total}` : '';
      if (s.expected) {
        const left = s.seconds_left == null ? '' : ` · ${duration(s.seconds_left)} left`;
        return `Getting games… ${s.received.toLocaleString()} of about ${s.expected.toLocaleString()}${left}`;
      }
      return `Getting games… ${s.added.toLocaleString()} new${step}`;
    }
    const saved = s.last_updated
      ? `${count(s.games, 'latest game')} · updated ${updatedAt(s.last_updated)}`
      : s.games ? `${count(s.games, 'latest game')} saved` : '';
    if (s.error) return saved ? `${s.error} ${saved}` : s.error;
    return saved || 'Recent tournament games from Lichess';
  }

  function show(s) {
    say(noteText(s));
    for (const note of notes) note.classList.toggle('live-problem', Boolean(s.error) && !s.running);
    allowUpdate(!s.running);
    TalonSync.showBar('syncLiveBar', s);
    TalonSync.showCounts('syncLiveEvents', (s.events || []).map(e =>
      [e.name, e.added ? `${e.added.toLocaleString()} new` : `${e.updated.toLocaleString()} updated`]));
    $('syncShowLiveBtn').disabled = !s.games;
    if (!s.games && !s.running && !s.error) $('syncLiveNote').textContent = 'No games saved yet.';
  }

  // Asked for when the Broadcasts tab opens. Without internet the first choice still works.
  async function loadChoices() {
    const select = $('liveEvent');
    if (!select.value) $('liveMax').value = cfg.liveMax || '';
    const events = await bridgeFetch('/api/db/live/events').catch(() => []);
    if (!Array.isArray(events) || !events.length) return;
    const chosen = select.value;
    select.replaceChildren(select.options[0], ...events.map(e => new Option(e.playing ? `${e.name} (playing now)` : e.name, e.id)));
    if (events.some(e => e.id === chosen)) select.value = chosen;
    else if (chosen) eventPicked();
  }

  // Follows a running download, then stops. There is no timer the rest of the time.
  async function follow(s) {
    if (polling) return;
    polling = true;
    try {
      while (s.running) {
        await new Promise(resolve => setTimeout(resolve, 500));
        s = await bridgeFetch('/api/db/live');
        show(s);
      }
      const home = !$('databasesView').hidden && !$('databasesView').classList.contains('db-opened');
      if (s.added && home) loadDatabasesWindow();
      if (s.added && !$('filterDialog').open && !$('onlineImportDialog').open) toast(`${count(s.added, 'new game')} ready in Find games`);
    } catch (err) {
      say(err.message);
      allowUpdate(true);
    } finally {
      polling = false;
    }
  }

  async function update(wanted = {}) {
    allowUpdate(false);
    try {
      const s = await bridgeFetch('/api/db/live', { method: 'POST', body: JSON.stringify(wanted) });
      show(s);
      follow(s);
    } catch (err) {
      say(err.message);
      allowUpdate(true);
    }
  }

  async function getOrStop() {
    if (running) {
      buttons[1].textContent = 'Stopping…';
      await bridgeFetch('/api/db/live', { method: 'DELETE' }).catch(err => say(err.message));
      return;
    }
    const max_games = Number($('liveMax').value) || null;
    const event = $('liveEvent').value || null;
    if (!event) {
      cfg.liveMax = max_games;
      writeJSON(STORAGE_CFG, cfg);
    }
    update({ max_games, event });
  }

  // Called when Find games opens. After a full download, opening it brings the games up to date by
  // itself while the search is being typed. The Sync window passes false, because there you choose.
  async function opened(refresh = true) {
    try {
      const s = await bridgeFetch('/api/db/live');
      show(s);
      if (s.running) follow(s);
      else if (refresh && s.last_updated && Date.now() / 1000 - s.last_updated > STALE_SECONDS) update();
      else if (!refresh && $('liveEvent').value) eventPicked();
    } catch {
      say('');
    }
  }

  // Rows to put above the other results. A search inside chosen databases leaves them out.
  async function search(scope, filter, signal) {
    if (scope === 'selected' || /^(path|kept):/.test(scope)) return [];
    const q = new URLSearchParams({ limit: scope === 'latest' ? '1000' : '200' });
    const names = { white: 'white', black: 'black', event: 'event', eco: 'eco', result: 'result',
      sort: 'sort', fen: 'fen', ignoreColors: 'ignore_colors', minElo: 'min_elo', minYear: 'min_year', maxYear: 'max_year' };
    for (const [from, to] of Object.entries(names)) if (filter[from]) q.set(to, String(filter[from]));
    const data = await bridgeFetch(`/api/db/live/search?${q}`, { signal });
    return data.games;
  }

  // Opens the database of saved games.
  async function showAll() {
    switchMainView('databases', true);
    await loadDatabasesWindow();
    TalonDatabases.open('broadcasts');
  }

  buttons[0].onclick = () => update();
  buttons[1].onclick = getOrStop;
  $('liveEvent').onchange = eventPicked;
  return { opened, loadChoices, search, showAll };
})();
