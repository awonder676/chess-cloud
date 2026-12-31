// Latest games in the Find games window: the update button, its note, and the search of the
// saved games. Searching reads local data only. Nothing here runs until Find games is opened.
window.TalonLive = (() => {
  const STALE_SECONDS = 120;
  let polling = false;

  const count = (n, word) => `${n.toLocaleString()} ${word}${n === 1 ? '' : 's'}`;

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
      return `Getting games… ${s.added.toLocaleString()} new${step}`;
    }
    const saved = s.last_updated
      ? `${count(s.games, 'latest game')} · updated ${updatedAt(s.last_updated)}`
      : s.games ? `${count(s.games, 'latest game')} saved` : '';
    if (s.error) return saved ? `${s.error} ${saved}` : s.error;
    return saved || 'Recent tournament games from Lichess';
  }

  function show(s) {
    $('liveNote').textContent = noteText(s);
    $('liveNote').classList.toggle('live-problem', Boolean(s.error) && !s.running);
    $('liveUpdateBtn').disabled = s.running;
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
      if (s.added && !$('filterDialog').open) toast(`${count(s.added, 'new game')} ready in Find games`);
    } catch (err) {
      $('liveNote').textContent = err.message;
      $('liveUpdateBtn').disabled = false;
    } finally {
      polling = false;
    }
  }

  async function update() {
    $('liveUpdateBtn').disabled = true;
    try {
      const s = await bridgeFetch('/api/db/live', { method: 'POST' });
      show(s);
      follow(s);
    } catch (err) {
      $('liveNote').textContent = err.message;
      $('liveUpdateBtn').disabled = false;
    }
  }

  // Called whenever Find games opens. After the button was used once, opening the window
  // brings the games up to date by itself while the search is being typed.
  async function opened() {
    try {
      const s = await bridgeFetch('/api/db/live');
      show(s);
      if (s.running) follow(s);
      else if (s.last_updated && Date.now() / 1000 - s.last_updated > STALE_SECONDS) update();
    } catch {
      $('liveNote').textContent = '';
    }
  }

  // Rows to put above the other results. A search inside chosen databases leaves them out.
  async function search(scope, filter, signal) {
    if (scope === 'selected' || scope.startsWith('path:')) return [];
    const q = new URLSearchParams({ limit: scope === 'latest' ? '1000' : '200' });
    const names = { white: 'white', black: 'black', event: 'event', eco: 'eco', result: 'result',
      sort: 'sort', fen: 'fen', ignoreColors: 'ignore_colors', minElo: 'min_elo', minYear: 'min_year', maxYear: 'max_year' };
    for (const [from, to] of Object.entries(names)) if (filter[from]) q.set(to, String(filter[from]));
    const data = await bridgeFetch(`/api/db/live/search?${q}`, { signal });
    return data.games;
  }

  $('liveUpdateBtn').onclick = update;
  return { opened, search };
})();
