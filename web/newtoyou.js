// New to you: rare moves of strong players in recent games, set against the user's own files.
// Nothing is searched until the user presses Run. Loaded before app.js.
window.TalonNew = (() => {
  const API = '/api/new-to-you';
  const IDEAS = 'new-to-you';
  const PLAYERS = 'new-to-you-players';

  let data = null;       // Everything the bridge knows about this page.
  let players = null;    // The list on screen in the Players view.
  let source = '';       // IDEAS or PLAYERS while the page is on screen.
  let filter = 'all';
  let query = '';
  let chosen = null;     // Id of the idea in the preview.
  let ply = null;        // Position in the preview. Empty means the idea itself.
  let changingFile = false;
  let undo = [];         // What takes back each step made here, the last one at the end.
  let files = null;      // The user's files, as the window to choose from shows them.
  let polling = 0;
  let noteTimer = 0;
  let counts = { count: '', followed: {} };
  let days = null;       // First and last day to search.

  const GUIDE = `<h3>How this page works</h3>
    <p><b>Run</b> looks through games of strong players in your game database, for the dates you choose. It keeps opening moves that are rare and not in your own databases, and Stockfish takes out the bad ones.</p>
    <p>New ideas go on top. Ideas you have had before do not come back.</p>
    <dl>
      <dt>My lines</dt><dd>Only positions from the databases you compare with.</dd>
      <dt>Any opening</dt><dd>Also openings that are in none of them.</dd>
      <dt>Compare with</dt><dd>The databases that hold your openings.</dd>
      <dt><i class="n-idea">Orange</i> and <i class="n-yours">blue</i></dt><dd>The new move, and the moves you have there.</dd>
      <dt>+0.20 → +0.65</dt><dd>White’s eval after the move, and some moves later.</dd>
      <dt>Heart</dt><dd>Keeps an idea under Saved.</dd>
      <dt>×</dt><dd>Deletes an idea for good.</dd>
      <dt>Hide all</dt><dd>Clears the list. The ideas wait under Hidden.</dd>
      <dt>Add all to NewIdeas</dt><dd>Copies the games into a database of their own.</dd>
    </dl>`;

  const icon = id => TalonLibrary.icon(id);
  const page = () => $('newToYou');
  const part = name => page().querySelector(`[data-part="${name}"]`);
  const post = (path, body) => localApiFetch(API + path, { method: 'POST', body: JSON.stringify(body) });
  const onScreen = () => source && !$('databasesView').hidden && !$('databasesView').classList.contains('db-opened');

  // ---- Names, dates and numbers ----
  const last = name => name.split(',')[0].replace(/\d+/g, '').trim() || '?';
  const fullName = name => name.replace(/\d+/g, '').split(',').map(s => s.trim()).filter(Boolean).join(', ');
  const keyOf = name => {
    const [family, ...rest] = name.split(',');
    return `${family.trim().toLowerCase()}|${[...rest.join(',').trim()][0]?.toLowerCase() || ''}`;
  };
  const follows = name => keyOf(name) in data.followed;
  const opening = g => data.renamed[g.opening] || g.opening;
  const result = g => g.res.replace('1/2-1/2', '½-½');
  // The weekly online events have names like "1st 3-0 Thu 24th Dec 2026".
  const event = g => /^titled tue/i.test(g.event) ? 'Titled Tuesday' : g.event.replace(/^\d+(?:st|nd|rd|th) (\d+)-(\d+) .*/, 'Online $1+$2');
  const dateOf = g => {
    const [y, m, d] = g.date.split('-').map(Number);
    const sameYear = data.newest?.startsWith(String(y));
    return new Date(y, m - 1, d).toLocaleDateString('en-US', { month: 'short', day: 'numeric', year: sameYear ? undefined : 'numeric' });
  };
  const daysOf = r => r.from === r.to ? dateOf({ date: r.to }) : `${dateOf({ date: r.from })} – ${dateOf({ date: r.to })}`;
  const plural = (n, word) => `${n.toLocaleString()} ${word}${n === 1 ? '' : 's'}`;
  const fileName = path => path.replace(/\.pgn$/i, '');
  const numbered = (i, san) => `${(i >> 1) + 1}${i % 2 ? '...' : '.'}${san}`;
  const pawns = v => Math.abs(v) >= 9999 ? (v > 0 ? '+M' : '−M') : (v < 0 ? '−' : '+') + (Math.abs(v) / 100).toFixed(2);

  // Evals are from White's side, as on the board. Whether it worked is from the side that played it.
  const gain = g => g.ev ? (g.ev[1] - g.ev[0]) * (g.ply % 2 ? -1 : 1) : null;
  function verdict(g) {
    if (!g.ev) return '';
    return gain(g) >= 50 ? 'Worked' : gain(g) <= -50 ? 'Backfired' : 'Held';
  }
  const verdictClass = g => ({ Worked: 'n-up', Backfired: 'n-down' })[verdict(g)] || '';
  const evalText = g => g.ev
    ? `<span class="n-ev ${verdictClass(g)}" title="${verdict(g)}: eval when played, then ${g.later} moves later">${pawns(g.ev[0])} → ${pawns(g.ev[1])}</span>` : '';

  // ---- Which ideas are shown ----
  const kept = () => { const gone = new Set(data.deleted); return data.ideas.filter(g => !gone.has(g.id)); };
  const isHidden = g => data.hidden.includes(g.id);
  const alive = () => kept().filter(g => !isHidden(g));
  function shown() {
    const q = query.trim().toLowerCase();
    // Saved ideas stay in Saved when they are hidden.
    return (filter === 'saved' ? kept() : filter === 'hidden' ? kept().filter(isHidden) : alive()).filter(g =>
      (filter === 'all' || filter === 'hidden' || (filter === 'followed' && follows(g.by)) || (filter === 'saved' && isSaved(g)) || (filter === 'worked' && verdict(g) === 'Worked'))
      && (!q || [g.mv, opening(g), g.full, g.eco, g.white, g.black, g.event].join(' ').toLowerCase().includes(q)));
  }
  const isSaved = g => g.id in data.saved || data.hearts.includes(g.id);
  const current = () => data.ideas.find(g => g.id === chosen);

  // ---- The list ----
  const star = name => {
    const on = follows(name);
    const label = `${on ? 'Unfollow' : 'Follow'} ${escHtml(last(name))}`;
    return `<button type="button" class="n-star" data-star="${escHtml(name)}" aria-pressed="${on}" aria-label="${label}" title="${label}">${icon('star')}</button>`;
  };
  const heart = g => {
    const on = isSaved(g);
    const label = on ? 'Take out of Saved' : 'Save';
    return `<button type="button" class="n-heart" data-heart="${g.id}" aria-pressed="${on}" aria-label="${label}" title="${label}"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 20.5 4.2 12.7a5 5 0 0 1 7.1-7.1l.7.8.7-.8a5 5 0 0 1 7.1 7.1z"/></svg></button>`;
  };
  const cross = g => `<button type="button" class="n-x" data-delete="${g.id}" title="Delete (Del)" aria-label="Delete this idea">×</button>`;

  const mark = g => follows(g.by) ? `<span class="n-mark" title="You follow ${escHtml(last(g.by))}">${icon('star')}</span>` : '';

  const card = g => `<div class="home-db-card${g.id === chosen ? ' on' : ''}" tabindex="0" role="button" data-id="${g.id}">
    <div class="home-dbc-text">
      <div class="home-dbc-head"><span class="home-dbc-name">${escHtml(last(g.white))}<i>–</i>${escHtml(last(g.black))}</span><span class="n-res">${result(g)}</span>${mark(g)}</div>
      <div class="home-dbc-meta"><span data-opening="${escHtml(g.opening)}" title="${escHtml(g.full)}">${escHtml(opening(g))}</span> · <span class="n-idea">${escHtml(g.mv)}</span></div>
      <div class="home-dbc-meta">${escHtml(event(g))}, ${dateOf(g)}</div>
      <div class="home-dbc-meta">${evalText(g) || '&nbsp;'}</div>
    </div><div class="home-dbc-actions">${heart(g)}${cross(g)}</div></div>`;

  function table(list, saved = false) {
    const head = saved ? '<th>Tag</th><th>File</th>'
      : '<th style="width:78px" data-first="asc">Idea</th><th class="n-opt">Opening</th><th class="n-opt">Tournament</th><th class="n-opt" style="width:58px">Date</th><th style="width:112px" title="Sorts by how well the move worked">Eval</th>';
    const player = (name, elo, follow) => `<td class="n-name">${escHtml(last(name))} <small>${elo}</small>${follow ? mark(follow) : ''}</td>`;
    const row = g => {
      const s = data.saved[g.id];
      const cells = saved ? `<td>${s?.how === 'own' ? `<span class="n-tag">${escHtml(s.tag)}</span>` : `<span class="n-idea">${escHtml(g.mv)}</span>`}</td><td>${escHtml(!s ? '' : s.how === 'own' ? fileName(s.path) : s.name)}</td>`
        : `<td class="n-idea" data-v="${g.ply}">${escHtml(g.mv)}</td><td class="n-opt" data-opening="${escHtml(g.opening)}" title="${escHtml(g.full)}">${escHtml(opening(g))} <small>${escHtml(g.eco)}</small></td><td class="n-opt">${escHtml(event(g))}</td><td class="n-opt" data-v="${g.date.replaceAll('-', '')}">${dateOf(g)}</td><td data-v="${gain(g) ?? ''}">${evalText(g)}</td>`;
      return `<tr data-id="${g.id}" class="${g.id === chosen ? 'selected-row' : ''}">${player(g.white, g.we, g.by === g.white && g)}${player(g.black, g.be, g.by === g.black && g)}<td>${result(g)}</td>${cells}<td class="n-keep">${heart(g)}${cross(g)}</td></tr>`;
    };
    return `<table class="games-table n-list"><thead><tr><th>White</th><th>Black</th><th style="width:52px">Result</th>${head}<th style="width:52px"></th></tr></thead><tbody>${list.map(row).join('')}</tbody></table>`;
  }

  // The ideas of each search, the newest search first, and in it the followed players first.
  function sections(list) {
    const byRun = new Map(data.runs.map(r => [r.id, []]));
    for (const g of list) {
      const run = byRun.has(g.run) ? g.run : 0;
      if (!byRun.has(run)) byRun.set(run, []);
      byRun.get(run).push(g);
    }
    return [...byRun].filter(([, ideas]) => ideas.length)
      .map(([run, ideas]) => [run, [...ideas.filter(g => follows(g.by)), ...ideas.filter(g => !follows(g.by))]]);
  }

  function ideasHtml() {
    const list = filter === 'saved' ? shown() : sections(shown()).flatMap(s => s[1]);
    if (list[0] && !list.some(g => g.id === chosen)) { chosen = list[0].id; ply = null; changingFile = false; }
    if (!list.length) {
      if (!alive().length && filter === 'all' && !query) return `<div class="n-empty"><p>${data.newest ? 'No ideas in the list. Run a search to find rare moves in recent games.' : 'No games to search yet. Import a database first, or get recent games with Sync.'}</p>${data.newest && !data.running ? '<button type="button" class="n-go" data-open-run>Run</button>' : ''}</div>`;
      const text = { hidden: 'Nothing is hidden.', saved: 'Click the heart on an idea to save it here.', followed: 'No new ideas from players you follow. Add more under Players.', worked: 'No idea has worked out yet.' };
      return `<div class="n-empty"><p>${query ? 'No ideas match.' : text[filter] || 'No ideas match.'}</p></div>`;
    }
    if (filter === 'saved') return table(list, true);
    const some = l => cfg.newToYouView === 'list' ? table(l) : `<div class="home-db-grid">${l.map(card).join('')}</div>`;
    return sections(list).map(([run, ideas]) => {
      const info = data.runs.find(r => r.id === run);
      const title = !info ? 'Earlier ideas' : `${info === data.runs[0] ? 'Newest search' : 'Earlier search'}<small>games of ${daysOf(info)}</small>`;
      const act = (what, text, hint) => `<button type="button" class="text-link" data-${what}="${run}" title="${hint}">${text}</button>`;
      const acts = filter === 'hidden' ? act('unhide', 'Show again', 'Puts these ideas back in the list')
        : (ideas.some(g => !(g.id in data.saved)) ? act('add-all', 'Add all to NewIdeas', 'Copies these games into your NewIdeas database') : '')
          + act('hide', 'Hide all', 'Takes these ideas out of the list. You find them under Hidden.');
      return `<div class="n-sec"><span>${title}<small>${plural(ideas.length, 'idea')}</small></span>${acts}</div>${some(ideas)}`;
    }).join('');
  }

  // ---- Players ----
  const ideasBy = key => alive().filter(g => keyOf(g.by) === key).length;

  async function loadPlayers() {
    const asked = query;
    try {
      const list = await localApiFetch(`${API}/players?q=${encodeURIComponent(asked)}`);
      if (asked !== query) return;
      players = list;
    } catch (err) {
      players = [];
      note(escHtml(err.message));
    }
    if (source === PLAYERS) drawMain();
  }

  function playersHtml() {
    if (!players) return '<div class="n-empty"><p>Loading players…</p></div>';
    let list = players;
    if (filter === 'followed') {
      const known = new Map(players.map(p => [p.key, p]));
      list = Object.entries(data.followed)
        .filter(([, name]) => name.toLowerCase().includes(query.trim().toLowerCase()))
        .map(([key, name]) => known.get(key) || { key, name });
    }
    if (!list.length) return `<div class="n-empty"><p>${filter === 'followed' && !query ? 'Star a player to follow them.' : 'No players found.'}</p></div>`;
    const row = p => {
      const ideas = ideasBy(p.key);
      return `<tr><td>${star(p.name)}</td><td class="n-num n-opt">${p.rank ?? ''}</td><td class="n-name">${escHtml(fullName(p.name))}</td><td class="n-num">${p.elo ?? ''}</td><td class="n-num n-opt">${p.games?.toLocaleString() ?? ''}</td><td class="n-num">${ideas ? `<button type="button" class="text-link" data-ideas-of="${escHtml(p.name)}">${ideas}</button>` : ''}</td></tr>`;
    };
    return `<table class="games-table n-list n-players"><thead><tr><th style="width:30px"></th><th class="n-num n-opt" style="width:38px" data-first="asc">#</th><th>Player</th><th class="n-num" style="width:76px">Rating</th><th class="n-num n-opt" style="width:130px" title="Classical and rapid games in the last six months">Recent games</th><th class="n-num" style="width:96px">New ideas</th></tr></thead><tbody>${list.map(row).join('')}</tbody></table>`;
  }

  async function follow(name) {
    const key = keyOf(name);
    const on = !(key in data.followed);
    if (on) data.followed[key] = name; else delete data.followed[key];
    counts.followed = data.followed;
    draw();
    try { await post('/change', on ? { follow: name } : { unfollow: name }); } catch (err) { note(escHtml(err.message)); }
    if (source) loadDatabasesWindow();
  }

  // ---- The board ----
  const boards = new Map(); // Id of an idea to all positions of its game.
  function positions(g) {
    if (boards.has(g.id)) return boards.get(g.id);
    const b = [...'rnbqkbnrpppppppp' + '.'.repeat(32) + 'PPPPPPPPRNBQKBNR'];
    const at = sq => sq.charCodeAt(0) - 97 + 8 * (8 - sq[1]);
    const all = [b.join('')];
    for (const move of g.uci) {
      const from = at(move.slice(0, 2));
      const to = at(move.slice(2, 4));
      const piece = b[from];
      const kind = piece.toUpperCase();
      if (kind === 'P' && from % 8 !== to % 8 && b[to] === '.') b[(from >> 3) * 8 + to % 8] = '.';
      if (kind === 'K' && Math.abs(from - to) === 2) {
        const rook = to > from ? from + 3 : from - 4;
        b[(from + to) / 2] = b[rook];
        b[rook] = '.';
      }
      b[to] = !move[4] ? piece : piece === 'P' ? move[4].toUpperCase() : move[4];
      b[from] = '.';
      all.push(b.join(''));
    }
    if (boards.size > 30) boards.clear();
    boards.set(g.id, all);
    return all;
  }

  function boardHtml(g, at) {
    const flip = g.ply % 2 === 1;
    const place = n => `${(flip ? 7 - n : n) * 12.5}%`;
    const square = sq => [sq.charCodeAt(0) - 97, 8 - sq[1]];
    let html = '';
    if (at !== g.ply && at) {
      for (const sq of [g.uci[at - 1].slice(0, 2), g.uci[at - 1].slice(2, 4)]) {
        const [x, y] = square(sq);
        html += `<u style="left:${place(x)};top:${place(y)}"></u>`;
      }
    }
    [...positions(g)[at]].forEach((p, i) => {
      if (p !== '.') html += `<img alt="" draggable="false" src="/pieces/${p < 'a' ? 'w' : 'b'}${p.toUpperCase()}.svg" style="left:${place(i % 8)};top:${place(i >> 3)}">`;
    });
    if (at === g.ply) {
      const arrow = (move, color, opacity, width) => {
        const middle = sq => square(sq).map(n => (flip ? 7 - n : n) + .5);
        const [ax, ay] = middle(move.slice(0, 2));
        const [bx, by] = middle(move.slice(2, 4));
        const len = Math.hypot(bx - ax, by - ay);
        const [dx, dy] = [(bx - ax) / len, (by - ay) / len];
        const p = (d, s) => `${(ax + dx * d - dy * s * width).toFixed(3)} ${(ay + dy * d + dx * s * width).toFixed(3)}`;
        const outline = [[.32, .085], [len - .36, .085], [len - .36, .24], [len + .04, 0], [len - .36, -.24], [len - .36, -.085], [.32, -.085]];
        return `<path fill="${color}" opacity="${opacity}" d="M${outline.map(o => p(...o)).join('L')}Z"/>`;
      };
      const [first, ...more] = g.yours;
      html += `<svg viewBox="0 0 8 8" aria-hidden="true">${more.map(y => arrow(y.u, '#2f6fe0', .42, .8)).join('')}${first ? arrow(first.u, '#2f6fe0', .92, 1) : ''}${arrow(g.uci[g.ply], '#e79a0c', .96, 1.15)}</svg>`;
    }
    const label = at === g.ply ? `before ${g.mv}` : at ? `after ${numbered(at - 1, g.moves[at - 1])}` : 'at the start';
    return `<div class="n-board" role="img" aria-label="Position ${escHtml(label)}">${html}</div>`;
  }

  // ---- The preview ----
  function statsHtml(g) {
    const points = Math.round(g.scored) - Math.round(g.expected);
    const score = g.finished >= 10
      ? `<div title="Compared with what the players’ ratings predict"><dt>Score</dt><dd>${Math.round(g.scored)}%<small class="${points > 0 ? 'n-up' : points < 0 ? 'n-down' : ''}">${points ? `${points < 0 ? '−' : '+'}${Math.abs(points)}%` : '±0%'}</small></dd></div>` : '';
    const evals = g.ev ? `<div title="Eval right after the move. Stockfish’s best move was ${(g.loss ?? 0).toFixed(2)} better."><dt>Eval</dt><dd>${pawns(g.ev[0])}</dd></div><div title="${verdict(g)}"><dt>+${g.later} moves</dt><dd class="${verdictClass(g)}">${pawns(g.ev[1])}</dd></div>` : '';
    return `<dl class="n-stats"><div><dt>Elite games</dt><dd>${g.played.toLocaleString()}<small>of ${g.seen.toLocaleString()}</small></dd></div>${score}${evals}</dl>`;
  }

  function saveHtml(g) {
    const s = data.saved[g.id];
    const link = (action, text) => `<button type="button" class="text-link" data-${action}>${text}</button>`;
    if (!s) {
      const home = g.homes[0];
      const where = !home ? '' : `<div class="n-home">${icon('folder')}<span>${g.base < g.ply ? 'Nearest: ' : ''}<b>${escHtml(home.name)}</b> in ${escHtml(fileName(home.path))}</span>${link('open', 'Open')}</div>`;
      return `${where}<div class="n-do"><button type="button" data-save="own">Add as separate game</button>${home ? '<button type="button" class="n-quiet" data-save="merge">Merge into it</button>' : ''}</div>`;
    }
    const own = s.how === 'own';
    const text = own ? `Added to <b>${escHtml(fileName(s.path))}</b> as its own game` : `Merged into <b>${escHtml(s.name)}</b> in ${escHtml(fileName(s.path))}`;
    const choices = own
      ? [...new Set([s.path, ...g.homes.map(h => h.path), 'NewIdeas.pgn', ...dbmAllMyWorkPaths])].map(p => [p, fileName(p), p === s.path])
      : g.homes.map(h => [JSON.stringify([h.path, h.index]), `${h.name} (${fileName(h.path)})`, h.path === s.path && h.index === s.index]);
    return `<div class="n-saved" role="status"><p>${text}</p>
      ${own ? `<label>Tag<input data-tag value="${escHtml(s.tag)}" maxlength="60" autocomplete="off"></label>` : ''}
      ${changingFile ? `<label>${own ? 'File' : 'Game'}<select data-to>${choices.map(([v, t, on]) => `<option value="${escHtml(v)}"${on ? ' selected' : ''}>${escHtml(t)}</option>`).join('')}</select></label>` : ''}
      <div class="n-links">${link('unsave', 'Undo')}${changingFile || choices.length < 2 ? '' : link('change-file', own ? 'Change file' : 'Change game')}${link('open', 'Open')}</div></div>`;
  }

  function drawSide() {
    const box = part('side');
    const g = source === IDEAS && shown().length ? current() : null;
    box.hidden = !g;
    if (!g) return;
    const at = Math.min(ply ?? g.ply, g.uci.length);
    const name = n => `${escHtml(last(n))}${star(n)}`;
    const nav = (step, sign, label) => `<button type="button" data-step="${step}" aria-label="${label}">${sign}</button>`;
    const yours = g.yours.map(y => y.m.replace(/^\d+\.+/, '')).join(', ');
    const here = at === g.ply
      ? `<span><b class="n-idea">${escHtml(g.moves[g.ply])}</b> new${yours ? `, <b class="n-yours">${escHtml(yours)}</b> yours` : ''}</span>`
      : `<span><button type="button" class="text-link" data-ply="${g.ply}">Back to ${escHtml(g.mv)}</button></span>`;
    box.innerHTML = `<h2>${name(g.white)} <i>–</i> ${name(g.black)}</h2>
      <p class="n-who">${g.we} – ${g.be}, ${result(g)}<br>${escHtml(event(g))}, ${dateOf(g)}<br><span data-opening="${escHtml(g.opening)}" title="${escHtml(g.full)}">${escHtml(opening(g))}</span>, ${escHtml(g.eco)}${g.times > 1 ? `<br>Played ${g.times > 2 ? `${g.times} times` : 'twice'} in these games` : ''}</p>
      ${boardHtml(g, at)}
      <div class="n-nav">${nav(-999, '«', 'First move')}${nav(-1, '‹', 'Previous move')}${nav(1, '›', 'Next move')}${nav(999, '»', 'Last move')}${here}</div>
      ${statsHtml(g)}
      <p class="n-line">${g.moves.map((m, i) => `<button type="button" class="mini-mv${i === g.ply ? ' n-idea' : ''}${at === i + 1 ? ' active' : ''}" data-ply="${i + 1}">${i % 2 ? '' : `${(i >> 1) + 1}.`}${escHtml(m)}</button>`).join(' ')}</p>
      ${saveHtml(g)}`;
    const line = box.querySelector('.n-line');
    const active = line.querySelector('.active') || line.querySelector('.n-idea');
    if (active) line.scrollTop = active.offsetTop - line.clientHeight / 2 + 10;
  }

  // ---- The page ----
  function build() {
    if (page().childElementCount) return;
    const number = (label, name, min, max, step, unit, title) => `<label title="${title}">${label}<span class="n-num-in"><input type="number" data-set="${name}" min="${min}" max="${max}" step="${step}" required><i>${unit}</i></span></label>`;
    page().innerHTML = `
      <div class="dbm-bar">
        <div style="display:flex;align-items:center;gap:6px"><button type="button" class="outline-btn" data-library title="Expand Library sidebar" hidden>› Library</button><strong data-part="title"></strong>
          <div class="n-guide" data-part="guide-box"><button type="button" class="n-i" data-guide aria-expanded="false" aria-label="How this page works" title="How this page works">i</button><div class="n-pop" data-part="guide" hidden>${GUIDE}</div></div>
          <button type="button" class="outline-btn n-files" data-files-open title="Choose the opening databases that new moves are compared with">${icon('library')}<span data-part="files-label">Compare with…</span></button></div>
        <div class="tools">
          <input type="search" class="home-filter-input" data-part="search" autocomplete="off">
          <div class="seg-tabs" data-part="tabs"></div>
          <div class="seg-tabs n-views" data-part="views">
            <button type="button" class="seg-tab" data-look="grid" title="Cards" aria-label="Cards">${icon('grid')}</button>
            <button type="button" class="seg-tab" data-look="list" title="List" aria-label="List">${icon('list')}</button>
          </div>
          <div class="n-run" data-part="run">
            <button type="button" class="outline-btn" data-open-run aria-expanded="false">${icon('play')}Run</button>
            <form class="n-pop" data-part="pop" hidden>
              <div class="n-where"><span>Look in</span><div class="seg-tabs">
                <button type="button" class="seg-tab" data-where="0">My lines</button><button type="button" class="seg-tab" data-where="1">Any opening</button></div></div>
              <p class="n-hint" data-part="where-hint"></p>
              <div class="n-where"><span>Compare with</span><button type="button" class="outline-btn" data-files-open data-part="files-run">Choose…</button></div>
              <label>Games from<input type="date" data-set="since" required></label>
              <label>to<input type="date" data-set="until" required></label>
              <div class="n-quick"><button type="button" class="text-link" data-days="7">Last 7 days</button><button type="button" class="text-link" data-days="30">30 days</button><button type="button" class="text-link" data-days="90">90 days</button></div>
              ${number('Minimum rating', 'min_elo', 2000, 3000, 1, '', 'Of the player with the idea. Players you follow always count.')}
              ${number('Played in at most', 'max_share', 0.1, 100, 'any', '%', 'Of the elite games at the position. Doubled for players you follow.')}
              ${number('Max engine loss', 'max_loss', 0.01, 10, 'any', 'pawns', 'Weaker players get less than this. Players you follow get 1.50.')}
              ${number('Check again after', 'later', 1, 20, 1, 'moves', 'The second evaluation shows whether the idea worked')}
              ${number('Engine time', 'seconds', 1, 60, 1, 's', 'For each position')}
              <label title="Rare moves a little after the point where your lines end">Also just past my lines<input type="checkbox" data-set="beyond"></label>
              <button type="submit" class="n-go">Run New to you</button>
            </form>
          </div>
        </div>
      </div>
      <div class="n-status" data-part="status" role="status" hidden></div>
      <div class="n-wide"><div class="n-dash" data-part="list"></div><aside class="n-side" data-part="side" aria-label="Preview"></aside></div>
      <div class="n-note" data-part="note" role="status" hidden></div>
      <dialog class="n-files-box" data-part="files"></dialog>
      <form class="n-rename" data-part="rename" hidden><input maxlength="60" aria-label="Opening name" autocomplete="off"><button type="submit" class="outline-btn">Rename</button></form>`;
    wire();
  }

  function drawMain() {
    const isPlayers = source === PLAYERS;
    part('title').textContent = isPlayers ? 'Players' : 'New to you';
    page().querySelector('[data-library]').hidden = $('dbmSidebarExpandBtn').hidden;
    const search = part('search');
    search.placeholder = isPlayers ? 'Find a player…' : 'Find a player or opening…';
    if (search.value !== query) search.value = query;
    const tabs = isPlayers ? [['all', 'Top 100'], ['followed', 'Following']] : [['all', 'All'], ['followed', 'Following'], ['worked', 'Worked'], ['saved', 'Saved'], ...(filter === 'hidden' || kept().some(isHidden) ? [['hidden', 'Hidden']] : [])];
    part('tabs').innerHTML = tabs.map(([k, t]) => `<button type="button" class="seg-tab${filter === k ? ' active' : ''}" data-filter="${k}">${t}</button>`).join('');
    part('views').hidden = isPlayers || filter === 'saved';
    for (const b of part('views').children) b.classList.toggle('active', b.dataset.look === (cfg.newToYouView === 'list' ? 'list' : 'grid'));
    part('run').hidden = part('guide-box').hidden = isPlayers;
    page().querySelector('.n-files').hidden = isPlayers;
    drawFilesLabel();
    drawStatus();
    const list = part('list');
    const top = list.scrollTop;
    list.innerHTML = isPlayers ? playersHtml() : ideasHtml();
    const kind = isPlayers ? 'newPlayers' : filter === 'saved' ? 'newSaved' : 'newIdeas';
    for (const t of list.querySelectorAll('table')) TalonColumns.attach(t, kind);
    list.scrollTop = top;
  }

  function draw() {
    if (!data || !source) return;
    drawMain();
    drawSide();
  }

  function drawStatus() {
    const box = part('status');
    const p = data.progress;
    box.hidden = !data.running && !p.error;
    box.classList.toggle('is-error', !data.running && !!p.error);
    if (data.running) {
      if (!box.querySelector('i')) box.innerHTML = '<span></span><div class="n-bar"><i></i></div><button type="button" class="text-link" data-stop>Stop</button>';
      box.querySelector('span').textContent = `${p.stage}…`;
      box.querySelector('i').style.width = `${Math.round(p.fraction * 100)}%`;
    } else {
      box.textContent = p.error || '';
    }
  }

  function note(html, ms = 6000) {
    if (!page().childElementCount) return;
    part('note').innerHTML = html;
    part('note').hidden = false;
    clearTimeout(noteTimer);
    noteTimer = setTimeout(() => { part('note').hidden = true; }, ms);
  }

  // ---- Actions ----
  function pick(id) {
    chosen = id;
    ply = null;
    changingFile = false;
    for (const el of part('list').querySelectorAll('[data-id]')) {
      const on = el.dataset.id === id;
      el.classList.toggle(el.matches('tr') ? 'selected-row' : 'on', on);
      if (on) el.scrollIntoView({ block: 'nearest' });
    }
    drawSide();
  }
  const rowIds = () => [...part('list').querySelectorAll('[data-id]')].map(el => el.dataset.id);

  function step(by) {
    const g = current();
    if (!g) return;
    ply = Math.max(0, Math.min(g.uci.length, (ply ?? g.ply) + by));
    drawSide();
  }

  function remove(id) {
    const g = data.ideas.find(i => i.id === id);
    if (!g) return;
    const ids = rowIds();
    const at = ids.indexOf(id);
    data.deleted.push(id);
    undo.push(() => {
      data.deleted = data.deleted.filter(d => d !== id);
      chosen = id;
      return post('/change', { restore: id });
    });
    if (chosen === id) { chosen = ids[at + 1] || ids[at - 1] || null; ply = null; changingFile = false; }
    draw();
    count();
    note(`Deleted ${escHtml(last(g.white))} – ${escHtml(last(g.black))}${UNDO}`);
    post('/change', { delete: id }).catch(err => note(escHtml(err.message)));
  }

  function restore() {
    const back = undo.pop();
    if (!back) return;
    part('note').hidden = true;
    ply = null;
    back().catch(err => note(escHtml(err.message)));
    draw();
    if (chosen) pick(chosen);
    count();
  }
  const UNDO = ' <button type="button" class="text-link" data-restore>Undo</button>';

  const ofRun = run => sections(shown()).find(s => s[0] === run)?.[1] || [];

  function hide(run, on) {
    const ids = ofRun(run).map(g => g.id);
    if (!ids.length) return;
    const set = (list, hidden) => {
      const these = new Set(list);
      data.hidden = [...data.hidden.filter(h => !these.has(h)), ...(hidden ? list : [])];
      return post('/change', hidden ? { hide: list } : { unhide: list });
    };
    undo.push(() => set(ids, !on));
    set(ids, on).catch(err => note(escHtml(err.message)));
    ply = null;
    if (!on && !kept().some(isHidden)) filter = 'all';
    draw();
    count();
    note(`${plural(ids.length, 'idea')} ${on ? 'hidden' : 'back in the list'}${UNDO}`);
  }

  async function addAll(run) {
    if (saving) return;
    saving = true;
    try {
      const ids = await post('/save-all', { ids: ofRun(run).map(g => g.id) });
      cachedDbCatalog.fetchedAt = 0;
      await refresh();
      undo.push(async () => {
        await post('/unsave-all', { ids });
        cachedDbCatalog.fetchedAt = 0;
        await refresh();
        draw();
      });
      note(`${plural(ids.length, 'idea')} added to NewIdeas${UNDO}`);
    } catch (err) {
      note(escHtml(err.message));
    }
    saving = false;
    draw();
  }

  // Keeps an idea in Saved without changing any file.
  function keep(id) {
    const g = data.ideas.find(i => i.id === id);
    const s = data.saved[id];
    if (!g) return;
    if (s) {
      pick(id);
      return note(`This one is in ${escHtml(fileName(s.path))}. To take it out, use Undo under the board.`);
    }
    const on = !data.hearts.includes(id);
    data.hearts = on ? [...data.hearts, id] : data.hearts.filter(h => h !== id);
    draw();
    note(on ? 'Added to Saved' : 'Taken out of Saved', 2500);
    post('/change', on ? { heart: id } : { unheart: id }).catch(err => note(escHtml(err.message)));
  }

  let saving = false;
  async function save(change) {
    const g = current();
    if (!g || saving) return;
    saving = true;
    try {
      const s = await post('/save', { id: g.id, ...change });
      if (s) data.saved[g.id] = s;
      changingFile = false;
      cachedDbCatalog.fetchedAt = 0;
    } catch (err) {
      note(escHtml(err.message));
      await refresh();
    }
    saving = false;
    draw();
  }

  async function unsave() {
    const g = current();
    if (!g || saving) return;
    saving = true;
    try {
      await post('/unsave', { id: g.id });
      cachedDbCatalog.fetchedAt = 0;
    } catch (err) {
      note(escHtml(err.message));
    }
    changingFile = false;
    await refresh();
    saving = false;
    draw();
  }

  // The user's game with this idea or position, or for an idea that is not saved the played game.
  async function openInBoard(g, place) {
    try {
      const title = place?.name || `${last(g.white)} – ${last(g.black)}`;
      if (place) {
        const pgn = await fetchSingleMyWorkGamePgn(place.path, place.index);
        openGameInTab(pgn, place.path, title, place.how === 'own' ? g.ply + 1 : null, place.index);
      } else {
        const tags = { Event: g.event, Site: g.site || '?', Date: g.date.replaceAll('-', '.'), White: g.white, Black: g.black, Result: g.res, WhiteElo: g.we, BlackElo: g.be, ECO: g.eco };
        const head = Object.entries(tags).map(([k, v]) => `[${k} "${String(v).replace(/["\\]/g, '')}"]`).join('\n');
        openGameInTab(`${head}\n\n${g.moves.map((m, i) => i % 2 ? m : `${(i >> 1) + 1}. ${m}`).join(' ')} ${g.res}`, null, title, g.ply + 1);
      }
      switchMainView('board');
    } catch (err) {
      note(escHtml(err.message));
    }
  }

  function askName(e, name) {
    showContextMenu(e, [
      { label: 'Rename opening', action: () => {
        const box = part('rename');
        box.hidden = false;
        box.dataset.name = name;
        const input = box.querySelector('input');
        input.value = data.renamed[name] || name;
        box.style.left = `${Math.min(e.clientX, innerWidth - box.offsetWidth - 10)}px`;
        box.style.top = `${Math.min(e.clientY, innerHeight - box.offsetHeight - 10)}px`;
        input.select();
      } },
      ...(data.renamed[name] ? [{ label: `Back to “${name}”`, action: () => rename(name, '') }] : []),
    ]);
  }
  function rename(name, to) {
    to = to.trim();
    if (to && to !== name) data.renamed[name] = to; else delete data.renamed[name];
    draw();
    post('/change', { rename: [name, to] }).catch(err => note(escHtml(err.message)));
  }

  // ---- Run ----
  const WHERE = [
    'Rare moves in positions from the databases you compare with.',
    'Also rare moves in openings that are in none of your databases.',
  ];
  const field = name => part('pop').querySelector(`[data-set="${name}"]`);

  function setWhere(anywhere) {
    for (const b of part('pop').querySelectorAll('[data-where]')) {
      b.classList.toggle('active', Number(b.dataset.where) === anywhere);
      b.setAttribute('aria-pressed', Number(b.dataset.where) === anywhere);
    }
    part('where-hint').textContent = WHERE[anywhere];
  }

  function setDays(count) {
    const end = data.newest || new Date().toISOString().slice(0, 10);
    const first = new Date(`${end}T00:00:00Z`);
    first.setUTCDate(first.getUTCDate() - count + 1);
    field('since').value = first.toISOString().slice(0, 10);
    field('until').value = end;
  }

  function openPop(name, open) {
    const pop = part(name);
    pop.hidden = !open;
    pop.parentElement.querySelector(':scope > button').setAttribute('aria-expanded', open);
  }

  function openRun(open) {
    openPop('pop', open);
    if (!open) return;
    openPop('guide', false);
    for (const name of ['min_elo', 'max_share', 'max_loss', 'later', 'seconds']) field(name).value = data.settings[name];
    field('beyond').checked = data.settings.beyond;
    setWhere(Number(data.settings.anywhere));
    if (days) [field('since').value, field('until').value] = days; else setDays(7);
    loadFiles();
  }

  async function run() {
    if (!part('pop').reportValidity()) return;
    days = [field('since').value, field('until').value];
    const settings = Object.fromEntries(['min_elo', 'max_share', 'max_loss', 'later', 'seconds'].map(n => [n, Number(field(n).value)]));
    settings.beyond = field('beyond').checked;
    settings.anywhere = part('pop').querySelector('[data-where="1"]').classList.contains('active');
    try {
      Object.assign(data, await post('/run', { since: days[0], until: days[1], settings }), { settings: { ...data.settings, ...settings } });
      openRun(false);
    } catch (err) {
      return note(escHtml(err.message));
    }
    drawMain();
    poll();
  }

  // ---- Which databases to compare with ----
  const isOn = f => data.settings.files?.[f.path] ?? f.auto;

  function drawFilesLabel() {
    if (!files || !page().childElementCount) return;
    const on = files.filter(isOn).length;
    part('files-label').textContent = `Compare with ${plural(on, 'database')}`;
    part('files-run').textContent = `${on} of ${plural(files.length, 'database')}`;
    const count = page().querySelector('[data-part="files-count"]');
    if (count) count.textContent = `${on} of ${files.length} chosen`;
  }

  async function loadFiles() {
    try {
      const list = await localApiFetch(`${API}/files`);
      files = list.filter(f => f.why !== 'Empty').map(f => ({ ...f, auto: !f.why }));
      drawFilesLabel();
    } catch (err) {
      note(escHtml(err.message));
    }
  }

  async function openFiles() {
    await loadFiles();
    if (!files) return;
    const box = part('files');
    const row = f => `<tr data-file="${escHtml(f.path)}"><td data-v="${Number(isOn(f))}"><input type="checkbox" aria-label="Compare with ${escHtml(fileName(f.path))}"${isOn(f) ? ' checked' : ''}></td>
      <td class="n-name">${escHtml(fileName(f.path))}</td><td class="n-num">${f.games.toLocaleString()}</td><td class="n-num">${f.analysed.toLocaleString()}</td><td class="n-num">${f.lines.toLocaleString()}</td>
      <td class="n-num" data-v="${f.modified}">${new Date(f.modified).toLocaleDateString('en-US', { month: 'short', day: 'numeric', year: 'numeric' })}</td><td>${escHtml(f.why)}</td></tr>`;
    box.innerHTML = `<h2>Compare with these databases</h2>
      <p class="n-hint">A move counts as new when it is not in the databases you choose. Talon leaves out downloaded games and databases with few variations, unless you tick them.</p>
      <div class="n-files-bar"><input type="search" class="home-filter-input" placeholder="Find a database…" aria-label="Find a database" data-files-find>
        <button type="button" class="outline-btn" data-files-set="1">All</button><button type="button" class="outline-btn" data-files-set="0">None</button><button type="button" class="outline-btn" data-files-set="auto" title="Back to what Talon chooses by itself">Automatic</button>
        <span data-part="files-count"></span></div>
      ${files.length ? `<div class="n-files-list"><table class="games-table n-list n-files-table"><thead><tr><th style="width:52px">Use</th><th>Database</th><th class="n-num" style="width:76px">Games</th><th class="n-num" style="width:128px" title="Games with at least three variations">With variations</th><th class="n-num" style="width:92px">Variations</th><th class="n-num" style="width:108px">Last changed</th><th style="width:136px">Left out because</th></tr></thead><tbody>${files.map(row).join('')}</tbody></table></div>`
        : '<div class="n-empty"><p>You have no databases of your own yet. Choose Any opening to search without them.</p></div>'}
      <div class="n-files-end"><button type="button" class="n-go" data-files-close>Done</button></div>`;
    const table = box.querySelector('table');
    if (table) TalonColumns.attach(table, 'newFiles');
    drawFilesLabel();
    if (!box.open) box.showModal();
    box.querySelector('[data-files-find]').focus();
  }

  // `on` is true, false, or null for Talon's own choice.
  function useFiles(paths, on) {
    const chosen = data.settings.files = { ...data.settings.files };
    for (const path of paths) if (on === null) delete chosen[path]; else chosen[path] = on;
    for (const row of part('files').querySelectorAll('[data-file]')) {
      const now = isOn(files.find(f => f.path === row.dataset.file));
      row.querySelector('input').checked = now;
      row.cells[0].dataset.v = Number(now);
    }
    drawFilesLabel();
    post('/change', { files: Object.fromEntries(paths.map(p => [p, on])) }).catch(err => note(escHtml(err.message)));
  }

  function poll() {
    clearTimeout(polling);
    if (!data?.running) return;
    polling = setTimeout(async () => {
      try {
        Object.assign(data, await localApiFetch(`${API}/run`));
      } catch {
        return poll();
      }
      if (data.running) {
        if (source) drawStatus();
        return poll();
      }
      await refresh();
      const { added, note: text } = data.progress;
      if (added != null) { filter = 'all'; query = ''; }
      if (added) { chosen = null; ply = null; }
      draw();
      if (added) part('list').scrollTop = 0;
      if (added != null) note(`${added ? `${added} new idea${added === 1 ? '' : 's'}` : 'No new ideas. Try other dates, or any opening'}${text ? `. ${escHtml(text)}` : ''}`, text ? 15000 : 6000);
    }, 600);
  }

  // ---- Loading ----
  async function refresh() {
    try {
      data = await localApiFetch(API);
      data.hearts ||= [];
      count();
    } catch (err) {
      if (page().childElementCount) note(escHtml(err.message));
    }
  }

  function count() {
    counts = { count: alive().length || '', followed: data.followed };
    const el = $('dbmFolderTree').querySelector('[data-new-count]');
    if (el) el.textContent = counts.count;
  }

  // For the library's sidebar. Asks only for the numbers, so that starting Talon stays fast.
  const loadCounts = () => localApiFetch(`${API}/run`).then(r => { counts = { count: r.count || '', followed: r.followed }; }).catch(() => {});

  function addToSidebar(side, item, group) {
    item(icon('eye'), 'New to you', IDEAS, counts.count);
    side.lastElementChild.querySelector('.dbm-side-count')?.setAttribute('data-new-count', '');
    const names = Object.entries(counts.followed || {});
    if (dbmActiveSource !== IDEAS && dbmActiveSource !== PLAYERS) return;
    item(icon('person'), 'Players', PLAYERS);
    if (group('Following', 'following', names.length || '')) return;
    for (const [key, name] of names) {
      item(icon('star'), last(name), '', data ? ideasBy(key) || '' : '', () => {
        filter = 'all';
        query = last(name);
        dbmActiveSource = IDEAS;
        loadDatabasesWindow();
      });
      side.lastElementChild.classList.add('n-followed');
    }
    if (!names.length) side.insertAdjacentHTML('beforeend', '<div class="dbm-side-hint">Star a player to follow them</div>');
  }

  // Shows the page if it is the chosen entry of the sidebar, and says so.
  function show(entry) {
    const mine = entry === IDEAS || entry === PLAYERS;
    document.querySelector('#databasesView .dbm-top').classList.toggle('is-new', mine);
    page().hidden = !mine;
    if (!mine) { source = ''; return false; }
    build();
    if (source && source !== entry) { filter = 'all'; if (entry === PLAYERS) query = ''; }
    const first = source !== entry;
    source = entry;
    if (data) draw(); else part('list').innerHTML = '<div class="n-empty"><p>Loading…</p></div>';
    if (first || !data) {
      refresh().then(() => { draw(); poll(); });
      if (entry === IDEAS) loadFiles();
      if (entry === PLAYERS) loadPlayers();
    }
    return true;
  }

  // ---- Events ----
  function wire() {
    const root = page();
    root.addEventListener('click', e => {
      const b = e.target.closest('button, [data-id]');
      if (!b || !root.contains(b) || !data) return;
      const d = b.dataset;
      const g = current();
      if (d.star) follow(d.star);
      else if (d.heart) keep(d.heart);
      else if (d.delete) remove(d.delete);
      else if ('restore' in d) restore();
      else if (d.filter) { filter = d.filter; draw(); }
      else if (d.look) { cfg.newToYouView = d.look; writeJSON(STORAGE_CFG, cfg); draw(); }
      else if ('openRun' in d) openRun(part('pop').hidden);
      else if ('guide' in d) { openRun(false); openPop('guide', part('guide').hidden); }
      else if (d.where) setWhere(Number(d.where));
      else if (d.days) setDays(Number(d.days));
      else if ('filesOpen' in d) openFiles();
      else if ('filesClose' in d) part('files').close();
      else if (d.filesSet) useFiles([...part('files').querySelectorAll('[data-file]:not([hidden])')].map(r => r.dataset.file), d.filesSet === 'auto' ? null : d.filesSet === '1');
      else if (d.hide) hide(Number(d.hide), true);
      else if (d.unhide) hide(Number(d.unhide), false);
      else if (d.addAll) addAll(Number(d.addAll));
      else if ('stop' in d) localApiFetch(`${API}/run`, { method: 'DELETE' }).catch(() => {});
      else if ('library' in d) { $('dbmSidebarExpandBtn').click(); drawMain(); }
      else if (d.ideasOf) { filter = 'all'; query = last(d.ideasOf); dbmActiveSource = IDEAS; loadDatabasesWindow(); }
      else if (d.save) save({ how: d.save });
      else if ('unsave' in d) unsave();
      else if ('changeFile' in d) { changingFile = true; drawSide(); root.querySelector('[data-to]').focus(); }
      else if ('open' in d) openInBoard(g, data.saved[g.id] || g.homes[0]);
      else if (d.step) { step(Number(d.step)); root.querySelector(`[data-step="${d.step}"]`).focus({ preventScroll: true }); }
      else if (d.ply) { ply = Number(d.ply); drawSide(); }
      else if (d.id) pick(d.id);
    });
    part('pop').addEventListener('submit', e => { e.preventDefault(); run(); });
    part('files').addEventListener('click', e => {
      if (e.target === part('files')) return part('files').close();
      const row = e.target.closest('[data-file]');
      if (row) useFiles([row.dataset.file], e.target.matches('input') ? e.target.checked : !row.querySelector('input').checked);
    });
    part('files').addEventListener('input', e => {
      if (!e.target.matches('[data-files-find]')) return;
      const q = e.target.value.trim().toLowerCase();
      for (const row of part('files').querySelectorAll('[data-file]')) row.hidden = !row.dataset.file.toLowerCase().includes(q);
    });
    root.addEventListener('dblclick', e => {
      const row = e.target.closest('[data-id]');
      if (row && !e.target.closest('button')) openInBoard(current(), data.saved[row.dataset.id]);
    });
    root.addEventListener('contextmenu', e => {
      const name = e.target.closest('[data-opening]')?.dataset.opening;
      const row = e.target.closest('[data-id]');
      if (row && row.dataset.id !== chosen) pick(row.dataset.id);
      if (name) return askName(e, name);
      if (!row) return;
      const g = current();
      showContextMenu(e, [
        { label: 'Open this game in a board', action: () => openInBoard(g, data.saved[g.id]) },
        ...(data.saved[g.id] ? [] : [{ label: isSaved(g) ? 'Take out of Saved' : 'Save', action: () => keep(g.id) }]),
        { label: '🗑 Delete', danger: true, action: () => remove(g.id) },
      ]);
    });
    part('search').addEventListener('input', e => {
      query = e.target.value;
      if (source === PLAYERS) loadPlayers();
      draw();
    });
    root.addEventListener('change', e => {
      const s = data.saved[chosen];
      if (e.target.matches('[data-tag]')) save({ how: 'own', path: s.path, tag: e.target.value });
      if (e.target.matches('[data-to]')) {
        const [path, index] = s.how === 'own' ? [e.target.value] : JSON.parse(e.target.value);
        save({ how: s.how, path, index, tag: s.tag });
      }
    });
    part('rename').addEventListener('submit', e => {
      e.preventDefault();
      part('rename').hidden = true;
      rename(part('rename').dataset.name, part('rename').querySelector('input').value);
    });
    document.addEventListener('pointerdown', e => {
      if (!e.target.closest('.n-run, .n-files-box')) openRun(false);
      if (!e.target.closest('.n-guide')) openPop('guide', false);
      if (!e.target.closest('.n-rename')) part('rename').hidden = true;
    });
  }

  // Before the app's own keys, which would move through the hidden list of databases.
  window.addEventListener('keydown', e => {
    if (!onScreen() || !data || document.querySelector('dialog[open]')) return;
    if (e.key === 'Escape') { openRun(false); openPop('guide', false); part('rename').hidden = true; return; }
    if (e.target.closest?.('input, textarea, select, [contenteditable], [role="menu"]')) return;
    const take = () => { e.preventDefault(); e.stopImmediatePropagation(); };
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z' && undo.length) { take(); return restore(); }
    if (e.ctrlKey || e.metaKey || e.altKey || source !== IDEAS) return;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') { take(); step(e.key === 'ArrowLeft' ? -1 : 1); }
    if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
      take();
      const ids = rowIds();
      const next = ids[ids.indexOf(chosen) + (e.key === 'ArrowUp' ? -1 : 1)];
      if (next) pick(next);
    }
    if (e.key === 'Delete' || e.key === 'Backspace') {
      take();
      if (!e.repeat && shown().some(g => g.id === chosen)) remove(chosen);
    }
    if (e.key === 'Enter' && !e.target.closest?.('button')) {
      take();
      const id = e.target.dataset?.id;
      if (id && id !== chosen) pick(id); else if (current()) openInBoard(current(), data.saved[chosen]);
    }
  }, true);

  return { addToSidebar, loadCounts, show };
})();
