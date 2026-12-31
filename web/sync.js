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
    if (!busy) {
      $('oiError').textContent = '';
      $('oiStatus').textContent = '';
    }
    if (name === 'broadcasts') TalonLive.opened();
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

  async function sync(site) {
    const settings = {
      chesscom_user: $('oiChessComUser').value.trim() || null,
      lichess_user: $('oiLichessUser').value.trim() || null,
      target_path: $('oiTargetDb').value.trim() || 'OnlineGames.pgn',
      time_class: $('oiTimeClass').value,
      max_months: Number($('oiMonths').value),
      max_games: Number($('oiMaxGames').value),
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
    $('oiStatus').textContent = `Checking ${SITES[site]} for new games. This can take up to a minute…`;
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
        : `No new games. ${res.path} is up to date`;
      invalidateMyWorkCache(res.path);
      const show = dialog.open && res.added && !res.warnings?.length && !$('databasesView').hidden;
      if (res.warnings?.length) problem(`${summary}. ${res.warnings.join(' ')}`);
      else {
        dialog.close();
        toast(summary);
      }
      if (!res.added) return;
      if (!$('databasesView').hidden) await loadDatabasesWindow();
      loadMyWorkTree();
      if (show) openOrFocusDbmTab('mywork', res.path, res.path.replace(/\.pgn$/i, ''));
    } catch (err) {
      problem(err.message || 'Sync failed');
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
  return { open };
})();
