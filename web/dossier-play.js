// How the opponent plays: the second view of a dossier, from tournament games with clocks and
// evaluations. The server gets the games and has Stockfish look at them. This file works out what
// they say, so the filters answer at once. dossier.js owns the tabs and the page around it.
window.TalonPlay = (() => {
const root = document.getElementById('dossier');
const find = s => root.querySelector(s);
const esc = escHtml;
const KINDS = {
  Sharp: ['Sharp, well played', 'Many only-moves, few mistakes'],
  Messy: ['Messy', 'Dangerous, and both sides go wrong'],
  Sloppy: ['Sloppy', 'Easy positions, but mistakes anyway'],
  Grind: ['Grind', 'Calm, with one side pressing a small edge'],
  Dry: ['Dry', 'Level and low risk throughout'],
};
const SPEEDS = { all: 'All', classical: 'Classical', rapid: 'Rapid', blitz: 'Blitz' };
// Name, what is counted, whether a higher number is better.
const SKILLS = {
  only: ['Tactics', 'Finds the only good move', true],
  calm: ['Calm positions', 'Slips per 100 moves', false],
  sharp: ['Sharp positions', 'Mistakes per 100 moves', false],
  end: ['Queenless positions', 'Mistakes per 100 moves', false],
  worse: ['Defending', 'Mistakes per 100 moves when worse', false],
  win: ['Winning won games', 'Winning positions that were won', true],
  low: ['Time trouble', 'Mistakes per 100 moves, low on time', false],
};
const SURE = 1.96, HINT = 1.5;
const NEAR = 150;
const fresh = () => ({ speed: '', you: 'both', foes: 'any', on: '', game: null, ply: 0 });
let GAMES = [], picks = {}, P = '', page = null, state = null;

const sum = (list, f) => list.reduce((a, x) => a + f(x), 0);
const score = list => list.length ? sum(list, g => g.h) / 2 / list.length : 0;
const pct = x => `${Math.round(100 * x)}%`;
const wdl = list => [2, 1, 0].map(h => list.filter(g => g.h === h).length);
const expected = list => { const r = list.filter(g => g.e && g.re); return r.length ? sum(r, g => 1 / (1 + 10 ** ((g.re - g.e) / 400))) / r.length : 0; };
const wdlBar = list => { const w = wdl(list), n = list.length || 1; return `<span class="d-wdl" title="${w[0]} won, ${w[1]} drawn, ${w[2]} lost">${w.map(x => `<i style="width:${100 * x / n}%"></i>`).join('')}</span>`; };
const mmss = s => s == null ? '–' : s >= 3600 ? `${Math.floor(s / 3600)}:${String(Math.floor(s % 3600 / 60)).padStart(2, '0')}:${String(Math.floor(s % 60)).padStart(2, '0')}` : `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}`;
const median = a => { const s = [...a].sort((x, y) => x - y), m = s.length >> 1; return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2; };
const win = c => 100 / (1 + Math.exp(-.007545 * c));
const when = d => new Date(`${d}T12:00`).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });
// The year only where it is not the newest one.
const day = d => d.slice(0, 4) === GAMES[0].d.slice(0, 4) ? when(d).replace(/ \d{4}$/, '') : when(d);

function zRates(a, n, b, m) {
  if (!n || !m) return 0;
  const p = (a + b) / (n + m);
  return p <= 0 || p >= 1 ? 0 : (a / n - b / m) / Math.sqrt(p * (1 - p) * (1 / n + 1 / m));
}
function skill(list, key) {
  const t = [0, 1, 2, 3].map(i => sum(list, g => g.S[key][i]));
  const z = zRates(...t) * (SKILLS[key][2] ? 1 : -1);
  return { t, z, few: Math.min(t[1], t[3]) < (key === 'win' ? 8 : 100), them: t[0] / t[1], rivals: t[2] / t[3] };
}
// The first moves. The reply matters when the player has Black.
const first = g => g.n.split(' ', 2);
const lineOf = g => { const [a, b] = first(g); return g.w ? `1.${a}` : `1.${a} ${b}`; };
const inFilter = (g, colour = true) => (state.foes === 'any' || (g.e && g.re && Math.abs(g.re - g.e) <= NEAR)) && (state.speed === 'all' || g.s === state.speed) && (!colour || state.you === 'both' || !!g.w === (state.you === 'black'));
const sureness = z => Math.abs(z) >= SURE ? 'Clear' : Math.abs(z) >= HINT ? 'Likely' : 'A hint';

// ---- From one game to its numbers ----
const LOW = { classical: 300, rapid: 60, blitz: 20 }; // Seconds that count as time pressure.
const MISTAKE = 10, SLIP = 5; // Winning chances that a move costs.
const near = (w, i) => median(w.slice(Math.max(0, i - 2), i + 3));
const plain = c => win(Math.max(-1500, Math.min(1500, c)));

function speedOf(g) {
  const start = Math.max(0, ...g.clocks.slice(1, 4).filter(c => c != null));
  if (start) return start >= 2400 ? 'classical' : start >= 550 ? 'rapid' : 'blitz';
  return /blitz/i.test(g.url + g.event) ? 'blitz' : /rapid/i.test(g.url + g.event) ? 'rapid' : 'classical';
}

// Moves that were open to choice, with how much was at stake and what the move cost.
function rowsOf(raw, w, moves) {
  const rows = [], checked = raw.best.length > 0;
  for (let i = 12; i < w.length - 1; i++) {
    const best = raw.best[i];
    if ((checked && !best) || Math.abs(raw.evals[i]) >= 400) continue;
    const side = i % 2 ? -1 : 1, mark = raw.marks[i];
    let clk = null;
    for (let j = i - 1; j > 0 && clk == null; j -= 2) clk = raw.clocks[j];
    const r = { i, me: side > 0 === raw.white, loss: Math.max(0, (w[i] - w[i + 1]) * side), clk, before: side > 0 ? w[i] : 100 - w[i], queens: mark >> 2, check: !!(mark & 2), gap: null };
    if (best) {
      const q = best[0].map(c => side > 0 ? plain(c) : 100 - plain(c));
      r.back = !!(mark & 1) && best[1].slice(2, 4) === moves[i - 1].slice(2, 4);
      r.gap = q[0] - (q[1] + q[2]) / 2;
      r.only = q[0] - q[1] >= 10 && !r.back;
      r.better = best[2];
    }
    rows.push(r);
  }
  return rows;
}

function kindOf(w, mid, rows) {
  const risky = rows.filter(r => !r.back && !r.check);
  const danger = risky.length ? sum(risky, r => r.gap) / risky.length : 0;
  let swing = 0;
  for (let i = 12; i < w.length - 1; i++) swing += Math.abs(w[i + 1] - w[i]);
  swing /= Math.max(1, (w.length - 13) / 2);
  let longest = 0;
  for (const s of [1, -1]) {
    for (let i = 20, n = 0; i < w.length; i++) {
      const x = s > 0 ? mid[i] : 100 - mid[i];
      n = x >= 54 && x <= 82 ? n + 1 : 0;
      longest = Math.max(longest, n);
    }
  }
  if (danger < 5 && longest >= 16 && swing < 5.5) return 'Grind';
  return swing >= 4 ? (danger >= 5 ? 'Messy' : 'Sloppy') : danger >= 5 ? 'Sharp' : 'Dry';
}

// Each: [the player's count, out of, the opponent's count, out of].
function skillsOf(g, rows, w, low) {
  const count = (fits, hit) => [true, false].flatMap(me => { const l = rows.filter(r => r.me === me && fits(r)); return [l.filter(hit).length, l.length]; });
  const bad = r => r.loss >= MISTAKE, own = w.slice(16).map(x => g.w ? x : 100 - x), high = Math.max(...own), least = Math.min(...own);
  return {
    only: count(r => r.only, r => r.loss < SLIP),
    calm: count(r => r.gap != null && r.gap < 4 && !r.back, r => r.loss >= SLIP),
    sharp: count(r => r.gap >= 8 && !r.back, bad),
    end: count(r => !r.queens, bad),
    worse: count(r => r.before < 40, bad),
    low: count(r => r.clk != null && r.clk < low, bad),
    win: [+(high >= 85 && g.h === 2), +(high >= 85), +(least <= 15 && !g.h), +(least <= 15)],
  };
}

// ---- What usually happens, from a sample of Lichess broadcasts ----
// Thousandths of a winning chance per half-move, from the player's side. The first table is by
// speed, clocks, colour, rating gap, winning chances and part of the game. The second corrects it
// by speed, clocks, colour, the player's rating, rating gap and winning chances.
let usual = null;
const SPEED_NO = { classical: 0, rapid: 1, blitz: 2 };
async function loadUsual() {
  if (usual) return;
  const res = await fetch('/expected.bin');
  if (res.ok) usual = new DataView(await res.arrayBuffer());
}
function usualGain(speed, clocks, white, elo, rival, x, part) {
  const level = [2200, 2400, 2500, 2600, 2700].filter(r => elo >= r).length, gap = Math.max(0, Math.min(12, Math.floor((elo - rival + 650) / 100)));
  // A level position, exactly 50, counts with the chances just below it, as when the table was made.
  const chances = Math.max(0, Math.min(11, Math.ceil(x * 12 / 100 - 1e-9) - 1)), at = (SPEED_NO[speed] * 4 + clocks) * 2 + white;
  const first = ((at * 13 + gap) * 12 + chances) * 4 + part, second = 14976 + ((at * 6 + level) * 13 + gap) * 12 + chances;
  return (usual.getInt16(2 * first, true) + usual.getInt16(2 * second, true)) / 1000;
}

// Clocks: [mistakes, moves, the opponent's mistakes, moves, winning chances gained], for nobody
// low on time, the opponent, the player, and both. `v` is what usually happens there, and G has
// the gains beyond that by part of the game and by position.
function clocksOf(g, rows, w, low) {
  const c = g.c, n = w.length, T = { q: [0, 1, 2, 3].map(() => [0, 0, 0, 0, 0]), f: 0 }, byPly = new Map(rows.map(r => [r.i, r]));
  const own = x => g.w ? x : 100 - x, G = Array(7).fill(null), v = [0, 0, 0, 0];
  const firstLow = me => { for (let i = 1; i < n; i++) if (c[i] != null && (i % 2 === 1) === (!!g.w === me) && c[i] < low) return (i + 1) >> 1; return 0; };
  T.ok = c.filter(x => x != null).length > .8 * n;
  const expect = usual && T.ok && g.e && g.re;
  for (let i = 2; i < n; i++) {
    const a = c[i - 1], b = c[i];
    if (a == null || b == null) continue;
    const mover = (i % 2 === 0) === !!g.w, [mine, theirs] = mover ? [a, b] : [b, a], cell = (mine < low ? 2 : 0) + (theirs < low ? 1 : 0), r = byPly.get(i);
    if (cell && !T.f) T.f = cell;
    if (r) { T.q[cell][mover ? 0 : 2] += +(r.loss >= MISTAKE); T.q[cell][mover ? 1 : 3]++; }
    if (i < 12 || i + 1 >= n) continue;
    const x = own(w[i]), gain = own(w[i + 1]) - x;
    T.q[cell][4] += gain;
    if (!expect) continue;
    const move = (i >> 1) + 1, part = move <= 15 ? 0 : move <= 25 ? 1 : move <= 40 ? 2 : 3, state = y => y >= 60 ? 4 : y < 40 ? 6 : 5, e = usualGain(g.s, cell, g.w, g.e, g.re, x, part);
    v[cell] += e;
    for (const k of [part, state(x)]) (G[k] ||= [0, 0, 0, 0, 0])[0] += gain - e;
    // When better, level or worse: each side in its own such positions.
    if (Math.abs(g.v[i]) < 400) for (const k of [part, state(mover ? x : 100 - x)]) { const y = G[k] ||= [0, 0, 0, 0, 0], o = mover ? 1 : 3; y[o] += +((mover ? -gain : gain) >= MISTAKE); y[o + 1]++; }
  }
  return Object.assign(T, { a: firstLow(true), b: firstLow(false) }, expect ? { v, G } : {});
}

// ---- Leaving book: the first long think ----
const THINK = { classical: 300, rapid: 45, blitz: 9 }, QUICK = { classical: 180, rapid: 27, blitz: 7 };
function leftBook(g) {
  const c = g.c, jumps = [];
  for (let i = 3; i < Math.min(c.length, 60); i++) if (c[i] != null && c[i - 2] != null) { const d = Math.round(c[i] - c[i - 2]); if (d > 0 && d <= 35) jumps.push(d); }
  jumps.sort((a, b) => a - b);
  const typical = jumps[Math.floor(.9 * (jumps.length - 1))] ?? 0;
  const bonus = [0, 2, 3, 5, 10, 15, 30].reduce((a, b) => Math.abs(b - typical) < Math.abs(a - typical) ? b : a);
  const spent = c.map((x, i) => i < 3 || x == null || c[i - 2] == null ? null : Math.max(0, c[i - 2] - x + bonus));
  const long = THINK[g.s], out = {};
  for (const side of [1, 0]) {
    const own = [];
    for (let i = 3; i < Math.min(c.length, 61); i++) if (i % 2 === side && spent[i] != null) own.push(i);
    out[side] = 0;
    for (let j = 0; j < own.length; j++) {
      const time = spent[own[j]], three = own.slice(j - 2, j + 1);
      if (time >= long) {
        // A long think and then fast moves again: remembering, not working it out.
        if (sum(own.slice(j + 1, j + 4), i => spent[i]) >= QUICK[g.s] || own.length - j < 4) { out[side] = own[j]; break; }
      } else if (j >= 2 && sum(three, i => spent[i]) >= 1.5 * long) { out[side] = three.find(i => spent[i] >= long / 3); break; }
    }
  }
  return { spent, out };
}

function bookOf(g, w, earlier) {
  if (!g.T.ok) return null;
  const { spent, out } = leftBook(g), n = w.length, a = out[g.w], b = out[1 - g.w], A = a || 61, B = b || 61;
  if (Math.min(A, B) >= Math.min(n, 61)) return null;
  const e = Math.min(A, B), far = Math.min(Math.max(A, B), n), side = 1 - e % 2, sign = side ? 1 : -1; // `side` is still in book.
  const before = p => earlier[p] ?? earlier.at(-1), r = { e, t: Math.round(spent[e]), a, b };
  if (earlier) { r.n = before(e - 1); r.m = before(e - 2); }
  let slip = 0;
  for (let i = 8; i < far; i++) if (i % 2 === side) slip = Math.max(slip, (w[i - 1] - w[i]) * sign);
  const end = Math.min(far - 1, e + 16, n - 1), wrong = (w[end] - w[e - 1]) * sign <= -6 || slip >= 8;
  if (far - e >= 6) r.k = (wrong ? 'wrong' : 'more') + (B < A ? 'P' : 'O');
  else if (!earlier) r.k = 'unknown';
  else {
    const rare = earlier.findIndex(x => x < 5);
    r.k = rare >= 0 && e >= rare + 6 && Math.abs(w[e - 1] - 50) <= 12 ? 'prepared' : r.n >= 50 ? 'neither' : 'fresh';
  }
  return r;
}

function derive(raw) {
  const g = { r: raw.rival, re: raw.rival_elo, e: raw.elo, d: raw.date, s: speedOf(raw), ev: raw.event, u: raw.url, w: +raw.white, h: raw.half, o: raw.opening || 'Opening not named', m: raw.uci, n: raw.san, v: raw.evals.map(x => Math.max(-1500, Math.min(1500, x))), c: raw.clocks };
  const w = g.v.map(win), mid = w.map((_, i) => near(w, i)), rows = rowsOf(raw, w, raw.uci.split(' ')), low = LOW[g.s];
  g.k = raw.best.length ? kindOf(w, mid, rows) : null;
  g.S = skillsOf(g, rows, mid, low);
  g.mk = rows.filter(r => r.loss >= MISTAKE).map(r => [r.i + 1, Math.round(r.loss), r.me, r.better || '']);
  const at15 = g.w ? [g.c[29], g.c[30]] : [g.c[30], g.c[29]];
  g.c15 = w.length > 31 && at15[0] && at15[1] ? at15 : null;
  g.T = clocksOf(g, rows, w, low);
  g.G = g.T.G;
  g.B = bookOf(g, w, raw.earlier);
  return g;
}

// ---- The game plan, from fixed rules. A line needs a gap of some size, and the surest come first. ----
function plan(list, wide) {
  const out = [];
  const add = (z, title, why, games) => out.push({ z: Math.abs(z), title, why, games });
  const speed = state.speed === 'all' ? '' : ` ${state.speed}`;
  const clock = list.filter(g => g.c15);
  if (clock.length >= 10) {
    const lead = clock.map(g => (g.c15[0] - g.c15[1]) / 60), mean = sum(lead, x => x) / lead.length;
    const sd = Math.sqrt(sum(lead, x => (x - mean) ** 2) / (lead.length - 1)), z = mean / (sd / Math.sqrt(lead.length));
    if (z < -1.3 && mean < -.3) add(z, 'Keep the position complicated out of the opening', `By move 15, ${P} has ${Math.abs(mean).toFixed(mean > -3 ? 1 : 0)} minutes less than the opponent on average.`, clock.sort((a, b) => a.c15[0] - a.c15[1] - b.c15[0] + b.c15[1]).slice(0, 20));
  }
  const s = Object.fromEntries(Object.keys(SKILLS).map(k => [k, skill(wide, k)]));
  const per = x => (100 * x).toFixed(1);
  const marked = (f) => wide.filter(g => g.mk.some(m => m[2] && f(g, m)));
  const said = {
    win: ['If you get a worse position, keep playing', k => `${P} won ${k.t[0]} of ${k.t[1]}${speed} games that were winning. Opponents won ${k.t[2]} of ${k.t[3]}.`, () => wide.filter(g => g.S.win[1] && !g.S.win[0])],
    low: ['Make the clock matter', k => `Low on time, ${P} makes ${per(k.them)} mistakes per 100 moves. Opponents make ${per(k.rivals)}.`, () => wide.filter(g => g.S.low[0]).sort((a, b) => b.S.low[0] - a.S.low[0])],
    end: ['Trade queens when it is safe', k => `Without queens, ${P} makes ${per(k.them)} mistakes per 100 moves. Opponents make ${per(k.rivals)}.`, () => wide.filter(g => g.S.end[0]).sort((a, b) => b.S.end[0] - a.S.end[0])],
    sharp: ['Steer for sharp positions', k => `In sharp positions, ${P} makes ${per(k.them)} mistakes per 100 moves. Opponents make ${per(k.rivals)}.`, () => wide.filter(g => g.S.sharp[0])],
    only: ['Set problems with one good answer', k => `${P} finds the only good move ${pct(k.them)} of the time. Opponents find it ${pct(k.rivals)}.`, () => wide.filter(g => g.S.only[1] > g.S.only[0])],
    worse: ['Press small advantages', k => `When worse, ${P} makes ${per(k.them)} mistakes per 100 moves. Opponents make ${per(k.rivals)}.`, () => wide.filter(g => g.S.worse[0])],
  };
  for (const [k, [title, why, games]] of Object.entries(said)) if (!s[k].few && s[k].z < -1.2) add(s[k].z, title, why(s[k]), games());
  const messy = wide.filter(g => g.k === 'Messy'), rest = wide.filter(g => g.k !== 'Messy');
  if (messy.length >= 10 && rest.length >= 10) {
    const v = l => { const m = score(l); return sum(l, g => (g.h / 2 - m) ** 2) / (l.length - 1) / l.length; };
    const d = score(messy) - score(rest), z = d / Math.sqrt(v(messy) + v(rest));
    if (z < -1) add(z, 'Make it messy, not just sharp', `${P} scores ${pct(score(messy))} in messy games and ${pct(score(rest))} in the others.`, messy);
  }
  if (state.you === 'white') {
    const by = Object.groupBy ? Object.groupBy(list, g => first(g)[0]) : list.reduce((a, g) => ((a[first(g)[0]] ||= []).push(g), a), {});
    for (const [move, l] of Object.entries(by)) {
      const others = list.filter(g => !l.includes(g));
      if (l.length < 8 || others.length < 8) continue;
      const v = x => { const m = score(x); return Math.max(.02, sum(x, g => (g.h / 2 - m) ** 2) / (x.length - 1)) / x.length; };
      const z = (score(l) - score(others)) / Math.sqrt(v(l) + v(others));
      if (z < -1) add(z, `Open with 1.${move}`, `${P} scores ${pct(score(l))} against it, from ${l.length} games, and ${pct(score(others))} against everything else.`, l);
    }
  }
  const sure = out.sort((a, b) => b.z - a.z).slice(0, 3);
  // What usually happens. This is a description, so it needs no comparison.
  const most = (l, f) => { const c = {}; for (const g of l) (c[f(g)] ||= []).push(g); return Object.entries(c).sort((a, b) => b[1].length - a[1].length); };
  if (state.you === 'white') {
    const top = most(list, g => first(g)[0]).slice(0, 2).filter(x => x[1].length >= 5).map(([m, l]) => { const [reply, x] = most(l, g => first(g)[1])[0]; return { line: `1.${m} ${reply}`, x, n: l.length }; });
    if (top.length) sure.push({ title: `Prepare for ${top.map(t => t.line).join(' and ')}`, why: `${P} chose ${top.map(t => `${t.line.split(' ')[1]} in ${t.x.length} of ${t.n} games`).join(', and ')}.`, games: top.flatMap(t => t.x), label: 'Habit' });
  } else if (state.you === 'black') {
    const top = most(list, g => first(g)[0]).slice(0, 3);
    if (list.length >= 5) sure.push({ title: `Prepare for ${top.map(t => `1.${t[0]}`).join(', ').replace(/, ([^,]*)$/, ' and $1')}`, why: `${P} played them in ${top.map(t => t[1].length).join(', ').replace(/, ([^,]*)$/, ' and $1')} of ${list.length} games.`, games: top.flatMap(t => t[1]), label: 'Habit' });
  }
  const draws = list.filter(g => g.h === 1);
  if (draws.length >= .5 * list.length && list.length >= 10) sure.push({ title: 'Be ready for a long, level game', why: `${draws.length} of ${list.length} games were drawn.`, games: draws, label: 'Habit' });
  return sure;
}

// ---- Where the winning chances come from, by part of the game and by position ----
const PARTS = [['Moves 7 to 15', 'Opening'], ['Moves 16 to 25', 'Early middlegame'], ['Moves 26 to 40', 'Up to the time control'], ['Move 41 on', 'Long games'], ['When better', '60 or more winning chances'], ['When level', 'Between 40 and 60'], ['When worse', 'Under 40']];
function gains(list) {
  const l = list.filter(g => g.G);
  if (l.length < 10) return '';
  const per = (x, i, k) => { const n = sum(x, g => g.G[i][k + 1]); return n < 50 ? '–' : (100 * sum(x, g => g.G[i][k]) / n).toFixed(1); };
  const rows = PARTS.map(([t, hint], i) => {
    const x = l.filter(g => g.G[i]), id = `part${i}`;
    if (x.length < 10) return '';
    const [m, z] = meanZ(x.map(g => g.G[i][0])), size = Math.min(48, Math.abs(z) * 15), cls = Math.abs(z) < HINT ? '' : z > 0 ? ' good' : ' bad';
    return `<button type="button" class="row${on(id)}" ${pick(id, t, [...x].sort((a, b) => b.G[i][0] - a.G[i][0]), `${P}'s biggest gains come first.`)}><span><b>${t}</b><small>${hint}, ${x.length} games</small></span><span class="num">${per(x, i, 1)}</span><span class="num">${per(x, i, 3)}</span><span class="num">${m < 0 ? '−' : '+'}${Math.abs(m).toFixed(1)}</span><span class="diff" title="${Math.abs(z) < HINT ? 'Could be luck' : z > 0 ? 'Gains more than expected' : 'Gains less than expected'}"><i class="${z > 0 ? 'r' : 'l'}${cls}" style="width:${size}%"></i></span></button>`;
  }).join('');
  return `<section class="d-sec skills usual gains"><h3>Where ${P} gains</h3><p class="why">The first two numbers are mistakes per 100 moves, ${P}'s and the opponents' in the same games. When better, level or worse compares each side in its own such positions. <b>Gain</b> is the winning chances ${P} takes from the opponents per game, beyond what the rating gap and the clocks explain. Bars show the gain, and grey bars could be luck.</p><div class="row head"><span></span><span class="num">${P}</span><span class="num">Opponents</span><span class="num">Gain</span><span class="ends"><span>Worse</span><span>Better</span></span></div>${rows}</section>`;
}

// ---- Time pressure ----
const LIMIT = { classical: '5 minutes', rapid: '1 minute', blitz: '20 seconds' };
const tone = z => Math.abs(z) < HINT ? '' : z > 0 ? 'good' : 'bad';
function meanZ(x) {
  const m = sum(x, v => v) / x.length, sd = Math.sqrt(sum(x, v => (v - m) ** 2) / Math.max(1, x.length - 1));
  return [m, sd ? m / (sd / Math.sqrt(x.length)) : 0];
}
function pressure(list) {
  const timed = list.filter(g => g.T.ok);
  if (timed.length < 5) return '<section class="d-sec"><h3>Time pressure</h3><p class="d-none">Too few of these games have clock times.</p></section>';
  const often = Object.keys(LIMIT).map(s => {
    const l = GAMES.filter(g => g.s === s && g.T.ok && inFilter({ ...g, s: state.speed }));
    if (!l.length) return '';
    const a = l.filter(g => g.T.a), b = l.filter(g => g.T.b), moves = a.map(g => g.T.a), id = `low-${s}`;
    return `<button type="button" class="row${on(id)}" ${pick(id, `${SPEEDS[s]}, ${P} low on time`, a, `Under ${LIMIT[s]}.`)}><span><b>${SPEEDS[s]}</b><small>Under ${LIMIT[s]}${moves.length > 4 ? `, usually from move ${Math.round(median(moves))}` : ''}</small></span><span class="num">${pct(a.length / l.length)}</span><span class="num">${pct(b.length / l.length)}</span><span class="two"><i style="width:${100 * a.length / l.length}%"></i><i style="width:${100 * b.length / l.length}%"></i></span></button>`;
  }).join('');
  const who = [[2, `${P} first`], [1, 'Opponent first'], [0, 'Nobody']].map(([f, t]) => { const l = timed.filter(g => (g.T.f === 3 ? 2 : g.T.f) === f), w = wdl(l), id = `first${f}`; return `<button type="button" class="${on(id)}" ${pick(id, f ? `${t} in time pressure` : 'No time pressure', l)}><span>${t}</span><strong>${l.length ? pct(score(l)) : '–'}</strong>${wdlBar(l)}<small>${l.length} games: ${w[0]} won, ${w[1]} drawn, ${w[2]} lost.${l.length ? ` Ratings predict ${pct(expected(l))}` : ''}</small></button>`; }).join('');
  const sign = (x, d = 1) => `${x < 0 ? '−' : '+'}${Math.abs(x).toFixed(d)}`;
  const cell = c => {
    const l = timed.filter(g => g.T.v && g.T.q[c][1] + g.T.q[c][3] > 0), t = [0, 1].map(k => sum(l, g => g.T.q[c][k])), id = `cell${c}`, over = g => g.T.q[c][4] - g.T.v[c];
    if (l.length < 5) return `<button type="button" class="${on(id)}" ${pick(id, CELLS[c], l)}><small>${l.length ? `Only ${l.length} games` : 'No games'}</small></button>`;
    const [m, z] = meanZ(l.map(over)), got = sum(l, g => g.T.q[c][4]) / l.length, per = x => (100 * x / (t[1] || 1)).toFixed(1), n = sum(l, g => g.T.q[c][3]);
    return `<button type="button" class="${on(id)}" ${pick(id, CELLS[c], [...l].sort((a, b) => over(a) - over(b)), `${P}'s worst stretches for the ratings come first.`)}><strong class="${tone(z)}">${sign(m)} <em>vs expected</em></strong><span>Winning chances ${sign(got)}, expected ${sign(got - m)}</span><span>Mistakes per 100 moves ${per(t[0])}, opponents ${n ? (100 * sum(l, g => g.T.q[c][2]) / n).toFixed(1) : '–'}</span><small>Happened in ${l.length} games</small></button>`;
  };
  return `<section class="d-sec press"><h3>Time pressure</h3><p class="why">The first number is how many of these games ${P} got low on time in. The second, <b>Opponents</b>, is how many the other player did.</p>
    <div class="row head"><span>Share of games</span><span class="num key">${P}</span><span class="num key">Opponents</span><span></span></div>${often}
    <h4>Score by who got into time pressure first</h4><div class="d-results">${who}</div>
    <h4>What happens on the board</h4><p class="why">Winning chances run from 0 to 100, and 50 is equal. The big number is how much more (+) or less (−) ${P} gains in an average game than players usually do with the same rating, rating gap, position and clocks. So 0 is exactly what was expected. Green or red is unlikely to be luck. One game can count in several boxes.</p>
    <div class="grid2"><span></span><span>Opponent has time</span><span>Opponent is low</span><span>${P} has time</span>${cell(0)}${cell(1)}<span>${P} is low</span>${cell(2)}${cell(3)}</div>
    ${state.speed === 'all' ? '' : `<h4>Clock against the opponent <small>minutes ahead or behind in a typical game</small></h4>${clockChart(timed)}`}</section>`;
}
const CELLS = ['Both have time', 'Only the opponent is low', 'Only this player is low', 'Both are low'];
let curve = [];
function clockChart(list) {
  curve = [];
  for (let m = 5; m <= 60; m++) {
    const at = (g, own) => g.c[2 * m - (own === !!g.w ? 1 : 0)], l = list.filter(g => at(g, true) != null && at(g, false) != null);
    if (l.length < Math.max(5, list.length * .3)) break;
    curve.push([m, median(l.map(g => at(g, true) - at(g, false))) / 60, l.length, median(l.map(g => at(g, true))), median(l.map(g => at(g, false)))]);
  }
  if (curve.length < 5) return '<p class="d-none">Too few games.</p>';
  const most = Math.max(...curve.map(c => Math.abs(c[1]))), step = [.1, .25, .5, 1, 2, 5, 10, 20].find(s => most / s <= 2) || 30, max = Math.max(step, Math.ceil(most / step) * step);
  const last = curve.at(-1)[0], x = m => 100 * (m - 5) / (last - 5), y = v => 50 - 50 * v / max;
  const line = curve.map(c => `${x(c[0]).toFixed(2)} ${y(c[1]).toFixed(2)}`).join('L');
  const ticks = [-1, -.5, 0, .5, 1].map(t => t * max), name = t => t ? `${t > 0 ? '+' : '−'}${+Math.abs(t).toFixed(2)}` : '0';
  return `<div class="chart" data-chart><div class="plot">${ticks.map(t => `<span class="tick" style="top:${y(t)}%">${name(t)}</span>`).join('')}<svg viewBox="0 0 100 100" preserveAspectRatio="none" role="img" aria-label="Median time lead by move"><g>${ticks.map(t => `<line class="${t ? 'g' : 'z'}" x1="0" x2="100" y1="${y(t)}" y2="${y(t)}"/>`).join('')}</g><path class="area" d="M0 50L${line}L100 50z"/><path class="a" d="M${line}"/><line class="at" x1="-9" x2="-9" y1="0" y2="100"/></svg><span class="end" style="top:12%">${P} has more</span><span class="end" style="top:88%">${P} has less</span></div><div class="xs">${curve.filter(c => c[0] % 10 === 0 || c[0] === 5).map(c => `<span style="left:${x(c[0])}%">${c[0] === 5 ? 'Move 5' : c[0]}</span>`).join('')}</div><p class="say">Point at the graph to see both clocks.</p></div>`;
}
root.addEventListener('pointermove', e => {
  const box = e.target.closest?.('[data-chart] .plot');
  if (!box) return;
  const r = box.querySelector('svg').getBoundingClientRect(), c = curve[Math.max(0, Math.min(curve.length - 1, Math.round((e.clientX - r.left) / r.width * (curve.length - 1))))];
  const at = 100 * (c[0] - 5) / (curve.at(-1)[0] - 5), line = box.querySelector('.at');
  line.setAttribute('x1', at); line.setAttribute('x2', at);
  box.parentNode.querySelector('.say').textContent = `Move ${c[0]}: ${P} ${mmss(c[3])}, opponents ${mmss(c[4])}, in a typical one of ${c[2]} games`;
});

// ---- Against the opponents in the same games ----
function versus(list) {
  const l = list.filter(g => g.T.ok), one = state.speed !== 'all';
  if (l.length < 10) return '';
  const left = (g, me) => g.c[(me ? !!g.w : !g.w) ? 39 : 40], on20 = l.filter(g => g.c.length > 40 && left(g, true) != null && left(g, false) != null);
  const made = (g, k) => sum(g.T.q, x => x[k]), total = k => sum(l, g => made(g, k)) / l.length || 1, moved = [total(1), total(3)];
  const knew = side => g => g.B && g.B.k.endsWith(side) ? 1 : 0;
  const show1 = { p: pct, n: x => x.toFixed(1) };
  const rows = [
    ['mist', 'Mistakes', 'Per 100 moves', 'n', l, g => 100 * made(g, 0) / moved[0], g => 100 * made(g, 2) / moved[1], -1],
    ['press', 'In time pressure', one ? `Under ${LIMIT[state.speed]}` : 'Share of games', 'p', l, g => g.T.a ? 1 : 0, g => g.T.b ? 1 : 0, -1],
    ...(one ? [['lead', 'Time left at move 20', 'Minutes', 'n', on20, g => left(g, true) / 60, g => left(g, false) / 60, 1]] : []),
    ['stay', 'Knows the opening longer', 'By 3 moves or more, from the clock', 'p', l, knew('P'), knew('O'), 1],
  ].filter(r => r[4].length >= 10).map(([id, t, hint, f, x, own, opp, good]) => {
    const avg = h => sum(x, h) / x.length, z = meanZ(x.map(g => own(g) - opp(g)))[1] * good, size = Math.min(48, Math.abs(z) * 15), cls = Math.abs(z) < HINT ? '' : z > 0 ? ' good' : ' bad';
    const games = id === 'press' || id === 'stay' ? x.filter(own) : [...x].sort((a, b) => (own(a) - opp(a) - own(b) + opp(b)) * good);
    const note = { mist: 'Worst against the opponent first.', lead: 'Furthest behind on the clock first.' }[id];
    return `<button type="button" class="row${on(`vs${id}`)}" ${pick(`vs${id}`, t, games, note)}><span><b>${t}</b><small>${hint}</small></span><span class="num">${show1[f](avg(own))}</span><span class="num">${show1[f](avg(opp))}</span><span class="diff" title="${Math.abs(z) < HINT ? 'Could be luck' : z > 0 ? 'Better than the opponents' : 'Worse than the opponents'}"><i class="${z > 0 ? 'r' : 'l'}${cls}" style="width:${size}%"></i></span></button>`;
  }).join('');
  const met = list.filter(g => g.e && g.re), mean = k => Math.round(sum(met, g => g[k]) / met.length);
  return `<section class="d-sec skills"><h3>Compared with the opponents</h3><p class="why"><b>Opponents</b> are the players ${P} faced in these same games${met.length ? `. They averaged ${mean('re')}, and ${P} averaged ${mean('e')}` : ''}. Bars to the right mean ${P} did better, and grey bars could be luck.</p><div class="row head"><span></span><span class="num">${P}</span><span class="num">Opponents</span><span class="ends"><span>Worse</span><span>Better</span></span></div>${rows}</section>`;
}

// ---- Out of book: who stopped knowing the opening first ----
const LONG = { classical: '5 minutes', rapid: '45 seconds', blitz: '9 seconds' };
const BOOK = {
  moreP: p => [`${p} knew more`, `Opponent is thinking, and ${p} still plays fast and well`],
  moreO: p => ['Opponent knew more', `${p} is thinking, and the opponent still plays fast and well`],
  prepared: () => ['Both prepared', 'Both still fast and level after a rare move'],
  neither: () => ['Neither knew it', 'Both thinking in a position with 50 or more earlier games'],
  fresh: () => ['New to both', 'Both thinking in a position with few earlier games'],
  unknown: () => ['Out at the same time', 'Within 3 moves of each other, position not looked up'],
  wrongP: p => [`${p} fast, but wrong`, 'Still playing fast, but the position got worse'],
  wrongO: () => ['Opponent fast, but wrong', 'Still playing fast, but the position got worse'],
};
function book(list) {
  const l = list.filter(g => g.B);
  if (l.length < 5) return '';
  const rows = Object.entries(BOOK).map(([k, name]) => {
    const x = l.filter(g => g.B.k === k), [t, hint] = name(P), id = `book${k}`, r = x.filter(g => g.e && g.re), d = r.length ? Math.round(100 * (score(r) - expected(r))) : 0;
    if (!x.length && k === 'unknown') return '';
    return `<button type="button" class="row${on(id)}" ${pick(id, t, x, 'Each game opens where the first player left book.')}><span><b>${t}</b><small>${hint}</small></span><span class="num">${x.length}</span>${x.length ? wdlBar(x) : '<span></span>'}<span class="num">${x.length >= 3 ? pct(score(x)) : '–'}</span><span class="num">${r.length >= 3 ? `${d > 0 ? '+' : d < 0 ? '−' : ''}${Math.abs(d)}` : '–'}</span></button>`;
  }).join('');
  const exit = k => Math.round(median(l.map(g => Math.ceil((g.B[k] || 60) / 2))));
  const won = l.filter(g => g.B.k === 'moreP' && g.B.m != null), rare = won.filter(isRare);
  return `<section class="d-sec kinds book"><h3>Out of book <small>who stopped knowing the opening first</small></h3><p class="why"><b>Score</b> is ${P}'s score in those games. <b>Against rating</b> is how many points that is above or below what the ratings predict, so +4 means ${P} scored 4 points more than expected.</p><div class="row head"><span></span><span class="num">Games</span><span>Won, drawn, lost</span><span class="num">Score</span><span class="num" title="Points above or below what the ratings predict">Against rating</span></div>${rows}
    <p class="d-none">${P} usually leaves book at move ${exit('a')}, opponents at move ${exit('b')}.${won.length >= 3 ? ` When ${P} knew more, a rare move by ${P} came just before in ${rare.length} of ${won.length} games.` : ''}</p></section>`;
}
// Rare: chosen in at most 1 of 10 earlier games, or seen in fewer than 10.
const isRare = g => g.B.n < 10 || g.B.n <= .1 * g.B.m;
function bookNote(g, ply) {
  const b = g.B, own = b && (b.e % 2 === 1) === !!g.w;
  if (!b || (ply !== b.e && ply !== b.e - 1)) return '';
  const n = x => x === 1 ? '1 earlier game' : `${x.toLocaleString('en')} earlier games`;
  const known = b.n == null ? '' : ` ${b.n ? `${n(b.n)} had this position${b.s ? `, ${b.s} between players over 2400` : ''}.` : 'No earlier game had this position.'}`;
  if (ply === b.e) return `<br><b>Out of book:</b> ${own ? P : 'the opponent'} thought for ${mmss(b.t)} here.`;
  return b.n == null ? '' : `<br>${known}${isRare(g) && b.m > b.n ? ` The position before it had ${n(b.m)}, so this move is rare.` : ''}`;
}

// ---- The page ----
function pick(id, title, games, note) { picks[id] = { title, games, note }; return `data-pick="${esc(id)}"${state.on === id ? ' aria-current="true"' : ''}`; }
const on = id => state.on === id ? ' on' : '';
const seg = (label, name, items) => `<div class="seg-tabs" role="group" aria-label="${label}">${Object.entries(items).map(([k, t]) => `<button type="button" class="seg-tab${state[name] === k ? ' active' : ''}" aria-pressed="${state[name] === k}" data-set="${name}" data-v="${k}">${t}</button>`).join('')}</div>`;

function drawGames() {
  const list = GAMES.filter(g => inFilter(g)), wide = GAMES.filter(g => inFilter(g, false));
  const both = state.you === 'both', theirs = state.you === 'white' ? 'Black' : 'White';
  const now = GAMES.find(g => g.s === 'classical' && g.e)?.e, checked = list.some(g => g.k);
  const lines = plan(list, wide);
  const planHtml = lines.length ? lines.map((p, i) => `<button type="button" class="${on(`plan${i}`)}" ${pick(`plan${i}`, p.title, p.games, p.why)}><b>${esc(p.title)}</b><em>${p.label || sureness(p.z)}</em><span>${esc(p.why)}</span></button>`).join('') : '<p>Nothing stands out enough to build a plan on.</p>';
  const groups = both ? [['All games', list], [`${P} as White`, list.filter(g => g.w)], [`${P} as Black`, list.filter(g => !g.w)]]
    : [[`${P} as ${theirs}`, list], ['Against higher rated', list.filter(g => g.re > g.e)], ['Against lower rated', list.filter(g => g.re <= g.e)]];
  const results = groups.map(([t, l], i) => { const w = wdl(l); return `<button type="button" class="${on(`res${i}`)}" ${pick(`res${i}`, t, l)}><span>${t}</span><strong>${l.length ? pct(score(l)) : '–'}</strong>${wdlBar(l)}<small>${w[0]} won, ${w[1]} drawn, ${w[2]} lost. ${l.length ? `Ratings predict ${pct(expected(l))}` : ''}</small></button>`; }).join('');
  const kinds = Object.entries(KINDS).map(([k, [t, hint]]) => { const l = list.filter(g => g.k === k); return `<button type="button" class="row${on(k)}" ${pick(k, t, l, hint)}><span><b>${t}</b><small>${hint}</small></span><span class="num">${l.length}</span>${l.length ? wdlBar(l) : '<span></span>'}<span class="num">${l.length >= 3 ? pct(score(l)) : '–'}</span></button>`; }).join('');
  const skills = Object.entries(SKILLS).map(([k, [t, hint, up]]) => {
    const s = skill(wide, k), z = s.z, rate = ['only', 'win'].includes(k);
    const f = x => s.few ? '–' : rate ? pct(x) : (100 * x).toFixed(1);
    const size = s.few ? 0 : Math.min(48, Math.abs(z) * 15), cls = Math.abs(z) < HINT ? '' : z > 0 ? ' good' : ' bad';
    const games = wide.filter(g => up ? g.S[k][1] > g.S[k][0] : g.S[k][0]).sort((a, b) => up ? 0 : b.S[k][0] - a.S[k][0]);
    return `<button type="button" class="row${on(k)}" ${pick(k, t, games, up ? (k === 'win' ? `Games ${P} was winning but did not win.` : `Games where ${P} missed an only move.`) : `Games with ${P}'s ${k === 'calm' ? 'slips' : 'mistakes'} here, most first.`)}><span><b>${t}</b><small>${hint}</small></span><span class="num">${f(s.them)}</span><span class="num">${f(s.rivals)}</span>${s.few ? '<small>Too few</small>' : `<span class="diff" title="${Math.abs(z) < HINT ? 'Could be luck' : z > 0 ? `Better than the opponents` : `Worse than the opponents`}"><i class="${z > 0 ? 'r' : 'l'}${cls}" style="width:${size}%"></i></span>`}</button>`;
  }).join('');
  const openings = (l, title, id) => {
    const by = {};
    for (const g of l) (by[lineOf(g)] ||= []).push(g);
    const rows = Object.entries(by).sort((a, b) => b[1].length - a[1].length).slice(0, 7);
    return `<section class="d-sec opens"><h3>${title}</h3>${rows.map(([line, x]) => {
      const names = {};
      for (const g of x) { const n = g.o.split(':')[0]; names[n] = (names[n] || 0) + 1; }
      const common = Object.entries(names).sort((a, b) => b[1] - a[1]).slice(0, 2).map(n => n[0]).join(', ');
      return `<button type="button" class="row${on(id + line)}" ${pick(id + line, line, x, common)}><b>${esc(line)}</b><small>${esc(common)}</small><span class="num">${x.length}</span>${wdlBar(x)}<span class="num">${x.length >= 3 ? pct(score(x)) : '–'}</span></button>`;
    }).join('')}</section>`;
  };
  const box = find('.d-main'), top = box ? box.scrollTop : 0;
  root.innerHTML = `${head}<div class="d-wide"><div class="d-main" tabindex="-1">
    <div class="d-top"><div><h1>${esc(page.name)}</h1><p>${now ? `Classical rating ${now}. ` : ''}${GAMES.length} tournament games, ${when(GAMES.at(-1).d)} to ${when(GAMES[0].d)}</p></div>${again()}</div>
    <div class="m-filters">${seg('Speed', 'speed', SPEEDS)}${seg('Your colour', 'you', { white: 'You have White', black: 'You have Black', both: 'Either' })}${seg('Opponents', 'foes', { any: 'All opponents', near: `Within ${NEAR} points` })}<small>${list.length} games</small></div>
    <div class="m-plan" role="group" aria-label="Game plan">${planHtml}</div>
    <section class="d-sec"><h3>Results</h3><div class="d-results">${results}</div></section>
    ${checked ? `<section class="d-sec kinds"><h3>Kinds of games</h3><div class="row head"><span></span><span class="num">Games</span><span>Won, drawn, lost</span><span class="num">Score</span></div>${kinds}</section>` : ''}
    ${versus(list)}
    ${gains(list)}
    ${pressure(list)}
    <section class="d-sec skills"><h3>Skills${both ? '' : ' <small>with both colours</small>'}</h3><p class="why">The first number is ${P}'s. The second, <b>Opponents</b>, is the average of the players ${P} faced, in the same games. Bars to the right mean ${P} did better, and grey bars could be luck.</p><div class="row head"><span></span><span class="num">${P}</span><span class="num">Opponents</span><span class="ends"><span>Worse</span><span>Better</span></span></div>${skills}</section>
    ${both ? openings(list.filter(g => g.w), 'Openings as White', 'w') + openings(list.filter(g => !g.w), 'Openings as Black', 'b') : openings(list, `Openings as ${theirs}`, 'o')}
    ${book(list)}
    <details class="m-note"><summary>How these numbers are made</summary>
      <p>The games are real, from <a href="https://database.lichess.org/#broadcasts">Lichess broadcasts</a> (CC BY-SA 4.0), with Lichess's evals and clocks. Your Stockfish then looked at the best three moves in each position, 40,000 nodes at a time.</p>
      <p><b>Dangerous</b> means the second and third best moves lose at least 5 points of winning chances on average. <b>Mistakes</b> cost 10 points or more, and <b>slips</b> cost 5. A game counts as mistake-heavy when the eval moves 4 points a move. In a <b>grind</b>, one side holds a small edge for 8 moves or more. These cutoffs are first guesses.</p>
      <p><b>Skills</b> compare ${P} with the opponents in the same games. Longer bars are less likely to be luck. Only bars with a colour are worth acting on, and with seven skills even one of those can be chance.</p>
      <p>What the ratings predict leaves out colour, and Black usually scores a few points less.</p>
      <p>In the plan, <b>Clear</b> is under a 5% chance of luck, <b>Likely</b> under about 13%, and <b>A hint</b> is anything weaker. <b>Habit</b> only says what usually happens. </p>
      <p><b>Time pressure</b> is under 5 minutes in classical, 1 minute in rapid and 20 seconds in blitz. Winning chances count from 0 to 100, so +5 means a stretch took the player from, say, 50 to 55.</p>
      <p><b>Opponents</b> always means the players ${P} faced in the same games, so it shifts with the buttons at the top. Only the gains use more: what the rating gap, colour, position and clocks usually lead to, worked out from a sample of Lichess broadcasts from October 2025 to December 2026.</p>
      <p><b>Out of book</b> is the first long think: ${Object.entries(LONG).map(([k, t]) => `${t} in ${k}`).join(', ')}, or the same time and a half spread over three moves. It does not count if the next three moves are played fast, because that looks like remembering. A player "knew more" if they stayed in book at least 3 moves longer, without a move that cost 8 points of winning chances and without the position getting 6 points worse. Earlier games are counted in your reference database, up to move 20.</p></details>
  </div><aside class="d-aside" aria-live="polite"></aside></div>`;
  find('.d-main').scrollTop = top;
  if (!picks[state.on]) state.on = '';
  if (!state.game) aside();
  else viewer();
}

function spark(g, at) {
  const n = g.v.length - 1, w = g.v.map(c => g.w ? win(c) : 100 - win(c));
  return `<svg class="spark" viewBox="0 0 ${n} 100" preserveAspectRatio="none" aria-hidden="true"><rect width="${n}" height="100"/><path class="up" d="M0 100${w.map((y, i) => `L${i} ${(100 - y).toFixed(0)}`).join('')}L${n} 100z"/>${at == null ? '' : `<line x1="${at}" x2="${at}" y1="0" y2="100"/>`}</svg>`;
}
const RESULT = ['lost', 'drew', 'won'];
function aside() {
  const p = picks[state.on], games = p ? p.games : GAMES.filter(g => inFilter(g));
  find('.d-aside').innerHTML = `<h2>${esc(p ? p.title : 'Latest games')}</h2><p>${esc(p?.note ? `${p.note} ` : '')}${p?.note ? '' : `The graph shows how well ${P} stood.`}</p><ul class="glist">${games.slice(0, 40).map(g => `<li><button type="button" class="row" data-game="${GAMES.indexOf(g)}"><span><b><i class="d-dot${g.w ? ' w' : ''}"></i>${esc(g.r)}</b><small>${day(g.d)} · ${g.s} · ${g.re || ''}</small></span>${spark(g)}<span class="num ${RESULT[g.h]}">${RESULT[g.h]}</span></button></li>`).join('')}</ul>${games.length > 40 ? `<p>The first 40 of ${games.length} are shown.</p>` : games.length ? '' : '<p>No games.</p>'}`;
  for (const b of root.querySelectorAll('.glist .row > span:first-child b')) b.title = b.textContent;
}

// ---- One game on the board ----
const START = 'rnbqkbnrpppppppp' + '.'.repeat(32) + 'PPPPPPPPRNBQKBNR';
function position(g, ply) {
  const b = [...START], at = s => (8 - s[1]) * 8 + s.charCodeAt(0) - 97, moves = g.m.split(' ');
  for (const m of moves.slice(0, ply)) {
    const from = at(m), to = at(m.slice(2)), p = b[from];
    if (p.toLowerCase() === 'p' && from % 8 !== to % 8 && b[to] === '.') b[(from >> 3) * 8 + to % 8] = '.';
    if (p.toLowerCase() === 'k' && Math.abs(from - to) === 2) { const r = to > from ? to + 1 : to - 2; b[(from + to) / 2] = b[r]; b[r] = '.'; }
    b[to] = m[4] ? (p === 'P' ? m[4].toUpperCase() : m[4]) : p;
    b[from] = '.';
  }
  return { b, last: ply ? [at(moves[ply - 1]), at(moves[ply - 1].slice(2))] : [] };
}
function viewer() {
  const g = state.game, n = g.v.length - 1, ply = state.ply = Math.max(0, Math.min(n, state.ply));
  const { b, last } = position(g, ply), san = g.n.split(' '), flip = !!g.w;
  const squares = Array.from({ length: 64 }, (_, i) => flip ? 63 - i : i).map(i => `<i class="${((i >> 3) + i) % 2 ? 'dark' : ''}${last.includes(i) ? ' mark' : ''}">${b[i] === '.' ? '' : glyph(b[i])}</i>`).join('');
  const bad = Object.fromEntries(g.mk.map(m => [m[0], m])), m = bad[ply], cp = g.v[ply];
  const number = p => `${(p + 1) >> 1}${p % 2 ? '.' : '...'}`;
  const fresh = bookNote(g, ply);
  const text = !ply ? 'Start of the game' : `<b>${number(ply)}${esc(san[ply - 1])}</b> ${Math.abs(cp) >= 1500 ? (cp > 0 ? '+−' : '−+') : (cp > 0 ? '+' : cp < 0 ? '−' : '') + (Math.abs(cp) / 100).toFixed(2)}${g.c[ply] != null ? `, ${mmss(g.c[ply])} left` : ''}${m ? `<br>${m[1] >= 20 ? 'Blunder' : 'Mistake'}. ${m[3] ? `Better was <b>${esc(m[3])}</b>.` : ''}` : ''}${fresh}`;
  const keep = find('.moves')?.scrollTop;
  find('.d-aside').innerHTML = `<div class="view"><button type="button" class="outline-btn back" data-back>‹ All games in this list</button>
    <h2>${g.w ? 'White' : 'Black'} against ${esc(g.r)}</h2><p>${RESULT[g.h][0].toUpperCase() + RESULT[g.h].slice(1)}, ${day(g.d)}. ${g.k ? `${esc(KINDS[g.k][0])}. ` : ''}${esc(g.o)}</p>
    <div class="d-board" role="img" aria-label="Position after ${ply ? `${number(ply)}${esc(san[ply - 1])}` : 'no moves'}">${squares}</div>${spark(g, ply)}
    <div class="step"><button type="button" data-step="-1" aria-label="Back one move">‹</button><button type="button" data-step="1" aria-label="Forward one move">›</button><button type="button" data-next ${g.mk.length ? '' : 'disabled'}>Next mistake</button></div>
    <p class="now">${text}</p><div class="moves">${san.map((s, i) => `${i % 2 ? '' : `<i>${i / 2 + 1}.</i>`}<button type="button" data-ply="${i + 1}" class="${bad[i + 1] ? 'bad' : ''}${i + 1 === ply ? ' on' : ''}">${esc(s)}</button> `).join('')}</div>
    <button type="button" class="outline-btn m-board" data-board>Open on a board</button>${/^https:\/\/lichess\.org\//.test(g.u) ? `<a href="${esc(g.u)}" target="_blank" rel="noopener">Open on Lichess</a>` : ''}</div>`;
  const list = find('.moves'), cur = list.querySelector('.on');
  list.scrollTop = keep || 0;
  if (cur && (cur.offsetTop - list.offsetTop < list.scrollTop || cur.offsetTop - list.offsetTop > list.scrollTop + 180)) list.scrollTop = cur.offsetTop - list.offsetTop - 80;
}
const worst = g => [...g.mk].filter(m => m[2]).sort((a, b) => b[1] - a[1])[0]?.[0];
function step(d) { state.ply += d; viewer(); }

// ---- Getting the games ----
const query = p => new URLSearchParams({ player: p.name, ids: p.spellings.filter(s => s.same).map(s => s.id).join(',') });
const shown = p => page === p && p.view === 'play';
const asDate = n => when(String(n).replace(/(\d{4})(\d\d)(\d\d)/, '$1-$2-$3'));

async function load(p) {
  const s = p.play;
  try {
    const [data] = await Promise.all([localApiFetch(`/api/dossier/play?${query(p)}`), loadUsual().catch(() => {})]);
    const games = data.games.map(derive);
    Object.assign(s, { info: data, games, error: null });
    if (!s.view.speed && games.length) s.view.speed = games.filter(g => g.s === 'classical').length >= 10 ? 'classical' : 'all';
    s.view.game = null;
    if (data.running) follow(p);
  } catch (err) { s.error = err.message; }
  if (shown(p)) draw();
}

// Asks how far the run is, only while it runs and the page is open.
async function follow(p) {
  const s = p.play;
  if (s.following) return;
  s.following = true;
  let misses = 0;
  while (shown(p)) {
    await new Promise(done => setTimeout(done, 800));
    try {
      const now = await localApiFetch(`/api/dossier/play/run?${query(p)}`);
      misses = 0;
      Object.assign(s.info, now);
      if (!now.running) break;
      if (shown(p)) drawRun();
    } catch { if (++misses > 5) break; }
  }
  s.following = false;
  if (shown(p)) await load(p);
}

async function start(fide) {
  const p = page, s = p.play, { player, ids } = Object.fromEntries(query(p));
  try {
    Object.assign(s.info, await localApiFetch('/api/dossier/play', { method: 'POST', body: JSON.stringify({ player, ids, fide, months: 12 }) }));
    if (shown(p)) draw();
    follow(p);
  } catch (err) { toast(err.message); }
}

function runHtml() {
  const { running, here, progress: r } = page.play.info;
  if (running && !here) return '<p>Talon is getting the games of another player. This one can follow after that.</p>';
  if (running) {
    const count = r.total ? ` ${r.done.toLocaleString()} of ${r.total.toLocaleString()}` : '';
    return `<p>${esc(r.stage)}${count}${r.stage === 'Looking for tournaments' && r.found ? `, ${r.found} games found` : ''}</p><progress ${r.total ? `value="${r.done}" max="${r.total}"` : ''}></progress>${r.waiting ? '<p>Lichess asked for a one minute break. It goes on by itself.</p>' : ''}<button type="button" class="outline-btn" data-stop>Stop</button>`;
  }
  if (here && r.choose.length) return `<p>Lichess knows several players with this name. Which one is it?</p>${r.choose.map(c => `<button type="button" class="outline-btn" data-fide="${c.id}">${esc(c.name)}<small>${esc([c.federation, c.year, c.standard].filter(Boolean).join(', '))}</small></button>`).join('')}`;
  return here && r.error ? `<p class="d-down">${esc(r.error)}</p>` : '';
}
function drawRun() { const box = find('.p-run'); if (box) box.innerHTML = runHtml(); }

// ---- The page around it ----
let head = '';
function open(p, bar) {
  page = p; head = bar;
  p.play ||= { view: fresh(), games: null, info: null, error: null };
  state = p.play.view;
  if (!p.play.info && !p.play.error) { root.innerHTML = `${head}<div class="d-wait"><p>Loading…</p></div>`; if (!p.play.loading) { p.play.loading = true; load(p).finally(() => { p.play.loading = false; }); } return; }
  if (p.play.info?.running) follow(p);
  draw();
}

function draw() {
  const { info, games, error } = page.play;
  GAMES = games || [];
  P = page.name.split(',')[0].trim().replace(/[<>&"]/g, '');
  picks = {};
  if (error) { root.innerHTML = `${head}<div class="d-wait"><p>${esc(error)}</p><button type="button" class="outline-btn" data-again>Try again</button></div>`; return; }
  if (GAMES.length) return drawGames();
  const looked = info.until && !info.running;
  root.innerHTML = `${head}<div class="d-wait p-empty"><h1>How ${P} plays</h1>
    <p>Talon can get ${P}'s tournament games of the last 12 months, with clocks and evaluations, from Lichess's broadcasts. They show time pressure, mistakes, out of book moments and strong and weak sides, always next to the opponents in the same games.</p>
    <p>${info.engine ? 'Your Stockfish then checks the games. It all takes a few minutes, and you can go on working.' : 'Add Stockfish in Settings to also see kinds of games and tactics.'}</p>
    ${looked ? `<p>No games with clocks and evaluations were found up to ${asDate(info.until)}.</p>` : ''}
    <div class="p-run" aria-live="polite">${runHtml()}</div>
    ${info.running ? '' : `<button type="button" class="primary-sm" data-get>${looked ? 'Look again' : 'Get the games'}</button>`}</div>`;
}

const again = () => {
  const { info } = page.play, left = info.unchecked && info.engine ? ` ${info.unchecked} not checked by Stockfish yet.` : '';
  return `<div class="p-run" aria-live="polite">${runHtml()}</div>${info.running ? '' : `<p>${left} <button type="button" class="d-link" data-get>${info.unchecked && info.engine ? 'Finish' : `Look for new games`}</button></p>`}`;
};

function toBoard() {
  const g = state.game, [w, b] = g.w ? [page.name, g.r] : [g.r, page.name], res = ['0-1', '1/2-1/2', '1-0'][g.w ? g.h : 2 - g.h], tag = s => String(s).replace(/["\\\n]/g, '');
  const moves = g.n.split(' ').map((s, i) => `${i % 2 ? '' : `${i / 2 + 1}. `}${s}${g.c[i + 1] == null ? '' : ` {[%clk ${new Date(g.c[i + 1] * 1000).toISOString().slice(11, 19)}]}`}`).join(' ');
  openGameInTab(`[Event "${tag(g.ev)}"]\n[Date "${g.d.replaceAll('-', '.')}"]\n[White "${tag(w)}"]\n[Black "${tag(b)}"]\n[WhiteElo "${g.w ? g.e : g.re}"]\n[BlackElo "${g.w ? g.re : g.e}"]\n[Result "${res}"]\n\n${moves} ${res}`, null, `${w.split(',')[0]} – ${b.split(',')[0]}`, state.ply);
  switchMainView('board');
}

root.addEventListener('click', e => {
  if (page?.view !== 'play') return;
  const graph = e.target.closest('.view .spark');
  if (graph) { const r = graph.getBoundingClientRect(); state.ply = Math.round((e.clientX - r.left) / r.width * (state.game.v.length - 1)); return viewer(); }
  const el = e.target.closest('button');
  if (!el) return;
  const d = el.dataset;
  if ('get' in d) start();
  else if (d.fide) start(Number(d.fide));
  else if ('stop' in d) { el.disabled = true; localApiFetch('/api/dossier/play', { method: 'DELETE' }).catch(err => toast(err.message)); }
  else if ('again' in d) { page.play.error = null; open(page, head); }
  else if ('board' in d) toBoard();
  else if (d.set) { state[d.set] = d.v; state.game = null; state.on = ''; draw(); find(`[data-set=${d.set}][data-v=${d.v}]`).focus(); }
  else if (d.pick) {
    state.on = state.on === d.pick ? '' : d.pick; state.game = null;
    for (const x of root.querySelectorAll('[data-pick]')) x.classList.toggle('on', x.dataset.pick === state.on);
    aside(); find('.d-aside').scrollTop = 0;
  }
  else if (d.game) { state.game = GAMES[d.game]; state.ply = state.on.startsWith('book') ? state.game.B.e : worst(state.game) ?? 30; state.from = find('.d-aside').scrollTop; viewer(); find('.d-aside').scrollTop = 0; }
  else if ('back' in d) { state.game = null; aside(); find('.d-aside').scrollTop = state.from || 0; }
  else if (d.step) { step(Number(d.step)); find(`[data-step="${d.step}"]`).focus(); }
  else if (d.ply) { state.ply = Number(d.ply); viewer(); }
  else if ('next' in d) { const all = state.game.mk.map(m => m[0]); state.ply = all.find(p => p > state.ply) ?? all[0]; viewer(); find('[data-next]').focus(); }
});
root.addEventListener('keydown', e => {
  if (page?.view !== 'play' || !state.game || e.target.matches('input') || !['ArrowLeft', 'ArrowRight'].includes(e.key)) return;
  e.preventDefault(); step(e.key === 'ArrowLeft' ? -1 : 1);
});

return { open, derive, loadUsual, close() { page = null; GAMES = []; picks = {}; } };
})();
