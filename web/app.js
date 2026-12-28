'use strict';

const $ = id => document.getElementById(id);
const FILES = 'abcdefgh';
const STORAGE_STUDY = 'chess-cloud-study-v1';
const STORAGE_BOARDS = 'chess-cloud-boards-v1';
const STORAGE_CFG = 'chess-cloud-cfg-v1';

const glyph = p =>
  `<svg aria-hidden="true" class="piece ${p === p.toLowerCase() ? 'black' : 'white'}" viewBox="0 0 80 80"><use href="/pieces.svg#${p.toLowerCase()}"/></svg>`;

const readJSON = k => { try { return JSON.parse(localStorage.getItem(k)) || {}; } catch { return {}; } };
const writeJSON = (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch {} };

// --- Core State ---
let cfg = Object.assign({
  bridgeUrl: '',
  cloudUrl: 'http://127.0.0.1:8788',
  engineSource: 'local', // 'local' | 'cloud'
  bridgeToken: '',
  fontSize: 14,
  multipv: 3,
  sfMultipv: 3,
  lc0Multipv: 3,
  sfThreads: 8,
  sfHash: 1024,
  lc0Threads: 2,
  sfEnabled: true,
  lc0Enabled: true,
  sfVisible: true,
  lc0Visible: true,
  boardTheme: 'wood',
  splitV: 46,
  splitHL: 62,
  splitHR: 56,
  splitEng: 50,
  showDb: true,
  showNotation: true,
  showEngines: true,
}, readJSON(STORAGE_CFG));
let boards = [];
let activeBoardId = null;
let boardSeq = 1;
let frozenDbFen = null; // When set, DB lookups stay locked to this position
let tempBoardBackup = null; // Snapshot of original board when previewing DB games in-place
let activeEngParamsTarget = 'stockfish';
let setupFenDirty = false;
let activeMyWorkPath = null;
let myWorkSelected = new Set();
let myWorkCollapsed = new Set();
let myWorkFolders = [];
let varPopupState = null; // { parent, children, selIdx }
let dbmSelectedGame = null;
let dbmActiveSource = 'baza'; // 'baza' or MyWork file path
let miniGameMoves = []; // [{ san, fen }]
let miniCursor = 0;
let activeGameHeaders = {
  white: '', black: '', whiteElo: '', blackElo: '', event: '', site: '',
  date: '', round: '?', eco: '', result: '*', annotator: '',
};
let activeDbFilter = { white: '', black: '', event: '', eco: '', result: 'any', minElo: 2400, minYear: 0, maxYear: 0, sort: 'relevance' };
let setupPieces = {};
let setupTool = 'P'; // piece char or 'erase'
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

// --- Database Filter State (Default: Elite ≥2400, Human/Rapid/ICCF, Online & Blitz & Engine off, FICS always removed) ---
let dbFilters = {
  human: 'include',
  engine: 'exclude',
  blitz: 'exclude',
  rapid: 'include',
  iccf: 'include',
  online: 'exclude',
};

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

function localBaseUrl() {
  if (location.protocol === 'http:' || location.protocol === 'https:') return location.origin;
  return 'http://127.0.0.1:8787';
}

function isCloudMode() {
  return cfg.engineSource === 'cloud';
}

function bridgeBaseUrl() {
  if (isCloudMode()) {
    const u = (cfg.cloudUrl || cfg.bridgeUrl || 'http://127.0.0.1:8788').trim().replace(/\/+$/, '');
    return u || 'http://127.0.0.1:8788';
  }
  return localBaseUrl();
}

function authHeaders(extra = {}) {
  const h = { ...extra };
  if (cfg.bridgeToken) h['Authorization'] = `Bearer ${cfg.bridgeToken}`;
  return h;
}

async function bridgeFetch(path, options = {}) {
  // Keep 17M DB & MyWork requests on the local host so you can pair local DB with remote Vast.ai GPU engines!
  const isLocalData = path.startsWith('/api/db/') || path.startsWith('/api/mywork/');
  const base = isLocalData ? localBaseUrl() : bridgeBaseUrl();
  const res = await fetch(`${base}${path}`, {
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

function shortSurname(name) {
  if (!name) return '';
  const cleaned = name.trim();
  if (!cleaned || cleaned === '?') return '';
  return cleaned.split(',')[0].trim();
}

function autoBoardTitle(hdrs, myworkPath, fallback) {
  const w = shortSurname(hdrs?.white);
  const b = shortSurname(hdrs?.black);
  if (w && b) return `${w} – ${b}`;
  if (w) return w;
  if (myworkPath) return myworkPath.split('/').pop().replace(/\.pgn$/i, '');
  if (hdrs?.event && hdrs.event !== 'Analysis' && hdrs.event !== 'chess-cloud Analysis') return hdrs.event;
  return fallback;
}

function snapshotActiveBoard() {
  const cur = boards.find(b => b.id === activeBoardId);
  if (!cur) return;
  cur.startFen = startFen;
  cur.root = study.root;
  cur.lineMoves = study.line.map(n => n.move);
  cur.cursor = cursor;
  cur.flipped = flipped;
  cur.activeMyWorkPath = activeMyWorkPath;
  cur.headers = { ...activeGameHeaders };
}

function persistBoards() {
  snapshotActiveBoard();
  writeJSON(STORAGE_BOARDS, {
    activeBoardId,
    boardSeq,
    boards,
  });
}

function renderBoardsBar() {
  const list = $('boardsList');
  if (!list) return;
  const frag = document.createDocumentFragment();
  for (const b of boards) {
    const tab = document.createElement('div');
    tab.className = 'board-tab' + (b.id === activeBoardId ? ' active' : '');
    tab.role = 'tab';
    tab.title = b.title;
    const label = document.createElement('span');
    label.className = 'board-tab-title';
    label.textContent = b.title;
    tab.append(label);

    if (boards.length > 1) {
      const close = document.createElement('button');
      close.type = 'button';
      close.className = 'board-tab-close';
      close.textContent = '✕';
      close.title = `Close ${b.title}`;
      close.onclick = e => {
        e.stopPropagation();
        closeBoardTab(b.id);
      };
      tab.append(close);
    }

    tab.onclick = () => switchToBoard(b.id);
    tab.oncontextmenu = e => {
      showContextMenu(e, [
        { label: '✎ Rename Board', action: () => {
          const n = window.prompt('Board name:', b.title);
          if (n && n.trim()) { b.title = n.trim(); b.customTitle = true; persistBoards(); renderBoardsBar(); }
        } },
        { label: '⧉ Duplicate Board', action: () => {
          snapshotActiveBoard();
          const copy = JSON.parse(JSON.stringify(b));
          copy.id = `b-${Date.now()}-${boardSeq++}`;
          copy.title = `${b.title} (copy)`;
          boards.push(copy);
          switchToBoard(copy.id);
        } },
        'sep',
        { label: '✕ Close Board', danger: true, disabled: boards.length <= 1, action: () => closeBoardTab(b.id) },
        { label: '✕ Close Other Boards', danger: true, disabled: boards.length <= 1, action: () => {
          boards = boards.filter(x => x.id === b.id);
          switchToBoard(b.id);
        } },
      ]);
    };
    frag.append(tab);
  }
  list.replaceChildren(frag);
}

function switchToBoard(id) {
  if (id === activeBoardId && boards.some(b => b.id === id)) {
    renderBoardsBar();
    return;
  }
  snapshotActiveBoard();
  const target = boards.find(b => b.id === id);
  if (!target) return;
  activeBoardId = target.id;
  startFen = target.startFen || Chess.START_FEN;
  study = new Study(target.root || undefined);
  let node = study.root;
  const path = [];
  for (const mv of target.lineMoves || []) {
    const child = node.children.find(c => c.move === mv);
    if (!child) break;
    path.push(child);
    node = child;
  }
  study.select(path);
  cursor = Math.min(target.cursor || 0, study.line.length);
  flipped = !!target.flipped;
  activeGameHeaders = Object.assign(
    { white: '', black: '', whiteElo: '', blackElo: '', event: '', site: '', date: '', round: '?', eco: '', result: '*', annotator: '' },
    target.headers || {}
  );
  setActiveMyWorkFile(target.activeMyWorkPath || null);
  selected = null;
  shapes = [];
  rebuildPosition();
  persistBoards();
  renderBoardsBar();
  renderAll();
  scheduleAnalyze();
  loadDatabase();
}

function createNewBoardTab(title = null, switchNow = true) {
  snapshotActiveBoard();
  const num = boardSeq++;
  const b = {
    id: `b-${Date.now()}-${num}`,
    title: title || `Board ${num}`,
    customTitle: false,
    startFen: Chess.START_FEN,
    root: { move: null, san: null, children: [] },
    lineMoves: [],
    cursor: 0,
    flipped: false,
    activeMyWorkPath: null,
    headers: {},
  };
  boards.push(b);
  if (switchNow) switchToBoard(b.id);
  else { persistBoards(); renderBoardsBar(); }
  return b;
}

function closeBoardTab(id) {
  if (boards.length <= 1) return;
  const idx = boards.findIndex(b => b.id === id);
  if (idx < 0) return;
  boards.splice(idx, 1);
  if (activeBoardId === id) {
    const next = boards[Math.max(0, idx - 1)] || boards[0];
    activeBoardId = null;
    switchToBoard(next.id);
  } else {
    persistBoards();
    renderBoardsBar();
  }
}

function openGameInTab(pgnText, myworkPath = null, fallbackLabel = null, targetCursor = null) {
  const isCurrentBlank = study.line.length === 0 && !activeMyWorkPath && !activeGameHeaders.white && !activeGameHeaders.black;
  if (!isCurrentBlank) {
    createNewBoardTab(fallbackLabel || 'Game', true);
  }
  importPgnText(pgnText, '', targetCursor);
  setActiveMyWorkFile(myworkPath);
  const cur = boards.find(b => b.id === activeBoardId);
  if (cur && !cur.customTitle) {
    cur.title = autoBoardTitle(activeGameHeaders, myworkPath, fallbackLabel || cur.title);
  }
  persistBoards();
  renderBoardsBar();
}

function saveLocalStudy() {
  writeJSON(STORAGE_STUDY, {
    startFen,
    root: study.root,
    lineMoves: study.line.map(n => n.move),
    cursor,
  });
  persistBoards();
}

function restoreLocalStudy() {
  const savedBoards = readJSON(STORAGE_BOARDS);
  if (savedBoards && Array.isArray(savedBoards.boards) && savedBoards.boards.length) {
    boards = savedBoards.boards;
    boardSeq = savedBoards.boardSeq || (boards.length + 1);
    const targetId = boards.some(b => b.id === savedBoards.activeBoardId) ? savedBoards.activeBoardId : boards[0].id;
    activeBoardId = null;
    switchToBoard(targetId);
    return;
  }
  const saved = readJSON(STORAGE_STUDY);
  const initial = createNewBoardTab('Board 1', false);
  if (saved && saved.root) {
    initial.startFen = saved.startFen || Chess.START_FEN;
    initial.root = saved.root;
    initial.lineMoves = saved.lineMoves || [];
    initial.cursor = saved.cursor || 0;
  }
  activeBoardId = null;
  switchToBoard(initial.id);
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
  for (let rIdx = 0; rIdx < ranks.length; rIdx++) {
    const rank = ranks[rIdx];
    for (let fIdx = 0; fIdx < order.length; fIdx++) {
      const file = order[fIdx];
      const sq = file + rank;
      const p = pieces[sq];
      const dark = (FILES.indexOf(file) + rank) % 2 === 1;
      const isLast = lastUci && (lastUci.slice(0, 2) === sq || lastUci.slice(2, 4) === sq);
      const isChecked = inCheck && p === (turn === 'w' ? 'K' : 'k');
      const cell = document.createElement('button');
      cell.type = 'button';
      cell.className = ['square', dark ? 'dark' : '', isLast ? 'last' : '', isChecked ? 'check' : ''].filter(Boolean).join(' ');
      cell.dataset.square = sq;
      let html = '';
      if (fIdx === 0) html += `<span class="coord-rank">${rank}</span>`;
      if (rIdx === 7) html += `<span class="coord-file">${file}</span>`;
      if (p) html += glyph(p);
      cell.innerHTML = html;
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
  if (!svg) return;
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

if ($('evalGraph')) $('evalGraph').addEventListener('click', e => {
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
  const depthEl = $(isSf ? 'sfDepth' : 'lc0Depth');
  const metaEl = $(isSf ? 'sfMeta' : 'lc0Meta');
  const wdlEl = $(isSf ? 'sfWdl' : 'lc0Wdl');
  const linesEl = $(isSf ? 'sfLines' : 'lc0Lines');

  const linesObj = engineLines[engineId];
  const keys = Object.keys(linesObj).map(Number).sort((a, b) => a - b);
  if (!keys.length) {
    scoreEl.textContent = '—';
    scoreEl.classList.remove('plus');
    if (depthEl) depthEl.textContent = 'Depth=—';
    const isEnabled = isSf ? cfg.sfEnabled !== false : cfg.lc0Enabled !== false;
    metaEl.textContent = !connected ? 'offline' : (!isEnabled || analyzePaused ? 'stopped' : 'waiting…');
    wdlEl.hidden = true;
    linesEl.innerHTML = `<div class="empty">${!connected ? 'Connect to chess-cloud-bridge to see live analysis.' : (!isEnabled ? `${isSf ? 'Stockfish' : 'Lc0'} is switched off.` : 'Start or resume analysis to stream live lines.')}</div>`;
    return;
  }

  const top = linesObj[keys[0]];
  const topSc = whitePovScore(top.score);
  scoreEl.textContent = formatScore(topSc);
  scoreEl.classList.toggle('plus', topSc && ((topSc.type === 'cp' && topSc.value > 25) || (topSc.type === 'mate' && topSc.value > 0)));
  const dStr = top.seldepth ? `Depth=${top.depth ?? '?'}/${top.seldepth}` : `Depth=${top.depth ?? '?'}`;
  if (depthEl) depthEl.textContent = dStr;
  metaEl.textContent = formatNps(top.nps);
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

function formatPvWithNumbers(sanList) {
  if (!sanList || !sanList.length) return [];
  let moveNo = chess.fullmove || 1;
  let turn = chess.turn || 'w';
  const out = [];
  for (let i = 0; i < sanList.length; i++) {
    const san = sanList[i];
    if (turn === 'w') {
      out.push(`${moveNo}. ${san}`);
      turn = 'b';
    } else {
      out.push(i === 0 ? `${moveNo}... ${san}` : san);
      turn = 'w';
      moveNo++;
    }
  }
  return out;
}

function insertPvIntoNotation(pvUci, maxMoves = 10) {
  if (!pvUci || !pvUci.length) return;
  const sim = new Chess(chess.fen());
  const prefix = study.line.slice(0, cursor);
  let parent = prefix.at(-1) || study.root;
  const added = [];
  for (const uci of pvUci.slice(0, maxMoves)) {
    try {
      const res = sim.play(uci);
      let child = parent.children.find(c => c.move === res.uci);
      if (!child) {
        child = { move: res.uci, san: res.san, children: [] };
        parent.children.push(child);
      }
      added.push(child);
      parent = child;
    } catch { break; }
  }
  if (added.length) {
    saveLocalStudy();
    renderNotation();
    toast(`Inserted ${added.length}-ply line into notation`);
  }
}

// Universal right-click context menu helper
const genericCtxMenu = $('genericCtxMenu');
function hideGenericCtx() { if (genericCtxMenu) genericCtxMenu.hidden = true; }
function showContextMenu(e, items) {
  if (!genericCtxMenu) return;
  e.preventDefault();
  e.stopPropagation();
  genericCtxMenu.innerHTML = '';
  for (const it of items) {
    if (it === 'sep') {
      const sep = document.createElement('div');
      sep.className = 'ctx-sep';
      genericCtxMenu.append(sep);
      continue;
    }
    const b = document.createElement('button');
    b.type = 'button';
    b.textContent = it.label;
    if (it.danger) b.className = 'ctx-danger';
    if (it.disabled) b.disabled = true;
    b.onclick = () => { hideGenericCtx(); it.action(); };
    genericCtxMenu.append(b);
  }
  genericCtxMenu.hidden = false;
  const mw = genericCtxMenu.offsetWidth || 195;
  const mh = genericCtxMenu.offsetHeight || 140;
  genericCtxMenu.style.left = `${Math.max(6, Math.min(e.clientX, window.innerWidth - mw - 8))}px`;
  genericCtxMenu.style.top = `${Math.max(6, Math.min(e.clientY, window.innerHeight - mh - 8))}px`;
}
document.addEventListener('click', e => {
  if (genericCtxMenu && !genericCtxMenu.hidden && !genericCtxMenu.contains(e.target)) hideGenericCtx();
});
document.addEventListener('keydown', e => { if (e.key === 'Escape') hideGenericCtx(); });

  const frag = document.createDocumentFragment();
  for (const k of keys) {
    const info = linesObj[k];
    const sc = whitePovScore(info.score);
    const sanList = chess.pvToSan(info.pv || [], 20);
    const numbered = formatPvWithNumbers(sanList);
    const wrap = document.createElement('div');
    wrap.className = 'pv-row-wrap';
    const row = document.createElement('button');
    row.type = 'button';
    row.className = 'pv-row';
    const scClass = sc && ((sc.type === 'cp' && sc.value > 20) || (sc.type === 'mate' && sc.value > 0))
      ? 'plus' : (sc && ((sc.type === 'cp' && sc.value < -20) || (sc.type === 'mate' && sc.value < 0)) ? 'neg' : '');
    const first = numbered[0] || '';
    const rest = numbered.slice(1).join(' ');
    row.innerHTML = `<span class="pv-num">${k}.</span><span class="pv-score ${scClass}">(${formatScore(sc)}):</span><span class="pv-first">${first}</span> ${rest}`;
    row.title = 'Click: play move · Shift+Click: play 3 moves · Right-click: insert/copy line';
    row.onclick = e => {
      if (!info.pv?.length) return;
      const count = e.shiftKey ? Math.min(3, info.pv.length) : 1;
      for (let i = 0; i < count; i++) playMove(info.pv[i]);
    };
    row.oncontextmenu = e => {
      showContextMenu(e, [
        { label: `▶ Play ${sanList[0] || 'move'}`, action: () => info.pv?.[0] && playMove(info.pv[0]) },
        { label: '⏩ Play 3 Moves', action: () => { for (let i = 0; i < Math.min(3, info.pv?.length || 0); i++) playMove(info.pv[i]); } },
        { label: '＋ Insert Line into Notation', action: () => insertPvIntoNotation(info.pv, 12) },
        'sep',
        { label: '📋 Copy Line', action: () => copyText(`${formatScore(sc)} ${numbered.join(' ')}`, 'Copied engine line') },
      ]);
    };
    const insBtn = document.createElement('button');
    insBtn.type = 'button';
    insBtn.className = 'pv-insert-btn';
    insBtn.textContent = '+';
    insBtn.title = 'Insert engine line into notation';
    insBtn.onclick = () => insertPvIntoNotation(info.pv, 12);
    wrap.append(row, insBtn);
    frag.append(wrap);
  }
  linesEl.replaceChildren(frag);
  renderEngineArrows();
}

function syncTempRestoreUi() {
  const inTemp = !!tempBoardBackup;
  if ($('dbRestoreBtn')) $('dbRestoreBtn').hidden = !inTemp;
  if ($('dbKeepTabBtn')) $('dbKeepTabBtn').hidden = !inTemp;
}

function findMatchingPly(pgnText, targetFen4) {
  if (!targetFen4) return null;
  const start = Study.extractFenHeader(pgnText) || Chess.START_FEN;
  const sim = new Chess(start);
  if (sim.fen().split(' ').slice(0, 4).join(' ') === targetFen4) return 0;
  const main = Study.paths(pgnText || '')[0] || [];
  for (let i = 0; i < main.length; i++) {
    try {
      sim.play(main[i]);
      if (sim.fen().split(' ').slice(0, 4).join(' ') === targetFen4) return i + 1;
    } catch { break; }
  }
  return null;
}

function previewDbGameInTemp(pgnText, label) {
  // Target FEN to land on: frozen DB position if frozen, otherwise current board position
  const targetFen = frozenDbFen || chess.fen();
  const targetFen4 = targetFen.split(' ').slice(0, 4).join(' ');

  // Save original board snapshot the first time we enter temp preview mode
  if (!tempBoardBackup) {
    snapshotActiveBoard();
    const cur = boards.find(b => b.id === activeBoardId);
    if (cur) {
      tempBoardBackup = JSON.parse(JSON.stringify(cur));
    }
  }

  const matchPly = findMatchingPly(pgnText, targetFen4);
  importPgnText(pgnText, '', matchPly !== null ? matchPly : 0);
  setActiveMyWorkFile(null);
  const cur = boards.find(b => b.id === activeBoardId);
  if (cur) {
    cur.title = `👁 ${autoBoardTitle(activeGameHeaders, null, label || 'Preview')}`;
  }
  syncTempRestoreUi();
  renderBoardsBar();
}

function restoreFromTempBoard() {
  if (!tempBoardBackup) return;
  const orig = tempBoardBackup;
  tempBoardBackup = null;
  const idx = boards.findIndex(b => b.id === activeBoardId);
  if (idx >= 0) {
    boards[idx] = orig;
    activeBoardId = null;
    switchToBoard(orig.id);
  }
  syncTempRestoreUi();
  toast('Restored original board');
}

function keepTempAsPermanentTab() {
  if (!tempBoardBackup) return;
  snapshotActiveBoard();
  const cur = boards.find(b => b.id === activeBoardId);
  const orig = tempBoardBackup;
  tempBoardBackup = null;
  if (cur) {
    // Restore original board into its own slot and keep preview as a new tab
    const kept = JSON.parse(JSON.stringify(cur));
    kept.id = `b-${Date.now()}-${boardSeq++}`;
    kept.title = kept.title.replace(/^👁\s*/, '');
    const idx = boards.findIndex(b => b.id === activeBoardId);
    if (idx >= 0) boards[idx] = orig;
    boards.push(kept);
    activeBoardId = null;
    switchToBoard(kept.id);
  }
  syncTempRestoreUi();
  toast('Kept game in its own board tab');
}

// --- Opening Tree & Matching Games (Phase 3 ready) ---
async function loadDatabase(force = false) {
  const queryFen = frozenDbFen || chess.fen();
  if (frozenDbFen && !force && $('openingTree').children.length > 0) {
    return;
  }
  const fen4 = queryFen.split(' ').slice(0, 4).join(' ');
  const include = Object.entries(dbFilters).filter(([, v]) => v === 'include').map(([k]) => k).join(',');
  const exclude = Object.entries(dbFilters).filter(([, v]) => v === 'exclude').map(([k]) => k).join(',');
  const minElo = $('filterElo').value || 0;
  const minYear = $('filterYear').value || 0;

  try {
    const res = await fetch(
      `${localBaseUrl()}/api/db/lookup?fen=${encodeURIComponent(queryFen)}&include=${include}&exclude=${exclude}&min_elo=${minElo}&min_year=${minYear}`,
      { headers: authHeaders() }
    );
    if (res.ok) {
      const data = await res.json();
      const matched = (data.matched_games ?? 0).toLocaleString();
      const total = (data.total_games ?? 0).toLocaleString();
      const ms = typeof data.elapsed_ms === 'number' ? ` · ${data.elapsed_ms.toFixed(1)}ms` : '';
      $('dbStatusBadge').textContent = `${matched} / ${total}${ms}`;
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
    treeEl.innerHTML = '<div class="empty">No tree moves for this position with the current filters.</div>';
  } else {
    const frag = document.createDocumentFragment();
    const head = document.createElement('div');
    head.className = 'db-tree-head';
    head.innerHTML = '<span>Move</span><span>#</span><span>WDL</span><span>Scr</span><span>Elo</span>';
    frag.append(head);

    for (const m of moves) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'db-move';
      const cnt = m.games >= 1_000_000 ? `${(m.games / 1_000_000).toFixed(1)}M`
        : m.games >= 1_000 ? `${(m.games / 1_000).toFixed(1)}k` : String(m.games);
      const score = (m.w + m.d * 0.5).toFixed(0) + '%';
      btn.innerHTML = `
        <span class="db-san">${m.san}</span>
        <span class="db-cnt">${cnt}</span>
        <div class="wdl-bar" title="White ${m.w}% · Draw ${m.d}% · Black ${m.l}%">
          <div class="w" style="width:${m.w}%"></div>
          <div class="d" style="width:${m.d}%"></div>
          <div class="l" style="width:${m.l}%"></div>
        </div>
        <span class="db-score">${score}</span>
        <span class="db-elo">${m.elo || '—'}</span>
      `;
      btn.onclick = () => playMove(m.uci || m.san);
      btn.oncontextmenu = e => {
        showContextMenu(e, [
          { label: `▶ Play ${m.san}`, action: () => playMove(m.uci || m.san) },
          { label: `📋 Copy "${m.san}"`, action: () => copyText(m.san, `Copied ${m.san}`) },
        ]);
      };
      frag.append(btn);
    }
    treeEl.replaceChildren(frag);
  }

  const gamesEl = $('matchingGames');
  if (!games.length) {
    gamesEl.innerHTML = '<div class="empty" style="padding:10px">No matching games for this position with the current filters.</div>';
  } else {
    const table = document.createElement('table');
    table.className = 'games-table';
    table.innerHTML = `
      <thead>
        <tr>
          <th>White</th>
          <th style="text-align:right">Elo</th>
          <th>Black</th>
          <th style="text-align:right">Elo</th>
          <th style="text-align:center">Res</th>
          <th style="text-align:right">Year</th>
          <th>ECO</th>
          <th>Event</th>
          <th>Type</th>
        </tr>
      </thead>
      <tbody></tbody>
    `;
    const tbody = table.querySelector('tbody');
    for (const g of games) {
      const tr = document.createElement('tr');
      tr.title = `${g.white} (${g.white_elo || '?'}) – ${g.black} (${g.black_elo || '?'}) · ${g.event || ''} (${g.year || ''}) · Click to load full PGN`;
      const shortRes = g.result === '1/2-1/2' ? '½-½' : g.result;
      tr.innerHTML = `
        <td class="g-player">${g.white}</td>
        <td class="g-elo">${g.white_elo || '—'}</td>
        <td class="g-player">${g.black}</td>
        <td class="g-elo">${g.black_elo || '—'}</td>
        <td class="g-res">${shortRes}</td>
        <td class="g-yr">${g.year || '—'}</td>
        <td class="g-eco">${g.eco || ''}</td>
        <td class="g-ev">${g.event || ''}</td>
        <td class="g-cat">${g.category || ''}</td>
      `;
      tr.onclick = async () => {
        const lbl = `${shortSurname(g.white)} – ${shortSurname(g.black)}`;
        if (g.pgn) {
          previewDbGameInTemp(g.pgn, lbl);
          return;
        }
        try {
          const data = await bridgeFetch(`/api/db/game/${g.id}`);
          if (data.pgn) {
            previewDbGameInTemp(data.pgn, lbl);
            toast(`Previewing: ${g.white} – ${g.black} (click ↩ Restore to go back)`);
          }
        } catch (err) {
          toast(`Failed to load game: ${err.message}`);
        }
      };
      tr.oncontextmenu = e => {
        const lbl = `${shortSurname(g.white)} – ${shortSurname(g.black)}`;
        showContextMenu(e, [
          { label: '👁 Preview in Temp Board (at this move)', action: () => tr.click() },
          {
            label: '♟ Open in New Board Tab',
            action: async () => {
              const pgn = g.pgn || (await bridgeFetch(`/api/db/game/${g.id}`)).pgn;
              if (pgn) {
                const matchPly = findMatchingPly(pgn, (frozenDbFen || chess.fen()).split(' ').slice(0, 4).join(' '));
                openGameInTab(pgn, null, lbl, matchPly !== null ? matchPly : 0);
              }
            },
          },
          {
            label: '📋 Copy Full PGN',
            action: async () => {
              const pgn = g.pgn || (await bridgeFetch(`/api/db/game/${g.id}`)).pgn;
              if (pgn) copyText(pgn, 'Copied game PGN');
            },
          },
        ]);
      };
      tbody.append(tr);
    }
    gamesEl.replaceChildren(table);
  }
}

// --- Bridge WebSocket & Session Timer ---
function updateConnectionUi(isConnected, label = null) {
  connected = isConnected;
  $('connLed').className = 'led ' + (isConnected ? 'ok' : 'err');
  const tag = isCloudMode() ? '☁ Cloud' : 'Local';
  $('connLabel').textContent = label ? `${tag}: ${label}` : (isConnected ? `${tag}: Connected` : `${tag}: Disconnected`);
}

function renderSessionTimer() {
  const strip = $('sessionStrip');
  const label = $('timerLabel');
  const toggleBtn = $('timerToggleBtn');
  const chip = $('cloudTimerChip');
  if (chip) {
    if (!connected || !isCloudMode()) {
      chip.hidden = true;
    } else if (!timerState.enabled) {
      chip.hidden = false;
      chip.classList.remove('warn');
      chip.textContent = '☁ Manual';
    } else {
      const rem = Math.max(0, timerState.remaining_seconds ?? 0);
      chip.hidden = false;
      chip.classList.toggle('warn', timerState.warning_active || rem <= 300);
      chip.textContent = `⏱ ${Math.floor(rem / 60)}m`;
    }
  }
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
  const tag = isCloudMode() ? ' (Cloud)' : ' (Local)';
  $('sfName').textContent = (st.stockfish?.name || 'Stockfish') + tag;
  $('sfLed').className = 'led ' + (st.stockfish?.available ? (st.stockfish.running ? 'running' : 'warn') : 'err');
  $('lc0Name').textContent = (st.lc0?.name || 'Lc0 BT4') + tag;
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

const pendingEngineRender = { stockfish: false, lc0: false };
function scheduleEngineRender(engineId) {
  if (pendingEngineRender[engineId]) return;
  pendingEngineRender[engineId] = true;
  requestAnimationFrame(() => {
    pendingEngineRender[engineId] = false;
    renderEnginePane(engineId);
  });
}

function connectBridge() {
  clearTimeout(wsReconnectTimer);
  if (ws) {
    ws.onopen = null;
    ws.onmessage = null;
    ws.onclose = null;
    ws.onerror = null;
    try { ws.close(); } catch {}
    ws = null;
  }

  const base = bridgeBaseUrl();
  const wsBase = base.replace(/^https:/, 'wss:').replace(/^http:/, 'ws:');
  const url = cfg.bridgeToken ? `${wsBase}/ws?token=${encodeURIComponent(cfg.bridgeToken)}` : `${wsBase}/ws`;

  updateConnectionUi(false, 'Connecting…');
  let sock;
  try {
    sock = new WebSocket(url);
    ws = sock;
  } catch {
    updateConnectionUi(false, 'Disconnected');
    return;
  }

  sock.onopen = () => {
    if (sock !== ws) return;
    updateConnectionUi(true, 'Connected');
    if (!analyzePaused) scheduleAnalyze();
  };

  sock.onmessage = e => {
    if (sock !== ws) return;
    let evt;
    try { evt = JSON.parse(e.data); } catch { return; }
    switch (evt.event) {
      case 'status_snapshot':
        applyBridgeStatus(evt.status);
        break;
      case 'engine_info':
        // Ignore currmove-only UCI info lines (no PV and no score) so they never wipe out Stockfish's real PV lines!
        if ((!evt.info.pv || !evt.info.pv.length) && !evt.info.score) break;
        engineLines[evt.engine][evt.info.multipv || 1] = evt.info;
        scheduleEngineRender(evt.engine);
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

  sock.onclose = () => {
    if (sock !== ws) return;
    updateConnectionUi(false, 'Reconnecting…');
    wsReconnectTimer = setTimeout(connectBridge, 3500);
  };
}

function activeEngineList() {
  const list = [];
  if (cfg.sfEnabled !== false && cfg.sfVisible !== false) list.push('stockfish');
  if (cfg.lc0Enabled !== false && cfg.lc0Visible !== false) list.push('lc0');
  return list;
}

function scheduleAnalyze() {
  engineLines = { stockfish: {}, lc0: {} };
  renderEnginePane('stockfish');
  renderEnginePane('lc0');
  if (!connected || analyzePaused) return;
  const engines = activeEngineList();
  clearTimeout(analyzeDebounce);
  analyzeDebounce = setTimeout(async () => {
    try {
      if (!engines.length) {
        const st = await bridgeFetch('/stop', { method: 'POST' });
        applyBridgeStatus(st);
        return;
      }
      const st = await bridgeFetch('/analyze', {
        method: 'POST',
        body: JSON.stringify({
          fen: startFen === Chess.START_FEN ? 'startpos' : startFen,
          moves: currentMovesUci(),
          multipv: cfg.sfMultipv || cfg.multipv || 3,
          stockfish_multipv: cfg.sfMultipv || 3,
          lc0_multipv: cfg.lc0Multipv || 3,
          engines,
        }),
      });
      applyBridgeStatus(st);
    } catch {
      // Ignore transient disconnects
    }
  }, 80);
}

function extractPgnHeaders(pgnText) {
  const h = { white: '', black: '', whiteElo: '', blackElo: '', event: '', site: '', date: '', round: '?', eco: '', result: '*', annotator: '' };
  for (const line of (pgnText || '').split(/\r?\n/)) {
    const m = line.trim().match(/^\[(\w+)\s+"([^"]*)"\]$/);
    if (!m) continue;
    const [, k, v] = m;
    if (k === 'White') h.white = v;
    else if (k === 'Black') h.black = v;
    else if (k === 'WhiteElo') h.whiteElo = v;
    else if (k === 'BlackElo') h.blackElo = v;
    else if (k === 'Event') h.event = v;
    else if (k === 'Site') h.site = v;
    else if (k === 'Date') h.date = v;
    else if (k === 'Round') h.round = v;
    else if (k === 'ECO') h.eco = v;
    else if (k === 'Result') h.result = v;
    else if (k === 'Annotator') h.annotator = v;
  }
  return h;
}

function buildRichPgnDocument(hdrs) {
  const today = new Date().toISOString().slice(0, 10).replace(/-/g, '.');
  const lines = [
    `[Event "${hdrs.event || 'Analysis'}"]`,
    `[Site "${hdrs.site || 'chess-cloud'}"]`,
    `[Date "${hdrs.date || today}"]`,
    `[Round "${hdrs.round || '?'}"]`,
    `[White "${hdrs.white || '?'}"]`,
    `[Black "${hdrs.black || '?'}"]`,
    `[Result "${hdrs.result || '*'}"]`,
  ];
  if (hdrs.whiteElo) lines.push(`[WhiteElo "${hdrs.whiteElo}"]`);
  if (hdrs.blackElo) lines.push(`[BlackElo "${hdrs.blackElo}"]`);
  if (hdrs.eco) lines.push(`[ECO "${hdrs.eco}"]`);
  if (hdrs.annotator) lines.push(`[Annotator "${hdrs.annotator}"]`);
  const isCustomStart = startFen && startFen !== Chess.START_FEN;
  if (isCustomStart) {
    lines.push('[SetUp "1"]');
    lines.push(`[FEN "${startFen}"]`);
  }
  const initialPly = isCustomStart
    ? (Number(startFen.split(' ')[5]) - 1) * 2 + (startFen.split(' ')[1] === 'b' ? 1 : 0)
    : 0;
  const body = study.notation(initialPly, { pgn: true }) || '';
  return `${lines.join('\n')}\n\n${body}${body ? ' ' : ''}${hdrs.result || '*'}\n`;
}

// --- PGN Import / Export / Share ---
function importPgnText(pgnText, fenText, targetCursor = null) {
  activeGameHeaders = extractPgnHeaders(pgnText);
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
  cursor = targetCursor !== null ? Math.max(0, Math.min(targetCursor, mainPath.length)) : mainPath.length;
  selected = null;
  shapes = [];
  rebuildPosition();
  saveLocalStudy();
  renderAll();
  scheduleAnalyze();
  loadDatabase();
}

function renderGameHeaderBanner() {
  const box = $('gameHeaderBanner');
  if (!box) return;
  const h = activeGameHeaders || {};
  const hasPlayers = (h.white && h.white !== '?') || (h.black && h.black !== '?');
  const hasMeta = h.event || h.site || h.date || h.eco;
  if (!hasPlayers && !hasMeta) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  const wName = h.white || '?';
  const bName = h.black || '?';
  const wElo = h.whiteElo ? ` <span class="gh-elo">${h.whiteElo}</span>` : '';
  const bElo = h.blackElo ? ` <span class="gh-elo">${h.blackElo}</span>` : '';
  const res = h.result ? `<span class="gh-res">${h.result}</span>` : '';
  $('ghPlayers').innerHTML = `${wName}${wElo} – ${bName}${bElo}${res}`;

  const parts = [];
  if (h.event) parts.push(h.event);
  if (h.site && h.site !== h.event) parts.push(h.site);
  if (h.round && h.round !== '?') parts.push(`Rd ${h.round}`);
  if (h.date && !h.date.startsWith('????')) parts.push(h.date);
  const ecoSpan = h.eco ? `<span class="gh-eco">${h.eco}</span>` : '';
  $('ghMeta').innerHTML = `${ecoSpan}${parts.join(' · ')}`;
}
if ($('gameHeaderBanner')) $('gameHeaderBanner').onclick = () => openSaveDialog();

function renderAll() {
  renderBoard();
  renderGameHeaderBanner();
  renderNotation();
  renderEnginePane('stockfish');
  renderEnginePane('lc0');
  renderSessionTimer();
}

// --- Event Listeners ---
$('flipBtn').onclick = () => { flipped = !flipped; renderBoard(); };
$('copyFenBtn').onclick = () => copyText(chess.fen(), 'Copied FEN');

// Board theme switcher
function applyBoardTheme(theme) {
  document.body.dataset.boardTheme = theme || 'wood';
  if ($('themeSelect')) $('themeSelect').value = theme || 'wood';
}
applyBoardTheme(cfg.boardTheme);
if ($('themeSelect')) {
  $('themeSelect').onchange = () => {
    cfg.boardTheme = $('themeSelect').value;
    writeJSON(STORAGE_CFG, cfg);
    applyBoardTheme(cfg.boardTheme);
  };
}

// Dynamic board sizing when panes resize
function fitBoardToPane() {
  if (window.innerWidth <= 960) return;
  const pane = $('paneBoard');
  if (!pane) return;
  const rect = pane.getBoundingClientRect();
  const maxW = Math.max(220, rect.width - 46);
  const maxH = Math.max(220, rect.height - 46);
  const sz = Math.floor(Math.min(maxW, maxH, 760));
  document.documentElement.style.setProperty('--board', `${sz}px`);
}
if (window.ResizeObserver && $('paneBoard')) {
  new ResizeObserver(fitBoardToPane).observe($('paneBoard'));
}
window.addEventListener('resize', fitBoardToPane);

// Resizable 4-quadrant splitters
function applySplits() {
  if (window.innerWidth <= 960) return;
  const showDb = cfg.showDb !== false;
  const showNot = cfg.showNotation !== false;
  const showEng = cfg.showEngines !== false;
  const showRight = showNot || showEng;

  $('paneDb').hidden = !showDb;
  $('splitHL').hidden = !showDb;
  $('paneNotation').hidden = !showNot;
  $('paneKib').hidden = !showEng;
  $('splitHR').hidden = !(showNot && showEng);
  $('colRight').hidden = !showRight;
  $('splitV').hidden = !showRight;

  if (!showRight) {
    $('colLeft').style.flex = '1 1 100%';
  } else {
    $('colLeft').style.flex = `0 0 ${cfg.splitV}%`;
    $('colRight').style.flex = `1 1 ${100 - cfg.splitV}%`;
  }

  $('paneBoard').style.flex = showDb ? `0 0 ${cfg.splitHL}%` : '1 1 100%';
  $('paneDb').style.flex = `1 1 ${100 - cfg.splitHL}%`;

  if (showNot && showEng) {
    $('paneNotation').style.flex = `0 0 ${cfg.splitHR}%`;
    $('paneKib').style.flex = `1 1 ${100 - cfg.splitHR}%`;
  } else if (showNot) {
    $('paneNotation').style.flex = '1 1 100%';
  } else if (showEng) {
    $('paneKib').style.flex = '1 1 100%';
  }

  for (const b of document.querySelectorAll('.ptog[data-pane-toggle]')) {
    const k = b.dataset.paneToggle;
    const on = k === 'db' ? showDb : k === 'notation' ? showNot : showEng;
    b.classList.toggle('active', on);
  }
  if ($('sfPane') && $('lc0Pane') && !$('sfPane').hidden && !$('lc0Pane').hidden) {
    const pct = cfg.splitEng || 50;
    $('sfPane').style.flex = `0 0 ${pct}%`;
    $('lc0Pane').style.flex = `1 1 ${100 - pct}%`;
  }
  fitBoardToPane();
}

function togglePane(name) {
  if (name === 'db') cfg.showDb = !cfg.showDb;
  else if (name === 'notation') cfg.showNotation = !cfg.showNotation;
  else if (name === 'engines') cfg.showEngines = !cfg.showEngines;
  writeJSON(STORAGE_CFG, cfg);
  applySplits();
}

for (const b of document.querySelectorAll('.ptog[data-pane-toggle]')) {
  b.onclick = () => togglePane(b.dataset.paneToggle);
}
for (const b of document.querySelectorAll('.pane-close[data-pane-hide]')) {
  b.onclick = () => togglePane(b.dataset.paneHide);
}

// --- Top-Level View Switcher (Board vs ChessBase-style Databases Window) ---
function switchMainView(view) {
  const isDb = view === 'databases';
  $('workspace').hidden = isDb;
  $('databasesView').hidden = !isDb;
  $('paneToggles').hidden = isDb;
  $('viewBoardBtn').classList.toggle('active', !isDb);
  $('viewDbBtn').classList.toggle('active', isDb);
  if (isDb) {
    loadDatabasesWindow();
  } else {
    applySplits();
  }
}
$('viewBoardBtn').onclick = () => switchMainView('board');
$('viewDbBtn').onclick = () => switchMainView('databases');
$('dbmOpenBoardBtn').onclick = () => switchMainView('board');

// --- Non-Intrusive Variation Chooser Popup (on ArrowRight at branch point) ---
function hideVarPopup() {
  varPopupState = null;
  if ($('varPopup')) $('varPopup').hidden = true;
}

function renderVarPopup() {
  if (!varPopupState) return;
  const list = $('varPopupList');
  const plyNum = cursor; // 0-based ply of the next move
  const moveNo = Math.floor(plyNum / 2) + 1;
  const prefix = plyNum % 2 === 0 ? `${moveNo}.` : `${moveNo}...`;
  list.innerHTML = '';
  varPopupState.children.forEach((child, idx) => {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'var-item' + (idx === varPopupState.selIdx ? ' sel' : '');
    btn.textContent = `${prefix}${child.san}${child.nag || ''}`;
    btn.onclick = () => pickVarPopup(idx);
    list.append(btn);
  });
}

function showVarPopup() {
  const parent = cursor > 0 ? study.line[cursor - 1] : study.root;
  if (!parent || !parent.children || parent.children.length < 2) return false;
  varPopupState = { parent, children: parent.children, selIdx: 0 };
  const pop = $('varPopup');
  renderVarPopup();
  pop.hidden = false;
  // Position unobtrusively near the active move in notation (or top-center of notation pane)
  const activeMv = $('history')?.querySelector('.mv.active') || $('paneNotation');
  const r = activeMv ? activeMv.getBoundingClientRect() : { left: 420, bottom: 120 };
  const x = Math.min(window.innerWidth - 225, Math.max(12, r.left + 14));
  const y = Math.min(window.innerHeight - 230, Math.max(50, r.bottom + 6));
  pop.style.left = `${x}px`;
  pop.style.top = `${y}px`;
  return true;
}

function pickVarPopup(idx) {
  if (!varPopupState) return;
  const chosen = varPopupState.children[idx];
  if (!chosen) return;
  const newPath = [...study.line.slice(0, cursor), chosen];
  hideVarPopup();
  jumpToPath(newPath);
}

$('varPopupClose').onclick = hideVarPopup;
$('varMoveUp').onclick = () => {
  if (!varPopupState || varPopupState.selIdx <= 0) return;
  const i = varPopupState.selIdx;
  const arr = varPopupState.parent.children;
  [arr[i - 1], arr[i]] = [arr[i], arr[i - 1]];
  varPopupState.selIdx = i - 1;
  saveLocalStudy();
  renderNotation();
  renderVarPopup();
};
$('varMoveDown').onclick = () => {
  if (!varPopupState || varPopupState.selIdx >= varPopupState.children.length - 1) return;
  const i = varPopupState.selIdx;
  const arr = varPopupState.parent.children;
  [arr[i + 1], arr[i]] = [arr[i], arr[i + 1]];
  varPopupState.selIdx = i + 1;
  saveLocalStudy();
  renderNotation();
  renderVarPopup();
};

// --- ChessBase-Style Databases Window Logic ---
function renderMiniBoard(fen) {
  const el = $('dbmMiniBoard');
  if (!el) return;
  const c = new Chess(fen || Chess.START_FEN);
  const pieces = c.piecesMap();
  const frag = document.createDocumentFragment();
  for (let r = 8; r >= 1; r--) {
    for (let f = 0; f < 8; f++) {
      const sq = FILES[f] + r;
      const div = document.createElement('div');
      div.className = 'dbm-mini-sq' + ((f + r) % 2 === 1 ? ' dark' : '');
      if (pieces[sq]) div.innerHTML = glyph(pieces[sq]);
      frag.append(div);
    }
  }
  el.replaceChildren(frag);
}

function loadMiniGame(pgn) {
  const c = new Chess(Study.extractFenHeader(pgn) || Chess.START_FEN);
  miniGameMoves = [{ san: null, fen: c.fen() }];
  const path = Study.paths(pgn || '')[0] || [];
  for (const tok of path) {
    try {
      const res = c.play(tok);
      miniGameMoves.push({ san: res.san, fen: c.fen() });
    } catch { break; }
  }
  miniCursor = 0;
  renderMiniState();
}

function stepMiniGame(idx) {
  if (!miniGameMoves.length) return;
  miniCursor = Math.max(0, Math.min(idx, miniGameMoves.length - 1));
  renderMiniState();
}

function renderMiniState() {
  if (!miniGameMoves.length) return;
  renderMiniBoard(miniGameMoves[miniCursor].fen);
  const el = $('dbmMiniNotation');
  if (!el) return;
  const frag = document.createDocumentFragment();
  for (let i = 1; i < miniGameMoves.length; i++) {
    if (i % 2 === 1) {
      const num = document.createElement('span');
      num.className = 'mnum';
      num.textContent = `${Math.floor((i + 1) / 2)}.`;
      frag.append(num);
    }
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'mini-mv' + (i === miniCursor ? ' active' : '');
    b.textContent = miniGameMoves[i].san;
    b.onclick = () => stepMiniGame(i);
    frag.append(b, ' ');
  }
  el.replaceChildren(frag);
  el.querySelector('.mini-mv.active')?.scrollIntoView({ block: 'nearest' });
}

function resetMiniPreview(label = 'Select a game to preview') {
  dbmSelectedGame = null;
  miniGameMoves = [];
  miniCursor = 0;
  if ($('dbmMiniInfo')) $('dbmMiniInfo').textContent = label;
  if ($('dbmMiniNotation')) $('dbmMiniNotation').innerHTML = '';
  if ($('dbmLoadSelectedBtn')) $('dbmLoadSelectedBtn').disabled = true;
  renderMiniBoard(Chess.START_FEN);
}

function renderPreviewGamesRows(games, isMyWorkPath = null) {
  resetMiniPreview(games.length ? 'Loading preview…' : 'No games in this view');
  const tbody = $('dbmPreviewGames');
  tbody.innerHTML = '';
  if (!games.length) {
    tbody.innerHTML = '<tr><td colspan="10" style="color:var(--muted);padding:10px">No games match the current filter.</td></tr>';
    return;
  }
  for (const g of games) {
    const tr = document.createElement('tr');
    const num = isMyWorkPath ? g.index : (g.id + 1);
    tr.innerHTML = `
      <td class="g-elo">${num}</td>
      <td class="g-player">${g.white}</td>
      <td class="g-elo">${g.white_elo || '—'}</td>
      <td class="g-player">${g.black}</td>
      <td class="g-elo">${g.black_elo || '—'}</td>
      <td class="g-res">${g.result}</td>
      <td class="g-elo">${g.moves || '—'}</td>
      <td class="g-eco">${g.eco || ''}</td>
      <td class="g-ev">${g.event || ''}</td>
      <td class="g-yr">${g.year || '—'}</td>
    `;
    const loadPgn = async () => {
      if (g.pgn) return g.pgn;
      const gd = await bridgeFetch(`/api/db/game/${g.id}`);
      return gd.pgn;
    };
    tr.onclick = async () => {
      for (const r of tbody.querySelectorAll('tr')) r.classList.remove('active-row');
      tr.classList.add('active-row');
      $('dbmMiniInfo').textContent = `${g.white} (${g.white_elo || '?'}) – ${g.black} (${g.black_elo || '?'}) [${g.result}] · ${g.event || ''} (${g.year || ''})`;
      $('dbmLoadSelectedBtn').disabled = false;
      try {
        const pgn = await loadPgn();
        dbmSelectedGame = { pgn, label: `${g.white} – ${g.black}`, myworkPath: isMyWorkPath };
        loadMiniGame(pgn);
      } catch {}
    };
    tr.ondblclick = async () => {
      try {
        const pgn = await loadPgn();
        openGameInTab(pgn, isMyWorkPath, `${shortSurname(g.white)} – ${shortSurname(g.black)}`);
        switchMainView('board');
        toast(`Opened: ${g.white} – ${g.black}`);
      } catch {}
    };
    tr.oncontextmenu = e => {
      showContextMenu(e, [
        { label: '♟ Open Game in Board', action: () => tr.ondblclick() },
        { label: '👁 Preview on Mini-Board', action: () => tr.click() },
        { label: '📋 Copy PGN', action: async () => copyText(await loadPgn(), 'Copied PGN') },
      ]);
    };
    tbody.append(tr);
  }
  // Automatically preview the first game of the current database so mini-board is never stale
  const firstRow = tbody.querySelector('tr');
  if (firstRow) firstRow.click();
}

async function loadMyWorkDatabasePreview(relPath) {
  $('dbmPreviewTitle').textContent = `MyWork PGN: ${relPath} (loading…)`;
  try {
    const data = await bridgeFetch(`/api/mywork/games?path=${encodeURIComponent(relPath)}`);
    const games = data.games || [];
    $('dbmPreviewTitle').textContent = `MyWork PGN: ${relPath} (${games.length} game${games.length === 1 ? '' : 's'})`;
    renderPreviewGamesRows(games, relPath);
    if (games.length) {
      const firstRow = $('dbmPreviewGames').querySelector('tr');
      if (firstRow) firstRow.click();
    }
  } catch (err) {
    $('dbmPreviewTitle').textContent = `Error reading ${relPath}: ${err.message}`;
  }
}

async function loadDatabasesWindow() {
  renderMiniBoard(Chess.START_FEN);
  const sideEl = $('dbmFolderTree');
  const listEl = $('dbmDbList');
  let refCount = 0;
  try {
    const st = await bridgeFetch('/api/db/status');
    refCount = st.total_games || 0;
  } catch {}

  let mwNodes = [];
  try {
    const mw = await bridgeFetch('/api/mywork/tree');
    mwNodes = mw.nodes || [];
  } catch {}

  const mwFiles = [];
  const folders = [];
  function walk(nodes) {
    for (const n of nodes) {
      if (n.kind === 'folder') {
        folders.push(n.path);
        walk(n.children || []);
      } else {
        mwFiles.push(n);
      }
    }
  }
  walk(mwNodes);

  // Update file datalist for Save Game As
  const fl = $('myworkFileList');
  if (fl) fl.innerHTML = mwFiles.map(f => `<option value="${f.name.replace(/\.pgn$/i, '')}"></option>`).join('');

  sideEl.innerHTML = '';
  const mkSide = (label, filterVal) => {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'dbm-side-item' + (dbmActiveSource === filterVal ? ' active' : '');
    b.textContent = label;
    b.onclick = () => {
      dbmActiveSource = filterVal;
      loadDatabasesWindow();
    };
    sideEl.append(b);
  };
  mkSide('★ All Databases', 'baza');
  mkSide(`Reference: Baza (${refCount ? (refCount / 1e6).toFixed(1) + 'M' : '—'})`, 'ref');
  for (const f of folders) mkSide(`📁 ${f}`, `folder:${f}`);

  listEl.innerHTML = '';
  const addDbRow = (title, countStr, fmt, path, onSelect, onOpen) => {
    const tr = document.createElement('tr');
    tr.innerHTML = `
      <td class="g-player">${title}</td>
      <td class="g-elo">${countStr}</td>
      <td class="g-eco">${fmt}</td>
      <td class="g-ev" style="max-width:340px">${path}</td>
    `;
    tr.onclick = () => {
      for (const r of listEl.querySelectorAll('tr')) r.classList.remove('active-row');
      tr.classList.add('active-row');
      onSelect();
    };
    tr.ondblclick = onOpen;
    listEl.append(tr);
    return tr;
  };

  let autoLoaded = false;
  if (dbmActiveSource === 'baza' || dbmActiveSource === 'ref') {
    const bazaRow = addDbRow(
      'Baza (Reference DB)',
      refCount.toLocaleString(),
      'ZOBRIST',
      'data/db (indexed from Baza.cbh)',
      () => loadBazaPreview(),
      () => switchMainView('board')
    );
    bazaRow.classList.add('active-row');
    loadBazaPreview();
    autoLoaded = true;
  }

  for (const f of mwFiles) {
    if (dbmActiveSource.startsWith('folder:')) {
      const want = dbmActiveSource.slice(7) + '/';
      if (!f.path.startsWith(want)) continue;
    }
    const row = addDbRow(
      f.name.replace(/\.pgn$/i, ''),
      `${f.games || 1} game${(f.games || 1) === 1 ? '' : 's'}`,
      'PGN',
      `MyWork/${f.path}`,
      () => loadMyWorkDatabasePreview(f.path),
      async () => {
        const data = await bridgeFetch(`/api/mywork/file?path=${encodeURIComponent(f.path)}`);
        importPgnText(data.pgn, '');
        setActiveMyWorkFile(f.path);
        switchMainView('board');
        toast(`Opened MyWork/${f.path}`);
      }
    );
    if (!autoLoaded) {
      row.classList.add('active-row');
      loadMyWorkDatabasePreview(f.path);
      autoLoaded = true;
    }
  }
}

async function loadBazaPreview() {
  const player = $('dbmSearchPlayer')?.value.trim() || '';
  const ev = $('dbmSearchEvent')?.value.trim() || activeDbFilter.event || '';
  const elite = $('dbmEliteBtn')?.classList.contains('active');
  const minElo = Math.max(elite ? 2400 : 0, activeDbFilter.minElo || 0);
  $('dbmPreviewTitle').textContent = 'Database Preview: Baza (loading…)';
  try {
    const q = new URLSearchParams({
      limit: '80',
      min_elo: String(minElo),
      exclude: 'fics,online',
      sort: activeDbFilter.sort || 'relevance',
    });
    if (player) q.set('player', player);
    if (activeDbFilter.white) q.set('white', activeDbFilter.white);
    if (activeDbFilter.black) q.set('black', activeDbFilter.black);
    if (ev) q.set('event', ev);
    if (activeDbFilter.eco) q.set('eco', activeDbFilter.eco);
    if (activeDbFilter.result && activeDbFilter.result !== 'any') q.set('result', activeDbFilter.result);
    if (activeDbFilter.minYear) q.set('min_year', String(activeDbFilter.minYear));
    if (activeDbFilter.maxYear) q.set('max_year', String(activeDbFilter.maxYear));

    const data = await bridgeFetch(`/api/db/browse?${q.toString()}`);
    $('dbmPreviewTitle').textContent = `Database Preview: Baza (${(data.total_games || 0).toLocaleString()} games · ${(data.elapsed_ms || 0).toFixed(0)}ms)`;
    renderPreviewGamesRows(data.games || [], null);
  } catch (err) {
    $('dbmPreviewTitle').textContent = `Database Preview error: ${err.message}`;
  }
}

$('dbmSearchGo').onclick = loadBazaPreview;
$('dbmSearchPlayer').onkeydown = e => { if (e.key === 'Enter') loadBazaPreview(); };
$('dbmSearchEvent').onkeydown = e => { if (e.key === 'Enter') loadBazaPreview(); };
$('dbmEliteBtn').onclick = () => {
  const on = !$('dbmEliteBtn').classList.contains('active');
  $('dbmEliteBtn').classList.toggle('active', on);
  activeDbFilter.minElo = on ? 2400 : 0;
  loadBazaPreview();
};
$('dbmRefreshBtn').onclick = loadDatabasesWindow;
$('dbmNewFolderBtn').onclick = () => $('mwNewFolderBtn').click();
$('dbmLoadSelectedBtn').onclick = () => {
  if (!dbmSelectedGame?.pgn) return;
  openGameInTab(dbmSelectedGame.pgn, dbmSelectedGame.myworkPath || null, dbmSelectedGame.label);
  switchMainView('board');
  toast(`Opened ${dbmSelectedGame.label}`);
};

// --- Ctrl+F Advanced Filter & Position Setup Board ---
const PALETTE_ITEMS = ['K', 'Q', 'R', 'B', 'N', 'P', 'erase', 'k', 'q', 'r', 'b', 'n', 'p'];

function inferCastlingFromPieces() {
  let c = '';
  if (setupPieces.e1 === 'K' && setupPieces.h1 === 'R') c += 'K';
  if (setupPieces.e1 === 'K' && setupPieces.a1 === 'R') c += 'Q';
  if (setupPieces.e8 === 'k' && setupPieces.h8 === 'r') c += 'k';
  if (setupPieces.e8 === 'k' && setupPieces.a8 === 'r') c += 'q';
  if ($('fCastleK')) $('fCastleK').checked = c.includes('K');
  if ($('fCastleQ')) $('fCastleQ').checked = c.includes('Q');
  if ($('fCastleBk')) $('fCastleBk').checked = c.includes('k');
  if ($('fCastleBq')) $('fCastleBq').checked = c.includes('q');
}

function fenFromSetup() {
  const rows = [];
  for (let r = 8; r >= 1; r--) {
    let empty = 0, row = '';
    for (let f = 0; f < 8; f++) {
      const p = setupPieces[FILES[f] + r];
      if (p) { if (empty) { row += empty; empty = 0; } row += p; }
      else empty++;
    }
    if (empty) row += empty;
    rows.push(row);
  }
  const turn = $('fTurn')?.value || 'w';
  let castling = '';
  if ($('fCastleK')?.checked) castling += 'K';
  if ($('fCastleQ')?.checked) castling += 'Q';
  if ($('fCastleBk')?.checked) castling += 'k';
  if ($('fCastleBq')?.checked) castling += 'q';
  if (!castling) castling = '-';
  return `${rows.join('/')} ${turn} ${castling} - 0 1`;
}

function loadSetupFromFen(fen, keepExactInput = false) {
  const parts = (fen || '').trim().split(/\s+/);
  const ranks = (parts[0] || '').split('/');
  if (ranks.length === 8) {
    setupPieces = {};
    for (let r = 0; r < 8; r++) {
      let f = 0;
      for (const ch of ranks[r]) {
        if (ch >= '1' && ch <= '8') f += Number(ch);
        else if (f < 8) { setupPieces[FILES[f] + (8 - r)] = ch; f++; }
      }
    }
    if ($('fTurn')) $('fTurn').value = parts[1] === 'b' ? 'b' : 'w';
    const cast = parts[2] || '';
    if (parts[2]) {
      if ($('fCastleK')) $('fCastleK').checked = cast.includes('K');
      if ($('fCastleQ')) $('fCastleQ').checked = cast.includes('Q');
      if ($('fCastleBk')) $('fCastleBk').checked = cast.includes('k');
      if ($('fCastleBq')) $('fCastleBq').checked = cast.includes('q');
    } else {
      inferCastlingFromPieces();
    }
    if ($('fFenInput') && !keepExactInput) $('fFenInput').value = fen.trim();
    renderSetupBoard();
  }
}

function renderSetupPalette() {
  const pal = $('fPalette');
  if (!pal) return;
  pal.innerHTML = '';
  for (const item of PALETTE_ITEMS) {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'pal-btn' + (setupTool === item ? ' active' : '');
    b.title = item === 'erase' ? 'Erase square' : `Place ${item}`;
    b.innerHTML = item === 'erase' ? '✕' : glyph(item);
    b.onclick = () => { setupTool = item; renderSetupPalette(); };
    pal.append(b);
  }
}

function renderSetupBoard() {
  const el = $('fSetupBoard');
  if (!el) return;
  const frag = document.createDocumentFragment();
  for (let r = 8; r >= 1; r--) {
    for (let f = 0; f < 8; f++) {
      const sq = FILES[f] + r;
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'setup-sq' + ((f + r) % 2 === 1 ? ' dark' : '');
      if (setupPieces[sq]) b.innerHTML = glyph(setupPieces[sq]);
      b.onclick = () => {
        if (setupTool === 'erase' || setupPieces[sq] === setupTool) delete setupPieces[sq];
        else setupPieces[sq] = setupTool;
        inferCastlingFromPieces();
        $('fFenInput').value = fenFromSetup();
        renderSetupBoard();
      };
      frag.append(b);
    }
  }
  el.replaceChildren(frag);
}

function openFilterDialog() {
  $('filterError').textContent = '';
  $('fWhite').value = activeDbFilter.white || '';
  $('fBlack').value = activeDbFilter.black || '';
  $('fEvent').value = activeDbFilter.event || '';
  $('fEco').value = activeDbFilter.eco || '';
  $('fMinElo').value = activeDbFilter.minElo || 0;
  $('fMinYear').value = activeDbFilter.minYear || '';
  $('fMaxYear').value = activeDbFilter.maxYear || '';
  $('fResult').value = activeDbFilter.result || 'any';
  $('fSort').value = activeDbFilter.sort || 'relevance';
  renderSetupPalette();
  loadSetupFromFen(chess.fen());
  $('filterDialog').showModal();
}

$('dbmFilterModalBtn').onclick = openFilterDialog;
for (const btn of document.querySelectorAll('[data-ftab]')) {
  btn.onclick = () => {
    const t = btn.dataset.ftab;
    for (const b of document.querySelectorAll('[data-ftab]')) b.classList.toggle('active', b === btn);
    $('fTabFields').hidden = t !== 'fields';
    $('fTabPosition').hidden = t !== 'position';
  };
}
$('fFenInput').oninput = () => loadSetupFromFen($('fFenInput').value, true);
$('fTurn').onchange = () => { $('fFenInput').value = fenFromSetup(); };
for (const cid of ['fCastleK', 'fCastleQ', 'fCastleBk', 'fCastleBq']) {
  if ($(cid)) $(cid).onchange = () => { $('fFenInput').value = fenFromSetup(); };
}
$('fUseCurrentBtn').onclick = () => loadSetupFromFen(chess.fen());
$('fStartPosBtn').onclick = () => loadSetupFromFen(Chess.START_FEN);
$('fClearBoardBtn').onclick = () => {
  setupPieces = {};
  inferCastlingFromPieces();
  $('fFenInput').value = fenFromSetup();
  renderSetupBoard();
};
$('fResetBtn').onclick = () => {
  activeDbFilter = { white: '', black: '', event: '', eco: '', result: 'any', minElo: 2400, minYear: 0, maxYear: 0, sort: 'relevance' };
  $('dbmSearchPlayer').value = '';
  $('dbmSearchEvent').value = '';
  $('dbmEliteBtn').classList.add('active');
  $('filterDialog').close();
  loadBazaPreview();
};

$('filterForm').onsubmit = async e => {
  e.preventDefault();
  const isPos = !$('fTabPosition').hidden;
  if (isPos) {
    const fen = $('fFenInput').value.trim();
    if (!fen) { $('filterError').textContent = 'Enter a FEN or set up a position.'; return; }
    try {
      const q = new URLSearchParams({
        fen,
        min_elo: String(Number($('fMinElo').value) || 0),
        exclude: 'fics',
        limit: '80',
      });
      const data = await bridgeFetch(`/api/db/lookup?${q.toString()}`);
      $('filterDialog').close();
      switchMainView('databases');
      $('dbmPreviewTitle').textContent = `Position Search: ${(data.matched_games || 0).toLocaleString()} matching games · ${(data.elapsed_ms || 0).toFixed(1)}ms`;
      renderPreviewGamesRows(data.games || [], null);
      toast(`Found ${(data.matched_games || 0).toLocaleString()} games for position`);
    } catch (err) {
      $('filterError').textContent = err.message;
    }
    return;
  }

  activeDbFilter = {
    white: $('fWhite').value.trim(),
    black: $('fBlack').value.trim(),
    event: $('fEvent').value.trim(),
    eco: $('fEco').value.trim().toUpperCase(),
    result: $('fResult').value,
    minElo: Number($('fMinElo').value) || 0,
    minYear: Number($('fMinYear').value) || 0,
    maxYear: Number($('fMaxYear').value) || 0,
    sort: $('fSort').value,
  };
  $('dbmEliteBtn').classList.toggle('active', activeDbFilter.minElo >= 2400);
  $('filterDialog').close();
  switchMainView('databases');
  loadBazaPreview();
};

function wireSplitter(el, axis, cfgKey, containerEl, minPct, maxPct, defaultPct) {
  if (!el || !containerEl) return;
  el.addEventListener('dblclick', () => {
    cfg[cfgKey] = defaultPct;
    writeJSON(STORAGE_CFG, cfg);
    applySplits();
  });
  el.addEventListener('pointerdown', e => {
    e.preventDefault();
    el.setPointerCapture(e.pointerId);
    el.classList.add('dragging');
    const onMove = ev => {
      const r = containerEl.getBoundingClientRect();
      const raw = axis === 'x'
        ? ((ev.clientX - r.left) / r.width) * 100
        : ((ev.clientY - r.top) / r.height) * 100;
      cfg[cfgKey] = Math.round(Math.max(minPct, Math.min(maxPct, raw)) * 10) / 10;
      applySplits();
    };
    const onUp = () => {
      el.classList.remove('dragging');
      writeJSON(STORAGE_CFG, cfg);
      el.removeEventListener('pointermove', onMove);
      el.removeEventListener('pointerup', onUp);
      el.removeEventListener('pointercancel', onUp);
    };
    el.addEventListener('pointermove', onMove);
    el.addEventListener('pointerup', onUp);
    el.addEventListener('pointercancel', onUp);
  });
}
wireSplitter($('splitV'), 'x', 'splitV', $('workspace'), 28, 72, 46);
wireSplitter($('splitHL'), 'y', 'splitHL', $('colLeft'), 30, 80, 62);
wireSplitter($('splitHR'), 'y', 'splitHR', $('colRight'), 25, 80, 56);
wireSplitter($('splitEng'), 'x', 'splitEng', $('dualEnginesGrid'), 20, 80, 50);
applySplits();

// --- Notation Right-Click Context Menu ---
const moveCtxMenu = $('moveCtxMenu');
function hideMoveCtxMenu() {
  if (moveCtxMenu) moveCtxMenu.hidden = true;
}

$('history').addEventListener('contextmenu', e => {
  if (!moveCtxMenu) return;
  let mvBtn = e.target.closest('button.mv');
  if (!mvBtn) {
    // Find the closest move on the same row as the right-click (or fall back to active/last move)
    const allMvs = [...$('history').querySelectorAll('button.mv')];
    if (!allMvs.length) return;
    let best = null;
    let bestScore = Infinity;
    for (const b of allMvs) {
      const r = b.getBoundingClientRect();
      const dy = e.clientY < r.top ? r.top - e.clientY : (e.clientY > r.bottom ? e.clientY - r.bottom : 0);
      const dx = e.clientX < r.left ? r.left - e.clientX : (e.clientX > r.right ? e.clientX - r.right : 0);
      // Strongly prefer moves on the exact same row (dy === 0), then nearest horizontally
      const score = dy * 1000 + dx;
      if (score < bestScore) {
        bestScore = score;
        best = b;
      }
    }
    mvBtn = best || $('history').querySelector('button.mv.active') || allMvs[allMvs.length - 1];
  }
  if (!mvBtn) return;
  e.preventDefault();
  // Select the target move first so actions apply to it
  mvBtn.click();
  const canProm = study.isVariation(cursor);
  moveCtxMenu.querySelector('[data-ctx="promote"]').disabled = !canProm;
  moveCtxMenu.querySelector('[data-ctx="mainline"]').disabled = !canProm;
  moveCtxMenu.querySelector('[data-ctx="delete"]').disabled = cursor === 0;
  moveCtxMenu.hidden = false;
  const mw = moveCtxMenu.offsetWidth || 190;
  const mh = moveCtxMenu.offsetHeight || 170;
  const x = Math.min(e.clientX, window.innerWidth - mw - 8);
  const y = Math.min(e.clientY, window.innerHeight - mh - 8);
  moveCtxMenu.style.left = `${Math.max(6, x)}px`;
  moveCtxMenu.style.top = `${Math.max(6, y)}px`;
});

if (moveCtxMenu) {
  moveCtxMenu.addEventListener('click', e => {
    const btn = e.target.closest('button[data-ctx]');
    if (!btn || btn.disabled) return;
    const act = btn.dataset.ctx;
    hideMoveCtxMenu();
    if (act === 'promote') {
      if (study.promoteOne(cursor)) { saveLocalStudy(); renderNotation(); }
    } else if (act === 'mainline') {
      study.promote(cursor); saveLocalStudy(); renderNotation();
    } else if (act === 'delete') {
      const kept = study.deleteLine(cursor);
      if (kept) {
        cursor = kept.length;
        rebuildPosition();
        saveLocalStudy();
        renderAll();
        scheduleAnalyze();
      }
    } else if (act === 'comment') {
      $('commentInput').focus();
      $('commentInput').select();
    } else if (act === 'clear-nag') {
      const node = currentNode();
      if (node) { node.nag = ''; saveLocalStudy(); renderNotation(); }
    }
  });
}
document.addEventListener('click', e => {
  if (moveCtxMenu && !moveCtxMenu.hidden && !moveCtxMenu.contains(e.target)) hideMoveCtxMenu();
});
document.addEventListener('keydown', e => {
  if (e.key === 'Escape') hideMoveCtxMenu();
});

// --- MyWork Local Folder & PGN Management ---
function setActiveMyWorkFile(path) {
  activeMyWorkPath = path;
  const badge = $('activeFileBadge');
  if (badge) {
    if (path) {
      badge.textContent = path;
      badge.hidden = false;
    } else {
      badge.hidden = true;
    }
  }
}

function collectFolderPaths(nodes, out = []) {
  for (const n of nodes) {
    if (n.kind === 'folder') {
      out.push(n.path);
      collectFolderPaths(n.children || [], out);
    }
  }
  return out;
}

function updateMergeButton() {
  const cnt = myWorkSelected.size;
  $('mwMergeCount').textContent = String(cnt);
  $('mwMergeBtn').disabled = cnt < 2;
}

function renderMyWorkNodes(nodes, container) {
  for (const n of nodes) {
    if (n.kind === 'folder') {
      const wrap = document.createElement('div');
      const row = document.createElement('div');
      row.className = 'mw-folder-row';
      const collapsed = myWorkCollapsed.has(n.path);
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'mw-folder-btn';
      btn.innerHTML = `<span>${collapsed ? '▸' : '▾'}</span> <svg><use href="#folder"/></svg> ${n.name}`;
      btn.onclick = () => {
        if (myWorkCollapsed.has(n.path)) myWorkCollapsed.delete(n.path);
        else myWorkCollapsed.add(n.path);
        loadMyWorkTree();
      };
      const del = document.createElement('button');
      del.type = 'button';
      del.className = 'mw-del';
      del.title = `Delete folder ${n.name}`;
      del.innerHTML = '<svg><use href="#trash"/></svg>';
      del.onclick = async () => {
        if (!window.confirm(`Delete folder "${n.path}" and everything inside it?`)) return;
        try {
          await bridgeFetch(`/api/mywork/item?path=${encodeURIComponent(n.path)}`, { method: 'DELETE' });
          toast(`Deleted ${n.path}`);
          loadMyWorkTree();
        } catch (err) { toast(`Delete failed: ${err.message}`); }
      };
      row.oncontextmenu = e => {
        showContextMenu(e, [
          { label: collapsed ? '▸ Expand Folder' : '▾ Collapse Folder', action: () => btn.click() },
          { label: '💾 Save Current Game Here', action: () => openSaveDialog(n.path, '') },
          'sep',
          { label: `✕ Delete "${n.name}"`, danger: true, action: () => del.click() },
        ]);
      };
      row.append(btn, del);
      wrap.append(row);
      if (!collapsed) {
        const ch = document.createElement('div');
        ch.className = 'mw-children';
        if (n.children && n.children.length) {
          renderMyWorkNodes(n.children, ch);
        } else {
          ch.innerHTML = '<div class="empty" style="padding:3px 6px;font-size:11.5px;">Empty folder</div>';
        }
        wrap.append(ch);
      }
      container.append(wrap);
    } else {
      const row = document.createElement('div');
      row.className = 'mw-file-row' + (activeMyWorkPath === n.path ? ' active-file' : '');
      const cb = document.createElement('input');
      cb.type = 'checkbox';
      cb.className = 'mw-check';
      cb.checked = myWorkSelected.has(n.path);
      cb.title = 'Select for Merge';
      cb.onchange = () => {
        if (cb.checked) myWorkSelected.add(n.path);
        else myWorkSelected.delete(n.path);
        updateMergeButton();
      };
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'mw-file-btn';
      btn.textContent = n.name;
      btn.title = n.path;
      btn.onclick = async () => {
        try {
          const data = await bridgeFetch(`/api/mywork/file?path=${encodeURIComponent(n.path)}`);
          importPgnText(data.pgn, '');
          setActiveMyWorkFile(n.path);
          loadMyWorkTree();
          toast(`Opened ${n.path}`);
        } catch (err) { toast(`Open failed: ${err.message}`); }
      };
      const del = document.createElement('button');
      del.type = 'button';
      del.className = 'mw-del';
      del.title = `Delete ${n.name}`;
      del.innerHTML = '<svg><use href="#trash"/></svg>';
      del.onclick = async () => {
        if (!window.confirm(`Delete "${n.path}"?`)) return;
        try {
          await bridgeFetch(`/api/mywork/item?path=${encodeURIComponent(n.path)}`, { method: 'DELETE' });
          myWorkSelected.delete(n.path);
          if (activeMyWorkPath === n.path) setActiveMyWorkFile(null);
          updateMergeButton();
          loadMyWorkTree();
          toast(`Deleted ${n.name}`);
        } catch (err) { toast(`Delete failed: ${err.message}`); }
      };
      row.oncontextmenu = e => {
        showContextMenu(e, [
          { label: '♟ Open in Board', action: () => btn.click() },
          { label: '💾 Save / Append Current Here', action: () => {
            const parts = n.path.split('/');
            const file = (parts.pop() || '').replace(/\.pgn$/i, '');
            openSaveDialog(parts.join('/'), file);
          } },
          { label: myWorkSelected.has(n.path) ? '☐ Unselect for Merge' : '☑ Select for Merge', action: () => { cb.checked = !cb.checked; cb.onchange(); } },
          'sep',
          { label: `✕ Delete "${n.name}"`, danger: true, action: () => del.click() },
        ]);
      };
      row.append(cb, btn, del);
      container.append(row);
    }
  }
}

async function loadMyWorkTree() {
  const treeEl = $('mwTree');
  if (!treeEl) return;
  try {
    const data = await bridgeFetch('/api/mywork/tree');
    const nodes = data.nodes || [];
    myWorkFolders = collectFolderPaths(nodes);
    const dl = $('myworkFolderList');
    if (dl) {
      dl.innerHTML = myWorkFolders.map(f => `<option value="${f}"></option>`).join('');
    }
    treeEl.innerHTML = '';
    if (!nodes.length) {
      treeEl.innerHTML = '<div class="empty">Your local <b>MyWork</b> folder is empty. Click <b>+ Folder</b> (e.g. <code>1. c4</code>) or <b>Save</b> to save your current study as a PGN.</div>';
    } else {
      renderMyWorkNodes(nodes, treeEl);
    }
  } catch (err) {
    treeEl.innerHTML = `<div class="empty">MyWork unavailable: ${err.message}</div>`;
  }
}

function openSaveDialog(prefillFolder = '', prefillFile = '') {
  $('saveError').textContent = '';
  let folder = prefillFolder;
  let file = prefillFile;
  if (!folder && !file && activeMyWorkPath) {
    const parts = activeMyWorkPath.split('/');
    file = (parts.pop() || '').replace(/\.pgn$/i, '');
    folder = parts.join('/');
  }
  $('saveFolderInput').value = folder;
  $('saveFileInput').value = file;
  const today = new Date().toISOString().slice(0, 10).replace(/-/g, '.');
  $('saveWhite').value = activeGameHeaders.white || '';
  $('saveBlack').value = activeGameHeaders.black || '';
  $('saveWhiteElo').value = activeGameHeaders.whiteElo || '';
  $('saveBlackElo').value = activeGameHeaders.blackElo || '';
  $('saveEvent').value = activeGameHeaders.event || '';
  $('saveSite').value = activeGameHeaders.site || '';
  $('saveDate').value = activeGameHeaders.date || today;
  $('saveRound').value = activeGameHeaders.round || '?';
  $('saveEco').value = activeGameHeaders.eco || '';
  $('saveResult').value = activeGameHeaders.result || '*';
  $('saveAnnotator').value = activeGameHeaders.annotator || '';
  loadMyWorkTree();
  $('saveDialog').showModal();
  $('saveFileInput').focus();
}

$('saveTodayBtn').onclick = () => {
  $('saveDate').value = new Date().toISOString().slice(0, 10).replace(/-/g, '.');
};

async function quickSaveMyWork() {
  openSaveDialog();
}

$('saveBtn').onclick = () => openSaveDialog();
$('mwSaveBtn').onclick = () => openSaveDialog();
$('saveForm').onsubmit = async e => {
  e.preventDefault();
  const folder = $('saveFolderInput').value.trim().replace(/^\/+|\/+$/g, '');
  const file = $('saveFileInput').value.trim().replace(/\.pgn$/i, '');
  if (!file) { $('saveError').textContent = 'Please enter a database / file name.'; return; }
  const relPath = folder ? `${folder}/${file}.pgn` : `${file}.pgn`;
  const mode = document.querySelector('input[name="saveMode"]:checked')?.value || 'append';
  activeGameHeaders = {
    white: $('saveWhite').value.trim(),
    black: $('saveBlack').value.trim(),
    whiteElo: $('saveWhiteElo').value.trim(),
    blackElo: $('saveBlackElo').value.trim(),
    event: $('saveEvent').value.trim() || file,
    site: $('saveSite').value.trim(),
    date: $('saveDate').value.trim(),
    round: $('saveRound').value.trim() || '?',
    eco: $('saveEco').value.trim().toUpperCase(),
    result: $('saveResult').value,
    annotator: $('saveAnnotator').value.trim(),
  };
  try {
    const pgn = buildRichPgnDocument(activeGameHeaders);
    const endpoint = mode === 'append' ? '/api/mywork/append' : '/api/mywork/file';
    const res = await bridgeFetch(endpoint, {
      method: 'POST',
      body: JSON.stringify({ path: relPath, pgn }),
    });
    setActiveMyWorkFile(res.path || relPath);
    $('saveDialog').close();
    loadMyWorkTree();
    toast(`${mode === 'append' ? 'Appended to' : 'Saved'} MyWork/${res.path || relPath}`);
  } catch (err) {
    $('saveError').textContent = err.message;
  }
};

$('mwNewFolderBtn').onclick = async () => {
  const name = window.prompt('New folder name inside MyWork (e.g. 1. c4 or 1. c4/Four Knights):');
  if (!name || !name.trim()) return;
  try {
    await bridgeFetch('/api/mywork/folder', {
      method: 'POST',
      body: JSON.stringify({ path: name.trim() }),
    });
    loadMyWorkTree();
    toast(`Created folder "${name.trim()}"`);
  } catch (err) { toast(`Folder error: ${err.message}`); }
};

$('mwMergeBtn').onclick = async () => {
  const paths = [...myWorkSelected];
  if (paths.length < 2) return;
  try {
    const mergedStudy = new Study();
    let mainPath = [];
    for (let i = 0; i < paths.length; i++) {
      const data = await bridgeFetch(`/api/mywork/file?path=${encodeURIComponent(paths[i])}`);
      const linePaths = Study.paths(data.pgn || '');
      for (let j = 0; j < linePaths.length; j++) {
        const sim = new Chess(Chess.START_FEN);
        const moves = [], labels = [];
        for (const tok of linePaths[j]) {
          const res = sim.play(tok);
          moves.push(res.uci);
          labels.push(res.san);
        }
        const added = mergedStudy.add({ moves, labels });
        if (i === 0 && j === 0) mainPath = added;
      }
    }
    startFen = Chess.START_FEN;
    study = mergedStudy;
    study.select(mainPath);
    cursor = 0;
    selected = null;
    shapes = [];
    rebuildPosition();
    saveLocalStudy();
    renderAll();
    scheduleAnalyze();
    setActiveMyWorkFile(null);
    toast(`Merged ${paths.length} PGNs — click Save to store the merged file`);
    const firstFolder = paths[0].includes('/') ? paths[0].split('/').slice(0, -1).join('/') : '';
    openSaveDialog(firstFolder, 'Merged_Lines');
  } catch (err) {
    toast(`Merge failed: ${err.message}`);
  }
};

$('mwSearchPosBtn').onclick = async () => {
  const box = $('mwSearchResults');
  box.hidden = false;
  box.innerHTML = '<div class="mw-search-head"><span>Searching MyWork for current position…</span></div>';
  try {
    const data = await bridgeFetch(`/api/mywork/search?fen=${encodeURIComponent(chess.fen())}`);
    const hits = data.hits || [];
    if (!hits.length) {
      box.innerHTML = `<div class="mw-search-head"><span>No MyWork files match this position</span><button type="button" id="mwCloseSearch" style="min-height:18px;padding:0 5px">✕</button></div>`;
    } else {
      const head = document.createElement('div');
      head.className = 'mw-search-head';
      head.innerHTML = `<span>${hits.length} matching file${hits.length === 1 ? '' : 's'} in MyWork</span><button type="button" id="mwCloseSearch" style="min-height:18px;padding:0 5px">✕</button>`;
      box.replaceChildren(head);
      for (const h of hits) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'mw-hit';
        btn.innerHTML = `<strong>${h.path}</strong><span>ply ${h.ply}${h.next_move ? ' · ' + h.next_move : ''}</span>`;
        btn.onclick = async () => {
          try {
            const f = await bridgeFetch(`/api/mywork/file?path=${encodeURIComponent(h.path)}`);
            importPgnText(f.pgn, '');
            setActiveMyWorkFile(h.path);
            go(Math.min(h.ply, study.line.length));
            loadMyWorkTree();
            toast(`Jumped to ${h.path} (ply ${h.ply})`);
          } catch (err) { toast(`Open failed: ${err.message}`); }
        };
        box.append(btn);
      }
    }
    const closeBtn = $('mwCloseSearch');
    if (closeBtn) closeBtn.onclick = () => { box.hidden = true; };
  } catch (err) {
    box.innerHTML = `<div class="mw-search-head"><span>Search error: ${err.message}</span></div>`;
  }
};

// Quadrant 3 segmented tab switcher (17M DB vs MyWork)
for (const btn of document.querySelectorAll('.seg-tab')) {
  btn.onclick = () => {
    const tab = btn.dataset.dbtab;
    for (const b of document.querySelectorAll('.seg-tab')) b.classList.toggle('active', b === btn);
    $('refDbView').hidden = tab !== 'ref';
    $('myWorkView').hidden = tab !== 'mywork';
    if (tab === 'mywork') loadMyWorkTree();
  };
}

$('smallerBtn').onclick = () => { cfg.fontSize = Math.max(11, cfg.fontSize - 1); writeJSON(STORAGE_CFG, cfg); renderNotation(); };
$('biggerBtn').onclick = () => { cfg.fontSize = Math.min(22, cfg.fontSize + 1); writeJSON(STORAGE_CFG, cfg); renderNotation(); };

function applyEngFontSize() {
  const sz = Math.max(10, Math.min(22, Number(cfg.engFontSize) || 13.5));
  document.documentElement.style.setProperty('--eng-font', `${sz}px`);
}
applyEngFontSize();
if ($('engFontSmaller')) $('engFontSmaller').onclick = () => { cfg.engFontSize = Math.max(10, (Number(cfg.engFontSize) || 13.5) - 1); writeJSON(STORAGE_CFG, cfg); applyEngFontSize(); };
if ($('engFontBigger')) $('engFontBigger').onclick = () => { cfg.engFontSize = Math.min(22, (Number(cfg.engFontSize) || 13.5) + 1); writeJSON(STORAGE_CFG, cfg); applyEngFontSize(); };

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

$('addBoardTabBtn').onclick = () => {
  switchMainView('board');
  createNewBoardTab();
};
$('newBtn').onclick = () => {
  switchMainView('board');
  createNewBoardTab();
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

// Local vs Cloud engine source 1-click toggle
function syncEngineSourceUi() {
  const cloud = isCloudMode();
  if ($('engSrcLocal')) $('engSrcLocal').classList.toggle('active', !cloud);
  if ($('engSrcCloud')) $('engSrcCloud').classList.toggle('active', cloud);
}
syncEngineSourceUi();

function stopBridgeAt(baseUrl) {
  fetch(`${baseUrl}/stop`, { method: 'POST', headers: authHeaders() }).catch(() => {});
}

if ($('engSrcLocal')) {
  $('engSrcLocal').onclick = () => {
    if (!isCloudMode()) return;
    const prevCloud = bridgeBaseUrl();
    stopBridgeAt(prevCloud);
    cfg.engineSource = 'local';
    writeJSON(STORAGE_CFG, cfg);
    syncEngineSourceUi();
    connectBridge();
    toast('Stopped cloud engines → Switched to Local PC (8787)');
  };
}
if ($('engSrcCloud')) {
  $('engSrcCloud').onclick = () => {
    if (isCloudMode()) return;
    stopBridgeAt(localBaseUrl());
    cfg.engineSource = 'cloud';
    if (!cfg.cloudUrl) cfg.cloudUrl = 'http://127.0.0.1:8788';
    writeJSON(STORAGE_CFG, cfg);
    syncEngineSourceUi();
    connectBridge();
    toast(`Stopped local engines → Switched to ☁ Cloud (${cfg.cloudUrl})`);
  };
}
// If page opens in Cloud mode, ensure local engines on 8787 are stopped so local CPU/GPU stay at 0%.
if (isCloudMode()) stopBridgeAt(localBaseUrl());

// Individual Engine Visibility & Start/Stop Switches
function syncEngineTogglesUi() {
  const sfVis = cfg.sfVisible !== false;
  const lc0Vis = cfg.lc0Visible !== false;
  const sfOn = cfg.sfEnabled !== false;
  const lc0On = cfg.lc0Enabled !== false;

  $('sfPane').hidden = !sfVis;
  $('lc0Pane').hidden = !lc0Vis;
  if ($('splitEng')) $('splitEng').hidden = !(sfVis && lc0Vis);
  if (sfVis && lc0Vis) {
    const pct = cfg.splitEng || 50;
    $('sfPane').style.flex = `0 0 ${pct}%`;
    $('lc0Pane').style.flex = `1 1 ${100 - pct}%`;
  } else if (sfVis) {
    $('sfPane').style.flex = '1 1 100%';
  } else if (lc0Vis) {
    $('lc0Pane').style.flex = '1 1 100%';
  }
  $('sfShowToggle').classList.toggle('active', sfVis);
  $('lc0ShowToggle').classList.toggle('active', lc0Vis);
  $('sfRunToggle').classList.toggle('on', sfOn);
  $('sfRunToggle').setAttribute('aria-checked', String(sfOn));
  $('lc0RunToggle').classList.toggle('on', lc0On);
  $('lc0RunToggle').setAttribute('aria-checked', String(lc0On));
}
syncEngineTogglesUi();

$('sfShowToggle').onclick = () => {
  cfg.sfVisible = cfg.sfVisible === false;
  if (!cfg.sfVisible) cfg.sfEnabled = false;
  writeJSON(STORAGE_CFG, cfg);
  syncEngineTogglesUi();
  scheduleAnalyze();
};
$('lc0ShowToggle').onclick = () => {
  cfg.lc0Visible = cfg.lc0Visible === false;
  if (!cfg.lc0Visible) cfg.lc0Enabled = false;
  writeJSON(STORAGE_CFG, cfg);
  syncEngineTogglesUi();
  scheduleAnalyze();
};
$('sfRunToggle').onclick = () => {
  cfg.sfEnabled = cfg.sfEnabled === false;
  writeJSON(STORAGE_CFG, cfg);
  syncEngineTogglesUi();
  if (cfg.sfEnabled && analyzePaused) {
    analyzePaused = false;
    $('analyzeToggleText').textContent = 'Running';
    $('analyzeToggleBtn').querySelector('use').setAttribute('href', '#pause');
  }
  scheduleAnalyze();
};
$('lc0RunToggle').onclick = () => {
  cfg.lc0Enabled = cfg.lc0Enabled === false;
  writeJSON(STORAGE_CFG, cfg);
  syncEngineTogglesUi();
  if (cfg.lc0Enabled && analyzePaused) {
    analyzePaused = false;
    $('analyzeToggleText').textContent = 'Running';
    $('analyzeToggleBtn').querySelector('use').setAttribute('href', '#pause');
  }
  scheduleAnalyze();
};

// Dual engine controls (independent MultiPV + CPUs/Parameters per engine)
$('sfMultipvVal').textContent = String(cfg.sfMultipv || 3);
$('lc0MultipvVal').textContent = String(cfg.lc0Multipv || 3);
$('sfLinesMinus').onclick = () => {
  cfg.sfMultipv = Math.max(1, (cfg.sfMultipv || 3) - 1);
  $('sfMultipvVal').textContent = String(cfg.sfMultipv);
  writeJSON(STORAGE_CFG, cfg);
  scheduleAnalyze();
};
$('sfLinesPlus').onclick = () => {
  cfg.sfMultipv = Math.min(8, (cfg.sfMultipv || 3) + 1);
  $('sfMultipvVal').textContent = String(cfg.sfMultipv);
  writeJSON(STORAGE_CFG, cfg);
  scheduleAnalyze();
};
$('lc0LinesMinus').onclick = () => {
  cfg.lc0Multipv = Math.max(1, (cfg.lc0Multipv || 3) - 1);
  $('lc0MultipvVal').textContent = String(cfg.lc0Multipv);
  writeJSON(STORAGE_CFG, cfg);
  scheduleAnalyze();
};
$('lc0LinesPlus').onclick = () => {
  cfg.lc0Multipv = Math.min(8, (cfg.lc0Multipv || 3) + 1);
  $('lc0MultipvVal').textContent = String(cfg.lc0Multipv);
  writeJSON(STORAGE_CFG, cfg);
  scheduleAnalyze();
};

function openEngineParams(engineId) {
  activeEngParamsTarget = engineId;
  const isSf = engineId === 'stockfish';
  $('engParamsTitle').textContent = isSf ? 'Stockfish CPUs & Parameters' : 'Lc0 Threads & Parameters';
  $('sfParamsFields').hidden = !isSf;
  $('lc0ParamsFields').hidden = isSf;
  if (isSf) {
    $('pSfThreads').value = cfg.sfThreads || 8;
    $('pSfHash').value = cfg.sfHash || 1024;
    $('pSfMultiPv').value = cfg.sfMultipv || 3;
  } else {
    $('pLc0Threads').value = cfg.lc0Threads || 2;
    $('pLc0MultiPv').value = cfg.lc0Multipv || 3;
  }
  $('engineParamsDialog').showModal();
}
$('sfParamsBtn').onclick = () => openEngineParams('stockfish');
$('lc0ParamsBtn').onclick = () => openEngineParams('lc0');
$('engineParamsForm').onsubmit = async e => {
  e.preventDefault();
  const isSf = activeEngParamsTarget === 'stockfish';
  const options = {};
  let multipv = 3;
  if (isSf) {
    cfg.sfThreads = Number($('pSfThreads').value) || 4;
    cfg.sfHash = Number($('pSfHash').value) || 1024;
    cfg.sfMultipv = Math.max(1, Math.min(10, Number($('pSfMultiPv').value) || 3));
    $('sfMultipvVal').textContent = String(cfg.sfMultipv);
    options.Threads = String(cfg.sfThreads);
    options.Hash = String(cfg.sfHash);
    options['Move Overhead'] = String(Number($('pSfOverhead').value) || 10);
    multipv = cfg.sfMultipv;
  } else {
    cfg.lc0Threads = Number($('pLc0Threads').value) || 2;
    cfg.lc0Multipv = Math.max(1, Math.min(10, Number($('pLc0MultiPv').value) || 3));
    $('lc0MultipvVal').textContent = String(cfg.lc0Multipv);
    options.Threads = String(cfg.lc0Threads);
    options.NNCacheSize = String(Number($('pLc0Cache').value) || 200000);
    options.MinibatchSize = String(Number($('pLc0Batch').value) || 256);
    multipv = cfg.lc0Multipv;
  }
  writeJSON(STORAGE_CFG, cfg);
  try {
    await bridgeFetch('/engine/options', {
      method: 'POST',
      body: JSON.stringify({ engine: activeEngParamsTarget, options, multipv }),
    });
    $('engineParamsDialog').close();
    toast(`Applied ${isSf ? 'Stockfish' : 'Lc0'} parameters`);
  } catch (err) {
    toast(`Failed to apply options: ${err.message}`);
  }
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
    const chip = $('cloudTimerChip');
  if (chip) {
    if (!connected || !isCloudMode()) {
      chip.hidden = true;
    } else if (!timerState.enabled) {
      chip.hidden = false;
      chip.classList.remove('warn');
      chip.textContent = '☁ Manual';
    } else {
      const rem = Math.max(0, timerState.remaining_seconds ?? 0);
      chip.hidden = false;
      chip.classList.toggle('warn', timerState.warning_active || rem <= 300);
      chip.textContent = `⏱ ${Math.floor(rem / 60)}m`;
    }
  }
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

// Freeze DB position + Temp board Restore / Keep as Tab
$('dbFreezeBtn').onclick = () => {
  if (frozenDbFen) {
    frozenDbFen = null;
    $('dbFreezeBtn').classList.remove('active');
    $('dbFreezeBtn').textContent = '📌 Freeze';
    loadDatabase(true);
    toast('DB unfrozen (tracking board position)');
  } else {
    frozenDbFen = chess.fen();
    $('dbFreezeBtn').classList.add('active');
    $('dbFreezeBtn').textContent = '📌 Frozen';
    loadDatabase(true);
    toast('DB frozen at current position — browse games freely!');
  }
};
$('dbRestoreBtn').onclick = restoreFromTempBoard;
$('dbKeepTabBtn').onclick = keepTempAsPermanentTab;

// Database filter chips (cycle include -> exclude -> include) + Elite ≥2400 toggle
$('eliteToggle').onclick = () => {
  const on = !$('eliteToggle').classList.contains('active');
  $('eliteToggle').classList.toggle('active', on);
  $('filterElo').value = on ? '2400' : '0';
  loadDatabase(true);
};
for (const chip of document.querySelectorAll('#dbFilters .chip[data-cat]')) {
  chip.onclick = () => {
    const cat = chip.dataset.cat;
    dbFilters[cat] = dbFilters[cat] === 'include' ? 'exclude' : 'include';
    chip.classList.toggle('active', dbFilters[cat] === 'include');
    chip.classList.toggle('excluded', dbFilters[cat] === 'exclude');
    loadDatabase(true);
  };
}
$('filterElo').onchange = () => {
  $('eliteToggle').classList.toggle('active', Number($('filterElo').value) >= 2400);
  loadDatabase(true);
};
$('filterYear').onchange = () => loadDatabase(true);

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

// Cloud / Vast.ai SSH Dialog tabs & tunnel helper
for (const btn of document.querySelectorAll('[data-conntab]')) {
  btn.onclick = () => {
    const t = btn.dataset.conntab;
    for (const b of document.querySelectorAll('[data-conntab]')) b.classList.toggle('active', b === btn);
    $('connTabSsh').hidden = t !== 'ssh';
    $('connTabApi').hidden = t !== 'api';
  };
}
$('sshPasteInput').oninput = () => {
  const raw = $('sshPasteInput').value.trim();
  const portMatch = raw.match(/-p\s+(\d+)/);
  const hostMatch = raw.match(/([a-zA-Z0-9._-]+@[a-zA-Z0-9._-]+)/);
  if (hostMatch) {
    const port = portMatch ? portMatch[1] : '22';
    $('sshTunnelOut').value = `ssh -N -L 8788:127.0.0.1:8787 ${hostMatch[1]} -p ${port}`;
  } else if (raw.includes(':')) {
    const [host, port] = raw.split(':');
    $('sshTunnelOut').value = `ssh -N -L 8788:127.0.0.1:8787 root@${host} -p ${port}`;
  } else {
    $('sshTunnelOut').value = '';
  }
};
$('copySshTunnelBtn').onclick = () => {
  if ($('sshTunnelOut').value) copyText($('sshTunnelOut').value, 'Copied SSH tunnel command');
};

if ($('cloudTimerChip')) {
  $('cloudTimerChip').onclick = () => {
    $('bridgeUrlInput').value = cfg.cloudUrl || cfg.bridgeUrl || 'http://127.0.0.1:8788';
    $('bridgeTokenInput').value = cfg.bridgeToken || '';
    for (const b of document.querySelectorAll('[data-conntab]')) b.classList.toggle('active', b.dataset.conntab === 'api');
    $('connTabSsh').hidden = true;
    $('connTabApi').hidden = false;
    $('connDialog').showModal();
  };
}

$('connBtn').onclick = () => {
  $('bridgeUrlInput').value = cfg.cloudUrl || cfg.bridgeUrl || 'http://127.0.0.1:8788';
  $('bridgeTokenInput').value = cfg.bridgeToken || '';
  $('connDialog').showModal();
};
$('connForm').onsubmit = e => {
  e.preventDefault();
  const entered = $('bridgeUrlInput').value.trim();
  cfg.bridgeUrl = entered;
  if (entered) {
    cfg.cloudUrl = entered;
    cfg.engineSource = 'cloud';
  } else {
    cfg.engineSource = 'local';
  }
  cfg.bridgeToken = $('bridgeTokenInput').value.trim();
  writeJSON(STORAGE_CFG, cfg);
  syncEngineSourceUi();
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
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
    e.preventDefault();
    quickSaveMyWork();
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') {
    e.preventDefault();
    openFilterDialog();
    return;
  }
  if (!$('databasesView').hidden) {
    if (e.target.matches('input, textarea, select')) return;
    if (e.key === 'ArrowLeft') { e.preventDefault(); stepMiniGame(miniCursor - 1); }
    else if (e.key === 'ArrowRight') { e.preventDefault(); stepMiniGame(miniCursor + 1); }
    else if (e.key === 'Home') { e.preventDefault(); stepMiniGame(0); }
    else if (e.key === 'End') { e.preventDefault(); stepMiniGame(miniGameMoves.length - 1); }
    return;
  }
  if (varPopupState) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      varPopupState.selIdx = (varPopupState.selIdx + 1) % varPopupState.children.length;
      renderVarPopup();
      return;
    }
    if (e.key === 'ArrowUp') {
      e.preventDefault();
      varPopupState.selIdx = (varPopupState.selIdx - 1 + varPopupState.children.length) % varPopupState.children.length;
      renderVarPopup();
      return;
    }
    if (e.key === 'Enter' || e.key === 'ArrowRight') {
      e.preventDefault();
      pickVarPopup(varPopupState.selIdx);
      return;
    }
    if (e.key === 'Escape' || e.key === 'ArrowLeft') {
      e.preventDefault();
      hideVarPopup();
      return;
    }
  }
  if (e.target.matches('input, textarea, select')) return;
  if (e.key === 'ArrowLeft') { e.preventDefault(); go(cursor - 1); }
  else if (e.key === 'ArrowRight') {
    e.preventDefault();
    if (!showVarPopup()) go(cursor + 1);
  }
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
