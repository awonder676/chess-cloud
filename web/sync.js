// The Sync window: your own games from Lichess and Chess.com, and recent tournament games.
window.TalonSync = (() => {
  const dialog = $('onlineImportDialog');
  const SITES = { lichess: 'Lichess', chesscom: 'Chess.com' };
  let tab = 'lichess';
  let busy = false;

  function showTab(name) {
    tab = name;
    for (const b of $('syncTabs').children) {
      b.classList.toggle('active', b.dataset.sync === name);
      b.setAttribute('aria-selected', String(b.dataset.sync === name));
    }
    for (const el of dialog.querySelectorAll('[data-for]')) el.hidden = !el.dataset.for.split(' ').includes(name);
    // A number left in the other site's hidden field must not hold up this one.
    $('oiMonths').disabled = name !== 'chesscom';
    if (!busy) {
      $('oiError').textContent = '';
      $('oiStatus').textContent = '';
    }
    if (name === 'broadcasts') {
      TalonLive.opened(false);
      TalonLive.loadChoices();
    }
    if (name === 'twic') TalonTwic.opened();
    if (name === 'broadcasts' || name === 'lichess') followAccount();
  }

  // The bar under a download. Without a known end it only moves.
  function showBar(id, s) {
    const bar = $(id);
    bar.hidden = !s.running;
    if (s.fraction) bar.value = s.fraction;
    else bar.removeAttribute('value');
  }

  // What a download brought: pairs of a name and an amount.
  function showCounts(id, rows) {
    $(id).replaceChildren(...rows.map(([name, amount]) => {
      const row = document.createElement('li');
      const left = document.createElement('span');
      const right = document.createElement('span');
      left.textContent = left.title = name;
      right.textContent = amount;
      row.append(left, right);
      return row;
    }));
  }

  function open(name = tab) {
    const saved = cfg.onlineSync || {};
    if (!busy) {
      $('oiChessComUser').value = saved.chesscom_user || '';
      $('oiLichessUser').value = saved.lichess_user || '';
      $('oiTargetDb').value = saved.target_path || 'OnlineGames.pgn';
      $('oiTimeClass').value = saved.time_class || 'all';
      $('oiMonths').value = saved.max_months ?? 6;
      $('oiMaxGames').value = saved.max_games ?? 400;
      $('oiTtOnly').checked = Boolean(saved.titled_tuesday_only);
    }
    showTab(name);
    if (!dialog.open) dialog.showModal();
  }

  // The optional Lichess sign-in. The token stays in the backend. This page only sees the name.
  const ACCOUNT = '/api/db/live/account';
  let account = {};
  let following = false;

  function showAccount(status) {
    account = status;
    const { name, waiting, error } = status;
    $('lichessNote').textContent = name ? `Signed in to Lichess as ${name}.`
      : waiting ? 'Finish in your browser.' : error || '';
    $('lichessSignBtn').textContent = name ? 'Sign out'
      : waiting || error ? 'Sign in again' : 'Sign in to Lichess for faster downloads';
  }

  // Asks once, and keeps asking only while the browser is open for a sign-in.
  async function followAccount() {
    if (following) return;
    following = true;
    try {
      showAccount(await bridgeFetch(ACCOUNT));
      while (account.waiting && dialog.open) {
        await new Promise(resolve => setTimeout(resolve, 1000));
        showAccount(await bridgeFetch(ACCOUNT));
      }
    } catch {
      // Nothing here is needed, so a server that cannot answer is no reason for an error.
    } finally {
      following = false;
    }
  }

  $('lichessSignBtn').onclick = async () => {
    const out = Boolean(account.name);
    $('lichessSignBtn').disabled = true;
    try {
      showAccount(await bridgeFetch(ACCOUNT, { method: out ? 'DELETE' : 'POST' }));
      if (out) return;
      // Talon.exe opens the page in the normal browser.
      if (window.ipc) window.ipc.postMessage('open-link:lichess-sign-in');
      else window.open(`${localBaseUrl()}/lichess-sign-in`, '_blank', 'noopener');
      followAccount();
    } catch (err) {
      $('lichessNote').textContent = err.message;
    } finally {
      $('lichessSignBtn').disabled = false;
    }
  };

  async function sync(site) {
    const settings = {
      chesscom_user: $('oiChessComUser').value.trim() || null,
      lichess_user: $('oiLichessUser').value.trim() || null,
      target_path: $('oiTargetDb').value.trim() || 'OnlineGames.pgn',
      time_class: $('oiTimeClass').value,
      // An emptied box means the usual number, not zero.
      max_months: $('oiMonths').value === '' ? 6 : Number($('oiMonths').value),
      max_games: Number($('oiMaxGames').value) || 400,
      titled_tuesday_only: $('oiTtOnly').checked,
    };
    const other = site === 'lichess' ? 'chesscom_user' : 'lichess_user';
    if (!settings[`${site}_user`]) {
      $('oiError').textContent = `Enter a ${SITES[site]} username.`;
      return;
    }
    cfg.onlineSync = settings;
    writeJSON(STORAGE_CFG, cfg);

    busy = true;
    $('oiSubmitBtn').disabled = true;
    $('oiSubmitBtn').textContent = 'Syncing…';
    $('oiError').textContent = '';
    $('oiStatus').textContent = `Checking ${SITES[site]} for new games. This can take ${settings.max_games > 1000 ? 'a few minutes' : 'up to a minute'}…`;
    // Closed meanwhile: only say how it went, and leave the screen alone.
    const problem = text => dialog.open ? $('oiError').textContent = text : toast(text);
    try {
      const res = await bridgeFetch('/api/mywork/import-online', {
        method: 'POST',
        body: JSON.stringify({
          ...settings,
          [other]: null,
          titled_tuesday_only: site === 'chesscom' && settings.titled_tuesday_only,
        }),
      });
      const summary = res.added
        ? `Added ${res.added} new game${res.added === 1 ? '' : 's'} to ${res.path}`
        : res.skipped_duplicates ? `No new games. ${res.path} is up to date`
        : `${SITES[site]} has no games that match these choices`;
      invalidateMyWorkCache(res.path);
      const show = dialog.open && res.added && !res.warnings?.length && !$('databasesView').hidden;
      if (res.warnings?.length || (!res.added && !res.skipped_duplicates)) problem([`${summary}.`, ...res.warnings].join(' '));
      else {
        dialog.close();
        toast(summary);
      }
      if (!res.added) return;
      if (!$('databasesView').hidden) await loadDatabasesWindow();
      loadMyWorkTree();
      if (show) openOrFocusDbmTab('mywork', res.path, res.path.replace(/\.pgn$/i, ''));
    } catch (err) {
      problem((err.message || 'Sync failed').replace(/^\d{3} /, ''));
    } finally {
      busy = false;
      $('oiSubmitBtn').disabled = false;
      $('oiSubmitBtn').textContent = 'Sync Games';
      $('oiStatus').textContent = '';
    }
  }

  for (const b of $('syncTabs').children) b.onclick = () => showTab(b.dataset.sync);
  $('onlineImportForm').onsubmit = e => {
    e.preventDefault();
    if (!busy && SITES[tab]) sync(tab);
  };
  $('syncShowLiveBtn').onclick = () => {
    dialog.close();
    TalonLive.showAll();
  };
  $('dbmOnlineSyncBtn').onclick = () => open();
  return { open, showBar, showCounts };
})();
