# Dev-only automated frontend regression tests for Talon (Phase 8: Priority 1 & Priority 2)
# Runs the REAL web/index.html + web/chess.js + web/study.js + web/app.js in headless Edge/Chrome
# with a mocked backend API (zero Node.js/npm dependencies, zero footprint in release packages).
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$webDir = Join-Path $repoRoot 'web'
$indexHtmlPath = Join-Path $webDir 'index.html'

$browser = @(
    'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe',
    'C:\Program Files\Microsoft\Edge\Application\msedge.exe',
    'C:\Program Files\Google\Chrome\Application\chrome.exe'
) | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not $browser) {
    Write-Error 'No Chromium-based browser (Edge or Chrome) found for headless JS tests.'
    exit 1
}

# Build the test harness HTML by injecting mock fetch/WebSocket before app.js and test runner after app.js
$indexHtml = Get-Content -Path $indexHtmlPath -Raw -Encoding UTF8

$preScript = @'
<script>
(function() {
  window.__p8Requests = [];
  window.__p8DelayedGames = new Map();
  window.__p8FakeGames = {
    'rep.pgn#0': { pgn: '[Event "Game0"]\n[White "ZeroW"]\n[Black "ZeroB"]\n[Result "*"]\n\n1. e4 e5 *', fingerprint: 'fp-game-0' },
    'rep.pgn#5': { pgn: '[Event "Game5"]\n[White "FiveW"]\n[Black "FiveB"]\n[Result "*"]\n\n1. d4 d5 2. c4 *', fingerprint: 'fp-game-5' },
    'rep.pgn#6': { pgn: '[Event "Game6"]\n[White "SixW"]\n[Black "SixB"]\n[Result "*"]\n\n1. c4 e5 *', fingerprint: 'fp-game-6' }
  };

  // Prevent real WebSocket connections to localhost:8787
  window.WebSocket = function() {
    this.readyState = 3;
    this.close = function() {};
    this.send = function() {};
  };

  const origFetch = window.fetch.bind(window);
  window.fetch = async function(input, init) {
    const urlStr = typeof input === 'string' ? input : (input && input.url ? input.url : String(input));
    let u;
    try { u = new URL(urlStr, window.location.origin); } catch (_) { u = { pathname: urlStr, searchParams: new URLSearchParams() }; }
    const path = u.pathname;
    const method = (init && init.method) ? init.method.toUpperCase() : 'GET';
    let bodyObj = null;
    if (init && typeof init.body === 'string') {
      try { bodyObj = JSON.parse(init.body); } catch (_) { bodyObj = init.body; }
    }

    if (path.startsWith('/api/') || path === '/status' || path === '/analyze' || path === '/stop') {
      window.__p8Requests.push({ method, path, query: u.search || '', body: bodyObj });

      if (path === '/status') {
        return new Response(JSON.stringify({
          db_attached: false,
          db_total_games: 0,
          engines: { stockfish: { available: false, running: false }, lc0: { available: false, running: false } },
          mywork_dir: 'MyWork'
        }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/mywork/games') {
        const p = u.searchParams.get('path') || '';
        const games = [];
        for (let i = 0; i < 10; i++) {
          games.push({ index: i, white: 'W' + i, black: 'B' + i, event: 'Game' + i, result: '*' });
        }
        return new Response(JSON.stringify({ path: p, games }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/mywork/game') {
        const p = u.searchParams.get('path') || '';
        const idx = parseInt(u.searchParams.get('index') || '0', 10);
        const key = `${p}#${idx}`;
        if (window.__p8DelayedGames.has(key)) {
          await window.__p8DelayedGames.get(key).promise;
        }
        const entry = window.__p8FakeGames[key] || { pgn: '[Event "Fallback"]\n\n1. Nf3 *', fingerprint: 'fp-fallback' };
        return new Response(JSON.stringify({
          path: p,
          index: idx,
          pgn: entry.pgn,
          fingerprint: entry.fingerprint
        }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/mywork/replace-game') {
        const fp = bodyObj && bodyObj.expected_fingerprint;
        if (!fp || !String(fp).trim()) {
          return new Response('Missing expected_fingerprint', { status: 409 });
        }
        return new Response(JSON.stringify({
          path: bodyObj.path,
          index: bodyObj.index,
          fingerprint: 'fp-updated-' + bodyObj.index
        }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/mywork/append') {
        return new Response(JSON.stringify({
          path: bodyObj.path,
          index: 99,
          fingerprint: 'fp-appended-99'
        }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/mywork/tree') {
        return new Response(JSON.stringify({ tree: { name: 'MyWork', path: '', type: 'dir', children: [] } }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/mywork/search') {
        return new Response(JSON.stringify({ hits: [], total_hits: 0, next_moves: [], ready: true, indexed_games: 0 }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/db/others') {
        return new Response(JSON.stringify(window.__others || { kept: [], broadcast_games: 0 }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/db/twic') {
        return new Response(JSON.stringify({ running: false, target: 'reference', can_use_reference: true, newest_here: 1677, newest: 1677, missing: 0, first_update: false, total: 0, weeks: [], error: null, fraction: 0, key: 0, first: 0, count: 0 }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/db/live/estimate') {
        return new Response(JSON.stringify({ games: 90, seconds: 10 }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/db/live/events') {
        return new Response(JSON.stringify([{ id: 'ev1', name: 'Open', playing: true }]), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/db/live') {
        const s = window.__liveStatus || {};
        if (method === 'POST') Object.assign(s, { events: [{ name: 'Open', added: 3, updated: 0 }], running: false, added: 3, games: 5, error: null, last_updated: Date.now() / 1000 });
        return new Response(JSON.stringify({ running: false, added: 0, games: 0, events_done: 0, events_total: 0, waiting: false, error: null, last_updated: null, ...s }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/db/live/account') {
        const a = window.__lichess ||= { name: null, waiting: false, error: null };
        if (method === 'POST') a.waiting = true;
        if (method === 'DELETE') a.name = null;
        return new Response(JSON.stringify(a), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      if (path === '/api/db/live/search') {
        return new Response(JSON.stringify({ total_games: 5, matched_games: 1, elapsed_ms: 0, games: [{ id: 0xF0000001, white: 'LiveW', black: 'LiveB', result: '*', moves: 9, event: 'Live Event', date: '2026.12.30', live: true }] }), { status: 200, headers: { 'Content-Type': 'application/json' } });
      }
      return new Response(JSON.stringify({ ok: true }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }
    return origFetch(input, init);
  };
})();
</script>
'@

$postScript = @'
<script>
window.addEventListener('load', async function runPhase8FrontendTests() {
  const results = [];
  function assert(cond, msg) {
    if (!cond) throw new Error(msg);
  }
  async function test(name, fn) {
    document.documentElement.dataset.runningTest = name;
    try {
      await fn();
      results.push({ name, pass: true });
    } catch (err) {
      results.push({ name, pass: false, error: err && err.message ? err.message : String(err) });
    }
  }

  await window.talonReady;
  await test('Startup binds the library and board controls before accepting input', () => {
    assert(!document.body.inert, 'Startup left controls locked');
    assert(!$('databasesView').hidden && $('workspace').hidden, 'Expected the home page first');
    assert(typeof $('addBoardTabBtn').onclick === 'function', 'Board navigation missing');
    assert(typeof window.Chess === 'function' || typeof Chess === 'function', 'Chess missing');
  });

  await test('A late library refresh cannot overwrite a newer one or reopen a hidden home page', async () => {
    const original = window.fetch;
    const pending = [];
    window.fetch = (url, options) => {
      if (String(url).endsWith('/api/mywork/tree')) {
        return new Promise(resolve => pending.push(name => resolve(new Response(JSON.stringify({
          nodes: [{ kind: 'file', name, path: name, games: 10 }]
        })))));
      }
      return original(url, options);
    };
    try {
      const first = loadDatabasesWindow();
      const second = loadDatabasesWindow();
      assert(pending.length === 2, 'Library requests were not started');
      pending[1]('latest.pgn');
      await second;
      assert($('dbmHomeDashboard').textContent.includes('latest'), 'New library missing');
      pending[0]('stale.pgn');
      await first;
      assert(!$('dbmHomeDashboard').textContent.includes('stale'), 'Older result replaced the library');
      const late = loadDatabasesWindow();
      switchMainView('board');
      pending[2]('hidden.pgn');
      await late;
      assert($('databasesView').hidden && !$('workspace').hidden, 'Board lost focus');
      assert($('board').children.length === 64, 'Board squares missing');
      assert(!$('dbmHomeDashboard').textContent.includes('hidden.pgn'), 'Hidden library updated');
    } finally {
      window.fetch = original;
      switchMainView('databases');
    }
  });

  // TEST 1: openGameInTab with explicit non-first index #5 preserves index 5 & fingerprint on save
  await test('openGameInTab preserves non-first gameIndex #5 and saves to index 5', async () => {
    window.__p8Requests.length = 0;
    openGameInTab(
      window.__p8FakeGames['rep.pgn#5'].pgn,
      'rep.pgn',
      'FiveW - FiveB',
      null,
      5,
      'fp-game-5'
    );
    const cur = boards.find(b => b.id === activeBoardId);
    assert(cur, 'Expected active board');
    assert(cur.activeMyWorkPath === 'rep.pgn', `Expected rep.pgn, got ${cur.activeMyWorkPath}`);
    assert(cur.activeMyWorkGameIndex === 5, `Expected activeMyWorkGameIndex === 5, got ${cur.activeMyWorkGameIndex}`);
    assert(cur.activeMyWorkFingerprint === 'fp-game-5', `Expected fp-game-5, got ${cur.activeMyWorkFingerprint}`);

    // Make an edit and save
    markBoardDirty(true);
    const saved = await saveBoardToMyWork(cur.id, { isAutoSave: false });
    assert(saved && saved.ok === true, `Expected saveBoardToMyWork to succeed, got ${JSON.stringify(saved)}`);
    const req = window.__p8Requests.find(r => r.path === '/api/mywork/replace-game');
    assert(req, 'Expected /api/mywork/replace-game request');
    assert(req.body.index === 5, `Expected replace-game index 5, got ${req.body.index}`);
    assert(req.body.expected_fingerprint === 'fp-game-5', `Expected fp-game-5, got ${req.body.expected_fingerprint}`);
  });

  // TEST 2: openGameInTab with missing gameIndex NEVER infers index 0
  await test('openGameInTab never infers index 0 when gameIndex is omitted', async () => {
    window.__p8Requests.length = 0;
    openGameInTab(
      window.__p8FakeGames['rep.pgn#5'].pgn,
      'rep.pgn',
      'UnknownIdx',
      null,
      undefined,
      null
    );
    const cur = boards.find(b => b.id === activeBoardId);
    assert(cur.activeMyWorkGameIndex === null, `Expected null index, got ${cur.activeMyWorkGameIndex}`);
    markBoardDirty(true);
    const saved = await saveBoardToMyWork(cur.id, { isAutoSave: true });
    assert(saved && saved.ok === true, `Expected safe append for unknown gameIndex, got ${JSON.stringify(saved)}`);
    const replaceReqs = window.__p8Requests.filter(r => r.path === '/api/mywork/replace-game');
    const appendReqs = window.__p8Requests.filter(r => r.path === '/api/mywork/append');
    assert(replaceReqs.length === 0, `Expected 0 replace-game requests (must NEVER overwrite index 0), got ${replaceReqs.length}`);
    assert(appendReqs.length === 1, `Expected 1 safe append request, got ${appendReqs.length}`);
  });

  // TEST 3: Missing fingerprint cannot authorize replace-game
  await test('saveBoardToMyWork refuses replace-game when fingerprint is missing', async () => {
    window.__p8Requests.length = 0;
    pgnSingleFingerprintCache.clear();
    openGameInTab(
      window.__p8FakeGames['rep.pgn#5'].pgn,
      'rep.pgn',
      'NoFp',
      null,
      5,
      null
    );
    const cur = boards.find(b => b.id === activeBoardId);
    assert(cur.activeMyWorkGameIndex === 5, 'Expected index 5');
    assert(cur.activeMyWorkFingerprint === null, 'Expected null fingerprint');
    markBoardDirty(true);
    const saved = await saveBoardToMyWork(cur.id, { isAutoSave: true });
    assert(!saved || saved.ok === false, `Expected saveBoardToMyWork to refuse unsafe replace without fingerprint, got ${JSON.stringify(saved)}`);
    const replaceReqs = window.__p8Requests.filter(r => r.path === '/api/mywork/replace-game');
    assert(replaceReqs.length === 0, 'Must not issue /api/mywork/replace-game with null expected_fingerprint');
  });

  // TEST 4: Opening DB context menu "Open in New Board Tab" preserves MyWork gameIndex #5 & fingerprint
  await test('DB context menu Open in New Board Tab preserves MyWork game #5 identity', async () => {
    window.__p8Requests.length = 0;
    const container = document.createElement('div');
    document.body.appendChild(container);
    renderSortableGamesTable({
      container,
      games: [{
        id: 5,
        _myworkGameIndex: 5,
        white: 'FiveW',
        black: 'FiveB',
        white_elo: 2500,
        black_elo: 2500,
        year: 2025,
        result: '*',
        eco: 'D06',
        event: 'Game5'
      }],
      dbKey: 'rep.pgn',
      fromFen: null,
      cfgHiddenKey: 'dbHiddenCols',
      sortStateKey: 'db',
      enableMultiSelect: false
    });

    const row = container.querySelector('tbody tr');
    assert(row && typeof row.oncontextmenu === 'function', 'Expected rendered DB game row with context menu');

    // Trigger context menu to build menu DOM, then click "Open in New Board Tab"
    row.oncontextmenu({ preventDefault() {}, stopPropagation() {}, clientX: 10, clientY: 10 });
    const ctxItems = Array.from(document.querySelectorAll('.ctx-menu button, .ctx-menu .ctx-item, #ctxMenu button, .context-menu button'));
    const openTabBtn = ctxItems.find(el => (el.textContent || '').includes('Open in New Board Tab'));
    assert(openTabBtn, 'Could not find "Open in New Board Tab" menu item');
    openTabBtn.click();
    await new Promise(r => setTimeout(r, 80));

    const cur = boards.find(b => b.id === activeBoardId);
    assert(cur.activeMyWorkPath === 'rep.pgn', `Expected rep.pgn, got ${cur.activeMyWorkPath}`);
    assert(cur.activeMyWorkGameIndex === 5, `Expected activeMyWorkGameIndex === 5, got ${cur.activeMyWorkGameIndex}`);
    assert(cur.activeMyWorkFingerprint === 'fp-game-5', `Expected fp-game-5, got ${cur.activeMyWorkFingerprint}`);

    markBoardDirty(true);
    const saved = await saveBoardToMyWork(cur.id, { isAutoSave: false });
    assert(saved && saved.ok === true, `Expected save to succeed, got ${JSON.stringify(saved)}`);
    const req = window.__p8Requests.find(r => r.path === '/api/mywork/replace-game');
    assert(req && req.body.index === 5 && req.body.expected_fingerprint === 'fp-game-5',
      `Wrong replace-game target: ${JSON.stringify(req && req.body)}`);
    container.remove();
  });

  // TEST 5: Priority 2 — Edits made during async loadAdjacentDbGame are NOT overwritten or discarded
  await test('loadAdjacentDbGame aborts and preserves edits made during async PGN fetch', async () => {
    window.__p8Requests.length = 0;
    openGameInTab(
      window.__p8FakeGames['rep.pgn#5'].pgn,
      'rep.pgn',
      'FiveW - FiveB',
      null,
      5,
      'fp-game-5'
    );
    const cur = boards.find(b => b.id === activeBoardId);
    // Ensure board is clean when triggering adjacent navigation so it goes straight to async PGN fetch
    cur.dirty = false;

    // Set up a manual deferred gate on rep.pgn#6
    let resolveFetch6;
    window.__p8DelayedGames.set('rep.pgn#6', {
      promise: new Promise(r => { resolveFetch6 = r; })
    });

    // Ensure myworkDbGameCountCache knows rep.pgn has >= 7 games
    if (typeof myworkDbGameCountCache !== 'undefined') {
      myworkDbGameCountCache.set('rep.pgn', 10);
    }

    const navPromise = loadAdjacentDbGame(1);
    await new Promise(r => setTimeout(r, 30));

    // User edits the SAME board while game #6 is still loading!
    const rootChildCountBefore = study.line.length;
    study.root.comment = 'USER_EDIT_DURING_NAV';
    markBoardDirty(true);
    const revAfterEdit = cur.editRev;

    // Now resolve the delayed fetch for game #6
    resolveFetch6();
    await navPromise;
    window.__p8DelayedGames.delete('rep.pgn#6');

    assert(cur.activeMyWorkGameIndex === 5, `Board should remain on game #5, got #${cur.activeMyWorkGameIndex}`);
    assert(cur.dirty === true, 'Dirty state must NOT be cleared after concurrent edit!');
    assert(cur.editRev === revAfterEdit, 'editRev must be preserved');
    assert(study.root.comment === 'USER_EDIT_DURING_NAV', 'User edit comment was lost!');
  });

  // TEST 6: Priority 2 — Normal loadAdjacentDbGame without concurrent edits loads game #6 cleanly
  await test('loadAdjacentDbGame loads game #6 cleanly when no concurrent edit occurs', async () => {
    window.__p8Requests.length = 0;
    openGameInTab(
      window.__p8FakeGames['rep.pgn#5'].pgn,
      'rep.pgn',
      'FiveW - FiveB',
      null,
      5,
      'fp-game-5'
    );
    const cur = boards.find(b => b.id === activeBoardId);
    cur.dirty = false;
    await loadAdjacentDbGame(1);
    assert(cur.activeMyWorkGameIndex === 6, `Expected game #6, got #${cur.activeMyWorkGameIndex}`);
    assert(cur.activeMyWorkFingerprint === 'fp-game-6', `Expected fp-game-6, got ${cur.activeMyWorkFingerprint}`);
    assert(cur.dirty === false, 'Newly loaded adjacent game should start clean');
  });

  // TEST 7: Clicking + Board with 0 open boards creates exactly 1 board (not 2)
  await test('addBoardTabBtn creates exactly 1 board when starting from 0 boards', async () => {
    boards = [];
    activeBoardId = null;
    $('addBoardTabBtn').click();
    assert(boards.length === 1, `Expected 1 board, got ${boards.length}`);
  });

  await test('Ctrl+N opens one board and consumes repeated presses', async () => {
    const previous = activeBoardId;
    const count = boards.length;
    for (const repeat of [false, true]) {
      const event = new KeyboardEvent('keydown', { key: 'n', ctrlKey: true, repeat, cancelable: true, bubbles: true });
      $('addBoardTabBtn').dispatchEvent(event);
      assert(event.defaultPrevented, 'Ctrl+N reached the browser default');
    }
    assert(boards.length === count + 1 && activeBoardId !== previous, 'Expected one new active board');
  });

  await test('Closing a board or database returns to the screen before it, never to an unopened file', async () => {
    const settle = () => new Promise(resolve => setTimeout(resolve, 20));
    const places = () => $('databasesView').hidden ? activeBoardId
      : $('databasesView').classList.contains('db-opened') ? dbmActiveTabId : 'home';
    const closeActive = async () => { boards.find(b => b.id === activeBoardId).dirty = false; closeBoardTab(activeBoardId); await settle(); };
    boards = [];
    activeBoardId = null;
    closeDatabaseFullView();
    switchMainView('databases'); await settle();
    dbmCurrentMyWorkPath = 'OnlineGames.pgn'; // Left over from an earlier visit.
    $('addBoardTabBtn').click(); await settle();
    await closeActive();
    assert(places() === 'home', `Closing the only board opened ${places()}`);

    openOrFocusDbmTab('mywork', 'rep.pgn', 'rep'); await settle();
    $('addBoardTabBtn').click(); await settle();
    const first = activeBoardId;
    $('addBoardTabBtn').click(); await settle();
    await closeActive();
    assert(places() === first, 'Closing the second board did not return to the first');
    await closeActive();
    assert(places() === 'mw:rep.pgn', `Expected the database, got ${places()}`);
    closeDbmTab('mw:rep.pgn'); await settle();
    assert(places() === 'home', `Closing the database opened ${places()}`);

    createNewBoardTab(); switchMainView('board'); await settle();
    const kept = activeBoardId;
    openOrFocusDbmTab('mywork', 'rep.pgn', 'rep'); switchMainView('databases', true); await settle();
    closeBoardTab(kept); await settle();
    assert(places() === 'mw:rep.pgn', 'Closing a board in the background changed the screen');
    closeDbmTab('mw:rep.pgn'); await settle();
    assert(places() === 'home', 'Expected the front page');
  });

  await test('Sync has one tab per source and asks only the chosen site', async () => {
    const asked = [];
    const realFetch = window.fetch;
    window.fetch = async (url, options) => {
      if (!String(url).includes('/api/mywork/import-online')) return realFetch(url, options);
      asked.push(JSON.parse(options.body));
      return new Response(JSON.stringify({ added: 0, path: 'OnlineGames.pgn', warnings: [] }));
    };
    const saved = cfg.onlineSync;
    const shown = id => $(id).getClientRects().length > 0;
    const tab = name => document.querySelector(`[data-sync="${name}"]`).click();
    const submit = async () => { $('onlineImportForm').onsubmit({ preventDefault() {} }); await new Promise(r => setTimeout(r, 30)); };
    try {
      cfg.onlineSync = { chesscom_user: 'cc', lichess_user: 'li', titled_tuesday_only: true };
      TalonSync.open('lichess');
      assert(shown('oiLichessUser') && !shown('oiChessComUser') && !shown('oiTtOnly'), 'Lichess tab shows the wrong fields');
      await submit();
      assert(asked[0].lichess_user === 'li' && !asked[0].chesscom_user && !asked[0].titled_tuesday_only, 'Lichess sync asked for something else');
      assert(cfg.onlineSync.chesscom_user === 'cc' && cfg.onlineSync.titled_tuesday_only, 'Syncing Lichess forgot the Chess.com settings');
      TalonSync.open('chesscom');
      assert(shown('oiChessComUser') && shown('oiTtOnly') && !shown('oiLichessUser'), 'Chess.com tab shows the wrong fields');
      await submit();
      assert(asked[1].chesscom_user === 'cc' && !asked[1].lichess_user && asked[1].titled_tuesday_only, 'Chess.com sync asked for something else');
      TalonSync.open('twic');
      assert(!shown('oiSubmitBtn') && !shown('syncLiveBtn'), 'TWIC offers a button that does nothing');
      assert(asked.length === 2, 'Opening a tab started a sync');
    } finally {
      window.fetch = realFetch;
      cfg.onlineSync = saved;
      $('onlineImportDialog').close();
    }
  });

  await test('Lichess sign-in is offered, shows the account, and signs out', async () => {
    const pages = [];
    const realOpen = window.open;
    const ipc = window.ipc;
    window.ipc = undefined;
    window.open = url => pages.push(url);
    const button = $('lichessSignBtn');
    const wait = ms => new Promise(r => setTimeout(r, ms));
    try {
      TalonSync.open('chesscom');
      assert(!button.getClientRects().length, 'Shown for Chess.com');
      TalonSync.open('lichess');
      await wait(30);
      assert(button.getClientRects().length && button.textContent === 'Sign in to Lichess for faster downloads', 'Not offered');
      button.click();
      await wait(30);
      assert(pages.length === 1 && pages[0].endsWith('/lichess-sign-in'), `Opened ${pages}`);
      assert($('lichessNote').textContent.includes('browser'), 'Does not say to go to the browser');
      Object.assign(window.__lichess, { name: 'Someone', waiting: false });
      await wait(1100);
      assert($('lichessNote').textContent === 'Signed in to Lichess as Someone.' && button.textContent === 'Sign out', 'Account not shown');
      const box = $('onlineImportDialog');
      assert(box.scrollHeight <= box.clientHeight, 'The Sync window needs scrolling');
      button.click();
      await wait(30);
      assert(!$('lichessNote').textContent && button.textContent.startsWith('Sign in'), 'Did not sign out');
      assert(pages.length === 1, 'Signing out opened a page');
    } finally {
      window.open = realOpen;
      window.ipc = ipc;
      $('onlineImportDialog').close();
    }
  });

  await test('Edit Info returns untouched fields as they were, and joins the ones that changed', async () => {
    const info = { white: 'Carlsen,M', black: 'DrNykterstein', event: 'Cup', site: '?', date: '2026.??.??', round: '9.1', result: '1/2-1/2', eco: 'B90', whiteElo: '2830', blackElo: '', annotator: 'A, B' };
    TalonGameInfo.fill(info);
    const same = TalonGameInfo.read();
    for (const key of Object.keys(info)) assert(same[key] === info[key], `${key} changed to ${same[key]}`);
    $('egiWhiteFirst').value = 'Magnus';
    $('egiMonth').value = '8';
    const edited = TalonGameInfo.read();
    assert(edited.white === 'Carlsen, Magnus' && edited.date === '2026.08.??', `Got ${edited.white}, ${edited.date}`);
    TalonGameInfo.fill({ result: '1-0 ff' });
    assert(TalonGameInfo.read().result === '1-0 ff' && TalonGameInfo.read().white === '?', 'Unusual result or missing name was not kept');
  });

  await test('Library: friendly dates and safe names', async () => {
    const now = new Date(2026, 0, 1, 9);
    const at = (...d) => TalonLibrary.shortDate(new Date(...d).getTime(), now);
    assert(at(2026, 0, 1, 1) === 'today' && at(2025, 11, 31, 23) === 'yesterday' && at(2025, 11, 30) === 'Dec 30, 2025', 'Wrong date text');
    const html = TalonLibrary.cardHtml({ key: 'a.pgn', title: '<img src=x>', gamesStr: '1', modMs: 0 }, false);
    assert(!html.includes('<img') && html.includes('1 game '), 'Card name is not escaped');
    assert(!TalonLibrary.menuHtml('📂 Open <b>x</b>').includes('<b>'), 'Menu label is not escaped');
  });

  // TEST 8: Hash size and Max Games inputs pass HTML5 validation for standard values
  await test('Engine hash and online sync numeric inputs pass HTML5 step validation', async () => {
    const checks = [
      ['pSfHash', '1024'],
      ['pSfHash', '256'],
      ['oiMaxGames', '400'],
      ['oiMaxGames', '100'],
      ['pLc0Cache', '200000'],
      ['vastMinCpus', '16'],
    ];
    for (const [id, val] of checks) {
      const el = $(id);
      assert(el, `Missing input #${id}`);
      el.value = val;
      assert(el.checkValidity(), `Expected #${id}=${val} to be valid`);
    }
  });

  // TEST 9: Crazyhouse captures to pocket, pocket drops, and PGN parsing
  await test('Crazyhouse supports pocket captures, drops, and PGN parsing', async () => {
    const zh = new Chess(null, 'crazyhouse');
    zh.play('e4'); zh.play('d5'); zh.play('exd5');
    assert(zh.pockets.w.p === 1, `Expected 1 white pawn in pocket, got ${zh.pockets.w.p}`);
    zh.play('Qxd5');
    assert(zh.pockets.b.p === 1, `Expected 1 black pawn in pocket, got ${zh.pockets.b.p}`);
    const dropRes = zh.play('P@c4');
    assert(dropRes.uci === 'P@c4', `Expected P@c4, got ${dropRes.uci}`);
    assert(zh.pockets.w.p === 0, 'White pawn pocket should decrement after drop');
    assert(zh.piecesMap().c4 === 'P', 'Dropped pawn should appear on c4');
    const parsed = Study.parsePgn('[Variant "Crazyhouse"]\n\n1. e4 d5 2. exd5 Qxd5 3. P@c4 *', Chess);
    assert(parsed.mainPath.length === 5 && parsed.mainPath[4].move === 'P@c4', 'Study.parsePgn should parse Crazyhouse drop');
  });

  // TEST 10: Atomic, Antichess, Three-Check, KotH, Racing Kings, and Horde rules
  await test('Lichess variants enforce Atomic, Antichess, Three-Check, KotH, Racing Kings, and Horde rules', async () => {
    // Atomic: Nf3 f6 Ne5 fxe5? -> e5 explodes f6 pawn stays, e5 empty; test direct king explosion win
    const atom = new Chess('4k3/4p3/8/8/8/5N2/8/4K3 w - - 0 1', 'atomic');
    atom.play('Ng5'); atom.play('e6');
    const winAtom = new Chess('3rk3/4p3/8/8/8/8/8/3RK3 w - - 0 1', 'atomic');
    winAtom.play('Rxd8');
    assert(winAtom.result() === '1-0', `Atomic king explosion should win, got ${winAtom.result()}`);

    // Antichess: mandatory capture & king promotion
    const anti = new Chess('8/4P3/8/8/3p4/4P3/8/8 w - - 0 1', 'antichess');
    const antiLegal = anti.legalMoves().map(m => m.uci);
    assert(antiLegal.length === 1 && antiLegal[0] === 'e3d4', `Antichess must force capture e3d4, got ${antiLegal.join(',')}`);
    const antiPromo = new Chess('8/4P3/8/8/8/8/8/8 w - - 0 1', 'antichess');
    assert(antiPromo.legalMoves().some(m => m.uci === 'e7e8k'), 'Antichess should allow pawn promotion to King');

    // Three-Check: 3rd check wins immediately
    const tc = new Chess('4k3/8/8/8/8/8/4Q3/4K3 w - - 0 1 +2+0', 'threeCheck');
    tc.play('Qe6');
    assert(tc.checks.w === 3 && tc.result() === '1-0', `Three-Check 3rd check should win, got checks=${tc.checks.w} res=${tc.result()}`);

    // King of the Hill: king to e4 wins
    const koth = new Chess('4k3/8/8/8/8/4K3/8/8 w - - 0 1', 'kingOfTheHill');
    koth.play('Ke4');
    assert(koth.result() === '1-0', `KotH center king should win, got ${koth.result()}`);

    // Racing Kings: checks are illegal
    const rk = new Chess('4k3/8/8/8/8/8/4R3/4K3 w - - 0 1', 'racingKings');
    assert(!rk.legalMoves().some(m => m.uci === 'e2e7'), 'Racing Kings must disallow giving check');

    // Horde: rank-1 white pawn can double-push
    const horde = new Chess(null, 'horde');
    assert(horde.legalMoves().some(m => m.uci === 'e1e3') === false, 'Blocked e1 pawn cannot jump over e2');
    const hordeOpen = new Chess('4k3/8/8/8/8/8/8/4P3 w - - 0 1', 'horde');
    assert(hordeOpen.legalMoves().some(m => m.uci === 'e1e3'), 'Horde rank-1 pawn should allow double-push');
  });

  // TEST 11: Import progress bar renders running %, indeterminate, and 100% done state
  await test('Import Center progress bar renders live %, indeterminate, and completed states', async () => {
    const fill = $('impProgFill');
    assert(fill, 'Missing #impProgFill');
    updateImportProgressBar({ status: 'running', progress_pct: 48, progress_done: 4800000, progress_total: 10000000 });
    assert(fill.style.width === '48%', `Expected 48% width, got ${fill.style.width}`);
    assert(!fill.classList.contains('indeterminate'), 'Determinate progress should not be indeterminate');

    updateImportProgressBar({ status: 'running', progress_pct: 0, progress_done: 0, progress_total: 0 });
    assert(fill.classList.contains('indeterminate'), 'Zero-total running job should show indeterminate shimmer');

    updateImportProgressBar({ status: 'completed', progress_pct: 100, progress_done: 25, progress_total: 25 });
    assert(fill.style.width === '100%' && fill.classList.contains('done'), 'Completed job should show 100% green bar');
  });

  await test('Prepare opens and closes its panel in both database layouts', () => {
    for (const layout of ['A', 'B']) {
      cfg.homeLayout = layout;
      cfg.showPrepHero = false;
      renderHomeDashboard({ dbs: [], allMwFiles: [], hasRefIndex: false, recentGames: [], recentDbs: [], pinnedList: [] });
      const host = document.getElementById('dbmPrepHost');
      assert(host.hidden, `Layout ${layout}: panel should start closed`);
      document.getElementById('dbmTogglePrepBtn').click();
      assert(!host.hidden && host.querySelector('input'), `Layout ${layout}: panel did not open`);
      document.getElementById('dbmTogglePrepBtn').click();
      assert(host.hidden, `Layout ${layout}: panel did not close`);
    }
  });

  await test('Clicking a new row clears a drag selection but keeps rows ticked by hand', () => {
    const games = [0, 1, 2].map(index => ({ index, white: 'W' + index, black: 'B', result: '*', pgn: '1. e4 *' }));
    const tbody = document.getElementById('dbmPreviewGames');
    tbody.replaceChildren(...games.map(g => makeDbmGameRow(g, 'rep.pgn', tbody)));
    const rows = [...tbody.children];
    const tick = i => { const cb = rows[i].querySelector('.row-check'); cb.checked = true; cb.onchange(); };
    dbmCheckedGames.clear();
    dbmBoxSelected = false;
    tick(0);
    rows[2].click();
    assert(dbmCheckedGames.size === 1, 'A hand-ticked row was cleared');
    tick(1);
    dbmBoxSelected = true;
    rows[2].click();
    assert(dbmCheckedGames.size === 0, 'The drag selection was not cleared');
    assert(!tbody.querySelector('.selected-row, .row-check:checked'), 'Cleared rows still look selected');
  });

  await test('App theme stays in step between Settings and the Appearance window', async () => {
    setUiPalette({ mode: 'dark', palette: 'midnight' });
    await document.getElementById('generalSettingsBtn').onclick();
    const select = document.getElementById('gsUiTheme');
    assert(select.options.length === 6 && select.value === 'midnight', 'Settings does not show the current theme');
    const dialog = document.getElementById('generalSettingsDialog');
    const shown = () => `${document.body.dataset.theme}/${document.body.dataset.uiPalette}`;
    select.value = 'nord';
    select.onchange();
    assert(shown() === 'light/nord' && cfg.uiPalette === 'midnight', 'Picking a theme should preview it without saving');
    dialog.close();
    // The browser sends this with its next frame, which the virtual clock can run out before.
    dialog.dispatchEvent(new Event('close'));
    assert(shown() === 'dark/midnight', `Cancel left the previewed theme: ${shown()}`);
    const opening = document.getElementById('generalSettingsBtn').onclick();
    assert(dialog.open, 'Settings waited for the bridge before opening');
    assert(document.getElementById('gsDisableGpu').disabled, 'Low-RAM can be edited before its value arrives');
    await opening;
    select.value = 'paper';
    await document.getElementById('generalSettingsForm').onsubmit({ preventDefault() {} });
    assert(document.body.dataset.theme === 'light' && document.body.dataset.uiPalette === 'paper', 'Theme chosen in Settings was not applied');
    openAppearanceDialog();
    const active = () => document.querySelector('#apUiPalettes .active')?.textContent;
    assert(active() === 'Light · Warm Paper', `Appearance shows ${active()}`);
    [...document.querySelectorAll('#apUiPalettes button')].find(b => b.textContent.includes('Espresso')).click();
    document.getElementById('appearanceDialog').close();
    await document.getElementById('generalSettingsBtn').onclick();
    assert(select.value === 'espresso', 'Settings missed a theme chosen in Appearance');
    document.getElementById('generalSettingsDialog').close();
    document.getElementById('uiThemeToggle').click();
    assert(currentUiPalette().palette === 'porcelain', 'Light/Dark button left a mismatched theme');
  });

  await test('The cloud limit in Settings is loaded, saved and used in the texts', async () => {
    const real = window.fetch;
    const reply = body => new Response(JSON.stringify(body), { status: 200 });
    const choice = document.getElementById('gsCloudSilence');
    let saved = { disable_gpu: false, stockfish_hash_mb: 128 };
    window.fetch = async (input, init) => {
      if (!String(input).includes('/api/desktop-settings')) return real.call(window, input, init);
      if (init?.method === 'POST') saved = JSON.parse(init.body);
      return reply(saved);
    };
    try {
      await document.getElementById('generalSettingsBtn').onclick();
      assert(choice.value === '3' && !choice.disabled, `A new user sees ${choice.value}`);
      assert(TalonRentals.launchNote().includes('or 3 min after'), TalonRentals.launchNote());
      choice.value = '10';
      await document.getElementById('generalSettingsForm').onsubmit({ preventDefault() {} });
      assert(saved.cloud_silence_minutes === 10, 'The limit was not saved');
      assert(TalonRentals.launchNote().includes('or 10 min after'), TalonRentals.launchNote());
      await document.getElementById('generalSettingsBtn').onclick();
      assert(choice.value === '10', 'The saved limit is not shown');
      document.getElementById('generalSettingsDialog').close();
      assert(TalonRentals.disconnectNote({ ends_after_minutes: 10 }).includes('about 10 min'), 'Disconnect does not say when');
      assert(TalonRentals.disconnectNote({ ends_after_minutes: null }) === '', 'Disconnect warns about a box that stays on');
    } finally {
      window.fetch = real;
      TalonRentals.setSilence(3);
    }
  });

  await test('Menus match the screen, and the front page has no board buttons', () => {
    const open = name => {
      document.querySelector(`[data-menu="${name}"]`).click();
      return label => [...document.querySelectorAll('#menuPanel button')].find(b => b.firstChild.textContent === label);
    };
    const shown = id => document.getElementById(id).getClientRects().length > 0;
    switchMainView('databases', true);
    for (const id of ['saveBtn', 'importBtn', 'sharePgnBtn', 'downloadPgnBtn', 'newBtn']) assert(!shown(id), `${id} is on the front page`);
    for (const id of ['generalSettingsBtn', 'uiThemeToggle', 'connBtn']) assert(shown(id), `${id} is missing`);
    let item = open('file');
    assert(item('Save Game').disabled && !item('Import Databases or PGN Files…').disabled, 'File does not match the front page');
    const before = boards.length;
    item('New Board').click();
    assert(boards.length === before + 1 && !document.getElementById('workspace').hidden, 'New Board did not open a board');
    assert(document.getElementById('menuPanel').hidden && shown('saveBtn'), 'The board screen lost its buttons');
    assert(!open('file')('Save Game').disabled, 'Save is off on the board');
    const wasFlipped = flipped;
    item = open('view');
    assert(item('Board').getAttribute('aria-checked') === 'true', 'View does not mark the current screen');
    item('Flip Board').click();
    assert(flipped !== wasFlipped, 'Flip Board did nothing');
    for (const name of ['file', 'edit', 'view', 'help']) assert(open(name) && document.querySelectorAll('#menuPanel button').length > 2, `${name} is nearly empty`);
    document.querySelector('#menuPanel').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    assert(document.getElementById('menuPanel').hidden, 'Esc left the menu open');
  });

  await test('Latest games: updates by button, by itself when old, and searched only where they belong', async () => {
    const sent = method => window.__p8Requests.filter(r => r.path === '/api/db/live' && r.method === method).length;
    const settle = () => new Promise(resolve => setTimeout(resolve, 30));
    const note = document.getElementById('liveNote');
    assert(sent('GET') + sent('POST') === 0, 'Latest games asked for something before Find games was opened');

    window.__liveStatus = {};
    await TalonLive.opened(); await settle();
    assert(sent('POST') === 0, 'Went online before the button was ever used');
    document.getElementById('liveUpdateBtn').click(); await settle();
    assert(sent('POST') === 1 && /5 latest games · updated/.test(note.textContent), `Note after an update: ${note.textContent}`);
    assert(document.getElementById('syncLiveNote').textContent === note.textContent, 'The Sync window shows something else');
    await TalonLive.opened(); await settle();
    assert(sent('POST') === 1, 'Updated again although the games were fresh');
    window.__liveStatus.last_updated -= 600;
    await TalonLive.opened(); await settle();
    assert(sent('POST') === 2, 'Old games were not updated when Find games opened');
    window.__liveStatus = { games: 5, last_updated: Date.now() / 1000, error: 'Could not reach Lichess.' };
    await TalonLive.opened(); await settle();
    assert(/Could not reach Lichess.*5 latest games/.test(note.textContent) && !document.getElementById('liveUpdateBtn').disabled, 'Offline note hides the saved games');

    assert((await TalonLive.search('all', { white: 'Live' })).length === 1, 'Latest games missing from a full search');
    assert((await TalonLive.search('path:rep.pgn', {})).length === 0 && (await TalonLive.search('selected', {})).length === 0, 'Latest games shown in a search of chosen databases');
  });

  await test('Broadcast options: nothing downloads by itself, choices are sent, and the button stops', async () => {
    const settle = () => new Promise(resolve => setTimeout(resolve, 30));
    const sent = method => window.__p8Requests.filter(r => r.path === '/api/db/live' && r.method === method);
    const before = sent('POST').length;
    window.__liveStatus = { games: 5, last_updated: 1 };
    TalonSync.open('broadcasts'); await settle();
    assert(sent('POST').length === before, 'Opening the Sync tab started a download');
    const event = document.getElementById('liveEvent'), max = document.getElementById('liveMax'), button = document.getElementById('syncLiveBtn');
    assert(event.options.length === 2, 'Events not offered');
    event.value = 'ev1'; max.value = '500';
    button.click(); await settle();
    const body = sent('POST').at(-1).body;
    assert(body.event === 'ev1' && body.max_games === 500, `Sent ${JSON.stringify(body)}`);
    assert(/Open.*3 new/.test(document.getElementById('syncLiveEvents').textContent), 'What was downloaded is not listed');
    window.__liveStatus = { running: true, games: 5 };
    await TalonLive.opened(false);
    assert(button.textContent === 'Stop' && !button.disabled && event.disabled, 'No way to stop a download');
    button.click(); await settle();
    assert(sent('DELETE').length === 1, 'Stop did nothing');
    window.__liveStatus = { games: 5 };
    await new Promise(resolve => setTimeout(resolve, 700));
    assert(button.textContent === 'Get games', 'Button stuck after stopping');
    document.getElementById('onlineImportDialog').close();
    cfg.liveMax = null;
  });

  await test('Former references and broadcasts are databases of their own', async () => {
    const settle = () => new Promise(resolve => setTimeout(resolve, 30));
    window.__others = { kept: [{ key: 77, name: 'Old Base', path: 'C:/x/db', games: 1200 }], broadcast_games: 5 };
    window.__liveStatus = { games: 5 };
    try {
      switchMainView('databases', true);
      closeDatabaseFullView();
      await loadDatabasesWindow();
      const cards = document.getElementById('homeDashboard') || document.getElementById('databasesView');
      assert(/Old Base/.test(cards.textContent) && /Lichess Broadcasts/.test(cards.textContent), 'Databases missing from Home');
      const labels = TalonDatabases.menu('kept:77').map(i => i.label || '');
      assert(labels.some(l => /Use as Reference/.test(l)) && !labels.some(l => /Delete/.test(l)), 'Wrong menu for a former reference');
      TalonDatabases.open('kept:77'); await settle();
      const asked = window.__p8Requests.at(-1);
      assert(window.__p8Requests.some(r => r.path === '/api/db/browse' && /db=77\b/.test(r.query)), `Former reference not asked for: ${JSON.stringify(asked)}`);
      assert(document.getElementById('dbmSubTabPlayers').hidden, 'Players offered for the wrong database');
      TalonDatabases.open('broadcasts'); await settle();
      assert(/Lichess Broadcasts/.test(document.getElementById('dbmPreviewTitle').textContent) && /LiveW/.test(document.getElementById('dbmPreviewGames').textContent), 'Broadcast games not listed');
      assert(document.querySelector('.active-db')?.textContent.includes('Lichess Broadcasts'), 'Tab not marked');
      populateFilterScopes();
      assert(document.getElementById('fScopeSelect').value === 'latest', 'Search does not start in the open database');
      assert(TalonDatabases.rowNumber({ id: 77 * 2 ** 32 + 4 }) === 5, 'Wrong game number');
      window.__others = { kept: [], broadcast_games: 0 };
      await loadDatabasesWindow();
      assert(!dbmOpenTabs.some(t => t.kind === 'other'), 'Tabs of missing databases stay open');
    } finally {
      window.__others = null;
      closeDbmTab('mw:kept:77');
      closeDbmTab('mw:broadcasts');
      switchMainView('board');
    }
  });

  await test('Dropped cloud tunnel: the page says so, then says when it is back', async () => {
    const real = { WebSocket: window.WebSocket, fetch: window.fetch, source: cfg.engineSource };
    const sockets = [];
    let notice = null;
    let asked = 0;
    let listed = 0;
    window.WebSocket = function() { this.close = () => {}; sockets.push(this); };
    window.fetch = async (input, init) => {
      if (String(input).endsWith('/api/vast/instances')) {
        listed++;
        return new Response(JSON.stringify({ instances: [], ended: [7], rentals: null }), { status: 200 });
      }
      if (!String(input).includes('/api/vast/tunnel/status')) return real.fetch(input, init);
      asked++;
      return new Response(JSON.stringify({ running: false, notice }), { status: 200 });
    };
    const label = () => document.getElementById('connLabel').textContent;
    const banner = document.getElementById('vastBanner');
    const settle = () => new Promise(r => setTimeout(r, 30));
    try {
      cfg.engineSource = 'local';
      connectBridge();
      sockets.at(-1).onclose();
      await settle();
      assert(asked === 0, 'Asked about a tunnel although no cloud box is in use');

      cfg.engineSource = 'cloud';
      connectBridge();
      notice = { retrying: true, message: 'Connection lost. Reconnecting…' };
      sockets.at(-1).onclose();
      await settle();
      assert(label().includes('Connection lost') && !banner.hidden, 'Lost connection not shown');

      connectBridge();
      notice = { retrying: false, message: 'This box no longer exists on Vast.ai.' };
      sockets.at(-1).onclose();
      await settle();
      assert(label().includes('no longer exists') && banner.textContent.includes('no longer exists'), 'Final message not shown');

      connectBridge();
      sockets.at(-1).onopen();
      await settle();
      assert(label().includes('Connected') && banner.hidden, 'Message stays after the connection is back');

      // The box ended itself. That is no error, and the local engines take over.
      connectBridge();
      notice = { retrying: false, ended: true, message: 'This box no longer exists on Vast.ai, so it costs nothing more.' };
      sockets.at(-1).onclose();
      await settle();
      assert(cfg.engineSource === 'local' && banner.hidden, 'An ended box still looks like an error');

      // After a power cut Talon opens for the cloud again, but the box has ended itself.
      cfg.engineSource = 'cloud';
      notice = null;
      for (let i = 0; i < 2; i++) {
        cfg.engineSource = 'cloud';
        connectBridge();
        sockets.at(-1).onclose();
        await settle();
        await settle();
      }
      assert(listed === 1, `Asked Vast.ai ${listed} times after a restart`);
      assert(document.body.textContent.includes('#7 has ended'), 'The person is not told that the box has ended');
    } finally {
      window.WebSocket = real.WebSocket;
      window.fetch = real.fetch;
      cfg.engineSource = real.source;
      connectBridge();
    }
  });

  const pre = document.createElement('pre');
  pre.id = 'phase8-test-results';
  pre.textContent = JSON.stringify({ results });
  document.body.appendChild(pre);
});
</script>
'@

$webUri = 'file:///' + ($webDir -replace '\\', '/') + '/'
$baseTag = "<base href=`"$webUri`">"
$testHtml = $indexHtml -replace '<head>', ("<head>`n  " + $baseTag + "`n" + $preScript)
$testHtml = $testHtml -replace 'href="/styles\.css(?:\?[^"]*)?"', 'href="styles.css"'
$testHtml = $testHtml -replace 'href="/([a-z]+)\.js(?:\?[^"]*)?"', 'href="$1.js"'
$testHtml = $testHtml -replace '</body>', ($postScript + "`n</body>")

$tmpHtml = Join-Path ([System.IO.Path]::GetTempPath()) ("talon_p8_test_" + [System.Diagnostics.Process]::GetCurrentProcess().Id + ".html")
$tmpProfile = Join-Path ([System.IO.Path]::GetTempPath()) ("talon_edge_test_" + [System.Diagnostics.Process]::GetCurrentProcess().Id)
$outFile = [System.IO.Path]::GetTempFileName()
$errFile = [System.IO.Path]::GetTempFileName()
[System.IO.File]::WriteAllText($tmpHtml, $testHtml, [System.Text.UTF8Encoding]::new($false))
New-Item -ItemType Directory -Path $tmpProfile -Force | Out-Null

try {
    $url = ([uri]$tmpHtml).AbsoluteUri
    $argsList = @(
        '--headless=new',
        '--disable-gpu',
        '--no-sandbox',
        '--allow-file-access-from-files',
        "--user-data-dir=`"$tmpProfile`"",
        '--dump-dom',
        '--virtual-time-budget=30000',
        $url
    )
    $proc = Start-Process -FilePath $browser -ArgumentList $argsList -PassThru -RedirectStandardOutput $outFile -RedirectStandardError $errFile
    if (-not $proc.WaitForExit(15000)) {
        try { $proc.Kill() } catch {}
        Write-Error "Headless browser timed out after 15s."
        exit 1
    }
    $domStr = Get-Content -Path $outFile -Raw -Encoding UTF8 -ErrorAction SilentlyContinue
    if (-not $domStr) { $domStr = '' }
    if ($domStr -match '<pre id="phase8-test-results">([\s\S]*?)</pre>') {
        $jsonText = [System.Net.WebUtility]::HtmlDecode($Matches[1])
        $parsed = $jsonText | ConvertFrom-Json
        $failed = 0
        foreach ($r in $parsed.results) {
            if ($r.pass) {
                Write-Host "[PASS] $($r.name)" -ForegroundColor Green
            } else {
                Write-Host "[FAIL] $($r.name): $($r.error)" -ForegroundColor Red
                $failed++
            }
        }
        Write-Host "`nFrontend integrity suite: $($parsed.results.Count - $failed)/$($parsed.results.Count) passed."
        if ($failed -gt 0) { exit 1 }
    } else {
        $errPreview = (Get-Content -Path $errFile -ErrorAction SilentlyContinue | Select-Object -First 15) -join "`n"
        $stuck = if ($domStr -match 'data-running-test="([^"]*)"') { $Matches[1] } else { 'loading the page' }
        Write-Error "The tests did not finish. Last one: $stuck. Exit=$($proc.ExitCode) DOM length=$($domStr.Length)`n$errPreview"
        exit 1
    }
} finally {
    Remove-Item -Path $tmpHtml,$tmpProfile,$outFile,$errFile -Recurse -Force -ErrorAction SilentlyContinue
}
