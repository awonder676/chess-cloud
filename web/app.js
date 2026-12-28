'use strict';

const $ = id => document.getElementById(id);
const FILES = 'abcdefgh';
const STORAGE_STUDY = 'chess-cloud-study-v1';
const STORAGE_CFG = 'chess-cloud-cfg-v1';

const glyph = p =>
  `<svg aria-hidden="true" class="piece ${p === p.toLowerCase() ? 'black' : 'white'}" viewBox="0 0 80 80"><use href="/pieces.svg#${p.toLowerCase()}"/></svg>`;

const readJSON = k => { try { return JSON.parse(localStorage.getItem(k)) || {}; } catch { return {}; } };
const writeJSON = (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch {} };

// --- Core State ---
let cfg = Object.assign({ bridgeUrl: '', bridgeToken: '', fontSize: 14, multipv: 3 }, readJSON(STORAGE_CFG));
let startFen = Chess.START_FEN;
let study = new Study();
let cursor = 0; // index into study.line (0 = start position)
let chess = new Chess(startFen);
let flipped = false;
let selected = null;
let drag = null;
let rdrag = null;
let shapes = [];
let toastTimer = null;
let analyzePaused = false;
let analyzeDebounce = null;

// --- Bridge & Dual Engine State ---
let ws = null;
let wsReconnectTimer = null;
let connected = false;
let bridgeStatus = null;
let engineLines = { stockfish: {}, lc0: {} }; // engine -> { multipv: info }
let engineMeta = { stockfish: {}, lc0: {} };
let timerTick = null;
let timerState = { enabled: false, remaining_seconds: null, warning_active: false };

// --- Database Filter State (Phase 3 ready) ---
let dbFilters = { human: 'include', engine: 'include', blitz: 'include', iccf: 'include' };

// Starter opening tree fallback until Phase 3 12M-game DB is connected
const STARTER_BOOK = {
  'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq -': [
    { san: 'e4', uci: 'e2e4', games: 5241800, w: 38, d: 32, l: 30, elo: 2410 },
    { san: 'd4', uci: 'd2d4', games: 4102300, w: 39, d: 35, l: 26, elo: 2435 },
    { san: 'Nf3', uci: 'g1f3', games: 1420900, w: 38, d: 38, l: 24, elo: 2460 },
    { san: 'c4', uci: 'c2c4', games: 985400, w: 39, d: 36, l: 25, elo: 2450 },
  ],
  'rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq -': [
    { san: 'c5', uci: 'c7c5', games: 2310400, w: 36, d: 31, l: 33, elo: 2430 },
    { san: 'e5', uci: 'e7e5', games: 1580200, w: 38, d: 35, l: 27, elo: 2445 },
    { san: 'e6', uci: 'e7e6', games: 690100, w: 40, d: 32, l: 28, elo: 2390 },
    { san: 'c6', uci: 'c7c6', games: 445000, w: 39, d: 35, l: 26, elo: 2415 },
  ],
  'rnbqkbnr/pppppppp/8/8/3P4/8/PPP1PPPP/RNBQKBNR b KQkq -': [
    { san: 'Nf6', uci: 'g8f6', games: 2410000, w: 38, d: 36, l: 26, elo: 2460 },
    { san: 'd5', uci: 'd7d5', games: 1210000, w: 39, d: 37, l: 24, elo: 2440 },
    { san: 'e6', uci: 'e7e6', games: 285000, w: 40, d: 34, l: 26, elo: 2405 },
  ],
};

function toast(msg) {
  clearTimeout(toastTimer);
  $('toast').textContent = msg;
  toastTimer = setTimeout(() => { $('toast').textContent = ''; }, 2800);
}

async function copyText(text, label = 'Copied to clipboard') {
  try {
    await navigator.clipboard.writeText(text);
    toast(label);
  } catch {
    window.prompt('Copy text:', text);
  }
}

function bridgeBaseUrl() {
  if (cfg.bridgeUrl && cfg.bridgeUrl.trim()) return cfg.bridgeUrl.trim().replace(/\/+$/, '');
  if (location.protocol === 'http:' || location.protocol === 'https:') return location.origin;
  return 'http://127.0.0.1:8787';
}

function authHeaders(extra = {}) {
  const h = { ...extra };
  if (cfg.bridgeToken) h['Authorization'] = `Bearer ${cfg.bridgeToken}`;
  return h;
}

async function bridgeFetch(path, options = {}) {
  const res = await fetch(`${bridgeBaseUrl()}${path}`, {
    ...options,
    headers: authHeaders({ 'Content-Type': 'application/json', ...(options.headers || {}) }),
  });
  if (!res.ok) {
    const txt = await res.text().catch(() => '');
    throw new Error(`${res.status} ${txt || res.statusText}`);
  }
  return res.json();
}

// --- Position & Study Management ---
function rebuildPosition() {
  chess = new Chess(startFen);
  for (let i = 0; i < cursor && i < study.line.length; i++) {
    chess.play(study.line[i].move);
  }
}

function currentMovesUci() {
  return study.line.slice(0, cursor).map(n => n.move);
}

function currentNode() {
  return cursor > 0 ? study.line[cursor - 1] : null;
}

function saveLocalStudy() {
  writeJSON(STORAGE_STUDY, {
    startFen,
    root: study.root,
    lineMoves: study.line.map(n => n.move),
    cursor,
  });
}

function restoreLocalStudy() {
  const saved = readJSON(STORAGE_STUDY);
  if (!saved || !saved.root) return;
  try {
    startFen = saved.startFen || Chess.START_FEN;
    study = new Study(saved.root);
    // Re-select saved line path
    let node = study.root;
    const path = [];
    for (const mv of saved.lineMoves || []) {
      const child = node.children.find(c => c.move === mv);
      if (!child) break;
      path.push(child);
      node = child;
    }
    study.select(path);
    cursor = Math.min(saved.cursor || 0, study.line.length);
    rebuildPosition();
  } catch {
    startFen = Chess.START_FEN;
    study = new Study();
    cursor = 0;
    rebuildPosition();
  }
}

function go(idx) {
  const target = Math.max(0, Math.min(idx, study.line.length));
  if (target === cursor) return;
  cursor = target;
  selected = null;
  shapes = [];
  rebuildPosition();
  saveLocalStudy();
  renderAll();
  scheduleAnalyze();
  loadDatabase();
}

function jumpToPath(path) {
  study.select(path);
  cursor = path.length;
  selected = null;
  shapes = [];
  rebuildPosition();
  saveLocalStudy();
  renderAll();
  scheduleAnalyze();
  loadDatabase();
}

function playMove(uciOrSan) {
  try {
    const res = chess.play(uciOrSan);
    const prefix = study.line.slice(0, cursor);
    const parent = prefix.at(-1) || study.root;
    let child = parent.children.find(c => c.move === res.uci);
    if (!child) {
      child = { move: res.uci, san: res.san, children: [] };
      parent.children.push(child);
    }
    const newPath = [...prefix, child];
    study.select(newPath);
    cursor = newPath.length;
    selected = null;
    shapes = [];
    saveLocalStudy();
    renderAll();
    scheduleAnalyze();
    loadDatabase();
    return true;
  } catch (err) {
    toast(err.message);
    return false;
  }
}

// --- Board Rendering & Interaction ---
function coordinates(sq) {
  const x = FILES.indexOf(sq[0]), y = 8 - Number(sq[1]);
  return flipped ? [7 - x, 7 - y] : [x, y];
}

function renderBoard() {
  const pieces = chess.piecesMap();
  const order = [...FILES], ranks = [8, 7, 6, 5, 4, 3, 2, 1];
  if (flipped) { order.reverse(); ranks.reverse(); }
  $('files').innerHTML = order.map(f => `<span>${f}</span>`).join('');
  $('ranks').innerHTML = ranks.map(r => `<span>${r}</span>`).join('');
  $('meter').classList.toggle('flipped', flipped);

  const lastUci = cursor > 0 ? study.line[cursor - 1].move : '';
  const inCheck = chess.inCheck();
  const turn = chess.turn;
  const result = chess.result();

  const turnEl = $('turn');
  turnEl.className = result !== '*' ? 'done' : (turn === 'b' ? 'black' : '');
  turnEl.textContent = result !== '*'
    ? (result === '1/2-1/2' ? 'Draw' : (result === '1-0' ? 'White wins (checkmate)' : 'Black wins (checkmate)'))
    : (turn === 'w' ? 'White to move' : 'Black to move') + (inCheck ? ' · Check' : '');

  const cells = [];
  for (const rank of ranks) {
    for (const file of order) {
      const sq = file + rank;
      const p = pieces[sq];
      const dark = (FILES.indexOf(file) + rank) % 2 === 1;
      const isLast = lastUci && (lastUci.slice(0, 2) === sq || lastUci.slice(2, 4) === sq);
      const isChecked = inCheck && p === (turn === 'w' ? 'K' : 'k');
      const cell = document.createElement('button');
      cell.type = 'button';
      cell.className = ['square', dark ? 'dark' : '', isLast ? 'last' : '', isChecked ? 'check' : ''].filter(Boolean).join(' ');
      cell.dataset.square = sq;
      if (p) cell.innerHTML = glyph(p);
      cells.push(cell);
    }
  }
  $('board').replaceChildren(...cells);
  markSelection();
  renderEngineArrows();
  renderShapes();
}

function markSelection() {
  const pieces = chess.piecesMap();
  const legal = chess.legalMap();
  const targets = selected
    ? Object.keys(legal).filter(m => m.startsWith(selected)).map(m => m.slice(2, 4))
    : [];
  for (const cell of $('board').children) {
    const sq = cell.dataset.square;
    cell.classList.toggle('selected', sq === selected);
    cell.classList.toggle('target', targets.includes(sq) && !pieces[sq]);
    cell.classList.toggle('capture', targets.includes(sq) && Boolean(pieces[sq]));
  }
}

function arrowSvg(fromSq, toSq, color, opacity = 0.78) {
  const [x, y] = coordinates(fromSq);
  const [a, b] = coordinates(toSq);
  const length = 100 * Math.hypot(a - x, b - y) - 14;
  if (length < 20) return '';
  const angle = Math.atan2(b - y, a - x) * 180 / Math.PI;
  return `<path transform="translate(${x * 100 + 50} ${y * 100 + 50}) rotate(${angle})" d="M20 -7.5 H${length - 30} v-13.5 l34 21 -34 21 v-13.5 H20 Z" fill="${color}" opacity="${opacity}"/>`;
}

function renderEngineArrows() {
  const parts = [];
  const sfTop = engineLines.stockfish[1]?.pv?.[0];
  const lc0Top = engineLines.lc0[1]?.pv?.[0];
  if (sfTop && sfTop.length >= 4) {
    parts.push(arrowSvg(sfTop.slice(0, 2), sfTop.slice(2, 4), '#75d9cf', 0.72));
  }
  if (lc0Top && lc0Top.length >= 4) {
    parts.push(arrowSvg(lc0Top.slice(0, 2), lc0Top.slice(2, 4), '#ffb666', sfTop === lc0Top ? 0.45 : 0.72));
  }
  $('arrows').innerHTML = parts.join('');
}

const SHAPE_COLORS = { green: '#38c95e', red: '#e84a4f', yellow: '#f2b93b', blue: '#3b9eff' };
function shapeColor(e) {
  if (e.shiftKey) return 'red';
  if (e.altKey) return 'yellow';
  if (e.ctrlKey || e.metaKey) return 'blue';
  return 'green';
}

function renderShapes(preview = null) {
  const list = preview ? [...shapes, preview] : shapes;
  const parts = [];
  for (const sh of list) {
    const col = SHAPE_COLORS[sh.color] || SHAPE_COLORS.green;
    const op = sh.preview ? 0.52 : 0.82;
    if (sh.from === sh.to) {
      const [x, y] = coordinates(sh.from);
      parts.push(`<circle cx="${x * 100 + 50}" cy="${y * 100 + 50}" r="43" fill="none" stroke="${col}" stroke-width="8" opacity="${op}"/>`);
    } else {
      parts.push(arrowSvg(sh.from, sh.to, col, op));
    }
  }
  $('drawings').innerHTML = parts.join('');
}

function toggleShape(from, to, color) {
  const idx = shapes.findIndex(s => s.from === from && s.to === to);
  if (idx >= 0) {
    if (shapes[idx].color === color) shapes.splice(idx, 1);
    else shapes[idx].color = color;
  } else {
    shapes.push({ from, to, color });
  }
  renderShapes();
}

function attemptSquareChoice(sq) {
  const legal = chess.legalMap();
  if (selected) {
    const choices = Object.keys(legal).filter(m => m.startsWith(selected + sq));
    if (choices.length > 1) {
      const box = $('promoteChoices');
      box.replaceChildren();
      for (const mv of choices) {
        const pr = mv.at(-1);
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.innerHTML = glyph(chess.turn === 'w' ? pr.toUpperCase() : pr);
        btn.onclick = () => { $('promoteDialog').close(); playMove(mv); };
        box.append(btn);
      }
      $('promoteDialog').showModal();
      return;
    } else if (choices.length === 1) {
      playMove(choices[0]);
      return;
    }
  }
  selected = selected !== sq && Object.keys(legal).some(m => m.startsWith(sq)) ? sq : null;
  markSelection();
}

// Pointer drag & click on board
$('board').addEventListener('contextmenu', e => e.preventDefault());
$('board').addEventListener('pointerdown', e => {
  if (!e.isPrimary) return;
  const cell = e.target.closest('.square');
  if (!cell) return;
  if (e.button === 2) {
    e.preventDefault();
    rdrag = { from: cell.dataset.square, to: cell.dataset.square, color: shapeColor(e), id: e.pointerId };
    cell.setPointerCapture(e.pointerId);
    renderShapes({ ...rdrag, preview: true });
    return;
  }
  if (e.button !== 0) return;
  if (shapes.length) { shapes = []; renderShapes(); }
  const sq = cell.dataset.square;
  const pieces = chess.piecesMap();
  drag = { cell, sq, x: e.clientX, y: e.clientY, id: e.pointerId, moved: false, hasPiece: Boolean(pieces[sq]) };
  cell.setPointerCapture(e.pointerId);
});

$('board').addEventListener('pointermove', e => {
  if (rdrag && rdrag.id === e.pointerId) {
    const target = document.elementFromPoint(e.clientX, e.clientY)?.closest('.square')?.dataset.square;
    if (target && target !== rdrag.to) {
      rdrag.to = target;
      renderShapes({ ...rdrag, preview: true });
    }
    return;
  }
  if (!drag || drag.id !== e.pointerId || !drag.hasPiece) return;
  if (!drag.moved && Math.hypot(e.clientX - drag.x, e.clientY - drag.y) > 6) {
    const legal = chess.legalMap();
    if (!Object.keys(legal).some(m => m.startsWith(drag.sq))) return;
    drag.moved = true;
    selected = drag.sq;
    markSelection();
    drag.cell.classList.add('dragging');
    const ghost = document.createElement('div');
    ghost.id = 'ghost';
    ghost.style.width = `${drag.cell.offsetWidth}px`;
    ghost.style.height = `${drag.cell.offsetHeight}px`;
    ghost.innerHTML = glyph(chess.piecesMap()[drag.sq]);
    document.body.append(ghost);
    drag.ghost = ghost;
  }
  if (drag.ghost) {
    drag.ghost.style.left = `${e.clientX}px`;
    drag.ghost.style.top = `${e.clientY}px`;
  }
});

$('board').addEventListener('pointerup', e => {
  if (rdrag && rdrag.id === e.pointerId) {
    toggleShape(rdrag.from, rdrag.to, rdrag.color);
    rdrag = null;
    return;
  }
  if (!drag || drag.id !== e.pointerId) return;
  const d = drag;
  drag = null;
  d.cell.classList.remove('dragging');
  d.ghost?.remove();
  const target = document.elementFromPoint(e.clientX, e.clientY)?.closest('.square')?.dataset.square;
  if (d.moved) {
    if (target && target !== d.sq) attemptSquareChoice(target);
  } else {
    attemptSquareChoice(d.sq);
  }
});

// --- Notation, Variations & Eval Graph ---
function renderNotation() {
  const host = $('history');
  host.style.setProperty('--moves', `${cfg.fontSize}px`);
  const activeNode = currentNode();

  if (!study.root.children.length) {
    host.innerHTML = '<div class="empty">Play moves on the board, click an opening tree move, or click <b>Import</b> to load a PGN/FEN.</div>';
  } else {
    const initPly = new Chess(startFen).ply();
    const frag = document.createDocumentFragment();

    function renderFlow(container, first, alternatives, ply, prefix) {
      let showNum = true;
      let alts = alternatives;
      let path = prefix.slice();

      for (let node = first; node; node = node.children[0]) {
        path = [...path, node];
        const thisPath = path.slice();

        if (showNum) {
          const num = document.createElement('span');
          num.className = 'mnum';
          num.textContent = `${Math.floor(ply / 2) + 1}${ply % 2 ? '...' : '.'}`;
          container.append(num);
        }

        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'mv' + (node === activeNode ? ' active' : '');
        btn.innerHTML = node.san + (node.nag ? `<span class="nag">${node.nag}</span>` : '');
        btn.onclick = () => jumpToPath(thisPath);
        container.append(btn, ' ');

        if (node.comment) {
          const cm = document.createElement('span');
          cm.className = 'comment';
          cm.textContent = node.comment + ' ';
          container.append(cm);
        }

        if (alts.length) {
          for (const alt of alts) {
            const vb = document.createElement('div');
            vb.className = 'var-block';
            renderFlow(vb, alt, [], ply, path.slice(0, -1));
            container.append(vb);
          }
        }

        ply++;
        showNum = alts.length > 0 || Boolean(node.comment) || ply % 2 === 0;
        alts = node.children.slice(1);
      }
    }

    renderFlow(frag, study.root.children[0], study.root.children.slice(1), initPly, []);
    host.replaceChildren(frag);
    host.querySelector('.mv.active')?.scrollIntoView({ block: 'nearest' });
  }

  // Update variation toolbar & annotation buttons
  const inVar = study.isVariation(cursor);
  $('promoteVarBtn').disabled = !inVar;
  $('makeMainBtn').disabled = !inVar;
  $('deleteLineBtn').disabled = cursor === 0;

  const curNag = activeNode?.nag || '';
  for (const b of document.querySelectorAll('.nags button')) {
    b.classList.toggle('on', b.dataset.nag === curNag);
    b.disabled = !activeNode;
  }
  $('commentInput').value = activeNode?.comment || '';
  $('commentInput').disabled = !activeNode;
  $('commentSave').disabled = !activeNode;

  renderEvalGraph();
}

function renderEvalGraph() {
  const svg = $('evalGraph');
  const main = study.mainLine();
  const W = 400, H = 64, mid = H / 2;
  if (!main.length) {
    svg.innerHTML = `<line x1="0" y1="${mid}" x2="${W}" y2="${mid}" stroke="#2d3f52" stroke-width="1"/>`;
    return;
  }

  const clampCp = cp => Math.max(-600, Math.min(600, cp));
  const evalAt = n => {
    if (typeof n.evalMate === 'number') return n.evalMate > 0 ? 600 : -600;
    if (typeof n.evalCp === 'number') return clampCp(n.evalCp);
    return 0;
  };

  const pts = [{ x: 0, y: mid }];
  main.forEach((n, i) => {
    const x = ((i + 1) / main.length) * W;
    const cp = evalAt(n);
    const y = mid - (cp / 600) * (mid - 5);
    pts.push({ x, y });
  });

  const linePath = pts.map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');
  const areaPath = `${linePath} L${W},${mid} L0,${mid} Z`;

  const curIdx = Math.min(cursor, main.length);
  const curPt = pts[curIdx] || pts[0];

  svg.innerHTML = `
    <line x1="0" y1="${mid}" x2="${W}" y2="${mid}" stroke="#2d3f52" stroke-width="1"/>
    <path d="${areaPath}" fill="#75d9cf28"/>
    <path d="${linePath}" fill="none" stroke="#75d9cf" stroke-width="1.8"/>
    <line x1="${curPt.x.toFixed(1)}" y1="0" x2="${curPt.x.toFixed(1)}" y2="${H}" stroke="#ffb66688" stroke-width="1"/>
    <circle cx="${curPt.x.toFixed(1)}" cy="${curPt.y.toFixed(1)}" r="3.5" fill="#ffb666"/>
  `;
}

$('evalGraph').addEventListener('click', e => {
  const main = study.mainLine();
  if (!main.length) return;
  const rect = $('evalGraph').getBoundingClientRect();
  const ratio = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
  const plyIdx = Math.round(ratio * main.length);
  jumpToPath(main.slice(0, plyIdx));
});

// --- Eval Bar & Kibitzer Rendering ---
function whitePovScore(score) {
  if (!score) return null;
  const sign = chess.turn === 'w' ? 1 : -1;
  if (score.type === 'cp') return { type: 'cp', value: score.value * sign };
  if (score.type === 'mate') return { type: 'mate', value: score.value * sign };
  return null;
}

function formatScore(sc) {
  if (!sc) return '—';
  if (sc.type === 'mate') return sc.value > 0 ? `+M${sc.value}` : `-M${Math.abs(sc.value)}`;
  const p = sc.value / 100;
  return (p >= 0 ? '+' : '') + p.toFixed(2);
}

function formatNps(nps) {
  if (!nps) return '— n/s';
  if (nps >= 1_000_000) return `${(nps / 1_000_000).toFixed(2)}M n/s`;
  if (nps >= 1_000) return `${(nps / 1_000).toFixed(1)}k n/s`;
  return `${nps} n/s`;
}

function updateEvalBar(sc) {
  if (!sc) return;
  let pct = 50;
  if (sc.type === 'mate') pct = sc.value > 0 ? 98 : 2;
  else pct = 50 + 48 * Math.tanh(sc.value / 450);
  $('meterFill').style.height = `${pct.toFixed(1)}%`;
  $('meterScore').textContent = sc.type === 'mate'
    ? (sc.value > 0 ? `M${sc.value}` : `-M${Math.abs(sc.value)}`)
    : (sc.value / 100).toFixed(1);
}

function renderWdl(el, wdl) {
  if (!wdl) { el.hidden = true; return; }
  const isW = chess.turn === 'w';
  const w = (isW ? wdl.win : wdl.loss) / 10;
  const d = wdl.draw / 10;
  const l = (isW ? wdl.loss : wdl.win) / 10;
  el.hidden = false;
  el.innerHTML = `
    <div class="w" style="width:${w}%">${w >= 14 ? Math.round(w) + '%' : ''}</div>
    <div class="d" style="width:${d}%">${d >= 14 ? Math.round(d) + '%' : ''}</div>
    <div class="l" style="width:${l}%">${l >= 14 ? Math.round(l) + '%' : ''}</div>
  `;
}

function renderEnginePane(engineId) {
  const isSf = engineId === 'stockfish';
  const scoreEl = $(isSf ? 'sfScore' : 'lc0Score');
  const metaEl = $(isSf ? 'sfMeta' : 'lc0Meta');
  const wdlEl = $(isSf ? 'sfWdl' : 'lc0Wdl');
  const linesEl = $(isSf ? 'sfLines' : 'lc0Lines');

  const linesObj = engineLines[engineId];
  const keys = Object.keys(linesObj).map(Number).sort((a, b) => a - b);
  if (!keys.length) {
    scoreEl.textContent = '—';
    scoreEl.classList.remove('plus');
    metaEl.textContent = connected ? (analyzePaused ? 'paused' : 'waiting…') : 'offline';
    wdlEl.hidden = true;
    linesEl.innerHTML = `<div class="empty">${connected ? 'Start or resume analysis to stream live lines.' : 'Connect to chess-cloud-bridge to see live analysis.'}</div>`;
    return;
  }

  const top = linesObj[keys[0]];
  const topSc = whitePovScore(top.score);
  scoreEl.textContent = formatScore(topSc);
  scoreEl.classList.toggle('plus', topSc && ((topSc.type === 'cp' && topSc.value > 25) || (topSc.type === 'mate' && topSc.value > 0)));
  metaEl.textContent = `d${top.depth ?? '?'} · ${formatNps(top.nps)}`;
  renderWdl(wdlEl, top.wdl);

  // Store eval on current node for Eval Graph (prefer Stockfish, fallback Lc0)
  if (isSf || !engineLines.stockfish[1]) {
    updateEvalBar(topSc);
    const cur = currentNode();
    if (cur && topSc) {
      if (topSc.type === 'cp') { cur.evalCp = topSc.value; cur.evalMate = null; }
      else { cur.evalMate = topSc.value; cur.evalCp = null; }
      renderEvalGraph();
    }
  }

  const frag = document.createDocumentFragment();
  for (const k of keys) {
    const info = linesObj[k];
    const sc = whitePovScore(info.score);
    const sanList = chess.pvToSan(info.pv || [], 10);
    const row = document.createElement('button');
    row.type = 'button';
    row.className = 'pv-row';
    const scClass = sc && ((sc.type === 'cp' && sc.value > 20) || (sc.type === 'mate' && sc.value > 0))
      ? 'plus' : (sc && ((sc.type === 'cp' && sc.value < -20) || (sc.type === 'mate' && sc.value < 0)) ? 'neg' : '');
    const first = sanList[0] || '';
    const rest = sanList.slice(1).join(' ');
    row.innerHTML = `<span class="pv-score ${scClass}">${formatScore(sc)}</span><span class="pv-first">${first}</span> ${rest}`;
    row.title = 'Click to play first move · Shift+Click to play 3 moves';
    row.onclick = e => {
      if (!info.pv?.length) return;
      const count = e.shiftKey ? Math.min(3, info.pv.length) : 1;
      for (let i = 0; i < count; i++) playMove(info.pv[i]);
    };
    frag.append(row);
  }
  linesEl.replaceChildren(frag);
  renderEngineArrows();
}

// --- Opening Tree & Matching Games (Phase 3 ready) ---
async function loadDatabase() {
  const fen4 = chess.fen().split(' ').slice(0, 4).join(' ');
  const include = Object.entries(dbFilters).filter(([, v]) => v === 'include').map(([k]) => k).join(',');
  const exclude = Object.entries(dbFilters).filter(([, v]) => v === 'exclude').map(([k]) => k).join(',');
  const minElo = $('filterElo').value || 0;
  const minYear = $('filterYear').value || 0;

  try {
    const res = await fetch(
      `${bridgeBaseUrl()}/api/db/lookup?fen=${encodeURIComponent(chess.fen())}&include=${include}&exclude=${exclude}&min_elo=${minElo}&min_year=${minYear}`,
      { headers: authHeaders() }
    );
    if (res.ok) {
      const data = await res.json();
      $('dbStatusBadge').textContent = `${(data.total_games || 0).toLocaleString()} games`;
      $('dbStatusBadge').classList.add('live');
      renderDbResults(data.moves || [], data.games || []);
      return;
    }
  } catch {
    // Phase 3 endpoint not connected yet; show starter opening book fallback
  }

  $('dbStatusBadge').textContent = 'Starter Book (Phase 3 Ready)';
  $('dbStatusBadge').classList.remove('live');
  const starter = STARTER_BOOK[fen4] || [];
  renderDbResults(starter, []);
}

function renderDbResults(moves, games) {
  const treeEl = $('openingTree');
  if (!moves.length) {
    treeEl.innerHTML = '<div class="empty">No tree moves for this position yet. Connect the Phase 3 12M-game PGN index for instant sub-50ms lookups across all positions.</div>';
  } else {
    const frag = document.createDocumentFragment();
    for (const m of moves) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'db-move';
      const cnt = m.games >= 1_000_000 ? `${(m.games / 1_000_000).toFixed(1)}M`
        : m.games >= 1_000 ? `${(m.games / 1_000).toFixed(1)}k` : String(m.games);
      btn.innerHTML = `
        <span class="db-san">${m.san}</span>
        <span class="db-cnt">${cnt}</span>
        <div class="wdl-bar">
          <div class="w" style="width:${m.w}%"></div>
          <div class="d" style="width:${m.d}%"></div>
          <div class="l" style="width:${m.l}%"></div>
        </div>
        <span class="db-elo">${m.elo || '—'}</span>
      `;
      btn.onclick = () => playMove(m.uci || m.san);
      frag.append(btn);
    }
    treeEl.replaceChildren(frag);
  }

  const gamesEl = $('matchingGames');
  if (!games.length) {
    gamesEl.innerHTML = '<div class="empty">Matching games will appear here once Phase 3 (12M-game PGN index + TWIC updater) is attached.</div>';
  } else {
    const frag = document.createDocumentFragment();
    for (const g of games) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'db-game';
      btn.innerHTML = `
        <div class="db-game-top">
          <span>${g.white} (${g.white_elo || '?'}) – ${g.black} (${g.black_elo || '?'})</span>
          <span class="db-game-res">${g.result}</span>
        </div>
        <div class="db-game-meta">${g.event || ''} · ${g.year || ''} · ${g.category || ''}</div>
      `;
      if (g.pgn) btn.onclick = () => importPgnText(g.pgn, '');
      frag.append(btn);
    }
    gamesEl.replaceChildren(frag);
  }
}

// --- Bridge WebSocket & Session Timer ---
function updateConnectionUi(isConnected, label = null) {
  connected = isConnected;
  $('connLed').className = 'led ' + (isConnected ? 'ok' : 'err');
  $('connLabel').textContent = label || (isConnected ? 'Connected' : 'Disconnected');
}

function renderSessionTimer() {
  const strip = $('sessionStrip');
  const label = $('timerLabel');
  const toggleBtn = $('timerToggleBtn');
  if (!connected) {
    strip.classList.remove('warning');
    label.textContent = 'Auto-off: offline';
    $('warningBanner').hidden = true;
    return;
  }
  if (!timerState.enabled) {
    strip.classList.remove('warning');
    label.textContent = 'Manual shutdown';
    toggleBtn.textContent = 'Arm 60m';
    $('warningBanner').hidden = true;
    return;
  }
  const rem = Math.max(0, timerState.remaining_seconds ?? 0);
  const mins = Math.floor(rem / 60);
  const secs = rem % 60;
  label.textContent = `Auto-off: ${mins}m ${String(secs).padStart(2, '0')}s`;
  toggleBtn.textContent = 'Manual';
  const warn = timerState.warning_active || rem <= 300;
  strip.classList.toggle('warning', warn);
  $('warningBanner').hidden = !warn;
  if (warn) {
    $('warningText').textContent = `Cloud instance will auto-shut down in ${mins}m ${String(secs).padStart(2, '0')}s!`;
  }
}

function applyBridgeStatus(st) {
  bridgeStatus = st;
  $('sfName').textContent = st.stockfish?.name || 'Stockfish (CPU)';
  $('sfLed').className = 'led ' + (st.stockfish?.available ? (st.stockfish.running ? 'running' : 'warn') : 'err');
  $('lc0Name').textContent = st.lc0?.name || 'Lc0 BT4 (GPU)';
  $('lc0Led').className = 'led ' + (st.lc0?.available ? (st.lc0.running ? 'running' : 'warn') : 'err');

  if (st.lc0_contempt) highlightContempt(st.lc0_contempt.id);
  if (st.session_timer) {
    timerState = { ...st.session_timer };
    renderSessionTimer();
  }
}

function highlightContempt(profileId) {
  for (const b of document.querySelectorAll('#contemptBar .cbtn[data-preset]')) {
    b.classList.toggle('active', b.dataset.preset === profileId);
  }
  $('customContemptBtn').classList.toggle('active', profileId === 'custom');
}

function connectBridge() {
  clearTimeout(wsReconnectTimer);
  if (ws) { try { ws.close(); } catch {} ws = null; }

  const base = bridgeBaseUrl();
  const wsBase = base.replace(/^https:/, 'wss:').replace(/^http:/, 'ws:');
  const url = cfg.bridgeToken ? `${wsBase}/ws?token=${encodeURIComponent(cfg.bridgeToken)}` : `${wsBase}/ws`;

  updateConnectionUi(false, 'Connecting…');
  try {
    ws = new WebSocket(url);
  } catch {
    updateConnectionUi(false, 'Disconnected');
    return;
  }

  ws.onopen = () => {
    updateConnectionUi(true, 'Connected');
    if (!analyzePaused) scheduleAnalyze();
  };

  ws.onmessage = e => {
    let evt;
    try { evt = JSON.parse(e.data); } catch { return; }
    switch (evt.event) {
      case 'status_snapshot':
        applyBridgeStatus(evt.status);
        break;
      case 'engine_info':
        engineLines[evt.engine][evt.info.multipv || 1] = evt.info;
        renderEnginePane(evt.engine);
        break;
      case 'contempt_updated':
        highlightContempt(evt.profile.id);
        toast(`Lc0 Contempt → ${evt.profile.label}`);
        break;
      case 'session_warning':
        timerState.enabled = true;
        timerState.remaining_seconds = evt.remaining_seconds;
        timerState.warning_active = true;
        renderSessionTimer();
        break;
      case 'session_extended':
        timerState = { ...evt.timer };
        renderSessionTimer();
        toast(timerState.enabled ? 'Auto-shutdown timer updated' : 'Switched to manual shutdown mode');
        break;
      case 'shutting_down':
        toast(`Cloud instance shutting down: ${evt.reason}`);
        updateConnectionUi(false, 'Shut down');
        break;
      case 'error':
        toast(`Engine error: ${evt.message}`);
        break;
    }
  };

  ws.onclose = () => {
    updateConnectionUi(false, 'Reconnecting…');
    wsReconnectTimer = setTimeout(connectBridge, 3500);
  };
}

function scheduleAnalyze() {
  engineLines = { stockfish: {}, lc0: {} };
  renderEnginePane('stockfish');
  renderEnginePane('lc0');
  if (!connected || analyzePaused) return;
  clearTimeout(analyzeDebounce);
  analyzeDebounce = setTimeout(async () => {
    try {
      const st = await bridgeFetch('/analyze', {
        method: 'POST',
        body: JSON.stringify({
          fen: startFen === Chess.START_FEN ? 'startpos' : startFen,
          moves: currentMovesUci(),
          multipv: cfg.multipv,
        }),
      });
      applyBridgeStatus(st);
    } catch {
      // Ignore transient disconnects
    }
  }, 80);
}

// --- PGN Import / Export / Share ---
function importPgnText(pgnText, fenText) {
  const fen = (fenText || '').trim() || Study.extractFenHeader(pgnText) || Chess.START_FEN;
  const testChess = new Chess(fen); // validates FEN
  const paths = Study.paths(pgnText || '');
  const nextStudy = new Study();
  let mainPath = [];

  for (let pIdx = 0; pIdx < paths.length; pIdx++) {
    const sim = new Chess(fen);
    const moves = [], labels = [];
    for (const tok of paths[pIdx]) {
      const res = sim.play(tok);
      moves.push(res.uci);
      labels.push(res.san);
    }
    const added = nextStudy.add({ moves, labels });
    if (pIdx === 0) mainPath = added;
  }

  startFen = testChess.fen();
  study = nextStudy;
  study.select(mainPath);
  cursor = mainPath.length;
  selected = null;
  shapes = [];
  rebuildPosition();
  saveLocalStudy();
  renderAll();
  scheduleAnalyze();
  loadDatabase();
}

function renderAll() {
  renderBoard();
  renderNotation();
  renderEnginePane('stockfish');
  renderEnginePane('lc0');
  renderSessionTimer();
}

// --- Event Listeners ---
$('flipBtn').onclick = () => { flipped = !flipped; renderBoard(); };
$('copyFenBtn').onclick = () => copyText(chess.fen(), 'Copied FEN');
$('firstBtn').onclick = () => go(0);
$('prevBtn').onclick = () => go(cursor - 1);
$('nextBtn').onclick = () => go(cursor + 1);
$('lastBtn').onclick = () => go(study.line.length);

$('smallerBtn').onclick = () => { cfg.fontSize = Math.max(11, cfg.fontSize - 1); writeJSON(STORAGE_CFG, cfg); renderNotation(); };
$('biggerBtn').onclick = () => { cfg.fontSize = Math.min(22, cfg.fontSize + 1); writeJSON(STORAGE_CFG, cfg); renderNotation(); };

$('promoteVarBtn').onclick = () => { if (study.promoteOne(cursor)) { saveLocalStudy(); renderNotation(); } };
$('makeMainBtn').onclick = () => { study.promote(cursor); saveLocalStudy(); renderNotation(); };
$('deleteLineBtn').onclick = () => {
  const kept = study.deleteLine(cursor);
  if (kept) {
    cursor = kept.length;
    rebuildPosition();
    saveLocalStudy();
    renderAll();
    scheduleAnalyze();
  }
};

$('copyPgnBtn').onclick = () => copyText(study.pgnDocument('chess-cloud Analysis', startFen), 'Copied PGN');
$('sharePgnBtn').onclick = async () => {
  const pgn = study.pgnDocument('chess-cloud Analysis', startFen);
  if (navigator.share) {
    try { await navigator.share({ title: 'chess-cloud PGN', text: pgn }); return; } catch {}
  }
  copyText(pgn, 'Copied PGN for sharing');
};
$('downloadPgnBtn').onclick = () => {
  const pgn = study.pgnDocument('chess-cloud Analysis', startFen);
  const blob = new Blob([pgn], { type: 'application/x-chess-pgn' });
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = `chess-cloud-${new Date().toISOString().slice(0, 10)}.pgn`;
  a.click();
  URL.revokeObjectURL(a.href);
};

$('newBtn').onclick = () => {
  startFen = Chess.START_FEN;
  study = new Study();
  cursor = 0;
  selected = null;
  shapes = [];
  rebuildPosition();
  saveLocalStudy();
  renderAll();
  scheduleAnalyze();
  loadDatabase();
};

// NAG buttons & comment form
for (const b of document.querySelectorAll('.nags button')) {
  b.onclick = () => {
    const node = currentNode();
    if (!node) return;
    node.nag = node.nag === b.dataset.nag ? '' : b.dataset.nag;
    saveLocalStudy();
    renderNotation();
  };
}
$('commentForm').onsubmit = e => {
  e.preventDefault();
  const node = currentNode();
  if (!node) return;
  node.comment = $('commentInput').value.trim();
  saveLocalStudy();
  renderNotation();
  $('commentInput').blur();
};

// Dual engine controls
$('multipvVal').textContent = String(cfg.multipv);
$('linesMinus').onclick = () => {
  cfg.multipv = Math.max(1, cfg.multipv - 1);
  $('multipvVal').textContent = String(cfg.multipv);
  writeJSON(STORAGE_CFG, cfg);
  scheduleAnalyze();
};
$('linesPlus').onclick = () => {
  cfg.multipv = Math.min(6, cfg.multipv + 1);
  $('multipvVal').textContent = String(cfg.multipv);
  writeJSON(STORAGE_CFG, cfg);
  scheduleAnalyze();
};
$('analyzeToggleBtn').onclick = async () => {
  analyzePaused = !analyzePaused;
  $('analyzeToggleText').textContent = analyzePaused ? 'Paused' : 'Running';
  $('analyzeToggleBtn').querySelector('use').setAttribute('href', analyzePaused ? '#play' : '#pause');
  if (analyzePaused) {
    try { await bridgeFetch('/stop', { method: 'POST' }); } catch {}
  } else {
    scheduleAnalyze();
  }
};

// 1-click Lc0 Contempt profile switching
for (const b of document.querySelectorAll('#contemptBar .cbtn[data-preset]')) {
  b.onclick = async () => {
    const preset = b.dataset.preset;
    highlightContempt(preset);
    if (!connected) { toast('Connect to bridge to apply Contempt profile'); return; }
    try {
      await bridgeFetch('/lc0/contempt', { method: 'POST', body: JSON.stringify({ preset }) });
    } catch (err) {
      toast(`Failed to set contempt: ${err.message}`);
    }
  };
}
$('customContemptBtn').onclick = () => $('contemptDialog').showModal();
$('contemptForm').onsubmit = async e => {
  e.preventDefault();
  try {
    await bridgeFetch('/lc0/contempt', {
      method: 'POST',
      body: JSON.stringify({
        contempt_mode: $('cMode').value,
        wdl_calibration_elo: Number($('cElo').value),
        contempt: Number($('cVal').value),
        wdl_eval_objectivity: Number($('cObj').value),
        draw_score: Number($('cDraw').value),
      }),
    });
    $('contemptDialog').close();
  } catch (err) {
    toast(`Failed: ${err.message}`);
  }
};

// Session timer controls
async function extendSession() {
  try {
    const t = await bridgeFetch('/session/extend', { method: 'POST', body: JSON.stringify({ minutes: 60 }) });
    timerState = { ...t };
    renderSessionTimer();
  } catch (err) { toast(`Extend failed: ${err.message}`); }
}
async function toggleManualMode() {
  const enable = !timerState.enabled;
  try {
    const t = await bridgeFetch('/session/timer', { method: 'POST', body: JSON.stringify({ enabled: enable, minutes: 60 }) });
    timerState = { ...t };
    renderSessionTimer();
  } catch (err) { toast(`Timer update failed: ${err.message}`); }
}
async function requestShutdown() {
  if (!window.confirm('Shut down the cloud engine instance now?')) return;
  try {
    await bridgeFetch('/shutdown', { method: 'POST', body: JSON.stringify({ destroy_vast_instance: true }) });
    toast('Shutdown requested.');
  } catch (err) { toast(`Shutdown failed: ${err.message}`); }
}
$('extendBtn').onclick = extendSession;
$('warnExtendBtn').onclick = extendSession;
$('timerToggleBtn').onclick = toggleManualMode;
$('warnManualBtn').onclick = async () => {
  try {
    const t = await bridgeFetch('/session/timer', { method: 'POST', body: JSON.stringify({ enabled: false }) });
    timerState = { ...t };
    renderSessionTimer();
  } catch (err) { toast(`Failed: ${err.message}`); }
};
$('shutdownBtn').onclick = requestShutdown;
$('warnShutdownBtn').onclick = requestShutdown;

// Database filter chips (cycle include -> exclude -> include)
for (const chip of document.querySelectorAll('#dbFilters .chip')) {
  chip.onclick = () => {
    const cat = chip.dataset.cat;
    dbFilters[cat] = dbFilters[cat] === 'include' ? 'exclude' : 'include';
    chip.classList.toggle('active', dbFilters[cat] === 'include');
    chip.classList.toggle('excluded', dbFilters[cat] === 'exclude');
    loadDatabase();
  };
}
$('filterElo').onchange = loadDatabase;
$('filterYear').onchange = loadDatabase;

// Dialogs
for (const btn of document.querySelectorAll('[data-close]')) {
  btn.onclick = () => btn.closest('dialog')?.close();
}
$('importBtn').onclick = () => {
  $('importError').textContent = '';
  $('importDialog').showModal();
};
$('importForm').onsubmit = e => {
  e.preventDefault();
  try {
    importPgnText($('importPgn').value, $('importFen').value);
    $('importDialog').close();
    toast('Loaded position');
  } catch (err) {
    $('importError').textContent = err.message;
  }
};

$('connBtn').onclick = () => {
  $('bridgeUrlInput').value = cfg.bridgeUrl || '';
  $('bridgeTokenInput').value = cfg.bridgeToken || '';
  $('connDialog').showModal();
};
$('connForm').onsubmit = e => {
  e.preventDefault();
  cfg.bridgeUrl = $('bridgeUrlInput').value.trim();
  cfg.bridgeToken = $('bridgeTokenInput').value.trim();
  writeJSON(STORAGE_CFG, cfg);
  $('connDialog').close();
  connectBridge();
};

// Mobile tab switcher
for (const tab of document.querySelectorAll('.mtab')) {
  tab.onclick = () => {
    const pane = tab.dataset.pane;
    for (const t of document.querySelectorAll('.mtab')) {
      const on = t === tab;
      t.classList.toggle('active', on);
      t.setAttribute('aria-selected', String(on));
    }
    for (const q of document.querySelectorAll('.quad[data-mobile-pane]')) {
      q.classList.toggle('active-mobile', q.dataset.mobilePane === pane);
    }
  };
}

// Keyboard shortcuts
document.addEventListener('keydown', e => {
  if (e.target.matches('input, textarea, select')) return;
  if (e.key === 'ArrowLeft') { e.preventDefault(); go(cursor - 1); }
  else if (e.key === 'ArrowRight') { e.preventDefault(); go(cursor + 1); }
  else if (e.key === 'Home') { e.preventDefault(); go(0); }
  else if (e.key === 'End') { e.preventDefault(); go(study.line.length); }
  else if (e.key.toLowerCase() === 'f') { flipped = !flipped; renderBoard(); }
  else if (e.key.toLowerCase() === 'c' && currentNode()) { e.preventDefault(); $('commentInput').focus(); }
});

// 1-second local countdown ticker
timerTick = setInterval(() => {
  if (connected && timerState.enabled && typeof timerState.remaining_seconds === 'number' && timerState.remaining_seconds > 0) {
    timerState.remaining_seconds -= 1;
    renderSessionTimer();
  }
}, 1000);

// --- Boot ---
restoreLocalStudy();
renderAll();
loadDatabase();
connectBridge();
