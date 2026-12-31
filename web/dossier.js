function opponentReport(games, names) {
  const selected = new Set(names.map(name => name.toLowerCase()));
  const rows = [];
  for (const game of games) {
    const white = selected.has(game.white.toLowerCase());
    if (white === selected.has(game.black.toLowerCase())) continue;
    const result = String(game.result).replace('½', '1/2').replace('½', '1/2');
    const points = {'1-0': 1, '0-1': 0, '1/2-1/2': .5}[result];
    if (points == null) continue;
    const own = +(white ? game.white_elo : game.black_elo);
    const rival = +(white ? game.black_elo : game.white_elo);
    rows.push({ rival,
      game, side: white ? 'White' : 'Black', score: white ? points : 1 - points,
      expected: own && rival ? 1 / (1 + 10 ** ((rival - own) / 400)) : null,
      year: parseInt(game.date || game.year) || 0
    });
  }
  rows.sort((a,b) => b.year - a.year || String(b.game.date || '').localeCompare(String(a.game.date || '')));
  const latest = rows[0]?.year;
  const groups = new Map();
  function add(label, row) {
    if (!groups.has(label)) groups.set(label, []);
    groups.get(label).push(row);
  }
  for (const row of rows) {
    add('All', row);
    add(row.side, row);
    if (row.year) add(row.year >= latest - 1 ? 'Latest two years' : 'Earlier', row);
    if (+row.game.moves) add(row.game.moves <= 25 ? '≤25 moves' : row.game.moves <= 50 ? '26–50 moves' : '51+ moves', row);
    if (row.year) add('Year ' + row.year, row);
    if (row.game.event && row.game.event !== '?') {
      add('Tournament · ' + (row.year || '?') + ' · ' + row.game.event + ' · ' + (row.game.site || ''), row);
    }
    if (row.game.eco) add(row.side + ' · ' + row.game.eco, row);
  }
  return groups;
}

function showOpponentReport(games, names, key) {
  const groups = opponentReport(games, names);
  const dialog = document.createElement('dialog');
  dialog.style.cssText = 'width:min(900px,90vw);background:var(--panel,#202630);color:var(--text,#eee);border:1px solid #8886;border-radius:12px;font-size:14px';
  document.body.append(dialog);
  dialog.onclose = () => dialog.remove();
  dialog.innerHTML = '<button style="float:right">Close</button><strong></strong><p></p><div style="overflow:auto;max-height:42vh"></div><h3></h3><section style="max-height:28vh;overflow:auto"></section>';
  dialog.querySelector('button').onclick = () => dialog.close();
  dialog.querySelector('strong').textContent = names.join(' + ');
  const all = groups.get('All') || [];
  dialog.querySelector('p').textContent = all.length + ' finished games from ' + games.length + ' returned at the starting position (limit 500). Latest two years end in ' + (all[0]?.year || 'unknown') + '. Δ shows score minus Elo expectation in percentage points for rated pairs. Estimated TPR uses average rated opposition plus the logistic score adjustment. Perfect and zero scores have no finite estimate.';
  const table = document.createElement('table');
  table.style.cssText = 'width:100%;text-align:right;line-height:2';
  table.innerHTML = '<thead><tr><th>Sample / ECO</th><th>Games</th><th>W–D–L</th><th>Score</th><th>Δ</th><th>Rated pairs</th><th>Est. TPR</th></tr></thead>';
  const body = table.createTBody();
  dialog.querySelector('div').append(table);
  function review(label, rows) {
    dialog.querySelector('h3').textContent = label + ' · newest first';
    const list = dialog.querySelector('section');
    list.replaceChildren();
    list.scrollTop = 0;
    for (const {game} of rows) {
      const button = document.createElement('button');
      button.style.cssText = 'display:block;width:100%;text-align:left;padding:6px';
      button.textContent = [game.date || game.year, game.white, game.result, game.black, game.eco, game.event].join('   ');
      button.onclick = () => {
        dialog.close();
        const body = document.createElement('div');
        renderSortableGamesTable({container:body,games:[game],dbKey:key,fromFen:Chess.START_FEN,cfgHiddenKey:'hiddenColsPrep',sortStateKey:'prep',enableMultiSelect:false});
        body.querySelector('tbody tr').click();
      };
      list.append(button);
    }
  }
  for (const [label, rows] of [...groups].sort(([a,x],[b,y]) => Number(a.includes(' · '))-Number(b.includes(' · ')) || y.length-x.length)) {
    const rated = rows.filter(r => r.expected != null);
    const delta = rated.reduce((sum,r) => sum + r.score - r.expected,0);
    const record = [1,.5,0].map(n => rows.filter(r => r.score === n).length);
    const tr = body.insertRow();
    const filter = document.createElement('button');
    filter.textContent = label;
    filter.onclick = () => review(label, rows);
    tr.insertCell().append(filter);
    const opponents = rows.filter(r => r.rival > 0);
    const fraction = opponents.reduce((sum,r) => sum + r.score, 0) / opponents.length;
    const average = opponents.reduce((sum,r) => sum + r.rival, 0) / opponents.length;
    const performance = fraction > 0 && fraction < 1
      ? Math.round(average + 400 * Math.log10(fraction / (1 - fraction))) : '—';
    for (const value of [rows.length,record.join('–'),((record[0]+record[1]/2)*100/rows.length).toFixed(1)+'%',rated.length ? (100*delta/rated.length).toFixed(1) : '—',rated.length, performance]) {
      tr.insertCell().textContent = value;
    }
  }
  TalonColumns.attach(table, 'dossier');
  review('All', all);
  dialog.showModal();
}

document.getElementById('prepRunBtn')?.insertAdjacentHTML('afterend', '<button id="opponentReportBtn" class="primary-sm">Dossier</button>');
document.getElementById('opponentReportBtn')?.addEventListener('click', async function () {
  const names = prepState.players.map(p => p.name);
  if (!names.length) return toast('Select a player from suggestions. Add other spellings to combine them.');
  const key = $('prepDbSelect').value || prepState.dbKey;
  const query = new URLSearchParams({fen: Chess.START_FEN, color:'both', limit:'500', players:names.join('|')});
  if (key !== 'baza') query.set('path', key);
  this.disabled = true;
  try {
    const data = await bridgeFetch('/api/' + (key === 'baza' ? 'db' : 'mywork') + '/prepare?' + query);
    if (key !== ($('prepDbSelect').value || prepState.dbKey) ||
        JSON.stringify(names) !== JSON.stringify(prepState.players.map(p => p.name))) return;
    const games = key === 'baza' ? data.games : data.games.map(g => ({...g, _myworkPath:key, _myworkGameIndex:g.id}));
    showOpponentReport(games, names, key);
  } catch (error) {
    toast(error.message);
  } finally {
    this.disabled = false;
  }
});

document.getElementById('opponentReportBtn')?.insertAdjacentHTML('afterend', '<button id="prepWatch" class="primary-sm">Watchlist</button>');
document.getElementById('prepWatch')?.addEventListener('click', () => {
  const storageKey = 'talon.prep.watch.v1';
  const dialog = document.createElement('dialog');
  dialog.style.cssText = 'background:var(--panel,#202630);color:var(--text,#eee);width:min(440px,85vw);border:1px solid #8886;border-radius:10px';
  dialog.innerHTML = '<form method="dialog"><button style="float:right">Close</button><strong>Opponent watchlist</strong></form><p>Paste one name per line. Choose a name below to search for matching database records.</p><textarea rows="4" style="width:100%" aria-label="Player names"></textarea><button>Add names and selected players</button><section style="max-height:45vh;overflow:auto"></section>';
  document.body.append(dialog);
  dialog.onclose = () => dialog.remove();
  const input = dialog.querySelector('textarea');
  const list = dialog.querySelector('section');
  function save(names) {
    try {
      localStorage.setItem(storageKey, JSON.stringify(names));
      render(names);
      input.value = '';
    } catch (error) {
      toast(error.message);
    }
  }
  function render(names) {
    list.replaceChildren();
    for (const name of names) {
      const row = document.createElement('div');
      const search = document.createElement('button');
      search.textContent = name;
      search.onclick = () => {
        dialog.close();
        const field = $('prepPlayerInput');
        field.value = name;
        field.focus();
        field.dispatchEvent(new Event('input'));
      };
      const remove = document.createElement('button');
      remove.textContent = 'Remove';
      remove.onclick = () => save(names.filter(n => n !== name));
      row.append(search,remove);
      list.append(row);
    }
  }
  function read() {
    return JSON.parse(localStorage.getItem(storageKey) || '[]');
  }
  dialog.querySelector('textarea + button').onclick = () => {
    const additions = [...input.value.split(/\r?\n/), ...prepState.players.map(p => p.name)];
    save([...new Set([...read(), ...additions.map(n => n.trim()).filter(Boolean)])]);
  };
  render(read());
  dialog.showModal();
});
