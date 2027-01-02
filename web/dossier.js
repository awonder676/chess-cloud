// The dossier of one opponent: a page of its own, in a tab like an opened database.
// The server sends every game once. All numbers are worked out here, so the filters answer at once.
window.TalonDossier = (() => {
  const MERGE = 'talon.dossier.merge.v1'; // Name to the spellings the user added and took out.
  const WATCH = 'talon.prep.watch.v1';
  const TAB = 'dossier:';
  const WHITE_EDGE = 35; // Rating points that having White is worth.
  const ENOUGH = 20; // Games before a difference can be called weak or strong.
  const LIST = 200; // Games shown in the list.
  const STALE = 10 * 60e3;

  const pages = new Map(); // Tab path to what is on the page.
  let page = null;

  const host = () => $('dossier');
  const pct = x => `${Math.round(100 * x)}%`;
  const signed = x => `${x > 0 ? '+' : x < 0 ? '−' : ''}${Math.abs(x)}`;
  const surname = name => name.split(',')[0].trim();
  const esc = escHtml;

  // ---- Numbers ----
  const isFast = g => g.online || g.speed === 'blitz';
  const isLower = g => g.elo && g.rival_elo ? g.elo - g.rival_elo >= 150 : null;
  const predict = (gap, white) => 1 / (1 + 10 ** ((gap - (white ? WHITE_EDGE : -WHITE_EDGE)) / 400));

  function prepare(g) {
    g.moves = g.line ? g.line.split(' ') : [];
    g.score = g.half / 2;
    g.expected = g.elo && g.rival_elo ? predict(g.rival_elo - g.elo, g.white) : null;
  }

  // Score, what the ratings predict, and whether the gap is too large to be chance.
  function sum(games) {
    const s = { n: games.length, won: 0, drawn: 0, lost: 0, rated: 0, got: 0, expected: 0, elo: 0 };
    let squares = 0;
    for (const g of games) {
      if (g.half === 2) s.won++; else if (g.half) s.drawn++; else s.lost++;
      if (g.expected == null) continue;
      s.rated++;
      s.got += g.score;
      s.expected += g.expected;
      s.elo += g.elo;
      squares += (g.score - g.expected) ** 2;
    }
    s.score = s.n ? (s.won + s.drawn / 2) / s.n : 0;
    if (!s.rated) return s;
    s.elo /= s.rated;
    s.expected /= s.rated;
    s.diff = s.got / s.rated - s.expected;
    const spread = Math.max(0, squares / s.rated - s.diff ** 2);
    s.error = Math.sqrt(spread / s.rated);
    s.sure = s.rated >= ENOUGH && Math.abs(s.diff) > 2 * s.error;
    return s;
  }

  // The rating at which these results would be what the ratings predict.
  function performance(games) {
    const rated = games.filter(g => g.expected != null);
    const got = rated.reduce((n, g) => n + g.score, 0);
    if (!rated.length || got === 0 || got === rated.length) return null;
    let [low, high] = [0, 4000];
    while (high - low > 0.5) {
      const mid = (low + high) / 2;
      if (rated.reduce((n, g) => n + predict(g.rival_elo - mid, g.white), 0) < got) low = mid; else high = mid;
    }
    return Math.round(low);
  }

  function verdict(s) {
    if (s.diff == null) return '';
    if (s.sure) return s.diff < 0 ? 'weak' : 'strong';
    return Math.abs(s.diff) >= 0.08 ? 'few games' : '';
  }

  // "1.e4 c5 2.Nf3", or "1...c5" when it starts with Black.
  function numbered(moves, from = 0) {
    return moves.map((m, i) => {
      const ply = from + i;
      if (ply % 2 === 0) return `${ply / 2 + 1}.${m}`;
      return i ? m : `${(ply + 1) / 2}...${m}`;
    }).join(' ');
  }

  function treeOf(games) {
    const root = { games, moves: [], next: new Map() };
    for (const g of games) {
      let node = root;
      for (const m of g.moves) {
        let child = node.next.get(m);
        if (!child) node.next.set(m, child = { games: [], moves: [...node.moves, m], next: new Map() });
        child.games.push(g);
        node = child;
      }
    }
    return root;
  }
  const children = node => [...node.next.values()].sort((a, b) => b.games.length - a.games.length);
  const moveOf = node => numbered(node.moves.slice(-1), node.moves.length - 1);

  // Where the player has to choose early on: the first move, and the reply to each first move.
  function choices(games) {
    const list = [];
    const white = treeOf(games.filter(g => g.white));
    if (white.games.length) list.push({ white: true, text: 'With White', node: white });
    for (const node of children(treeOf(games.filter(g => !g.white)))) {
      list.push({ white: false, text: `Against ${moveOf(node)}`, node });
    }
    return list.filter(c => c.node.games.length >= 15);
  }

  // How far two shares are apart, in standard errors.
  function apart(a, n, b, m) {
    const p = (a + b) / (n + m);
    return p > 0 && p < 1 ? (a / n - b / m) / Math.sqrt(p * (1 - p) * (1 / n + 1 / m)) : 0;
  }

  const GROUPS = [
    { text: 'in fast or online games', fits: isFast, not: 'in slower games' },
    { text: 'in slower games', fits: g => !isFast(g), not: 'in fast or online games' },
    { text: 'against players rated 150+ lower', fits: g => isLower(g) === true, not: 'against the others' },
    { text: 'against similar or higher rated players', fits: g => isLower(g) === false, not: 'against much lower rated ones' },
    { text: 'in fast games against players rated 150+ lower', fits: g => isFast(g) && isLower(g) === true, not: 'in other games' },
  ];

  function tendencies(games) {
    const found = [];
    const newest = Math.max(0, ...games.map(g => g.year));
    let sure = null;
    for (const c of choices(games)) {
      const all = c.node.games;
      const options = children(c.node);
      const count = (list, node) => list.filter(g => g.moves[node.moves.length - 1] === node.moves.at(-1)).length;
      const top = list => options.map(o => [count(list, o), o]).sort((a, b) => b[0] - a[0])[0];
      let best = null;
      for (const group of GROUPS) {
        const inside = all.filter(group.fits);
        const outside = all.filter(g => !group.fits(g));
        if (inside.length < 12 || outside.length < 12) continue;
        // The usual move changes with the group.
        const [a, moveA] = top(inside);
        const [b, moveB] = top(outside);
        const z = apart(a, inside.length, count(outside, moveA), outside.length);
        if (moveA !== moveB && a >= inside.length / 2 && b >= outside.length / 2 && z > 4 && z > (best?.z || 0)) {
          best = {
            z, white: c.white, node: moveA, games: moveA.games.filter(group.fits),
            text: `${c.white ? 'Starts with' : `${c.text}, plays`} <b>${moveOf(moveA)}</b> ${group.text} (${a} of ${inside.length}), but <b>${moveOf(moveB)}</b> ${group.not} (${b} of ${outside.length}).`,
          };
        }
        // A move that is kept for the group.
        for (const o of options) {
          const k = o.games.filter(group.fits).length;
          if (o.games.length < 12 || k / o.games.length < 0.85) continue;
          const zo = apart(k, o.games.length, inside.length - k, all.length - o.games.length);
          if (zo > 4) {
            found.push({
              z: zo, kept: o, white: c.white, node: o, games: o.games,
              text: `${c.white ? 'Plays' : `${c.text}, plays`} <b>${moveOf(o)}</b> ${k === o.games.length ? 'only' : 'almost only'} ${group.text}: ${k} of ${o.games.length} games.`,
            });
          }
        }
      }
      if (best) {
        found.push(best);
        for (let i = found.length - 2; i >= 0; i--) if (found[i].kept && c.node.next.get(found[i].kept.moves.at(-1)) === found[i].kept && found[i].kept === best.node) found.splice(i, 1);
      }
      // What changed in the last year.
      const now = all.filter(g => g.year === newest);
      const past = all.filter(g => g.year && g.year < newest);
      if (now.length >= 15 && past.length >= 15) {
        for (const o of options) {
          const [a, b] = [count(now, o), count(past, o)];
          const z = apart(a, now.length, b, past.length);
          if (Math.abs(z) > 3.5 && Math.abs(a / now.length - b / past.length) >= 0.25) {
            found.push({
              z: Math.abs(z), white: c.white, node: o, games: o.games,
              text: `${c.white ? '' : `${c.text}, `}<b>${moveOf(o)}</b> is ${z > 0 ? 'more' : 'less'} common now: ${pct(a / now.length)} of games in ${newest}, ${pct(b / past.length)} before.`,
            });
          }
        }
      }
      const [n, usual] = top(all);
      const share = n / all.length;
      if (all.length >= ENOUGH && share >= 0.85 && share > (sure?.share || 0)) {
        sure = { share, z: 0, white: c.white, node: usual, games: usual.games, text: `Easiest to predict: ${c.white ? 'starts with' : `${c.text.toLowerCase()}, plays`} <b>${moveOf(usual)}</b> in ${n} of ${all.length} games.` };
      }
    }
    // Each move once, by its clearest difference.
    const seen = new Set();
    const list = found.sort((a, b) => b.z - a.z).filter(f => {
      const key = `${f.white}|${f.node.moves.join(' ')}`;
      return !seen.has(key) && seen.add(key);
    }).slice(0, 7);
    return sure ? [...list, sure] : list;
  }

  // Openings worth a row: enough games, and not just one step of a line that nearly always goes on the same way.
  function openings(games) {
    const rows = [];
    for (const white of [true, false]) {
      const own = games.filter(g => g.white === white);
      const least = Math.max(10, own.length * 0.04);
      const visit = node => {
        const next = children(node).filter(c => c.games.length >= least);
        // Ends with a move of the player, because that is what they chose.
        const theirs = node.moves.length % 2 === (white ? 1 : 0);
        const passed = next.some(c => c.games.length >= 0.75 * node.games.length);
        if (node.moves.length && theirs && !passed) rows.push({ white, node, s: sum(node.games) });
        next.forEach(visit);
      };
      visit(treeOf(own));
    }
    return rows.filter(r => r.s.diff != null).sort((a, b) => a.s.diff - b.s.diff);
  }

  const SPEEDS = [
    ['Over the board, classical', g => !g.online && g.speed === 'classical'],
    ['Over the board, rapid', g => !g.online && g.speed === 'rapid'],
    ['Over the board, blitz', g => !g.online && g.speed === 'blitz'],
    ['Titled Tuesday', g => g.online && /titled tue/i.test(g.event)],
    ['3-0 Thursday', g => g.online && /3-0 thu/i.test(g.event)],
    ['Other online blitz', g => g.online && g.speed === 'blitz' && !/titled tue|3-0 thu/i.test(g.event)],
    ['Online rapid', g => g.online && g.speed === 'rapid'],
    ['Online, speed not known', g => g.online && g.speed === 'classical' && !/titled tue|3-0 thu/i.test(g.event)],
    ['Correspondence', g => g.speed === 'corr'],
  ];
  const RIVALS = [
    ['50+ higher', 50, Infinity], ['Within 50', -50, 50], ['50 to 150 lower', -150, -50],
    ['150 to 300 lower', -300, -150], ['300+ lower', -Infinity, -300],
  ];
  const FILTERS = {
    all: ['All', () => true],
    classical: ['Classical', g => !g.online && g.speed === 'classical'],
    rapid: ['Rapid', g => g.speed === 'rapid'],
    blitz: ['Blitz', g => g.speed === 'blitz'],
    online: ['Online', g => g.online],
  };

  // ---- Page ----
  const VIEWS = [['results', 'Results and openings'], ['play', 'How they play']];
  const sides = { both: 'Both', white: 'Their White', black: 'Their Black' };
  const dot = white => `<i class="d-dot${white ? ' w' : ''}" title="${white ? 'With White' : 'With Black'}"></i>`;
  const icon = name => TalonLibrary.icon(name);

  // Everything that can be clicked to see its games. Kept until the page is drawn again.
  let picks = [];
  const pick = p => picks.push(p) - 1;

  function diffCell(s) {
    if (s.diff == null) return '<td class="d-num" data-v="">—</td>';
    const points = Math.round(100 * s.diff);
    const tone = s.sure ? (s.diff < 0 ? ' d-down' : ' d-up') : '';
    return `<td class="d-num${tone}" data-v="${points}" title="Give or take ${Math.round(200 * s.error)}">${signed(points)}</td>`;
  }

  // Rows of [label, games]. Every row opens its games.
  function table(key, head, rows, { rating = false, drawn = false } = {}) {
    const body = rows.filter(r => r[1].length).map(([label, games, html]) => {
      const s = sum(games);
      const result = rating ? performance(games) : null;
      return `<tr data-pick="${pick({ title: label, games })}" tabindex="0"><td>${html || esc(label)}</td><td class="d-num">${s.n.toLocaleString()}</td>`
        + `<td class="d-num">${pct(s.score)}</td>`
        + (rating
          ? `<td class="d-num">${s.rated ? Math.round(s.elo) : '—'}</td><td class="d-num">${result ?? '—'}</td>${result == null ? '<td class="d-num" data-v="">—</td>' : `<td class="d-num${s.sure ? (s.diff < 0 ? ' d-down' : ' d-up') : ''}" data-v="${result - Math.round(s.elo)}">${signed(result - Math.round(s.elo))}</td>`}`
          : `<td class="d-num">${s.rated ? pct(s.expected) : '—'}</td>${diffCell(s)}`)
        + (drawn ? `<td class="d-num">${pct(s.drawn / s.n)}</td>` : '') + '</tr>';
    });
    if (!body.length) return '<p class="d-none">No games.</p>';
    const th = ['Games', 'Score', ...(rating ? ['Rating', 'Performance', 'Difference'] : ['Expected', 'Difference']), ...(drawn ? ['Drawn'] : [])];
    return `<table class="games-table d-table" data-key="${key}"><thead><tr><th>${head}</th>${th.map(t => `<th class="d-num" style="width:${t.length > 6 ? 92 : 62}px">${t}</th>`).join('')}</tr></thead><tbody>${body.join('')}</tbody></table>`;
  }

  const section = (title, hint, body) => `<section class="d-sec"><h3>${title}${hint ? `<small>${hint}</small>` : ''}</h3>${body}</section>`;

  function treeHtml(node, whole, depth, white) {
    const least = depth ? Math.max(2, whole * 0.02) : 1;
    const list = children(node).filter(c => c.games.length >= least).slice(0, depth ? 6 : 8);
    return list.map(c => {
      const s = sum(c.games);
      const key = `${white}|${c.moves.join(' ')}`;
      const open = page.open.has(key);
      const more = c.next.size && c.games.length > 1;
      const row = `<div class="d-row${page.at === key ? ' on' : ''}" style="--in:${depth}" data-pick="${pick({ node: c, white, key })}" tabindex="0">`
        + `<button type="button" class="d-more" ${more ? `data-open="${esc(key)}" aria-expanded="${open}" aria-label="Next moves"` : 'disabled'}>${more ? (open ? '▾' : '▸') : ''}</button>`
        + `<span class="d-move">${esc(moveOf(c))}</span><span class="d-bar"><i style="width:${Math.max(2, 100 * c.games.length / whole)}%"></i></span>`
        + `<span class="d-n">${c.games.length.toLocaleString()}</span><span class="d-n">${pct(s.score)}</span></div>`;
      return row + (open ? treeHtml(c, whole, depth + 1, white) : '');
    }).join('');
  }

  function repertoire(games, white) {
    const own = games.filter(g => g.white === white);
    const root = treeOf(own);
    const head = `<div class="d-side-head"><h3>${dot(white)}${white ? sides.white : sides.black}<small>${own.length.toLocaleString()} games</small></h3><button type="button" class="outline-btn" data-prep="${white ? 'white' : 'black'}">Prepare on board</button></div>`;
    if (!own.length) return `<section class="d-sec">${head}<p class="d-none">No games.</p></section>`;
    const body = white
      ? treeHtml(root, own.length, 0, white)
      : children(root).filter(n => n.games.length >= own.length * 0.02).slice(0, 5)
        .map(n => `<h4>Against ${esc(moveOf(n))}</h4>${treeHtml(n, own.length, 0, white)}`).join('');
    return `<section class="d-sec">${head}<div class="d-tree">${body}</div></section>`;
  }

  function strengthText(games) {
    const rated = games.filter(g => g.expected != null);
    const [low, rest] = [sum(rated.filter(g => isLower(g))), sum(rated.filter(g => !isLower(g)))];
    if (low.rated < ENOUGH || rest.rated < ENOUGH) return '';
    const z = (rest.diff - low.diff) / Math.hypot(rest.error, low.error);
    if (Math.abs(z) < 2) return 'The strength of the opponent makes no clear difference.';
    return z > 0 ? 'Does better against strong players than against weak ones, compared with the ratings.' : 'Does better against weak players than against strong ones, compared with the ratings.';
  }

  function filesHtml() {
    const f = page.files;
    if (page.filesError) return `<p class="d-none">${esc(page.filesError)}</p>`;
    if (!f) return '<p class="d-none">Comparing with your files…</p>';
    const byId = new Map(page.games.map(g => [g.id, g]));
    const fits = white => page.side === 'both' || (page.side === 'white') === white;
    const moves = f.moves.filter(m => fits(m.white)).slice(0, 12).map(m => {
      const games = m.games.map(id => byId.get(id)).filter(Boolean);
      const line = m.line.split(' ');
      const san = m.mv.replace(/^\d+\.+/, '');
      return `<tr data-pick="${pick({ title: `${m.mv}, not in your files`, games, moves: [...line, san], white: m.white })}" tabindex="0"><td>${dot(m.white)}<b>${esc(m.mv)}</b> <small>${esc(m.opening || '')}</small></td>`
        + `<td title="${esc(numbered(line))}">${esc(numbered(line))}</td><td>${esc(m.yours.join(', '))}</td><td class="d-num">${games.length}</td>`
        + `<td>${m.home ? `<button type="button" class="d-link" data-path="${esc(m.home.path)}" data-index="${m.home.index}" data-name="${esc(m.home.name)}">${esc(m.home.path.split('/').pop().replace(/\.pgn$/i, ''))}</button>` : ''}</td></tr>`;
    });
    const files = f.files.map(x => {
      const games = page.side === 'both' ? x.games : page.side === 'white' ? x.white : x.games - x.white;
      if (!games) return '';
      const c = x.chapters[0];
      return `<tr><td title="${esc(x.path)}">${esc(x.path.split('/').pop().replace(/\.pgn$/i, ''))}</td><td class="d-num">${games}</td><td>${x.chapters.slice(0, 3).map(ch => `<button type="button" class="d-link" data-path="${esc(x.path)}" data-index="${ch.index}" data-name="${esc(ch.name)}">${esc(ch.name)}</button>`).join(', ')}</td><td class="d-num">${c ? Math.round(c.until) : '—'}</td></tr>`;
    }).filter(Boolean);
    return `<p class="d-none">Of their newest ${f.checked} games, ${f.reached} reach a position in your files.</p>`
      + (moves.length ? `<h4>New to you</h4><table class="games-table d-table" data-key="new"><thead><tr><th style="width:190px">Their move</th><th>After</th><th style="width:96px">You have</th><th class="d-num" style="width:58px">Games</th><th style="width:120px">Your file</th></tr></thead><tbody>${moves.join('')}</tbody></table>` : '')
      + (files.length ? `<h4>Files to review</h4><table class="games-table d-table" data-key="files"><thead><tr><th style="width:190px">File</th><th class="d-num" style="width:58px">Games</th><th>Closest games in it</th><th class="d-num" style="width:110px">Left at move</th></tr></thead><tbody>${files.slice(0, 10).join('')}</tbody></table>` : '');
  }

  function spellingsHtml() {
    const list = page.spellings;
    const same = list.filter(s => s.same);
    const others = list.filter(s => !s.same);
    const row = s => `<label><input type="checkbox" value="${s.id}"${s.same ? ' checked' : ''}><span>${esc(s.name)}</span><small>${s.games.toLocaleString()} games${s.max_elo ? `, highest ${s.max_elo}` : ''}, last ${s.last_year || 'unknown'}${s.why ? ` · ${esc(s.why)}` : ''}</small></label>`;
    return `<div class="d-names">${same.map(row).join('')}${others.length ? `<h4>Not counted</h4>${others.map(row).join('')}` : ''}<div><button type="button" class="outline-btn" data-names="save">Use these</button><button type="button" class="outline-btn" data-names="reset">Let Talon choose</button></div></div>`;
  }

  function shownGames() {
    const fits = FILTERS[page.speed][1];
    return page.games.filter(g => (page.side === 'both' || g.white === (page.side === 'white')) && g.year >= page.since && fits(g));
  }

  function draw() {
    const root = host();
    if (!page) return;
    const play = page.view === 'play' && page.spellings?.some(s => s.same);
    root.classList.toggle('is-play', !!play);
    if (play) return TalonPlay.open(page, bar());
    TalonPlay.close();
    const scroll = page.scroll;
    picks = [];
    if (page.error || !page.games) {
      root.innerHTML = bar() + `<div class="d-wait"><p>${page.error ? esc(page.error) : `Loading ${esc(page.name)}…`}</p></div>`;
      return;
    }
    const unsure = !page.spellings.some(s => s.same);
    if (unsure) {
      root.innerHTML = bar() + `<div class="d-wait"><p>${page.spellings.length ? 'Several players could have this name. Tick the right one.' : `No games of ${esc(page.name)} in ${esc(getRefDbLabel())}.`}</p>${page.spellings.length ? spellingsHtml() : ''}</div>`;
      return;
    }
    const games = shownGames();
    const noYears = page.games.filter(g => (page.side === 'both' || g.white === (page.side === 'white')) && FILTERS[page.speed][1](g));
    const years = [...new Set(page.games.map(g => g.year).filter(Boolean))].sort((a, b) => b - a);
    const slow = page.games.filter(g => !g.online && g.speed === 'classical' && g.elo);
    const peak = Math.max(0, ...slow.map(g => g.elo));
    const names = page.spellings.filter(s => s.same).length;
    const s = sum(games);
    const watched = watchlist().includes(page.name);
    const last = page.games[0];
    const both = page.side === 'both';
    const opens = openings(games);
    const habits = tendencies(games);
    const result = [['Both', games], [sides.white, games.filter(g => g.white)], [sides.black, games.filter(g => !g.white)]].slice(...(both ? [0, 3] : page.side === 'white' ? [1, 2] : [2, 3]));
    const main = `
      <div class="d-top">
        <div><h1>${esc(page.name)}<button type="button" class="d-star" data-watch aria-pressed="${watched}" title="${watched ? 'On your watchlist' : 'Add to your watchlist'}">${icon('star')}</button></h1>
        <p>${peak ? `Highest classical rating ${peak}, now ${slow[0].elo}. ` : ''}Last game ${date(last)}. <button type="button" class="d-link" data-names="show" aria-expanded="${!!page.names}">${names === 1 ? '1 spelling' : `${names} spellings merged`}</button></p></div>
        <div class="d-filters">
          <div class="seg-tabs" role="group" aria-label="Colour">${Object.entries(sides).map(([k, t]) => `<button type="button" class="seg-tab${page.side === k ? ' active' : ''}" aria-pressed="${page.side === k}" data-side="${k}">${t}</button>`).join('')}</div>
          <div class="seg-tabs" role="group" aria-label="Speed">${Object.entries(FILTERS).map(([k, [t]]) => `<button type="button" class="seg-tab${page.speed === k ? ' active' : ''}" aria-pressed="${page.speed === k}" data-speed="${k}">${t}</button>`).join('')}</div>
          <label>Since <select data-since><option value="0">the start</option>${years.map(y => `<option value="${y}"${y === page.since ? ' selected' : ''}>${y}</option>`).join('')}</select></label>
        </div>
      </div>
      ${page.names ? spellingsHtml() : ''}
      ${s.n ? '' : '<p class="d-none">No games with these filters.</p>'}
      <section class="d-sec"><div class="d-results">${result.map(([t, list]) => {
    const r = sum(list);
    const part = n => r.n ? 100 * n / r.n : 0;
    return `<div data-pick="${pick({ title: t === 'Both' ? 'All games' : t, games: list })}" tabindex="0"><span>${t}</span><strong>${r.n ? pct(r.score) : '—'}</strong><span class="d-wdl" title="${r.won} won, ${r.drawn} drawn, ${r.lost} lost"><i style="width:${part(r.won)}%"></i><i style="width:${part(r.drawn)}%"></i><i style="width:${part(r.lost)}%"></i></span><small>${r.n.toLocaleString()} games: ${r.won} won, ${r.drawn} drawn, ${r.lost} lost</small></div>`;
  }).join('')}</div></section>
      <div class="${both ? 'd-two' : ''}">${both || page.side === 'white' ? repertoire(games, true) : ''}${both || page.side === 'black' ? repertoire(games, false) : ''}</div>
      ${section('Tendencies', 'only large differences', habits.length ? `<ul class="d-habits">${habits.map(h => `<li data-pick="${pick({ node: h.node, white: h.white, games: h.games })}" tabindex="0">${dot(h.white)}<span>${h.text}</span></li>`).join('')}</ul>` : '<p class="d-none">Nothing stands out in these games.</p>')}
      ${section('Openings against the ratings', 'score compared with what both ratings predict', opens.length ? `<table class="games-table d-table" data-key="openings"><thead><tr><th>Line</th><th class="d-num" style="width:62px">Games</th><th class="d-num" style="width:62px">Score</th><th class="d-num" style="width:92px">Expected</th><th class="d-num" style="width:92px">Difference</th><th style="width:84px">Note</th></tr></thead><tbody>${opens.map(o => `<tr data-pick="${pick({ node: o.node, white: o.white })}" tabindex="0"><td>${dot(o.white)}${esc(numbered(o.node.moves))}</td><td class="d-num">${o.s.n}</td><td class="d-num">${pct(o.s.score)}</td><td class="d-num">${pct(o.s.expected)}</td>${diffCell(o.s)}<td class="${o.s.sure ? (o.s.diff < 0 ? 'd-down' : 'd-up') : ''}">${verdict(o.s)}</td></tr>`).join('')}</tbody></table>` : '<p class="d-none">Too few games.</p>')}
      ${section('Your files and this opponent', '', `<div data-files>${filesHtml()}</div>`)}
      ${section('By opponent rating', strengthText(games), table('rivals', 'Opponent', RIVALS.map(([t, from, to]) => [t, games.filter(g => g.elo && g.rival_elo && g.rival_elo - g.elo >= from && g.rival_elo - g.elo < to)]), { drawn: true }))}
      ${section('By speed', 'online ratings are usually classical ratings, so compare with care', table('speeds', 'Kind of game', SPEEDS.map(([t, fits]) => [t, games.filter(fits)]), { rating: true }))}
      ${section('By year', 'all years, whatever is chosen above', table('years', 'Year', [...years, 0].map(y => [y ? String(y) : 'No date', noYears.filter(g => g.year === y)]), { rating: true }))}`;
    root.innerHTML = `${bar()}<div class="d-wide"><div class="d-main" tabindex="-1">${main}</div><aside class="d-aside"></aside></div>`;
    attachTables(root);
    const box = root.querySelector('.d-main');
    box.scrollTop = scroll || 0;
    box.onscroll = () => { page.scroll = box.scrollTop; };
    // The same selection as before, with the new filters.
    const again = page.at && picks.find(p => p.key === page.at);
    show(again || { title: 'Latest games', games });
  }

  function attachTables(root) {
    for (const t of root.querySelectorAll('table[data-key]')) TalonColumns.attach(t, `dossier.${t.dataset.key}`);
  }

  const date = g => !g?.year ? 'unknown' : [g.day || null, g.month ? ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'][g.month - 1] : null, g.year].filter(Boolean).join(' ');

  function bar() {
    return `<div class="dbm-bar"><div class="d-nav"><button type="button" class="outline-btn" data-home>‹ Home</button><strong>Dossier</strong><div class="seg-tabs" role="group" aria-label="Page">${VIEWS.map(([k, t]) => `<button type="button" class="seg-tab${page.view === k ? ' active' : ''}" aria-pressed="${page.view === k}" data-view="${k}">${t}</button>`).join('')}</div></div><div class="tools"><input type="search" class="home-filter-input" data-find placeholder="Find a player…" aria-label="Find a player" autocomplete="off"></div></div>`;
  }

  function boardHtml(moves, white) {
    const game = new Chess();
    let last = null;
    for (const m of moves) {
      try { last = game.play(m).uci; } catch { break; }
    }
    const pieces = game.piecesMap();
    const marked = last ? [last.slice(0, 2), last.slice(2, 4)] : [];
    let html = '';
    // The opponent is at the top, as on the board when preparing.
    for (let i = 0; i < 64; i++) {
      const [row, file] = white ? [i >> 3, 7 - i % 8] : [7 - (i >> 3), i % 8];
      const sq = FILES[file] + (row + 1);
      html += `<i class="${(row + file) % 2 ? '' : 'dark'}${marked.includes(sq) ? ' mark' : ''}">${pieces[sq] ? glyph(pieces[sq]) : ''}</i>`;
    }
    return `<div class="d-board" role="img" aria-label="Position after ${esc(numbered(moves))}">${html}</div>`;
  }

  // The panel on the right: the games behind what was clicked, and the position if it is a line.
  function show(p) {
    const aside = host().querySelector('.d-aside');
    if (!aside) return;
    const moves = p.moves || p.node?.moves;
    const games = [...(p.games || p.node.games)].sort((a, b) => b.year - a.year || b.month - a.month || b.day - a.day || b.id - a.id);
    const title = p.title || numbered(moves);
    page.plies = moves?.length || 0;
    const s = sum(games);
    aside.innerHTML = `<h2>${p.white == null ? '' : dot(p.white)}${esc(title)}</h2><p>${games.length.toLocaleString()} ${games.length === 1 ? 'game' : 'games'}${games.length ? `, ${pct(s.score)}` : ''}</p>`
      + (moves?.length ? `${boardHtml(moves, p.white)}${p.title ? `<p>${esc(numbered(moves))}</p>` : ''}<button type="button" class="outline-btn" data-prep="${p.white ? 'white' : 'black'}" data-line="${esc(moves.join(' '))}">Prepare from here</button>` : '')
      + `<table class="games-table d-table d-games" data-key="games"><thead><tr><th style="width:76px" data-first="desc">Date</th><th>Opponent</th><th class="d-num" style="width:46px">Elo</th><th style="width:44px">Result</th></tr></thead><tbody>${games.slice(0, LIST).map(g => `<tr data-game="${g.id}" tabindex="0" title="${esc(`${g.event} · ${g.eco} · ${g.length} moves`)}"><td data-v="${g.year * 1e4 + g.month * 100 + g.day}">${g.day && g.month ? `${g.day}.${g.month}.${String(g.year).slice(2)}` : g.year || '?'}</td><td>${dot(g.white)}${esc(g.rival)}</td><td class="d-num">${g.rival_elo || '—'}</td><td>${['lost', 'drew', 'won'][g.half]}</td></tr>`).join('')}</tbody></table>`
      + (games.length > LIST ? `<p>The newest ${LIST} of ${games.length.toLocaleString()} are shown.</p>` : '');
    attachTables(aside);
  }

  // ---- What the page does ----
  const watchlist = () => { const list = readJSON(WATCH); return Array.isArray(list) ? list : []; };
  const mergeOf = name => readJSON(MERGE)[name.toLowerCase()];
  const ask = (path, name, ids) => localApiFetch(`${path}?${new URLSearchParams({ player: name, ...(ids ? { ids: ids.join(',') } : {}) })}`);

  async function load(p) {
    p.loadedAt = Date.now();
    try {
      let data = await ask('/api/dossier', p.name);
      const chosen = mergeOf(p.name);
      let ids = null;
      if (chosen) {
        ids = data.spellings.filter(s => chosen.with.includes(s.name) || (s.same && !chosen.without.includes(s.name))).map(s => s.id);
        data = await ask('/api/dossier', p.name, ids);
      }
      data.games.forEach(prepare);
      if (pages.get(p.path) !== p) return;
      const first = !p.games;
      Object.assign(p, data, { error: null, files: null, filesError: null });
      if (first && data.games.length) {
        // The last years say most about how someone plays now, if there is enough of them.
        const newest = data.games[0].year;
        p.since = data.games.filter(g => g.year >= newest - 2).length >= 60 && data.games.at(-1).year < newest - 2 ? newest - 2 : 0;
      }
      if (page === p) draw();
      if (!data.games.length) return;
      try {
        const files = await ask('/api/dossier/files', p.name, data.spellings.filter(s => s.same).map(s => s.id));
        if (p.games === data.games) p.files = files;
      } catch (err) {
        p.filesError = err.message;
      }
      if (page === p) drawFiles();
    } catch (err) {
      p.error = err.message;
      if (page === p) draw();
    }
  }

  function drawFiles() {
    const box = host().querySelector('[data-files]');
    if (!box) return;
    box.innerHTML = filesHtml();
    attachTables(box);
  }

  function open(name) {
    name = name.trim();
    if (!name) return;
    const path = TAB + name;
    switchMainView('databases', true);
    openOrFocusDbmTab('dossier', path, surname(name));
  }

  // Opens the best known player whose name has this text.
  async function find(text) {
    text = text.trim();
    if (!text) return;
    try {
      const { players } = await localApiFetch(`/api/db/players?${new URLSearchParams({ q: text, limit: '40' })}`);
      const wanted = text.toLowerCase();
      const hit = players.find(p => p.name.toLowerCase() === wanted) || players.find(p => surname(p.name).toLowerCase() === wanted) || players[0];
      if (hit) open(hit.name); else toast(`No player called “${text}” in ${getRefDbLabel()}`);
    } catch (err) {
      toast(err.message);
    }
  }

  // Called by the tab bar.
  function activate(path) {
    page = pages.get(path);
    if (!page) {
      page = { path, name: path.slice(TAB.length), view: 'results', side: 'both', speed: 'all', since: 0, open: new Set(), at: null };
      pages.set(path, page);
      load(page);
    } else if (Date.now() - page.loadedAt > STALE) {
      load(page);
    }
    draw();
  }
  function close(path) {
    if (page?.path === path) { page = null; TalonPlay.close(); host().replaceChildren(); picks = []; }
    pages.delete(path);
  }

  async function prepareFrom(color, line) {
    const players = page.spellings.filter(s => s.same).map(s => ({ id: s.id, name: s.name }));
    const title = `${surname(page.name)} ${color === 'white' ? 'White' : 'Black'}`;
    // A new board, so that the user's own work stays as it is.
    if (line) openGameInTab(`[Event "Prepare"]\n[White "?"]\n[Black "?"]\n[Result "*"]\n\n${line.split(' ').map((m, i) => i % 2 ? m : `${i / 2 + 1}. ${m}`).join(' ')} *`, null, title, line.split(' ').length);
    else createNewBoardTab(title, true);
    await launchPrepareAgainst({ dbKey: 'baza', players, color, flipBoard: true });
  }

  async function openGame(id) {
    const g = page.games.find(x => x.id === id);
    const plies = page.plies;
    try {
      const { pgn } = await localApiFetch(`/api/db/game/${id}`);
      openGameInTab(pgn, null, g.white ? `${surname(page.name)} – ${surname(g.rival)}` : `${surname(g.rival)} – ${surname(page.name)}`, plies);
      switchMainView('board');
    } catch (err) {
      toast(err.message);
    }
  }

  function saveNames(reset) {
    const all = readJSON(MERGE);
    const key = page.name.toLowerCase();
    if (reset) delete all[key];
    else {
      const boxes = [...host().querySelectorAll('.d-names input')];
      const names = on => boxes.filter(b => b.checked === on).map(b => page.spellings.find(s => s.id === Number(b.value)).name);
      if (!names(true).length) return toast('Tick at least one name.');
      all[key] = { with: names(true), without: names(false) };
    }
    writeJSON(MERGE, all);
    page.names = false;
    page.play = null;
    load(page);
  }

  function toggleWatch() {
    const names = watchlist();
    writeJSON(WATCH, names.includes(page.name) ? names.filter(n => n !== page.name) : [...names, page.name]);
    draw();
  }

  async function openChapter({ path, index, name }) {
    try {
      openGameInTab(await fetchSingleMyWorkGamePgn(path, Number(index)), path, name, null, Number(index));
      switchMainView('board');
    } catch (err) {
      toast(err.message);
    }
  }

  function wire() {
    const root = host();
    root.addEventListener('click', e => {
      const el = e.target.closest('button, [data-pick], [data-game]');
      if (!el || !page) return;
      const d = el.dataset;
      if ('home' in d) { closeDatabaseFullView(); switchMainView('databases'); }
      else if (d.view) { page.view = d.view; page.at = null; draw(); }
      else if (page.view === 'play' && host().classList.contains('is-play')) return; // dossier-play.js
      else if (d.side) { page.side = d.side; page.at = null; draw(); }
      else if (d.speed) { page.speed = d.speed; draw(); }
      else if (d.open) { if (!page.open.delete(d.open)) page.open.add(d.open); draw(); }
      else if (d.prep) prepareFrom(d.prep, d.line);
      else if (d.path) openChapter(d);
      else if ('watch' in d) toggleWatch();
      else if (d.names === 'show') { page.names = !page.names; draw(); }
      else if (d.names) saveNames(d.names === 'reset');
      else if (d.game) openGame(Number(d.game));
      else if (d.pick) {
        const p = picks[Number(d.pick)];
        page.at = p.key || null;
        for (const on of root.querySelectorAll('[data-pick].on')) on.classList.remove('on');
        el.classList.add('on');
        show(p);
      }
    });
    root.addEventListener('change', e => {
      if (!e.target.matches('[data-since]')) return;
      page.since = Number(e.target.value);
      draw();
    });
    root.addEventListener('keydown', e => {
      if (e.key !== 'Enter') return;
      if (e.target.matches('[data-find]')) find(e.target.value);
      else if (e.target.matches('[data-pick], [data-game]')) e.target.click();
    });
  }
  wire();

  return { open, find, activate, close, isTab: path => String(path).startsWith(TAB) };
})();

// A short report for the user's own databases, which have no dossier page.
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
  if (key === 'baza') return TalonDossier.open(names[0]);
  const query = new URLSearchParams({fen: Chess.START_FEN, color:'both', limit:'500', players:names.join('|'), path:key});
  this.disabled = true;
  try {
    const data = await bridgeFetch('/api/mywork/prepare?' + query);
    if (key !== ($('prepDbSelect').value || prepState.dbKey) ||
        JSON.stringify(names) !== JSON.stringify(prepState.players.map(p => p.name))) return;
    const games = data.games.map(g => ({...g, _myworkPath:key, _myworkGameIndex:g.id}));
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
