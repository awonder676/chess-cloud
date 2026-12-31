// The TWIC tab of the Sync window: adds the weekly games of The Week in Chess to the reference, or
// to a TWIC database of its own. Asks the site only while the tab is open.
window.TalonTwic = (() => {
  const API = '/api/db/twic';
  let status = {};
  let following = false;

  const plural = (n, word) => `${n.toLocaleString()} ${word}${n === 1 ? '' : 's'}`;

  // TWIC 1677 came out on Monday 28 December 2026, and there is one every week.
  function dateOf(issue) {
    const date = new Date(2026, 11, 28 + (issue - 1677) * 7);
    return date.toLocaleDateString([], { month: 'short', day: 'numeric', year: 'numeric' });
  }

  function noteText(s) {
    if (s.running) {
      const at = Math.min(s.weeks.length + 1, s.total);
      return s.total ? `Adding week ${at} of ${s.total}…` : 'Checking for new weeks…';
    }
    if (s.error) return s.error;
    if (!s.newest) return '';
    if (!s.target) return `The newest is TWIC ${s.newest}, ${dateOf(s.newest)}.`;
    const place = s.target === 'reference' ? 'Your reference' : 'Your TWIC database';
    if (!s.missing) return `${place} is up to date: TWIC ${s.newest_here}, ${dateOf(s.newest_here)}.`;
    return `${place} has TWIC up to ${s.newest_here}, ${dateOf(s.newest_here)}. ${plural(s.missing, 'week')} missing.`;
  }

  // How far back to go: only a question when many weeks are missing, or for a new database.
  function fillWeeks(s) {
    const select = $('twicWeeks');
    const choices = [1, 4, 12, 26, 52].filter(n => !s.target || n < s.missing);
    const options = choices.map(n => new Option(n === 1 ? 'Newest week' : `Newest ${n} weeks`, n));
    if (s.target) options.unshift(new Option(`All ${s.missing} missing weeks`, ''));
    if (select.options.length === options.length && select.options[0]?.text === options[0]?.text) return;
    select.replaceChildren(...options);
    select.value = s.target ? '' : '4';
  }

  function show(s) {
    status = s;
    const ready = !s.running && Boolean(s.newest);
    $('twicNote').textContent = noteText(s);
    $('twicNote').classList.toggle('live-problem', Boolean(s.error) && !s.running);
    fillWeeks(s);
    $('twicChoices').hidden = !ready || (s.target ? s.missing <= 4 : false);
    $('twicTargetRow').hidden = Boolean(s.target);
    $('twicTarget').options[0].disabled = !s.can_use_reference;
    if (!s.can_use_reference) $('twicTarget').value = 'separate';
    $('twicBtn').textContent = s.running ? 'Stop' : 'Get latest TWIC';
    $('twicBtn').disabled = !s.running && (!s.newest || (Boolean(s.target) && !s.missing));
    TalonSync.showBar('twicBar', s);
    TalonSync.showCounts('twicWeeksDone', s.weeks.map(w => [
      `TWIC ${w.issue}, ${dateOf(w.issue)}`,
      `${plural(w.games, 'game')}${w.duplicates ? `, ${w.duplicates.toLocaleString()} already here` : ''}`,
    ]));
    $('twicShowBtn').disabled = s.running || !s.count;
  }

  async function follow() {
    if (following) return;
    following = true;
    try {
      while (status.running) {
        await new Promise(resolve => setTimeout(resolve, 300));
        show(await bridgeFetch(API));
      }
      if (!status.count) return;
      cachedDbCatalog.fetchedAt = 0;
      snippetCache.clear();
      if (!$('databasesView').hidden && !$('databasesView').classList.contains('db-opened')) loadDatabasesWindow();
      loadDatabase(true);
      if (!$('onlineImportDialog').open) toast(`${plural(status.count, 'TWIC game')} added`);
    } catch (err) {
      $('twicNote').textContent = err.message;
    } finally {
      following = false;
    }
  }

  async function opened() {
    try {
      const s = await bridgeFetch(API);
      show(s);
      if (s.running) return follow();
      if (!s.newest) $('twicNote').textContent = 'Checking for new weeks…';
      const checked = await bridgeFetch(`${API}?check=true`);
      if (!status.running) show(checked);
    } catch (err) {
      $('twicNote').textContent = err.message;
      $('twicBtn').disabled = true;
    }
  }

  async function getOrStop() {
    if (status.running) {
      $('twicBtn').textContent = 'Stopping…';
      return bridgeFetch(API, { method: 'DELETE' }).catch(err => { $('twicNote').textContent = err.message; });
    }
    const target = status.target || $('twicTarget').value;
    if (target === 'reference' && status.first_update
      && !window.confirm('Older versions of Talon will still open your reference database after this, but can no longer import into it. This is only asked once.\n\nAdd the TWIC games?')) return;
    const weeks = $('twicChoices').hidden ? null : Number($('twicWeeks').value) || null;
    try {
      show(await bridgeFetch(API, { method: 'POST', body: JSON.stringify({ weeks, target }) }));
      follow();
    } catch (err) {
      $('twicNote').textContent = err.message;
    }
  }

  // Lists only the games of the last update.
  async function showAdded() {
    const { key, first, count, weeks } = status;
    try {
      const data = await bridgeFetch(`${API}/games?db=${key}&first=${first}&count=${count}`);
      $('onlineImportDialog').close();
      const issues = weeks.map(w => w.issue);
      const name = issues.length > 1 ? `TWIC ${issues[0]} to ${issues.at(-1)}` : `TWIC ${issues[0]}`;
      const some = data.games.length < data.total_games ? `, showing the ${data.games.length.toLocaleString()} highest rated` : '';
      TalonDatabases.showList(`${name} · ${plural(data.total_games, 'game')}${some}`, data.games);
    } catch (err) {
      $('twicNote').textContent = err.message;
    }
  }

  $('twicBtn').onclick = getOrStop;
  $('twicShowBtn').onclick = showAdded;
  return { opened };
})();
