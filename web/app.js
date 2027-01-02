'use strict';

const $ = id => document.getElementById(id);
const FILES = 'abcdefgh';
const STORAGE_STUDY = 'chess-cloud-study-v1';
const STORAGE_BOARDS = 'chess-cloud-boards-v1';
const STORAGE_CFG = 'chess-cloud-cfg-v1';

const escHtml = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

const glyph = p => {
  const side = p === p.toUpperCase() ? 'w' : 'b';
  return `<img aria-hidden="true" draggable="false" class="piece" src="/pieces/${side}${p.toUpperCase()}.svg" alt="">`;
};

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
  sfThreads: null, // Null until someone picks a number. See sfThreadCount.
  sfHash: null,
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
// The former layout C was the Detailed layout's table view, so its users land there.
if (cfg.homeLayout === 'C') {
  cfg.homeLayout = 'A';
  cfg.homeViewMode = 'list';
}
let boards = [];
let activeBoardId = null;
let boardSeq = 1;
let frozenDbFen = null; // When set, DB lookups stay locked to this position
let tempBoardBackup = null; // Snapshot of original board when previewing DB games in-place
let activeEngParamsTarget = 'stockfish';
let setupFenDirty = false;
let activeMyWorkPath = null;
let activeMyWorkGameIndex = null;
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
let activeDbFilter = { white: '', black: '', event: '', eco: '', result: 'any', minElo: 0, minYear: 0, maxYear: 0, sort: 'relevance' };
let setupPieces = {};
let setupTool = 'P'; // piece char or 'erase'
let startFen = Chess.START_FEN;
let activeVariant = 'standard';
let selectedDrop = null; // Crazyhouse pocket piece char ('P'|'N'|'B'|'R'|'Q')

function normVariant(v) {
  return typeof Chess.normalizeVariant === 'function' ? Chess.normalizeVariant(v) : 'standard';
}
function variantStartFen(v) {
  return typeof Chess.startFenForVariant === 'function' ? Chess.startFenForVariant(v) : Chess.START_FEN;
}
function variantDisplayName(v) {
  return typeof Chess.variantLabel === 'function' ? Chess.variantLabel(v) : 'Standard';
}
function variantPgnTag(v) {
  return typeof Chess.variantPgnLabel === 'function' ? Chess.variantPgnLabel(v) : '';
}
function extractPgnVariant(pgnText) {
  if (typeof Study.extractVariantHeader === 'function') return Study.extractVariantHeader(pgnText || '');
  const m = String(pgnText || '').match(/\[Variant\s+"([^"]+)"\]/i);
  return m ? m[1] : '';
}

let study = new Study();
let cursor = 0; // index into study.line (0 = start position)
let chess = new Chess(startFen, activeVariant);
let flipped = false;
let selected = null;
let drag = null;
let rdrag = null;
let shapes = [];
let toastTimer = null;
let analyzePaused = true;
let analyzePending = false;
let analyzeDebounce = null;

// --- Bridge & Dual Engine State ---
let ws = null;
let wsReconnectTimer = null;
let connected = false;
let bridgeStatus = null;
let engineLines = { stockfish: {}, stockfish_b: {}, lc0: {} }; // engine -> { multipv: info }
const compareState = {
  active: false,
  linked: false,
  mirroring: false,
  baseFen: Chess.START_FEN,
  baseMovesUci: [],
  baseNode: null, // notation tree node where Compare started so Board B writes directly as a variation
  movesB: [], // [{ uci, san }]
  cursorB: 0,
  selectedB: null,
  chessB: new Chess(Chess.START_FEN),
  threadsEach: 4,
};
let engineMeta = { stockfish: {}, lc0: {} };
let timerTick = null;
let timerState = { enabled: false, remaining_seconds: null, warning_active: false };

// --- Database Filter State (Default: Elite ≥2400, Classical/Rapid/ICCF, Online & Blitz & Engine off, FICS always removed) ---
let dbFilters = {
  classical: 'include',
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
  // Keep Reference DB & MyWork requests on the local host so you can pair local DB with remote cloud engines!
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
let nodeFenCache = new WeakMap();
let nodeFenCacheStartFen = null;

function resetNodeFenCache() {
  nodeFenCache = new WeakMap();
  nodeFenCacheStartFen = `${activeVariant}|${startFen}`;
}

function rebuildPosition(prevCursor = -1) {
  const cacheKey = `${activeVariant}|${startFen}`;
  if (nodeFenCacheStartFen !== cacheKey) {
    resetNodeFenCache();
  }
  // Fast O(1) single-step forward along current line
  if (prevCursor >= 0 && cursor === prevCursor + 1 && cursor <= study.line.length) {
    const node = study.line[cursor - 1];
    const cached = nodeFenCache.get(node);
    if (cached) {
      chess = new Chess(cached, activeVariant);
    } else {
      chess.play(node.move);
      nodeFenCache.set(node, chess.fen());
    }
    if (typeof restoreCachedEvalBar === 'function') restoreCachedEvalBar();
    return;
  }
  // Fast O(1) jump/step-back when target node's post-move FEN is already cached
  if (cursor === 0) {
    chess = new Chess(startFen, activeVariant);
    if (typeof restoreCachedEvalBar === 'function') restoreCachedEvalBar();
    return;
  }
  const targetNode = study.line[cursor - 1];
  const cachedTargetFen = targetNode ? nodeFenCache.get(targetNode) : null;
  if (cachedTargetFen) {
    chess = new Chess(cachedTargetFen, activeVariant);
    if (typeof restoreCachedEvalBar === 'function') restoreCachedEvalBar();
    return;
  }
  // Fallback: replay from startFen (or nearest cached ancestor) and populate WeakMap cache
  let startIdx = 0;
  for (let i = cursor - 2; i >= 0; i--) {
    const ancFen = nodeFenCache.get(study.line[i]);
    if (ancFen) {
      chess = new Chess(ancFen, activeVariant);
      startIdx = i + 1;
      break;
    }
  }
  if (startIdx === 0) {
    chess = new Chess(startFen, activeVariant);
  }
  for (let i = startIdx; i < cursor && i < study.line.length; i++) {
    chess.play(study.line[i].move);
    nodeFenCache.set(study.line[i], chess.fen());
  }
  if (typeof restoreCachedEvalBar === 'function') restoreCachedEvalBar();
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
  cur.variant = activeVariant;
  cur.root = study.root;
  cur.lineMoves = study.line.map(n => n.move);
  cur.cursor = cursor;
  cur.flipped = flipped;
  cur.activeMyWorkPath = activeMyWorkPath;
  cur.activeMyWorkGameIndex = activeMyWorkGameIndex;
  cur.activeMyWorkFingerprint = activeMyWorkFingerprint;
  cur.headers = { ...activeGameHeaders };
}

function readSessionJSON(k) { try { return JSON.parse(sessionStorage.getItem(k)); } catch { return null; } }
let _sessionWarned = false;
function writeSessionJSON(k, v) {
  try {
    sessionStorage.setItem(k, JSON.stringify(v));
  } catch (err) {
    if (!_sessionWarned) {
      _sessionWarned = true;
      console.warn(`Session storage write failed for ${k}:`, err);
    }
  }
}

let persistBoardsTimer = null;
function persistBoards() {
  clearTimeout(persistBoardsTimer);
  persistBoardsTimer = null;
  snapshotActiveBoard();
  writeSessionJSON(STORAGE_BOARDS, {
    activeBoardId,
    boardSeq,
    boards,
  });
}

function schedulePersistBoards() {
  snapshotActiveBoard();
  if (persistBoardsTimer) return;
  persistBoardsTimer = setTimeout(() => {
    persistBoardsTimer = null;
    writeSessionJSON(STORAGE_BOARDS, {
      activeBoardId,
      boardSeq,
      boards,
    });
  }, 300);
}

function isAnyEngineRunning() {
  return Boolean(connected && !analyzePaused && (cfg.sfEnabled !== false || cfg.lc0Enabled !== false || compareState.active));
}

const boardCollapsedGroups = new Set();
const BOARD_GROUP_PALETTE = ['#7c3aed', '#2563eb', '#059669', '#d97706', '#db2777', '#0891b2'];
let draggedBoardTabId = null;

function moveBoardToGroup(boardId, dbPath) {
  const b = boards.find(x => x.id === boardId);
  if (!b) return;
  if (b.activeMyWorkPath === dbPath) return;
  b.activeMyWorkPath = dbPath || null;
  b.activeMyWorkGameIndex = null; // New target DB -> first Ctrl+S appends, then updates in-place
  if (b.id === activeBoardId) {
    setActiveMyWorkFile(dbPath || null, null);
  }
  if (dbPath) boardCollapsedGroups.delete(dbPath);
  persistBoards();
  renderBoardsBar();
  const label = dbPath ? dbPath.split('/').pop().replace(/\.pgn$/i, '') : 'Ungrouped';
  toast(dbPath ? `Moved "${b.title}" into ${label} (Ctrl+S saves there)` : `Removed "${b.title}" from group`);
}

function boardGroupColor(name) {
  let h = 0;
  for (let i = 0; i < name.length; i++) h = ((h << 5) - h + name.charCodeAt(i)) | 0;
  return BOARD_GROUP_PALETTE[Math.abs(h) % BOARD_GROUP_PALETTE.length];
}

function makeBoardTabEl(b, engActive, onBoardView) {
  const isAct = onBoardView && b.id === activeBoardId;
  const tab = document.createElement('div');
  tab.className = 'board-tab' + (isAct ? ' active' : '');
  tab.role = 'tab';
  tab.draggable = true;
  tab.title = b.title + (b.activeMyWorkPath ? ` · ${b.activeMyWorkPath}` : ' · Drag onto a database group to link') + (isAct && engActive ? ' · Engine running' : '');
  tab.ondragstart = e => {
    draggedBoardTabId = b.id;
    e.dataTransfer.effectAllowed = 'move';
    e.dataTransfer.setData('text/x-talon-board', b.id);
  };
  tab.ondragend = () => {
    draggedBoardTabId = null;
    for (const el of document.querySelectorAll('.group-drop-target')) el.classList.remove('group-drop-target');
  };
  if (isAct && engActive) {
    const dot = document.createElement('span');
    dot.className = 'tab-eng-dot';
    dot.title = 'Engine running on this board';
    tab.append(dot);
  }
  const label = document.createElement('span');
  label.className = 'board-tab-title';
  label.textContent = b.title;
  tab.append(label);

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

  tab.onclick = () => {
    switchToBoard(b.id);
    switchMainView('board');
  };
  tab.onauxclick = e => {
    if (e.button === 1) { e.preventDefault(); closeBoardTab(b.id); }
  };
  tab.oncontextmenu = e => {
    const activeGroups = [...new Set(boards.map(x => x.activeMyWorkPath).filter(Boolean))];
    const moveItems = activeGroups
      .filter(p => p !== b.activeMyWorkPath)
      .map(p => ({
        label: `↳ Move to ${p.split('/').pop().replace(/\.pgn$/i, '')} Group`,
        action: () => moveBoardToGroup(b.id, p),
      }));
    if (b.activeMyWorkPath) {
      moveItems.push({ label: '↳ Ungroup Board', action: () => moveBoardToGroup(b.id, null) });
    }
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
      ...(b.activeMyWorkPath ? [{ label: `📂 Open ${b.activeMyWorkPath}`, action: () => {
        switchMainView('databases');
        openOrFocusDbmTab('mywork', b.activeMyWorkPath, b.activeMyWorkPath.split('/').pop().replace(/\.pgn$/i, ''));
      } }] : []),
      ...(moveItems.length ? ['sep', ...moveItems] : []),
      'sep',
      { label: '✕ Close Board', danger: true, action: () => closeBoardTab(b.id) },
      { label: '✕ Close Other Boards', danger: true, disabled: boards.length <= 1, action: () => {
        boards = boards.filter(x => x.id === b.id);
        switchToBoard(b.id);
      } },
    ]);
  };
  return tab;
}

const DB_ICON_DEFS = {
  crown:  { label: 'Crown (Reference)', color: '#f59e0b', svg: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M3 18h18v2H3v-2zm0-2L5 7l4.5 4L12 5l2.5 6L19 7l2 9H3z"/></svg>' },
  heart:  { label: 'Heart (My / Online Games)', color: '#ef4444', svg: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M12 21.35l-1.45-1.32C5.4 15.36 2 12.28 2 8.5 2 5.42 4.42 3 7.5 3c1.74 0 3.41.81 4.5 2.09C13.09 3.81 14.76 3 16.5 3 19.58 3 22 5.42 22 8.5c0 3.78-3.4 6.86-8.55 11.54L12 21.35z"/></svg>' },
  book:   { label: 'Book (Repertoire / Prep)', color: '#6366f1', svg: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M18 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V4a2 2 0 0 0-2-2zM9 4h2v5l-1-.75L9 9V4zm9 16H6V4h1v9l3-2.25L13 13V4h5v16z"/></svg>' },
  trophy: { label: 'Trophy (Tournament / TT)', color: '#d97706', svg: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M19 5h-2V3H7v2H5a2 2 0 0 0-2 2v1c0 2.55 1.92 4.63 4.39 4.94A5.01 5.01 0 0 0 11 15.9V19H7v2h10v-2h-4v-3.1a5.01 5.01 0 0 0 3.61-2.96C19.08 12.63 21 10.55 21 8V7a2 2 0 0 0-2-2zM5 8V7h2v3.82C5.84 10.4 5 9.3 5 8zm14 0c0 1.3-.84 2.4-2 2.82V7h2v1z"/></svg>' },
  star:   { label: 'Star (Favorites)', color: '#eab308', svg: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M12 2l3.09 6.26L22 9.27l-5 4.87L18.18 21 12 17.77 5.82 21 7 14.14 2 9.27l6.91-1.01L12 2z"/></svg>' },
  bolt:   { label: 'Bolt (Tactics / Blitz)', color: '#10b981', svg: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M13 2L4 14h7l-1 8 9-12h-7l1-8z"/></svg>' },
  pawn:   { label: 'Chess (General DB)', color: '#0ea5e9', svg: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M12 3a3 3 0 1 0 0 6 3 3 0 0 0 0-6zm-2.5 7c-.8 0-1.5.7-1.5 1.5 0 .6.4 1.1.9 1.4L7.5 18H16.5l-1.4-5.1c.5-.3.9-.8.9-1.4 0-.8-.7-1.5-1.5-1.5h-5zM6 19v2h12v-2H6z"/></svg>' },
};

function formatGameCountShort(n) {
  const v = Number(n) || 0;
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(1)}M`;
  if (v >= 1_000) return `${(v / 1_000).toFixed(1)}k`;
  return v.toLocaleString();
}

// The reference database is the sample that comes with Talon, which can be deleted.
let refDbIsStarter = false;

function getRefDbShortLabel() {
  return (cfg.refDbName || '').trim() || (refDbIsStarter ? 'Sample Reference Games' : 'Reference DB');
}

function getRefDbLabel(count = null) {
  const n = count != null ? Number(count) || 0 : (cachedDbCatalog?.refCount || 0);
  const base = getRefDbShortLabel();
  return n > 0 ? `${base} (${formatGameCountShort(n)})` : base;
}

function getDbIconKey(dbKey, title = '') {
  const custom = cfg.dbIcons && cfg.dbIcons[dbKey];
  if (custom && DB_ICON_DEFS[custom]) return custom;
  if (dbKey === 'baza') return 'crown';
  const hay = `${dbKey || ''} ${title || ''}`.toLowerCase();
  if (/(online|my\s*games|mygames|chess\.?com|lichess)/.test(hay)) return 'heart';
  if (/(repertoire|prep|opening|white|black|sicilian|french|caro|italian|meran|kid|najdorf|qgd|slav|nimzo|ruy)/.test(hay)) return 'book';
  if (/(titled|tuesday|tourn|otb|champ|open|match|olympiad)/.test(hay)) return 'trophy';
  if (/(tactic|puzzle|endgame|blitz|bullet|study)/.test(hay)) return 'bolt';
  return 'pawn';
}

function renderDbIconHtml(dbKey, title = '', onColoredPill = false) {
  const k = getDbIconKey(dbKey, title);
  const def = DB_ICON_DEFS[k] || DB_ICON_DEFS.pawn;
  const col = onColoredPill ? '#ffffff' : def.color;
  return `<span class="db-ico" style="color:${col}" title="${escHtml(def.label)}">${def.svg}</span>`;
}

function renderBoardsBar() {
  const list = $('boardsList');
  if (!list) return;
  const engActive = isAnyEngineRunning();
  const onDbHome = !$('databasesView')?.hidden && !$('databasesView')?.classList.contains('db-opened');
  const onBoardView = $('databasesView')?.hidden !== false;
  const frag = document.createDocumentFragment();

  // Pinned Home tab: always jumps back to All Databases homepage
  const homeBtn = document.createElement('button');
  homeBtn.type = 'button';
  homeBtn.className = 'board-home-tab' + (onDbHome ? ' active' : '');
  homeBtn.title = 'Return to Home';
  homeBtn.innerHTML = `${TalonLibrary.icon('library')}Home`;
  homeBtn.onclick = () => {
    closeDatabaseFullView();
    switchMainView('databases');
    renderBoardsBar();
  };
  frag.append(homeBtn);

  // Group boards by their linked MyWork database (Firefox Tab Groups style)
  // Also include any opened database from dbmOpenTabs even if it has 0 open boards yet
  const grouped = new Map();
  const ungrouped = [];
  for (const t of dbmOpenTabs) {
    const key = t.kind === 'baza' ? '__baza__' : t.path;
    if (!grouped.has(key)) grouped.set(key, []);
  }
  for (const b of boards) {
    if (b.activeMyWorkPath) {
      if (!grouped.has(b.activeMyWorkPath)) grouped.set(b.activeMyWorkPath, []);
      grouped.get(b.activeMyWorkPath).push(b);
    } else {
      ungrouped.push(b);
    }
  }

  for (const [dbPath, grpBoards] of grouped.entries()) {
    const isBaza = dbPath === '__baza__';
    const other = TalonDatabases.get(dbPath);
    const isDossier = !isBaza && TalonDossier.isTab(dbPath);
    const isMyWork = !isBaza && !other && !isDossier;
    const grpName = isBaza ? getRefDbLabel() : other?.title || (isDossier ? dbmOpenTabs.find(t => t.path === dbPath).label : dbPath.split('/').pop().replace(/\.pgn$/i, ''));
    const openTab = () => openOrFocusDbmTab(isBaza ? 'baza' : other ? 'other' : isDossier ? 'dossier' : 'mywork', isBaza ? null : dbPath, grpName);
    const isViewingThisDb = !$('databasesView')?.hidden
      && $('databasesView')?.classList.contains('db-opened')
      && dbmActiveTabId === (isBaza ? 'baza' : `mw:${dbPath}`);
    const collapsed = boardCollapsedGroups.has(dbPath);
    const wrap = document.createElement('div');
    wrap.className = 'board-tab-group';
    wrap.style.setProperty('--grp-base', isBaza ? '#3b82f6' : boardGroupColor(grpName));
    if (isMyWork) {
      wrap.ondragover = e => {
        if (!draggedBoardTabId && !draggedMultiGameEntries?.length && !draggedDbGames?.length) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = draggedBoardTabId ? 'move' : 'copy';
        wrap.classList.add('group-drop-target');
      };
      wrap.ondragleave = e => {
        if (!wrap.contains(e.relatedTarget)) wrap.classList.remove('group-drop-target');
      };
      wrap.ondrop = async e => {
        wrap.classList.remove('group-drop-target');
        if (draggedBoardTabId) {
          e.preventDefault();
          e.stopPropagation();
          const id = draggedBoardTabId;
          draggedBoardTabId = null;
          moveBoardToGroup(id, dbPath);
          return;
        }
        const entries = draggedMultiGameEntries?.length ? draggedMultiGameEntries.slice()
          : (draggedDbGames?.length ? draggedDbGames.map(g => ({
              g,
              loadPgn: async () => g.pgn || (g._myworkPath ? fetchSingleMyWorkGamePgn(g._myworkPath, g._myworkGameIndex) : (await bridgeFetch(`/api/db/game/${g.id}`)).pgn),
            })) : null);
        if (entries && entries.length) {
          e.preventDefault();
          e.stopPropagation();
          draggedMultiGameEntries = null;
          draggedDbGames = null;
          await appendGameEntriesToMyWorkDb(dbPath, entries);
        }
      };
    }

    const pill = document.createElement('button');
    pill.type = 'button';
    pill.className = 'board-group-pill' + (isViewingThisDb ? ' active-db' : '');
    pill.title = isBaza
      ? `Click to open ${getRefDbLabel()}`
      : isDossier ? `Dossier: ${dbPath.slice(8)}`
      : `${other?.path || dbPath} · Click to open database · Click × to close tab`;
    const pillLbl = document.createElement('span');
    pillLbl.innerHTML = (isDossier ? `<span class="d-pill">${TalonLibrary.icon('star')}</span>` : renderDbIconHtml(isBaza ? 'baza' : dbPath, grpName, true))
      + escHtml((collapsed && grpBoards.length) ? `${grpName} (${grpBoards.length})` : grpName);
    const pillClose = document.createElement('span');
    pillClose.className = 'db-pill-close';
    pillClose.textContent = '×';
    pillClose.title = `Close ${grpName} tab`;
    pillClose.onclick = e => {
      e.stopPropagation();
      if (!isBaza) {
        // Close any boards grouped inside this DB (or detach them cleanly) and close the DB tab
        for (const gb of grpBoards) {
          gb.activeMyWorkPath = null;
          gb.activeMyWorkGameIndex = null;
        }
        if (activeMyWorkPath === dbPath) {
          activeMyWorkPath = null;
          activeMyWorkGameIndex = null;
        }
      }
      closeDbmTab(isBaza ? 'baza' : `mw:${dbPath}`);
      persistBoards();
      renderBoardsBar();
    };
    pill.append(pillLbl, pillClose);
    pill.onclick = () => {
      switchMainView('databases', true);
      openTab();
    };
    pill.onauxclick = e => {
      if (e.button === 1) {
        e.preventDefault();
        pillClose.click();
      }
    };
    pill.oncontextmenu = e => {
      if (isDossier) {
        showContextMenu(e, [{ label: `✕ Close ${grpName}`, danger: true, action: () => closeDbmTab(`mw:${dbPath}`) }]);
        return;
      }
      const items = [
        { label: `📂 Open ${grpName} Database`, action: () => {
          switchMainView('databases');
          openTab();
        } },
      ];
      if (isMyWork) {
        items.push({ label: `＋ New Board in ${grpName}`, action: () => {
          const nb = createNewBoardTab('New Game', true);
          setActiveMyWorkFile(dbPath, null);
          nb.activeMyWorkPath = dbPath;
          nb.activeMyWorkGameIndex = null;
          boardCollapsedGroups.delete(dbPath);
          persistBoards();
          renderBoardsBar();
          switchMainView('board');
        } });
      }
      if (grpBoards.length) {
        items.push({ label: collapsed ? `▸ Expand ${grpName} Group` : `▾ Collapse ${grpName} Group`, action: () => {
          if (boardCollapsedGroups.has(dbPath)) boardCollapsedGroups.delete(dbPath);
          else boardCollapsedGroups.add(dbPath);
          renderBoardsBar();
        } });
      } else {
        items.push({ label: `✕ Close ${grpName} Tab`, danger: true, action: () => closeDbmTab(isBaza ? 'baza' : `mw:${dbPath}`) });
      }
      items.push('sep', {
        label: `👁 Hide ${grpName} Database`,
        action: () => toggleHideDatabases([isBaza ? 'baza' : dbPath], true),
      });
      showContextMenu(e, items);
    };
    wrap.append(pill);

    if (!collapsed) {
      for (const b of grpBoards) {
        wrap.append(makeBoardTabEl(b, engActive, onBoardView));
      }
    }
    frag.append(wrap);
  }

  for (const b of ungrouped) {
    frag.append(makeBoardTabEl(b, engActive, onBoardView));
  }

  list.replaceChildren(frag);
  window.TalonPlaces?.note();
  // Allow dropping a grouped board tab onto empty bar area to ungroup it
  const barEl = $('boardsBar');
  if (barEl && !barEl.dataset.dropWired) {
    barEl.dataset.dropWired = '1';
    barEl.addEventListener('dragover', e => {
      if (!draggedBoardTabId || e.target.closest('.board-tab-group')) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = 'move';
    });
    barEl.addEventListener('drop', e => {
      if (!draggedBoardTabId || e.target.closest('.board-tab-group')) return;
      e.preventDefault();
      const id = draggedBoardTabId;
      draggedBoardTabId = null;
      moveBoardToGroup(id, null);
    });
  }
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
  activeVariant = normVariant(target.variant || 'standard');
  startFen = target.startFen || variantStartFen(activeVariant);
  selectedDrop = null;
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
  setActiveMyWorkFile(
    target.activeMyWorkPath || null,
    target.activeMyWorkGameIndex ?? null,
    target.activeMyWorkFingerprint ?? null
  );
  selected = null;
  rebuildPosition();
  syncShapesFromNode();
  persistBoards();
  renderBoardsBar();
  renderAll();
  scheduleAnalyze();
  syncTempRefTabForActiveBoard();
  loadDatabase();
}

function nextFreeBoardNumber() {
  const used = new Set();
  for (const b of boards) {
    const m = /^Board\s+(\d+)$/i.exec((b.title || '').trim());
    if (m) used.add(Number(m[1]));
  }
  let n = 1;
  while (used.has(n)) n++;
  return n;
}

function createNewBoardTab(title = null, switchNow = true) {
  snapshotActiveBoard();
  const num = nextFreeBoardNumber();
  const b = {
    id: `b-${Date.now()}-${boardSeq++}`,
    title: title || `Board ${num}`,
    customTitle: false,
    variant: 'standard',
    startFen: Chess.START_FEN,
    root: { move: null, san: null, children: [] },
    lineMoves: [],
    cursor: 0,
    flipped: false,
    activeMyWorkPath: null,
    activeMyWorkGameIndex: null,
    activeMyWorkFingerprint: null,
    editRev: 0,
    dirty: false,
    headers: {},
  };
  boards.push(b);
  if (switchNow) switchToBoard(b.id);
  else { persistBoards(); renderBoardsBar(); }
  return b;
}

function unloadEngineProcess(engine = 'all') {
  if (!connected || cfg.autoUnloadEngine === false) return;
  unloadInTurn(engine);
}

// In line with the searches, so that switching off and on again ends with the engine on.
function unloadInTurn(engine) {
  engineQueue = engineQueue.then(() => bridgeFetch('/engine/unload', {
    method: 'POST',
    body: JSON.stringify({ engine }),
  })).catch(() => {});
}

let pendingCloseBoardId = null;

function clearBoardAutoSaveTimer(id) {
  const t = boardAutoSaveTimers.get(id);
  if (t) {
    clearTimeout(t);
    boardAutoSaveTimers.delete(id);
  }
}

function forceCloseBoardTab(id) {
  clearBoardAutoSaveTimer(id);
  const idx = boards.findIndex(b => b.id === id);
  if (idx < 0) return;
  const closingActive = (activeBoardId === id) || (boards.length <= 1);
  if (closingActive) {
    if (typeof compareState !== 'undefined' && compareState.active && typeof exitCompareMode === 'function') {
      exitCompareMode();
    }
    analyzePaused = true;
    analyzePending = false;
    clearTimeout(analyzeDebounce);
    if (typeof updateMasterToggleUi === 'function') updateMasterToggleUi();
    unloadEngineProcess('all');
  }
  const onScreen = TalonPlaces.leave(`board:${id}`);
  boards.splice(idx, 1);
  if (activeBoardId === id) {
    activeBoardId = null;
    activeMyWorkPath = null;
    activeMyWorkGameIndex = null;
    activeMyWorkFingerprint = null;
    const next = boards.length ? TalonPlaces.lastBoard() || boards[Math.max(0, idx - 1)].id : null;
    if (next) switchToBoard(next);
  }
  persistBoards();
  renderBoardsBar();
  if (onScreen) TalonPlaces.goBack();
}

const boardAutoSaveTimers = new Map();
const boardSaveQueues = new Map();
let activeMyWorkFingerprint = null;

function scheduleBoardAutoSave(boardId) {
  if (!cfg.autoSaveLinked || !boardId) return;
  const b = boards.find(x => x.id === boardId);
  if (!b || !b.dirty || !b.activeMyWorkPath || typeof b.activeMyWorkGameIndex !== 'number') return;
  clearBoardAutoSaveTimer(boardId);
  const timerId = setTimeout(() => {
    boardAutoSaveTimers.delete(boardId);
    const cur = boards.find(x => x.id === boardId);
    if (!cur || !cur.dirty || !cur.activeMyWorkPath || typeof cur.activeMyWorkGameIndex !== 'number') return;
    if (typeof saveBoardToMyWork === 'function') {
      saveBoardToMyWork(boardId, { isAutoSave: true });
    }
  }, 2000);
  boardAutoSaveTimers.set(boardId, timerId);
}

function markBoardDirty(val = true, targetBoardId = null) {
  const id = targetBoardId || activeBoardId;
  const cur = boards.find(b => b.id === id);
  if (!cur) return;
  if (val) {
    cur.dirty = true;
    cur.editRev = (cur.editRev || 0) + 1;
    if (id === activeBoardId) {
      cur.activeMyWorkPath = activeMyWorkPath;
      cur.activeMyWorkGameIndex = activeMyWorkGameIndex;
      cur.activeMyWorkFingerprint = activeMyWorkFingerprint;
    }
    scheduleBoardAutoSave(cur.id);
  } else {
    cur.dirty = false;
    clearBoardAutoSaveTimer(cur.id);
  }
}

let appCloseMode = false;

function cancelClosePrompt() {
  pendingCloseBoardId = null;
  appCloseMode = false;
  if ($('closeBoardDialog')?.open) $('closeBoardDialog').close();
}

function continueAppCloseIfActive() {
  if (!appCloseMode) return;
  window.__talonRequestAppClose();
}

function showCloseBoardPrompt(b) {
  pendingCloseBoardId = b.id;
  if ($('closeBoardMsg')) {
    const prefix = appCloseMode ? 'Closing Talon — ' : '';
    $('closeBoardMsg').textContent = `${prefix}Save changes to "${b.title}" before closing? (OK closes without saving, Cancel aborts.)`;
  }
  const dlg = $('closeBoardDialog');
  if (dlg && !dlg.open) dlg.showModal();
}

window.__talonRequestAppClose = function () {
  snapshotActiveBoard();
  const dirty = boards.find(b => b.dirty);
  if (!dirty) {
    appCloseMode = false;
    if (window.ipc && typeof window.ipc.postMessage === 'function') {
      window.ipc.postMessage('app-close-confirm');
    } else {
      window.close();
    }
    return;
  }
  appCloseMode = true;
  if (activeBoardId !== dirty.id) switchToBoard(dirty.id);
  switchMainView('board');
  showCloseBoardPrompt(dirty);
};

function closeBoardTab(id) {
  snapshotActiveBoard();
  const b = boards.find(x => x.id === id);
  if (!b) return;
  if (!b.dirty) {
    forceCloseBoardTab(id);
    return;
  }
  appCloseMode = false;
  if (activeBoardId !== b.id) switchToBoard(b.id);
  switchMainView('board');
  showCloseBoardPrompt(b);
}

if ($('closeBoardCancelBtn')) $('closeBoardCancelBtn').onclick = cancelClosePrompt;
if ($('closeBoardXBtn')) $('closeBoardXBtn').onclick = cancelClosePrompt;
if ($('closeBoardDialog')) {
  $('closeBoardDialog').addEventListener('cancel', e => {
    e.preventDefault();
    cancelClosePrompt();
  });
}
if ($('closeBoardDiscardBtn')) {
  $('closeBoardDiscardBtn').onclick = () => {
    const id = pendingCloseBoardId;
    pendingCloseBoardId = null;
    $('closeBoardDialog').close();
    if (id) forceCloseBoardTab(id);
    continueAppCloseIfActive();
  };
}
if ($('closeBoardSaveBtn')) {
  $('closeBoardSaveBtn').onclick = async () => {
    const id = pendingCloseBoardId;
    $('closeBoardDialog').close();
    if (!id) return;
    const b = boards.find(x => x.id === id);
    if (!b) {
      pendingCloseBoardId = null;
      appCloseMode = false;
      return;
    }
    if (activeBoardId !== id) switchToBoard(id);
    // If already linked to an existing game in MyWork, save in-place immediately and close only on confirmed success!
    if (b.activeMyWorkPath && typeof b.activeMyWorkGameIndex === 'number') {
      const res = await saveBoardToMyWork(id, { fromClose: true });
      const latest = boards.find(x => x.id === id);
      if (res && res.ok && (!latest || !latest.dirty)) {
        pendingCloseBoardId = null;
        forceCloseBoardTab(id);
        continueAppCloseIfActive();
      } else {
        // Save failed, conflicted, or user edited again while saving — keep board & app open!
        pendingCloseBoardId = null;
        appCloseMode = false;
      }
      return;
    }
    // Otherwise open Save As dialog; saveForm.onsubmit closes the board & continues app close on success
    openSaveDialog();
  };
}
if ($('saveDialog')) {
  $('saveDialog').addEventListener('close', () => {
    // If user cancelled Save As without saving, abort any pending board/app close
    if (pendingCloseBoardId) {
      pendingCloseBoardId = null;
      appCloseMode = false;
    }
  });
}

function openGameInTab(pgnText, myworkPath = null, fallbackLabel = null, targetCursor = null, gameIndex = null, fingerprint = null) {
  const isCurrentBlank = boards.length > 0 && study.line.length === 0 && !activeMyWorkPath && !activeGameHeaders.white && !activeGameHeaders.black;
  if (!isCurrentBlank) {
    createNewBoardTab(fallbackLabel || 'Game', true);
  }
  importPgnText(pgnText, '', targetCursor);
  // NEVER infer index 0 for an unknown game identity — require an explicit numeric gameIndex.
  const resolvedIdx = (myworkPath && typeof gameIndex === 'number' && !Number.isNaN(gameIndex)) ? gameIndex : null;
  const resolvedFp = fingerprint || (myworkPath && resolvedIdx !== null ? pgnSingleFingerprintCache.get(`${myworkPath}#${resolvedIdx}`) || null : null);
  setActiveMyWorkFile(myworkPath, resolvedIdx, resolvedFp);
  renderGameHeaderBanner();
  const cur = boards.find(b => b.id === activeBoardId);
  if (cur && !cur.customTitle) {
    cur.title = autoBoardTitle(activeGameHeaders, myworkPath, fallbackLabel || cur.title);
  }
  if (cur) {
    cur.dirty = false;
    cur.editRev = 0;
  }
  persistBoards();
  renderBoardsBar();
  recordRecentGame(pgnText, myworkPath, resolvedIdx, activeGameHeaders, cur?.title || fallbackLabel || 'Game');
}

function saveLocalStudy() {
  // STORAGE_BOARDS is the single source of truth read by restoreLocalStudy().
  // Avoid redundant double-serialization of STORAGE_STUDY on every edit/navigation.
  persistBoards();
}

function restoreLocalStudy() {
  // Use sessionStorage so Ctrl+Shift+R reloads keep open boards, while closing & reopening Talon starts completely fresh!
  const savedBoards = readSessionJSON(STORAGE_BOARDS);
  if (savedBoards && Array.isArray(savedBoards.boards) && savedBoards.boards.length) {
    boards = savedBoards.boards;
    boardSeq = savedBoards.boardSeq || (boards.length + 1);
    const targetId = boards.some(b => b.id === savedBoards.activeBoardId) ? savedBoards.activeBoardId : boards[0].id;
    activeBoardId = null;
    switchToBoard(targetId);
    return;
  }
  // Start cleanly with 0 boards open — databases open standalone without forcing a board tab!
  boards = [];
  activeBoardId = null;
  renderBoardsBar();
}

window.addEventListener('beforeunload', e => {
  persistBoards();
  const dirtyBoards = boards.filter(b => b.dirty && (b.lineMoves?.length > 0 || (b.root?.children?.length || 0) > 0));
  if (dirtyBoards.length > 0) {
    e.preventDefault();
    e.returnValue = '';
  }
});

function syncShapesFromNode() {
  const node = currentNode() || study.root;
  shapes = Array.isArray(node?.shapes) ? node.shapes.map(s => ({ ...s })) : [];
}

function go(idx) {
  clearThreatMode(false);
  const target = Math.max(0, Math.min(idx, study.line.length));
  if (target === cursor) return;
  const prevCursor = cursor;
  cursor = target;
  selected = null;
  rebuildPosition(prevCursor);
  syncShapesFromNode();
  schedulePersistBoards();
  renderBoard();
  updateNotationCursorOnly();
  scheduleAnalyze();
  loadDatabase();
  if (compareState.active && compareState.linked && !compareState.mirroring) {
    syncLinkedBoardBFromA();
  }
}

function jumpToPath(path) {
  study.select(path);
  cursor = path.length;
  selected = null;
  rebuildPosition(-1);
  syncShapesFromNode();
  schedulePersistBoards();
  renderBoard();
  updateNotationCursorOnly();
  scheduleAnalyze();
  loadDatabase();
  if (compareState.active && compareState.linked && !compareState.mirroring) {
    syncLinkedBoardBFromA();
  }
}

function normalizeCastleUci(uciOrSan, ch) {
  if (typeof uciOrSan !== 'string') return uciOrSan;
  const map = { e1h1: 'e1g1', e1a1: 'e1c1', e8h8: 'e8g8', e8a8: 'e8c8' };
  const mapped = map[uciOrSan];
  if (mapped && ch) {
    const p = ch.at ? ch.at(uciOrSan.slice(0, 2)) : null;
    if (!p || p.toLowerCase() === 'k') return mapped;
  }
  return uciOrSan;
}

function playMove(uciOrSan) {
  clearThreatMode(false);
  try {
    pushUndoState();
    const moverTurn = chess.turn;
    const res = chess.play(normalizeCastleUci(uciOrSan, chess));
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
    markBoardDirty(true);
    syncShapesFromNode();
    saveLocalStudy();
    renderAll();
    scheduleAnalyze();
    loadDatabase();
    // Tandem Compare Mode: mirror move played on Board A onto Board B only when same side is to move
    if (compareState.active && compareState.linked && !compareState.mirroring) {
      if (compareState.chessB && compareState.chessB.turn === moverTurn) {
        compareState.mirroring = true;
        const ok = playCompareMoveB(res.uci) || playCompareMoveB(res.san);
        compareState.mirroring = false;
        if (!ok) {
          if ($('cmpStatusText')) $('cmpStatusText').textContent = `⚡ ${res.san} is not legal on Board B`;
          toast(`⚡ ${res.san} is not legal on Board B`);
        }
      } else {
        if ($('cmpStatusText')) $('cmpStatusText').textContent = `⚡ Turn mismatch (A played ${moverTurn === 'w' ? 'White' : 'Black'}, B is ${compareState.chessB?.turn === 'w' ? 'White' : 'Black'} to move)`;
      }
    }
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

let sandboxMode = false;
let sandboxPieces = null; // { sq: 'P' | 'k' ... }
let sandboxTurn = 'w';
let sandboxOrigFen = null;

function buildSandboxFen() {
  const rows = [];
  for (let r = 8; r >= 1; r--) {
    let row = '', empty = 0;
    for (const f of FILES) {
      const p = sandboxPieces[f + r];
      if (p) { if (empty) { row += empty; empty = 0; } row += p; }
      else empty++;
    }
    if (empty) row += empty;
    rows.push(row);
  }
  let castling = '';
  if (sandboxPieces.e1 === 'K' && sandboxPieces.h1 === 'R') castling += 'K';
  if (sandboxPieces.e1 === 'K' && sandboxPieces.a1 === 'R') castling += 'Q';
  if (sandboxPieces.e8 === 'k' && sandboxPieces.h8 === 'r') castling += 'k';
  if (sandboxPieces.e8 === 'k' && sandboxPieces.a8 === 'r') castling += 'q';
  return `${rows.join('/')} ${sandboxTurn} ${castling || '-'} - 0 1`;
}

function enterSandboxMode() {
  sandboxMode = true;
  sandboxOrigFen = chess.fen();
  sandboxPieces = { ...chess.piecesMap() };
  sandboxTurn = chess.turn || 'w';
  selected = null;
  $('paneBoard')?.classList.add('sandbox-mode');
  $('sandboxToggleBtn')?.classList.add('active');
  for (const el of document.querySelectorAll('.sb-rail-ctrl')) el.hidden = false;
  if ($('sbTurnBtn')) $('sbTurnBtn').textContent = sandboxTurn === 'w' ? '⚪' : '⚫';
  renderBoard();
  analyzeSandboxFen();
  toast('✎ Sandbox ON — drag any piece freely · right-click to delete · Esc to restore');
}

function exitSandboxMode() {
  if (!sandboxMode) return;
  sandboxMode = false;
  sandboxPieces = null;
  selected = null;
  $('paneBoard')?.classList.remove('sandbox-mode');
  $('sandboxToggleBtn')?.classList.remove('active');
  for (const el of document.querySelectorAll('.sb-rail-ctrl')) el.hidden = true;
  rebuildPosition();
  renderBoard();
  scheduleAnalyze();
  toast('↩ Restored original position');
}

function analyzeSandboxFen() {
  if (!sandboxMode) return;
  const fen = buildSandboxFen();
  try { chess = new Chess(fen); } catch {}
  engineLines.stockfish = {};
  engineLines.lc0 = {};
  renderEnginePane('stockfish');
  renderEnginePane('lc0');
  if (!connected) return;
  const hasWK = Object.values(sandboxPieces).includes('K');
  const hasBK = Object.values(sandboxPieces).includes('k');
  if (!hasWK || !hasBK) {
    toast('Both kings must be on the board for engine eval');
    return;
  }
  const engines = [];
  if (cfg.sfEnabled !== false) engines.push('stockfish');
  if (cfg.lc0Enabled !== false) engines.push('lc0');
  if (!engines.length) return;
  if (analyzePaused) {
    analyzePaused = false;
    syncEngineTogglesUi();
  }
  clearTimeout(analyzeDebounce);
  analyzeSeq++;
  analyzePending = false;
  const sid = ++activeSearchGen;
  askEngine('/analyze', {
    fen,
    moves: [],
    multipv: cfg.sfMultipv || 3,
    stockfish_multipv: cfg.sfMultipv || 3,
    lc0_multipv: cfg.lc0Multipv || 3,
    engines,
    search_id: sid,
  }).catch(() => {});
}

if ($('sandboxToggleBtn')) {
  $('sandboxToggleBtn').onclick = () => {
    if (sandboxMode) exitSandboxMode();
    else enterSandboxMode();
  };
}
if ($('sbExitBtn')) $('sbExitBtn').onclick = exitSandboxMode;
if ($('sbResetBtn')) {
  $('sbResetBtn').onclick = () => {
    if (!sandboxMode || !sandboxOrigFen) return;
    const c = new Chess(sandboxOrigFen);
    sandboxPieces = { ...c.piecesMap() };
    sandboxTurn = c.turn || 'w';
    if ($('sbTurnBtn')) $('sbTurnBtn').textContent = sandboxTurn === 'w' ? '⚪' : '⚫';
    renderBoard();
    analyzeSandboxFen();
  };
}
if ($('sbTurnBtn')) {
  $('sbTurnBtn').onclick = () => {
    if (!sandboxMode) return;
    sandboxTurn = sandboxTurn === 'w' ? 'b' : 'w';
    $('sbTurnBtn').textContent = sandboxTurn === 'w' ? '⚪' : '⚫';
    renderBoard();
    analyzeSandboxFen();
  };
}

let boardSquareSlots = null;

function ensureBoardSquareSlots() {
  const boardEl = $('board');
  if (!boardEl) return null;
  if (boardSquareSlots && boardEl.children.length === 64) {
    return boardSquareSlots;
  }
  const frag = document.createDocumentFragment();
  boardSquareSlots = [];
  for (let i = 0; i < 64; i++) {
    const cell = document.createElement('button');
    cell.type = 'button';
    cell.className = 'square';
    frag.append(cell);
    boardSquareSlots.push({
      el: cell,
      sq: '',
      dark: false,
      last: false,
      check: false,
      piece: '',
      pieceStyle: '',
      rankLbl: '',
      fileLbl: '',
    });
  }
  boardEl.replaceChildren(frag);
  return boardSquareSlots;
}

function renderBoard() {
  const pieces = sandboxMode && sandboxPieces ? sandboxPieces : chess.piecesMap();
  const order = [...FILES], ranks = [8, 7, 6, 5, 4, 3, 2, 1];
  if (flipped) { order.reverse(); ranks.reverse(); }
  $('meter').classList.toggle('flipped', flipped);

  const lastUci = cursor > 0 ? study.line[cursor - 1].move : '';
  const lastFrom = lastUci ? lastUci.slice(0, 2) : '';
  const lastTo = lastUci ? lastUci.slice(2, 4) : '';
  const inCheck = chess.inCheck();
  const turn = chess.turn;
  const result = chess.result();

  const turnEl = $('turn');
  const turnText = result !== '*'
    ? (result === '1/2-1/2' ? 'Draw' : (result === '1-0' ? 'White wins (checkmate)' : 'Black wins (checkmate)'))
    : (turn === 'w' ? 'White to move' : 'Black to move') + (inCheck ? ' · Check' : '');
  turnEl.className = 'rail-turn ' + (result !== '*' ? 'done' : (turn === 'b' ? 'black' : ''));
  turnEl.title = turnText;
  turnEl.textContent = '';

  const slots = ensureBoardSquareSlots();
  if (slots) {
    let idx = 0;
    const kingChar = turn === 'w' ? 'K' : 'k';
    for (let rIdx = 0; rIdx < 8; rIdx++) {
      const rank = ranks[rIdx];
      for (let fIdx = 0; fIdx < 8; fIdx++) {
        const file = order[fIdx];
        const sq = file + rank;
        const p = pieces[sq] || '';
        const dark = (FILES.indexOf(file) + rank) % 2 === 1;
        const isLast = Boolean(lastUci && (lastFrom === sq || lastTo === sq));
        const isChecked = inCheck && p === kingChar;
        const rankLbl = fIdx === 0 ? String(rank) : '';
        const fileLbl = rIdx === 7 ? file : '';

        const slot = slots[idx++];
        const el = slot.el;
        if (slot.sq !== sq) {
          slot.sq = sq;
          el.dataset.square = sq;
        }
        if (slot.dark !== dark) {
          slot.dark = dark;
          el.classList.toggle('dark', dark);
        }
        if (slot.last !== isLast) {
          slot.last = isLast;
          el.classList.toggle('last', isLast);
        }
        if (slot.check !== isChecked) {
          slot.check = isChecked;
          el.classList.toggle('check', isChecked);
        }
        const curStyle = cfg.pieceStyle || 'classic';
        if (slot.piece !== p || slot.pieceStyle !== curStyle || slot.rankLbl !== rankLbl || slot.fileLbl !== fileLbl) {
          slot.piece = p;
          slot.pieceStyle = curStyle;
          slot.rankLbl = rankLbl;
          slot.fileLbl = fileLbl;
          let html = '';
          if (rankLbl) html += `<span class="coord-rank">${rankLbl}</span>`;
          if (fileLbl) html += `<span class="coord-file">${fileLbl}</span>`;
          if (p) html += glyph(p);
          el.innerHTML = html;
        }
      }
    }
  }
  markSelection();
  renderVariantUi();
  renderEngineArrows();
  renderShapes();
}

function renderVariantUi() {
  const sel = $('variantSelect');
  if (sel) {
    if (sel.value !== activeVariant) sel.value = activeVariant;
    sel.classList.toggle('is-variant', activeVariant !== 'standard');
  }
  const badge = $('variantStatusBadge');
  if (badge) {
    const res = chess.result();
    if (activeVariant === 'threeCheck') {
      badge.textContent = `Checks: +${chess.checks.w} / +${chess.checks.b}${res !== '*' ? ` · ${res}` : ''}`;
      badge.hidden = false;
    } else if (activeVariant !== 'standard' && res !== '*') {
      badge.textContent = `${variantDisplayName(activeVariant)} · ${res}`;
      badge.hidden = false;
    } else {
      badge.hidden = true;
    }
  }
  const colEl = $('zhPocketCol');
  const topEl = $('zhPocketTop');
  const botEl = $('zhPocketBottom');
  if (!topEl || !botEl) return;
  const wasHidden = colEl ? colEl.hidden : topEl.hidden;
  if (activeVariant !== 'crazyhouse') {
    if (colEl) colEl.hidden = true;
    topEl.hidden = true;
    botEl.hidden = true;
    selectedDrop = null;
    if (!wasHidden) fitBoardToPane();
    return;
  }
  if (colEl) colEl.hidden = false;
  topEl.hidden = false;
  botEl.hidden = false;
  if (wasHidden) fitBoardToPane();
  const topColor = flipped ? 'w' : 'b';
  const botColor = flipped ? 'b' : 'w';
  const renderOnePocket = (el, color) => {
    const isTurn = chess.turn === color && !sandboxMode;
    el.classList.toggle('active-turn', isTurn);
    const pk = chess.pockets?.[color] || {};
    const frag = document.createDocumentFragment();
    for (const pt of Chess.POCKET_PIECES) {
      const cnt = pk[pt] || 0;
      const up = pt.toUpperCase();
      const pieceChar = color === 'w' ? up : pt;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'zh-piece-btn' + (isTurn && selectedDrop === up ? ' selected' : '');
      btn.disabled = !isTurn || cnt <= 0;
      btn.title = cnt > 0
        ? (isTurn ? `Drop ${up} (${cnt} in pocket) — click or drag onto board` : `${cnt} in pocket`)
        : `No ${up} in pocket`;
      btn.innerHTML = glyph(pieceChar) + (cnt > 0 ? `<span class="zh-count">${cnt}</span>` : '');
      if (isTurn && cnt > 0) {
        btn.addEventListener('pointerdown', e => {
          if (e.button !== 0) return;
          e.preventDefault();
          selected = null;
          selectedDrop = up;
          markSelection();
          renderVariantUi();
          const startX = e.clientX, startY = e.clientY;
          let ghost = null;
          let moved = false;
          const onMove = ev => {
            if (!moved && Math.hypot(ev.clientX - startX, ev.clientY - startY) > 5) {
              moved = true;
              ghost = document.createElement('div');
              ghost.id = 'ghost';
              const sqEl = $('board')?.querySelector('.square');
              const sz = sqEl ? sqEl.offsetWidth : 48;
              ghost.style.width = `${sz}px`;
              ghost.style.height = `${sz}px`;
              ghost.innerHTML = glyph(pieceChar);
              document.body.append(ghost);
            }
            if (ghost) {
              ghost.style.left = `${ev.clientX}px`;
              ghost.style.top = `${ev.clientY}px`;
            }
          };
          const onUp = ev => {
            window.removeEventListener('pointermove', onMove);
            window.removeEventListener('pointerup', onUp);
            if (ghost) ghost.remove();
            if (moved) {
              const sq = document.elementFromPoint(ev.clientX, ev.clientY)?.closest('#board .square')?.dataset.square;
              if (sq) attemptSquareChoice(sq);
              else { selectedDrop = null; markSelection(); renderVariantUi(); }
            }
          };
          window.addEventListener('pointermove', onMove);
          window.addEventListener('pointerup', onUp);
        });
      }
      frag.append(btn);
    }
    el.replaceChildren(frag);
  };
  renderOnePocket(topEl, topColor);
  renderOnePocket(botEl, botColor);
}

if ($('variantSelect')) {
  $('variantSelect').onchange = () => {
    const nextVar = normVariant($('variantSelect').value);
    if (nextVar === activeVariant) return;
    if ((study.line.length > 0 || (study.root?.children?.length || 0) > 0) &&
        !window.confirm(`Switch this board to ${variantDisplayName(nextVar)}? This resets the current board moves.`)) {
      $('variantSelect').value = activeVariant;
      return;
    }
    activeVariant = nextVar;
    startFen = variantStartFen(activeVariant);
    study = new Study();
    cursor = 0;
    selected = null;
    selectedDrop = null;
    resetNodeFenCache();
    rebuildPosition();
    snapshotActiveBoard();
    saveLocalStudy();
    renderAll();
    scheduleAnalyze();
    toast(`Variant set to ${variantDisplayName(activeVariant)}`);
  };
}

function markSelection() {
  const pieces = chess.piecesMap();
  const legal = chess.legalMap();
  let targets = [];
  if (selectedDrop && activeVariant === 'crazyhouse') {
    const prefix = `${selectedDrop}@`;
    targets = Object.keys(legal).filter(m => m.startsWith(prefix)).map(m => m.slice(2, 4));
  } else if (selected) {
    targets = Object.keys(legal).filter(m => m.startsWith(selected)).map(m => m.slice(2, 4));
  }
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

let threatMode = false;
let threatFen = null;
let threatChess = null;
let undoStack = [];
let redoStack = [];

function captureUndoSnapshot() {
  return JSON.stringify({
    startFen,
    root: study.root,
    lineMoves: study.line.map(n => n.move),
    cursor,
  });
}

function pushUndoState() {
  const snap = captureUndoSnapshot();
  if (undoStack.at(-1) !== snap) {
    undoStack.push(snap);
    if (undoStack.length > 60) undoStack.shift();
    redoStack = [];
  }
}

function restoreUndoSnapshot(raw) {
  const data = JSON.parse(raw);
  startFen = data.startFen || Chess.START_FEN;
  study = new Study(data.root || { children: [] });
  const path = [];
  let node = study.root;
  for (const mv of data.lineMoves || []) {
    const ch = node.children?.find(c => c.move === mv);
    if (!ch) break;
    path.push(ch);
    node = ch;
  }
  study.select(path);
  cursor = Math.max(0, Math.min(data.cursor || 0, study.line.length));
  selected = null;
  rebuildPosition();
  syncShapesFromNode();
  markBoardDirty(true);
  saveLocalStudy();
  renderAll();
  scheduleAnalyze();
  syncTempRefTabForActiveBoard();
  loadDatabase();
}

function undoStudy() {
  if (!undoStack.length) { toast('Nothing to undo'); return; }
  redoStack.push(captureUndoSnapshot());
  restoreUndoSnapshot(undoStack.pop());
  toast('Undid last change');
}

function redoStudy() {
  if (!redoStack.length) { toast('Nothing to redo'); return; }
  undoStack.push(captureUndoSnapshot());
  restoreUndoSnapshot(redoStack.pop());
  toast('Redid change');
}

function clearThreatMode(reanalyze = false) {
  if (!threatMode) return;
  threatMode = false;
  threatFen = null;
  threatChess = null;
  if (reanalyze) scheduleAnalyze();
  renderEngineArrows();
}

function toggleThreatMode() {
  if (threatMode) {
    clearThreatMode(true);
    toast('Threat mode OFF');
    return;
  }
  if (chess.inCheck()) {
    toast('Cannot flip side to move while in check');
    return;
  }
  const parts = chess.fen().split(' ');
  const wasBlack = parts[1] === 'b';
  parts[1] = wasBlack ? 'w' : 'b';
  parts[3] = '-'; // clear en passant
  if (wasBlack) {
    // Black move 16... -> White move 17.
    parts[5] = String((parseInt(parts[5] || '1', 10) || 1) + 1);
  }
  const nullFen = parts.join(' ');
  threatMode = true;
  threatFen = nullFen;
  threatChess = new Chess(nullFen);
  engineLines.stockfish = {};
  if (analyzePaused) {
    analyzePaused = false;
    syncEngineTogglesUi();
  }
  clearTimeout(analyzeDebounce);
  analyzeSeq++;
  analyzePending = false;
  const sid = ++activeSearchGen;
  askEngine('/analyze', {
    fen: nullFen,
    moves: [],
    multipv: cfg.sfMultipv || 3,
    stockfish_multipv: cfg.sfMultipv || 3,
    engines: ['stockfish'],
    search_id: sid,
  }).catch(() => {});
  renderEnginePane('stockfish');
  const sideLbl = wasBlack ? `White (${parts[5]}.)` : `Black (${parts[5]}...)`;
  toast(`⚡ Threat mode ON — analyzing ${sideLbl} to move (press X to exit)`);
}

function renderEngineArrows() {
  const parts = [];
  const sfTop = engineLines.stockfish[1]?.pv?.[0];
  const lc0Top = engineLines.lc0[1]?.pv?.[0];
  if (threatMode) {
    if (sfTop && sfTop.length >= 4) {
      parts.push(arrowSvg(sfTop.slice(0, 2), sfTop.slice(2, 4), '#ef4444', 0.85));
    }
    $('arrows').innerHTML = parts.join('');
    return;
  }
  if (cfg.engineArrows === false) {
    $('arrows').innerHTML = '';
    return;
  }
  if (sfTop && sfTop.length >= 4) {
    parts.push(arrowSvg(sfTop.slice(0, 2), sfTop.slice(2, 4), '#75d9cf', 0.56));
  }
  if (lc0Top && lc0Top.length >= 4) {
    parts.push(arrowSvg(lc0Top.slice(0, 2), lc0Top.slice(2, 4), '#ffb666', sfTop === lc0Top ? 0.36 : 0.56));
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
  const node = currentNode() || study.root;
  if (node) {
    node.shapes = shapes.length ? shapes.map(s => ({ ...s })) : undefined;
    markBoardDirty(true);
    saveLocalStudy();
  }
  renderShapes();
}

function attemptSquareChoice(sq) {
  const legal = chess.legalMap();
  if (selectedDrop && activeVariant === 'crazyhouse') {
    const dropUci = `${selectedDrop}@${sq}`;
    selectedDrop = null;
    if (legal[dropUci]) {
      playMove(dropUci);
      return;
    }
    renderVariantUi();
  }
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
    if (sandboxMode && sandboxPieces) {
      const sq = cell.dataset.square;
      if (sandboxPieces[sq] && sandboxPieces[sq].toLowerCase() !== 'k') {
        delete sandboxPieces[sq];
        renderBoard();
        analyzeSandboxFen();
      }
      return;
    }
    rdrag = {
      from: cell.dataset.square,
      to: cell.dataset.square,
      color: shapeColor(e),
      id: e.pointerId,
      mod: e.shiftKey || e.ctrlKey || e.altKey || e.metaKey,
    };
    cell.setPointerCapture(e.pointerId);
    if (rdrag.mod) renderShapes({ ...rdrag, preview: true });
    return;
  }
  if (e.button !== 0) return;
  const sq = cell.dataset.square;
  const pieces = sandboxMode && sandboxPieces ? sandboxPieces : chess.piecesMap();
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
    if (!sandboxMode) {
      const legal = chess.legalMap();
      if (!Object.keys(legal).some(m => m.startsWith(drag.sq))) return;
    }
    drag.moved = true;
    selected = drag.sq;
    if (!sandboxMode) markSelection();
    drag.cell.classList.add('dragging');
    const ghost = document.createElement('div');
    ghost.id = 'ghost';
    ghost.style.width = `${drag.cell.offsetWidth}px`;
    ghost.style.height = `${drag.cell.offsetHeight}px`;
    const pMap = sandboxMode && sandboxPieces ? sandboxPieces : chess.piecesMap();
    ghost.innerHTML = glyph(pMap[drag.sq]);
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
    const rd = rdrag;
    rdrag = null;
    if (rd.from !== rd.to || rd.mod) {
      toggleShape(rd.from, rd.to, rd.color);
    } else {
      renderShapes();
      showBoardContextMenu(e, rd.from);
    }
    return;
  }
  if (!drag || drag.id !== e.pointerId) return;
  const d = drag;
  drag = null;
  d.cell.classList.remove('dragging');
  d.ghost?.remove();
  const target = document.elementFromPoint(e.clientX, e.clientY)?.closest('#board .square')?.dataset.square;
  if (sandboxMode && sandboxPieces) {
    if (d.moved && target && target !== d.sq && sandboxPieces[d.sq]) {
      if ((sandboxPieces[target] || '').toLowerCase() === 'k') {
        toast('Cannot remove a king in Sandbox');
      } else {
        sandboxPieces[target] = sandboxPieces[d.sq];
        delete sandboxPieces[d.sq];
        renderBoard();
        analyzeSandboxFen();
      }
    }
    selected = null;
    return;
  }
  if (d.moved) {
    if (target && target !== d.sq) attemptSquareChoice(target);
  } else {
    attemptSquareChoice(d.sq);
  }
});

const collapsedVars = new WeakSet();
const GAME_REF_RE = /(?:1-0|0-1|1\/2-1\/2|½-½|\*)\s*(?:\(\d+\)\s*)?[^()]+?\(\d{3,4}\)\s*[-–]\s*[^()]+/;

// --- Notation, Variations & Eval Graph ---
let notationRenderedRoot = null;
let notationNodeBtnMap = new Map();
let notationVarEntries = [];
let notationPrevActiveBtn = null;
let notationPrevOnPathBtns = [];
let notationPrevActiveVars = [];
let evalGraphPts = [];

function syncNotationControls(activeNode) {
  const inVar = study.isVariation(cursor);
  $('promoteVarBtn').disabled = !inVar;
  if ($('makeMainBtn')) $('makeMainBtn').disabled = !inVar;
  if ($('deleteLineBtn')) $('deleteLineBtn').disabled = cursor === 0;
  if ($('truncateBtn')) $('truncateBtn').disabled = cursor === 0;

  const curNag = activeNode?.nag || '';
  for (const b of document.querySelectorAll('.nags button[data-nag]')) {
    b.classList.toggle('on', b.dataset.nag === curNag);
    b.disabled = !activeNode;
  }
  $('commentInput').value = activeNode?.comment || '';
  $('commentInput').disabled = !activeNode;
  $('commentSave').disabled = !activeNode;
}

function subtreeHasActiveNode(n, activePathSet) {
  if (!n) return false;
  if (activePathSet.has(n)) return true;
  for (const ch of (n.children || [])) {
    if (subtreeHasActiveNode(ch, activePathSet)) return true;
  }
  return false;
}

function updateNotationCursorOnly() {
  if (notationRenderedRoot !== study.root || (!notationNodeBtnMap.size && study.root.children.length)) {
    renderNotation();
    return;
  }
  const activeNode = currentNode();
  const activePathSet = new Set(study.line.slice(0, cursor));

  if (notationPrevActiveBtn) notationPrevActiveBtn.classList.remove('active');
  for (const b of notationPrevOnPathBtns) b.classList.remove('on-path');
  for (const vb of notationPrevActiveVars) vb.classList.remove('active-var');

  notationPrevActiveBtn = null;
  notationPrevOnPathBtns = [];
  notationPrevActiveVars = [];

  for (const n of activePathSet) {
    const btn = notationNodeBtnMap.get(n);
    if (!btn) continue;
    if (n === activeNode) {
      btn.classList.add('active');
      notationPrevActiveBtn = btn;
    } else {
      btn.classList.add('on-path');
      notationPrevOnPathBtns.push(btn);
    }
  }

  for (const entry of notationVarEntries) {
    if (subtreeHasActiveNode(entry.alt, activePathSet)) {
      entry.vb.classList.add('active-var');
      notationPrevActiveVars.push(entry.vb);
    }
  }

  if (notationPrevActiveBtn) {
    notationPrevActiveBtn.scrollIntoView({ block: 'nearest' });
  }
  syncNotationControls(activeNode);
  updateEvalGraphCursorOnly();
}

function renderNotation() {
  const host = $('history');
  host.style.setProperty('--moves', `${cfg.fontSize}px`);
  const activeNode = currentNode();
  const activePathSet = new Set(study.line.slice(0, cursor));

  notationRenderedRoot = study.root;
  notationNodeBtnMap = new Map();
  notationVarEntries = [];
  notationPrevActiveBtn = null;
  notationPrevOnPathBtns = [];
  notationPrevActiveVars = [];

  if (!study.root.children.length && !study.root.comment) {
    host.innerHTML = '<div class="empty">Play moves on the board, click an opening tree move, or click <b>Import</b> to load a PGN/FEN.</div>';
  } else {
    const initPly = new Chess(startFen, activeVariant).ply();
    const frag = document.createDocumentFragment();

    if (study.root.comment) {
      const rootCm = document.createElement('div');
      rootCm.className = 'comment';
      rootCm.style.marginBottom = '3px';
      rootCm.textContent = study.root.comment;
      frag.append(rootCm);
    }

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
        const isOnPath = activePathSet.has(node);
        btn.className = 'mv' + (node === activeNode ? ' active' : (isOnPath ? ' on-path' : ''));
        btn.innerHTML = node.san + (node.nag ? `<span class="nag">${node.nag}</span>` : '');
        btn.onclick = () => jumpToPath(thisPath);
        notationNodeBtnMap.set(node, btn);
        if (node === activeNode) notationPrevActiveBtn = btn;
        else if (isOnPath) notationPrevOnPathBtns.push(btn);
        container.append(btn, ' ');

        if (node.comment) {
          const cm = document.createElement('span');
          cm.className = 'comment' + (GAME_REF_RE.test(node.comment) ? ' game-ref' : '');
          cm.textContent = node.comment + ' ';
          container.append(cm);
        }

        if (alts.length) {
          for (const alt of alts) {
            const vb = document.createElement('div');
            const isCollapsed = collapsedVars.has(alt);
            const hasActiveInSubtree = subtreeHasActiveNode(alt, activePathSet);
            vb.className = 'var-block' + (isCollapsed ? ' collapsed' : '') + (hasActiveInSubtree ? ' active-var' : '');
            notationVarEntries.push({ alt, vb });
            if (hasActiveInSubtree) notationPrevActiveVars.push(vb);

            const bar = document.createElement('button');
            bar.type = 'button';
            bar.className = 'var-bar';
            bar.title = isCollapsed ? 'Expand variation' : 'Collapse variation';
            bar.onclick = e => {
              e.stopPropagation();
              if (collapsedVars.has(alt)) collapsedVars.delete(alt);
              else collapsedVars.add(alt);
              renderNotation();
            };

            const summary = document.createElement('button');
            summary.type = 'button';
            summary.className = 'var-summary';
            const moveLbl = `${Math.floor(ply / 2) + 1}${ply % 2 ? '...' : '.'}${alt.san}`;
            summary.textContent = `▸ ${moveLbl} …`;
            summary.title = 'Click to expand variation';
            summary.onclick = e => {
              e.stopPropagation();
              collapsedVars.delete(alt);
              renderNotation();
            };

            const content = document.createElement('div');
            content.className = 'var-content';
            renderFlow(content, alt, [], ply, path.slice(0, -1));

            vb.append(bar, summary, content);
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
    notationPrevActiveBtn?.scrollIntoView({ block: 'nearest' });
  }

  syncNotationControls(activeNode);
  renderEvalGraph();
}

function updateEvalGraphCursorOnly() {
  const svg = $('evalGraph');
  if (!svg || !evalGraphPts.length) {
    renderEvalGraph();
    return;
  }
  const curIdx = Math.min(cursor, evalGraphPts.length - 1);
  const curPt = evalGraphPts[curIdx] || evalGraphPts[0];
  const lineEl = svg.querySelector('[data-eg-line]');
  const dotEl = svg.querySelector('[data-eg-dot]');
  if (!lineEl || !dotEl) {
    renderEvalGraph();
    return;
  }
  const xStr = curPt.x.toFixed(1);
  const yStr = curPt.y.toFixed(1);
  lineEl.setAttribute('x1', xStr);
  lineEl.setAttribute('x2', xStr);
  dotEl.setAttribute('cx', xStr);
  dotEl.setAttribute('cy', yStr);
}

function renderEvalGraph() {
  const svg = $('evalGraph');
  if (!svg) return;
  const main = study.mainLine();
  const W = 400, H = 64, mid = H / 2;
  if (!main.length) {
    evalGraphPts = [];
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
  evalGraphPts = pts;

  const linePath = pts.map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');
  const areaPath = `${linePath} L${W},${mid} L0,${mid} Z`;

  const curIdx = Math.min(cursor, main.length);
  const curPt = pts[curIdx] || pts[0];

  svg.innerHTML = `
    <line x1="0" y1="${mid}" x2="${W}" y2="${mid}" stroke="#2d3f52" stroke-width="1"/>
    <path d="${areaPath}" fill="#75d9cf28"/>
    <path d="${linePath}" fill="none" stroke="#75d9cf" stroke-width="1.8"/>
    <line data-eg-line x1="${curPt.x.toFixed(1)}" y1="0" x2="${curPt.x.toFixed(1)}" y2="${H}" stroke="#ffb66688" stroke-width="1"/>
    <circle data-eg-dot cx="${curPt.x.toFixed(1)}" cy="${curPt.y.toFixed(1)}" r="3.5" fill="#ffb666"/>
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
  const activeTurn = (threatMode && threatChess) ? threatChess.turn : chess.turn;
  const sign = activeTurn === 'w' ? 1 : -1;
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

const evalBarCache = new Map(); // fen4 -> { sc, depth } (max 2500 entries, < 100 KB)
const EVAL_BAR_HOLD_MS = 120; // hold previous eval bar during rapid move stepping
let lastMoveNavAt = 0;
let evalBarSettleTimer = null;

function currentFen4() {
  return chess.fen().split(' ').slice(0, 4).join(' ');
}

function getCachedEvalForCurrentPos() {
  const cached = evalBarCache.get(currentFen4());
  if (cached) return cached;
  const cur = currentNode();
  if (cur) {
    if (typeof cur.evalMate === 'number') return { sc: { type: 'mate', value: cur.evalMate }, depth: 20 };
    if (typeof cur.evalCp === 'number') return { sc: { type: 'cp', value: cur.evalCp }, depth: 12 };
  }
  return null;
}

function restoreCachedEvalBar() {
  // Hold the previous eval bar steady for 120ms while rapidly stepping through moves;
  // once the user pauses on a move, smoothly glide to its cached eval if available.
  lastMoveNavAt = performance.now();
  clearTimeout(evalBarSettleTimer);
  evalBarSettleTimer = setTimeout(() => {
    const hit = getCachedEvalForCurrentPos();
    if (hit && hit.sc) {
      updateEvalBar(hit.sc);
    }
  }, EVAL_BAR_HOLD_MS);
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
    markBoardDirty(true);
    saveLocalStudy();
    renderNotation();
    toast(`Inserted ${added.length}-ply line into notation`);
  }
}

// Universal right-click context menu helper (top-level so every pane & dialog can use it!)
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
    b.innerHTML = TalonLibrary.menuHtml(it.label);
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

function renderEnginePane(engineId) {
  const isSf = engineId === 'stockfish';
  const paneEl = $(isSf ? 'sfPane' : 'lc0Pane');
  // Skip expensive PV SAN conversion & DOM updates when the board view or this engine pane is hidden.
  if (($('databasesView') && !$('databasesView').hidden) || paneEl?.hidden) {
    return;
  }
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
    const depth = Number(top.depth) || 0;
    const fen4 = currentFen4();
    // Never update eval bar or cache from a packet that belonged to a different position/turn!
    if (top._fen4 && top._fen4 !== fen4) return;
    const cached = evalBarCache.get(fen4);
    const minDepthToShow = cached ? Math.min(cached.depth, 12) : 10;
    const settled = (performance.now() - lastMoveNavAt) >= EVAL_BAR_HOLD_MS;
    if (topSc && (topSc.type === 'mate' || depth >= minDepthToShow)) {
      if (settled) {
        updateEvalBar(topSc);
      }
      if (!threatMode && (!cached || depth >= cached.depth)) {
        evalBarCache.set(fen4, { sc: topSc, depth });
        if (evalBarCache.size > 2500) {
          evalBarCache.delete(evalBarCache.keys().next().value);
        }
      }
    }
    const cur = currentNode();
    if (cur && topSc && !threatMode && (topSc.type === 'mate' || depth >= 8)) {
      if (topSc.type === 'cp') { cur.evalCp = topSc.value; cur.evalMate = null; }
      else { cur.evalMate = topSc.value; cur.evalCp = null; }
      renderEvalGraph();
    }
  }

  const frag = document.createDocumentFragment();
  const activeEngineChess = (threatMode && threatChess && isSf) ? threatChess : chess;
  const engFen4 = activeEngineChess.fen().split(' ').slice(0, 4).join(' ');
  for (const k of keys) {
    const info = linesObj[k];
    const sc = whitePovScore(info.score);
    const pvArr = info.pv || [];
    const pvKey = `${engFen4}|${pvArr.slice(0, 20).join(' ')}`;
    let sanList = info._cachedSan;
    if (!sanList || info._cachedPvKey !== pvKey) {
      sanList = activeEngineChess.pvToSan(pvArr, 20);
      info._cachedSan = sanList;
      info._cachedPvKey = pvKey;
    }
    const numbered = formatPvWithNumbersFor(activeEngineChess, sanList);
    const wrap = document.createElement('div');
    wrap.className = 'pv-row-wrap';
    const row = document.createElement('button');
    row.type = 'button';
    row.className = 'pv-row';
    const scClass = sc && ((sc.type === 'cp' && sc.value > 20) || (sc.type === 'mate' && sc.value > 0))
      ? 'plus' : (sc && ((sc.type === 'cp' && sc.value < -20) || (sc.type === 'mate' && sc.value < 0)) ? 'neg' : '');
    const moveSpans = numbered.map((txt, idx) =>
      `<span class="pv-mv${idx === 0 ? ' pv-first' : ''}" data-pv-idx="${idx}">${txt}</span>`
    ).join(' ');
    row.innerHTML = `<span class="pv-num">${k}.</span><span class="pv-score ${scClass}">(${formatScore(sc)}):</span>${moveSpans}`;
    row.title = 'Hover any move to preview board · Click: play move · Shift+Click: play 3 moves · Right-click: insert/copy';
    row.onmousemove = e => {
      const sp = e.target.closest('.pv-mv');
      if (!sp) { hidePvPreview(); return; }
      const idx = Number(sp.dataset.pvIdx);
      if (Number.isFinite(idx) && info.pv?.length) {
        showPvPreview(chess.fen(), info.pv, idx, sp.textContent, e.clientX, e.clientY);
      }
    };
    row.onmouseleave = hidePvPreview;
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

// --- Merge 1 or more games into the current study tree (with ChessBase-style game citation) ---
function formatGameCitation(pgnText, fallbackMeta = null, plyCount = 0) {
  const h = extractPgnHeaders(pgnText || '');
  const res = h.result || fallbackMeta?.result || '*';
  const w = h.white || fallbackMeta?.white || '?';
  const b = h.black || fallbackMeta?.black || '?';
  const wElo = h.whiteElo || fallbackMeta?.white_elo || '';
  const bElo = h.blackElo || fallbackMeta?.black_elo || '';
  const ev = h.event || fallbackMeta?.event || '';
  const yr = (h.date || '').slice(0, 4) || fallbackMeta?.year || '';
  const fullMoves = Math.ceil(plyCount / 2);
  const wStr = wElo ? `${w} (${wElo})` : w;
  const bStr = bElo ? `${b} (${bElo})` : b;
  const tail = [ev, yr].filter(Boolean).join(' ');
  return `${res}${fullMoves ? ` (${fullMoves})` : ''} ${wStr}-${bStr}${tail ? ' ' + tail : ''}`.trim();
}

function mergeNodeTree(dstParent, srcNode) {
  let child = dstParent.children.find(c => c.move === srcNode.move);
  if (!child) {
    child = { move: srcNode.move, san: srcNode.san, children: [] };
    dstParent.children.push(child);
  }
  if (srcNode.nag && !child.nag) child.nag = srcNode.nag;
  if (srcNode.comment && (!child.comment || !child.comment.includes(srcNode.comment))) {
    child.comment = child.comment ? `${child.comment} ${srcNode.comment}` : srcNode.comment;
  }
  if (srcNode.shapes?.length) {
    child.shapes = child.shapes || [];
    for (const sh of srcNode.shapes) {
      if (!child.shapes.some(e => e.from === sh.from && e.to === sh.to && e.color === sh.color)) {
        child.shapes.push({ ...sh });
      }
    }
  }
  for (const sc of srcNode.children || []) {
    mergeNodeTree(child, sc);
  }
  return child;
}

function findMatchingNodeInMainPath(mainPath, srcStartFen, targetFen4) {
  if (!targetFen4 || !mainPath?.length) return null;
  const sim = new Chess(srcStartFen || Chess.START_FEN);
  for (let i = 0; i < mainPath.length; i++) {
    try {
      sim.play(mainPath[i].move);
    } catch { break; }
    if (sim.fen().split(' ').slice(0, 4).join(' ') === targetFen4) {
      return mainPath[i];
    }
  }
  return null;
}

function mergeGamesIntoCurrentStudy(entries) {
  if (!entries || !entries.length) return;
  pushUndoState();
  const curNode = cursor > 0 ? currentNode() : null;
  const targetFen4 = curNode ? chess.fen().split(' ').slice(0, 4).join(' ') : null;
  let mergedCount = 0;
  let transposedCount = 0;
  for (const entry of entries) {
    if (!entry.pgn) continue;
    const srcStart = Study.extractFenHeader(entry.pgn) || startFen;
    const { study: srcStudy, mainPath } = Study.parsePgn(entry.pgn, Chess, srcStart);
    if (!mainPath.length) continue;
    const citation = formatGameCitation(entry.pgn, entry.meta, mainPath.length);
    const leaf = mainPath[mainPath.length - 1];
    if (citation && (!leaf.comment || !leaf.comment.includes(citation))) {
      leaf.comment = leaf.comment ? `${leaf.comment} ${citation}` : citation;
    }
    const matchNode = curNode ? findMatchingNodeInMainPath(mainPath, srcStart, targetFen4) : null;
    if (matchNode && curNode) {
      if (matchNode.children?.length) {
        for (const ch of matchNode.children) {
          mergeNodeTree(curNode, ch);
        }
      } else if (matchNode.comment && (!curNode.comment || !curNode.comment.includes(matchNode.comment))) {
        curNode.comment = curNode.comment ? `${curNode.comment} ${matchNode.comment}` : matchNode.comment;
      }
      transposedCount++;
    } else {
      for (const rootChild of srcStudy.root.children) {
        mergeNodeTree(study.root, rootChild);
      }
    }
    mergedCount++;
  }
  if (mergedCount) {
    study.select(study.line.slice(0, cursor));
    markBoardDirty(true);
    saveLocalStudy();
    renderAll();
    const where = transposedCount === mergedCount && curNode ? ' at current position' : '';
    toast(`Merged ${mergedCount} game${mergedCount === 1 ? '' : 's'} into notation${where}`);
  }
}

const dbSelectedGames = new Map();
let lastDbSelectedIdx = -1;
let draggedDbGames = null;
function updateDbMergeBtn() {
  const btn = $('dbMergeSelBtn');
  if (!btn) return;
  const n = dbSelectedGames.size;
  btn.hidden = n === 0;
  btn.textContent = `⊕ Merge (${n})`;
}
async function mergeDbGameObjects(items) {
  if (!items || !items.length) return;
  const entries = [];
  for (const g of items) {
    const pgn = g.pgn || (await bridgeFetch(`/api/db/game/${g.id}`)).pgn;
    if (pgn) entries.push({ pgn, meta: g });
  }
  mergeGamesIntoCurrentStudy(entries);
}
if ($('dbMergeSelBtn')) {
  $('dbMergeSelBtn').onclick = async () => {
    const items = [...dbSelectedGames.values()];
    if (!items.length) return;
    await mergeDbGameObjects(items);
    dbSelectedGames.clear();
    updateDbMergeBtn();
    for (const cb of document.querySelectorAll('#matchingGames .row-check')) cb.checked = false;
    for (const r of document.querySelectorAll('#matchingGames tbody tr.selected-row')) r.classList.remove('selected-row');
  };
}

// Drag-and-drop DB games directly onto the Notation pane to merge them!
if ($('paneNotation')) {
  $('paneNotation').addEventListener('dragover', e => {
    if (!draggedDbGames?.length) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'copy';
    $('paneNotation').classList.add('drop-target-active');
  });
  $('paneNotation').addEventListener('dragleave', e => {
    if (!$('paneNotation').contains(e.relatedTarget)) {
      $('paneNotation').classList.remove('drop-target-active');
    }
  });
  $('paneNotation').addEventListener('drop', async e => {
    $('paneNotation').classList.remove('drop-target-active');
    if (!draggedDbGames?.length) return;
    e.preventDefault();
    const items = draggedDbGames;
    draggedDbGames = null;
    try {
      await mergeDbGameObjects(items);
      dbSelectedGames.clear();
      updateDbMergeBtn();
      for (const cb of document.querySelectorAll('#matchingGames .row-check')) cb.checked = false;
      for (const r of document.querySelectorAll('#matchingGames tbody tr.selected-row')) r.classList.remove('selected-row');
    } catch (err) {
      toast(`Merge failed: ${err.message}`);
    }
  });
}

let radarSeq = 0;
let radarLastFen = '';
let radarMyWorkMoves = new Set();
let radarLastDbMoves = [];
let radarLastDbGames = [];

function normSanKey(s) {
  return (s || '').replace(/[+#!?]+$/g, '').trim();
}

function getCurrentStudyChildSans() {
  const out = new Set();
  try {
    const node = currentNode();
    if (node && Array.isArray(node.children)) {
      for (const ch of node.children) {
        if (ch.san) out.add(normSanKey(ch.san));
      }
    }
  } catch {}
  return out;
}

function findNodePathByFen4(node, targetFen4, path = []) {
  if (!node) return null;
  if (node.fen && node.fen.split(' ').slice(0, 4).join(' ') === targetFen4) return path;
  for (const ch of (node.children || [])) {
    const found = findNodePathByFen4(ch, targetFen4, [...path, ch.id]);
    if (found) return found;
  }
  return null;
}

async function openTranspositionHit(hit, targetFen4) {
  try {
    const data = await bridgeFetch(`/api/mywork/game?path=${encodeURIComponent(hit.path)}&index=${hit.game_index}`);
    const pgn = data?.pgn || '';
    if (!pgn) { toast(`Could not load game #${hit.game_index + 1} from ${hit.path}`); return; }
    const label = (hit.white || hit.black)
      ? `${shortSurname(hit.white)} – ${shortSurname(hit.black)}`
      : hit.name.replace(/\.pgn$/i, '');
    openGameInTab(pgn, hit.path, label, null, hit.game_index);
    switchMainView('board');
    if (targetFen4 && study?.root) {
      const p = findNodePathByFen4(study.root, targetFen4);
      if (p) jumpToPath(p);
    }
    toast(`Jumped to ${hit.path} (#${hit.game_index + 1})`);
  } catch (err) {
    toast(`Failed to open transposition: ${err.message}`);
  }
}

let radarAbortCtrl = null;
async function loadMyWorkRadar(queryFen) {
  const wrap = $('transpWrap');
  const badge = $('transpBadge');
  const menu = $('transpMenu');
  if (!wrap || !badge || !menu) return;
  if (cfg.notShowRadar === false) {
    wrap.hidden = true;
    menu.hidden = true;
    return;
  }

  const fen4 = queryFen.split(' ').slice(0, 4).join(' ');
  const seq = ++radarSeq;
  const originBoardId = activeBoardId;
  radarLastFen = fen4;
  if (radarAbortCtrl) {
    radarAbortCtrl.abort();
    radarAbortCtrl = null;
  }
  // Skip trivial start position
  if (fen4 === 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq -') {
    radarMyWorkMoves = new Set();
    wrap.hidden = true;
    menu.hidden = true;
    return;
  }
  const ctrl = new AbortController();
  radarAbortCtrl = ctrl;
  try {
    const res = await fetch(`${localBaseUrl()}/api/mywork/search?fen=${encodeURIComponent(queryFen)}&limit=40`, {
      headers: authHeaders(),
      signal: ctrl.signal,
    });
    if (!res.ok || seq !== radarSeq || activeBoardId !== originBoardId) return;
    const data = await res.json();
    if (seq !== radarSeq || activeBoardId !== originBoardId) return;
    const hits = data.hits || [];
    const mwMoves = new Set();
    if (Array.isArray(data.next_moves)) {
      for (const m of data.next_moves) {
        if (m) mwMoves.add(normSanKey(m));
      }
    } else {
      for (const h of hits) {
        if (h.next_move) mwMoves.add(normSanKey(h.next_move));
      }
    }
    radarMyWorkMoves = mwMoves;

    // Re-apply coverage dots to the visible DB tree now that MyWork coverage arrived
    if (radarLastDbMoves.length) applyDbTreeCoverageDots();

    const otherHits = hits.filter(h =>
      !(activeMyWorkPath && h.path === activeMyWorkPath && h.game_index === activeMyWorkGameIndex)
    );
    const selfMatched = hits.length - otherHits.length;
    const totalOther = typeof data.total_hits === 'number'
      ? Math.max(otherHits.length, data.total_hits - selfMatched)
      : otherHits.length;
    if (!totalOther) {
      wrap.hidden = true;
      menu.hidden = true;
      return;
    }
    wrap.hidden = false;
    badge.textContent = `⇄ ${totalOther.toLocaleString()} in MyWork`;
    const frag = document.createDocumentFragment();
    const head = document.createElement('div');
    head.className = 'transp-menu-head';
    head.textContent = `Transpositions in MyWork (${otherHits.length})`;
    frag.append(head);
    for (const h of otherHits.slice(0, 30)) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'transp-item';
      const title = (h.white || h.black) ? `${h.white || '?'} – ${h.black || '?'}` : (h.event || h.name);
      const nextHtml = h.next_move ? `<span class="transp-next">→ ${escHtml(h.next_move)}</span>` : '';
      btn.innerHTML = `
        <div class="transp-item-top"><span>${escHtml(title)}</span>${nextHtml}</div>
        <div class="transp-item-sub">${escHtml(h.path)} · #${h.game_index + 1} · ply ${h.ply}</div>
      `;
      btn.onclick = () => {
        menu.hidden = true;
        openTranspositionHit(h, fen4);
      };
      frag.append(btn);
    }
    menu.replaceChildren(frag);
  } catch {
    // Ignore silently if local bridge is temporarily unavailable
  }
}

function applyDbTreeCoverageDots() {
  const studyMoves = getCurrentStudyChildSans();
  const hasAnyRepertoire = studyMoves.size > 0 || radarMyWorkMoves.size > 0;
  for (const btn of document.querySelectorAll('#openingTree .db-move')) {
    const sanKey = normSanKey(btn.dataset.san || '');
    const dot = btn.querySelector('.cov-dot');
    if (!dot) continue;
    const inStudy = studyMoves.has(sanKey);
    const inMw = !inStudy && radarMyWorkMoves.has(sanKey);
    dot.className = 'cov-dot ' + (inStudy ? 'cov-in' : inMw ? 'cov-mw' : 'cov-gap');
    dot.title = inStudy
      ? 'Covered in current notation'
      : inMw
        ? 'Covered in another MyWork file'
        : 'Not yet in your repertoire';
    btn.classList.toggle('is-covered', inStudy || inMw);
    btn.classList.toggle('is-gap', hasAnyRepertoire && !inStudy && !inMw);
  }
}

if ($('transpBadge')) {
  $('transpBadge').onclick = e => {
    e.stopPropagation();
    const m = $('transpMenu');
    if (m) m.hidden = !m.hidden;
  };
}
document.addEventListener('click', e => {
  const w = $('transpWrap');
  const m = $('transpMenu');
  if (m && !m.hidden && w && !w.contains(e.target)) m.hidden = true;
  const sw = $('notSettingsWrap');
  const sm = $('notSettingsMenu');
  if (sm && !sm.hidden && sw && !sw.contains(e.target)) sm.hidden = true;
});

function applyNotationSettings() {
  const pathHl = cfg.notHighlightPath !== false;
  const activeHl = cfg.notHighlightActive !== false;
  const compact = !!cfg.notCompact;
  const showComments = cfg.notShowComments !== false;
  const showRadar = cfg.notShowRadar !== false;
  document.body.classList.toggle('not-no-path-hl', !pathHl);
  document.body.classList.toggle('not-no-active-hl', !activeHl);
  document.body.classList.toggle('not-compact', compact);
  document.body.classList.toggle('not-hide-comments', !showComments);
  if ($('notOptPathHl')) $('notOptPathHl').checked = pathHl;
  if ($('notOptActiveHl')) $('notOptActiveHl').checked = activeHl;
  if ($('notOptCompact')) $('notOptCompact').checked = compact;
  if ($('notOptComments')) $('notOptComments').checked = showComments;
  if ($('notOptRadar')) $('notOptRadar').checked = showRadar;
  if (!showRadar && $('transpWrap')) $('transpWrap').hidden = true;
}

if ($('notSettingsBtn')) {
  $('notSettingsBtn').onclick = e => {
    e.stopPropagation();
    const sm = $('notSettingsMenu');
    if (sm) sm.hidden = !sm.hidden;
  };
}
for (const [id, key, reloadRadar] of [
  ['notOptPathHl', 'notHighlightPath', false],
  ['notOptActiveHl', 'notHighlightActive', false],
  ['notOptCompact', 'notCompact', false],
  ['notOptComments', 'notShowComments', false],
  ['notOptRadar', 'notShowRadar', true],
]) {
  const el = $(id);
  if (el) {
    el.onchange = () => {
      cfg[key] = el.checked;
      writeJSON(STORAGE_CFG, cfg);
      applyNotationSettings();
      if (reloadRadar && el.checked) loadMyWorkRadar(frozenDbFen || chess.fen());
    };
  }
}
applyNotationSettings();

let lastDbAnchorFen = null;

// --- Opening Tree & Matching Games (Phase 3 ready) ---
function syncTempRefTabForActiveBoard() {
  const cur = boards.find(b => b.id === activeBoardId);
  const tabBtn = $('tabTempRef');
  if (!tabBtn) return;
  const p = cur?.tempRefDbPath || null;
  if (p) {
    const shortName = p.split('/').pop().replace(/\.pgn$/i, '');
    tabBtn.textContent = `🌲 ${shortName}`;
    tabBtn.hidden = false;
    for (const b of document.querySelectorAll('.seg-tab[data-dbtab]')) {
      b.classList.toggle('active', b === tabBtn);
    }
    $('refDbView').hidden = false;
    $('myWorkView').hidden = true;
  } else {
    const wasActive = tabBtn.classList.contains('active');
    tabBtn.hidden = true;
    if (wasActive) {
      tabBtn.classList.remove('active');
      $('tabRefDb')?.classList.add('active');
      $('refDbView').hidden = false;
      $('myWorkView').hidden = true;
    }
  }
}

function openTempRefTreeBoard(dbKey, title) {
  const isBaza = dbKey === 'baza';
  const refName = getRefDbShortLabel();
  const b = createNewBoardTab(isBaza ? `🌲 ${refName} Tree` : `🌲 ${title}`, true);
  if (!isBaza) {
    b.tempRefDbPath = dbKey;
  }
  switchMainView('board');
  syncTempRefTabForActiveBoard();
  loadDatabase(true);
  toast(isBaza ? `Opened ${refName} Tree` : `Opened temporary Opening Reference Tree for ${title} (clears on board close)`);
}

let dbLookupSeq = 0;
let dbLookupAbortCtrl = null;

async function loadDatabase(force = false) {
  const queryFen = frozenDbFen || chess.fen();
  loadMyWorkRadar(queryFen);
  if ($('tabPrep')?.classList.contains('active') && typeof loadPrepDatabase === 'function') {
    if (!frozenDbFen || force) loadPrepDatabase();
    return;
  }
  if (frozenDbFen && !force && $('openingTree').children.length > 0) {
    return;
  }
  const seq = ++dbLookupSeq;
  const originBoardId = activeBoardId;
  if (dbLookupAbortCtrl) {
    dbLookupAbortCtrl.abort();
    dbLookupAbortCtrl = null;
  }
  const ctrl = new AbortController();
  dbLookupAbortCtrl = ctrl;

  // Temporary per-DB Opening Reference Tree (0 persistent RAM, auto-cleared when board closes!)
  const curBoard = boards.find(b => b.id === activeBoardId);
  const tempPath = curBoard?.tempRefDbPath || null;
  if (tempPath && $('tabTempRef')?.classList.contains('active')) {
    try {
      const t0 = performance.now();
      const data = await bridgeFetch(
        `/api/mywork/search?fen=${encodeURIComponent(queryFen)}&path=${encodeURIComponent(tempPath)}`,
        { signal: ctrl.signal }
      );
      if (seq !== dbLookupSeq || activeBoardId !== originBoardId) return;
      const hits = data.hits || [];
      const ms = (performance.now() - t0).toFixed(1);
      const byMove = new Map();
      for (const h of hits) {
        if (!h.next_move) continue;
        let rec = byMove.get(h.next_move);
        if (!rec) { rec = { san: h.next_move, games: 0, w: 0, d: 0, l: 0 }; byMove.set(h.next_move, rec); }
        rec.games += 1;
        if (h.result === '1-0') rec.w += 1;
        else if (h.result === '1/2-1/2') rec.d += 1;
        else if (h.result === '0-1') rec.l += 1;
        else rec.d += 1;
      }
      const moves = [...byMove.values()]
        .sort((a, b) => b.games - a.games)
        .map(r => {
          const tot = Math.max(1, r.games);
          return {
            san: r.san,
            games: r.games,
            w: Math.round((r.w / tot) * 100),
            d: Math.round((r.d / tot) * 100),
            l: Math.round((r.l / tot) * 100),
            elo: 0,
          };
        });
      const games = hits.slice(0, 80).map((h, i) => ({
        id: `mwref-${i}-${h.game_index}`,
        white: h.white || '?',
        black: h.black || '?',
        white_elo: 0,
        black_elo: 0,
        result: h.result || '*',
        year: h.year || '',
        eco: '',
        event: h.event || tempPath,
        category: 'Ref',
        _myworkPath: h.path,
        _myworkGameIndex: h.game_index,
        _targetPly: h.ply || 0,
      }));
      const shortName = tempPath.split('/').pop().replace(/\.pgn$/i, '');
      $('dbStatusBadge').textContent = `${shortName}: ${hits.length.toLocaleString()} games · ${ms}ms`;
      $('dbStatusBadge').classList.add('live');
      renderDbResults(moves, games);
      return;
    } catch (err) {
      if (err?.name === 'AbortError' || seq !== dbLookupSeq) return;
    }
  }
  const fen4 = queryFen.split(' ').slice(0, 4).join(' ');
  const include = Object.entries(dbFilters).filter(([, v]) => v === 'include').map(([k]) => k).join(',');
  const exclude = Object.entries(dbFilters).filter(([, v]) => v === 'exclude').map(([k]) => k).join(',');
  const minElo = $('filterElo').value || 0;
  const minYear = $('filterYear').value || 0;

  // Compute an indexed anchor FEN at ply 38-39 along the current line for smart continuation past move 20
  let anchorParam = '';
  if (!frozenDbFen && cursor > 38 && study?.line?.length >= 38) {
    try {
      const sim = new Chess(startFen);
      const anchorPly = Math.min(39, cursor - 1);
      for (let i = 0; i < anchorPly; i++) sim.play(study.line[i].move);
      anchorParam = `&anchor_fen=${encodeURIComponent(sim.fen())}`;
    } catch {}
  } else if (lastDbAnchorFen && lastDbAnchorFen !== queryFen && cursor > 36) {
    anchorParam = `&anchor_fen=${encodeURIComponent(lastDbAnchorFen)}`;
  }

  try {
    const res = await fetch(
      `${localBaseUrl()}/api/db/lookup?fen=${encodeURIComponent(queryFen)}${anchorParam}&include=${include}&exclude=${exclude}&min_elo=${minElo}&min_year=${minYear}`,
      { headers: authHeaders(), signal: ctrl.signal }
    );
    if (seq !== dbLookupSeq || activeBoardId !== originBoardId) return;
    if (res.ok) {
      const data = await res.json();
      if (seq !== dbLookupSeq || activeBoardId !== originBoardId) return;
      if ((data.matched_games ?? 0) > 0 && cursor <= 40) {
        lastDbAnchorFen = queryFen;
      }
      const matched = (data.matched_games ?? 0).toLocaleString();
      const total = (data.total_games ?? 0).toLocaleString();
      const ms = typeof data.elapsed_ms === 'number' ? ` · ${data.elapsed_ms.toFixed(1)}ms` : '';
      const samp = data.sampled ? ' (sampled)' : '';
      $('dbStatusBadge').textContent = `${matched} / ${total}${ms}${samp}`;
      $('dbStatusBadge').classList.add('live');
      renderDbResults(data.moves || [], data.games || []);
      if (!data.matched_games) TalonDatabases.explainEmpty(queryFen, () => seq === dbLookupSeq && activeBoardId === originBoardId);
      return;
    }
  } catch (err) {
    if (err?.name === 'AbortError' || seq !== dbLookupSeq) return;
    // Reference DB endpoint not attached; show starter opening book fallback
  }
  if (seq !== dbLookupSeq || activeBoardId !== originBoardId) return;

  $('dbStatusBadge').textContent = 'Starter Book (No Ref DB)';
  $('dbStatusBadge').title = 'No local reference database attached yet. Showing built-in starter opening book.';
  $('dbStatusBadge').classList.remove('live');
  const starter = STARTER_BOOK[fen4] || [];
  renderDbResults(starter, []);
}

function renderDbResults(moves, games) {
  radarLastDbMoves = moves;
  radarLastDbGames = games;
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
      btn.dataset.san = m.san;
      const cnt = m.games >= 1_000_000 ? `${(m.games / 1_000_000).toFixed(1)}M`
        : m.games >= 1_000 ? `${(m.games / 1_000).toFixed(1)}k` : String(m.games);
      const score = (m.w + m.d * 0.5).toFixed(0) + '%';
      btn.innerHTML = `
        <span class="db-san"><span class="cov-dot cov-gap"></span>${m.san}</span>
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
    applyDbTreeCoverageDots();
  }

  const gamesEl = $('matchingGames');
  const curBoard = boards.find(b => b.id === activeBoardId);
  const activeDbKey = (curBoard?.tempRefDbPath && $('tabTempRef')?.classList.contains('active'))
    ? curBoard.tempRefDbPath
    : 'baza';
  renderSortableGamesTable({
    container: gamesEl,
    games,
    dbKey: activeDbKey,
    fromFen: frozenDbFen || chess.fen(),
    cfgHiddenKey: 'hiddenColsExplore',
    sortStateKey: 'explore',
    enableMultiSelect: true,
  });
}

// --- Bridge WebSocket & Session Timer ---
function updateConnectionUi(isConnected, label = null) {
  connected = isConnected;
  $('connLed').className = 'led ' + (isConnected ? 'ok' : 'err');
  const tag = isCloudMode() ? '☁ Cloud' : 'Local';
  $('connLabel').textContent = label ? `${tag}: ${label}` : (isConnected ? `${tag}: Connected` : `${tag}: Disconnected`);
  if (typeof window.syncEnginePaneView === 'function') window.syncEnginePaneView();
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

// Lc0 only takes up space where it exists: on this PC, or on the connected cloud machine.
let lc0Installed = false;
const lc0Shown = () => lc0Installed && cfg.lc0Visible !== false;

function applyBridgeStatus(st) {
  bridgeStatus = st;
  const hasLc0 = Boolean(st.lc0) && st.lc0.last_error !== 'not configured';
  if (hasLc0 !== lc0Installed) {
    lc0Installed = hasLc0;
    syncEngineTogglesUi();
  }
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

async function loadLc0WeightsList() {
  const sel = $('lc0WeightsSelect');
  if (!sel) return;
  try {
    const res = await apiFetch('/lc0/weights');
    const list = res?.weights || [];
    if (!list.length) {
      sel.hidden = true;
      return;
    }
    const prev = sel.value;
    sel.innerHTML = '';
    for (const w of list) {
      const opt = document.createElement('option');
      opt.value = w.path;
      const label = w.name.replace(/\.pb\.gz$|\.pb$/i, '');
      opt.textContent = `${label} (${w.size_mb}M)`;
      sel.append(opt);
    }
    if (prev && list.some(w => w.path === prev)) sel.value = prev;
    sel.hidden = false;
  } catch {
    sel.hidden = true;
  }
}

$('lc0WeightsSelect')?.addEventListener('change', async () => {
  const path = $('lc0WeightsSelect')?.value;
  if (!path) return;
  try {
    await apiFetch('/engine/options', {
      method: 'POST',
      body: JSON.stringify({ engine: 'lc0', options: { WeightsFile: path } }),
    });
    toast(`Switched Lc0 net → ${path.split(/[\\/]/).pop()}`);
  } catch (err) {
    toast(`Failed to switch Lc0 net: ${err.message}`);
  }
});

function connectBridge() {
  engineQueue = Promise.resolve();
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
    if (isCloudMode()) TalonRentals.checkGuard();
    if (cloudLinkNotice) {
      cloudLinkNotice = '';
      setVastBanner('');
      toast('Cloud connection is back');
    }
    loadLc0WeightsList();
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
      case 'cloud_rentals':
        TalonRentals.onConnect(evt);
        break;
      case 'engine_info':
        // Ignore currmove-only or PV-less UCI info lines so stale cross-turn scores can NEVER invert the eval bar!
        if (!evt.info.pv || !evt.info.pv.length || !evt.info.score) break;
        if (evt.engine === 'stockfish_b') {
          if (!compareState.active) break;
          if (evt.search_id != null && evt.search_id !== compareSearchGen) break;
        } else {
          if (analyzePaused) break;
          // Exact search-generation check: drops stale packets even when the first PV move happens to be legal!
          // The first lines often arrive before the answer to /analyze, so only lines without an id wait for it.
          if (evt.search_id != null ? evt.search_id !== activeSearchGen : analyzePending) break;
          if (evt.search_id != null) heardSearchGen = evt.search_id;
          // Belt-and-suspenders legality guard (cached per FEN4 so 60 packets/sec never re-runs legalMoves!).
          const firstUci = evt.info.pv[0];
          if (!firstUci || firstUci.length < 4) break;
          const refChess = (threatMode && threatChess && evt.engine === 'stockfish') ? threatChess : chess;
          const refFen = refChess.fen();
          if (wsLegalCacheFen !== refFen) {
            wsLegalCacheFen = refFen;
            wsLegalCacheSet = new Set(refChess.legalMoves().map(m => m.uci));
          }
          if (!wsLegalCacheSet.has(firstUci)) break;
          evt.info._fen4 = currentFen4();
          evt.info._turn = refChess.turn;
        }
        if (!engineLines[evt.engine]) engineLines[evt.engine] = {};
        engineLines[evt.engine][evt.info.multipv || 1] = evt.info;
        if (evt.engine === 'stockfish_b') {
          renderCompareEngine();
        } else {
          scheduleEngineRender(evt.engine);
          if (evt.engine === 'stockfish' && compareState.active) {
            renderCompareEngineA();
            updateCompareDelta();
          }
        }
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
    if (isCloudMode()) showCloudLinkNotice(sock);
  };
}

let cloudLinkNotice = '';

// Says why the cloud engine went quiet. Asked only when its connection has just failed.
async function showCloudLinkNotice(sock) {
  const { notice, running, instance_id: id } = await localApiFetch('/api/vast/tunnel/status').catch(() => ({}));
  if (sock !== ws || connected || !isCloudMode()) return;
  if (!notice) {
    if (running === false && !id) TalonRentals.afterRestart();
    return;
  }
  if (notice.ended) return TalonRentals.ended([id], notice.message);
  updateConnectionUi(false, notice.message);
  if (notice.message === cloudLinkNotice) return;
  cloudLinkNotice = notice.message;
  setVastBanner(notice.message, !notice.retrying);
  toast(`Cloud: ${notice.message}`);
}

function activeEngineList() {
  const list = [];
  if (cfg.sfEnabled !== false && cfg.sfVisible !== false) list.push('stockfish');
  if (cfg.lc0Enabled !== false && lc0Shown()) list.push('lc0');
  return list;
}

let analyzeSeq = 0;
let activeSearchGen = 0;
let compareSearchGen = 0;
let heardSearchGen = 0; // The last search that sent a line.
let engineQueue = Promise.resolve();
let engineQueueSeq = 0;
let quietTimer = null;

// Engine requests go out one at a time and only the newest one waits. Sent all at once, an older position
// could reach the engine last, and it would then analyze a position that is no longer on the board.
function askEngine(path, body) {
  const seq = ++engineQueueSeq;
  const answer = engineQueue.then(() => seq === engineQueueSeq
    ? bridgeFetch(path, { method: 'POST', body: body && JSON.stringify(body), signal: AbortSignal.timeout(30000) })
    : null);
  engineQueue = answer.catch(() => {});
  return answer;
}

// A safety net: an engine that is on but sends nothing is asked again, and then started afresh.
function watchForQuietEngine(gen, body, tries = 0) {
  clearTimeout(quietTimer);
  if (tries > 2) return;
  quietTimer = setTimeout(async () => {
    const waiting = () => gen === activeSearchGen && heardSearchGen !== gen && connected && !analyzePaused;
    if (!waiting() || !chess.legalMoves().length) return;
    try {
      if (tries) {
        body.engines.forEach(unloadInTurn);
        await engineQueue;
        if (!waiting()) return;
      }
      await askEngine('/analyze', body);
    } catch {}
    if (waiting()) watchForQuietEngine(gen, body, tries + 1);
  }, 2500 * 2 ** tries);
}

let wsLegalCacheFen = '';
let wsLegalCacheSet = new Set();

function scheduleAnalyze() {
  const mySeq = ++analyzeSeq;
  const mySearchGen = ++activeSearchGen;
  clearTimeout(quietTimer);
  engineLines = { stockfish: {}, lc0: {} };
  renderEnginePane('stockfish');
  renderEnginePane('lc0');
  renderEngineArrows();
  if (!connected) return;
  if (analyzePaused) {
    analyzePending = false;
    clearTimeout(analyzeDebounce);
    askEngine('/stop').catch(() => {});
    return;
  }
  const engines = activeEngineList();
  analyzePending = true;
  clearTimeout(analyzeDebounce);
  analyzeDebounce = setTimeout(async () => {
    if (mySeq !== analyzeSeq) return;
    try {
      if (!engines.length) {
        if (mySeq === analyzeSeq) analyzePending = false;
        const st = await askEngine('/stop');
        if (st) applyBridgeStatus(st);
        return;
      }
      const movesUci = currentMovesUci();
      const hasNull = movesUci.includes('0000');
      const body = {
        fen: hasNull ? chess.fen() : (startFen === Chess.START_FEN ? 'startpos' : startFen),
        moves: hasNull ? [] : movesUci,
        multipv: cfg.sfMultipv || cfg.multipv || 3,
        stockfish_multipv: cfg.sfMultipv || 3,
        lc0_multipv: cfg.lc0Multipv || 3,
        engines,
        search_id: mySearchGen,
      };
      const st = await askEngine('/analyze', body);
      if (mySeq === analyzeSeq) {
        analyzePending = false;
        if (st) applyBridgeStatus(st);
        watchForQuietEngine(mySearchGen, body);
      }
    } catch {
      if (mySeq === analyzeSeq) analyzePending = false;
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
  const variantLabel = variantPgnTag(activeVariant);
  if (variantLabel) lines.push(`[Variant "${variantLabel}"]`);
  const defaultStart = variantStartFen(activeVariant);
  const isCustomStart = startFen && startFen !== defaultStart;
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
  activeVariant = normVariant(extractPgnVariant(pgnText || ''));
  const fen = (fenText || '').trim() || Study.extractFenHeader(pgnText) || variantStartFen(activeVariant);
  const testChess = new Chess(fen, activeVariant); // validates FEN
  const { study: nextStudy, mainPath } = Study.parsePgn(pgnText || '', Chess, testChess.fen(), activeVariant);

  startFen = testChess.fen();
  study = nextStudy;
  study.select(mainPath);
  cursor = targetCursor !== null ? Math.max(0, Math.min(targetCursor, mainPath.length)) : mainPath.length;
  selected = null;
  selectedDrop = null;
  resetNodeFenCache();
  rebuildPosition();
  syncShapesFromNode();
  saveLocalStudy();
  renderAll();
  scheduleAnalyze();
  syncTempRefTabForActiveBoard();
  loadDatabase();
}

function renderGameHeaderBanner() {
  const box = $('gameHeaderBanner');
  const titleBtn = $('notTitleBtn');
  const ecoTag = $('notEcoTag');
  const h = activeGameHeaders || {};
  const hasWhite = Boolean(h.white && h.white !== '?' && h.white !== 'Enter New Game');
  const hasBlack = Boolean(h.black && h.black !== '?');
  const hasEvent = Boolean(h.event && h.event !== '?' && h.event !== 'Analysis' && h.event !== 'chess-cloud Analysis');
  const hasDate = Boolean(h.date && !h.date.startsWith('????'));
  const isSavedDbGame = Boolean(activeMyWorkPath && activeMyWorkGameIndex !== null);
  const isRealGame = hasWhite || hasBlack || Boolean(h.whiteElo || h.blackElo || hasEvent || h.eco || hasDate) || isSavedDbGame;

  if (titleBtn) {
    if (hasWhite && hasBlack) titleBtn.textContent = `${h.white} – ${h.black}`;
    else if (hasWhite) titleBtn.textContent = h.white;
    else titleBtn.textContent = 'Notation';
  }
  if (ecoTag) {
    if (h.eco) {
      ecoTag.textContent = h.eco;
      ecoTag.hidden = false;
    } else {
      ecoTag.hidden = true;
    }
  }

  if (!box) return;
  if (!isRealGame) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  const wName = h.white || '?';
  const bName = h.black || '?';
  const wElo = h.whiteElo ? ` <span class="gh-elo">${escHtml(h.whiteElo)}</span>` : '';
  const bElo = h.blackElo ? ` <span class="gh-elo">${escHtml(h.blackElo)}</span>` : '';
  const res = h.result && h.result !== '*' ? `<span class="gh-res">${escHtml(h.result)}</span>` : '';
  let eventUsedAsTitle = false;
  if (hasWhite && hasBlack) {
    $('ghPlayers').innerHTML = `${escHtml(wName)}${wElo} – ${escHtml(bName)}${bElo}${res}`;
  } else if (hasWhite) {
    $('ghPlayers').innerHTML = `${escHtml(wName)}${wElo}${res}`;
  } else if (hasBlack) {
    $('ghPlayers').innerHTML = `? – ${escHtml(bName)}${bElo}${res}`;
  } else if (hasEvent) {
    eventUsedAsTitle = true;
    $('ghPlayers').innerHTML = `${escHtml(h.event)}${res}`;
  } else if (activeMyWorkPath) {
    const base = activeMyWorkPath.split('/').pop().replace(/\.pgn$/i, '');
    $('ghPlayers').innerHTML = `${escHtml(base)}${res}`;
  } else {
    $('ghPlayers').innerHTML = `${escHtml(wName)}${wElo} – ${escHtml(bName)}${bElo}${res}`;
  }

  const parts = [];
  if (h.event && h.event !== '?' && !eventUsedAsTitle) parts.push(escHtml(h.event));
  if (h.site && h.site !== '?' && h.site !== h.event) parts.push(escHtml(h.site));
  if (h.round && h.round !== '?') parts.push(`Rd ${escHtml(h.round)}`);
  if (hasDate) parts.push(escHtml(h.date));
  $('ghMeta').innerHTML = parts.join(' · ');
  $('ghMeta').hidden = parts.length === 0;
}
if ($('gameHeaderBanner')) $('gameHeaderBanner').onclick = () => openEditGameInfoDialog({ mode: 'board' });
if ($('boardEditInfoBtn')) $('boardEditInfoBtn').onclick = () => openEditGameInfoDialog({ mode: 'board' });
if ($('notTitleBtn')) $('notTitleBtn').onclick = () => openEditGameInfoDialog({ mode: 'board' });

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
const ONE_COLUMN_WIDTH = 700; // Below this the page shows one pane at a time. The same number is in styles.css.
const HALF_SCREEN_WIDTH = 1100; // Up to this the panes have their own sizes, and the board fills its pane.
const HALF_SPLITS = { splitV: 'splitVHalf', splitHL: 'splitHLHalf', splitHR: 'splitHRHalf' };

const isHalfScreen = () => window.innerWidth <= HALF_SCREEN_WIDTH;
const isComparing = () => typeof compareState !== 'undefined' && compareState.active;

// The setting that holds a divider's position in this kind of window.
function splitKey(key) {
  if (isComparing()) return key === 'splitV' ? 'splitVCompare' : key;
  return isHalfScreen() ? HALF_SPLITS[key] || key : key;
}

// At half screen the board's column can be widened, but the other one keeps enough room to be used.
const widestColumn = () => Math.min(72, 100 - 30000 / $('workspace').clientWidth);


function fitBoardToPane() {
  const pane = $('paneBoard');
  if (!pane) return;
  if (window.innerWidth <= ONE_COLUMN_WIDTH) {
    pane.style.maxHeight = '';
    document.documentElement.style.removeProperty('--board');
    return;
  }
  // In a small window the column is too narrow for the board to fill its pane. The pane below gets what is left.
  const splitter = pane.nextElementSibling;
  const trim = isHalfScreen() && !isComparing() && splitter?.classList.contains('splitter') && !splitter.hidden;
  pane.style.maxHeight = trim ? `${Math.max(238, pane.clientWidth - 50)}px` : '';
  const rect = pane.getBoundingClientRect();
  if (typeof compareState !== 'undefined' && compareState.active) {
    // Twin-Board layout: fit Board A + Rail + Board B cleanly with both Engine boxes directly beneath
    const maxW = Math.max(200, Math.floor((rect.width - 104) / 2));
    const maxH = Math.max(200, Math.floor(rect.height - 190));
    const sz = Math.floor(Math.min(maxW, maxH, 540));
    document.documentElement.style.setProperty('--board', `${sz}px`);
  } else {
    const pocketW = activeVariant === 'crazyhouse' ? 52 : 0;
    const maxW = Math.max(220, rect.width - 68 - pocketW);
    const maxH = Math.max(220, rect.height - 18);
    const sz = Math.floor(Math.min(maxW, maxH, 760));
    document.documentElement.style.setProperty('--board', `${sz}px`);
  }
}
if (window.ResizeObserver && $('paneBoard')) {
  new ResizeObserver(fitBoardToPane).observe($('paneBoard'));
}
window.addEventListener('resize', fitBoardToPane);

const DEFAULT_PANE_ORDER = ['paneBoard', 'paneDb', 'paneNotation', 'paneKib'];
const PANE_PRESETS = [
  { name: 'Classic', order: ['paneBoard', 'paneDb', 'paneNotation', 'paneKib'] },
  { name: 'Studio', order: ['paneBoard', 'paneNotation', 'paneDb', 'paneKib'] },
  { name: 'Board Right', order: ['paneNotation', 'paneKib', 'paneBoard', 'paneDb'] },
];
const PANE_LABELS = {
  paneBoard: 'Board',
  paneDb: 'Database',
  paneNotation: 'Notation',
  paneKib: 'Engines',
};

function getEffectivePaneOrder() {
  if (typeof compareState !== 'undefined' && compareState.active) {
    return DEFAULT_PANE_ORDER;
  }
  const saved = Array.isArray(cfg.paneOrder) && cfg.paneOrder.length === 4 ? cfg.paneOrder : DEFAULT_PANE_ORDER;
  const valid = DEFAULT_PANE_ORDER.every(id => saved.includes(id));
  return valid ? saved : DEFAULT_PANE_ORDER;
}

function applyPaneOrder() {
  const order = getEffectivePaneOrder();
  const colL = $('colLeft');
  const colR = $('colRight');
  const spL = $('splitHL');
  const spR = $('splitHR');
  if (!colL || !colR || !spL || !spR) return;
  const [tl, bl, tr, br] = order.map(id => $(id));
  if (!tl || !bl || !tr || !br) return;
  const desiredL = [tl, spL, bl];
  const desiredR = [tr, spR, br];
  const sameL = colL.children.length === 3 && desiredL.every((el, i) => colL.children[i] === el);
  const sameR = colR.children.length === 3 && desiredR.every((el, i) => colR.children[i] === el);
  if (!sameL) colL.replaceChildren(...desiredL);
  if (!sameR) colR.replaceChildren(...desiredR);
  const presetBtn = $('layoutPresetBtn');
  if (presetBtn) {
    const match = PANE_PRESETS.find(p => p.order.every((id, i) => id === order[i]));
    presetBtn.textContent = match ? `⊞ ${match.name}` : '⊞ Custom';
  }
}

function isPaneVisible(id) {
  if (id === 'paneBoard') return true;
  if (id === 'paneDb') return cfg.showDb !== false;
  if (id === 'paneNotation') return cfg.showNotation !== false;
  if (id === 'paneKib') return cfg.showEngines !== false;
  return true;
}

// Resizable 4-quadrant splitters (order-agnostic for drag-to-snap panes)
function applySplits() {
  if (window.innerWidth <= ONE_COLUMN_WIDTH) {
    for (const id of [...DEFAULT_PANE_ORDER, 'colLeft', 'colRight']) $(id).hidden = false; // The tabs choose the pane.
    fitBoardToPane();
    return;
  }
  applyPaneOrder();
  const order = getEffectivePaneOrder();
  const [tlId, blId, trId, brId] = order;
  const showDb = cfg.showDb !== false;
  const showNot = cfg.showNotation !== false;
  const showEng = cfg.showEngines !== false;

  for (const id of DEFAULT_PANE_ORDER) {
    const el = $(id);
    if (el) el.hidden = !isPaneVisible(id);
  }

  const visTL = isPaneVisible(tlId);
  const visBL = isPaneVisible(blId);
  const visTR = isPaneVisible(trId);
  const visBR = isPaneVisible(brId);
  const showLeft = visTL || visBL;
  const showRight = visTR || visBR;

  $('splitHL').hidden = !(visTL && visBL);
  $('splitHR').hidden = !(visTR && visBR);
  $('colLeft').hidden = !showLeft;
  $('colRight').hidden = !showRight;
  $('splitV').hidden = !(showLeft && showRight);

  if (!showRight) {
    $('colLeft').style.flex = '1 1 100%';
  } else if (!showLeft) {
    $('colRight').style.flex = '1 1 100%';
  } else {
    let vPct = cfg[splitKey('splitV')] || (isComparing() ? 67 : 46);
    if (splitKey('splitV') === 'splitVHalf') vPct = Math.max(100 - widestColumn(), Math.min(widestColumn(), vPct));
    $('colLeft').style.flex = `0 0 ${vPct}%`;
    $('colRight').style.flex = `1 1 ${100 - vPct}%`;
  }

  if (visTL && visBL) {
    $(tlId).style.flex = `0 0 ${cfg[splitKey('splitHL')] || 62}%`;
    $(blId).style.flex = `1 1 ${100 - (cfg[splitKey('splitHL')] || 62)}%`;
  } else if (visTL) {
    $(tlId).style.flex = '1 1 100%';
  } else if (visBL) {
    $(blId).style.flex = '1 1 100%';
  }

  if (visTR && visBR) {
    $(trId).style.flex = `0 0 ${cfg[splitKey('splitHR')] || 56}%`;
    $(brId).style.flex = `1 1 ${100 - (cfg[splitKey('splitHR')] || 56)}%`;
  } else if (visTR) {
    $(trId).style.flex = '1 1 100%';
  } else if (visBR) {
    $(brId).style.flex = '1 1 100%';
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
  if ($('openingTree') && $('matchingGames')) {
    const dbPct = cfg.splitDb || 36;
    $('openingTree').style.flex = `0 0 ${dbPct}%`;
    $('matchingGames').style.flex = `1 1 ${100 - dbPct}%`;
  }
  fitBoardToPane();
}

// Drag-and-drop any pane header onto another pane to snap/swap positions
let draggedPaneId = null;
function initPaneSnapDrag() {
  for (const id of DEFAULT_PANE_ORDER) {
    const pane = $(id);
    if (!pane) continue;
    const handles = pane.querySelectorAll(`:scope > .heading, :scope > .kib-toolbar, :scope > .board-top-bar, [data-pane-drag="${id}"]`);
    for (const handle of handles) {
      handle.draggable = true;
      handle.addEventListener('dragstart', e => {
        if (e.target.closest('button, input, select, a')) { e.preventDefault(); return; }
        if (typeof compareState !== 'undefined' && compareState.active) { e.preventDefault(); return; }
        draggedPaneId = id;
        e.dataTransfer.effectAllowed = 'move';
        e.dataTransfer.setData('text/x-talon-pane', id);
      });
      handle.addEventListener('dragend', () => {
        draggedPaneId = null;
        for (const q of document.querySelectorAll('.quad.pane-snap-target')) q.classList.remove('pane-snap-target');
      });
    }
    pane.addEventListener('dragover', e => {
      if (!draggedPaneId || draggedPaneId === id) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = 'move';
      pane.classList.add('pane-snap-target');
    });
    pane.addEventListener('dragleave', e => {
      if (!pane.contains(e.relatedTarget)) pane.classList.remove('pane-snap-target');
    });
    pane.addEventListener('drop', e => {
      pane.classList.remove('pane-snap-target');
      if (!draggedPaneId || draggedPaneId === id) return;
      e.preventDefault();
      const order = [...getEffectivePaneOrder()];
      const iA = order.indexOf(draggedPaneId);
      const iB = order.indexOf(id);
      if (iA >= 0 && iB >= 0) {
        [order[iA], order[iB]] = [order[iB], order[iA]];
        cfg.paneOrder = order;
        writeJSON(STORAGE_CFG, cfg);
        applySplits();
        toast(`Swapped ${PANE_LABELS[draggedPaneId]} ↔ ${PANE_LABELS[id]}`);
      }
      draggedPaneId = null;
    });
  }
}
initPaneSnapDrag();

if ($('layoutPresetBtn')) {
  $('layoutPresetBtn').onclick = () => {
    const cur = getEffectivePaneOrder();
    const curIdx = PANE_PRESETS.findIndex(p => p.order.every((id, i) => id === cur[i]));
    const next = PANE_PRESETS[(curIdx + 1) % PANE_PRESETS.length];
    cfg.paneOrder = [...next.order];
    writeJSON(STORAGE_CFG, cfg);
    applySplits();
    toast(`Layout: ${next.name}`);
  };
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
function switchMainView(view, skipDbListReload = false) {
  let libraryLoad;
  const isDb = view === 'databases';
  try { sessionStorage.setItem('chessCloudActiveView', isDb ? 'databases' : 'board'); } catch {}
  $('workspace').hidden = isDb;
  $('databasesView').hidden = !isDb;
  $('paneToggles').hidden = isDb;
  $('boardActions').hidden = isDb;
  if ($('boardTopTools')) $('boardTopTools').hidden = isDb;
  if ($('viewBoardBtn')) $('viewBoardBtn').classList.toggle('active', !isDb);
  if ($('viewDbBtn')) $('viewDbBtn').classList.toggle('active', isDb);
  if (isDb) {
    if (!skipDbListReload) libraryLoad = loadDatabasesWindow();
  } else {
    if (!boards.length) {
      createNewBoardTab('Board 1', true);
    } else if (!boardSquareSlots) {
      renderAll();
      loadDatabase();
    } else {
      renderEnginePane('stockfish');
      renderEnginePane('lc0');
    }
    applySplits();
  }
  renderBoardsBar();
  return libraryLoad;
}
if ($('viewBoardBtn')) $('viewBoardBtn').onclick = () => switchMainView('board');
if ($('viewDbBtn')) $('viewDbBtn').onclick = () => {
  closeDatabaseFullView();
  switchMainView('databases');
};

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
  markBoardDirty(true);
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
  markBoardDirty(true);
  saveLocalStudy();
  renderNotation();
  renderVarPopup();
};

// --- ChessBase-Style Databases Window Logic ---
function renderMiniBoard(fen, variant = 'standard') {
  const el = $('dbmMiniBoard');
  if (!el) return;
  const c = new Chess(fen || variantStartFen(variant), variant);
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

function extractMainlineTokens(pgn) {
  let body = (pgn || '').replace(/\r\n?/g, '\n');
  body = body.replace(/^\[[A-Za-z0-9_]+\s+"(?:\\.|[^"\\])*"\]\s*$/gm, '');
  const out = [];
  let i = 0, n = body.length, depth = 0;
  while (i < n) {
    const ch = body[i];
    if (ch === '{') {
      const end = body.indexOf('}', i + 1);
      i = end === -1 ? n : end + 1;
    } else if (ch === ';') {
      const end = body.indexOf('\n', i + 1);
      i = end === -1 ? n : end + 1;
    } else if (ch === '(') {
      depth++; i++;
    } else if (ch === ')') {
      if (depth > 0) depth--;
      i++;
    } else if (depth > 0 || /\s/.test(ch)) {
      i++;
    } else {
      let j = i;
      while (j < n && !/[\s(){};]/.test(body[j])) j++;
      const tok = body.slice(i, j).replace(/^\d+\.+/, '').replace(/[!?]{1,2}$/, '');
      i = j;
      if (tok && !tok.startsWith('$') && !['1-0', '0-1', '1/2-1/2', '*', '...'].includes(tok)) {
        out.push(tok);
      }
    }
  }
  return out;
}

let miniStudy = null;
let miniVariant = 'standard';
let miniStartFen = Chess.START_FEN;
let miniPath = []; // array of Study nodes from root to current selection
let miniNodeBtnMap = new Map();

function loadMiniGame(pgn) {
  try {
    miniVariant = normVariant(extractPgnVariant(pgn || ''));
    miniStartFen = Study.extractFenHeader(pgn || '') || variantStartFen(miniVariant);
    const parsed = Study.parsePgn(pgn || '', Chess, miniStartFen, miniVariant);
    miniStudy = parsed.study;
    miniPath = [];
    renderMiniTree();
    selectMiniPath([]);
  } catch {
    miniStudy = new Study();
    miniVariant = 'standard';
    miniStartFen = Chess.START_FEN;
    miniPath = [];
    renderMiniTree();
    selectMiniPath([]);
  }
}

function selectMiniPath(path) {
  miniPath = path.slice();
  const c = new Chess(miniStartFen, miniVariant);
  for (const node of miniPath) {
    try { c.play(node.move); } catch { break; }
  }
  renderMiniBoard(c.fen(), miniVariant);
  const el = $('dbmMiniNotation');
  if (!el) return;
  const prev = el.querySelector('.mini-mv.active');
  if (prev) prev.classList.remove('active');
  const curNode = miniPath.length ? miniPath[miniPath.length - 1] : null;
  if (curNode) {
    const btn = miniNodeBtnMap.get(curNode);
    if (btn) {
      btn.classList.add('active');
      btn.scrollIntoView({ block: 'nearest' });
    }
  }
}

function stepMiniGame(dir) {
  if (!miniStudy) return;
  if (dir === 'home') { selectMiniPath([]); return; }
  if (dir === 'end') {
    const p = miniPath.slice();
    let cur = p.length ? p[p.length - 1] : miniStudy.root;
    while (cur && cur.children && cur.children.length) {
      cur = cur.children[0];
      p.push(cur);
    }
    selectMiniPath(p);
    return;
  }
  if (dir < 0) {
    if (miniPath.length > 0) selectMiniPath(miniPath.slice(0, -1));
  } else if (dir > 0) {
    const cur = miniPath.length ? miniPath[miniPath.length - 1] : miniStudy.root;
    if (cur && cur.children && cur.children.length) {
      selectMiniPath([...miniPath, cur.children[0]]);
    }
  }
}

function renderMiniTree() {
  const el = $('dbmMiniNotation');
  if (!el) return;
  miniNodeBtnMap = new Map();
  if (!miniStudy || !miniStudy.root.children.length) {
    el.innerHTML = '<span style="color:var(--muted)">No moves in this game.</span>';
    return;
  }
  const startParts = (miniStartFen || Chess.START_FEN).split(' ');
  const baseFullMove = parseInt(startParts[5] || '1', 10) || 1;
  const baseBlackStart = startParts[1] === 'b';

  const makeMoveBtn = (node, nodePath, plyIdx, isMain, forceBlackNum) => {
    const frag = document.createDocumentFragment();
    const totalHalf = (baseFullMove - 1) * 2 + (baseBlackStart ? 1 : 0) + plyIdx;
    const isWhite = (totalHalf % 2) === 0;
    const moveNum = Math.floor(totalHalf / 2) + 1;
    if (isWhite) {
      const num = document.createElement('span');
      num.className = 'mnum';
      num.textContent = `${moveNum}.`;
      frag.append(num);
    } else if (forceBlackNum) {
      const num = document.createElement('span');
      num.className = 'mnum';
      num.textContent = `${moveNum}…`;
      frag.append(num);
    }
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'mini-mv' + (isMain ? ' main' : '');
    const nagSym = node.nag && typeof NAG_TO_SYM !== 'undefined' ? (NAG_TO_SYM[node.nag] || '') : '';
    b.textContent = node.san + nagSym;
    const capturedPath = nodePath.slice();
    b.onclick = () => selectMiniPath(capturedPath);
    miniNodeBtnMap.set(node, b);
    frag.append(b, ' ');
    if (node.comment) {
      const cmt = document.createElement('span');
      cmt.className = 'mini-cmt';
      cmt.textContent = node.comment;
      frag.append(cmt, ' ');
    }
    return frag;
  };

  const renderBranch = (parentNode, prefixPath, startPly, container, isMainBranch, depth) => {
    let curParent = parentNode;
    let curPrefix = prefixPath.slice();
    let ply = startPly;
    let forceNum = true;
    while (curParent && curParent.children && curParent.children.length) {
      const mainChild = curParent.children[0];
      const nextPath = [...curPrefix, mainChild];
      container.append(makeMoveBtn(mainChild, nextPath, ply, isMainBranch, forceNum));
      forceNum = !!mainChild.comment;
      // Render sibling variations right after the main move
      if (curParent.children.length > 1) {
        for (let s = 1; s < curParent.children.length; s++) {
          const altChild = curParent.children[s];
          const varDiv = document.createElement('div');
          varDiv.className = 'mini-var';
          const altPath = [...curPrefix, altChild];
          varDiv.append(makeMoveBtn(altChild, altPath, ply, false, true));
          if (altChild.children && altChild.children.length) {
            renderBranch(altChild, altPath, ply + 1, varDiv, false, depth + 1);
          }
          container.append(varDiv);
        }
        forceNum = true;
      }
      curParent = mainChild;
      curPrefix = nextPath;
      ply += 1;
    }
  };

  const frag = document.createDocumentFragment();
  if (miniStudy.root.comment) {
    const cmt = document.createElement('div');
    cmt.className = 'mini-cmt';
    cmt.textContent = miniStudy.root.comment;
    frag.append(cmt);
  }
  renderBranch(miniStudy.root, [], 0, frag, true, 0);
  el.replaceChildren(frag);
}

function resetMiniPreview(label = 'Select a game to preview') {
  dbmSelectedGame = null;
  miniStudy = null;
  miniPath = [];
  miniNodeBtnMap = new Map();
  if ($('dbmMiniInfo')) $('dbmMiniInfo').textContent = label;
  if ($('dbmMiniNotation')) $('dbmMiniNotation').innerHTML = '';
  if ($('dbmLoadSelectedBtn')) $('dbmLoadSelectedBtn').disabled = true;
  renderMiniBoard(Chess.START_FEN);
}

const dbmCheckedGames = new Map();
// True while the ticked rows came from a drag rectangle. Rows ticked by hand stay ticked on click.
let dbmBoxSelected = false;
let boardDbBoxSelected = false;
function updateDbmMergeBtn() {
  const btn = $('dbmMergeSelBtn');
  const n = dbmCheckedGames.size;
  if (btn) {
    btn.hidden = n === 0;
    btn.textContent = `⊕ Merge (${n})`;
  }
  const delBtn = $('dbmDeleteSelBtn');
  if (delBtn) {
    const mwItems = [...dbmCheckedGames.values()].filter(x => x.mwPath && typeof x.g?.index === 'number');
    delBtn.hidden = mwItems.length === 0;
    if (mwItems.length > 0) delBtn.textContent = `🗑 Delete (${mwItems.length})`;
  }
}

async function deleteMyWorkGamesFromDb(mwPath, indices) {
  if (!mwPath || !indices.length) return;
  const uniqueDeleted = [...new Set(indices.filter(i => typeof i === 'number' && i >= 0))].sort((a, b) => a - b);
  if (!uniqueDeleted.length) return;
  const label = uniqueDeleted.length === 1 ? `game #${uniqueDeleted[0] + 1}` : `${uniqueDeleted.length} games`;
  if (!window.confirm(`Delete ${label} from ${mwPath}?`)) return;
  try {
    const res = await bridgeFetch('/api/mywork/delete-games', {
      method: 'POST',
      body: JSON.stringify({ path: mwPath, indices: uniqueDeleted }),
    });
    // Reconcile game indices across ALL open boards linked to this PGN file so subsequent saves
    // never overwrite the wrong game after earlier games are deleted!
    const deletedSet = new Set(uniqueDeleted);
    let detachedCount = 0;
    for (const b of boards) {
      if (b.activeMyWorkPath !== mwPath || typeof b.activeMyWorkGameIndex !== 'number') continue;
      if (deletedSet.has(b.activeMyWorkGameIndex)) {
        clearBoardAutoSaveTimer(b.id);
        b.activeMyWorkGameIndex = null;
        b.activeMyWorkFingerprint = null;
        b.dirty = true;
        b.editRev = (b.editRev || 0) + 1;
        detachedCount++;
      } else {
        let shift = 0;
        for (const d of uniqueDeleted) {
          if (d < b.activeMyWorkGameIndex) shift++;
        }
        if (shift > 0) {
          b.activeMyWorkGameIndex -= shift;
        }
      }
      if (b.id === activeBoardId) {
        setActiveMyWorkFile(b.activeMyWorkPath, b.activeMyWorkGameIndex, b.activeMyWorkFingerprint);
      }
    }
    persistBoards();
    renderBoardsBar();
    dbmCheckedGames.clear();
    updateDbmMergeBtn();
    const detachNote = detachedCount > 0
      ? ` (${detachedCount} open board${detachedCount === 1 ? '' : 's'} detached — use Save As to keep)`
      : '';
    toast(`✓ Deleted ${res.deleted} game${res.deleted === 1 ? '' : 's'} from ${mwPath}${detachNote}`);
    invalidateMyWorkCache(mwPath);
    if (dbmCurrentMyWorkPath === mwPath) {
      loadMyWorkDatabasePreview(mwPath, $('databasesView')?.classList.contains('db-opened'), true);
    }
    loadMyWorkTree();
  } catch (err) {
    toast(`Delete failed: ${err.message}`);
  }
}

if ($('dbmDeleteSelBtn')) {
  $('dbmDeleteSelBtn').onclick = async () => {
    const byPath = new Map();
    for (const item of dbmCheckedGames.values()) {
      if (!item.mwPath || typeof item.g?.index !== 'number') continue;
      if (!byPath.has(item.mwPath)) byPath.set(item.mwPath, []);
      byPath.get(item.mwPath).push(item.g.index);
    }
    for (const [p, idxs] of byPath.entries()) {
      await deleteMyWorkGamesFromDb(p, idxs);
    }
  };
}
if ($('dbmMergeSelBtn')) {
  $('dbmMergeSelBtn').onclick = async () => {
    const items = [...dbmCheckedGames.values()];
    if (!items.length) return;
    const entries = [];
    for (const item of items) {
      const pgn = await item.loadPgn();
      if (pgn) entries.push({ pgn, meta: item.g });
    }
    mergeGamesIntoCurrentStudy(entries);
    dbmCheckedGames.clear();
    updateDbmMergeBtn();
    switchMainView('board');
  };
}

let dbmCurrentMyWorkPath = null;
let dbmOtherKey = null; // The TalonDatabases entry on screen, if it is one of those.
let dbmCurrentMyWorkGames = [];
let dbmFocusPane = 'dblist';

// --- Firefox-Style Grouped Database Tabs ---
const dbmOpenTabs = []; // { id, kind: 'baza'|'mywork'|'other'|'dossier', group: 'Reference'|'MyWork', label, path }
let dbmActiveTabId = '__home__';
const dbmCollapsedGroups = new Set();

function renderDbmTabsBar() {
  renderBoardsBar();
}

function openOrFocusDbmTab(kind, path, label) {
  const id = kind === 'baza' ? 'baza' : `mw:${path}`;
  const group = kind === 'baza' ? 'Reference' : kind === 'other' ? 'Other' : kind === 'dossier' ? 'Players' : 'MyWork';
  if (!dbmOpenTabs.some(t => t.id === id)) {
    dbmOpenTabs.push({ id, kind, group, label, path });
  }
  if (kind !== 'dossier') recordRecentDb(kind === 'baza' ? 'baza' : path, kind, path, label);
  dbmCollapsedGroups.delete(group);
  activateDbmTab(id);
}

function activateDbmTab(id) {
  const tab = dbmOpenTabs.find(t => t.id === id);
  if (!tab) {
    dbmActiveTabId = '__home__';
    closeDatabaseFullView();
    renderDbmTabsBar();
    return;
  }
  dbmActiveTabId = tab.id;
  const isOther = tab.kind === 'other';
  dbmOtherKey = isOther ? tab.path : null;
  dbmCurrentMyWorkPath = tab.kind === 'mywork' ? tab.path : null;
  openDatabaseFullView();
  renderDbmTabsBar();
  if (tab.kind === 'dossier') {
    TalonDossier.activate(tab.path);
    return;
  }
  $('dbmSubTabPlayers').hidden = isOther;
  if (isOther && dbmActiveSubTab === 'players') switchDbmSubTab('games');
  if (tab.kind === 'baza' || isOther) {
    loadBazaPreview();
  } else {
    loadMyWorkDatabasePreview(tab.path, true);
  }
  if (typeof dbmActiveSubTab !== 'undefined' && dbmActiveSubTab === 'players' && typeof loadDbmPlayersList === 'function') {
    loadDbmPlayersList();
  }
}

function closeDbmTab(id) {
  const idx = dbmOpenTabs.findIndex(t => t.id === id);
  if (idx < 0) return;
  const onScreen = TalonPlaces.leave(`db:${id}`);
  const [closed] = dbmOpenTabs.splice(idx, 1);
  if (closed.kind === 'dossier') TalonDossier.close(closed.path);
  if (dbmActiveTabId === id) closeDatabaseFullView();
  else renderDbmTabsBar();
  if (onScreen) TalonPlaces.goBack();
}

function openDatabaseFullView() {
  $('databasesView')?.classList.add('db-opened');
  $('databasesView').classList.toggle('is-dossier', dbmActiveTabId.startsWith('mw:dossier:'));
  $('databasesView').dataset.openDb = dbmActiveTabId.replace(/^mw:/, '');
  if ($('dbmBackBtn')) $('dbmBackBtn').hidden = false;
  dbmFocusPane = 'games';
}

function closeDatabaseFullView() {
  $('databasesView')?.classList.remove('db-opened');
  if ($('dbmBackBtn')) $('dbmBackBtn').hidden = true;
  dbmFocusPane = 'dblist';
  dbmActiveTabId = '__home__';
  renderDbmTabsBar();
}

// Top Tabs ↔ Left Vertical Sidebar Tabs toggle
function applyTabsOrientation() {
  const vertical = !!cfg.verticalTabs;
  document.body.classList.toggle('vertical-tabs', vertical);
  const btn = $('tabsOrientBtn');
  if (btn) {
    btn.textContent = vertical ? '⬒' : '◧';
    btn.title = vertical ? 'Switch back to Top Tabs' : 'Switch to Left Sidebar Tabs';
  }
  requestAnimationFrame(fitBoardToPane);
}
if ($('tabsOrientBtn')) {
  $('tabsOrientBtn').onclick = () => {
    cfg.verticalTabs = !cfg.verticalTabs;
    writeJSON(STORAGE_CFG, cfg);
    applyTabsOrientation();
  };
}
applyTabsOrientation();

if ($('dbmBackBtn')) $('dbmBackBtn').onclick = closeDatabaseFullView;
renderDbmTabsBar();

function summarizePgnVcs(pgn) {
  if (!pgn) return { vcs: '', annotator: '' };
  const annMatch = pgn.match(/^\[Annotator\s+"([^"]*)"\]/m);
  const annotator = annMatch ? annMatch[1] : '';
  // Strip headers before counting variations / comments / arrows
  const body = pgn.replace(/^\[[^\]]*\]\s*$/gm, '');
  let vars = 0;
  let hasComment = false;
  let hasArrow = false;
  let inComment = false;
  for (let i = 0; i < body.length; i++) {
    const ch = body[i];
    if (ch === '{') {
      inComment = true;
      const close = body.indexOf('}', i + 1);
      const inner = close > i ? body.slice(i + 1, close) : '';
      if (inner.includes('[%cal') || inner.includes('[%csl')) hasArrow = true;
      if (inner.replace(/\[%[^\]]*\]/g, '').trim().length > 0) hasComment = true;
      if (close > i) { i = close; inComment = false; }
    } else if (ch === '}') {
      inComment = false;
    } else if (!inComment && ch === '(') {
      vars++;
    }
  }
  const parts = [];
  if (vars > 0) parts.push(`${vars}v`);
  if (hasComment) parts.push('C');
  if (hasArrow) parts.push('↗');
  return { vcs: parts.join(' '), annotator };
}

function makeTableResizable(tableEl, storageKey) {
  if (!tableEl) return;
  tableEl.classList.add('resizable-table');
  const ths = [...tableEl.querySelectorAll('thead th')];
  if (!ths.length) return;
  const saved = readJSON(storageKey) || {};
  ths.forEach((th, idx) => {
    if (typeof saved[idx] === 'number' && saved[idx] >= 24) {
      th.style.width = `${saved[idx]}px`;
    }
    if (idx === 0 && th.textContent.trim() === '') return; // skip checkbox col
    if (th.querySelector('.col-resizer')) return;
    const handle = document.createElement('span');
    handle.className = 'col-resizer';
    handle.title = 'Drag to resize column · double-click to reset';
    handle.onclick = e => e.stopPropagation();
    handle.ondblclick = e => {
      e.stopPropagation();
      th.style.width = '';
      delete saved[idx];
      writeJSON(storageKey, saved);
    };
    handle.onpointerdown = e => {
      e.preventDefault();
      e.stopPropagation();
      // Freeze all sibling header widths on drag start so table-layout:fixed doesn't fight back
      for (const oth of ths) {
        if (!oth.style.width) {
          oth.style.width = `${Math.max(26, Math.round(oth.getBoundingClientRect().width))}px`;
        }
      }
      handle.setPointerCapture(e.pointerId);
      handle.classList.add('resizing');
      const startX = e.clientX;
      const startW = th.getBoundingClientRect().width;
      const onMove = ev => {
        const w = Math.max(36, Math.round(startW + (ev.clientX - startX)));
        th.style.width = `${w}px`;
      };
      const onUp = () => {
        handle.classList.remove('resizing');
        tableEl._justResizedUntil = performance.now() + 260;
        ths.forEach((oth, i) => {
          if (i === 0 && oth.textContent.trim() === '') return;
          saved[i] = Math.round(oth.getBoundingClientRect().width);
        });
        writeJSON(storageKey, saved);
        handle.removeEventListener('pointermove', onMove);
        handle.removeEventListener('pointerup', onUp);
        handle.removeEventListener('pointercancel', onUp);
      };
      handle.addEventListener('pointermove', onMove);
      handle.addEventListener('pointerup', onUp);
      handle.addEventListener('pointercancel', onUp);
    };
    th.append(handle);
  });
}

makeTableResizable($('dbmPreviewTable'), 'talon.colWidths.dbmPreview');
makeTableResizable(document.querySelector('.dbm-table'), 'talon.colWidths.dbmList');
makeTableResizable($('dbmPlayersTable'), 'talon.colWidths.dbmPlayers');
makeTableResizable(document.querySelector('.imp-table'), 'talon.colWidths.impTable');
TalonColumns.attach($('dbmPlayersTable'), 'dbmPlayers', { resize: false, watch: true });
TalonColumns.attach(document.querySelector('.imp-table'), 'imports', { resize: false, watch: true });
TalonColumns.attach($('vastOffersBody')?.closest('table'), 'cloudOffers', { watch: true });
TalonColumns.attach($('vastInstancesBody')?.closest('table'), 'cloudMachines', { watch: true });

// Resizable right preview pane (mini-board + full variation notation)
(function wireDbmRightSplitter() {
  const sp = $('dbmPreviewSplitter');
  const rightPane = document.querySelector('.dbm-preview-right');
  if (!sp || !rightPane) return;
  if (typeof cfg.dbmRightW === 'number' && cfg.dbmRightW >= 240 && cfg.dbmRightW <= 680) {
    rightPane.style.width = `${cfg.dbmRightW}px`;
  }
  sp.ondblclick = () => {
    delete cfg.dbmRightW;
    rightPane.style.width = '';
    writeJSON(STORAGE_CFG, cfg);
  };
  sp.onpointerdown = e => {
    e.preventDefault();
    sp.setPointerCapture(e.pointerId);
    sp.classList.add('dragging');
    const startX = e.clientX;
    const startW = rightPane.getBoundingClientRect().width;
    const onMove = ev => {
      const w = Math.max(240, Math.min(680, Math.round(startW - (ev.clientX - startX))));
      rightPane.style.width = `${w}px`;
      cfg.dbmRightW = w;
    };
    const onUp = () => {
      sp.classList.remove('dragging');
      writeJSON(STORAGE_CFG, cfg);
      sp.removeEventListener('pointermove', onMove);
      sp.removeEventListener('pointerup', onUp);
      sp.removeEventListener('pointercancel', onUp);
    };
    sp.addEventListener('pointermove', onMove);
    sp.addEventListener('pointerup', onUp);
    sp.addEventListener('pointercancel', onUp);
  };
})();

// Sortable columns for #dbmPreviewTable
let dbmGameSortKey = 'index';
let dbmGameSortDir = 1; // 1 = asc, -1 = desc

function parseGameDateNum(g) {
  const raw = String(g.date || g.year || '').trim();
  const m = raw.match(/(\d{4})(?:[.\-/](\d{1,2}))?(?:[.\-/](\d{1,2}))?/);
  if (!m) return 0;
  return parseInt(m[1], 10) * 10000 + (parseInt(m[2] || '0', 10) * 100) + parseInt(m[3] || '0', 10);
}

function parseVcsScore(g) {
  const s = String(g.vcs || '');
  const m = s.match(/(\d+)v/);
  const v = m ? parseInt(m[1], 10) : 0;
  return v * 10 + (s.includes('C') ? 2 : 0) + (s.includes('↗') ? 1 : 0);
}

function sortDbmGamesList(list) {
  const k = dbmGameSortKey;
  const dir = dbmGameSortDir;
  return list.slice().sort((a, b) => {
    let cmp = 0;
    if (k === 'index') {
      const av = (a.index ?? a.id ?? 0);
      const bv = (b.index ?? b.id ?? 0);
      cmp = av - bv;
    } else if (k === 'white_elo' || k === 'black_elo' || k === 'moves') {
      cmp = (Number(a[k]) || 0) - (Number(b[k]) || 0);
    } else if (k === 'date') {
      const ad = parseGameDateNum(a);
      const bd = parseGameDateNum(b);
      if (!ad && !bd) cmp = 0;
      else if (!ad) return 1;
      else if (!bd) return -1;
      else cmp = ad - bd;
    } else if (k === 'vcs') {
      cmp = parseVcsScore(a) - parseVcsScore(b);
    } else {
      const as = String(a[k] || '').toLowerCase();
      const bs = String(b[k] || '').toLowerCase();
      cmp = as.localeCompare(bs);
    }
    if (cmp !== 0) return cmp * dir;
    return ((a.index ?? a.id ?? 0) - (b.index ?? b.id ?? 0));
  });
}

function updateDbmGameSortIndicators() {
  for (const th of document.querySelectorAll('#dbmPreviewTable th.sortable-th[data-g-sort]')) {
    const ind = th.querySelector('.sort-ind');
    if (!ind) continue;
    if (th.dataset.gSort === dbmGameSortKey) ind.textContent = dbmGameSortDir > 0 ? '▲' : '▼';
    else ind.textContent = '';
  }
}

for (const th of document.querySelectorAll('#dbmPreviewTable th.sortable-th[data-g-sort]')) {
  th.onclick = () => {
    const tbl = $('dbmPreviewTable');
    if (tbl && tbl._justResizedUntil && performance.now() < tbl._justResizedUntil) return;
    const k = th.dataset.gSort;
    if (dbmGameSortKey === k) {
      dbmGameSortDir = -dbmGameSortDir;
    } else {
      dbmGameSortKey = k;
      // Default descending for Date, Elo, Moves, Vars; ascending for #, names, ECO, etc.
      dbmGameSortDir = ['date', 'white_elo', 'black_elo', 'moves', 'vcs'].includes(k) ? -1 : 1;
    }
    updateDbmGameSortIndicators();
    if (dbmVirtState.list.length) {
      dbmVirtState.list = sortDbmGamesList(dbmVirtState.list);
      const wrap = document.querySelector('.dbm-preview-table-wrap');
      if (wrap) wrap.scrollTop = 0;
      renderDbmVirtualRange(0, Math.min(dbmVirtState.list.length, 80));
    }
  };
}
updateDbmGameSortIndicators();

// Virtualized Games Table renderer (keeps DOM under ~100 rows even for 10,000-game PGNs, zero scroll-loop!)
const DBM_ROW_H = 24;
const DBM_OVERSCAN = 30;
const DBM_HYSTERESIS = 8;
let dbmVirtState = { list: [], isMyWorkPath: null, activeKey: null, start: -1, end: -1 };
let dbmVirtRaf = 0;
let dbmVirtSuppressUntil = 0;

function makeDbmGameRow(g, isMyWorkPath, tbody) {
  const tr = document.createElement('tr');
  tr.style.height = `${DBM_ROW_H}px`;
  const mwPath = isMyWorkPath || g._myworkPath || null;
  const num = mwPath ? ((g.index ?? 0) + 1) : TalonDatabases.rowNumber(g);
  const rowKey = mwPath ? `${mwPath}#${g.index}` : `baza#${g.id}`;
  if (dbmVirtState.activeKey === rowKey) tr.classList.add('active-row');
  const vcs = g.vcs || (g.pgn ? summarizePgnVcs(g.pgn).vcs : '');
  const annotator = g.annotator || '';
  const dateStr = (g.date && g.date !== '????.??.??') ? g.date : (g.year || '—');
  const isChecked = dbmCheckedGames.has(rowKey);
  const hiddenCols = new Set(Array.isArray(cfg.hiddenColsDbm) ? cfg.hiddenColsDbm : []);
  const hc = col => hiddenCols.has(col) ? ' col-hidden' : '';
  const snKey = mwPath ? `mw:${mwPath}#${g.index}@` : `db:${g.id}@`;
  const cachedSn = snippetCache.get(snKey);
  tr.innerHTML = `
    <td style="text-align:center;width:24px" data-col="check"><input type="checkbox" class="row-check"${isChecked ? ' checked' : ''} title="Select to merge or delete"></td>
    <td class="g-elo${hc('index')}" data-col="index">${escHtml(num)}</td>
    <td class="g-player${hc('white')}" data-col="white" title="${escHtml(g.white)}">${escHtml(g.white)}</td>
    <td class="g-elo${hc('white_elo')}" data-col="white_elo">${escHtml(g.white_elo || '—')}</td>
    <td class="g-player${hc('black')}" data-col="black" title="${escHtml(g.black)}">${escHtml(g.black)}</td>
    <td class="g-elo${hc('black_elo')}" data-col="black_elo">${escHtml(g.black_elo || '—')}</td>
    <td class="g-res${hc('result')}" data-col="result">${escHtml(g.result)}</td>
    <td class="g-elo${hc('moves')}" data-col="moves">${escHtml(g.moves || '—')}</td>
    <td class="g-vcs${hc('vcs')}" data-col="vcs" title="Variations / Comments / Arrows">${escHtml(vcs || '—')}</td>
    <td class="g-eco${hc('eco')}" data-col="eco">${escHtml(g.eco || '')}</td>
    <td class="g-ev${hc('event')}" data-col="event" title="${escHtml(g.event || '')}">${escHtml(g.event || '')}</td>
    <td class="g-yr${hc('date')}" data-col="date">${escHtml(dateStr)}</td>
    <td class="g-ev${hc('annotator')}" data-col="annotator">${escHtml(annotator || '—')}</td>
    <td class="g-not${cachedSn ? ' loaded' : ''}${hc('notation')}" data-col="notation" data-sn-key="${escHtml(snKey)}" data-sn-id="${mwPath ? g.index : g.id}" data-sn-mw="${escHtml(mwPath || '')}" title="${escHtml(cachedSn || 'Moves preview (loaded on demand)')}">${escHtml(cachedSn || '…')}</td>
  `;
  const loadPgn = async () => {
    if (g.pgn) return g.pgn;
    if (mwPath) {
      return fetchSingleMyWorkGamePgn(mwPath, g.index);
    }
    const gd = await bridgeFetch(`/api/db/game/${g.id}`);
    return gd.pgn;
  };
  const cb = tr.querySelector('.row-check');
  tr.classList.toggle('selected-row', isChecked);
  tr.draggable = isChecked;
  tr._dbmRowInfo = { rowKey, g, loadPgn, mwPath, cb };
  cb.onclick = e => e.stopPropagation();
  cb.onchange = () => {
    if (cb.checked) dbmCheckedGames.set(rowKey, { g, loadPgn, mwPath });
    else dbmCheckedGames.delete(rowKey);
    tr.classList.toggle('selected-row', cb.checked);
    tr.draggable = cb.checked;
    updateDbmMergeBtn();
  };
  tr.ondragstart = e => {
    if (!dbmCheckedGames.has(rowKey)) { e.preventDefault(); return; }
    draggedMultiGameEntries = [...dbmCheckedGames.values()];
    e.dataTransfer.effectAllowed = 'copy';
    e.dataTransfer.setData('text/plain', `${draggedMultiGameEntries.length} game(s)`);
  };
  tr.ondragend = () => { setTimeout(() => { draggedMultiGameEntries = null; }, 50); };
  tr.onclick = async e => {
    if (dbmBoxSelected && !e.ctrlKey && !e.metaKey && !e.shiftKey) clearBoxSelection('dbm');
    dbmFocusPane = 'games';
    dbmVirtState.activeKey = rowKey;
    for (const r of tbody.querySelectorAll('tr')) r.classList.remove('active-row');
    tr.classList.add('active-row');
    $('dbmMiniInfo').textContent = `${g.white} (${g.white_elo || '?'}) – ${g.black} (${g.black_elo || '?'}) [${g.result}] · ${g.event || ''} (${g.year || ''})`;
    $('dbmLoadSelectedBtn').disabled = false;
    if ($('dbmEditGameBtn')) $('dbmEditGameBtn').hidden = !(mwPath && typeof g.index === 'number');
    try {
      const pgn = await loadPgn();
      dbmSelectedGame = { pgn, label: `${g.white} – ${g.black}`, myworkPath: mwPath, gameIndex: mwPath ? (g.index ?? 0) : null, game: g, loadPgn };
      loadMiniGame(pgn);
    } catch {}
  };
  tr.ondblclick = async () => {
    try {
      const pgn = await loadPgn();
      const mwIdx = (mwPath && typeof g.index === 'number' && !Number.isNaN(g.index)) ? g.index : null;
      openGameInTab(pgn, mwPath, `${shortSurname(g.white)} – ${shortSurname(g.black)}`, null, mwIdx);
      switchMainView('board');
      toast(`Opened: ${g.white} – ${g.black}`);
    } catch {}
  };
  tr.oncontextmenu = e => {
    const checkedForSamePath = [...dbmCheckedGames.values()].filter(x => x.mwPath === mwPath && typeof x.g?.index === 'number');
    const menuItems = [
      { label: '♟ Open Game in Board', action: () => tr.ondblclick() },
      {
        label: dbmCheckedGames.size > 1
          ? `⊕ Merge ${dbmCheckedGames.size} Checked Games into Board`
          : '⊕ Merge into Current Board Notation',
        action: async () => {
          if (dbmCheckedGames.size > 1) {
            $('dbmMergeSelBtn')?.click();
            return;
          }
          const pgn = await loadPgn();
          if (pgn) { mergeGamesIntoCurrentStudy([{ pgn, meta: g }]); switchMainView('board'); }
        },
      },
    ];
    if (mwPath && typeof g.index === 'number') {
      menuItems.push({
        label: '✎ Edit Game Info…',
        action: () => openEditGameInfoDialog({ mode: 'db', mwPath, game: g, loadPgn }),
      });
      const delIndices = checkedForSamePath.length > 1
        ? checkedForSamePath.map(x => x.g.index)
        : [g.index];
      menuItems.push({
        label: delIndices.length > 1
          ? `🗑 Delete ${delIndices.length} Checked Games`
          : `🗑 Delete Game #${g.index + 1}`,
        danger: true,
        action: () => deleteMyWorkGamesFromDb(mwPath, delIndices),
      });
    }
    menuItems.push(
      { label: '👁 Preview on Mini-Board', action: () => tr.click() },
      { label: '📋 Copy PGN', action: async () => copyText(await loadPgn(), 'Copied PGN') },
    );
    showContextMenu(e, menuItems);
  };
  return tr;
}

function renderDbmVirtualRange(start, end) {
  const tbody = $('dbmPreviewGames');
  const { list, isMyWorkPath } = dbmVirtState;
  if (!tbody || !list.length) return;
  dbmVirtState.start = start;
  dbmVirtState.end = end;

  const frag = document.createDocumentFragment();
  if (start > 0) {
    const h = start * DBM_ROW_H;
    const topSpacer = document.createElement('tr');
    topSpacer.className = 'virt-spacer';
    topSpacer.innerHTML = `<td colspan="14" style="padding:0;border:none;height:${h}px"></td>`;
    frag.append(topSpacer);
  }
  for (let i = start; i < end; i++) {
    frag.append(makeDbmGameRow(list[i], isMyWorkPath, tbody));
  }
  if (end < list.length) {
    const h = (list.length - end) * DBM_ROW_H;
    const botSpacer = document.createElement('tr');
    botSpacer.className = 'virt-spacer';
    botSpacer.innerHTML = `<td colspan="14" style="padding:0;border:none;height:${h}px"></td>`;
    frag.append(botSpacer);
  }
  dbmVirtSuppressUntil = performance.now() + 80;
  tbody.replaceChildren(frag);
  if (typeof fetchVisibleDbmSnippets === 'function') fetchVisibleDbmSnippets();
}

function renderDbmVirtualWindow(force = false) {
  const tbody = $('dbmPreviewGames');
  const wrap = document.querySelector('.dbm-preview-table-wrap');
  const { list } = dbmVirtState;
  if (!tbody || !wrap || !list.length) return;
  if (!force && performance.now() < dbmVirtSuppressUntil) return;
  const scrollTop = wrap.scrollTop || 0;
  const viewH = wrap.clientHeight || 520;
  const visStart = Math.max(0, Math.floor(scrollTop / DBM_ROW_H));
  const visEnd = Math.min(list.length, Math.ceil((scrollTop + viewH) / DBM_ROW_H));

  // Hysteresis: skip DOM rebuild while visible rows are safely inside the already-rendered window
  if (
    !force &&
    dbmVirtState.start >= 0 &&
    visStart >= dbmVirtState.start + (dbmVirtState.start > 0 ? DBM_HYSTERESIS : 0) &&
    visEnd <= dbmVirtState.end - (dbmVirtState.end < list.length ? DBM_HYSTERESIS : 0)
  ) {
    return;
  }

  const start = Math.max(0, visStart - DBM_OVERSCAN);
  const end = Math.min(list.length, visEnd + DBM_OVERSCAN);
  if (!force && start === dbmVirtState.start && end === dbmVirtState.end) return;
  renderDbmVirtualRange(start, end);
}

const dbmPreviewWrapEl = document.querySelector('.dbm-preview-table-wrap');
if (dbmPreviewWrapEl) {
  dbmPreviewWrapEl.addEventListener('scroll', () => {
    if (performance.now() < dbmVirtSuppressUntil) return;
    if (dbmVirtRaf) return;
    dbmVirtRaf = requestAnimationFrame(() => {
      dbmVirtRaf = 0;
      renderDbmVirtualWindow(false);
    });
  }, { passive: true });
}

function renderPreviewGamesRows(games, isMyWorkPath = null, showAll = false) {
  dbmCheckedGames.clear();
  updateDbmMergeBtn();
  if ($('dbmEditGameBtn')) $('dbmEditGameBtn').hidden = true;
  resetMiniPreview(games.length ? 'Loading preview…' : 'No games in this view');
  const tbody = $('dbmPreviewGames');
  tbody.innerHTML = '';
  if (!games.length) {
    dbmVirtState = { list: [], isMyWorkPath, activeKey: null, start: -1, end: -1 };
    tbody.innerHTML = '<tr><td colspan="13" style="color:var(--muted);padding:10px">No games match the current filter.</td></tr>';
    return;
  }
  const rawList = showAll ? games : games.slice(0, 500);
  const list = (dbmGameSortKey === 'index' && dbmGameSortDir === 1) ? rawList : sortDbmGamesList(rawList);
  dbmVirtState = { list, isMyWorkPath, activeKey: null, start: -1, end: -1 };
  const wrap = document.querySelector('.dbm-preview-table-wrap');
  if (isMyWorkPath && dbmGameSortKey === 'index' && dbmGameSortDir === 1) {
    // Render the bottom window FIRST so wrap.scrollHeight is immediately full height, then scroll to bottom once!
    const initStart = Math.max(0, list.length - 80);
    renderDbmVirtualRange(initStart, list.length);
    if (wrap) wrap.scrollTop = wrap.scrollHeight;
    const dataRows = [...tbody.querySelectorAll('tr:not(.virt-spacer)')];
    const lastRow = dataRows[dataRows.length - 1];
    if (lastRow) lastRow.click();
    requestAnimationFrame(() => {
      if (wrap) {
        dbmVirtSuppressUntil = performance.now() + 80;
        wrap.scrollTop = wrap.scrollHeight;
      }
    });
  } else {
    renderDbmVirtualRange(0, Math.min(list.length, 80));
    if (wrap) wrap.scrollTop = 0;
    const firstRow = tbody.querySelector('tr:not(.virt-spacer)');
    if (firstRow) firstRow.click();
  }
}

let dbmPreviewSeq = 0;
const MAX_MYWORK_GAMES_CACHE = 4;
const myWorkGamesCache = new Map();
function putMyWorkGamesCache(relPath, games) {
  myWorkGamesCache.delete(relPath);
  myWorkGamesCache.set(relPath, games);
  while (myWorkGamesCache.size > MAX_MYWORK_GAMES_CACHE) {
    const oldest = myWorkGamesCache.keys().next().value;
    myWorkGamesCache.delete(oldest);
  }
}

// Small LRU + in-flight dedup cache for single-game PGN fetches (instant double-click, zero duplicate requests!)
const pgnSingleCache = new Map();
const pgnSingleFingerprintCache = new Map();

function fetchSingleMyWorkGamePgn(mwPath, idx) {
  const key = `${mwPath}#${idx}`;
  if (pgnSingleCache.has(key)) return pgnSingleCache.get(key);
  const prom = bridgeFetch(`/api/mywork/game?path=${encodeURIComponent(mwPath)}&index=${idx}`)
    .then(res => {
      if (res && typeof res.fingerprint === 'string') {
        pgnSingleFingerprintCache.set(key, res.fingerprint);
        if (pgnSingleFingerprintCache.size > 60) {
          const firstFpKey = pgnSingleFingerprintCache.keys().next().value;
          pgnSingleFingerprintCache.delete(firstFpKey);
        }
      }
      return res.pgn || '';
    })
    .catch(err => {
      pgnSingleCache.delete(key);
      pgnSingleFingerprintCache.delete(key);
      throw err;
    });
  pgnSingleCache.set(key, prom);
  if (pgnSingleCache.size > 40) {
    const firstKey = pgnSingleCache.keys().next().value;
    pgnSingleCache.delete(firstKey);
  }
  return prom;
}

function invalidateMyWorkCache(relPath = null) {
  if (relPath) {
    myWorkGamesCache.delete(relPath);
    for (const k of [...pgnSingleCache.keys()]) {
      if (k.startsWith(`${relPath}#`)) pgnSingleCache.delete(k);
    }
    for (const k of [...pgnSingleFingerprintCache.keys()]) {
      if (k.startsWith(`${relPath}#`)) pgnSingleFingerprintCache.delete(k);
    }
    if (typeof snippetCache !== 'undefined') {
      for (const k of [...snippetCache.keys()]) {
        if (k.includes(relPath)) snippetCache.delete(k);
      }
    }
  } else {
    myWorkGamesCache.clear();
    pgnSingleCache.clear();
    pgnSingleFingerprintCache.clear();
    if (typeof snippetCache !== 'undefined') snippetCache.clear();
  }
}

function filterAndRenderMyWorkGames(fullView = false) {
  const playerQ = ($('dbmSearchPlayer')?.value || '').trim().toLowerCase();
  const evQ = ($('dbmSearchEvent')?.value || '').trim().toLowerCase();
  const filtered = dbmCurrentMyWorkGames.filter(g => {
    if (playerQ && !(`${g.white || ''} ${g.black || ''}`).toLowerCase().includes(playerQ)) return false;
    if (evQ && !(`${g.event || ''} ${g.eco || ''}`).toLowerCase().includes(evQ)) return false;
    return true;
  });
  const total = dbmCurrentMyWorkGames.length;
  const shown = filtered.length;
  const label = shown === total
    ? `${total.toLocaleString()} game${total === 1 ? '' : 's'}`
    : `${shown.toLocaleString()} / ${total.toLocaleString()} games`;
  $('dbmPreviewTitle').textContent = `${dbmCurrentMyWorkPath} · ${label}`;
  renderPreviewGamesRows(filtered, dbmCurrentMyWorkPath, fullView || $('databasesView')?.classList.contains('db-opened'));
}

async function loadMyWorkDatabasePreview(relPath, fullView = false, forceReload = false) {
  const seq = ++dbmPreviewSeq;
  dbmCurrentMyWorkPath = relPath;
  dbmOtherKey = null;
  if (!forceReload && myWorkGamesCache.has(relPath)) {
    dbmCurrentMyWorkGames = myWorkGamesCache.get(relPath);
    putMyWorkGamesCache(relPath, dbmCurrentMyWorkGames);
    filterAndRenderMyWorkGames(fullView);
    return;
  }
  $('dbmPreviewTitle').textContent = `${relPath} (loading…)`;
  if ($('dbmPreviewGames')) {
    $('dbmPreviewGames').innerHTML = `<tr><td colspan="11" style="color:var(--muted);padding:12px">Loading ${escHtml(relPath)}…</td></tr>`;
  }
  resetMiniPreview(`Loading ${relPath}…`);
  try {
    const data = await bridgeFetch(`/api/mywork/games?path=${encodeURIComponent(relPath)}`);
    if (seq !== dbmPreviewSeq) return;
    dbmCurrentMyWorkGames = data.games || [];
    putMyWorkGamesCache(relPath, dbmCurrentMyWorkGames);
    filterAndRenderMyWorkGames(fullView);
  } catch (err) {
    if (seq !== dbmPreviewSeq) return;
    $('dbmPreviewTitle').textContent = `Error reading ${relPath}: ${err.message}`;
  }
}

let dbmSortKey = 'modified';
let dbmSortDir = -1; // -1 = desc, 1 = asc

function formatBytesShort(b) {
  if (!b) return '—';
  if (b >= 1e9) return (b / 1e9).toFixed(1) + ' GB';
  if (b >= 1e6) return (b / 1e6).toFixed(1) + ' MB';
  if (b >= 1e3) return (b / 1e3).toFixed(1) + ' KB';
  return b + ' B';
}

const formatShortDate = ms => TalonLibrary.shortDate(ms);

function updateDbmSortIndicators() {
  for (const th of document.querySelectorAll('.sortable-th[data-dbm-sort]')) {
    const ind = th.querySelector('.sort-ind');
    if (!ind) continue;
    if (th.dataset.dbmSort === dbmSortKey) ind.textContent = dbmSortDir > 0 ? '▲' : '▼';
    else ind.textContent = '';
  }
}

for (const th of document.querySelectorAll('.sortable-th[data-dbm-sort]')) {
  th.onclick = () => {
    const k = th.dataset.dbmSort;
    if (dbmSortKey === k) dbmSortDir = -dbmSortDir;
    else { dbmSortKey = k; dbmSortDir = (k === 'name') ? 1 : -1; }
    updateDbmSortIndicators();
    loadDatabasesWindow();
  };
}
updateDbmSortIndicators();

if ($('dbmNewDbBtn')) {
  $('dbmNewDbBtn').onclick = async () => {
    const raw = window.prompt('New PGN database name (e.g. SicilianPrep):');
    if (!raw || !raw.trim()) return;
    const clean = raw.trim().replace(/^\/+|\/+$/g, '').replace(/\.pgn$/i, '');
    if (!clean) return;
    const path = `${clean}.pgn`;
    const today = new Date().toISOString().slice(0, 10).replace(/-/g, '.');
    const emptyPgn = `[Event "${clean}"]\n[Site "chess-cloud"]\n[Date "${today}"]\n[Round "?"]\n[White "?"]\n[Black "?"]\n[Result "*"]\n\n*\n`;
    try {
      await bridgeFetch('/api/mywork/file', { method: 'POST', body: JSON.stringify({ path, pgn: emptyPgn }) });
      toast(`Created database MyWork/${path}`);
      loadDatabasesWindow();
      loadMyWorkTree();
    } catch (err) {
      toast(`Create failed: ${err.message}`);
    }
  };
}

const dbmSelectedDbs = new Set();
let syncDbListChecks = () => {}; // Updates the buttons for the checked rows of the list.
let dbmAllMyWorkPaths = [];

function toggleHideDatabases(dbKeys, forceHide = null) {
  const keys = (Array.isArray(dbKeys) ? dbKeys : [dbKeys]).filter(Boolean);
  if (!keys.length) return;
  const list = new Set(Array.isArray(cfg.hiddenDbs) ? cfg.hiddenDbs : []);
  let hidCount = 0;
  let unhidCount = 0;
  for (const k of keys) {
    const shouldHide = forceHide !== null ? Boolean(forceHide) : !list.has(k);
    if (shouldHide) {
      if (!list.has(k)) { list.add(k); hidCount++; }
      dbmSelectedDbs.delete(k);
      closeDbmTab(k === 'baza' ? 'baza' : `mw:${k}`);
    } else {
      if (list.has(k)) { list.delete(k); unhidCount++; }
      dbmSelectedDbs.delete(k);
    }
  }
  cfg.hiddenDbs = [...list];
  writeJSON(STORAGE_CFG, cfg);
  if (hidCount > 0) {
    const label = hidCount === 1
      ? `"${TalonDatabases.get(keys[0])?.title || (keys[0] === 'baza' ? getRefDbShortLabel() : keys[0]).split('/').pop().replace(/\.pgn$/i, '')}"`
      : `${hidCount} databases`;
    toast(`Hidden ${label} (view anytime under More, Hidden)`);
  } else if (unhidCount > 0) {
    const label = unhidCount === 1
      ? `"${TalonDatabases.get(keys[0])?.title || (keys[0] === 'baza' ? getRefDbShortLabel() : keys[0]).split('/').pop().replace(/\.pgn$/i, '')}"`
      : `${unhidCount} databases`;
    toast(`Unhid ${label}`);
  }
  loadDatabasesWindow();
  renderBoardsBar();
}

async function deleteStarterDb() {
  if (!window.confirm('Delete the sample reference database?\n\nIt does not go to Recently Deleted. You can add your own reference database at any time.')) return;
  try {
    await bridgeFetch('/api/db/starter', { method: 'DELETE' });
    refDbIsStarter = false;
    closeDbmTab('baza');
    toast('Deleted the sample reference database');
  } catch (err) {
    toast(`Could not delete it: ${err.message || err}`);
  }
  await loadDatabasesWindow();
  renderBoardsBar();
}

async function trashDatabases(dbKeys, labelOverride = null) {
  const keys = (Array.isArray(dbKeys) ? dbKeys : [dbKeys]).filter(k => k && k !== 'baza' && !TalonDatabases.has(k));
  if (!keys.length) {
    toast('No MyWork PGN databases selected to delete');
    return;
  }
  if (keys.length > 1) {
    const desc = labelOverride || `${keys.length} PGN databases`;
    if (!window.confirm(`Move ${desc} to Recently Deleted (kept 14 days)?`)) return;
  }
  let ok = 0;
  let failed = 0;
  for (const k of keys) {
    try {
      await bridgeFetch('/api/mywork/trash', { method: 'POST', body: JSON.stringify({ path: k }) });
      closeDbmTab(`mw:${k}`);
      invalidateMyWorkCache(k);
      dbmSelectedDbs.delete(k);
      if (typeof homeSelectedCardKeys !== 'undefined') homeSelectedCardKeys.delete(k);
      ok++;
    } catch {
      failed++;
    }
  }
  if (ok > 0) {
    toast(`Moved ${ok} database${ok === 1 ? '' : 's'} to Recently Deleted (14d)${failed ? ` · ${failed} failed` : ''}`);
  } else if (failed > 0) {
    toast(`Delete failed for ${failed} database${failed === 1 ? '' : 's'}`);
  }
  await loadDatabasesWindow();
  loadMyWorkTree();
  renderBoardsBar();
}

let dbPropsTarget = null;
function openDbPropertiesDialog(dbKey, title, metaStr = '') {
  dbPropsTarget = { dbKey, title };
  if ($('dbPropsMeta')) $('dbPropsMeta').textContent = metaStr || (dbKey === 'baza' ? 'Reference Database (data/db)' : `MyWork/${dbKey}`);
  const nameInp = $('dbPropsName');
  if (nameInp) {
    nameInp.value = dbKey === 'baza' ? title : dbKey.split('/').pop();
    nameInp.disabled = (dbKey === 'baza');
  }
  if ($('dbPropsIcon')) $('dbPropsIcon').value = (cfg.dbIcons && cfg.dbIcons[dbKey]) || '';
  if ($('dbPropsError')) $('dbPropsError').textContent = '';
  $('dbPropsDialog')?.showModal();
}

if ($('dbPropsForm')) {
  $('dbPropsForm').onsubmit = async e => {
    e.preventDefault();
    if (!dbPropsTarget) return;
    const { dbKey } = dbPropsTarget;
    const iconVal = $('dbPropsIcon')?.value || '';
    const errEl = $('dbPropsError');
    if (errEl) errEl.textContent = '';

    let finalKey = dbKey;
    if (dbKey !== 'baza') {
      const wantName = ($('dbPropsName')?.value || '').trim();
      const curBase = dbKey.split('/').pop();
      const normalizedWant = wantName.toLowerCase().endsWith('.pgn') ? wantName : `${wantName}.pgn`;
      if (wantName && normalizedWant.toLowerCase() !== curBase.toLowerCase()) {
        try {
          const res = await bridgeFetch('/api/mywork/rename', {
            method: 'POST',
            body: JSON.stringify({ old_path: dbKey, new_name: wantName }),
          });
          const newPath = res.new_path;
          finalKey = newPath;
          // Re-link open boards, DB tabs, caches, hidden list, and custom icons cleanly
          if (cfg.dbIcons && cfg.dbIcons[dbKey]) {
            cfg.dbIcons[newPath] = cfg.dbIcons[dbKey];
            delete cfg.dbIcons[dbKey];
          }
          if (Array.isArray(cfg.hiddenDbs)) {
            cfg.hiddenDbs = cfg.hiddenDbs.map(x => x === dbKey ? newPath : x);
          }
          for (const b of boards) {
            if (b.activeMyWorkPath === dbKey) b.activeMyWorkPath = newPath;
            if (b.tempRefDbPath === dbKey) b.tempRefDbPath = newPath;
          }
          if (activeMyWorkPath === dbKey) activeMyWorkPath = newPath;
          if (dbmCurrentMyWorkPath === dbKey) dbmCurrentMyWorkPath = newPath;
          for (const t of dbmOpenTabs) {
            if (t.path === dbKey) {
              t.path = newPath;
              t.id = `mw:${newPath}`;
              t.title = newPath.split('/').pop().replace(/\.pgn$/i, '');
            }
          }
          invalidateMyWorkCache(dbKey);
          invalidateMyWorkCache(newPath);
          persistBoards();
        } catch (err) {
          if (errEl) errEl.textContent = err.message || 'Rename failed';
          return;
        }
      }
    }

    cfg.dbIcons = cfg.dbIcons || {};
    if (iconVal) cfg.dbIcons[finalKey] = iconVal;
    else delete cfg.dbIcons[finalKey];
    writeJSON(STORAGE_CFG, cfg);
    $('dbPropsDialog')?.close();
    await loadDatabasesWindow();
    loadMyWorkTree();
    renderBoardsBar();
    toast(finalKey !== dbKey ? `Renamed to ${finalKey}` : 'Properties saved');
  };
}

async function copyOrExportMyWorkDb(relPath, mode = 'copy') {
  try {
    const data = await bridgeFetch(`/api/mywork/file?path=${encodeURIComponent(relPath)}`);
    const text = data.pgn || '';
    if (mode === 'copy') {
      await copyText(text, `Copied ${relPath} (${formatBytesShort(text.length)})`);
    } else {
      const blob = new Blob([text], { type: 'application/x-chess-pgn' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = relPath.split('/').pop();
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      toast(`Exported ${relPath.split('/').pop()}`);
    }
  } catch (err) {
    toast(`Failed to read ${relPath}: ${err.message}`);
  }
}

function recordRecentDb(key, kind, path, label) {
  if (!key) return;
  const list = Array.isArray(cfg.recentDbs) ? cfg.recentDbs.filter(x => x && x.key !== key) : [];
  list.unshift({ key, kind, path: path || null, label: label || key, ts: Date.now() });
  cfg.recentDbs = list.slice(0, 5);
  writeJSON(STORAGE_CFG, cfg);
}

function recordRecentGame(pgnText, myworkPath, gameIndex, headers, title) {
  const h = headers || {};
  const dedupKey = myworkPath ? `mw:${myworkPath}#${gameIndex ?? 0}` : `raw:${title || ''}|${h.white || ''}|${h.black || ''}`;
  const list = Array.isArray(cfg.recentGames) ? cfg.recentGames.filter(x => x && x.key !== dedupKey) : [];
  list.unshift({
    key: dedupKey,
    title: title || `${h.white || '?'} – ${h.black || '?'}`,
    white: h.white || '?',
    black: h.black || '?',
    result: h.result || '*',
    eco: h.eco || '',
    event: h.event || '',
    myworkPath: myworkPath || null,
    gameIndex: myworkPath ? (gameIndex ?? 0) : null,
    // Keep MyWork entries tiny (re-fetched from disk on open); store compact PGN only for Reference/unsaved games
    pgn: myworkPath ? null : String(pgnText || '').slice(0, 14000),
    ts: Date.now(),
  });
  cfg.recentGames = list.slice(0, 15);
  writeJSON(STORAGE_CFG, cfg);
}

function togglePinDb(dbKey, title) {
  const list = Array.isArray(cfg.pinnedDbs) ? [...cfg.pinnedDbs] : [];
  const idx = list.indexOf(dbKey);
  if (idx >= 0) {
    list.splice(idx, 1);
    toast(`Unpinned "${title}" from Library`);
  } else {
    list.push(dbKey);
    toast(`📌 Pinned "${title}" to Library`);
  }
  cfg.pinnedDbs = list;
  writeJSON(STORAGE_CFG, cfg);
  loadDatabasesWindow();
}

let dbmLoadGeneration = 0;
async function loadDatabasesWindow() {
  const sideEl = $('dbmFolderTree');
  const listEl = $('dbmDbList');
  const request = ++dbmLoadGeneration;
  const [status, tree] = await Promise.all([
    bridgeFetch('/api/db/status').catch(() => null).then(async s => { await TalonDatabases.load(s); return s; }),
    bridgeFetch('/api/mywork/tree').catch(() => null),
    TalonNew.loadCounts(),
  ]);
  if (request !== dbmLoadGeneration || $('databasesView').hidden) return;
  renderMiniBoard(Chess.START_FEN);
  const refCount = status?.total_games || 0;
  refDbIsStarter = !!status?.starter;
  const mwNodes = tree?.nodes || [];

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
  dbmAllMyWorkPaths = mwFiles.map(f => f.path);
  const mwByPath = new Map(mwFiles.map(f => [f.path, f]));

  // Update file datalist for Save Game As
  const fl = $('myworkFileList');
  if (fl) fl.innerHTML = mwFiles.map(f => `<option value="${f.name.replace(/\.pgn$/i, '')}"></option>`).join('');

  let trashItems = [];
  try {
    const tr = await bridgeFetch('/api/mywork/trash');
    trashItems = tr.items || [];
  } catch {}
  if (request !== dbmLoadGeneration || $('databasesView').hidden) return;
  const hasRefIndex = refCount > 0;
  const refTitle = getRefDbLabel(refCount);
  if (cachedDbCatalog) {
    cachedDbCatalog.hasRefIndex = hasRefIndex;
    cachedDbCatalog.refCount = refCount;
  }
  const hiddenSet = new Set(Array.isArray(cfg.hiddenDbs) ? cfg.hiddenDbs : []);
  const hiddenCount = mwFiles.filter(f => hiddenSet.has(f.path)).length + (hasRefIndex && hiddenSet.has('baza') ? 1 : 0)
    + TalonDatabases.all().filter(db => hiddenSet.has(db.key)).length;
  const isKnown = k => (k === 'baza' && hasRefIndex) || mwByPath.has(k) || TalonDatabases.has(k);
  const pinnedList = (Array.isArray(cfg.pinnedDbs) ? cfg.pinnedDbs : []).filter(isKnown);
  const pinnedSet = new Set(pinnedList);
  const recentDbs = (Array.isArray(cfg.recentDbs) ? cfg.recentDbs : []).filter(x => x && isKnown(x.key));
  const recentGames = Array.isArray(cfg.recentGames) ? cfg.recentGames : [];

  const openDbByKey = (dbKey) => {
    if (dbKey === 'baza') {
      openOrFocusDbmTab('baza', null, refTitle);
    } else if (TalonDatabases.has(dbKey)) {
      TalonDatabases.open(dbKey);
    } else {
      const f = mwByPath.get(dbKey);
      const label = f ? f.name.replace(/\.pgn$/i, '') : dbKey.split('/').pop().replace(/\.pgn$/i, '');
      openOrFocusDbmTab('mywork', dbKey, label);
    }
  };
  const labelForDbKey = (dbKey) => {
    if (dbKey === 'baza') return refTitle;
    if (TalonDatabases.has(dbKey)) return TalonDatabases.get(dbKey).title;
    const f = mwByPath.get(dbKey);
    return f ? f.name.replace(/\.pgn$/i, '') : dbKey.split('/').pop().replace(/\.pgn$/i, '');
  };

  sideEl.innerHTML = '';
  const collapsedGroups = (cfg.collapsedSideGroups && typeof cfg.collapsedSideGroups === 'object') ? cfg.collapsedSideGroups : {};
  const mkGroup = (title, groupKey = null, countBadge = '') => {
    if (!groupKey) {
      const g = document.createElement('div');
      g.className = 'dbm-side-group';
      g.textContent = title;
      sideEl.append(g);
      return false;
    }
    const isCollapsed = Boolean(collapsedGroups[groupKey] ?? groupKey === 'more');
    const g = document.createElement('button');
    g.type = 'button';
    g.className = 'dbm-side-group dbm-side-group-btn';
    g.title = isCollapsed ? `Expand ${title}` : `Minimize ${title}`;
    g.innerHTML = `<span class="dbm-side-caret">${isCollapsed ? '▸' : '▾'}</span><span>${escHtml(title)}</span>${countBadge !== '' ? `<span class="dbm-side-group-cnt">${escHtml(String(countBadge))}</span>` : ''}`;
    g.onclick = () => {
      cfg.collapsedSideGroups = { ...collapsedGroups, [groupKey]: !isCollapsed };
      writeJSON(STORAGE_CFG, cfg);
      loadDatabasesWindow();
    };
    sideEl.append(g);
    return isCollapsed;
  };
  const mkSide = (icon, label, filterVal, countText = '', onClickOverride = null, onCtx = null) => {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'dbm-side-item' + (!onClickOverride && dbmActiveSource === filterVal ? ' active' : '');
    b.innerHTML = `<span>${icon}</span><span class="dbm-side-label">${escHtml(label)}</span>${countText !== '' ? `<span class="dbm-side-count">${escHtml(String(countText))}</span>` : ''}`;
    b.title = label;
    b.onclick = onClickOverride || (() => {
      dbmActiveSource = filterVal;
      loadDatabasesWindow();
    });
    if (onCtx) b.oncontextmenu = onCtx;
    sideEl.append(b);
  };

  // 1. LIBRARY
  mkSide(TalonLibrary.icon('library'), 'Home', 'baza', mwFiles.length + (hasRefIndex && !hiddenSet.has('baza') ? 1 : 0)
    + TalonDatabases.all().filter(db => !hiddenSet.has(db.key)).length);
  mkSide(TalonLibrary.icon('clock'), 'Recent Games', 'recent-games', recentGames.length);
  TalonNew.addToSidebar(sideEl, mkSide, mkGroup);

  // 2. PINNED (Windows Quick Access / Library pins)
  if (!mkGroup('Pinned', 'pinned', pinnedList.length || '')) {
    if (!pinnedList.length) {
      const hint = document.createElement('div');
      hint.className = 'dbm-side-hint';
      hint.textContent = 'Right-click any DB → Pin';
      sideEl.append(hint);
    } else {
      for (const pk of pinnedList) {
        const lbl = labelForDbKey(pk);
        mkSide(TalonLibrary.icon('pin'), lbl, `pin:${pk}`, '', () => openDbByKey(pk), e => {
          showContextMenu(e, [
            { label: `📂 Open ${lbl}`, action: () => openDbByKey(pk) },
            { label: `✕ Unpin from Library`, action: () => togglePinDb(pk, lbl) },
          ]);
        });
      }
    }
  }

  // 3. FOLDERS (collapsible, drag-to-reorder, and hideable)
  if (folders.length) {
    const hiddenFoldersSet = new Set(Array.isArray(cfg.hiddenFolders) ? cfg.hiddenFolders : []);
    const customOrder = Array.isArray(cfg.folderOrder) ? cfg.folderOrder : [];
    const orderIndex = new Map(customOrder.map((p, idx) => [p, idx]));
    const orderedFolders = [...folders].sort((a, b) => {
      const ia = orderIndex.has(a) ? orderIndex.get(a) : Number.MAX_SAFE_INTEGER;
      const ib = orderIndex.has(b) ? orderIndex.get(b) : Number.MAX_SAFE_INTEGER;
      return ia !== ib ? ia - ib : a.localeCompare(b);
    });
    const visibleFolders = orderedFolders.filter(f => !hiddenFoldersSet.has(f));
    const hiddenFolders = orderedFolders.filter(f => hiddenFoldersSet.has(f));
    const foldersCollapsed = Boolean(cfg.foldersCollapsed);
    const showHiddenFolders = Boolean(cfg.showHiddenFolders);

    const saveFolderOrder = (nextList) => {
      cfg.folderOrder = nextList;
      writeJSON(STORAGE_CFG, cfg);
      loadDatabasesWindow();
    };
    const toggleHideFolder = (folderPath, forceHide = null) => {
      const set = new Set(Array.isArray(cfg.hiddenFolders) ? cfg.hiddenFolders : []);
      const shouldHide = forceHide !== null ? Boolean(forceHide) : !set.has(folderPath);
      if (shouldHide) set.add(folderPath);
      else set.delete(folderPath);
      cfg.hiddenFolders = [...set];
      writeJSON(STORAGE_CFG, cfg);
      if (shouldHide && dbmActiveSource === `folder:${folderPath}`) dbmActiveSource = 'baza';
      toast(shouldHide ? `Hidden folder "${folderPath}"` : `Unhid folder "${folderPath}"`);
      loadDatabasesWindow();
    };

    const g = document.createElement('button');
    g.type = 'button';
    g.className = 'dbm-side-group dbm-side-group-btn';
    g.title = foldersCollapsed ? 'Expand Folders' : 'Minimize Folders';
    g.innerHTML = `<span class="dbm-side-caret">${foldersCollapsed ? '▸' : '▾'}</span><span>Folders</span><span class="dbm-side-group-cnt">${visibleFolders.length}${hiddenFolders.length ? ` · ${hiddenFolders.length} hidden` : ''}</span>`;
    g.onclick = () => {
      cfg.foldersCollapsed = !cfg.foldersCollapsed;
      writeJSON(STORAGE_CFG, cfg);
      loadDatabasesWindow();
    };
    g.oncontextmenu = e => {
      const items = [
        { label: foldersCollapsed ? '▸ Expand Folders' : '▾ Minimize Folders', action: () => { cfg.foldersCollapsed = !cfg.foldersCollapsed; writeJSON(STORAGE_CFG, cfg); loadDatabasesWindow(); } },
      ];
      if (hiddenFolders.length) {
        items.push(
          { label: showHiddenFolders ? '👁 Hide Hidden Folders' : `👁 Show ${hiddenFolders.length} Hidden Folder${hiddenFolders.length === 1 ? '' : 's'}`, action: () => { cfg.showHiddenFolders = !cfg.showHiddenFolders; writeJSON(STORAGE_CFG, cfg); loadDatabasesWindow(); } },
          { label: `👁 Unhide All Folders (${hiddenFolders.length})`, action: () => { cfg.hiddenFolders = []; cfg.showHiddenFolders = false; writeJSON(STORAGE_CFG, cfg); loadDatabasesWindow(); toast('Unhid all folders'); } },
        );
      }
      if (customOrder.length) {
        items.push('sep', { label: '↕ Reset Folder Order (A–Z)', action: () => { cfg.folderOrder = []; writeJSON(STORAGE_CFG, cfg); loadDatabasesWindow(); } });
      }
      showContextMenu(e, items);
    };
    sideEl.append(g);

    if (!foldersCollapsed) {
      let draggedFolder = null;
      const listToShow = showHiddenFolders ? orderedFolders : visibleFolders;
      for (let idx = 0; idx < listToShow.length; idx++) {
        const f = listToShow[idx];
        const isHidFolder = hiddenFoldersSet.has(f);
        const inFolder = mwFiles.filter(m => m.path.startsWith(`${f}/`)).map(m => m.path);
        const visibleInFolder = inFolder.filter(p => !hiddenSet.has(p));
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'dbm-side-item dbm-side-folder' + (dbmActiveSource === `folder:${f}` ? ' active' : '') + (isHidFolder ? ' is-hidden-folder' : '');
        btn.draggable = true;
        btn.title = `${f} (drag to reorder · right-click to hide/delete)`;
        btn.innerHTML = `<span>${TalonLibrary.icon(isHidFolder ? 'eye' : 'folder')}</span><span class="dbm-side-label">${escHtml(f)}</span><span class="dbm-side-count">${inFolder.length}</span>`;
        btn.onclick = () => {
          dbmActiveSource = `folder:${f}`;
          loadDatabasesWindow();
        };
        btn.addEventListener('dragstart', e => {
          draggedFolder = f;
          btn.classList.add('is-dragging');
          e.dataTransfer.effectAllowed = 'move';
          e.dataTransfer.setData('text/plain', f);
        });
        btn.addEventListener('dragend', () => {
          draggedFolder = null;
          btn.classList.remove('is-dragging');
          for (const el of sideEl.querySelectorAll('.folder-drop-over')) el.classList.remove('folder-drop-over');
        });
        btn.addEventListener('dragover', e => {
          if (!draggedFolder || draggedFolder === f) return;
          e.preventDefault();
          e.dataTransfer.dropEffect = 'move';
          btn.classList.add('folder-drop-over');
        });
        btn.addEventListener('dragleave', () => btn.classList.remove('folder-drop-over'));
        btn.addEventListener('drop', e => {
          btn.classList.remove('folder-drop-over');
          if (!draggedFolder || draggedFolder === f) return;
          e.preventDefault();
          const next = orderedFolders.filter(x => x !== draggedFolder);
          const targetIdx = next.indexOf(f);
          next.splice(targetIdx >= 0 ? targetIdx : next.length, 0, draggedFolder);
          draggedFolder = null;
          saveFolderOrder(next);
        });
        btn.oncontextmenu = e => {
          const curIdx = orderedFolders.indexOf(f);
          const items = [
            { label: `📂 Open Folder "${f}"`, action: () => { dbmActiveSource = `folder:${f}`; loadDatabasesWindow(); } },
            { label: isHidFolder ? '👁 Unhide Folder' : '👁 Hide Folder', action: () => toggleHideFolder(f, !isHidFolder) },
          ];
          if (curIdx > 0) {
            items.push({ label: '↑ Move Folder Up', action: () => { const next = [...orderedFolders]; [next[curIdx - 1], next[curIdx]] = [next[curIdx], next[curIdx - 1]]; saveFolderOrder(next); } });
          }
          if (curIdx >= 0 && curIdx < orderedFolders.length - 1) {
            items.push({ label: '↓ Move Folder Down', action: () => { const next = [...orderedFolders]; [next[curIdx + 1], next[curIdx]] = [next[curIdx], next[curIdx + 1]]; saveFolderOrder(next); } });
          }
          items.push(
            'sep',
            { label: `👁 Hide All DBs in Folder (${visibleInFolder.length})`, action: () => toggleHideDatabases(inFolder, true) },
            { label: `👁 Unhide All DBs in Folder`, action: () => toggleHideDatabases(inFolder, false) },
            'sep',
            { label: `🗑 Delete Folder & ${inFolder.length} PGN${inFolder.length === 1 ? '' : 's'} (Recently Deleted)`, danger: true, action: () => trashDatabases(inFolder, `folder "${f}" (${inFolder.length} PGNs)`) },
          );
          showContextMenu(e, items);
        };
        sideEl.append(btn);
      }
      if (hiddenFolders.length) {
        const toggleHid = document.createElement('button');
        toggleHid.type = 'button';
        toggleHid.className = 'dbm-side-item dbm-side-subtoggle';
        toggleHid.textContent = showHiddenFolders
          ? `Hide ${hiddenFolders.length} hidden folder${hiddenFolders.length === 1 ? '' : 's'}`
          : `Show ${hiddenFolders.length} hidden folder${hiddenFolders.length === 1 ? '' : 's'}…`;
        toggleHid.onclick = () => {
          cfg.showHiddenFolders = !cfg.showHiddenFolders;
          writeJSON(STORAGE_CFG, cfg);
          loadDatabasesWindow();
        };
        sideEl.append(toggleHid);
      }
    }
  }

  // 4. MORE
  if (!mkGroup('More', 'more')) {
    if (hiddenCount > 0 || dbmActiveSource === 'hidden') {
      mkSide(TalonLibrary.icon('eye'), 'Hidden', 'hidden', hiddenCount);
    }
    mkSide(TalonLibrary.icon('trash'), 'Recently Deleted', 'trash', trashItems.length);
  }

  if (TalonNew.show(dbmActiveSource)) return;

  const showDbmTableOnly = () => {
    if ($('dbmHomeDashboard')) $('dbmHomeDashboard').innerHTML = '';
    if ($('dbmListWrap')) $('dbmListWrap').style.display = 'block';
  };

  listEl.innerHTML = '';

  // Special view: Recently Opened Games (last 15)
  if (dbmActiveSource === 'recent-games') {
    showDbmTableOnly();
    if ($('dbmSectionTitle')) $('dbmSectionTitle').textContent = `Recently Opened Games (${recentGames.length})`;
    if (!recentGames.length) {
      listEl.innerHTML = '<tr><td colspan="5" style="color:var(--muted);padding:14px">No recently opened games yet. Open any game from your databases and the last 15 will appear here.</td></tr>';
      return;
    }
    for (const rg of recentGames) {
      const tr = document.createElement('tr');
      const srcLabel = rg.myworkPath ? rg.myworkPath.replace(/\.pgn$/i, '') : 'Reference / Board';
      const titleTxt = rg.white && rg.black && (rg.white !== '?' || rg.black !== '?')
        ? `${rg.white} – ${rg.black}`
        : (rg.title || 'Game');
      tr.innerHTML = `
        <td style="text-align:center;width:26px">♟</td>
        <td class="g-player">${escHtml(titleTxt)}</td>
        <td class="g-elo">${escHtml(rg.result || '*')}</td>
        <td class="g-elo">${escHtml(rg.eco || '—')}</td>
        <td class="g-yr">${TalonLibrary.dateHtml(rg.ts)}</td>
        <td class="g-yr">${rg.gameIndex != null ? '#' + (rg.gameIndex + 1) : '—'}</td>
        <td class="g-eco">${rg.myworkPath ? 'PGN' : 'GAME'}</td>
        <td class="g-ev" style="max-width:260px">${escHtml(srcLabel)}</td>
      `;
      const doOpenRecent = async () => {
        try {
          if (rg.myworkPath && rg.gameIndex != null) {
            const pgn = await fetchSingleMyWorkGamePgn(rg.myworkPath, rg.gameIndex);
            openGameInTab(pgn, rg.myworkPath, titleTxt, null, rg.gameIndex);
            switchMainView('board');
          } else if (rg.pgn) {
            openGameInTab(rg.pgn, null, titleTxt);
            switchMainView('board');
          } else {
            toast('Could not reload this game snapshot.');
          }
        } catch (err) {
          toast(`Open failed: ${err.message}`);
        }
      };
      tr.ondblclick = doOpenRecent;
      tr.oncontextmenu = e => {
        showContextMenu(e, [
          { label: `♟ Open "${titleTxt}"`, action: doOpenRecent },
          ...(rg.myworkPath ? [{ label: `📂 Open ${srcLabel}`, action: () => openDbByKey(rg.myworkPath) }] : []),
          'sep',
          { label: '✕ Remove from Recent Games', action: () => {
            cfg.recentGames = (cfg.recentGames || []).filter(x => x.key !== rg.key);
            writeJSON(STORAGE_CFG, cfg);
            loadDatabasesWindow();
          } },
          { label: '🗑 Clear All Recent Games', danger: true, action: () => {
            cfg.recentGames = [];
            writeJSON(STORAGE_CFG, cfg);
            loadDatabasesWindow();
          } },
        ]);
      };
      listEl.append(tr);
    }
    return;
  }

  // Special view: Recently Deleted (14-day auto-flush trash)
  if (dbmActiveSource === 'trash') {
    showDbmTableOnly();
    if ($('dbmSectionTitle')) $('dbmSectionTitle').textContent = `Recently Deleted · Auto-flushes after 14 days (${trashItems.length})`;
    if (!trashItems.length) {
      listEl.innerHTML = '<tr><td colspan="5" style="color:var(--muted);padding:14px">Recently Deleted is empty. Deleted databases are kept here for 14 days before auto-flushing.</td></tr>';
      return;
    }
    for (const item of trashItems) {
      const tr = document.createElement('tr');
      tr.innerHTML = `
        <td style="text-align:center;width:26px">${TalonLibrary.icon('trash')}</td>
        <td class="g-player">${escHtml(item.name.replace(/\.pgn$/i, ''))}</td>
        <td class="g-elo">—</td>
        <td class="g-elo">${escHtml(formatBytesShort(item.size_bytes))}</td>
        <td class="g-yr">${TalonLibrary.dateHtml(item.deleted_ms)}</td>
        <td class="g-yr" style="color:var(--accent)">${item.days_left}d left</td>
        <td class="g-eco">TRASH</td>
        <td class="g-ev">${escHtml(item.original_path)}</td>
      `;
      const doRestore = async () => {
        try {
          const res = await bridgeFetch('/api/mywork/trash/restore', { method: 'POST', body: JSON.stringify({ id: item.id }) });
          toast(`Restored ${res.restored_path}`);
          await loadDatabasesWindow();
          loadMyWorkTree();
        } catch (err) { toast(`Restore failed: ${err.message}`); }
      };
      const doPurge = async () => {
        if (!window.confirm(`Permanently delete "${item.name}"? This cannot be undone.`)) return;
        try {
          await bridgeFetch(`/api/mywork/trash?id=${encodeURIComponent(item.id)}`, { method: 'DELETE' });
          toast(`Permanently deleted ${item.name}`);
          await loadDatabasesWindow();
        } catch (err) { toast(`Delete failed: ${err.message}`); }
      };
      tr.ondblclick = doRestore;
      tr.oncontextmenu = e => {
        showContextMenu(e, [
          { label: `↩ Restore "${item.name}"`, action: doRestore },
          { label: '✕ Delete Permanently', danger: true, action: doPurge },
          'sep',
          { label: '🗑 Empty All Recently Deleted', danger: true, action: async () => {
            if (!window.confirm(`Permanently delete all ${trashItems.length} item(s) in Recently Deleted?`)) return;
            await bridgeFetch('/api/mywork/trash', { method: 'DELETE' });
            toast('Emptied Recently Deleted');
            await loadDatabasesWindow();
          } },
        ]);
      };
      listEl.append(tr);
    }
    return;
  }

  if ($('dbmSectionTitle')) {
    $('dbmSectionTitle').textContent = dbmActiveSource === 'hidden'
      ? `Hidden Databases (${hiddenCount})`
      : 'My Databases';
  }
  const syncSelectAllCb = () => {
    const allCb = $('dbmSelectAllDbs');
    const boxes = [...listEl.querySelectorAll('.db-select-check')];
    const checked = boxes.filter(b => b.checked).length;
    if (allCb) {
      allCb.checked = boxes.length > 0 && checked === boxes.length;
      allCb.indeterminate = checked > 0 && checked < boxes.length;
    }
    const bulkBtn = $('dbmBulkHideBtn');
    const canBulk = dbmActiveSource !== 'trash' && dbmActiveSource !== 'recent-games';
    if (bulkBtn) {
      const n = dbmSelectedDbs.size;
      bulkBtn.hidden = !canBulk || n === 0;
      if (n > 0) {
        const isHiddenView = dbmActiveSource === 'hidden';
        bulkBtn.innerHTML = `${TalonLibrary.icon('eye')}${isHiddenView ? 'Unhide' : 'Hide'} (${n})`;
        bulkBtn.onclick = () => toggleHideDatabases([...dbmSelectedDbs], !isHiddenView);
      }
    }
    const bulkDelBtn = $('dbmBulkDeleteBtn');
    if (bulkDelBtn) {
      const trashable = [...dbmSelectedDbs].filter(k => k !== 'baza' && !TalonDatabases.has(k));
      bulkDelBtn.hidden = !canBulk || trashable.length === 0;
      if (trashable.length > 0) {
        bulkDelBtn.innerHTML = `${TalonLibrary.icon('trash')}Delete (${trashable.length})`;
        bulkDelBtn.onclick = () => trashDatabases(trashable);
      }
    }
  };
  syncDbListChecks = syncSelectAllCb;
  if ($('dbmSelectAllDbs')) {
    $('dbmSelectAllDbs').onchange = () => {
      const want = $('dbmSelectAllDbs').checked;
      for (const cb of listEl.querySelectorAll('.db-select-check')) {
        cb.checked = want;
        const key = cb.dataset.dbKey;
        if (want) dbmSelectedDbs.add(key);
        else dbmSelectedDbs.delete(key);
      }
      syncSelectAllCb();
    };
  }
  const addDbRow = (dbKey, title, gamesStr, sizeStr, modStr, crtStr, fmt, path, onSelect, onOpen) => {
    const tr = document.createElement('tr');
    const isChecked = dbmSelectedDbs.has(dbKey);
    const isHidden = hiddenSet.has(dbKey);
    const isPinned = pinnedSet.has(dbKey);
    const isBaza = dbKey === 'baza';
    const subFolder = !isBaza && dbKey.includes('/') ? dbKey.slice(0, dbKey.lastIndexOf('/')) : '';
    tr.innerHTML = `
      <td style="text-align:center;width:26px"><input type="checkbox" class="db-select-check" data-db-key="${escHtml(dbKey)}"${isChecked ? ' checked' : ''} title="Select database"></td>
      <td class="g-player" title="${escHtml(path)}">${renderDbIconHtml(dbKey, title)}${escHtml(title)}${isPinned ? ` <span class="home-dbc-mark" title="Pinned to Library">${TalonLibrary.icon('pin')}</span>` : ''}${subFolder ? `<span class="dbm-sub-pill">${escHtml(subFolder)}</span>` : ''}</td>
      <td class="g-elo">${escHtml(gamesStr)}</td>
      <td class="g-elo">${escHtml(sizeStr)}</td>
      <td class="g-yr">${typeof modStr === 'number' ? TalonLibrary.dateHtml(modStr) : escHtml(modStr)}</td>
    `;
    const cb = tr.querySelector('.db-select-check');
    cb.onclick = e => e.stopPropagation();
    cb.onchange = () => {
      if (cb.checked) dbmSelectedDbs.add(dbKey);
      else dbmSelectedDbs.delete(dbKey);
      syncSelectAllCb();
    };
    tr.onclick = () => {
      if (Date.now() - homeLastMarqueeEndTs < 150) return;
      dbmFocusPane = 'dblist';
      for (const r of listEl.querySelectorAll('tr')) r.classList.remove('active-row');
      tr.classList.add('active-row');
      onSelect();
    };
    tr.oncontextmenu = e => {
      if (TalonDatabases.has(dbKey)) return showContextMenu(e, TalonDatabases.menu(dbKey));
      const toggleHide = () => {
        const list = new Set(Array.isArray(cfg.hiddenDbs) ? cfg.hiddenDbs : []);
        if (list.has(dbKey)) list.delete(dbKey);
        else list.add(dbKey);
        cfg.hiddenDbs = [...list];
        writeJSON(STORAGE_CFG, cfg);
        toast(list.has(dbKey) ? `Hidden "${title}" (view under More, Hidden)` : `Unhid "${title}"`);
        loadDatabasesWindow();
      };
      const isDefaultRef = getEffectiveDefaultRefDbKey(mwFiles, refCount > 0) === dbKey;
      const items = [
        { label: `📂 Open ${title}`, action: onOpen },
        { label: `👤 Browse Players & Prepare Against`, action: () => { onOpen(); switchDbmSubTab('players'); } },
        { label: isDefaultRef ? '⭐ Default Reference DB (Active)' : '⭐ Set as Default Reference DB', action: () => {
          cfg.defaultRefDb = dbKey;
          writeJSON(STORAGE_CFG, cfg);
          if (typeof syncPrepDbOptions === 'function') syncPrepDbOptions();
          toast(`Set "${title}" as Default Reference DB`);
          loadDatabasesWindow();
        } },
        { label: isPinned ? '✕ Unpin from Library' : '📌 Pin to Library', action: () => togglePinDb(dbKey, title) },
        { label: `🌲 Opening Reference Tree (New Board)`, action: () => openTempRefTreeBoard(dbKey, title) },
        { label: `🔍 Search in ${title} (Ctrl+F)`, action: () => {
          dbmSelectedDbs.clear();
          dbmSelectedDbs.add(dbKey);
          openFilterDialog();
        } },
      ];
      if (!isBaza) {
        items.push(
          'sep',
          { label: '📋 Copy Database (PGN)', action: () => copyOrExportMyWorkDb(dbKey, 'copy') },
          { label: '⬇ Export .pgn File', action: () => copyOrExportMyWorkDb(dbKey, 'export') },
        );
      }
      items.push(
        'sep',
        { label: '⚙ Properties (Rename & Icon)…', action: () => openDbPropertiesDialog(dbKey, title, `${path} · ${gamesStr} games · ${sizeStr}`) },
        { label: isHidden ? '👁 Unhide Database' : '👁 Hide Database', action: toggleHide },
      );
      if (isBaza && refDbIsStarter) items.push({ label: '🗑 Delete Sample Database…', danger: true, action: deleteStarterDb });
      if (!isBaza) {
        items.push({
          label: '🗑 Move to Recently Deleted (14d)',
          danger: true,
          action: async () => {
            try {
              await bridgeFetch('/api/mywork/trash', { method: 'POST', body: JSON.stringify({ path: dbKey }) });
              closeDbmTab(`mw:${dbKey}`);
              invalidateMyWorkCache(dbKey);
              toast(`Moved "${title}" to Recently Deleted (kept 14 days)`);
              await loadDatabasesWindow();
              loadMyWorkTree();
              renderBoardsBar();
            } catch (err) { toast(`Delete failed: ${err.message}`); }
          },
        });
      }
      showContextMenu(e, items);
    };
    tr._onOpen = onOpen;
    tr.ondblclick = onOpen;
    listEl.append(tr);
    return tr;
  };


  let autoLoaded = false;
  if ($('tabRefDb')) {
    $('tabRefDb').textContent = hasRefIndex ? `Ref DB (${formatGameCountShort(refCount)})` : 'Ref DB';
  }
  const showBaza = hasRefIndex && (
    (dbmActiveSource === 'baza' && !hiddenSet.has('baza'))
    || dbmActiveSource === 'ref'
    || (dbmActiveSource === 'hidden' && hiddenSet.has('baza'))
  );
  if (showBaza) {
    const bazaRow = addDbRow(
      'baza',
      refTitle,
      refCount.toLocaleString(),
      'Index',
      '—',
      '—',
      'ZOBRIST',
      'data/db',
      () => { dbmCurrentMyWorkPath = null; },
      () => openOrFocusDbmTab('baza', null, refTitle)
    );
    bazaRow.classList.add('active-row');
    autoLoaded = true;
  }

  const others = TalonDatabases.all().filter(db => dbmActiveSource === 'hidden' ? hiddenSet.has(db.key)
    : !hiddenSet.has(db.key) && (dbmActiveSource === 'baza' || (dbmActiveSource === 'ref' && db.id)));
  for (const db of others) {
    addDbRow(db.key, db.title, db.games.toLocaleString(), '—', '—', '—', 'TALON', db.path,
      () => { dbmCurrentMyWorkPath = null; }, () => TalonDatabases.open(db.key));
  }

  const baseMw = mwFiles.filter(f => {
    if (dbmActiveSource === 'hidden') return hiddenSet.has(f.path);
    if (hiddenSet.has(f.path)) return false;
    if (dbmActiveSource === 'ref') return false;
    if (dbmActiveSource.startsWith('folder:')) {
      return f.path.startsWith(dbmActiveSource.slice(7) + '/');
    }
    return true;
  });

  const canFocusFilter = cfg.homeLayout !== 'B' && dbmActiveSource === 'baza' && Boolean(cfg.hideSmallDbs);
  const smallHiddenCount = baseMw.filter(f => !pinnedSet.has(f.path) && (f.games || 0) < 5).length;
  const filteredMw = (canFocusFilter && smallHiddenCount > 0 && smallHiddenCount < baseMw.length)
    ? baseMw.filter(f => pinnedSet.has(f.path) || (f.games || 0) >= 5)
    : baseMw;

  filteredMw.sort((a, b) => {
    let cmp = 0;
    if (dbmSortKey === 'name') cmp = a.name.toLowerCase().localeCompare(b.name.toLowerCase());
    else if (dbmSortKey === 'games') cmp = (a.games || 0) - (b.games || 0);
    else if (dbmSortKey === 'size') cmp = (a.size_bytes || 0) - (b.size_bytes || 0);
    else if (dbmSortKey === 'created') cmp = (a.created_ms || 0) - (b.created_ms || 0);
    else cmp = (a.modified_ms || 0) - (b.modified_ms || 0);
    return cmp * dbmSortDir;
  });

  for (const f of filteredMw) {
    const row = addDbRow(
      f.path,
      f.name.replace(/\.pgn$/i, ''),
      (f.games || 1).toLocaleString(),
      formatBytesShort(f.size_bytes),
      f.modified_ms || 0,
      formatShortDate(f.created_ms),
      'PGN',
      `MyWork/${f.path}`,
      () => { dbmCurrentMyWorkPath = f.path; },
      () => openOrFocusDbmTab('mywork', f.path, f.name.replace(/\.pgn$/i, ''))
    );
    if (!autoLoaded) {
      row.classList.add('active-row');
      autoLoaded = true;
    }
  }
  if (!showBaza && !others.length && !filteredMw.length) {
    const emptyMsg = dbmActiveSource === 'ref'
      ? 'No local reference database attached yet. Index a ChessBase (.cbh/.2cbh) or PGN database with chess-cloud-cli to enable instant reference lookups.'
      : dbmActiveSource === 'hidden'
        ? 'No hidden databases.'
        : 'No databases yet. Click "+ New DB" to create a PGN workspace, or "Sync" to get your online games.';
    listEl.innerHTML = `<tr><td colspan="8" style="color:var(--muted);padding:16px">${escHtml(emptyMsg)}</td></tr>`;
  }
  syncSelectAllCb();

  // Render Smart Home Dashboard (Layouts A, B)
  if (typeof renderHomeDashboard === 'function') {
    const dashDbs = [];
    if (showBaza) {
      dashDbs.push({
        key: 'baza',
        title: refTitle,
        games: refCount,
        gamesStr: refCount.toLocaleString(),
        sizeStr: 'Index',
        modStr: 'Reference',
        fmt: 'ZOBRIST',
        isRef: true,
        isPinned: pinnedSet.has('baza'),
        isHidden: hiddenSet.has('baza'),
        onOpen: () => openOrFocusDbmTab('baza', null, refTitle),
      });
    }
    for (const db of others) {
      dashDbs.push({
        key: db.key,
        title: db.title,
        games: db.games,
        gamesStr: db.games.toLocaleString(),
        sizeStr: '—',
        fmt: 'TALON',
        isOther: true,
        note: db.id && !db.twic ? 'former reference' : 'from Sync',
        isPinned: pinnedSet.has(db.key),
        isHidden: hiddenSet.has(db.key),
        onOpen: () => TalonDatabases.open(db.key),
      });
    }
    for (const f of filteredMw) {
      const t = f.name.replace(/\.pgn$/i, '');
      dashDbs.push({
        key: f.path,
        title: t,
        games: f.games ?? 0,
        gamesStr: (f.games ?? 0).toLocaleString(),
        sizeStr: formatBytesShort(f.size_bytes),
        modStr: formatShortDate(f.modified_ms),
        modMs: f.modified_ms,
        fmt: 'PGN',
        isRef: false,
        isPinned: pinnedSet.has(f.path),
        isHidden: hiddenSet.has(f.path),
        onOpen: () => openOrFocusDbmTab('mywork', f.path, t),
      });
    }
    renderHomeDashboard({
      dbs: dashDbs,
      allMwFiles: mwFiles,
      hasRefIndex,
      refCount,
      refTitle,
      recentGames,
      recentDbs,
      pinnedList,
      mwByPath,
      openDbByKey,
      labelForDbKey,
    });
    // A library without a reference index legitimately has no DB status.
    return Boolean(tree);
  }
}

async function loadBazaPreview() {
  if (dbmOtherKey) return TalonDatabases.preview(dbmOtherKey);
  const seq = ++dbmPreviewSeq;
  dbmCurrentMyWorkPath = null;
  const player = $('dbmSearchPlayer')?.value.trim() || '';
  const ev = $('dbmSearchEvent')?.value.trim() || activeDbFilter.event || '';
  const minElo = activeDbFilter.minElo || 0;
  const refName = getRefDbShortLabel();
  $('dbmPreviewTitle').textContent = `${refName} (loading…)`;
  if ($('dbmPreviewGames')) {
    $('dbmPreviewGames').innerHTML = `<tr><td colspan="11" style="color:var(--muted);padding:12px">Loading ${escHtml(refName)}…</td></tr>`;
  }
  try {
    const q = new URLSearchParams({
      limit: '80',
      min_elo: String(minElo),
      exclude: 'fics,online',
      sort: activeDbFilter.sort || 'relevance',
    });
    if (player) q.set('player', player);
    if (activeDbFilter.ignoreColors) q.set('ignore_colors', 'true');
    if (activeDbFilter.white) q.set('white', activeDbFilter.white);
    if (activeDbFilter.black) q.set('black', activeDbFilter.black);
    if (ev) q.set('event', ev);
    if (activeDbFilter.eco) q.set('eco', activeDbFilter.eco);
    if (activeDbFilter.result && activeDbFilter.result !== 'any') q.set('result', activeDbFilter.result);
    if (activeDbFilter.minYear) q.set('min_year', String(activeDbFilter.minYear));
    if (activeDbFilter.maxYear) q.set('max_year', String(activeDbFilter.maxYear));

    const data = await bridgeFetch(`/api/db/browse?${q.toString()}`);
    if (seq !== dbmPreviewSeq) return;
    const matchedStr = typeof data.matched_games === 'number'
      ? `${data.matched_games.toLocaleString()} / ${(data.total_games || 0).toLocaleString()} games`
      : `${(data.total_games || 0).toLocaleString()} games`;
    const sampStr = data.sampled ? ' · sampled' : '';
    $('dbmPreviewTitle').textContent = `${refName} · ${matchedStr}${sampStr}`;
    renderPreviewGamesRows(data.games || [], null);
  } catch (err) {
    if (seq !== dbmPreviewSeq) return;
    $('dbmPreviewTitle').textContent = `Database Preview error: ${err.message}`;
  }
}

function applyDbmQuickFilter() {
  if (dbmCurrentMyWorkPath) filterAndRenderMyWorkGames();
  else loadBazaPreview();
}
// The list follows the two boxes as you type. The pause keeps large databases responsive.
let dbmQuickFilterTimer = null;
for (const id of ['dbmSearchPlayer', 'dbmSearchEvent']) {
  $(id).oninput = () => {
    clearTimeout(dbmQuickFilterTimer);
    dbmQuickFilterTimer = setTimeout(applyDbmQuickFilter, dbmCurrentMyWorkPath ? 120 : 350);
  };
  $(id).onkeydown = e => {
    if (e.key !== 'Enter') return;
    clearTimeout(dbmQuickFilterTimer);
    applyDbmQuickFilter();
  };
}

// Resizable Left Vertical Sidebar (#boardsBarResizer)
(function wireSidebarResizer() {
  const handle = $('boardsBarResizer');
  if (!handle) return;
  if (typeof cfg.sidebarW === 'number' && cfg.sidebarW >= 120 && cfg.sidebarW <= 420) {
    document.documentElement.style.setProperty('--sidebar-w', `${cfg.sidebarW}px`);
  }
  handle.ondblclick = () => {
    delete cfg.sidebarW;
    document.documentElement.style.removeProperty('--sidebar-w');
    writeJSON(STORAGE_CFG, cfg);
    requestAnimationFrame(fitBoardToPane);
  };
  handle.onpointerdown = e => {
    e.preventDefault();
    handle.setPointerCapture(e.pointerId);
    handle.classList.add('dragging');
    const onMove = ev => {
      const w = Math.max(120, Math.min(420, Math.round(ev.clientX)));
      document.documentElement.style.setProperty('--sidebar-w', `${w}px`);
      cfg.sidebarW = w;
      fitBoardToPane();
    };
    const onUp = () => {
      handle.classList.remove('dragging');
      writeJSON(STORAGE_CFG, cfg);
      handle.removeEventListener('pointermove', onMove);
      handle.removeEventListener('pointerup', onUp);
      handle.removeEventListener('pointercancel', onUp);
    };
    handle.addEventListener('pointermove', onMove);
    handle.addEventListener('pointerup', onUp);
    handle.addEventListener('pointercancel', onUp);
  };
})();

// Load Previous / Next Game in the active MyWork database (wraps around cleanly!)
let adjacentNavSeq = 0;
async function loadAdjacentDbGame(delta) {
  const myNavSeq = ++adjacentNavSeq;
  const originBoardId = activeBoardId;
  const originPath = activeMyWorkPath;
  const originIdx = activeMyWorkGameIndex;
  if (!originBoardId || !originPath || typeof originIdx !== 'number') return;
  const curBoard = boards.find(b => b.id === originBoardId);
  if (!curBoard) return;
  if (curBoard.dirty) {
    if (cfg.autoSaveLinked) {
      const saveRes = await saveBoardToMyWork(originBoardId, { isAutoSave: true });
      if (!saveRes || !saveRes.ok) {
        toast('Could not save current game — cancelled switching games to protect your changes.');
        return;
      }
      const afterSaveBoard = boards.find(b => b.id === originBoardId);
      if (myNavSeq !== adjacentNavSeq || activeBoardId !== originBoardId || !afterSaveBoard || afterSaveBoard.dirty) {
        return;
      }
    } else if (!window.confirm('You have unsaved changes on this game. Discard and load the next/previous game?')) {
      return;
    }
  }
  const expectedRev = (boards.find(b => b.id === originBoardId)?.editRev) || 0;
  const guardStillValid = () => {
    if (myNavSeq !== adjacentNavSeq || activeBoardId !== originBoardId) return false;
    const b = boards.find(x => x.id === originBoardId);
    if (!b) return false;
    if (b.activeMyWorkPath !== originPath || b.activeMyWorkGameIndex !== originIdx) return false;
    if ((b.editRev || 0) !== expectedRev) {
      toast('Kept your new edits on this board (cancelled game switch).');
      return false;
    }
    return true;
  };
  try {
    const games = await fetchMyWorkGamesForPath(originPath);
    if (!games.length || !guardStillValid()) return;
    const total = games.length;
    const nextIdx = ((originIdx + delta) % total + total) % total;
    const g = games[nextIdx];
    const pgn = await fetchSingleMyWorkGamePgn(originPath, nextIdx);
    if (!guardStillValid()) return;
    const fp = pgnSingleFingerprintCache.get(`${originPath}#${nextIdx}`) || null;
    const label = `${shortSurname(g?.white || '?')} – ${shortSurname(g?.black || '?')}`;
    importPgnText(pgn, '');
    setActiveMyWorkFile(originPath, nextIdx, fp);
    const targetBoard = boards.find(b => b.id === originBoardId);
    if (targetBoard) {
      targetBoard.title = label;
      targetBoard.dirty = false;
      targetBoard.editRev = 0;
      clearBoardAutoSaveTimer(originBoardId);
    }
    persistBoards();
    renderBoardsBar();
    toast(`Game #${nextIdx + 1} / ${total} · ${label}`);
  } catch (err) {
    toast(`Could not load game: ${err.message}`);
  }
}
if ($('prevDbGameBtn')) $('prevDbGameBtn').onclick = () => loadAdjacentDbGame(-1);
if ($('nextDbGameBtn')) $('nextDbGameBtn').onclick = () => loadAdjacentDbGame(1);

// General Settings modal (Low-RAM GPU toggle, Home Layout, Default Ref DB, Auto-Save, ECO, Sidebar Tabs)
let desktopSettingsCache = { disable_gpu: false, stockfish_hash_mb: 128 };
cfg.autoUnloadEngine = true; // Always auto-unload idle engines by default
if ($('generalSettingsBtn')) {
  // Open at once. The fields that need the bridge stay disabled until their values arrive,
  // and Save leaves out any that never did.
  $('generalSettingsBtn').onclick = async () => {
    for (const id of ['gsDisableGpu', 'gsSfHash', 'gsCloudSilence', 'gsDefaultRefDb']) $(id).disabled = true;
    if ($('gsHomeLayout')) $('gsHomeLayout').value = cfg.homeLayout || 'A';
    $('gsUiTheme').replaceChildren(...UI_PALETTE_CATALOG.map(u => new Option(u.name, u.palette)));
    $('gsUiTheme').value = currentUiPalette().palette;
    if ($('gsRouteSingleGame')) $('gsRouteSingleGame').checked = cfg.routeSingleGamePgns !== false;
    if ($('gsAutoSave')) $('gsAutoSave').checked = Boolean(cfg.autoSaveLinked);
    if ($('gsShowEco')) $('gsShowEco').checked = cfg.showOpeningName !== false;
    if ($('gsVerticalTabs')) $('gsVerticalTabs').checked = Boolean(cfg.verticalTabs);
    if ($('gsStatus')) $('gsStatus').textContent = '';
    $('generalSettingsDialog').showModal();
    await Promise.all([
      bridgeFetch('/api/desktop-settings').then(settings => {
        desktopSettingsCache = settings;
        $('gsDisableGpu').checked = Boolean(settings.disable_gpu);
        $('gsSfHash').value = String(settings.stockfish_hash_mb || 128);
        $('gsCloudSilence').value = String(settings.cloud_silence_minutes || 3);
        $('gsDisableGpu').disabled = $('gsSfHash').disabled = $('gsCloudSilence').disabled = false;
      }).catch(() => { $('gsStatus').textContent = 'Performance and cloud settings could not be loaded.'; }),
      populateDefaultRefDbSelect($('gsDefaultRefDb'), cfg.defaultRefDb || '').then(() => {
        $('gsDefaultRefDb').disabled = false;
      }),
    ]);
  };
  // Show a picked theme behind the open box. Closing without saving returns to the saved one.
  $('gsUiTheme').onchange = () => {
    const theme = UI_PALETTE_CATALOG.find(u => u.palette === $('gsUiTheme').value);
    if (theme) showUiPalette(theme);
  };
  $('generalSettingsDialog').addEventListener('close', () => showUiPalette(currentUiPalette()));
}
if ($('generalSettingsForm')) {
  $('generalSettingsForm').onsubmit = async e => {
    e.preventDefault();
    const prevGpu = Boolean(desktopSettingsCache.disable_gpu);
    const nextDesktop = $('gsDisableGpu').disabled ? null : {
      disable_gpu: Boolean($('gsDisableGpu')?.checked),
      stockfish_hash_mb: Number($('gsSfHash')?.value) || 128,
      cloud_silence_minutes: Number($('gsCloudSilence').value) || 3,
    };
    cfg.autoUnloadEngine = true;
    cfg.homeLayout = $('gsHomeLayout')?.value || 'A';
    const theme = UI_PALETTE_CATALOG.find(u => u.palette === $('gsUiTheme').value);
    if (theme) setUiPalette(theme);
    cfg.routeSingleGamePgns = $('gsRouteSingleGame') ? Boolean($('gsRouteSingleGame').checked) : true;
    if (!$('gsDefaultRefDb').disabled) cfg.defaultRefDb = $('gsDefaultRefDb').value;
    cfg.autoSaveLinked = Boolean($('gsAutoSave')?.checked);
    cfg.showOpeningName = Boolean($('gsShowEco')?.checked);
    cfg.verticalTabs = Boolean($('gsVerticalTabs')?.checked);
    writeJSON(STORAGE_CFG, cfg);
    applyHomeLayout(cfg.homeLayout);
    if (typeof syncPrepDbOptions === 'function') syncPrepDbOptions();
    if (typeof applyTabsOrientation === 'function') applyTabsOrientation();
    if ($('openingBadge')) $('openingBadge').hidden = (cfg.showOpeningName === false) || !$('openingBadge').textContent;
    $('generalSettingsDialog').close();
    if (!$('databasesView')?.hidden) loadDatabasesWindow();
    if (nextDesktop) {
      try {
        desktopSettingsCache = await bridgeFetch('/api/desktop-settings', {
          method: 'POST',
          body: JSON.stringify(nextDesktop),
        });
        TalonRentals.setSilence(nextDesktop.cloud_silence_minutes);
      } catch {
        toast('Could not save the performance and cloud settings. The other settings were saved.');
        return;
      }
    }
    if (nextDesktop && prevGpu !== nextDesktop.disable_gpu) {
      toast(`Saved! Restart Talon to apply Low-RAM GPU ${nextDesktop.disable_gpu ? 'ON' : 'OFF'}.`);
    } else {
      toast('Settings saved');
    }
  };
}

// --- Edit Game Info Modal (Database row or Active Board, in-place without layout shift) ---
let editGameInfoCtx = null;

function rewritePgnHeaders(pgnText, h) {
  const clean = (v, fb = '?') => String(v ?? '').replace(/[\r\n"]/g, ' ').trim() || fb;
  const lines = String(pgnText || '').replace(/\r\n/g, '\n').split('\n');
  let bodyIdx = 0;
  const extraTags = [];
  const managed = new Set(['event', 'site', 'date', 'round', 'white', 'black', 'result', 'whiteelo', 'blackelo', 'eco', 'annotator']);
  while (bodyIdx < lines.length) {
    const t = lines[bodyIdx].trim();
    if (t.startsWith('[') && t.endsWith(']')) {
      const m = t.match(/^\[([A-Za-z0-9_]+)\s+"(.*)"\]$/);
      if (m && !managed.has(m[1].toLowerCase())) {
        extraTags.push(lines[bodyIdx]);
      }
      bodyIdx++;
    } else if (t === '') {
      bodyIdx++;
      break;
    } else {
      break;
    }
  }
  const movetext = lines.slice(bodyIdx).join('\n').trim();
  const res = clean(h.result, '*');
  const out = [
    `[Event "${clean(h.event, '?')}"]`,
    `[Site "${clean(h.site, '?')}"]`,
    `[Date "${clean(h.date, '????.??.??')}"]`,
    `[Round "${clean(h.round, '?')}"]`,
    `[White "${clean(h.white, '?')}"]`,
    `[Black "${clean(h.black, '?')}"]`,
    `[Result "${res}"]`,
  ];
  if (h.whiteElo && String(h.whiteElo).trim()) out.push(`[WhiteElo "${clean(h.whiteElo, '')}"]`);
  if (h.blackElo && String(h.blackElo).trim()) out.push(`[BlackElo "${clean(h.blackElo, '')}"]`);
  if (h.eco && String(h.eco).trim()) out.push(`[ECO "${clean(h.eco, '')}"]`);
  if (h.annotator && String(h.annotator).trim()) out.push(`[Annotator "${clean(h.annotator, '')}"]`);
  for (const tag of extraTags) out.push(tag);
  return `${out.join('\n')}\n\n${movetext || res}\n`;
}

function openEditGameInfoDialog(opts) {
  const dlg = $('editGameInfoDialog');
  if (!dlg) return;
  editGameInfoCtx = opts;
  if (opts.mode === 'db' && opts.game) {
    const g = opts.game;
    $('egiTitle').textContent = `Edit Game #${(g.index ?? 0) + 1} Info`;
    $('egiSubtitle').textContent = `MyWork/${opts.mwPath} (replaces in-place)`;
    TalonGameInfo.fill({ ...g, whiteElo: g.white_elo || '', blackElo: g.black_elo || '' });
  } else {
    const h = activeGameHeaders || {};
    $('egiTitle').textContent = 'Edit Game Info';
    $('egiSubtitle').textContent = activeMyWorkPath
      ? `MyWork/${activeMyWorkPath}${activeMyWorkGameIndex != null ? ` · Game #${activeMyWorkGameIndex + 1} (saves in-place)` : ''}`
      : 'Current Board';
    TalonGameInfo.fill(h);
  }
  dlg.showModal();
  $('egiWhiteLast').focus();
}

if ($('dbmEditGameBtn')) {
  $('dbmEditGameBtn').onclick = () => {
    if (dbmSelectedGame?.myworkPath && dbmSelectedGame?.game) {
      openEditGameInfoDialog({
        mode: 'db',
        mwPath: dbmSelectedGame.myworkPath,
        game: dbmSelectedGame.game,
        loadPgn: dbmSelectedGame.loadPgn || (() => Promise.resolve(dbmSelectedGame.pgn)),
      });
    } else {
      toast('Select a game in a MyWork database first');
    }
  };
}

if ($('editGameInfoForm')) {
  $('editGameInfoForm').onsubmit = async e => {
    e.preventDefault();
    const ctx = editGameInfoCtx;
    if (!ctx) return;
    const h = TalonGameInfo.read();
    try {
      if (ctx.mode === 'db' && ctx.mwPath && typeof ctx.game?.index === 'number') {
        const rawPgn = await ctx.loadPgn();
        const fp = pgnSingleFingerprintCache.get(`${ctx.mwPath}#${ctx.game.index}`) || null;
        const updatedPgn = rewritePgnHeaders(rawPgn, h);
        await bridgeFetch('/api/mywork/replace-game', {
          method: 'POST',
          body: JSON.stringify({
            path: ctx.mwPath,
            index: ctx.game.index,
            pgn: updatedPgn,
            expected_fingerprint: fp,
          }),
        });
        invalidateMyWorkCache(ctx.mwPath);
        $('editGameInfoDialog').close();
        toast(`✓ Updated Game #${ctx.game.index + 1} info in ${ctx.mwPath}`);
        await loadMyWorkDatabasePreview(ctx.mwPath, $('databasesView')?.classList.contains('db-opened'), true);
      } else {
        const originBoardId = activeBoardId;
        const originPath = activeMyWorkPath;
        const originIdx = activeMyWorkGameIndex;
        const originBoard = boards.find(b => b.id === originBoardId);
        const originFp = originBoard?.activeMyWorkFingerprint || activeMyWorkFingerprint || null;
        activeGameHeaders = { ...activeGameHeaders, ...h };
        if (originBoard && !originBoard.customTitle) {
          originBoard.title = autoBoardTitle(activeGameHeaders, originPath, originBoard.title);
        }
        markBoardDirty(true, originBoardId);
        const originRev = originBoard?.editRev || 0;
        renderGameHeaderBanner();
        renderBoardsBar();
        if (originPath && typeof originIdx === 'number') {
          const pgn = buildRichPgnDocument(activeGameHeaders);
          const res = await bridgeFetch('/api/mywork/replace-game', {
            method: 'POST',
            body: JSON.stringify({
              path: originPath,
              index: originIdx,
              pgn,
              expected_fingerprint: originFp,
            }),
          });
          invalidateMyWorkCache(originPath);
          const bAfter = boards.find(b => b.id === originBoardId);
          const newFp = res?.fingerprint || null;
          if (bAfter) {
            bAfter.activeMyWorkFingerprint = newFp;
            if ((bAfter.editRev || 0) === originRev) {
              markBoardDirty(false, originBoardId);
            }
          }
          if (activeBoardId === originBoardId) {
            setActiveMyWorkFile(originPath, originIdx, newFp);
          }
          toast(`✓ Saved game info to MyWork/${originPath}`);
        } else {
          toast('Updated game info (Ctrl+S to save)');
        }
        persistBoards();
        $('editGameInfoDialog').close();
      }
    } catch (err) {
      toast(`Save game info failed: ${err.message}`);
    }
  };
}

$('dbmNewFolderBtn').onclick = () => $('mwNewFolderBtn').click();
if ($('dbmNewBoardBtn')) {
  $('dbmNewBoardBtn').onclick = () => {
    const targetDb = dbmCurrentMyWorkPath || null;
    const baseName = targetDb ? targetDb.split('/').pop().replace(/\.pgn$/i, '') : null;
    const label = baseName ? 'New Game' : 'New Board';
    const b = createNewBoardTab(label, true);
    if (targetDb) {
      setActiveMyWorkFile(targetDb, null);
      b.activeMyWorkPath = targetDb;
      b.activeMyWorkGameIndex = null;
      boardCollapsedGroups.delete(targetDb);
      persistBoards();
      renderBoardsBar();
      toast(`New board grouped under ${baseName} — press Ctrl+S anytime to save straight in`);
    } else {
      toast('Opened new board');
    }
    switchMainView('board');
  };
}
$('dbmLoadSelectedBtn').onclick = () => {
  if (!dbmSelectedGame?.pgn) return;
  openGameInTab(dbmSelectedGame.pgn, dbmSelectedGame.myworkPath || null, dbmSelectedGame.label, null, dbmSelectedGame.gameIndex ?? null);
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

function populateFilterScopes(wanted = '') {
  const opened = !$('databasesView').hidden && $('databasesView').classList.contains('db-opened');
  const hasRef = Boolean(cachedDbCatalog?.hasRefIndex);
  const opts = [new Option('My Work (' + dbmAllMyWorkPaths.length + ' PGNs)', 'all-mywork'), new Option('Lichess Broadcasts', 'latest')];
  if (hasRef) {
    opts.push(new Option('Reference · ' + getRefDbLabel(), 'baza'));
    opts.push(new Option('All databases including reference', 'all'));
  }
  opts.push(...TalonDatabases.scopes());
  if (dbmSelectedDbs.size) opts.push(new Option('Selected databases (' + dbmSelectedDbs.size + ')', 'selected'));
  for (const path of dbmAllMyWorkPaths) opts.push(new Option(path, 'path:' + path));
  const selected = wanted ? wanted : opened ? (dbmCurrentMyWorkPath ? 'path:' + dbmCurrentMyWorkPath : dbmOtherKey ? TalonDatabases.scopeOf(dbmOtherKey) : 'baza')
    : dbmSelectedDbs.size ? 'selected' : 'all-mywork';
  const select = $('fScopeSelect');
  select.replaceChildren(...opts);
  select.value = opts.some(o => o.value === selected) ? selected : 'all-mywork';
  $('fScopeOptions').replaceChildren(...opts.map(o => new Option(o.text, o.text)));
  $('fScopeInput').value = select.selectedOptions[0].text;
}

$('fScopeInput').onfocus = e => e.target.select();
$('fScopeInput').oninput = e => e.target.setCustomValidity('');

function matchesGameDataFilter(g, f) {
  const white = String(g.white || '').toLowerCase();
  const black = String(g.black || '').toLowerCase();
  const first = f.white.toLowerCase();
  const second = f.black.toLowerCase();
  const direct = white.includes(first) && black.includes(second);
  if (!direct && !(f.ignoreColors && black.includes(first) && white.includes(second))) return false;
  if (f.event && !String(g.event || '').toLowerCase().includes(f.event.toLowerCase())) return false;
  if (f.eco && !String(g.eco || '').toUpperCase().startsWith(f.eco.toUpperCase())) return false;
  if (f.result && f.result !== 'any' && String(g.result || '') !== f.result) return false;
  if (f.minElo > 0) {
    const wE = Number(g.white_elo) || 0;
    const bE = Number(g.black_elo) || 0;
    if (Math.max(wE, bE) < f.minElo) return false;
  }
  const yr = parseInt(String(g.year || (g.date || '').slice(0, 4)), 10) || 0;
  if (f.minYear > 0 && (!yr || yr < f.minYear)) return false;
  if (f.maxYear > 0 && (!yr || yr > f.maxYear)) return false;
  return true;
}

async function fetchMyWorkGamesForPath(relPath, signal) {
  if (myWorkGamesCache.has(relPath)) return myWorkGamesCache.get(relPath);
  const data = await bridgeFetch(`/api/mywork/games?path=${encodeURIComponent(relPath)}`, { signal });
  const games = data.games || [];
  putMyWorkGamesCache(relPath, games);
  return games;
}

async function openFilterDialog(player = '', scope = '') {
  if (typeof player !== 'string') player = '';
  if ($('filterDialog').open) return;
  $('filterError').textContent = '';
  $('fScopeInput').setCustomValidity('');
  if ($('databasesView').hidden || (!cachedDbCatalog.fetchedAt && !dbmAllMyWorkPaths.length)) {
    const catalog = await fetchDbCatalog();
    if ($('filterDialog').open) return;
    dbmAllMyWorkPaths = catalog.mwFiles.map(file => file.path);
  }
  populateFilterScopes(scope);
  $('fWhite').value = player || activeDbFilter.white || '';
  $('fIgnoreColors').checked = !!player || !!activeDbFilter.ignoreColors;
  $('fBlack').value = player ? '' : activeDbFilter.black || '';
  $('fEvent').value = player ? '' : activeDbFilter.event || '';
  $('fEco').value = player ? '' : activeDbFilter.eco || '';
  $('fMinElo').value = 0;
  $('fMinYear').value = player ? '' : activeDbFilter.minYear || '';
  $('fMaxYear').value = player ? '' : activeDbFilter.maxYear || '';
  $('fResult').value = player ? 'any' : activeDbFilter.result || 'any';
  $('fSort').value = activeDbFilter.sort || 'relevance';
  renderSetupPalette();
  loadSetupFromFen(chess.fen());
  document.querySelector('[data-ftab="fields"]').click();
  $('fMore').open = Boolean($('fEvent').value || $('fEco').value || $('fMinYear').value || $('fMaxYear').value || $('fResult').value !== 'any');
  $('filterDialog').showModal();
  TalonLive.opened();
  $('fWhite').focus();
  $('fWhite').select();
}

$('dbmFilterModalBtn').onclick = openFilterDialog;
if ($('dbmAllFilterBtn')) $('dbmAllFilterBtn').onclick = openFilterDialog;
for (const btn of document.querySelectorAll('[data-ftab]')) {
  btn.onclick = () => {
    const t = btn.dataset.ftab;
    for (const b of document.querySelectorAll('[data-ftab]')) b.classList.toggle('active', b === btn);
    $('fTabFields').hidden = t !== 'fields';
    $('fTabPosition').hidden = t !== 'position';
    if (t === 'position') {
      loadSetupFromFen(chess.fen());
      $('fFenInput')?.focus();
    }
  };
}
$('fFenInput').oninput = () => loadSetupFromFen($('fFenInput').value, true);
$('fTurn').onchange = () => { $('fFenInput').value = fenFromSetup(); };
for (const cid of ['fCastleK', 'fCastleQ', 'fCastleBk', 'fCastleBq']) {
  if ($(cid)) $(cid).onchange = () => { $('fFenInput').value = fenFromSetup(); };
}
$('fUseCurrentBtn').onclick = () => loadSetupFromFen(chess.fen());
if ($('fPasteFenBtn')) {
  $('fPasteFenBtn').onclick = async () => {
    try {
      const txt = (await navigator.clipboard.readText()).trim();
      if (!txt) { toast('Clipboard is empty'); return; }
      loadSetupFromFen(txt);
      toast('Pasted FEN onto setup board');
    } catch {
      $('fFenInput')?.focus();
      toast('Press Ctrl+V inside the FEN box');
    }
  };
}
$('fStartPosBtn').onclick = () => loadSetupFromFen(Chess.START_FEN);
$('fClearBoardBtn').onclick = () => {
  setupPieces = {};
  inferCastlingFromPieces();
  $('fFenInput').value = fenFromSetup();
  renderSetupBoard();
};
$('fResetBtn').onclick = () => {
  $('filterForm').reset();
  $('fMore').open = false;
  $('fMinElo').value = 0;
  $('filterError').textContent = '';
  populateFilterScopes();
  $('fScopeInput').setCustomValidity('');
  $('fWhite').focus();
};

$('filterForm').onsubmit = async e => {
  e.preventDefault();
  $('filterError').textContent = '';
  const isPos = !$('fTabPosition').hidden;
  const input = $('fScopeInput');
  const term = input.value.trim().toLowerCase();
  const options = [...$('fScopeSelect').options];
  const found = options.find(o => o.text.toLowerCase() === term);
  const matches = options.filter(o => o.text.toLowerCase().includes(term));
  const choice = found || (matches.length === 1 && matches[0]);
  if (!choice) {
    input.setCustomValidity('Choose a database or a search scope from the list.');
    input.reportValidity();
    return;
  }
  const scope = choice.value;
  const singlePath = scope.startsWith('path:') ? scope.slice(5) : null;
  const dialog = $('filterDialog');
  const submit = dialog.querySelector('[type="submit"]');
  if (submit.disabled) return;
  submit.disabled = true;
  const request = new AbortController();
  dialog.onclose = () => request.abort();
  const status = $('filterError');
  try {
    const selectedKeys = new Set(dbmSelectedDbs);
    const inScope = key => scope === key || (scope === 'selected' && selectedKeys.has(key));
    // The reference is 0, and each former one has its own number.
    const refs = TalonDatabases.all().filter(db => db.id && inScope(db.key)).map(db => db.id);
    if (scope === 'all' || inScope('baza')) refs.unshift(0);
    const wantBaza = refs.length > 0;
    const liveScope = inScope('broadcasts') ? 'latest' : scope;
    const mwPaths = singlePath ? [singlePath] : scope === 'baza' || scope === 'latest' || TalonDatabases.has(scope) ? [] : scope === 'selected'
      ? [...selectedKeys].filter(k => k !== 'baza' && !TalonDatabases.has(k))
      : dbmAllMyWorkPaths.slice();
    if (!mwPaths.length && !wantBaza && liveScope !== 'latest' && scope !== 'all-mywork') {
      status.textContent = 'No PGNs in this scope. Choose another database or import a PGN.';
      return;
    }
    const openResultsPane = (title, rows, singleMwPath = null) => {
      if (request.signal.aborted || !dialog.open) return;
      $('filterDialog').close();
      ++dbmPreviewSeq;
      switchMainView('databases', true);
      $('dbmSearchPlayer').value = '';
      $('dbmSearchEvent').value = '';
      dbmCurrentMyWorkPath = singleMwPath;
      dbmOtherKey = null;
      dbmCurrentMyWorkGames = singleMwPath ? myWorkGamesCache.get(singleMwPath) || [] : [];
      dbmActiveTabId = '__results__';
      openDatabaseFullView();
      $('dbmPreviewTitle').textContent = title;
      renderPreviewGamesRows(rows, singleMwPath, true);
    };

    if (isPos) {
      const fen = $('fFenInput').value.trim();
      if (!fen) { $('filterError').textContent = 'Enter a FEN or set up a position.'; return; }
      try {

        const rows = await TalonLive.search(liveScope, { fen, minElo: Number($('fMinElo').value) || 0 }, request.signal);
        let totalBaza = 0;
        let bazaMs = 0;

        if (mwPaths.length) {
          const q = new URLSearchParams({ fen });
          if (singlePath) q.set('path', singlePath);
          const data = await bridgeFetch('/api/mywork/search?' + q, { signal: request.signal });
          for (const h of data.hits || []) {
            if (scope === 'selected' && !selectedKeys.has(h.path)) continue;
            rows.push({
              index: h.game_index,
              white: h.white || h.name,
              black: h.black || (h.next_move ? `→ ${h.next_move}` : ''),
              white_elo: 0,
              black_elo: 0,
              result: '*',
              moves: Math.ceil((h.ply || 0) / 2),
              eco: '',
              event: singlePath ? `#${(h.game_index || 0) + 1}` : `${h.path} (#${(h.game_index || 0) + 1})`,
              year: '',
              _myworkPath: h.path,
            });
          }
        }

        for (const db of refs) {
          const q = new URLSearchParams({
            fen,
            min_elo: String(Number($('fMinElo').value) || 0),
            exclude: 'fics',
            limit: '80',
            live: 'false',
            db,
          });
          const data = await bridgeFetch(`/api/db/lookup?${q.toString()}`, { signal: request.signal });
          totalBaza += data.matched_games || 0;
          bazaMs += data.elapsed_ms || 0;
          for (const g of (data.games || [])) rows.push(g);
        }

        if (request.signal.aborted || !dialog.open) return;
        const scopeLabel = choice.text;
        const extra = wantBaza ? ` · ${TalonDatabases.get(scope)?.title || getRefDbShortLabel()} ${totalBaza.toLocaleString()} (${bazaMs.toFixed(1)}ms)` : '';
        openResultsPane(`Position Search [${scopeLabel}]: ${rows.length.toLocaleString()} game${rows.length === 1 ? '' : 's'}${extra}`, rows, singlePath);
        toast(`Found ${rows.length.toLocaleString()} matching game${rows.length === 1 ? '' : 's'} in ${scopeLabel}`);
      } catch (err) {
        if (!request.signal.aborted) status.textContent = err.message;
      }
      return;
    }

    const filter = {
      ignoreColors: $('fIgnoreColors').checked,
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

    try {
      const rows = await TalonLive.search(liveScope, filter, request.signal);
      let referenceTotal = 0;
      let referenceShown = 0;
      let completed = 0;
      for (const p of mwPaths) {
        if (request.signal.aborted) return;
        status.textContent = 'Searching ' + (++completed) + ' of ' + mwPaths.length + '…';
        try {
          const list = await fetchMyWorkGamesForPath(p, request.signal);
          for (const g of list) {
            if (matchesGameDataFilter(g, filter)) {
              rows.push({ ...g, _myworkPath: p, event: g.event && g.event !== '?' ? `${g.event} · ${p}` : p });
            }
          }
        } catch (err) {
          throw new Error(p + ': ' + err.message);
        }
      }

      for (const db of refs) {
        if (request.signal.aborted) return;
        status.textContent = 'Searching reference database…';
        const q = new URLSearchParams({
          limit: '200',
          min_elo: String(filter.minElo || 0),
          sort: filter.sort || 'relevance',
          db,
        });
        if (filter.ignoreColors) q.set('ignore_colors', 'true');
        if (filter.white) q.set('white', filter.white);
        if (filter.black) q.set('black', filter.black);
        if (filter.event) q.set('event', filter.event);
        if (filter.eco) q.set('eco', filter.eco);
        if (filter.result && filter.result !== 'any') q.set('result', filter.result);
        if (filter.minYear) q.set('min_year', String(filter.minYear));
        if (filter.maxYear) q.set('max_year', String(filter.maxYear));
        const data = await bridgeFetch(`/api/db/browse?${q.toString()}`, { signal: request.signal });
        const shown = data.games?.length || 0;
        referenceShown += shown;
        referenceTotal += data.matched_games ?? shown;
        for (const g of (data.games || [])) rows.push(g);
      }

      if (request.signal.aborted || !dialog.open) return;
      activeDbFilter = filter;
      const scopeLabel = choice.text;
      const summary = referenceTotal > referenceShown
        ? ' · showing ' + referenceShown + ' of ' + referenceTotal.toLocaleString() + ' reference matches' : '';
      openResultsPane(`Search [${scopeLabel}]: ${rows.length.toLocaleString()} matching game${rows.length === 1 ? '' : 's'}${summary}`, rows, singlePath);
      toast(`Showing ${rows.length.toLocaleString()} matching games in ${scopeLabel}`);
    } catch (err) {
      if (!request.signal.aborted) status.textContent = err.message;
    }
  } finally {
    submit.disabled = false;
    dialog.onclose = null;
  }
};

// At half screen the two dividers beside the board work together, so that dragging either one resizes it.
// Returns what to do after each step of the drag, or null when the board is not next to this divider.
function boardFollowsSplit(cfgKey) {
  const [topLeft, , topRight] = getEffectivePaneOrder();
  const left = topLeft === 'paneBoard';
  const rowKey = left ? 'splitHL' : 'splitHR';
  if (!isHalfScreen() || isComparing() || !(left || topRight === 'paneBoard')) return null;
  if ($(rowKey).hidden || $('splitV').hidden || (cfgKey !== 'splitV' && cfgKey !== rowKey)) return null;
  const page = $('workspace').clientWidth;
  const column = $(left ? 'colLeft' : 'colRight');
  const share = () => left ? cfg.splitVHalf || 46 : 100 - (cfg.splitVHalf || 46);
  const startShare = column.clientWidth / page * 100;
  const pane = $('paneBoard');
  const rowName = HALF_SPLITS[rowKey];
  if (cfgKey === rowKey) {
    // Lower than the board can fill: widen its column. Back up again: give the width back.
    return () => {
      const needed = (cfg[rowName] / 100 * column.clientHeight + 50) / page * 100;
      const next = Math.min(widestColumn(), Math.max(startShare, needed));
      cfg.splitVHalf = Math.round((left ? next : 100 - next) * 10) / 10;
    };
  }
  // A board that fills its column keeps filling it as the column changes.
  if (pane.clientHeight < pane.clientWidth - 54) return null;
  return () => {
    const width = Math.min(widestColumn(), share()) / 100 * page;
    cfg[rowName] = Math.round(Math.max(30, Math.min(80, (width - 50) / column.clientHeight * 100)) * 10) / 10;
  };
}

function wireSplitter(el, axis, cfgKey, containerEl, minPct, maxPct, defaultPct) {
  if (!el || !containerEl) return;
  const activeKey = () => splitKey(cfgKey);
  const activeBounds = () => (activeKey() === 'splitVCompare') ? { min: 40, max: 82, def: 67 } : { min: minPct, max: maxPct, def: defaultPct };
  el.addEventListener('dblclick', () => {
    const k = activeKey();
    cfg[k] = activeBounds().def;
    if (k === 'splitHLHalf' || k === 'splitHRHalf') cfg.splitVHalf = 46; // Dragging this one may have moved it.
    writeJSON(STORAGE_CFG, cfg);
    applySplits();
  });
  el.addEventListener('pointerdown', e => {
    e.preventDefault();
    el.setPointerCapture(e.pointerId);
    el.classList.add('dragging');
    const keepBoardFull = boardFollowsSplit(cfgKey);
    const onMove = ev => {
      const r = containerEl.getBoundingClientRect();
      const raw = axis === 'x'
        ? ((ev.clientX - r.left) / r.width) * 100
        : ((ev.clientY - r.top) / r.height) * 100;
      const b = activeBounds();
      cfg[activeKey()] = Math.round(Math.max(b.min, Math.min(b.max, raw)) * 10) / 10;
      keepBoardFull?.();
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
wireSplitter($('splitDb'), 'x', 'splitDb', $('dbBody'), 20, 68, 36);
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
      if (study.promoteOne(cursor)) { markBoardDirty(true); saveLocalStudy(); renderNotation(); }
    } else if (act === 'mainline') {
      study.promote(cursor); markBoardDirty(true); saveLocalStudy(); renderNotation();
    } else if (act === 'delete') {
      const kept = study.deleteLine(cursor);
      if (kept) {
        cursor = kept.length;
        rebuildPosition();
        markBoardDirty(true);
        saveLocalStudy();
        renderAll();
        scheduleAnalyze();
      }
    } else if (act === 'comment') {
      $('commentInput').focus();
      $('commentInput').select();
    } else if (act === 'clear-nag') {
      const node = currentNode();
      if (node) { node.nag = ''; markBoardDirty(true); saveLocalStudy(); renderNotation(); }
    } else if (act === 'truncate') {
      truncateAfterCurrentKeepRef();
    } else if (act === 'copy-pgn') {
      copyText(study.pgnDocument('chess-cloud Analysis', startFen), 'Copied PGN');
    } else if (act === 'paste-pgn') {
      navigator.clipboard?.readText().then(txt => { if (txt) handlePastedPgnText(txt); }).catch(() => toast('Press Ctrl+V to paste PGN'));
    }
  });
}

function truncateAfterCurrentKeepRef() {
  pushUndoState();
  if (study.deleteAfter(cursor)) {
    rebuildPosition();
    markBoardDirty(true);
    saveLocalStudy();
    renderAll();
    scheduleAnalyze();
    toast('Deleted moves after current position (kept game citation)');
  }
}

// --- Universal Context Menus (never show default browser Refresh/Print/Inspect) ---
const BOARD_THEME_MENU_ITEMS = [
  ['wood', 'Classic Wood'],
  ['green', 'Tournament Green'],
  ['slate', 'Slate Blue'],
  ['walnut', 'Dark Walnut'],
  ['obsidian', 'Obsidian'],
  ['marble', 'Marble'],
];

function showBoardContextMenu(e, sq = null) {
  const curTheme = cfg.boardTheme || 'wood';
  const items = [
    { label: '⇅ Flip Board (F)', action: () => { flipped = !flipped; renderBoard(); } },
    { label: compareState.active ? '✕ Exit Compare Mode' : '⇄ Twin-Board Compare', action: () => $('compareToggleBtn')?.click() },
    { label: sandboxMode ? '↩ Exit Sandbox Mode' : '✎ Sandbox / What-If Mode', action: () => $('sandboxToggleBtn')?.click() },
    { label: threatMode ? '⚡ Clear Threat Analysis (X)' : '⚡ Flip Side / Threat Analysis (X)', action: () => toggleThreatMode() },
    { label: '⊘ Insert Null Move (Ctrl+Alt+0)', action: () => {
      if (chess.inCheck()) toast('Cannot insert null move while in check');
      else { playMove('--'); toast('Inserted null move (--)'); }
    } },
  ];
  if (sq) {
    items.push({ label: `◎ Highlight ${sq.toUpperCase()}`, action: () => toggleShape(sq, sq, 'green') });
  }
  if (shapes.length) {
    items.push({ label: '✕ Clear Arrows & Circles', action: () => { shapes = []; const n = currentNode() || study.root; if (n) n.shapes = undefined; markBoardDirty(true); renderShapes(); saveLocalStudy(); } });
  }
  items.push(
    'sep',
    { label: '🎨 Board & Appearance Studio…', action: () => openAppearanceDialog() },
    { label: '📋 Copy FEN', action: () => copyText(chess.fen(), 'Copied FEN') },
    { label: (cfg.uiTheme === 'light') ? '🌙 Switch to Dark Mode' : '☀ Switch to Light Mode', action: () => $('uiThemeToggle')?.click() }
  );
  showContextMenu(e, items);
}

document.addEventListener('contextmenu', e => {
  if (e.defaultPrevented) return;
  if (e.target.closest('input, textarea, select')) return;
  hideMoveCtxMenu();

  if (e.target.closest('#paneBoard')) {
    showBoardContextMenu(e, null);
    return;
  }
  if (e.target.closest('#paneDb')) {
    const items = [];
    if (dbSelectedGames.size > 0) {
      items.push({ label: `⊕ Merge ${dbSelectedGames.size} Selected into Notation`, action: () => $('dbMergeSelBtn')?.click() });
    }
    items.push(
      { label: frozenDbFen ? '📌 Unfreeze DB Position' : '📌 Freeze DB at Current Position', action: () => $('dbFreezeBtn')?.click() },
      { label: '★ Toggle Elite ≥2400', action: () => $('eliteToggle')?.click() },
      { label: '🔍 Advanced Filter (Ctrl+F)', action: () => $('dbmFilterModalBtn')?.click() },
      'sep',
      { label: '↻ Refresh Database', action: () => loadDatabase(true) }
    );
    showContextMenu(e, items);
    return;
  }
  if (e.target.closest('#paneNotation')) {
    showContextMenu(e, [
      { label: '📋 Copy PGN', action: () => copyText(study.pgnDocument('chess-cloud Analysis', startFen), 'Copied PGN') },
      { label: '📥 Paste / Merge PGN (Ctrl+V)', action: () => navigator.clipboard?.readText().then(t => t && handlePastedPgnText(t)).catch(() => toast('Press Ctrl+V to paste')) },
      { label: '💾 Save Game to MyWork (Ctrl+S)', action: () => openSaveDialog() },
      { label: '⬆ Import PGN / FEN', action: () => $('importBtn')?.click() },
      'sep',
      { label: 'A+ Bigger Notation Font', action: () => $('biggerBtn')?.click() },
      { label: 'A− Smaller Notation Font', action: () => $('smallerBtn')?.click() },
    ]);
    return;
  }
  if (e.target.closest('#paneKib')) {
    showContextMenu(e, [
      { label: analyzePaused ? '▶ Turn Engines On' : '⏸ Turn Engines Off', action: () => $('analyzeToggleBtn')?.click() },
      { label: '★ Load Default Engine', action: () => $('engMenuDefaultBtn')?.click() },
      { label: '＋ Add / Manage Engine Profiles…', action: () => $('engMenuAddBtn')?.click() },
      { label: '⚙ Create UCI Engine…', action: () => $('engMenuCreateBtn')?.click() },
      { label: '⚙ Engine Parameters', action: () => $('sfParamsBtn')?.click() },
      { label: threatMode ? '⚡ Clear Threat Analysis (X)' : '⚡ Flip Side / Threat Analysis (X)', action: () => toggleThreatMode() },
      { label: '⊘ Insert Null Move (Ctrl+Alt+0)', action: () => {
        if (chess.inCheck()) toast('Cannot insert null move while in check');
        else { playMove('--'); toast('Inserted null move (--)'); }
      } },
      { label: isCloudMode() ? '💻 Switch to Local Engines' : '☁ Open Cloud Engine (Vast.ai)', action: () => isCloudMode() ? switchToLocalEngines() : $('engCloudBtn')?.click() },
      'sep',
      { label: 'A+ Bigger Engine Font', action: () => $('engFontBigger')?.click() },
      { label: 'A− Smaller Engine Font', action: () => $('engFontSmaller')?.click() },
    ]);
    return;
  }
  if (e.target.closest('#databasesView')) {
    showContextMenu(e, [
      { label: '＋ New PGN Database', action: () => $('dbmNewDbBtn')?.click() },
      { label: '📁 New Folder', action: () => $('dbmNewFolderBtn')?.click() },
      { label: '🔍 Search & Filter (Ctrl+F)', action: () => $('dbmFilterModalBtn')?.click() },
      { label: '↻ Refresh Databases', action: () => loadDatabasesWindow() },
      'sep',
      { label: '♟ Open Board View', action: () => switchMainView('board') },
    ]);
    return;
  }
  // Global fallback (header, tab bar, margins)
  showContextMenu(e, [
    { label: '＋ New Board Tab', action: () => $('addBoardTabBtn')?.click() },
    { label: '💾 Save Game (Ctrl+S)', action: () => openSaveDialog() },
    { label: '📋 Copy PGN', action: () => copyText(study.pgnDocument('chess-cloud Analysis', startFen), 'Copied PGN') },
    { label: '📋 Copy FEN', action: () => copyText(chess.fen(), 'Copied FEN') },
    'sep',
    { label: (cfg.uiTheme === 'light') ? '🌙 Switch to Dark Mode' : '☀ Switch to Light Mode', action: () => $('uiThemeToggle')?.click() },
  ]);
});
document.addEventListener('click', e => {
  if (moveCtxMenu && !moveCtxMenu.hidden && !moveCtxMenu.contains(e.target)) hideMoveCtxMenu();
});
document.addEventListener('keydown', e => {
  if (e.key === 'Escape') hideMoveCtxMenu();
});

// --- MyWork Local Folder & PGN Management ---
function setActiveMyWorkFile(path, gameIndex = undefined, fingerprint = undefined) {
  activeMyWorkPath = path;
  if (!path) {
    activeMyWorkGameIndex = null;
    activeMyWorkFingerprint = null;
  } else {
    if (gameIndex !== undefined) {
      activeMyWorkGameIndex = (typeof gameIndex === 'number' && !Number.isNaN(gameIndex)) ? gameIndex : null;
    }
    if (fingerprint !== undefined) {
      activeMyWorkFingerprint = fingerprint || null;
    } else if (typeof activeMyWorkGameIndex === 'number') {
      const cachedFp = pgnSingleFingerprintCache.get(`${path}#${activeMyWorkGameIndex}`);
      if (cachedFp) activeMyWorkFingerprint = cachedFp;
    }
  }
  const curBoard = boards.find(b => b.id === activeBoardId);
  if (curBoard) {
    curBoard.activeMyWorkPath = activeMyWorkPath;
    curBoard.activeMyWorkGameIndex = activeMyWorkGameIndex;
    curBoard.activeMyWorkFingerprint = activeMyWorkFingerprint;
  }
  const navWrap = $('dbGameNavWrap');
  if (navWrap) {
    navWrap.hidden = !(path && activeMyWorkGameIndex !== null);
  }
  const badge = $('activeFileBadge');
  if (badge) {
    if (path) {
      const idxTxt = typeof activeMyWorkGameIndex === 'number' ? ` · #${activeMyWorkGameIndex + 1}` : ' · new';
      badge.textContent = `${path}${idxTxt}`;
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
          setActiveMyWorkFile(n.path, 0);
          persistBoards();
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

function collectFilePaths(nodes, out = []) {
  for (const n of nodes || []) {
    if (n.kind === 'folder') collectFilePaths(n.children, out);
    else if (n.kind === 'pgn' || n.kind === 'file') out.push(n.path);
  }
  return out;
}

let myWorkFiles = [];

function populateSaveFileSelect(preferredPath = '') {
  const sel = $('saveFileSelect');
  const newWrap = $('saveNewFileWrap');
  const newInp = $('saveNewFileInput');
  if (!sel) return;
  sel.innerHTML = '';
  for (const p of myWorkFiles) {
    const opt = document.createElement('option');
    opt.value = p;
    opt.textContent = p;
    sel.append(opt);
  }
  const newOpt = document.createElement('option');
  newOpt.value = '__new__';
  newOpt.textContent = '+ New PGN file…';
  sel.append(newOpt);

  if (preferredPath && myWorkFiles.includes(preferredPath)) {
    sel.value = preferredPath;
    if (newWrap) newWrap.hidden = true;
  } else if (preferredPath) {
    sel.value = '__new__';
    if (newWrap) newWrap.hidden = false;
    if (newInp) newInp.value = preferredPath.replace(/\.pgn$/i, '');
  } else if (myWorkFiles.length) {
    sel.value = myWorkFiles[0];
    if (newWrap) newWrap.hidden = true;
  } else {
    sel.value = '__new__';
    if (newWrap) newWrap.hidden = false;
    if (newInp) newInp.value = '';
  }
}

function updateSaveModeDefaults() {
  const selVal = $('saveFileSelect')?.value || '__new__';
  const canReplaceGame = selVal !== '__new__' && activeMyWorkPath && selVal === activeMyWorkPath && typeof activeMyWorkGameIndex === 'number';
  const lbl = $('saveModeReplaceGameLbl');
  const txt = $('saveModeReplaceGameText');
  const replaceGameRadio = document.querySelector('input[name="saveMode"][value="replace-game"]');
  const appendRadio = document.querySelector('input[name="saveMode"][value="append"]');
  if (lbl) lbl.hidden = !canReplaceGame;
  if (canReplaceGame) {
    if (txt) txt.textContent = `Replace game #${activeMyWorkGameIndex + 1} in this PGN`;
    if (replaceGameRadio) replaceGameRadio.checked = true;
  } else {
    if (appendRadio) appendRadio.checked = true;
  }
}

if ($('saveFileSelect')) {
  $('saveFileSelect').onchange = () => {
    const isNew = $('saveFileSelect').value === '__new__';
    if ($('saveNewFileWrap')) $('saveNewFileWrap').hidden = !isNew;
    if (isNew && $('saveNewFileInput')) $('saveNewFileInput').focus();
    updateSaveModeDefaults();
  };
}

async function openSaveDialog(prefillFolder = '', prefillFile = '') {
  $('saveError').textContent = '';
  // Refresh file list so newly created PGNs appear immediately
  try {
    const data = await bridgeFetch('/api/mywork/tree');
    myWorkFiles = collectFilePaths(data.nodes || []);
  } catch { /* keep cached list */ }

  let targetPath = '';
  if (prefillFile) {
    const cleanFile = prefillFile.replace(/\.pgn$/i, '') + '.pgn';
    targetPath = prefillFolder ? `${prefillFolder}/${cleanFile}` : cleanFile;
  } else if (activeMyWorkPath) {
    targetPath = activeMyWorkPath;
  } else if (cfg.lastSaveDb && myWorkFiles.includes(cfg.lastSaveDb)) {
    targetPath = cfg.lastSaveDb;
  }
  populateSaveFileSelect(targetPath);
  updateSaveModeDefaults();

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
  $('saveDialog').showModal();
  if ($('saveFileSelect')?.value === '__new__' && $('saveNewFileInput')) {
    $('saveNewFileInput').focus();
  } else {
    $('saveWhite').focus();
  }
}

$('saveTodayBtn').onclick = () => {
  $('saveDate').value = new Date().toISOString().slice(0, 10).replace(/-/g, '.');
};

function buildRichPgnForBoard(board) {
  if (!board) return buildRichPgnDocument(activeGameHeaders);
  if (board.id === activeBoardId) {
    return buildRichPgnDocument(activeGameHeaders);
  }
  const hdrs = board.headers || {};
  const bStartFen = board.startFen || Chess.START_FEN;
  const tmpStudy = new Study(board.root || undefined);
  const baseName = (board.activeMyWorkPath || 'Analysis').split('/').pop().replace(/\.pgn$/i, '');
  const lines = [
    `[Event "${pgnEscape(hdrs.event || baseName)}"]`,
    `[Site "${pgnEscape(hdrs.site || '?')}"]`,
    `[Date "${pgnEscape(hdrs.date || '????.??.??')}"]`,
    `[Round "${pgnEscape(hdrs.round || '?')}"]`,
    `[White "${pgnEscape(hdrs.white || '?')}"]`,
    `[Black "${pgnEscape(hdrs.black || '?')}"]`,
    `[Result "${pgnEscape(hdrs.result || '*')}"]`,
  ];
  if (hdrs.whiteElo) lines.push(`[WhiteElo "${pgnEscape(hdrs.whiteElo)}"]`);
  if (hdrs.blackElo) lines.push(`[BlackElo "${pgnEscape(hdrs.blackElo)}"]`);
  if (hdrs.eco) lines.push(`[ECO "${pgnEscape(hdrs.eco)}"]`);
  if (hdrs.annotator) lines.push(`[Annotator "${pgnEscape(hdrs.annotator)}"]`);
  if (bStartFen && bStartFen !== Chess.START_FEN) {
    lines.push('[SetUp "1"]');
    lines.push(`[FEN "${pgnEscape(bStartFen)}"]`);
  }
  const initialPly = (bStartFen && bStartFen !== Chess.START_FEN)
    ? (Number(bStartFen.split(' ')[5]) - 1) * 2 + (bStartFen.split(' ')[1] === 'b' ? 1 : 0)
    : 0;
  const body = tmpStudy.notation(initialPly, { pgn: true }) || '';
  return `${lines.join('\n')}\n\n${body}${body ? ' ' : ''}${hdrs.result || '*'}\n`;
}

function saveBoardToMyWork(boardId = null, opts = {}) {
  const targetId = boardId || activeBoardId;
  if (!targetId) return Promise.resolve({ ok: false, error: 'No active board' });

  // Serialize overlapping saves for the same board so rapid edits/Ctrl+S/autosave never race or get dropped.
  const prev = boardSaveQueues.get(targetId) || Promise.resolve();
  const task = prev.catch(() => {}).then(async () => {
    const b = boards.find(x => x.id === targetId);
    if (!b) return { ok: false, error: 'Board was closed' };
    if (b.id === activeBoardId) snapshotActiveBoard();

    const originPath = b.activeMyWorkPath;
    const originIdx = b.activeMyWorkGameIndex;
    const originFp = b.activeMyWorkFingerprint || null;
    const originRev = b.editRev || 0;

    if (!originPath) {
      if (!opts.isAutoSave && b.id === activeBoardId) {
        openSaveDialog();
      }
      return { ok: false, error: 'No linked PGN file' };
    }

    clearBoardAutoSaveTimer(targetId);

    try {
      const pgn = buildRichPgnForBoard(b);
      const hasIndex = typeof originIdx === 'number' && !Number.isNaN(originIdx);
      if (hasIndex && !originFp) {
        if (!opts.isAutoSave && b.id === activeBoardId) {
          toast('Missing target game fingerprint — use Save As to avoid overwriting the wrong game.');
          openSaveDialog();
        }
        return { ok: false, error: 'Missing target game fingerprint', conflict: true };
      }
      const endpoint = hasIndex ? '/api/mywork/replace-game' : '/api/mywork/append';
      const payload = hasIndex
        ? { path: originPath, index: originIdx, pgn, expected_fingerprint: originFp }
        : { path: originPath, pgn };
      const res = await bridgeFetch(endpoint, {
        method: 'POST',
        body: JSON.stringify(payload),
      });
      const savedPath = res.path || originPath;
      const savedIdx = typeof res.index === 'number' ? res.index : originIdx;
      const savedFp = res.fingerprint || null;

      // Update ONLY the originating board — never whatever tab the user may have switched to!
      const bAfter = boards.find(x => x.id === targetId);
      if (bAfter) {
        bAfter.activeMyWorkPath = savedPath;
        bAfter.activeMyWorkGameIndex = savedIdx;
        bAfter.activeMyWorkFingerprint = savedFp;
        if ((bAfter.editRev || 0) === originRev) {
          markBoardDirty(false, targetId);
        } else if (cfg.autoSaveLinked) {
          // User edited this board again while the save was in flight; keep dirty and schedule next autosave.
          scheduleBoardAutoSave(targetId);
        }
        if (activeBoardId === targetId) {
          setActiveMyWorkFile(savedPath, savedIdx, savedFp);
        }
      }

      persistBoards();
      cfg.lastSaveDb = savedPath;
      writeJSON(STORAGE_CFG, cfg);
      invalidateMyWorkCache(savedPath);
      if (typeof savedIdx === 'number' && savedFp) {
        pgnSingleFingerprintCache.set(`${savedPath}#${savedIdx}`, savedFp);
      }
      loadMyWorkTree();
      if ($('databasesView') && !$('databasesView').hidden) loadDatabasesWindow();

      const numLabel = typeof savedIdx === 'number' ? ` #${savedIdx + 1}` : '';
      const verb = hasIndex ? (opts.isAutoSave ? 'Auto-saved' : 'Updated') : 'Saved new game';
      toast(`✓ ${verb}${numLabel} in ${savedPath}`);

      if (!opts.fromClose && pendingCloseBoardId === targetId) {
        const latest = boards.find(x => x.id === targetId);
        if (!latest || !latest.dirty) {
          pendingCloseBoardId = null;
          forceCloseBoardTab(targetId);
          continueAppCloseIfActive();
        }
      }
      return { ok: true, path: savedPath, index: savedIdx, fingerprint: savedFp };
    } catch (err) {
      const msg = err?.message || String(err);
      const isConflict = msg.startsWith('409 ');
      toast(`Save failed: ${msg}`);
      if (pendingCloseBoardId === targetId) {
        pendingCloseBoardId = null;
        appCloseMode = false;
      }
      return { ok: false, error: msg, conflict: isConflict };
    }
  });

  boardSaveQueues.set(targetId, task);
  task.finally(() => {
    if (boardSaveQueues.get(targetId) === task) {
      boardSaveQueues.delete(targetId);
    }
  });
  return task;
}

async function quickSaveMyWork() {
  const res = await saveBoardToMyWork(activeBoardId);
  return Boolean(res && res.ok);
}
const quickSaveCurrentGame = quickSaveMyWork;

$('saveBtn').onclick = () => quickSaveMyWork();
$('mwSaveBtn').onclick = () => openSaveDialog();
$('saveForm').onsubmit = async e => {
  e.preventDefault();
  $('saveError').textContent = '';
  const originBoardId = activeBoardId;
  const originPendingCloseId = pendingCloseBoardId;
  const originBoard = boards.find(b => b.id === originBoardId);
  if (originBoard) snapshotActiveBoard();
  const originRev = originBoard?.editRev || 0;
  const originPath = originBoard?.activeMyWorkPath || activeMyWorkPath;
  const originIdx = originBoard?.activeMyWorkGameIndex ?? activeMyWorkGameIndex;
  const originFp = originBoard?.activeMyWorkFingerprint || activeMyWorkFingerprint || null;

  const selVal = $('saveFileSelect')?.value || '__new__';
  let relPath = '';
  if (selVal === '__new__') {
    const raw = ($('saveNewFileInput')?.value || '').trim().replace(/^\/+|\/+$/g, '').replace(/\.pgn$/i, '');
    if (!raw) { $('saveError').textContent = 'Please enter a name for the new PGN file.'; return; }
    relPath = `${raw}.pgn`;
  } else {
    relPath = selVal;
  }
  const baseName = relPath.split('/').pop().replace(/\.pgn$/i, '');
  const mode = document.querySelector('input[name="saveMode"]:checked')?.value || 'append';
  const nextHeaders = {
    white: $('saveWhite').value.trim(),
    black: $('saveBlack').value.trim(),
    whiteElo: $('saveWhiteElo').value.trim(),
    blackElo: $('saveBlackElo').value.trim(),
    event: $('saveEvent').value.trim() || baseName,
    site: $('saveSite').value.trim(),
    date: $('saveDate').value.trim(),
    round: $('saveRound').value.trim() || '?',
    eco: $('saveEco').value.trim().toUpperCase(),
    result: $('saveResult').value,
    annotator: $('saveAnnotator').value.trim(),
  };
  if (originBoard) originBoard.headers = { ...nextHeaders };
  if (activeBoardId === originBoardId) activeGameHeaders = { ...nextHeaders };

  try {
    const pgn = originBoard && originBoard.id !== activeBoardId
      ? buildRichPgnForBoard(originBoard)
      : buildRichPgnDocument(nextHeaders);
    const isSameFile = selVal !== '__new__' && originPath && relPath === originPath;
    let endpoint = '/api/mywork/append';
    let payload = { path: relPath, pgn };
    let effectiveMode = mode;
    if (mode === 'replace-game' && isSameFile && typeof originIdx === 'number') {
      endpoint = '/api/mywork/replace-game';
      payload = { path: relPath, index: originIdx, pgn, expected_fingerprint: originFp };
    } else if (mode === 'replace') {
      endpoint = '/api/mywork/file';
    } else {
      effectiveMode = 'append';
    }
    const res = await bridgeFetch(endpoint, {
      method: 'POST',
      body: JSON.stringify(payload),
    });
    const savedPath = res.path || relPath;
    const savedIdx = typeof res.index === 'number' ? res.index : 0;
    const savedFp = res.fingerprint || null;

    const bAfter = boards.find(b => b.id === originBoardId);
    if (bAfter) {
      bAfter.activeMyWorkPath = savedPath;
      bAfter.activeMyWorkGameIndex = savedIdx;
      bAfter.activeMyWorkFingerprint = savedFp;
      bAfter.headers = { ...nextHeaders };
      if (!bAfter.customTitle) {
        bAfter.title = autoBoardTitle(nextHeaders, savedPath, bAfter.title);
      }
      if ((bAfter.editRev || 0) === originRev) {
        markBoardDirty(false, originBoardId);
      } else if (cfg.autoSaveLinked) {
        scheduleBoardAutoSave(originBoardId);
      }
    }
    if (activeBoardId === originBoardId) {
      setActiveMyWorkFile(savedPath, savedIdx, savedFp);
      renderGameHeaderBanner();
    }
    persistBoards();
    renderBoardsBar();
    cfg.lastSaveDb = savedPath;
    writeJSON(STORAGE_CFG, cfg);
    invalidateMyWorkCache(savedPath);
    if (savedFp) pgnSingleFingerprintCache.set(`${savedPath}#${savedIdx}`, savedFp);
    // Clear pendingCloseBoardId BEFORE closing saveDialog so the dialog's 'close' listener doesn't abort appCloseMode.
    if (originPendingCloseId && pendingCloseBoardId === originPendingCloseId) {
      pendingCloseBoardId = null;
    }
    $('saveDialog').close();
    loadMyWorkTree();
    if ($('databasesView') && !$('databasesView').hidden) loadDatabasesWindow();
    const verb = effectiveMode === 'replace-game'
      ? `Updated game #${savedIdx + 1} in`
      : (effectiveMode === 'append' ? `Saved game #${savedIdx + 1} to` : 'Overwrote');
    toast(`✓ ${verb} MyWork/${savedPath}`);
    if (originPendingCloseId) {
      const latest = boards.find(b => b.id === originPendingCloseId);
      if (!latest || !latest.dirty) {
        forceCloseBoardTab(originPendingCloseId);
        continueAppCloseIfActive();
      } else {
        appCloseMode = false;
      }
    }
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
    setActiveMyWorkFile(null);
    markBoardDirty(true);
    saveLocalStudy();
    renderAll();
    scheduleAnalyze();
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

// Quadrant 3 segmented tab switcher (Ref DB vs Prep vs MyWork)
for (const btn of document.querySelectorAll('.seg-tab[data-dbtab]')) {
  btn.onclick = () => {
    const tab = btn.dataset.dbtab;
    for (const b of document.querySelectorAll('.seg-tab[data-dbtab]')) b.classList.toggle('active', b === btn);
    if ($('refDbView')) $('refDbView').hidden = !(tab === 'ref' || tab === 'tempref');
    if ($('prepDbView')) $('prepDbView').hidden = tab !== 'prep';
    if ($('myWorkView')) $('myWorkView').hidden = tab !== 'mywork';
    if (tab === 'mywork') loadMyWorkTree();
    else if (tab === 'prep') {
      syncPrepDbOptions().then(() => {
        if (prepState.players.length || ($('prepPlayerInput')?.value || '').trim()) loadPrepDatabase();
      });
    } else {
      loadDatabase(true);
    }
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

$('promoteVarBtn').onclick = () => { if (study.promoteOne(cursor)) { markBoardDirty(true); saveLocalStudy(); renderNotation(); } };
if ($('makeMainBtn')) $('makeMainBtn').onclick = () => { study.promote(cursor); markBoardDirty(true); saveLocalStudy(); renderNotation(); };
if ($('truncateBtn')) $('truncateBtn').onclick = () => truncateAfterCurrentKeepRef();
if ($('commentBeforeBtn')) {
  $('commentBeforeBtn').onclick = () => {
    const prevNode = cursor > 1 ? study.line[cursor - 2] : study.root;
    const curTxt = prevNode.comment || '';
    const nextTxt = window.prompt('Text before current move:', curTxt);
    if (nextTxt === null) return;
    pushUndoState();
    prevNode.comment = nextTxt.trim() || undefined;
    markBoardDirty(true);
    saveLocalStudy();
    renderNotation();
  };
}
if ($('commentAfterBtn')) {
  $('commentAfterBtn').onclick = () => {
    $('commentInput')?.focus();
    $('commentInput')?.select();
  };
}
if ($('eraseAllAnnotBtn')) {
  $('eraseAllAnnotBtn').onclick = () => {
    if (!window.confirm('Delete ALL variations, comments, NAGs, and arrows (keeping only the clean mainline)?')) return;
    pushUndoState();
    delete study.root.comment;
    delete study.root.shapes;
    let node = study.root;
    const cleanLine = [];
    while (node.children && node.children.length) {
      const main = node.children[0];
      node.children = [main];
      delete main.comment;
      delete main.nag;
      delete main.shapes;
      cleanLine.push(main);
      node = main;
    }
    study.line = cleanLine;
    cursor = Math.min(cursor, study.line.length);
    rebuildPosition();
    syncShapesFromNode();
    markBoardDirty(true);
    saveLocalStudy();
    renderAll();
    toast('Deleted all variations and commentary');
  };
}
$('deleteLineBtn').onclick = () => {
  const kept = study.deleteLine(cursor);
  if (kept) {
    cursor = kept.length;
    rebuildPosition();
    markBoardDirty(true);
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

function openNewBoard() {
  createNewBoardTab();
  switchMainView('board');
}

$('addBoardTabBtn').onclick = openNewBoard;
$('newBtn').onclick = openNewBoard;

document.addEventListener('keydown', e => {
  if (!e.ctrlKey || e.altKey || e.shiftKey || e.metaKey || e.key.toLowerCase() !== 'n') return;
  e.preventDefault();
  if (!e.repeat && !document.querySelector('dialog[open]')) openNewBoard();
}, true);

// NAG buttons & comment form
for (const b of document.querySelectorAll('.nags button[data-nag]')) {
  b.onclick = () => {
    const node = currentNode();
    if (!node) return;
    node.nag = node.nag === b.dataset.nag ? '' : b.dataset.nag;
    markBoardDirty(true);
    saveLocalStudy();
    renderNotation();
  };
}
$('commentForm').onsubmit = e => {
  e.preventDefault();
  const node = currentNode();
  if (!node) return;
  node.comment = $('commentInput').value.trim();
  markBoardDirty(true);
  saveLocalStudy();
  renderNotation();
  $('commentInput').blur();
};

// Engine source & master On/Off state helpers
function syncEngineSourceUi() {
  const cloud = isCloudMode();
  if ($('engCloudBtn')) $('engCloudBtn').classList.toggle('active', cloud || Boolean(window._cloudViewOpen));
  if (typeof window.syncEnginePaneView === 'function') window.syncEnginePaneView();
}
syncEngineSourceUi();

function stopBridgeAt(baseUrl, unloadLocal = false) {
  fetch(`${baseUrl}/stop`, { method: 'POST', headers: authHeaders() }).catch(() => {});
  if (unloadLocal) {
    fetch(`${baseUrl}/engine/unload`, {
      method: 'POST',
      headers: authHeaders({ 'Content-Type': 'application/json' }),
      body: JSON.stringify({ engine: 'all' }),
    }).catch(() => {});
  }
}

function switchToLocalEngines(silent = false) {
  window._cloudViewOpen = false;
  if (isCloudMode()) {
    const prevCloud = bridgeBaseUrl();
    stopBridgeAt(prevCloud, false);
    cfg.engineSource = 'local';
    writeJSON(STORAGE_CFG, cfg);
    syncEngineSourceUi();
    connectBridge();
    if (!silent) toast('Switched to Local PC engines');
  } else {
    syncEngineSourceUi();
  }
}

// If page opens in Cloud mode, ensure local engines are stopped & unloaded so local CPU/GPU stay at 0%.
if (isCloudMode()) stopBridgeAt(localBaseUrl(), true);

function updateMasterToggleUi() {
  const isOn = !analyzePaused && (cfg.sfEnabled !== false || cfg.lc0Enabled !== false);
  const btn = $('analyzeToggleBtn');
  const sw = $('analyzeMasterSwitch');
  const txt = $('analyzeToggleText');
  if (btn) {
    btn.classList.toggle('on', isOn);
    btn.setAttribute('aria-checked', String(isOn));
  }
  if (sw) sw.classList.toggle('on', isOn);
  if (txt) txt.textContent = isOn ? 'On' : 'Off';
  // While analysis is off, an engine's own switch must not look on.
  for (const [id, enabled] of [['sfRunToggle', cfg.sfEnabled], ['lc0RunToggle', cfg.lc0Enabled]]) {
    const on = !analyzePaused && enabled !== false;
    $(id)?.classList.toggle('on', on);
    $(id)?.setAttribute('aria-checked', String(on));
  }
}

// Individual Engine Visibility & Start/Stop Switches
function syncEngineTogglesUi() {
  const sfVis = cfg.sfVisible !== false;
  const lc0Vis = lc0Shown();

  if ($('sfPane')) $('sfPane').hidden = !sfVis;
  if ($('lc0Pane')) $('lc0Pane').hidden = !lc0Vis;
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
  updateMasterToggleUi();
  if (typeof window.syncEnginePaneView === 'function') window.syncEnginePaneView();
  renderBoardsBar();
}
syncEngineTogglesUi();

if ($('sfClosePaneBtn')) {
  $('sfClosePaneBtn').onclick = () => {
    cfg.sfVisible = false;
    cfg.sfEnabled = false;
    writeJSON(STORAGE_CFG, cfg);
    syncEngineTogglesUi();
    unloadEngineProcess('stockfish');
    if (typeof compareState !== 'undefined' && compareState.active && typeof exitCompareMode === 'function') {
      exitCompareMode();
    }
    scheduleAnalyze();
  };
}
if ($('lc0ClosePaneBtn')) {
  $('lc0ClosePaneBtn').onclick = () => {
    cfg.lc0Visible = false;
    cfg.lc0Enabled = false;
    writeJSON(STORAGE_CFG, cfg);
    syncEngineTogglesUi();
    unloadEngineProcess('lc0');
    scheduleAnalyze();
  };
}

$('sfRunToggle').onclick = () => {
  // With analysis off, this switches on this engine alone.
  if (analyzePaused && lc0Shown()) cfg.lc0Enabled = false;
  cfg.sfEnabled = analyzePaused || cfg.sfEnabled === false;
  if (cfg.sfEnabled) cfg.sfVisible = true;
  writeJSON(STORAGE_CFG, cfg);
  syncEngineTogglesUi();
  if (!cfg.sfEnabled) {
    unloadEngineProcess('stockfish');
    if (typeof compareState !== 'undefined' && compareState.active && typeof exitCompareMode === 'function') {
      exitCompareMode();
    }
  } else if (analyzePaused) {
    analyzePaused = false;
    updateMasterToggleUi();
  }
  scheduleAnalyze();
};
$('lc0RunToggle').onclick = () => {
  // With analysis off, this switches on this engine alone.
  if (analyzePaused) cfg.sfEnabled = false;
  cfg.lc0Enabled = analyzePaused || cfg.lc0Enabled === false;
  if (cfg.lc0Enabled) cfg.lc0Visible = true;
  writeJSON(STORAGE_CFG, cfg);
  syncEngineTogglesUi();
  if (!cfg.lc0Enabled) {
    unloadEngineProcess('lc0');
  } else if (analyzePaused) {
    analyzePaused = false;
    updateMasterToggleUi();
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

function effectiveDefaultSfHashMb() {
  return isCloudMode() ? 1024 : (Number(desktopSettingsCache?.stockfish_hash_mb) || 128);
}

let _engParamsInitialHash = null;
function openEngineParams(engineId) {
  activeEngParamsTarget = engineId;
  const isSf = engineId === 'stockfish';
  $('engParamsTitle').textContent = isSf ? 'Stockfish CPUs & Parameters' : 'Lc0 Threads & Parameters';
  $('sfParamsFields').hidden = !isSf;
  $('lc0ParamsFields').hidden = isSf;
  if (isSf) {
    $('pSfThreads').value = sfThreadCount();
    const effHash = cfg.sfHash || effectiveDefaultSfHashMb();
    _engParamsInitialHash = effHash;
    $('pSfHash').value = effHash;
    $('pSfMultiPv').value = cfg.sfMultipv || 3;
  } else {
    $('pLc0Threads').value = cfg.lc0Threads || 2;
    $('pLc0MultiPv').value = cfg.lc0Multipv || 3;
  }
  $('engineParamsDialog').showModal();
}
$('sfParamsBtn').onclick = () => openEngineParams('stockfish');
$('lc0ParamsBtn').onclick = () => openEngineParams('lc0');

// Quick 1-click Stockfish CPU thread picker popover
let defaultSfThreads = 0; // What the engine starts with. Known once its profile is read.
const sfThreadCount = () => Number(cfg.sfThreads) || defaultSfThreads || 4;
function updateSfCpuBtnLabel() {
  const known = cfg.sfThreads || defaultSfThreads;
  if ($('sfCpuBtn')) $('sfCpuBtn').textContent = known ? `${known} CPU${known === 1 ? '' : 's'}` : 'CPUs';
}
updateSfCpuBtnLabel();

let cpuPopEl = null;
function closeCpuPopover() {
  if (cpuPopEl) { cpuPopEl.remove(); cpuPopEl = null; }
}
async function setStockfishThreads(n) {
  const threads = Math.max(1, Math.min(512, Math.round(Number(n) || 1)));
  cfg.sfThreads = threads;
  writeJSON(STORAGE_CFG, cfg);
  updateSfCpuBtnLabel();
  closeCpuPopover();
  try {
    await bridgeFetch('/engine/options', {
      method: 'POST',
      body: JSON.stringify({ engine: 'stockfish', options: { Threads: String(threads) }, multipv: cfg.sfMultipv || 3 }),
    });
    toast(`Stockfish set to ${threads} CPU${threads === 1 ? '' : 's'}`);
  } catch (err) {
    toast(`Failed to set CPUs: ${err.message}`);
  }
}
if ($('sfCpuBtn')) {
  $('sfCpuBtn').onclick = e => {
    e.stopPropagation();
    if (cpuPopEl) { closeCpuPopover(); return; }
    const pop = document.createElement('div');
    pop.className = 'cpu-popover';
    const presets = [1, 2, 4, 8, 12, 16, 32, 64, 96, 128, 192, 256];
    const grid = document.createElement('div');
    grid.className = 'cpu-pop-grid';
    for (const p of presets) {
      const b = document.createElement('button');
      b.type = 'button';
      b.textContent = String(p);
      if (sfThreadCount() === p) b.classList.add('active');
      b.onclick = () => setStockfishThreads(p);
      grid.append(b);
    }
    const form = document.createElement('form');
    form.className = 'cpu-pop-custom';
    form.innerHTML = `<input type="number" min="1" max="512" value="${sfThreadCount()}" placeholder="Threads"><button type="submit">Set</button>`;
    form.onsubmit = ev => {
      ev.preventDefault();
      setStockfishThreads(form.querySelector('input').value);
    };
    pop.append(grid, form);
    document.body.append(pop);
    cpuPopEl = pop;
    const rect = $('sfCpuBtn').getBoundingClientRect();
    const left = Math.max(8, Math.min(rect.right - 214, window.innerWidth - 222));
    const top = Math.min(rect.bottom + 4, window.innerHeight - pop.offsetHeight - 8);
    pop.style.left = `${left}px`;
    pop.style.top = `${top}px`;
  };
}
document.addEventListener('click', e => {
  if (cpuPopEl && !cpuPopEl.contains(e.target) && e.target !== $('sfCpuBtn')) closeCpuPopover();
});
document.addEventListener('keydown', e => { if (e.key === 'Escape') closeCpuPopover(); });

$('engineParamsForm').onsubmit = async e => {
  e.preventDefault();
  const isSf = activeEngParamsTarget === 'stockfish';
  const options = {};
  let multipv = 3;
  if (isSf) {
    cfg.sfThreads = Number($('pSfThreads').value) || 4;
    updateSfCpuBtnLabel();
    const enteredHash = Number($('pSfHash').value) || effectiveDefaultSfHashMb();
    cfg.sfMultipv = Math.max(1, Math.min(10, Number($('pSfMultiPv').value) || 3));
    $('sfMultipvVal').textContent = String(cfg.sfMultipv);
    options.Threads = String(cfg.sfThreads);
    // Only send Hash when explicitly changed or already customized so unrelated tweaks don't balloon RAM.
    if (enteredHash !== _engParamsInitialHash || cfg.sfHash) {
      cfg.sfHash = enteredHash;
      options.Hash = String(enteredHash);
      if (typeof window.updateSfHashBtnLabel === 'function') window.updateSfHashBtnLabel();
    }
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
  const turningOn = analyzePaused || (cfg.sfEnabled === false && cfg.lc0Enabled === false);
  if (turningOn) {
    analyzePaused = false;
    if (cfg.sfEnabled === false && cfg.lc0Enabled === false) {
      cfg.sfEnabled = true;
      cfg.sfVisible = true;
      writeJSON(STORAGE_CFG, cfg);
      syncEngineTogglesUi();
    } else {
      updateMasterToggleUi();
    }
    renderBoardsBar();
    scheduleAnalyze();
  } else {
    analyzePaused = true;
    updateMasterToggleUi();
    renderBoardsBar();
    try { await askEngine('/stop'); } catch {}
    if (!analyzePaused) return;
    // Unload Lc0 immediately on off/pause to free 400-800 MB RAM; it reloads lazily on resume.
    unloadEngineProcess('lc0');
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
    if (activeVastInstanceMeta?.id) {
      await localApiFetch(`/api/vast/instances/${activeVastInstanceMeta.id}/timer`, {
        method: 'POST',
        body: JSON.stringify({ extend_minutes: 60 }),
      }).catch(() => {});
    }
    timerState = { ...t };
    renderSessionTimer();
  } catch (err) { toast(`Extend failed: ${err.message}`); }
}
async function toggleManualMode() {
  const enable = !timerState.enabled;
  try {
    const t = await bridgeFetch('/session/timer', { method: 'POST', body: JSON.stringify({ enabled: enable, minutes: 60 }) });
    if (activeVastInstanceMeta?.id) {
      await localApiFetch(`/api/vast/instances/${activeVastInstanceMeta.id}/timer`, {
        method: 'POST',
        body: JSON.stringify({ enabled: enable, minutes: 60 }),
      }).then(res => { if (!enable) TalonRentals.noLimitNote(res); }).catch(() => {});
    }
    timerState = { ...t };
    renderSessionTimer();
  } catch (err) { toast(`Timer update failed: ${err.message}`); }
}
async function requestShutdown() {
  if (!window.confirm('Shut down and destroy the cloud engine instance now? This stops billing immediately.')) return;
  try {
    if (activeVastInstanceMeta?.id) {
      const id = activeVastInstanceMeta.id;
      stopVastHealthPoll();
      await localApiFetch('/api/vast/tunnel/disconnect', { method: 'POST' }).catch(() => {});
      await localApiFetch(`/api/vast/instances/${id}`, { method: 'DELETE' });
      activeVastInstanceMeta = null;
      updateCloudInstanceBar();
      if (isCloudMode()) switchToLocalEngines(true);
      toast(`✕ Destroyed Vast.ai #${id} ($0/hr)`);
      return;
    }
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
    if (activeVastInstanceMeta?.id) {
      await localApiFetch(`/api/vast/instances/${activeVastInstanceMeta.id}/timer`, {
        method: 'POST',
        body: JSON.stringify({ enabled: false }),
      }).then(TalonRentals.noLimitNote).catch(() => {});
    }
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
    markBoardDirty(true);
    $('importDialog').close();
    toast('Loaded position');
  } catch (err) {
    $('importError').textContent = err.message;
  }
};

// Cloud / Vast.ai API Marketplace, Instances & Auto-Tunnel Dialog
let vastKeyConfigured = false;
let vastPollTimer = null;
let vastPollTickTimer = null;
let vastHealthTimer = null;
let vastHealthTickTimer = null;
let vastBootStartedAt = 0;

function stopVastPollTimers() {
  if (vastPollTimer) { clearTimeout(vastPollTimer); vastPollTimer = null; }
  if (vastPollTickTimer) { clearInterval(vastPollTickTimer); vastPollTickTimer = null; }
}

function stopVastHealthPoll() {
  if (vastHealthTimer) { clearTimeout(vastHealthTimer); vastHealthTimer = null; }
  if (vastHealthTickTimer) { clearInterval(vastHealthTickTimer); vastHealthTickTimer = null; }
}

function stopAllVastBootTimers() {
  stopVastPollTimers();
  stopVastHealthPoll();
  vastBootStartedAt = 0;
}

function isTransientSshBootError(msg) {
  const m = String(msg || '').toLowerCase();
  return (
    m.includes('connection refused') ||
    m.includes('connection reset') ||
    m.includes('connection closed') ||
    m.includes('kex_exchange_identification') ||
    m.includes('banner exchange') ||
    m.includes('timed out') ||
    m.includes('broken pipe') ||
    m.includes('its own key yet')
  );
}

async function probeCloudBridgeReady(cloudUrl, instId) {
  try {
    const res = await fetch(`${cloudUrl}/status`, { headers: authHeaders() });
    if (!res.ok) return null;
    return await res.json();
  } catch {
    return null;
  }
}

function startCloudHealthPoll(cloudUrl, instId, instMeta = null) {
  stopVastHealthPoll();
  if (!vastBootStartedAt) vastBootStartedAt = Date.now();
  let statusPrefix = `⏳ Tunnel open → waiting for cloud Stockfish on ${cloudUrl}…`;
  let lastReconnectAt = Date.now();
  let stopped = false;

  const renderTick = () => {
    const elapsed = Math.max(1, Math.round((Date.now() - vastBootStartedAt) / 1000));
    setVastBanner(`${statusPrefix} (${elapsed}s)`, false, true);
  };
  renderTick();
  vastHealthTickTimer = setInterval(renderTick, 1000);

  const scheduleNext = (elapsed) => {
    if (stopped) return;
    const delayMs = elapsed < 45 ? 4000 : elapsed < 105 ? 6000 : 10000;
    vastHealthTimer = setTimeout(check, delayMs);
  };

  const check = async () => {
    if (stopped) return;
    const elapsed = Math.max(1, Math.round((Date.now() - vastBootStartedAt) / 1000));
    const st = await probeCloudBridgeReady(cloudUrl, instId);
    if (st && st.stockfish) {
      stopped = true;
      stopVastHealthPoll();
      const sfName = st.stockfish.name || 'Stockfish';
      setVastBanner(`✅ Cloud Engine READY in ${elapsed}s — ${sfName} (${cloudUrl})`);
      connectBridge();
      toast(`☁ ${sfName} ready in ${elapsed}s!`);
      vastBootStartedAt = 0;
      return;
    }
    // Zero Vast.ai API calls here — only check local SSH tunnel & auto-retry transient boot errors
    try {
      const ts = await localApiFetch('/api/vast/tunnel/status');
      const retryable = isTransientSshBootError(ts.last_error) || (!ts.running && !ts.last_error);
      if (ts.last_error && !retryable) {
        stopped = true;
        stopVastHealthPoll();
        setVastBanner(`❌ SSH tunnel error: ${ts.last_error}`, true);
        return;
      }
      if (!ts.running) {
        if (elapsed >= 180) {
          stopped = true;
          stopVastHealthPoll();
          setVastBanner(`❌ Cloud SSH did not become ready after ${elapsed}s${ts.last_error ? `: ${ts.last_error}` : ''}`, true);
          return;
        }
        statusPrefix = `⏳ Instance #${instId || ''} booting SSH & engines (auto-retrying)…`;
        const target = instMeta || activeVastInstanceMeta;
        const retryGapMs = elapsed < 45 ? 4500 : 7500;
        if (target && target.ssh_host && target.ssh_port && Date.now() - lastReconnectAt >= retryGapMs) {
          lastReconnectAt = Date.now();
          await localApiFetch('/api/vast/tunnel/connect', {
            method: 'POST',
            body: JSON.stringify({
              ssh_host: target.ssh_host,
              ssh_port: target.ssh_port,
              instance_id: target.id,
              local_port: 8788,
            }),
          }).catch(() => {});
        }
        scheduleNext(elapsed);
        return;
      }
      statusPrefix = `⏳ Tunnel open → waiting for cloud Stockfish on ${cloudUrl}…`;
    } catch {}
    scheduleNext(elapsed);
  };
  check();
}

async function localApiFetch(path, opts = {}) {
  const res = await fetch(`${localBaseUrl()}${path}`, {
    headers: { 'Content-Type': 'application/json', ...authHeaders(), ...(opts.headers || {}) },
    ...opts,
  });
  if (!res.ok) {
    const txt = await res.text().catch(() => '');
    throw new Error(txt || `HTTP ${res.status}`);
  }
  return res.json();
}

function setVastBanner(msg, isError = false, showStopBtn = false) {
  const el = $('vastBanner');
  if (!el) return;
  if (!msg) { el.hidden = true; el.textContent = ''; return; }
  el.hidden = false;
  el.style.borderColor = isError ? '#e06c7588' : '#3b82f666';
  if (showStopBtn) {
    const existingText = el.querySelector('#vastBannerMsg');
    if (existingText && el.querySelector('#vastStopWaitBtn')) {
      existingText.textContent = msg;
      return;
    }
    el.innerHTML = `<span id="vastBannerMsg" style="margin-right:10px">${escHtml(msg)}</span><button type="button" class="mini-btn" id="vastStopWaitBtn" style="float:right;padding:1px 7px;font-size:11px">Stop Waiting</button>`;
    const btn = $('vastStopWaitBtn');
    if (btn) {
      btn.onclick = () => {
        stopAllVastBootTimers();
        setVastBanner('Stopped waiting. You can Connect or Destroy this instance from My Instances.');
      };
    }
  } else {
    el.textContent = msg;
  }
}

function setConnTab(t) {
  for (const b of document.querySelectorAll('[data-conntab]')) {
    b.classList.toggle('active', b.dataset.conntab === t);
  }
  $('connTabMarket').hidden = t !== 'market';
  $('connTabInstances').hidden = t !== 'instances';
  $('connTabSsh').hidden = t !== 'ssh';
  if ($('connSubmitBtn')) $('connSubmitBtn').hidden = t !== 'ssh';
  if (t === 'market' && vastKeyConfigured) loadVastOffers();
  if (t === 'instances' && vastKeyConfigured) loadVastInstances();
}

for (const btn of document.querySelectorAll('[data-conntab]')) {
  btn.onclick = () => setConnTab(btn.dataset.conntab);
}

async function loadVastConfig() {
  try {
    const data = await localApiFetch('/api/vast/config');
    vastKeyConfigured = Boolean(data.configured);
    TalonRentals.showChoice(data.on_close);
    TalonRentals.setSilence(data.silence_minutes);
    if ($('vastKeyStatus')) {
      $('vastKeyStatus').innerHTML = data.configured
        ? `Saved (${escHtml(data.masked_key || '••••')}) in <code>data/.vast_api_key</code>`
        : 'Stored locally in <code>data/.vast_api_key</code> (never uploaded or committed)';
    }
    if (Array.isArray(data.pending_cleanup) && data.pending_cleanup.length) {
      const ids = data.pending_cleanup.map(x => `#${x.id}`).join(', ');
      setVastBanner(`⚠ Cloud cleanup pending for Vast.ai ${ids} — retry Destroy in My Instances to ensure billing stops.`, true);
    }
    if ($('vastDisconnectTunnelBtn')) {
      $('vastDisconnectTunnelBtn').hidden = !data.tunnel?.running;
    }
    if (data.tunnel?.running) {
      const cUrl = `http://127.0.0.1:${data.tunnel.local_port || 8788}`;
      const st = await probeCloudBridgeReady(cUrl, data.tunnel.instance_id);
      if (st && st.stockfish) {
        setVastBanner(`✅ Cloud Engine READY — ${st.stockfish.name || 'Stockfish'} via root@${data.tunnel.ssh_host}:${data.tunnel.ssh_port}`);
      } else {
        setVastBanner(`⏳ SSH tunnel active (root@${data.tunnel.ssh_host}:${data.tunnel.ssh_port}) — waiting for cloud Stockfish…`);
      }
    }
    return data;
  } catch {
    return null;
  }
}

async function connectToVastInstance(inst) {
  if (!inst.ssh_host || !inst.ssh_port) {
    toast('Waiting for SSH endpoint from Vast.ai…');
    return;
  }
  if (!vastBootStartedAt) vastBootStartedAt = Date.now();
  setVastBanner(`Opening background SSH tunnel to #${inst.id} (${inst.ssh_host}:${inst.ssh_port})…`);
  try {
    const res = await localApiFetch('/api/vast/tunnel/connect', {
      method: 'POST',
      body: JSON.stringify({
        ssh_host: inst.ssh_host,
        ssh_port: inst.ssh_port,
        instance_id: inst.id,
        local_port: 8788,
      }),
    });
    stopBridgeAt(localBaseUrl());
    cfg.cloudUrl = res.local_url || 'http://127.0.0.1:8788';
    cfg.engineSource = 'cloud';
    writeJSON(STORAGE_CFG, cfg);
    activeVastInstanceMeta = { ...inst, tunneled: true };
    window._cloudViewOpen = true;
    updateCloudInstanceBar();
    syncEngineSourceUi();
    startCloudHealthPoll(cfg.cloudUrl, inst.id, inst);
    if ($('vastDisconnectTunnelBtn')) $('vastDisconnectTunnelBtn').hidden = false;
  } catch (err) {
    setVastBanner(`SSH tunnel error: ${err.message}`, true);
    activeVastInstanceMeta = null;
    updateCloudInstanceBar();
    localApiFetch('/api/vast/tunnel/disconnect', { method: 'POST' }).catch(() => {});
    loadVastInstances();
  }
}

function pollUntilInstanceRunning(contractId) {
  stopVastPollTimers();
  vastBootStartedAt = Date.now();
  let stopped = false;
  let lastStatusText = `Provisioning instance #${contractId}… (you can keep analyzing locally)`;

  const renderTick = () => {
    const elapsed = Math.max(0, Math.round((Date.now() - vastBootStartedAt) / 1000));
    setVastBanner(`⏳ ${lastStatusText} (${elapsed}s)`, false, true);
  };
  renderTick();
  vastPollTickTimer = setInterval(renderTick, 1000);

  const scheduleNext = (elapsed) => {
    if (stopped) return;
    // Stepped backoff: 6s (0-60s) -> 10s (60-120s) -> 15s (120-300s) to avoid Vast.ai 429 rate limits
    const delayMs = elapsed < 60 ? 6000 : elapsed < 120 ? 10000 : 15000;
    vastPollTimer = setTimeout(pollOnce, delayMs);
  };

  const pollOnce = async () => {
    if (stopped) return;
    const elapsed = Math.max(1, Math.round((Date.now() - vastBootStartedAt) / 1000));
    if (elapsed >= 300) {
      stopped = true;
      stopVastPollTimers();
      setVastBanner(`Timed out waiting for #${contractId} (${elapsed}s). Check My Instances to Connect or Destroy.`, true);
      return;
    }
    try {
      const data = await localApiFetch('/api/vast/instances');
      const inst = (data.instances || []).find(x => x.id === contractId);
      if (!inst) {
        scheduleNext(elapsed);
        return;
      }
      const st = (inst.actual_status || inst.intended_status || 'loading').toLowerCase();
      const rawMsg = (inst.status_msg || '').replace(/\s+/g, ' ').trim();
      const shortMsg = rawMsg ? ` — ${rawMsg.length > 75 ? rawMsg.slice(0, 72) + '…' : rawMsg}` : '';
      lastStatusText = `Instance #${contractId}: ${st} · ${inst.gpu_name}, ${Math.round(inst.cpu_cores_effective)} CPUs${shortMsg}`;
      renderTick();
      if (st === 'running' && inst.ssh_host && inst.ssh_port) {
        stopped = true;
        stopVastPollTimers();
        await connectToVastInstance(inst);
        loadVastInstances();
        return;
      }
    } catch {
      // Silently ignore transient 429 / network hiccups and retry on next stepped backoff tick
    }
    scheduleNext(elapsed);
  };
  scheduleNext(0);
}

let activeVastInstanceMeta = null; // { id, gpu_name, dph_total, geolocation, ssh_host, ssh_port }

function updateCloudInstanceBar() {
  const bar = $('cloudInstanceBar');
  if (!bar) return;
  const show = Boolean(activeVastInstanceMeta && (isCloudMode() || activeVastInstanceMeta.tunneled));
  bar.hidden = !show;
  if (!show) return;
  const m = activeVastInstanceMeta;
  const price = typeof m.dph_total === 'number' ? `$${m.dph_total.toFixed(3)}/hr` : '';
  const loc = m.geolocation ? ` · ${m.geolocation}` : '';
  if ($('cloudInstInfo')) {
    $('cloudInstInfo').textContent = `☁ Vast #${m.id} · ${m.gpu_name || 'Cloud'} · ${price}${loc}`;
  }
}

function estimateVastBootSeconds(o) {
  const down = Math.max(40, Number(o.inet_down) || 250);
  const disk = Math.max(80, Number(o.disk_bw) || 500);
  const geo = String(o.geolocation || '').toLowerCase();
  // ghcr.io CDN is fastest in US East/Midwest (e.g. Ohio, Virginia, Illinois, Texas, NY)
  let regionFactor = 1.45;
  if (/(ohio|virginia|illinois|texas|new york|pennsylvania|georgia|new jersey|north carolina|michigan|indiana|us\b|united states)/.test(geo)) {
    regionFactor = /(ohio|virginia|illinois|indiana|pennsylvania|new york|new jersey|michigan)/.test(geo) ? 0.95 : 1.1;
  } else if (/(canada|ca\b)/.test(geo)) {
    regionFactor = 1.15;
  } else if (/(germany|netherlands|uk|united kingdom|france|sweden|finland|poland|europe)/.test(geo)) {
    regionFactor = 1.4;
  } else if (/(asia|japan|korea|singapore|taiwan|india|australia)/.test(geo)) {
    regionFactor = 1.75;
  }
  // Calibrated to real ghcr.io Vast.ai boots (Ohio 56s, Texas 50s, Taiwan 72s, NJ 361MB/s disk 169s)
  const pullSecs = (18000 / down) * regionFactor;
  const unpackSecs = 32000 / disk;
  return Math.round(Math.max(35, pullSecs + unpackSecs + 38));
}

function formatBootEstHtml(secs) {
  if (secs <= 55) return `<span class="c-sub boot-fast" title="Estimated first-boot time from ghcr.io">⚡ ~${secs}s boot</span>`;
  if (secs <= 115) return `<span class="c-sub boot-med" title="Estimated first-boot time from ghcr.io">~${(secs / 60).toFixed(1)}m boot</span>`;
  return `<span class="c-sub boot-slow" title="Estimated first-boot time from ghcr.io">~${Math.round(secs / 60)}m boot</span>`;
}

if ($('cloudQuickDisconnectBtn')) {
  $('cloudQuickDisconnectBtn').onclick = async () => {
    stopVastHealthPoll();
    vastBootStartedAt = 0;
    const res = await localApiFetch('/api/vast/tunnel/disconnect', { method: 'POST' }).catch(() => null);
    if (activeVastInstanceMeta) activeVastInstanceMeta.tunneled = false;
    activeVastInstanceMeta = null;
    updateCloudInstanceBar();
    if (isCloudMode()) switchToLocalEngines(true);
    toast(`Disconnected cloud SSH tunnel (switched to Local)${TalonRentals.disconnectNote(res)}`);
  };
}
if ($('cloudQuickStopBtn')) {
  $('cloudQuickStopBtn').onclick = async () => {
    const id = activeVastInstanceMeta?.id;
    if (!id) return;
    try {
      stopVastHealthPoll();
      await localApiFetch('/api/vast/tunnel/disconnect', { method: 'POST' }).catch(() => {});
      await localApiFetch(`/api/vast/instances/${id}/stop`, { method: 'POST' });
      activeVastInstanceMeta = null;
      updateCloudInstanceBar();
      if (isCloudMode()) switchToLocalEngines(true);
      toast(`⏸ Stopped Vast.ai #${id} (saved container, compute billing paused)`);
    } catch (err) {
      toast(`Stop failed: ${err.message}`);
    }
  };
}
if ($('cloudQuickDestroyBtn')) {
  $('cloudQuickDestroyBtn').onclick = async () => {
    const id = activeVastInstanceMeta?.id;
    if (!id) return;
    if (!window.confirm(`Permanently destroy Vast.ai instance #${id}? All billing stops immediately ($0/hr).`)) return;
    try {
      stopVastHealthPoll();
      await localApiFetch('/api/vast/tunnel/disconnect', { method: 'POST' }).catch(() => {});
      await localApiFetch(`/api/vast/instances/${id}`, { method: 'DELETE' });
      activeVastInstanceMeta = null;
      updateCloudInstanceBar();
      if (isCloudMode()) switchToLocalEngines(true);
      toast(`✕ Destroyed Vast.ai #${id} ($0/hr)`);
    } catch (err) {
      toast(`Destroy failed: ${err.message}`);
    }
  };
}

async function loadVastOffers() {
  const tbody = $('vastOffersBody');
  if (!tbody) return;
  if (!vastKeyConfigured) {
    tbody.innerHTML = '<tr><td colspan="8" style="color:var(--muted);padding:14px;text-align:center">Paste your Vast.ai API key in the <b>API Key &amp; Manual SSH</b> tab first.</td></tr>';
    return;
  }
  tbody.innerHTML = '<tr><td colspan="8" style="color:var(--muted);padding:14px;text-align:center">Querying Vast.ai marketplace…</td></tr>';
  try {
    const data = await localApiFetch('/api/vast/offers', {
      method: 'POST',
      body: JSON.stringify({
        min_cpus: Number($('vastMinCpus')?.value) || 16,
        max_dph: Number($('vastMaxDph')?.value) || 0.80,
        min_down_mbps: Number($('vastMinDown')?.value) || 0,
        min_disk_bw: Number($('vastMinDisk')?.value) || 0,
        verified_only: Boolean($('vastVerified')?.checked),
        sort_by: $('vastSortBy')?.value || 'best',
        limit: 60,
      }),
    });
    const offers = data.offers || [];
    if (!offers.length) {
      tbody.innerHTML = '<tr><td colspan="8" style="color:var(--muted);padding:14px;text-align:center">No offers match these filters. Try raising Max $/hr or lowering Min Down/Disk.</td></tr>';
      return;
    }
    const frag = document.createDocumentFragment();
    for (const o of offers) {
      const tr = document.createElement('tr');
      const downStr = o.inet_down >= 1000 ? `${(o.inet_down / 1000).toFixed(1)} Gbps` : `${Math.round(o.inet_down)} Mbps`;
      const diskStr = o.disk_bw >= 1000 ? `${(o.disk_bw / 1000).toFixed(1)} GB/s` : `${Math.round(o.disk_bw)} MB/s`;
      const threadsStr = o.cpu_cores ? `${Math.round(o.cpu_cores_effective)}/${o.cpu_cores}` : `${Math.round(o.cpu_cores_effective)}`;
      const bootSecs = estimateVastBootSeconds(o);
      const paretoBadge = o.pareto ? ' <span class="st-pill running" title="Pareto-optimal on Speed, Cost, Closeness &amp; Boot Speed">★ Pareto</span>' : '';
      tr.innerHTML = `
        <td><b>${escHtml(o.cpu_name)}</b>${paretoBadge}<span class="c-sub">${escHtml(o.gpu_name)} · ${Math.round(o.cpu_ram_gb)} GB RAM</span></td>
        <td>${escHtml(o.geolocation)}${formatBootEstHtml(bootSecs)}</td>
        <td style="text-align:right;font-weight:650" title="≈ ${o.ducats_per_min.toFixed(3)} ChessBase Ducats/min">$${o.dph_total.toFixed(3)}</td>
        <td style="text-align:right;color:var(--win);font-weight:600">${o.est_sf_min}–${o.est_sf_max}</td>
        <td style="text-align:right">${escHtml(threadsStr)}</td>
        <td style="text-align:right">${escHtml(downStr)}<span class="c-sub">${escHtml(diskStr)}</span></td>
        <td style="text-align:right">${o.reliability.toFixed(1)}%</td>
        <td style="text-align:right"><button type="button" class="primary-sm vast-rent-btn">▶ Launch</button></td>
      `;
      tr.querySelector('.vast-rent-btn').onclick = async () => {
        if (!confirm(`Launch Vast.ai box #${o.id}?\n\n${o.cpu_name} (${Math.round(o.cpu_cores_effective)} CPUs) · ${o.gpu_name}\nCost: $${o.dph_total.toFixed(3)}/hr\n\n${TalonRentals.launchNote()}`)) return;
        try {
          setVastBanner(`Renting offer #${o.id} ($${o.dph_total.toFixed(3)}/hr · ${o.cpu_name})…`);
          const res = await localApiFetch('/api/vast/rent', {
            method: 'POST',
            body: JSON.stringify({ offer_id: o.id, disk_gb: 8.0, auto_shutdown_minutes: 60 }),
          });
          const cid = res.new_contract;
          toast(`Launched Vast.ai instance #${cid || ''}!`);
          setConnTab('instances');
          if (cid) pollUntilInstanceRunning(cid);
          else loadVastInstances();
        } catch (err) {
          setVastBanner(`Launch failed: ${err.message}`, true);
        }
      };
      frag.append(tr);
    }
    tbody.replaceChildren(frag);
  } catch (err) {
    tbody.innerHTML = `<tr><td colspan="8" style="color:var(--danger);padding:14px;text-align:center">${escHtml(err.message)}</td></tr>`;
  }
}

function clearActiveVastIfMatching(instId = null) {
  if (instId !== null && activeVastInstanceMeta && activeVastInstanceMeta.id !== instId) return;
  stopAllVastBootTimers();
  activeVastInstanceMeta = null;
  updateCloudInstanceBar();
  if ($('vastDisconnectTunnelBtn')) $('vastDisconnectTunnelBtn').hidden = true;
  if (isCloudMode()) switchToLocalEngines(true);
}

async function loadVastInstances() {
  const tbody = $('vastInstancesBody');
  if (!tbody) return;
  if (!vastKeyConfigured) {
    tbody.innerHTML = '<tr><td colspan="6" style="color:var(--muted);padding:14px;text-align:center">Paste your Vast.ai API key in <b>API Key &amp; Manual SSH</b> first.</td></tr>';
    return;
  }
  try {
    const data = await localApiFetch('/api/vast/instances');
    const list = data.instances || [];
    TalonRentals.ended(data.ended);
    if ($('vastInstCount')) $('vastInstCount').textContent = String(list.length);
    if ($('vastDisconnectTunnelBtn')) $('vastDisconnectTunnelBtn').hidden = !data.tunnel?.running;
    if (Array.isArray(data.pending_cleanup) && data.pending_cleanup.length) {
      const details = data.pending_cleanup
        .map(x => `#${x.id}${x.last_error ? ` (${x.last_error})` : ''}`)
        .join('; ');
      setVastBanner(`⚠ Failed cloud cleanup still tracked: ${details}. Click Destroy to retry.`, true);
    }
    // Sync active cloud state: if the previously tracked instance no longer exists or stopped, clear it immediately!
    if (activeVastInstanceMeta) {
      const live = list.find(x => x.id === activeVastInstanceMeta.id);
      const liveSt = live ? (live.actual_status || live.intended_status || '').toLowerCase() : '';
      if (!live || liveSt === 'exited' || liveSt === 'stopped') {
        clearActiveVastIfMatching(activeVastInstanceMeta.id);
        setVastBanner('');
      }
    }
    if (!list.length) {
      if (data.tunnel?.running) {
        await localApiFetch('/api/vast/tunnel/disconnect', { method: 'POST' }).catch(() => {});
        if ($('vastDisconnectTunnelBtn')) $('vastDisconnectTunnelBtn').hidden = true;
      }
      if (activeVastInstanceMeta) clearActiveVastIfMatching(null);
      tbody.innerHTML = '<tr><td colspan="6" style="color:var(--muted);padding:14px;text-align:center">No active or resting Vast.ai instances. Launch one from the Marketplace tab!</td></tr>';
      return;
    }
    const frag = document.createDocumentFragment();
    for (const inst of list) {
      const st = (inst.actual_status || inst.intended_status || 'unknown').toLowerCase();
      const stClass = st === 'running' ? 'running' : (st === 'loading' || st === 'created' ? 'loading' : '');
      const isTunneled = data.tunnel?.running && data.tunnel?.instance_id === inst.id;
      if (isTunneled) {
        activeVastInstanceMeta = { ...inst, tunneled: true };
        updateCloudInstanceBar();
      }
      const tr = document.createElement('tr');
      tr.innerHTML = `
        <td>#${inst.id}</td>
        <td><span class="st-pill ${stClass}">${escHtml(st)}</span>${isTunneled ? ' <span class="st-pill running">tunneled</span>' : ''}</td>
        <td><b>${escHtml(inst.gpu_name)}</b><span class="c-sub">${Math.round(inst.cpu_cores_effective)} CPUs · ${Math.round(inst.cpu_ram > 1024 ? inst.cpu_ram / 1024 : inst.cpu_ram)} GB RAM</span></td>
        <td style="text-align:right;font-weight:650">$${(inst.dph_total || 0).toFixed(3)}</td>
        <td style="font-family:Menlo,monospace;font-size:11px">${inst.ssh_host ? escHtml(`${inst.ssh_host}:${inst.ssh_port}`) : '—'}</td>
        <td style="text-align:right;white-space:nowrap">
          ${st === 'running' ? '<button type="button" class="primary-sm vi-conn">🔗 Connect</button> <button type="button" class="outline-btn vi-stop">⏸ Stop</button>' : '<button type="button" class="primary-sm vi-start">▶ Start</button>'}
          <button type="button" class="outline-btn danger-btn vi-del" title="Destroy instance to stop all billing">✕ Destroy</button>
        </td>
      `;
      if (data.left_on?.includes(inst.id)) TalonRentals.markLeftOn(tr, inst.id);
      tr.querySelector('.vi-conn')?.addEventListener('click', () => connectToVastInstance(inst));
      tr.querySelector('.vi-start')?.addEventListener('click', async () => {
        try {
          await localApiFetch(`/api/vast/instances/${inst.id}/start`, { method: 'POST' });
          toast(`Starting #${inst.id}…`);
          pollUntilInstanceRunning(inst.id);
        } catch (err) { setVastBanner(err.message, true); }
      });
      tr.querySelector('.vi-stop')?.addEventListener('click', async () => {
        try {
          if (activeVastInstanceMeta?.id === inst.id || data.tunnel?.instance_id === inst.id) {
            await localApiFetch('/api/vast/tunnel/disconnect', { method: 'POST' }).catch(() => {});
            clearActiveVastIfMatching(inst.id);
            setVastBanner('');
          }
          await localApiFetch(`/api/vast/instances/${inst.id}/stop`, { method: 'POST' });
          toast(`Stopped #${inst.id}`);
          loadVastInstances();
        } catch (err) { setVastBanner(err.message, true); }
      });
      tr.querySelector('.vi-del')?.addEventListener('click', async () => {
        if (!confirm(`Destroy Vast.ai instance #${inst.id}? This stops all billing immediately.`)) return;
        try {
          await localApiFetch(`/api/vast/instances/${inst.id}`, { method: 'DELETE' });
          if (activeVastInstanceMeta?.id === inst.id || data.tunnel?.instance_id === inst.id) {
            await localApiFetch('/api/vast/tunnel/disconnect', { method: 'POST' }).catch(() => {});
            clearActiveVastIfMatching(inst.id);
            setVastBanner('');
          }
          toast(`Destroyed #${inst.id} ($0/hr)`);
          loadVastInstances();
        } catch (err) {
          setVastBanner(`Destroy #${inst.id} failed (still tracked): ${err.message}`, true);
        }
      });
      frag.append(tr);
    }
    tbody.replaceChildren(frag);
  } catch (err) {
    tbody.innerHTML = `<tr><td colspan="6" style="color:var(--danger);padding:14px;text-align:center">${escHtml(err.message)}</td></tr>`;
  }
}

$('vastSaveKeyBtn')?.addEventListener('click', async () => {
  const key = $('vastApiKeyInput').value.trim();
  try {
    const res = await localApiFetch('/api/vast/config', {
      method: 'POST',
      body: JSON.stringify({ api_key: key }),
    });
    vastKeyConfigured = Boolean(res.configured);
    $('vastApiKeyInput').value = '';
    await loadVastConfig();
    toast(vastKeyConfigured ? 'Saved Vast.ai API key locally!' : 'Cleared Vast.ai API key');
    if (vastKeyConfigured) setConnTab('market');
  } catch (err) {
    setVastBanner(`Failed to save API key: ${err.message}`, true);
  }
});

$('vastRefreshOffersBtn')?.addEventListener('click', loadVastOffers);
$('vastSortBy')?.addEventListener('change', loadVastOffers);
document.querySelectorAll('.vast-preset-btn').forEach(btn => {
  btn.addEventListener('click', () => {
    const presets = {
      budget:   { sort: 'best',  cpus: 16,  dph: 0.50, down: 500, disk: 1000, verified: true },
      balanced: { sort: 'best',  cpus: 16,  dph: 0.80, down: 500, disk: 1000, verified: true },
      fast:     { sort: 'speed', cpus: 64,  dph: 1.60, down: 500, disk: 1000, verified: true },
      mega:     { sort: 'speed', cpus: 128, dph: 3.00, down: 500, disk: 1000, verified: true },
    };
    const p = presets[btn.dataset.preset];
    if (!p) return;
    document.querySelectorAll('.vast-preset-btn').forEach(b => b.classList.toggle('active', b === btn));
    if ($('vastSortBy')) $('vastSortBy').value = p.sort;
    if ($('vastMinCpus')) $('vastMinCpus').value = p.cpus;
    if ($('vastMaxDph')) $('vastMaxDph').value = p.dph.toFixed(2);
    if ($('vastMinDown')) $('vastMinDown').value = p.down;
    if ($('vastMinDisk')) $('vastMinDisk').value = p.disk;
    if ($('vastVerified')) $('vastVerified').checked = p.verified;
    loadVastOffers();
  });
});
$('vastRefreshInstBtn')?.addEventListener('click', loadVastInstances);
$('vastDisconnectTunnelBtn')?.addEventListener('click', async () => {
  stopVastHealthPoll();
  vastBootStartedAt = 0;
  const res = await localApiFetch('/api/vast/tunnel/disconnect', { method: 'POST' }).catch(() => null);
  $('vastDisconnectTunnelBtn').hidden = true;
  setVastBanner('');
  toast(`Disconnected background SSH tunnel${TalonRentals.disconnectNote(res)}`);
  loadVastInstances();
});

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
  $('cloudTimerChip').onclick = async () => {
    $('bridgeUrlInput').value = cfg.cloudUrl || cfg.bridgeUrl || 'http://127.0.0.1:8788';
    $('bridgeTokenInput').value = cfg.bridgeToken || '';
    await loadVastConfig();
    setConnTab('ssh');
    $('connDialog').showModal();
  };
}

$('connBtn').onclick = async () => {
  $('bridgeUrlInput').value = cfg.cloudUrl || cfg.bridgeUrl || 'http://127.0.0.1:8788';
  $('bridgeTokenInput').value = cfg.bridgeToken || '';
  const data = await loadVastConfig();
  setConnTab(data?.configured ? 'market' : 'ssh');
  $('connDialog').showModal();
  if (data?.configured) loadVastInstances();
};
$('connForm').onsubmit = e => {
  e.preventDefault();
  const entered = $('bridgeUrlInput').value.trim();
  cfg.bridgeUrl = entered;
  if (entered) {
    cfg.cloudUrl = entered;
    cfg.engineSource = 'cloud';
    window._cloudViewOpen = true;
  } else {
    cfg.engineSource = 'local';
    window._cloudViewOpen = false;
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
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z' && !e.target.matches('input, textarea, select')) {
    e.preventDefault();
    if (e.shiftKey) redoStudy();
    else undoStudy();
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'y' && !e.target.matches('input, textarea, select')) {
    if ($('databasesView').hidden && cursor > 0) {
      e.preventDefault();
      pushUndoState();
      const kept = study.deleteLine(cursor);
      if (kept) {
        cursor = kept.length;
        rebuildPosition();
        markBoardDirty(true);
        saveLocalStudy();
        renderAll();
        scheduleAnalyze();
        toast('Deleted variation (Ctrl+Y)');
      }
    }
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c') {
    if ($('databasesView').hidden && !e.target.matches('input, textarea, select') && !window.getSelection()?.toString()) {
      e.preventDefault();
      const pgn = buildRichPgnDocument(activeGameHeaders);
      copyText(pgn, 'Copied PGN to clipboard');
      return;
    }
  }
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
    e.preventDefault();
    if (e.repeat) return;
    if (e.shiftKey) openSaveDialog();
    else quickSaveMyWork();
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') {
    e.preventDefault();
    openFilterDialog();
    return;
  }
  if (!$('databasesView').hidden) {
    if (e.target.matches('input, textarea, select')) return;
    const isFullDb = $('databasesView').classList.contains('db-opened');
    const moveTableSelection = (tbodyId, delta) => {
      const tb = $(tbodyId);
      if (!tb) return;
      const rows = [...tb.querySelectorAll('tr')].filter(r => r.children.length > 1);
      if (!rows.length) return;
      const curIdx = rows.findIndex(r => r.classList.contains('active-row'));
      const nextIdx = curIdx < 0 ? (delta > 0 ? 0 : rows.length - 1) : Math.max(0, Math.min(rows.length - 1, curIdx + delta));
      const target = rows[nextIdx];
      if (target) {
        target.click();
        target.scrollIntoView({ block: 'nearest' });
      }
    };
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      moveTableSelection((isFullDb || dbmFocusPane === 'games') ? 'dbmPreviewGames' : 'dbmDbList', 1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      moveTableSelection((isFullDb || dbmFocusPane === 'games') ? 'dbmPreviewGames' : 'dbmDbList', -1);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (isFullDb || dbmFocusPane === 'games') {
        const activeGameRow = $('dbmPreviewGames')?.querySelector('tr.active-row');
        if (activeGameRow) activeGameRow.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
        else $('dbmLoadSelectedBtn')?.click();
      } else {
        const activeDbRow = $('dbmDbList')?.querySelector('tr.active-row');
        if (activeDbRow && activeDbRow._onOpen) activeDbRow._onOpen();
      }
    } else if (e.key === 'Delete' && !isFullDb && dbmActiveSource !== 'trash' && dbmActiveSource !== 'recent-games' && !document.querySelector('dialog[open]')) {
      const cardKeys = [...homeSelectedCardKeys];
      const checkedKeys = [...dbmSelectedDbs];
      let targets = [];
      if (cardKeys.length) {
        targets = cardKeys;
      } else if (checkedKeys.length) {
        targets = checkedKeys;
      } else {
        const activeDbRow = $('dbmDbList')?.querySelector('tr.active-row');
        const rowKey = activeDbRow?.querySelector('.db-select-check')?.dataset.dbKey;
        if (rowKey) targets = [rowKey];
      }
      if (targets.length) {
        e.preventDefault();
        trashDatabases(targets);
      }
    } else if (e.key === 'Escape' && !isFullDb && homeSelectedCardKeys.size > 0) {
      e.preventDefault();
      homeSelectedCardKeys.clear();
      for (const c of document.querySelectorAll('.home-db-card.is-selected')) c.classList.remove('is-selected');
      for (const b of document.querySelectorAll('.home-bulk-bar')) b.hidden = true;
    } else if ((e.key === 'Escape' || e.key === 'Backspace') && isFullDb) {
      e.preventDefault();
      closeDatabaseFullView();
    } else if (e.key === 'ArrowLeft') { e.preventDefault(); stepMiniGame(-1); }
    else if (e.key === 'ArrowRight') { e.preventDefault(); stepMiniGame(1); }
    else if (e.key === 'Home') { e.preventDefault(); stepMiniGame('home'); }
    else if (e.key === 'End') { e.preventDefault(); stepMiniGame('end'); }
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
  if (e.key === 'Escape' && sandboxMode) {
    e.preventDefault();
    exitSandboxMode();
    return;
  }
  if (e.key === 'ArrowLeft') {
    e.preventDefault();
    go(cursor - 1);
  }
  else if (e.key === 'ArrowRight') {
    e.preventDefault();
    if (!showVarPopup()) {
      go(cursor + 1);
    }
  }
  else if (e.key === 'Home') { e.preventDefault(); go(0); }
  else if (e.key === 'End') { e.preventDefault(); go(study.line.length); }
  else if (e.key === ']') {
    e.preventDefault();
    truncateAfterCurrentKeepRef();
  }
  else if (e.key === ' ' && !e.ctrlKey && !e.metaKey && !e.altKey) {
    e.preventDefault();
    const topMove = engineLines.stockfish?.[1]?.pv?.[0] || engineLines.lc0?.[1]?.pv?.[0];
    if (topMove) playMove(topMove);
    else toast('Start engine to play top move with Space');
  }
  else if ((e.ctrlKey || e.metaKey) && e.key === 'PageUp') {
    e.preventDefault();
    loadAdjacentDbGame(-1);
  }
  else if ((e.ctrlKey || e.metaKey) && e.key === 'PageDown') {
    e.preventDefault();
    loadAdjacentDbGame(1);
  }
  else if ((e.ctrlKey || e.metaKey) && e.altKey && (e.key === '0' || e.code === 'Digit0')) {
    e.preventDefault();
    if (chess.inCheck()) {
      toast('Cannot insert null move while in check');
    } else {
      playMove('--');
      toast('Inserted null move (--)');
    }
  }
  else if (e.key.toLowerCase() === 'x' && !e.ctrlKey && !e.metaKey && !e.altKey) {
    e.preventDefault();
    toggleThreatMode();
  }
  else if (e.altKey && e.key === 'ArrowUp') {
    e.preventDefault();
    pushUndoState();
    if (study.promoteOne(cursor)) { markBoardDirty(true); saveLocalStudy(); renderNotation(); toast('Promoted variation'); }
  }
  else if (e.shiftKey && e.key === 'Delete') {
    e.preventDefault();
    pushUndoState();
    const kept = study.deleteLine(cursor);
    if (kept) {
      cursor = kept.length;
      rebuildPosition();
      markBoardDirty(true);
      saveLocalStudy();
      renderAll();
      scheduleAnalyze();
      toast('Deleted variation');
    }
  }
  else if ((e.ctrlKey || e.metaKey) && ['1', '2', '3', '4', '5', '6'].includes(e.key)) {
    e.preventDefault();
    const nagMap = { '1': '!', '2': '?', '3': '!!', '4': '??', '5': '!?', '6': '?!' };
    const node = currentNode();
    if (node) {
      pushUndoState();
      const sym = nagMap[e.key];
      node.nag = node.nag === sym ? '' : sym;
      markBoardDirty(true);
      saveLocalStudy();
      renderNotation();
    }
  }
  else if (e.key.toLowerCase() === 'f') { flipped = !flipped; renderBoard(); }
  else if (e.key.toLowerCase() === 'c' && currentNode()) { e.preventDefault(); $('commentInput').focus(); }
});

// --- Ctrl+V Paste PGN / FEN onto Board (asks Merge vs Replace if board already has moves) ---
let pendingPastePgn = '';
function looksLikeFen(text) {
  const line = (text || '').trim();
  if (!line || line.includes('\n')) return false;
  const parts = line.split(/\s+/);
  return parts.length >= 2 && parts[0].split('/').length === 8;
}

if ($('pasteCancelBtn')) $('pasteCancelBtn').onclick = () => { pendingPastePgn = ''; $('pasteChoiceDialog').close(); };
if ($('pasteReplaceBtn')) $('pasteReplaceBtn').onclick = () => {
  const txt = pendingPastePgn;
  pendingPastePgn = '';
  $('pasteChoiceDialog').close();
  if (!txt) return;
  try {
    importPgnText(txt, '');
    markBoardDirty(true);
    toast('Replaced board with pasted PGN');
  } catch (err) { toast(`Paste failed: ${err.message}`); }
};
if ($('pasteMergeBtn')) $('pasteMergeBtn').onclick = () => {
  const txt = pendingPastePgn;
  pendingPastePgn = '';
  $('pasteChoiceDialog').close();
  if (!txt) return;
  try {
    mergeGamesIntoCurrentStudy([{ pgn: txt, meta: null }]);
  } catch (err) { toast(`Merge failed: ${err.message}`); }
};

function handlePastedPgnText(rawText) {
  const text = (rawText || '').trim();
  if (!text) return;
  if (looksLikeFen(text)) {
    try {
      importPgnText('', text);
      markBoardDirty(true);
      toast('Loaded FEN from clipboard');
    } catch (err) { toast(`Invalid FEN: ${err.message}`); }
    return;
  }
  if (study.line.length > 0) {
    pendingPastePgn = text;
    $('pasteChoiceDialog').showModal();
  } else {
    try {
      importPgnText(text, '');
      markBoardDirty(true);
      toast('Pasted PGN onto board');
    } catch (err) { toast(`Could not parse clipboard PGN: ${err.message}`); }
  }
}

let draggedMultiGameEntries = null;
let copiedGamesPgnBuffer = '';

async function appendGameEntriesToMyWorkDb(targetPath, entries) {
  if (!targetPath || !entries || !entries.length) return;
  try {
    const pgns = [];
    for (const item of entries) {
      const p = await item.loadPgn();
      if (p && p.trim()) pgns.push(p.trim());
    }
    if (!pgns.length) { toast('No valid PGNs to append'); return; }
    const combined = pgns.join('\n\n') + '\n';
    await bridgeFetch('/api/mywork/append', {
      method: 'POST',
      body: JSON.stringify({ path: targetPath, pgn: combined }),
    });
    invalidateMyWorkCache(targetPath);
    if (dbmCurrentMyWorkPath === targetPath && !$('databasesView').hidden) {
      await loadMyWorkDatabasePreview(targetPath, true, true);
    } else if (!$('databasesView').hidden) {
      loadDatabasesWindow();
    }
    loadMyWorkTree();
    toast(`✓ Appended ${pgns.length} game${pgns.length === 1 ? '' : 's'} to ${targetPath}`);
  } catch (err) {
    toast(`Append failed: ${err.message}`);
  }
}

async function copySelectedGamesToClipboard() {
  const inDbView = !$('databasesView').hidden;
  let entries = [];
  if (inDbView && dbmCheckedGames.size > 0) {
    entries = [...dbmCheckedGames.values()];
  } else if (!inDbView && dbSelectedGames.size > 0) {
    entries = [...dbSelectedGames.values()].map(g => ({
      g,
      loadPgn: async () => g.pgn || (g._myworkPath ? fetchSingleMyWorkGamePgn(g._myworkPath, g._myworkGameIndex) : (await bridgeFetch(`/api/db/game/${g.id}`)).pgn),
    }));
  }
  if (!entries.length) return false;
  try {
    const pgns = [];
    for (const item of entries) {
      const p = await item.loadPgn();
      if (p && p.trim()) pgns.push(p.trim());
    }
    if (!pgns.length) return false;
    copiedGamesPgnBuffer = pgns.join('\n\n') + '\n';
    try { await navigator.clipboard.writeText(copiedGamesPgnBuffer); } catch {}
    toast(`📋 Copied ${pgns.length} game${pgns.length === 1 ? '' : 's'} — press Ctrl+V in any MyWork DB to append`);
    return true;
  } catch (err) {
    toast(`Copy failed: ${err.message}`);
    return false;
  }
}

function clearBoxSelection(mode) {
  const isDbm = mode === 'dbm';
  (isDbm ? dbmCheckedGames : dbSelectedGames).clear();
  for (const r of document.querySelectorAll(isDbm ? '#dbmPreviewGames tr' : '#matchingGames tbody tr')) {
    const cb = r.querySelector('.row-check');
    if (!cb) continue;
    cb.checked = false;
    r.classList.remove('selected-row');
    r.draggable = false;
  }
  if (isDbm) { dbmBoxSelected = false; updateDbmMergeBtn(); }
  else { boardDbBoxSelected = false; updateDbMergeBtn(); }
}

// ChessBase-style dashed marquee rubber-band box selection for game tables
function wireMarqueeTableSelection(containerEl, mode) {
  if (!containerEl || containerEl.dataset.marqueeWired) return;
  containerEl.dataset.marqueeWired = '1';
  let boxEl = null;
  let startX = 0, startY = 0;
  let active = false;
  let additive = false;
  let suppressClickUntil = 0;

  containerEl.addEventListener('click', e => {
    if (performance.now() < suppressClickUntil) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, true);

  containerEl.addEventListener('pointerdown', e => {
    if (e.button !== 0) return;
    if (e.target.closest('thead, input, button, a, .col-resizer')) return;
    const hitTr = e.target.closest('tr');
    // If starting a drag on an already-checked row, let native HTML5 drag-and-drop move the games to a DB tab!
    if (hitTr && hitTr.classList.contains('selected-row')) return;

    startX = e.clientX;
    startY = e.clientY;
    active = false;
    additive = e.ctrlKey || e.metaKey || e.shiftKey;

    const onMove = ev => {
      const dx = ev.clientX - startX;
      const dy = ev.clientY - startY;
      if (!active && Math.hypot(dx, dy) < 6) return;
      if (!active) {
        active = true;
        document.body.classList.add('marquee-dragging');
        boxEl = document.createElement('div');
        boxEl.className = 'marquee-select-box';
        document.body.append(boxEl);
        if (!additive) clearBoxSelection(mode);
      }
      const left = Math.min(startX, ev.clientX);
      const top = Math.min(startY, ev.clientY);
      const width = Math.abs(ev.clientX - startX);
      const height = Math.abs(ev.clientY - startY);
      boxEl.style.left = `${left}px`;
      boxEl.style.top = `${top}px`;
      boxEl.style.width = `${width}px`;
      boxEl.style.height = `${height}px`;
      const right = left + width;
      const bottom = top + height;

      const rows = containerEl.querySelectorAll('tbody tr:not(.virt-spacer)');
      for (const r of rows) {
        const rect = r.getBoundingClientRect();
        const hit = !(rect.right < left || rect.left > right || rect.bottom < top || rect.top > bottom);
        const cb = r.querySelector('.row-check');
        if (mode === 'dbm' && r._dbmRowInfo) {
          const info = r._dbmRowInfo;
          if (hit) {
            dbmCheckedGames.set(info.rowKey, { g: info.g, loadPgn: info.loadPgn, mwPath: info.mwPath });
            if (cb) cb.checked = true;
            r.classList.add('selected-row');
            r.draggable = true;
          } else if (!additive) {
            dbmCheckedGames.delete(info.rowKey);
            if (cb) cb.checked = false;
            r.classList.remove('selected-row');
            r.draggable = false;
          }
        } else if (mode === 'boardDb' && r._boardDbGame) {
          const g = r._boardDbGame;
          if (hit) {
            dbSelectedGames.set(g.id, g);
            if (cb) cb.checked = true;
            r.classList.add('selected-row');
            r.draggable = true;
          } else if (!additive) {
            dbSelectedGames.delete(g.id);
            if (cb) cb.checked = false;
            r.classList.remove('selected-row');
            r.draggable = false;
          }
        }
      }
      if (mode === 'dbm') updateDbmMergeBtn();
      else updateDbMergeBtn();
    };

    const onUp = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onUp);
      if (active) {
        active = false;
        document.body.classList.remove('marquee-dragging');
        if (boxEl) { boxEl.remove(); boxEl = null; }
        suppressClickUntil = performance.now() + 180;
        const cnt = mode === 'dbm' ? dbmCheckedGames.size : dbSelectedGames.size;
        if (mode === 'dbm') dbmBoxSelected = cnt > 0;
        else boardDbBoxSelected = cnt > 0;
        if (cnt > 0) toast(`Selected ${cnt} game${cnt === 1 ? '' : 's'} (Ctrl+C to copy, or drag onto a DB tab)`);
      }
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onUp);
  });
}

wireMarqueeTableSelection(document.querySelector('.dbm-preview-table-wrap'), 'dbm');
wireMarqueeTableSelection($('matchingGames'), 'boardDb');

document.addEventListener('keydown', e => {
  if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'c') {
    if (e.target && e.target.matches('input, textarea, select')) return;
    const selTxt = window.getSelection?.().toString();
    if (selTxt && selTxt.trim()) return;
    const hasSelected = (!$('databasesView').hidden && dbmCheckedGames.size > 0)
      || ($('databasesView').hidden && dbSelectedGames.size > 0);
    if (hasSelected) {
      e.preventDefault();
      copySelectedGamesToClipboard();
    }
  }
});

document.addEventListener('paste', async e => {
  if (e.target && e.target.matches('input, textarea, select')) return;
  const text = (e.clipboardData?.getData('text') || copiedGamesPgnBuffer || '').trim();
  if (!text) return;
  if (!$('databasesView').hidden) {
    if (!dbmCurrentMyWorkPath) {
      toast('Open or select a MyWork database to paste games into');
      return;
    }
    e.preventDefault();
    try {
      await bridgeFetch('/api/mywork/append', {
        method: 'POST',
        body: JSON.stringify({ path: dbmCurrentMyWorkPath, pgn: text + '\n' }),
      });
      invalidateMyWorkCache(dbmCurrentMyWorkPath);
      if ($('databasesView').classList.contains('db-opened')) {
        await loadMyWorkDatabasePreview(dbmCurrentMyWorkPath, true, true);
      } else {
        loadDatabasesWindow();
      }
      loadMyWorkTree();
      const approx = Math.max(1, (text.match(/\[Event\s+"/g) || []).length);
      toast(`✓ Appended ${approx} game${approx === 1 ? '' : 's'} to ${dbmCurrentMyWorkPath}`);
    } catch (err) {
      toast(`Paste failed: ${err.message}`);
    }
    return;
  }
  e.preventDefault();
  handlePastedPgnText(text);
});

// --- Dark / ChessBase Light Theme Toggle ---
function applyUiTheme(mode) {
  const isLight = mode === 'light';
  document.body.dataset.theme = isLight ? 'light' : 'dark';
  if ($('uiThemeToggle')) {
    $('uiThemeToggle').textContent = isLight ? '🌙 Dark' : '☀ Light';
  }
}
applyUiTheme(cfg.uiTheme || 'dark');
if ($('uiThemeToggle')) {
  $('uiThemeToggle').onclick = () => {
    cfg.uiTheme = (cfg.uiTheme === 'light') ? 'dark' : 'light';
    writeJSON(STORAGE_CFG, cfg);
    applyUiTheme(cfg.uiTheme);
    noteThemeForNextStart();
  };
}

// The desktop app opens its window before this page loads. Tell it about a new theme now, so it
// starts in that theme and never shows a startup picture taken in the old one.
function noteThemeForNextStart() {
  window.ipc?.postMessage('theme-changed:' + (cfg.uiTheme === 'light' ? 'light' : 'dark'));
}

// 1-second local countdown ticker
timerTick = setInterval(() => {
  if (connected && timerState.enabled && typeof timerState.remaining_seconds === 'number' && timerState.remaining_seconds > 0) {
    timerState.remaining_seconds -= 1;
    renderSessionTimer();
  }
}, 1000);

// --- Boot moved to bottom of file so all modules (including compareState) are initialized ---

// ==========================================================================
// Board & Appearance Studio (Themes, Piece Styles, App Palettes & Live Preview)
// ==========================================================================
const BOARD_THEME_CATALOG = [
  { id: 'mahogany', name: 'Mahogany Wood', l: '#e8d5b7', d: '#b55b2b' },
  { id: 'walnut',   name: 'Walnut Wood',   l: '#dec8a4', d: '#865d3b' },
  { id: 'wood',     name: 'Classic Wood',  l: '#f0d9b5', d: '#b58863' },
  { id: 'green',    name: 'Tournament',    l: '#eeeed2', d: '#769656' },
  { id: 'slate',    name: 'Slate Blue',    l: '#dee3e6', d: '#6b889e' },
  { id: 'nordic',   name: 'Nordic Ice',    l: '#eaf0f6', d: '#7b9bb8' },
  { id: 'linen',    name: 'Warm Linen',    l: '#f4efe6', d: '#c2b29b' },
  { id: 'amethyst', name: 'Amethyst',      l: '#efebf7', d: '#7c6ba8' },
  { id: 'emerald',  name: 'Emerald',       l: '#e5efe9', d: '#3d7a64' },
  { id: 'obsidian', name: 'Obsidian',      l: '#94a3b8', d: '#334155' },
];
const PIECE_STYLE_CATALOG = [
  { id: 'classic', name: 'Classic Staunton' },
  { id: 'ivory',   name: 'Warm Ivory Wood' },
  { id: 'bold',    name: 'High-Contrast' },
  { id: 'flat',    name: 'Modern Flat' },
  { id: 'steel',   name: 'Cool Steel' },
];
const UI_PALETTE_CATALOG = [
  { mode: 'light', palette: 'porcelain', name: 'Light · Porcelain', bg: '#f5f6f8', fg: '#4f46e5' },
  { mode: 'light', palette: 'paper',     name: 'Light · Warm Paper', bg: '#f5f0e6', fg: '#8b4513' },
  { mode: 'light', palette: 'nord',      name: 'Light · Cool Mist',  bg: '#e8eef6', fg: '#3b6ea5' },
  { mode: 'dark',  palette: 'obsidian',  name: 'Dark · Obsidian',    bg: '#161616', fg: '#6366f1' },
  { mode: 'dark',  palette: 'midnight',  name: 'Dark · Midnight',    bg: '#111827', fg: '#6366f1' },
  { mode: 'dark',  palette: 'espresso',  name: 'Dark · Espresso',    bg: '#1d1916', fg: '#d97706' },
];

const TABLE_SURFACE_CATALOG = [
  { id: 'auto',     name: 'Match App Theme', c1: '#e5e7eb', c2: '#9ca3af' },
  { id: 'walnut',   name: 'Walnut Table',    c1: '#5a412e', c2: '#3f2c1e' },
  { id: 'oak',      name: 'Light Oak',       c1: '#dfcbad', c2: '#c5ab86' },
  { id: 'felt',     name: 'Club Felt',       c1: '#2b5842', c2: '#1e3f2f' },
  { id: 'slate',    name: 'Studio Slate',    c1: '#435064', c2: '#2d3748' },
  { id: 'charcoal', name: 'Deep Charcoal',   c1: '#242730', c2: '#15171d' },
];

// The app theme in use. The Light/Dark button changes only the mode, so a palette
// saved for the other mode falls back to the first one of the current mode.
function currentUiPalette() {
  const mode = cfg.uiTheme === 'light' ? 'light' : 'dark';
  const ofMode = UI_PALETTE_CATALOG.filter(u => u.mode === mode);
  const fallback = mode === 'dark' ? 'obsidian' : 'porcelain';
  return ofMode.find(u => u.palette === cfg.uiPalette) || ofMode.find(u => u.palette === fallback);
}

// Shared by the board's Appearance window and General Settings.
function setUiPalette({ mode, palette }) {
  cfg.uiTheme = mode;
  cfg.uiPalette = palette;
  writeJSON(STORAGE_CFG, cfg);
  showUiPalette({ mode, palette });
  noteThemeForNextStart();
}

// Changes only what is on screen, not the saved setting.
function showUiPalette({ mode, palette }) {
  applyUiTheme(mode);
  document.body.dataset.uiPalette = palette;
}

function applyAppearanceSettings() {
  document.body.dataset.boardTheme = cfg.boardTheme || 'wood';
  document.body.dataset.pieceStyle = cfg.pieceStyle || 'classic';
  document.body.dataset.boardFrame = cfg.boardFrame || 'clean';
  document.body.dataset.boardTable = cfg.boardTable || 'auto';
  document.body.dataset.uiPalette = cfg.uiPalette || (cfg.uiTheme === 'dark' ? 'obsidian' : 'porcelain');
  if ($('themeSelect')) $('themeSelect').value = cfg.boardTheme || 'wood';
}
applyAppearanceSettings();

function renderAppearancePreview() {
  const el = $('appearancePreviewBoard');
  if (!el) return;
  const sample = [
    ['r', 'n', 'b', 'q'],
    ['p', '',  'k', 'p'],
    ['P', 'N', '',  'P'],
    ['R', 'B', 'Q', 'K'],
  ];
  const frag = document.createDocumentFragment();
  for (let r = 0; r < 4; r++) {
    for (let c = 0; c < 4; c++) {
      const sq = document.createElement('div');
      sq.className = 'appearance-preview-sq' + ((r + c) % 2 === 1 ? ' dark' : '');
      const pc = sample[r][c];
      if (pc) {
        const sp = document.createElement('span');
        sp.className = 'piece';
        sp.innerHTML = glyph(pc);
        sq.append(sp);
      }
      frag.append(sq);
    }
  }
  el.replaceChildren(frag);
  const bt = BOARD_THEME_CATALOG.find(x => x.id === (cfg.boardTheme || 'wood'));
  const ps = PIECE_STYLE_CATALOG.find(x => x.id === (cfg.pieceStyle || 'classic'));
  if ($('appearancePreviewLabel')) {
    $('appearancePreviewLabel').textContent = `${bt?.name || 'Wood'} · ${ps?.name || 'Classic'}`;
  }
  $('frameCleanBtn')?.classList.toggle('active', (cfg.boardFrame || 'clean') === 'clean');
  $('frameWoodBtn')?.classList.toggle('active', cfg.boardFrame === 'wood');
}

function openAppearanceDialog() {
  const swEl = $('apBoardSwatches');
  if (swEl) {
    swEl.innerHTML = '';
    for (const t of BOARD_THEME_CATALOG) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'theme-swatch-btn' + ((cfg.boardTheme || 'wood') === t.id ? ' active' : '');
      b.innerHTML = `<span class="mini-checker"><span style="background:${t.l}"></span><span style="background:${t.d}"></span><span style="background:${t.d}"></span><span style="background:${t.l}"></span></span><span>${escHtml(t.name)}</span>`;
      b.onclick = () => {
        cfg.boardTheme = t.id;
        writeJSON(STORAGE_CFG, cfg);
        applyAppearanceSettings();
        openAppearanceDialog();
      };
      swEl.append(b);
    }
  }

  const psEl = $('apPiecePills');
  if (psEl) {
    psEl.innerHTML = '';
    for (const p of PIECE_STYLE_CATALOG) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'style-pill' + ((cfg.pieceStyle || 'classic') === p.id ? ' active' : '');
      b.textContent = p.name;
      b.onclick = () => {
        cfg.pieceStyle = p.id;
        writeJSON(STORAGE_CFG, cfg);
        applyAppearanceSettings();
        openAppearanceDialog();
      };
      psEl.append(b);
    }
  }

  const tbEl = $('apTableSwatches');
  if (tbEl) {
    tbEl.innerHTML = '';
    const curTbl = cfg.boardTable || 'auto';
    for (const t of TABLE_SURFACE_CATALOG) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'theme-swatch-btn' + (curTbl === t.id ? ' active' : '');
      b.innerHTML = `<span class="mini-checker"><span style="background:${t.c1}"></span><span style="background:${t.c2}"></span><span style="background:${t.c2}"></span><span style="background:${t.c1}"></span></span><span>${escHtml(t.name)}</span>`;
      b.onclick = () => {
        cfg.boardTable = t.id;
        writeJSON(STORAGE_CFG, cfg);
        applyAppearanceSettings();
        openAppearanceDialog();
      };
      tbEl.append(b);
    }
  }

  const uiEl = $('apUiPalettes');
  if (uiEl) {
    uiEl.innerHTML = '';
    const current = currentUiPalette();
    for (const u of UI_PALETTE_CATALOG) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'theme-swatch-btn' + (current === u ? ' active' : '');
      b.innerHTML = `<span class="mini-checker"><span style="background:${u.bg}"></span><span style="background:${u.fg}"></span><span style="background:${u.fg}"></span><span style="background:${u.bg}"></span></span><span>${escHtml(u.name)}</span>`;
      b.onclick = () => {
        setUiPalette(u);
        openAppearanceDialog();
      };
      uiEl.append(b);
    }
  }

  if ($('frameCleanBtn')) {
    $('frameCleanBtn').onclick = () => {
      cfg.boardFrame = 'clean';
      writeJSON(STORAGE_CFG, cfg);
      applyAppearanceSettings();
      renderAppearancePreview();
    };
  }
  if ($('frameWoodBtn')) {
    $('frameWoodBtn').onclick = () => {
      cfg.boardFrame = 'wood';
      writeJSON(STORAGE_CFG, cfg);
      applyAppearanceSettings();
      renderAppearancePreview();
    };
  }

  $('apEngineArrows').checked = cfg.engineArrows !== false;
  $('apEngineArrows').onchange = e => {
    cfg.engineArrows = e.target.checked;
    writeJSON(STORAGE_CFG, cfg);
    renderEngineArrows();
  };

  renderAppearancePreview();
  const dlg = $('appearanceDialog');
  if (dlg && !dlg.open) dlg.showModal();
}

if ($('themeCycleBtn')) {
  $('themeCycleBtn').onclick = openAppearanceDialog;
}

// ==========================================================================
// Live + Compare Mode (Simultaneous Split-CPU Dual Stockfish + Auto-Rollout)
// ==========================================================================
function rebuildCompareBoard() {
  const c = new Chess(compareState.baseFen);
  for (let i = 0; i < compareState.cursorB && i < compareState.movesB.length; i++) {
    try { c.play(compareState.movesB[i].uci); } catch { break; }
  }
  compareState.chessB = c;
}

function renderBoardB() {
  if (!compareState.active) return;
  const host = $('boardB');
  if (!host) return;
  const piecesA = chess.piecesMap();
  const piecesB = compareState.chessB.piecesMap();
  const order = [...FILES], ranks = [8, 7, 6, 5, 4, 3, 2, 1];
  if (flipped) { order.reverse(); ranks.reverse(); }
  $('meterB')?.classList.toggle('flipped', flipped);

  const lastUci = compareState.cursorB > 0 ? compareState.movesB[compareState.cursorB - 1].uci : '';
  const legalMap = compareState.selectedB ? compareState.chessB.legalMap() : {};
  const targets = compareState.selectedB
    ? Object.keys(legalMap).filter(m => m.startsWith(compareState.selectedB)).map(m => m.slice(2, 4))
    : [];

  const cells = [];
  for (let rIdx = 0; rIdx < ranks.length; rIdx++) {
    const rank = ranks[rIdx];
    for (let fIdx = 0; fIdx < order.length; fIdx++) {
      const file = order[fIdx];
      const sq = file + rank;
      const p = piecesB[sq];
      const dark = (FILES.indexOf(file) + rank) % 2 === 1;
      const isDiff = (piecesA[sq] || '') !== (p || '');
      const isLast = lastUci && (lastUci.slice(0, 2) === sq || lastUci.slice(2, 4) === sq);
      const isSel = compareState.selectedB === sq;
      const isTarget = targets.includes(sq);
      const cell = document.createElement('button');
      cell.type = 'button';
      cell.className = [
        'square', dark ? 'dark' : '',
        isDiff ? 'cmp-diff' : '',
        isLast ? 'last' : '',
        isSel ? 'selected' : '',
        isTarget && !p ? 'target' : '',
        isTarget && p ? 'capture' : '',
      ].filter(Boolean).join(' ');
      cell.dataset.square = sq;
      let html = '';
      if (fIdx === 0) html += `<span class="coord-rank">${rank}</span>`;
      if (rIdx === 7) html += `<span class="coord-file">${file}</span>`;
      if (p) html += glyph(p);
      cell.innerHTML = html;
      cells.push(cell);
    }
  }
  host.replaceChildren(...cells);

  // Render clickable move strip for Board B so you can jump to any move without losing the line
  const mvBar = $('cmpMovesText');
  if (mvBar) {
    if (!compareState.movesB.length) {
      mvBar.innerHTML = '<span style="color:var(--muted);font-size:11px">Drag or click pieces on Board B…</span>';
    } else {
      const mfrag = document.createDocumentFragment();
      const baseBtn = document.createElement('button');
      baseBtn.type = 'button';
      baseBtn.className = 'cmp-mv-btn' + (compareState.cursorB === 0 ? ' active' : '');
      baseBtn.textContent = 'Start';
      baseBtn.onclick = () => goCompareB(0);
      mfrag.append(baseBtn);
      compareState.movesB.forEach((m, i) => {
        const b = document.createElement('button');
        b.type = 'button';
        b.className = 'cmp-mv-btn' + (compareState.cursorB === i + 1 ? ' active' : '');
        b.textContent = m.san;
        b.onclick = () => goCompareB(i + 1);
        mfrag.append(b);
      });
      mvBar.replaceChildren(mfrag);
      const actBtn = mvBar.querySelector('.cmp-mv-btn.active');
      if (actBtn) mvBar.scrollLeft = Math.max(0, actBtn.offsetLeft - mvBar.clientWidth / 2);
    }
  }
}

function goCompareB(idx) {
  const target = Math.max(0, Math.min(idx, compareState.movesB.length));
  if (target === compareState.cursorB) return;
  compareState.cursorB = target;
  compareState.selectedB = null;
  rebuildCompareBoard();
  renderBoardB();
  analyzeCompareBoardB();
}

// Smooth Drag-and-Drop + Click-to-Move on Board B (matches Live Board A)
let dragB = null;
if ($('boardB')) {
  $('boardB').addEventListener('contextmenu', e => e.preventDefault());
  $('boardB').addEventListener('pointerdown', e => {
    if (!e.isPrimary || e.button !== 0) return;
    const cell = e.target.closest('.square');
    if (!cell) return;
    const sq = cell.dataset.square;
    const pieces = compareState.chessB.piecesMap();
    dragB = { cell, sq, x: e.clientX, y: e.clientY, id: e.pointerId, moved: false, hasPiece: Boolean(pieces[sq]) };
    cell.setPointerCapture(e.pointerId);
  });
  $('boardB').addEventListener('pointermove', e => {
    if (!dragB || dragB.id !== e.pointerId || !dragB.hasPiece) return;
    if (!dragB.moved && Math.hypot(e.clientX - dragB.x, e.clientY - dragB.y) > 5) {
      dragB.moved = true;
      compareState.selectedB = dragB.sq;
      dragB.cell.classList.add('dragging');
      const ghost = document.createElement('div');
      ghost.id = 'ghost';
      ghost.style.width = `${dragB.cell.offsetWidth}px`;
      ghost.style.height = `${dragB.cell.offsetHeight}px`;
      ghost.innerHTML = glyph(compareState.chessB.piecesMap()[dragB.sq]);
      document.body.append(ghost);
      dragB.ghost = ghost;
    }
    if (dragB.ghost) {
      dragB.ghost.style.left = `${e.clientX}px`;
      dragB.ghost.style.top = `${e.clientY}px`;
    }
  });
  $('boardB').addEventListener('pointerup', e => {
    if (!dragB || dragB.id !== e.pointerId) return;
    const d = dragB;
    dragB = null;
    d.cell.classList.remove('dragging');
    d.ghost?.remove();
    const target = document.elementFromPoint(e.clientX, e.clientY)?.closest('#boardB .square')?.dataset.square;
    if (d.moved) {
      if (target && target !== d.sq) {
        const legal = compareState.chessB.legalMap();
        const mv = Object.keys(legal).find(m => m.startsWith(d.sq + target));
        if (mv) { playCompareMoveB(mv); return; }
      }
      compareState.selectedB = null;
      renderBoardB();
    } else {
      onClickBoardBSquare(d.sq);
    }
  });
}

if ($('cmpBStartBtn')) $('cmpBStartBtn').onclick = () => goCompareB(0);
if ($('cmpBBackBtn')) $('cmpBBackBtn').onclick = () => goCompareB(compareState.cursorB - 1);
if ($('cmpBFwdBtn')) $('cmpBFwdBtn').onclick = () => goCompareB(compareState.cursorB + 1);
if ($('cmpBEndBtn')) $('cmpBEndBtn').onclick = () => goCompareB(compareState.movesB.length);

function onClickBoardBSquare(sq) {
  const legal = compareState.chessB.legalMap();
  if (compareState.selectedB) {
    const mv = Object.keys(legal).find(m => m.startsWith(compareState.selectedB + sq));
    if (mv) {
      playCompareMoveB(mv);
      return;
    }
  }
  const hasFrom = Object.keys(legal).some(m => m.startsWith(sq));
  compareState.selectedB = (compareState.selectedB !== sq && hasFrom) ? sq : null;
  renderBoardB();
}

function syncCompareLineBToNotation() {
  if (!compareState.active || !compareState.baseNode) return;
  let parent = compareState.baseNode;
  for (let i = 0; i < compareState.cursorB && i < compareState.movesB.length; i++) {
    const m = compareState.movesB[i];
    let child = parent.children.find(c => c.move === m.uci);
    if (!child) {
      child = { move: m.uci, san: m.san, children: [] };
      parent.children.push(child);
    }
    parent = child;
  }
  markBoardDirty(true);
  saveLocalStudy();
  renderNotation();
}

function captureCompareLinkAnchor() {
  compareState.anchorCursorA = cursor;
  compareState.anchorCursorB = compareState.cursorB;
  compareState.anchorMovesB = compareState.movesB.slice(0, compareState.cursorB);
  compareState.anchorTurnA = chess.turn;
}

function syncLinkedBoardBFromA() {
  if (!compareState.active || !compareState.linked || !compareState.chessB) return;
  if (typeof compareState.anchorCursorA !== 'number') captureCompareLinkAnchor();

  const aStart = compareState.anchorCursorA;
  const bAnchorMoves = (compareState.anchorMovesB || []).slice();
  const bAnchorCursor = compareState.anchorCursorB || 0;

  compareState.mirroring = true;
  try {
    if (cursor < aStart) {
      // Stepping back before the divergence anchor: rewind Board B proportionally while preserving the anchor
      const back = aStart - cursor;
      compareState.movesB = bAnchorMoves;
      compareState.cursorB = Math.max(0, bAnchorCursor - back);
      rebuildCompareBoard();
      syncCompareLinkUi();
    } else {
      // Replay from Board B's anchor along every move played on Board A after the anchor
      compareState.movesB = bAnchorMoves.slice();
      compareState.cursorB = bAnchorCursor;
      rebuildCompareBoard();

      let turnA = compareState.anchorTurnA || compareState.chessB.turn;
      let divergedSan = null;
      const suffix = study.line.slice(aStart, cursor);
      for (const node of suffix) {
        if (compareState.chessB.turn !== turnA) {
          divergedSan = node.san;
          break;
        }
        let played = null;
        try {
          const legal = compareState.chessB.legalMap();
          if (legal[node.move]) played = compareState.chessB.play(node.move);
          else played = compareState.chessB.play(node.san);
        } catch {
          played = null;
        }
        if (!played) {
          divergedSan = node.san;
          break;
        }
        compareState.movesB.push({ uci: played.uci, san: played.san });
        compareState.cursorB = compareState.movesB.length;
        turnA = turnA === 'w' ? 'b' : 'w';
      }
      if (divergedSan) {
        if ($('cmpStatusText')) $('cmpStatusText').textContent = `🔗 Linked · stopped at ${divergedSan} (not legal on B)`;
      } else {
        syncCompareLinkUi();
      }
    }
    renderBoardB();
    analyzeCompareBoardB();
  } finally {
    compareState.mirroring = false;
  }
}

function playCompareMoveB(uciOrSan) {
  try {
    const moverTurnB = compareState.chessB.turn;
    const res = compareState.chessB.play(uciOrSan);
    // If stepping along the already-recorded line, just advance cursorB instead of wiping future moves
    if (compareState.movesB[compareState.cursorB]?.uci === res.uci) {
      compareState.cursorB++;
    } else {
      compareState.movesB = compareState.movesB.slice(0, compareState.cursorB);
      compareState.movesB.push({ uci: res.uci, san: res.san });
      compareState.cursorB = compareState.movesB.length;
    }
    compareState.selectedB = null;
    syncCompareLineBToNotation();
    renderBoardB();
    analyzeCompareBoardB();
    // Tandem Compare Mode: mirror move played on Board B onto Board A only when same side is to move
    if (compareState.active && compareState.linked && !compareState.mirroring) {
      if (chess.turn === moverTurnB) {
        compareState.mirroring = true;
        let ok = false;
        try {
          const legal = chess.legalMap();
          if (legal[res.uci]) ok = playMove(res.uci);
          else {
            const sim = new Chess(chess.fen());
            const rA = sim.play(res.san);
            ok = playMove(rA.uci);
          }
        } catch { ok = false; }
        compareState.mirroring = false;
        if (!ok) {
          if ($('cmpStatusText')) $('cmpStatusText').textContent = `⚡ ${res.san} is not legal on Board A`;
          toast(`⚡ ${res.san} is not legal on Board A`);
        }
      } else {
        if ($('cmpStatusText')) $('cmpStatusText').textContent = `⚡ Turn mismatch (B played ${moverTurnB === 'w' ? 'White' : 'Black'}, A is ${chess.turn === 'w' ? 'White' : 'Black'} to move)`;
      }
    }
    return true;
  } catch {
    return false;
  }
}

function whitePovScoreFor(chessInst, sc) {
  if (!sc) return null;
  const sign = chessInst.turn === 'w' ? 1 : -1;
  return { type: sc.type, value: sc.value * sign };
}

function scoreToPawns(sc) {
  if (!sc) return null;
  if (sc.type === 'mate') return sc.value > 0 ? 15 : -15;
  return sc.value / 100;
}

function formatPvWithNumbersFor(chessInst, sanList) {
  if (!sanList || !sanList.length) return [];
  let moveNo = chessInst.fullmove || 1;
  let turn = chessInst.turn || 'w';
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

function renderCompareEngine() {
  if (!compareState.active) return;
  const linesObj = engineLines.stockfish_b || {};
  const keys = Object.keys(linesObj).map(Number).sort((a, b) => a - b);
  const scoreEl = $('sfBScore');
  const metaEl = $('sfBMeta');
  const linesEl = $('sfBLines');
  if (!keys.length) {
    if (scoreEl) scoreEl.textContent = '—';
    if (metaEl) metaEl.textContent = 'waiting…';
    if (linesEl) linesEl.innerHTML = '';
    return;
  }
  const top = linesObj[keys[0]];
  const topSc = whitePovScoreFor(compareState.chessB, top.score);
  if (scoreEl) scoreEl.textContent = formatScore(topSc);
  if (metaEl) metaEl.textContent = `d${top.depth ?? '?'} · ${formatNps(top.nps)}`;

  // Update Board B eval bar
  const fillB = $('meterFillB');
  const txtB = $('meterScoreB');
  if (fillB && topSc) {
    const pct = topSc.type === 'mate'
      ? (topSc.value > 0 ? 100 : 0)
      : Math.max(4, Math.min(96, 50 + 50 * Math.tanh(topSc.value / 400)));
    fillB.style.height = `${pct}%`;
    if (txtB) txtB.textContent = formatScore(topSc);
  }

  if (linesEl) {
    const frag = document.createDocumentFragment();
    for (const k of keys) {
      const info = linesObj[k];
      const sc = whitePovScoreFor(compareState.chessB, info.score);
      const sanList = compareState.chessB.pvToSan(info.pv || [], 18);
      const numbered = formatPvWithNumbersFor(compareState.chessB, sanList);
      const scClass = sc && ((sc.type === 'cp' && sc.value > 20) || (sc.type === 'mate' && sc.value > 0))
        ? 'plus' : (sc && ((sc.type === 'cp' && sc.value < -20) || (sc.type === 'mate' && sc.value < 0)) ? 'neg' : '');
      const first = numbered[0] || '';
      const rest = numbered.slice(1).join(' ');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'cmp-pv';
      btn.innerHTML = `<span class="pv-num">${k}.</span><span class="pv-score ${scClass}">(${formatScore(sc)}):</span><span class="pv-first">${first}</span> ${rest}`;
      btn.onclick = () => { if (info.pv?.[0]) playCompareMoveB(info.pv[0]); };
      frag.append(btn);
    }
    linesEl.replaceChildren(frag);
  }
  updateCompareDelta();
}

function updateCompareDelta() {
  if (!compareState.active) return;
  const topA = engineLines.stockfish?.[1];
  const topB = engineLines.stockfish_b?.[1];
  const badge = $('cmpDeltaBadge');
  if (!badge || !topA?.score || !topB?.score) return;
  const pA = scoreToPawns(whitePovScore(topA.score));
  const pB = scoreToPawns(whitePovScoreFor(compareState.chessB, topB.score));
  if (pA === null || pB === null) return;
  const diff = pB - pA;
  const abs = Math.abs(diff);
  const leader = abs < 0.05 ? 'Equal' : (diff > 0 ? `B +${abs.toFixed(2)}` : `A +${abs.toFixed(2)}`);
  badge.textContent = `Δ ${leader}`;
  badge.classList.toggle('diverged', abs >= 0.45);
}

async function analyzeCompareBoardB() {
  if (!compareState.active || !connected) return;
  engineLines.stockfish_b = {};
  renderCompareEngine();
  try {
    const cSid = ++compareSearchGen;
    await bridgeFetch('/compare/analyze', {
      method: 'POST',
      body: JSON.stringify({
        fen: compareState.baseFen,
        moves: compareState.movesB.slice(0, compareState.cursorB).map(m => m.uci),
        multipv: 3,
        search_id: cSid,
      }),
    });
  } catch (err) {
    toast(`Compare B error: ${err.message}`);
  }
}

async function ensureBoardAStockfishRunning() {
  let changed = false;
  if (cfg.sfEnabled === false) { cfg.sfEnabled = true; changed = true; }
  if (analyzePaused) { analyzePaused = false; changed = true; }
  if (changed) {
    writeJSON(STORAGE_CFG, cfg);
    syncEngineTogglesUi();
  }
  scheduleAnalyze();
}

function syncCompareLinkUi() {
  const btn = $('cmpLinkBtn');
  if (!btn) return;
  btn.classList.toggle('active', compareState.linked);
  btn.textContent = compareState.linked ? '🔗 Linked' : '🔗 Link Moves';
  if ($('cmpStatusText')) {
    $('cmpStatusText').textContent = compareState.linked
      ? `Tandem ON (${compareState.threadsEach}t each) · Moves mirror on both boards`
      : `Setup (${compareState.threadsEach}t each) · Make your diff on A/B, then click 🔗 Link Moves`;
  }
}

function renderCompareEngineA() {
  if (!compareState.active) return;
  const linesObj = engineLines.stockfish || {};
  const keys = Object.keys(linesObj).map(Number).sort((a, b) => a - b);
  const scoreEl = $('sfAScore');
  const metaEl = $('sfAMeta');
  const linesEl = $('sfALines');
  if (!keys.length) {
    if (scoreEl) scoreEl.textContent = '—';
    if (metaEl) metaEl.textContent = 'waiting…';
    if (linesEl) linesEl.innerHTML = '';
    return;
  }
  const top = linesObj[keys[0]];
  const topSc = whitePovScore(top.score);
  if (scoreEl) scoreEl.textContent = formatScore(topSc);
  if (metaEl) metaEl.textContent = `d${top.depth ?? '?'} · ${formatNps(top.nps)}`;
  if (linesEl) {
    const frag = document.createDocumentFragment();
    for (const k of keys) {
      const info = linesObj[k];
      const sc = whitePovScore(info.score);
      const sanList = chess.pvToSan(info.pv || [], 18);
      const numbered = formatPvWithNumbersFor(chess, sanList);
      const scClass = sc && ((sc.type === 'cp' && sc.value > 20) || (sc.type === 'mate' && sc.value > 0))
        ? 'plus' : (sc && ((sc.type === 'cp' && sc.value < -20) || (sc.type === 'mate' && sc.value < 0)) ? 'neg' : '');
      const first = numbered[0] || '';
      const rest = numbered.slice(1).join(' ');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'cmp-pv';
      btn.innerHTML = `<span class="pv-num">${k}.</span><span class="pv-score ${scClass}">(${formatScore(sc)}):</span><span class="pv-first">${first}</span> ${rest}`;
      btn.onclick = () => { if (info.pv?.[0]) playMove(info.pv[0]); };
      frag.append(btn);
    }
    linesEl.replaceChildren(frag);
  }
}

async function startCompareMode() {
  compareState.active = true;
  compareState.linked = false;
  compareState.mirroring = false;
  compareState.baseFen = chess.fen();
  compareState.baseMovesUci = currentMovesUci();
  compareState.baseNode = currentNode() || study.root;
  compareState.movesB = [];
  compareState.cursorB = 0;
  compareState.selectedB = null;
  rebuildCompareBoard();

  $('workspace')?.classList.add('twin-compare');
  $('compareStrip').hidden = false;
  $('compareCol').hidden = false;
  if ($('cmpKibA')) $('cmpKibA').hidden = false;
  $('compareToggleBtn')?.classList.add('active');
  applySplits();
  requestAnimationFrame(fitBoardToPane);
  renderBoardB();

  engineLines.stockfish_b = {};
  renderCompareEngineA();
  renderCompareEngine();
  try {
    const cSid = ++compareSearchGen;
    const res = await bridgeFetch('/compare/start', {
      method: 'POST',
      body: JSON.stringify({
        fen: compareState.baseFen,
        moves: [],
        multipv: 3,
        total_threads: sfThreadCount(),
        search_id: cSid,
      }),
    });
    compareState.threadsEach = res.threads_each || Math.max(1, Math.floor(sfThreadCount() / 2));
    await ensureBoardAStockfishRunning();
    syncCompareLinkUi();
    toast(`Twin-Board Compare (${compareState.threadsEach} CPUs each)`);
  } catch (err) {
    toast(`Compare start failed: ${err.message}`);
  }
}

async function stopCompareMode() {
  if (!compareState.active) return;
  compareState.active = false;
  compareState.linked = false;
  $('workspace')?.classList.remove('twin-compare');
  $('compareStrip').hidden = true;
  $('compareCol').hidden = true;
  if ($('cmpKibA')) $('cmpKibA').hidden = true;
  $('compareToggleBtn')?.classList.remove('active');
  applySplits();
  try {
    await bridgeFetch('/compare/stop', { method: 'POST' });
    toast('Uncompared · restored 100% CPUs & workspace');
  } catch {}
}

if ($('compareToggleBtn')) {
  $('compareToggleBtn').onclick = () => {
    if (compareState.active) stopCompareMode();
    else startCompareMode();
  };
}
if ($('cmpCloseBtn')) $('cmpCloseBtn').onclick = stopCompareMode;
if ($('cmpLinkBtn')) {
  $('cmpLinkBtn').onclick = () => {
    compareState.linked = !compareState.linked;
    if (compareState.linked) {
      if (chess.turn !== compareState.chessB.turn) {
        // Catch up if Board A is 1 move ahead of Board B (and same turn matches last move's side)
        const lastA = cursor > 0 ? study.line[cursor - 1] : null;
        if (lastA) {
          compareState.mirroring = true;
          const ok = playCompareMoveB(lastA.move) || playCompareMoveB(lastA.san);
          compareState.mirroring = false;
          if (ok && chess.turn === compareState.chessB.turn) {
            captureCompareLinkAnchor();
            syncCompareLinkUi();
            toast(`🔗 Linked · caught up Board B with ${lastA.san}`);
            return;
          }
        }
        // Still mismatched turns -> don't link across opposite turns
        compareState.linked = false;
        syncCompareLinkUi();
        toast('Both boards must have the same side to move before linking');
        return;
      }
      captureCompareLinkAnchor();
    }
    syncCompareLinkUi();
    toast(compareState.linked ? '🔗 Tandem ON — moves & notation clicks stay synced' : 'Tandem OFF — boards move independently');
  };
}
if ($('cmpCopyABtn')) {
  $('cmpCopyABtn').onclick = () => {
    if (!compareState.active) return;
    compareState.baseFen = chess.fen();
    compareState.baseMovesUci = currentMovesUci();
    compareState.baseNode = currentNode() || study.root;
    compareState.movesB = [];
    compareState.cursorB = 0;
    compareState.selectedB = null;
    rebuildCompareBoard();
    if (compareState.linked) captureCompareLinkAnchor();
    renderBoardB();
    analyzeCompareBoardB();
    toast('Copied Board A → Board B');
  };
}
if ($('cmpStepBackBtn')) {
  $('cmpStepBackBtn').onclick = () => {
    go(cursor - 1);
    if (compareState.cursorB > 0) {
      compareState.cursorB--;
      rebuildCompareBoard();
      renderBoardB();
      analyzeCompareBoardB();
    }
  };
}
if ($('cmpStepFwdBtn')) {
  $('cmpStepFwdBtn').onclick = () => {
    go(cursor + 1);
    if (compareState.cursorB < compareState.movesB.length) {
      compareState.cursorB++;
      rebuildCompareBoard();
      renderBoardB();
      analyzeCompareBoardB();
    }
  };
}
if ($('cmpMergeBBtn')) {
  $('cmpMergeBBtn').onclick = () => {
    const sans = compareState.movesB.slice(0, compareState.cursorB).map(m => m.san);
    if (!sans.length) { toast('Play moves on Board B first'); return; }
    const pgn = `[SetUp "1"]\n[FEN "${compareState.baseFen}"]\n\n${sans.join(' ')} *\n`;
    const prefix = study.line.slice(0, cursor);
    let parent = prefix.at(-1) || study.root;
    const sim = new Chess(compareState.baseFen);
    for (const m of compareState.movesB.slice(0, compareState.cursorB)) {
      try {
        const res = sim.play(m.uci);
        let child = parent.children.find(c => c.move === res.uci);
        if (!child) {
          child = { move: res.uci, san: res.san, children: [] };
          parent.children.push(child);
        }
        parent = child;
      } catch { break; }
    }
    markBoardDirty(true);
    saveLocalStudy();
    renderAll();
    toast(`Merged ${sans.length}-ply Compare B line into notation`);
  };
}

// Keep Board B diff highlights synced whenever Board A changes
const _origRenderBoard = renderBoard;
renderBoard = function () {
  _origRenderBoard();
  if (compareState.active) renderBoardB();
};

// ==========================================================================
// Hover PV Move -> Instant Mini-Board Preview
// ==========================================================================
let pvPreviewEl = null;
let pvPreviewKey = '';

function hidePvPreview() {
  if (pvPreviewEl) pvPreviewEl.hidden = true;
  pvPreviewKey = '';
}

function showPvPreview(baseFen, pvUci, targetIdx, label, clientX, clientY) {
  const key = `${baseFen}|${targetIdx}|${pvUci[targetIdx]}`;
  if (!pvPreviewEl) {
    pvPreviewEl = document.createElement('div');
    pvPreviewEl.className = 'pv-preview-pop';
    pvPreviewEl.innerHTML = '<div class="pv-preview-cap"></div><div class="pv-preview-board"></div>';
    document.body.append(pvPreviewEl);
  }
  pvPreviewEl.hidden = false;
  if (key !== pvPreviewKey) {
    pvPreviewKey = key;
    const sim = new Chess(baseFen);
    let lastUci = '';
    for (let i = 0; i <= targetIdx && i < pvUci.length; i++) {
      try { lastUci = sim.play(pvUci[i]).uci; } catch { break; }
    }
    const cap = pvPreviewEl.querySelector('.pv-preview-cap');
    const brd = pvPreviewEl.querySelector('.pv-preview-board');
    if (cap) cap.textContent = label || '';
    if (brd) {
      const pieces = sim.piecesMap();
      const order = [...FILES], ranks = [8, 7, 6, 5, 4, 3, 2, 1];
      if (flipped) { order.reverse(); ranks.reverse(); }
      const frag = document.createDocumentFragment();
      for (const r of ranks) {
        for (const f of order) {
          const sq = f + r;
          const dark = (FILES.indexOf(f) + r) % 2 === 1;
          const isLast = lastUci && (lastUci.slice(0, 2) === sq || lastUci.slice(2, 4) === sq);
          const cell = document.createElement('div');
          cell.className = 'dbm-mini-sq' + (dark ? ' dark' : '') + (isLast ? ' last' : '');
          if (pieces[sq]) cell.innerHTML = glyph(pieces[sq]);
          frag.append(cell);
        }
      }
      brd.replaceChildren(frag);
    }
  }
  const popW = 192, popH = 210;
  const left = Math.max(8, Math.min(clientX + 14, window.innerWidth - popW - 8));
  const top = Math.max(8, clientY - popH - 14);
  pvPreviewEl.style.left = `${left}px`;
  pvPreviewEl.style.top = `${top}px`;
}

// =========================================================================
// Prepare Against, Sortable/Hideable Columns, Lazy Notation & Home Layouts
// =========================================================================

// --- 1. Generalized Default Reference DB helpers ---
let cachedDbCatalog = { hasRefIndex: false, refCount: 0, mwFiles: [], fetchedAt: 0 };

async function fetchDbCatalog(force = false) {
  if (!force && performance.now() - cachedDbCatalog.fetchedAt < 8000 && cachedDbCatalog.fetchedAt > 0) {
    return cachedDbCatalog;
  }
  let refCount = 0;
  let hasRefIndex = false;
  try {
    const st = await bridgeFetch('/api/db/status');
    refCount = st.total_games || 0;
    refDbIsStarter = !!st.starter;
    hasRefIndex = refCount > 0;
  } catch {}
  let mwFiles = [];
  try {
    const mw = await bridgeFetch('/api/mywork/tree');
    const walk = nodes => {
      for (const n of nodes || []) {
        if (n.kind === 'folder') walk(n.children);
        else mwFiles.push(n);
      }
    };
    walk(mw.nodes || []);
  } catch {}
  cachedDbCatalog = { hasRefIndex, refCount, mwFiles, fetchedAt: performance.now() };
  return cachedDbCatalog;
}

function getEffectiveDefaultRefDbKey(mwFiles, hasRefIndex) {
  const configured = cfg.defaultRefDb || '';
  if (configured === 'baza' && hasRefIndex) return 'baza';
  if (configured && configured !== 'baza' && (mwFiles || []).some(f => f.path === configured)) {
    return configured;
  }
  if (hasRefIndex) return 'baza';
  return (mwFiles && mwFiles.length) ? mwFiles[0].path : '';
}

async function populateDefaultRefDbSelect(sel, selectedVal = null, includeAuto = true) {
  if (!sel) return '';
  const cat = await fetchDbCatalog();
  const opts = [];
  if (includeAuto) {
    const autoKey = getEffectiveDefaultRefDbKey(cat.mwFiles, cat.hasRefIndex);
    const autoLbl = autoKey === 'baza'
      ? `Auto (${getRefDbLabel(cat.refCount)})`
      : autoKey
        ? `Auto (${autoKey.split('/').pop().replace(/\.pgn$/i, '')})`
        : 'Auto (None attached yet)';
    opts.push(`<option value="">${escHtml(autoLbl)}</option>`);
  }
  if (cat.hasRefIndex) {
    opts.push(`<option value="baza">${escHtml(getRefDbLabel(cat.refCount))}</option>`);
  }
  for (const f of cat.mwFiles) {
    const name = f.name.replace(/\.pgn$/i, '');
    opts.push(`<option value="${escHtml(f.path)}">${escHtml(name)} (${(f.games || 1).toLocaleString()})</option>`);
  }
  if (!opts.length) {
    opts.push('<option value="">No databases available</option>');
  }
  sel.innerHTML = opts.join('');
  const want = selectedVal != null ? selectedVal : getEffectiveDefaultRefDbKey(cat.mwFiles, cat.hasRefIndex);
  if ([...sel.options].some(o => o.value === want)) sel.value = want;
  else if (sel.options.length) sel.selectedIndex = 0;
  return sel.value;
}

// --- 2. Sortable, Hideable/Re-addable Columns & Lazy Notation Snippets ---
const MAX_SNIPPET_CACHE = 1500;
const snippetCache = new Map(); // key -> SAN continuation string (bounded LRU/FIFO)
function putSnippetCache(key, text) {
  snippetCache.delete(key);
  snippetCache.set(key, text);
  while (snippetCache.size > MAX_SNIPPET_CACHE) {
    const oldest = snippetCache.keys().next().value;
    snippetCache.delete(oldest);
  }
}

const EXPLORE_COLUMNS = [
  { key: 'white', label: 'White', align: 'left', sortable: true, cls: 'g-player' },
  { key: 'white_elo', label: 'Elo W', align: 'right', sortable: true, cls: 'g-elo' },
  { key: 'black', label: 'Black', align: 'left', sortable: true, cls: 'g-player' },
  { key: 'black_elo', label: 'Elo B', align: 'right', sortable: true, cls: 'g-elo' },
  { key: 'result', label: 'Res', align: 'center', sortable: true, cls: 'g-res' },
  { key: 'year', label: 'Year', align: 'right', sortable: true, cls: 'g-yr' },
  { key: 'moves', label: 'Moves', align: 'right', sortable: true, cls: 'g-elo' },
  { key: 'eco', label: 'ECO', align: 'left', sortable: true, cls: 'g-eco' },
  { key: 'event', label: 'Event', align: 'left', sortable: true, cls: 'g-ev' },
  { key: 'category', label: 'Type', align: 'left', sortable: true, cls: 'g-cat' },
  { key: 'notation', label: 'Notation', align: 'left', sortable: false, cls: 'g-not' },
];

const DBM_COLUMN_DEFS = [
  { key: 'index', label: '#' },
  { key: 'white', label: 'White' },
  { key: 'white_elo', label: 'Elo W' },
  { key: 'black', label: 'Black' },
  { key: 'black_elo', label: 'Elo B' },
  { key: 'result', label: 'Result' },
  { key: 'moves', label: 'Moves' },
  { key: 'vcs', label: 'Vars / VCS' },
  { key: 'eco', label: 'ECO' },
  { key: 'event', label: 'Tournament' },
  { key: 'date', label: 'Date' },
  { key: 'annotator', label: 'Annotator' },
  { key: 'notation', label: 'Notation' },
];

const exploreTableSortState = {
  explore: { key: null, dir: -1 },
  prep: { key: 'year', dir: -1 },
};

function getHiddenColsSet(cfgKey) {
  return new Set(Array.isArray(cfg[cfgKey]) ? cfg[cfgKey] : []);
}

function toggleColumnVisibility(cfgKey, colKey, onChanged) {
  const set = getHiddenColsSet(cfgKey);
  if (set.has(colKey)) set.delete(colKey);
  else set.add(colKey);
  cfg[cfgKey] = [...set];
  writeJSON(STORAGE_CFG, cfg);
  if (onChanged) onChanged();
}

function showColumnPickerMenu(e, cols, cfgKey, onChanged) {
  const hidden = getHiddenColsSet(cfgKey);
  const items = cols.map(c => ({
    label: `${hidden.has(c.key) ? '☐' : '☑'} ${c.label}`,
    action: () => toggleColumnVisibility(cfgKey, c.key, onChanged),
  }));
  items.push('sep', {
    label: '↺ Show All Columns',
    action: () => {
      cfg[cfgKey] = [];
      writeJSON(STORAGE_CFG, cfg);
      if (onChanged) onChanged();
    },
  });
  showContextMenu(e, items);
}

function sortGamesArray(games, key, dir) {
  if (!key) return games;
  const numKeys = new Set(['white_elo', 'black_elo', 'year', 'moves', 'id']);
  return [...games].sort((a, b) => {
    let cmp = 0;
    if (numKeys.has(key)) {
      cmp = (Number(a[key]) || 0) - (Number(b[key]) || 0);
    } else {
      cmp = String(a[key] || '').toLowerCase().localeCompare(String(b[key] || '').toLowerCase());
    }
    return cmp * dir;
  });
}

// Lazy snippet fetcher using IntersectionObserver (only fetches visible rows!)
const activeSnippetObservers = new WeakMap();

function attachLazySnippetObserver(scrollRoot, tbody, dbKey, fromFen) {
  const prevObs = activeSnippetObservers.get(scrollRoot);
  if (prevObs) prevObs.disconnect();

  const fenKey = (fromFen || '').split(' ').slice(0, 4).join(' ');
  const pendingCells = new Map();
  let flushTimer = null;

  const flush = async () => {
    flushTimer = null;
    if (!pendingCells.size) return;
    const batch = [...pendingCells.entries()];
    pendingCells.clear();

    const byDbIds = [];
    const byMwPath = new Map();
    const cellLookup = new Map();

    for (const [snKey, cell] of batch) {
      if (snippetCache.has(snKey)) {
        const text = snippetCache.get(snKey);
        cell.textContent = text || '—';
        cell.title = text || '';
        cell.classList.add('loaded');
        continue;
      }
      const mwPath = cell.dataset.snMw || (dbKey && dbKey !== 'baza' ? dbKey : '');
      const idNum = Number(cell.dataset.snId);
      if (!Number.isFinite(idNum)) continue;
      cellLookup.set(snKey, cell);
      if (mwPath) {
        if (!byMwPath.has(mwPath)) byMwPath.set(mwPath, []);
        byMwPath.get(mwPath).push({ id: idNum, snKey });
      } else {
        byDbIds.push({ id: idNum, snKey });
      }
    }

    if (byDbIds.length) {
      try {
        const res = await bridgeFetch('/api/db/snippets', {
          method: 'POST',
          body: JSON.stringify({
            game_ids: byDbIds.map(x => x.id),
            from_fen: fromFen || null,
            plies: 14,
          }),
        });
        const map = res.snippets || {};
        for (const item of byDbIds) {
          const text = map[String(item.id)] || '';
          putSnippetCache(item.snKey, text);
          const cell = cellLookup.get(item.snKey);
          if (cell) {
            cell.textContent = text || '—';
            cell.title = text || '';
            cell.classList.add('loaded');
          }
        }
      } catch {}
    }

    for (const [mwPath, list] of byMwPath.entries()) {
      try {
        const res = await bridgeFetch('/api/mywork/snippets', {
          method: 'POST',
          body: JSON.stringify({
            path: mwPath,
            game_indices: list.map(x => x.id),
            from_fen: fromFen || null,
            plies: 14,
          }),
        });
        const map = res.snippets || {};
        for (const item of list) {
          const text = map[String(item.id)] || '';
          putSnippetCache(item.snKey, text);
          const cell = cellLookup.get(item.snKey);
          if (cell) {
            cell.textContent = text || '—';
            cell.title = text || '';
            cell.classList.add('loaded');
          }
        }
      } catch {}
    }
  };

  const obs = new IntersectionObserver(entries => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      const cell = entry.target;
      obs.unobserve(cell);
      const snKey = cell.dataset.snKey;
      if (!snKey) continue;
      if (snippetCache.has(snKey)) {
        const text = snippetCache.get(snKey);
        cell.textContent = text || '—';
        cell.title = text || '';
        cell.classList.add('loaded');
      } else {
        pendingCells.set(snKey, cell);
      }
    }
    if (pendingCells.size && !flushTimer) {
      flushTimer = setTimeout(flush, 35);
    }
  }, { root: scrollRoot, rootMargin: '120px 0px' });

  for (const cell of tbody.querySelectorAll('td.g-not:not(.loaded):not(.col-hidden)')) {
    obs.observe(cell);
  }
  activeSnippetObservers.set(scrollRoot, obs);
}

function renderSortableGamesTable({ container, games, dbKey, fromFen, cfgHiddenKey, sortStateKey, enableMultiSelect }) {
  if (!container) return;
  if (!games || !games.length) {
    container.innerHTML = '<div class="empty" style="padding:10px">No matching games for this position with the current filters.</div>';
    return;
  }

  const hiddenCols = getHiddenColsSet(cfgHiddenKey);
  const sortSt = exploreTableSortState[sortStateKey] || { key: null, dir: -1 };
  const sortedGames = sortGamesArray(games.slice(0, 500), sortSt.key, sortSt.dir);
  const fenKey = (fromFen || '').split(' ').slice(0, 4).join(' ');

  if (enableMultiSelect) {
    dbSelectedGames.clear();
    updateDbMergeBtn();
  }

  const rerender = () => renderSortableGamesTable({
    container, games, dbKey, fromFen, cfgHiddenKey, sortStateKey, enableMultiSelect,
  });

  const table = document.createElement('table');
  table.className = 'games-table';

  const thead = document.createElement('thead');
  const htr = document.createElement('tr');
  if (enableMultiSelect) {
    const thCk = document.createElement('th');
    thCk.style.width = '20px';
    htr.append(thCk);
  }

  for (const col of EXPLORE_COLUMNS) {
    const th = document.createElement('th');
    th.dataset.col = col.key;
    if (hiddenCols.has(col.key)) th.classList.add('col-hidden');
    if (col.align === 'right') th.style.textAlign = 'right';
    else if (col.align === 'center') th.style.textAlign = 'center';
    if (col.sortable) {
      th.classList.add('sortable-th');
      const ind = sortSt.key === col.key ? (sortSt.dir > 0 ? '▲' : '▼') : '';
      th.innerHTML = `${escHtml(col.label)}<span class="sort-ind">${ind}</span>`;
      th.title = `Click to sort by ${col.label} · Right-click to hide/show columns`;
      th.onclick = () => {
        if (sortSt.key === col.key) sortSt.dir = -sortSt.dir;
        else {
          sortSt.key = col.key;
          sortSt.dir = ['white_elo', 'black_elo', 'year', 'moves'].includes(col.key) ? -1 : 1;
        }
        exploreTableSortState[sortStateKey] = sortSt;
        rerender();
      };
    } else {
      th.textContent = col.label;
      th.title = 'Continuation moves from current position (loaded lazily) · Right-click to hide/show columns';
    }
    th.oncontextmenu = e => showColumnPickerMenu(e, EXPLORE_COLUMNS, cfgHiddenKey, rerender);
    htr.append(th);
  }

  // Tiny column-picker gear in header corner
  const thGear = document.createElement('th');
  thGear.className = 'col-picker-th';
  const gearBtn = document.createElement('button');
  gearBtn.type = 'button';
  gearBtn.className = 'col-picker-btn';
  gearBtn.textContent = '⚙';
  gearBtn.title = 'Show / hide columns';
  gearBtn.onclick = e => {
    e.stopPropagation();
    showColumnPickerMenu(e, EXPLORE_COLUMNS, cfgHiddenKey, rerender);
  };
  thGear.append(gearBtn);
  htr.append(thGear);

  thead.append(htr);
  table.append(thead);

  const tbody = document.createElement('tbody');
  lastDbSelectedIdx = -1;

  for (let rowIdx = 0; rowIdx < sortedGames.length; rowIdx++) {
    const g = sortedGames[rowIdx];
    const tr = document.createElement('tr');
    tr.draggable = false;
    tr._boardDbGame = g;
    tr.title = `${g.white} (${g.white_elo || '?'}) – ${g.black} (${g.black_elo || '?'}) · ${g.event || ''} (${g.year || ''})`;
    const shortRes = g.result === '1/2-1/2' ? '½-½' : g.result;
    const mwPath = g._myworkPath || (dbKey && dbKey !== 'baza' ? dbKey : '');
    const snId = mwPath ? (typeof g._myworkGameIndex === 'number' ? g._myworkGameIndex : g.id) : g.id;
    const snKey = mwPath ? `mw:${mwPath}#${snId}@${fenKey}` : `db:${snId}@${fenKey}`;
    const cachedSn = snippetCache.get(snKey);

    let html = '';
    if (enableMultiSelect) {
      html += `<td style="text-align:center;width:20px"><input type="checkbox" class="row-check" title="Select to merge into notation"></td>`;
    }
    const hc = key => hiddenCols.has(key) ? ' col-hidden' : '';
    html += `
      <td class="g-player${hc('white')}" data-col="white">${escHtml(g.white)}</td>
      <td class="g-elo${hc('white_elo')}" data-col="white_elo">${escHtml(g.white_elo || '—')}</td>
      <td class="g-player${hc('black')}" data-col="black">${escHtml(g.black)}</td>
      <td class="g-elo${hc('black_elo')}" data-col="black_elo">${escHtml(g.black_elo || '—')}</td>
      <td class="g-res${hc('result')}" data-col="result">${escHtml(shortRes)}</td>
      <td class="g-yr${hc('year')}" data-col="year">${escHtml(g.year || '—')}</td>
      <td class="g-elo${hc('moves')}" data-col="moves">${escHtml(g.moves || '—')}</td>
      <td class="g-eco${hc('eco')}" data-col="eco">${escHtml(g.eco || '')}</td>
      <td class="g-ev${hc('event')}" data-col="event">${escHtml(g.event || '')}</td>
      <td class="g-cat${hc('category')}" data-col="category">${escHtml(g.category || '')}</td>
      <td class="g-not${cachedSn ? ' loaded' : ''}${hc('notation')}" data-col="notation" data-sn-key="${escHtml(snKey)}" data-sn-id="${snId}" data-sn-mw="${escHtml(mwPath)}" title="${escHtml(cachedSn || '')}">${escHtml(cachedSn || '…')}</td>
      <td class="col-picker-th"></td>
    `;
    tr.innerHTML = html;

    const cb = tr.querySelector('.row-check');
    const setRowSelected = on => {
      if (!cb) return;
      cb.checked = on;
      tr.classList.toggle('selected-row', on);
      tr.draggable = on;
      if (on) dbSelectedGames.set(g.id, g);
      else dbSelectedGames.delete(g.id);
    };
    if (cb) {
      if (dbSelectedGames.has(g.id)) setRowSelected(true);
      cb.onclick = e => e.stopPropagation();
      cb.onchange = () => {
        setRowSelected(cb.checked);
        lastDbSelectedIdx = rowIdx;
        updateDbMergeBtn();
      };
      tr.ondragstart = e => {
        const multi = dbSelectedGames.has(g.id) && dbSelectedGames.size > 1;
        draggedDbGames = multi ? [...dbSelectedGames.values()] : [g];
        e.dataTransfer.effectAllowed = 'copy';
        e.dataTransfer.setData('text/plain', multi ? `${draggedDbGames.length} games` : `${g.white} - ${g.black}`);
      };
      tr.ondragend = () => {
        $('paneNotation')?.classList.remove('drop-target-active');
        setTimeout(() => { draggedDbGames = null; }, 50);
      };
    }

    const fetchThisGamePgn = async () => {
      if (g.pgn) return g.pgn;
      if (mwPath) {
        const idx = typeof g._myworkGameIndex === 'number' ? g._myworkGameIndex : g.id;
        return fetchSingleMyWorkGamePgn(mwPath, idx);
      }
      const data = await bridgeFetch(`/api/db/game/${g.id}`);
      return data.pgn;
    };

    tr.onclick = async e => {
      if (cb && (e.ctrlKey || e.metaKey)) {
        setRowSelected(!cb.checked);
        lastDbSelectedIdx = rowIdx;
        updateDbMergeBtn();
        return;
      }
      if (cb && e.shiftKey && lastDbSelectedIdx >= 0) {
        const lo = Math.min(lastDbSelectedIdx, rowIdx);
        const hi = Math.max(lastDbSelectedIdx, rowIdx);
        const rows = tbody.querySelectorAll('tr');
        for (let i = lo; i <= hi; i++) {
          const gi = sortedGames[i];
          const ri = rows[i];
          if (!gi || !ri) continue;
          const cbi = ri.querySelector('.row-check');
          if (cbi) cbi.checked = true;
          ri.classList.add('selected-row');
          dbSelectedGames.set(gi.id, gi);
        }
        updateDbMergeBtn();
        return;
      }
      if (cb && boardDbBoxSelected) clearBoxSelection('boardDb');
      const lbl = `${shortSurname(g.white)} – ${shortSurname(g.black)}`;
      try {
        const pgn = await fetchThisGamePgn();
        if (pgn) {
          previewDbGameInTemp(pgn, lbl);
          toast(`Previewing: ${g.white} – ${g.black} (click ↩ Restore to go back)`);
        }
      } catch (err) {
        toast(`Failed to load game: ${err.message}`);
      }
    };

    tr.oncontextmenu = e => {
      const lbl = `${shortSurname(g.white)} – ${shortSurname(g.black)}`;
      const items = [];
      if (cb && dbSelectedGames.size > 1) {
        items.push({
          label: `⊕ Merge ${dbSelectedGames.size} Selected Games into Notation`,
          action: async () => {
            await mergeDbGameObjects([...dbSelectedGames.values()]);
            dbSelectedGames.clear();
            updateDbMergeBtn();
            for (const c of container.querySelectorAll('.row-check')) c.checked = false;
            for (const r of container.querySelectorAll('tbody tr.selected-row')) r.classList.remove('selected-row');
          },
        });
      }
      items.push(
        { label: '⊕ Merge into Current Notation', action: async () => {
          const pgn = await fetchThisGamePgn();
          if (pgn) mergeGamesIntoCurrentStudy([{ pgn, meta: g }]);
        } },
        { label: '👁 Preview in Temp Board (at this move)', action: () => tr.click() },
        { label: '♟ Open in New Board Tab', action: async () => {
          const pgn = await fetchThisGamePgn();
          if (pgn) {
            const matchPly = findMatchingPly(pgn, (frozenDbFen || chess.fen()).split(' ').slice(0, 4).join(' '));
            const mwIdx = mwPath
              ? (typeof g._myworkGameIndex === 'number' ? g._myworkGameIndex : (typeof g.index === 'number' ? g.index : null))
              : null;
            openGameInTab(pgn, mwPath || null, lbl, matchPly !== null ? matchPly : 0, mwIdx);
          }
        } },
        'sep',
        ...[g.white, g.black].filter(n => n && n !== '?').map(n => ({ label: `Dossier: ${n}`, action: () => TalonDossier.open(n) })),
        { label: `🎯 Prepare against ${g.white} (White)`, action: () => launchPrepareAgainst({ dbKey: mwPath || 'baza', players: [g.white], color: 'white', flipBoard: true }) },
        { label: `🎯 Prepare against ${g.black} (Black)`, action: () => launchPrepareAgainst({ dbKey: mwPath || 'baza', players: [g.black], color: 'black', flipBoard: true }) },
        'sep',
        { label: '📋 Copy Full PGN', action: async () => {
          const pgn = await fetchThisGamePgn();
          if (pgn) copyText(pgn, 'Copied game PGN');
        } },
      );
      showContextMenu(e, items);
    };

    tbody.append(tr);
  }

  table.append(tbody);
  container.replaceChildren(table);
  TalonColumns.attach(table, `games.${sortStateKey}`, { sort: false });

  if (!hiddenCols.has('notation')) {
    attachLazySnippetObserver(container, tbody, dbKey, fromFen);
  }
}

// Column visibility & lazy snippet loader for Databases Manager (#dbmPreviewTable)
function applyDbmColumnVisibility() {
  const hidden = getHiddenColsSet('hiddenColsDbm');
  const tbl = $('dbmPreviewTable');
  if (!tbl) return;
  for (const th of tbl.querySelectorAll('thead th[data-col]')) {
    th.classList.toggle('col-hidden', hidden.has(th.dataset.col));
  }
  for (const td of tbl.querySelectorAll('tbody td[data-col]')) {
    td.classList.toggle('col-hidden', hidden.has(td.dataset.col));
  }
  if (!hidden.has('notation')) fetchVisibleDbmSnippets();
}

let dbmSnippetTimer = null;
function fetchVisibleDbmSnippets() {
  const hidden = getHiddenColsSet('hiddenColsDbm');
  if (hidden.has('notation')) return;
  if (dbmSnippetTimer) clearTimeout(dbmSnippetTimer);
  dbmSnippetTimer = setTimeout(async () => {
    dbmSnippetTimer = null;
    const tbody = $('dbmPreviewGames');
    if (!tbody) return;
    const cells = [...tbody.querySelectorAll('td.g-not:not(.loaded):not(.col-hidden)')];
    if (!cells.length) return;
    const byDbIds = [];
    const byMwPath = new Map();
    const lookup = new Map();
    for (const c of cells.slice(0, 60)) {
      const snKey = c.dataset.snKey;
      if (!snKey) continue;
      if (snippetCache.has(snKey)) {
        const txt = snippetCache.get(snKey);
        c.textContent = txt || '—';
        c.title = txt || '';
        c.classList.add('loaded');
        continue;
      }
      const id = Number(c.dataset.snId);
      const mw = c.dataset.snMw || '';
      if (!Number.isFinite(id)) continue;
      lookup.set(snKey, c);
      if (mw) {
        if (!byMwPath.has(mw)) byMwPath.set(mw, []);
        byMwPath.get(mw).push({ id, snKey });
      } else {
        byDbIds.push({ id, snKey });
      }
    }
    if (byDbIds.length) {
      try {
        const res = await bridgeFetch('/api/db/snippets', {
          method: 'POST',
          body: JSON.stringify({ game_ids: byDbIds.map(x => x.id), plies: 14 }),
        });
        const map = res.snippets || {};
        for (const it of byDbIds) {
          const txt = map[String(it.id)] || '';
          putSnippetCache(it.snKey, txt);
          const c = lookup.get(it.snKey);
          if (c) { c.textContent = txt || '—'; c.title = txt || ''; c.classList.add('loaded'); }
        }
      } catch {}
    }
    for (const [mw, list] of byMwPath.entries()) {
      try {
        const res = await bridgeFetch('/api/mywork/snippets', {
          method: 'POST',
          body: JSON.stringify({ path: mw, game_indices: list.map(x => x.id), plies: 14 }),
        });
        const map = res.snippets || {};
        for (const it of list) {
          const txt = map[String(it.id)] || '';
          putSnippetCache(it.snKey, txt);
          const c = lookup.get(it.snKey);
          if (c) { c.textContent = txt || '—'; c.title = txt || ''; c.classList.add('loaded'); }
        }
      } catch {}
    }
  }, 45);
}

// Wire #dbmColsBtn and right-click on #dbmPreviewTable headers
if ($('dbmColsBtn')) {
  $('dbmColsBtn').onclick = e => showColumnPickerMenu(e, DBM_COLUMN_DEFS, 'hiddenColsDbm', applyDbmColumnVisibility);
}
for (const th of document.querySelectorAll('#dbmPreviewTable thead th[data-col]')) {
  th.oncontextmenu = e => showColumnPickerMenu(e, DBM_COLUMN_DEFS, 'hiddenColsDbm', applyDbmColumnVisibility);
}
applyDbmColumnVisibility();

// --- 3. Prepare Against Feature (Board/Explore Prep Tab + Databases Players Tab) ---
const prepState = {
  dbKey: '',
  players: [], // [{ id?: number, name: string }]
  color: 'white',
  reqSeq: 0,
};

async function syncPrepDbOptions() {
  const sel = $('prepDbSelect');
  if (!sel) return;
  const want = prepState.dbKey || cfg.defaultRefDb || '';
  const chosen = await populateDefaultRefDbSelect(sel, want || null, false);
  prepState.dbKey = chosen;
}

function renderPrepChips() {
  const bar = $('prepChipsBar');
  if (!bar) return;
  if (!prepState.players.length) {
    bar.hidden = true;
    bar.innerHTML = '';
    return;
  }
  bar.hidden = false;
  const frag = document.createDocumentFragment();
  const lbl = document.createElement('span');
  lbl.style.color = 'var(--muted)';
  lbl.textContent = prepState.players.length > 1 ? 'Merged players:' : 'Opponent:';
  frag.append(lbl);
  for (let i = 0; i < prepState.players.length; i++) {
    const p = prepState.players[i];
    const chip = document.createElement('span');
    chip.className = 'prep-chip';
    chip.innerHTML = `${escHtml(p.name)} <button type="button" title="Remove">✕</button>`;
    chip.querySelector('button').onclick = () => {
      prepState.players.splice(i, 1);
      renderPrepChips();
      loadPrepDatabase();
    };
    frag.append(chip);
  }
  const clr = document.createElement('button');
  clr.type = 'button';
  clr.style.cssText = 'margin-left:auto;font-size:11px;color:var(--muted)';
  clr.textContent = 'Clear';
  clr.onclick = () => {
    prepState.players = [];
    if ($('prepPlayerInput')) $('prepPlayerInput').value = '';
    renderPrepChips();
    if ($('prepOpeningTree')) $('prepOpeningTree').innerHTML = '<div class="empty">Type an opponent name above to prepare against them.</div>';
    if ($('prepMatchingGames')) $('prepMatchingGames').innerHTML = '';
    if ($('prepStatusBadge')) $('prepStatusBadge').textContent = 'Pick a player';
  };
  frag.append(clr);
  bar.replaceChildren(frag);
}

function renderPrepOpeningTree(moves) {
  const treeEl = $('prepOpeningTree');
  if (!treeEl) return;
  if (!moves || !moves.length) {
    treeEl.innerHTML = '<div class="empty">No moves found for this player in this position.</div>';
    return;
  }
  const frag = document.createDocumentFragment();
  const head = document.createElement('div');
  head.className = 'db-tree-head';
  head.innerHTML = '<span>Move</span><span>#</span><span>WDL</span><span>Scr</span><span>Last</span>';
  frag.append(head);

  for (const m of moves) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'db-move';
    btn.dataset.san = m.san;
    const score = (m.w + m.d * 0.5).toFixed(0) + '%';
    btn.innerHTML = `
      <span class="db-san">${escHtml(m.san)}</span>
      <span class="db-cnt">${m.games}</span>
      <div class="wdl-bar" title="White ${m.w}% · Draw ${m.d}% · Black ${m.l}%">
        <div class="w" style="width:${m.w}%"></div>
        <div class="d" style="width:${m.d}%"></div>
        <div class="l" style="width:${m.l}%"></div>
      </div>
      <span class="db-score">${score}</span>
      <span class="db-elo">${m.last_year || m.elo || '—'}</span>
    `;
    btn.onclick = () => playMove(m.uci || m.san);
    frag.append(btn);
  }
  treeEl.replaceChildren(frag);
}

let prepAbortCtrl = null;
async function loadPrepDatabase() {
  const seq = ++prepState.reqSeq;
  const originBoardId = activeBoardId;
  if (prepAbortCtrl) {
    prepAbortCtrl.abort();
    prepAbortCtrl = null;
  }
  const ctrl = new AbortController();
  prepAbortCtrl = ctrl;
  const badge = $('prepStatusBadge');
  const treeEl = $('prepOpeningTree');
  const gamesEl = $('prepMatchingGames');
  const typed = ($('prepPlayerInput')?.value || '').trim();
  const dbKey = $('prepDbSelect')?.value || prepState.dbKey;

  if (!dbKey) {
    await syncPrepDbOptions();
  }
  const activeKey = $('prepDbSelect')?.value || prepState.dbKey;
  if (!activeKey) {
    if (badge) badge.textContent = 'No DB available';
    return;
  }

  const playerIds = prepState.players.filter(p => typeof p.id === 'number').map(p => p.id);
  const playerNames = prepState.players.length
    ? prepState.players.map(p => p.name)
    : (typed ? typed.split('|').map(s => s.trim()).filter(Boolean) : []);

  if (!playerIds.length && !playerNames.length) {
    if (badge) badge.textContent = 'Pick a player';
    if (treeEl) treeEl.innerHTML = '<div class="empty">Type an opponent name above (or pick from Players tab) to load their repertoire.</div>';
    if (gamesEl) gamesEl.innerHTML = '';
    return;
  }

  if (badge) badge.textContent = 'Loading…';
  const queryFen = frozenDbFen || chess.fen();

  try {
    let data;
    if (activeKey === 'baza') {
      const qs = new URLSearchParams({
        fen: queryFen,
        color: prepState.color,
        limit: '250',
      });
      if (playerIds.length) qs.set('player_ids', playerIds.join(','));
      else qs.set('players', playerNames.join('|'));
      data = await bridgeFetch(`/api/db/prepare?${qs}`, { signal: ctrl.signal });
    } else {
      const qs = new URLSearchParams({
        path: activeKey,
        fen: queryFen,
        color: prepState.color,
        players: playerNames.join('|'),
        limit: '250',
      });
      data = await bridgeFetch(`/api/mywork/prepare?${qs}`, { signal: ctrl.signal });
    }
    if (seq !== prepState.reqSeq || activeBoardId !== originBoardId) return;
    const colLbl = prepState.color === 'white' ? 'W' : prepState.color === 'black' ? 'B' : 'W+B';
    if (badge) {
      badge.textContent = `${data.matched_games.toLocaleString()} / ${data.total_player_games.toLocaleString()} (${colLbl}) · ${data.elapsed_ms.toFixed(0)}ms`;
    }
    const tabBtn = $('tabPrep');
    if (tabBtn) {
      const shortName = (playerNames[0] || 'Prep').split(',')[0];
      tabBtn.textContent = `🎯 ${shortName} (${colLbl})`;
    }
    renderPrepOpeningTree(data.moves || []);
    const games = (data.games || []).map(g => activeKey !== 'baza' ? { ...g, _myworkPath: activeKey, _myworkGameIndex: g.id } : g);
    renderSortableGamesTable({
      container: gamesEl,
      games,
      dbKey: activeKey,
      fromFen: queryFen,
      cfgHiddenKey: 'hiddenColsPrep',
      sortStateKey: 'prep',
      enableMultiSelect: true,
    });
  } catch (err) {
    if (err?.name === 'AbortError' || seq !== prepState.reqSeq || activeBoardId !== originBoardId) return;
    if (badge) badge.textContent = 'Error';
    if (treeEl) treeEl.innerHTML = `<div class="empty">${escHtml(err.message)}</div>`;
  }
}

async function launchPrepareAgainst({ dbKey, players, color = 'white', flipBoard = true }) {
  const cat = await fetchDbCatalog();
  const targetDb = dbKey || getEffectiveDefaultRefDbKey(cat.mwFiles, cat.hasRefIndex);
  prepState.dbKey = targetDb;
  prepState.color = color;
  prepState.players = (players || []).map(p => typeof p === 'string' ? { name: p } : p);

  // Switch to Board view and activate Prep tab
  switchMainView('board');
  for (const b of document.querySelectorAll('.seg-tab[data-dbtab]')) {
    b.classList.toggle('active', b.dataset.dbtab === 'prep');
  }
  if ($('refDbView')) $('refDbView').hidden = true;
  if ($('myWorkView')) $('myWorkView').hidden = true;
  if ($('prepDbView')) $('prepDbView').hidden = false;

  for (const b of document.querySelectorAll('.prep-color-seg .seg-tab')) {
    b.classList.toggle('active', b.dataset.prepColor === color);
  }
  await syncPrepDbOptions();
  if ($('prepDbSelect') && targetDb) $('prepDbSelect').value = targetDb;
  if ($('prepPlayerInput')) $('prepPlayerInput').value = '';
  renderPrepChips();

  // Orient board to face the opponent (preparing vs White => play Black at bottom)
  if (flipBoard) {
    const wantFlip = color === 'white';
    if (flipped !== wantFlip) {
      flipped = wantFlip;
      renderBoard();
    }
  }
  loadPrepDatabase();
}

// Wire Prep tab controls
let prepSugTimer = null;
if ($('prepPlayerInput')) {
  $('prepPlayerInput').addEventListener('input', () => {
    const q = $('prepPlayerInput').value.trim();
    const box = $('prepPlayerSuggest');
    if (prepSugTimer) clearTimeout(prepSugTimer);
    if (q.length < 2) {
      if (box) box.hidden = true;
      return;
    }
    prepSugTimer = setTimeout(async () => {
      const activeKey = $('prepDbSelect')?.value || prepState.dbKey;
      if (!activeKey) return;
      try {
        const url = activeKey === 'baza'
          ? `/api/db/players?q=${encodeURIComponent(q)}&limit=18`
          : `/api/mywork/players?path=${encodeURIComponent(activeKey)}&q=${encodeURIComponent(q)}&limit=18`;
        const data = await bridgeFetch(url);
        const list = data.players || [];
        if (!box) return;
        if (!list.length) {
          box.innerHTML = '<div class="empty" style="padding:6px">No matching players</div>';
          box.hidden = false;
          return;
        }
        const frag = document.createDocumentFragment();
        for (const p of list) {
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.className = 'prep-sug-item';
          btn.innerHTML = `<span>${escHtml(p.name)}</span><span class="prep-sug-meta">${p.total}g · ${p.max_elo || '—'}</span>`;
          btn.onmousedown = e => {
            e.preventDefault();
            const entry = activeKey === 'baza' ? { id: p.id, name: p.name } : { name: p.name };
            if (!prepState.players.some(x => x.name === entry.name && x.id === entry.id)) {
              prepState.players.push(entry);
            }
            $('prepPlayerInput').value = '';
            box.hidden = true;
            renderPrepChips();
            loadPrepDatabase();
          };
          frag.append(btn);
        }
        box.replaceChildren(frag);
        box.hidden = false;
      } catch {}
    }, 180);
  });

  $('prepPlayerInput').addEventListener('keydown', e => {
    if (e.key === 'Enter') {
      e.preventDefault();
      if ($('prepPlayerSuggest')) $('prepPlayerSuggest').hidden = true;
      const val = $('prepPlayerInput').value.trim();
      if (val && !prepState.players.some(x => x.name.toLowerCase() === val.toLowerCase())) {
        prepState.players.push({ name: val });
        $('prepPlayerInput').value = '';
        renderPrepChips();
      }
      loadPrepDatabase();
    } else if (e.key === 'Escape') {
      if ($('prepPlayerSuggest')) $('prepPlayerSuggest').hidden = true;
    }
  });
  $('prepPlayerInput').addEventListener('blur', () => {
    setTimeout(() => { if ($('prepPlayerSuggest')) $('prepPlayerSuggest').hidden = true; }, 160);
  });
}

if ($('prepDbSelect')) {
  $('prepDbSelect').onchange = () => {
    prepState.dbKey = $('prepDbSelect').value;
    // Clear numeric IDs if switching DBs since string IDs are DB-specific
    prepState.players = prepState.players.map(p => ({ name: p.name }));
    renderPrepChips();
    if (prepState.players.length || ($('prepPlayerInput')?.value || '').trim()) loadPrepDatabase();
  };
}
for (const btn of document.querySelectorAll('.prep-color-seg .seg-tab')) {
  btn.onclick = () => {
    prepState.color = btn.dataset.prepColor;
    for (const b of document.querySelectorAll('.prep-color-seg .seg-tab')) b.classList.toggle('active', b === btn);
    if (prepState.players.length || ($('prepPlayerInput')?.value || '').trim()) loadPrepDatabase();
  };
}
if ($('prepRunBtn')) $('prepRunBtn').onclick = () => {
  const val = ($('prepPlayerInput')?.value || '').trim();
  if (val && !prepState.players.some(x => x.name.toLowerCase() === val.toLowerCase())) {
    prepState.players.push({ name: val });
    $('prepPlayerInput').value = '';
    renderPrepChips();
  }
  loadPrepDatabase();
};
if ($('prepFlipBtn')) $('prepFlipBtn').onclick = () => { flipped = !flipped; renderBoard(); };

// --- 4. Databases Manager: Games | Players Sub-tabs ---
let dbmActiveSubTab = 'games';
const dbmCheckedPlayers = new Map(); // key -> { id?, name }

function updateDbmPrepButtons() {
  const cnt = dbmCheckedPlayers.size;
  const hasAny = cnt > 0 || !!$('dbmPlayersBody')?.querySelector('tr.active-row');
  if ($('dbmPrepWhiteBtn')) {
    $('dbmPrepWhiteBtn').disabled = !hasAny;
    $('dbmPrepWhiteBtn').textContent = cnt > 1 ? `🎯 Prepare vs White (${cnt})` : '🎯 Prepare vs White';
  }
  if ($('dbmPrepBlackBtn')) {
    $('dbmPrepBlackBtn').disabled = !hasAny;
    $('dbmPrepBlackBtn').textContent = cnt > 1 ? `🎯 Prepare vs Black (${cnt})` : '🎯 Prepare vs Black';
  }
}

function switchDbmSubTab(sub) {
  dbmActiveSubTab = sub;
  for (const b of document.querySelectorAll('#dbmSubTabs .seg-tab')) {
    b.classList.toggle('active', b.dataset.dbmsub === sub);
  }
  if ($('dbmGamesWrap')) $('dbmGamesWrap').hidden = sub !== 'games';
  if ($('dbmPlayersWrap')) $('dbmPlayersWrap').hidden = sub !== 'players';
  if ($('dbmGamesTools')) $('dbmGamesTools').hidden = sub !== 'games';
  if ($('dbmPlayersTools')) $('dbmPlayersTools').hidden = sub !== 'players';
  if (sub === 'players') loadDbmPlayersList();
}

for (const b of document.querySelectorAll('#dbmSubTabs .seg-tab')) {
  b.onclick = () => switchDbmSubTab(b.dataset.dbmsub);
}

let dbmPlayersSeq = 0;
async function loadDbmPlayersList() {
  const seq = ++dbmPlayersSeq;
  const tbody = $('dbmPlayersBody');
  if (!tbody) return;
  dbmCheckedPlayers.clear();
  updateDbmPrepButtons();
  tbody.innerHTML = '<tr><td colspan="8" style="color:var(--muted);padding:12px">Indexing players…</td></tr>';

  const q = ($('dbmPlayerFilterInput')?.value || '').trim();
  const sort = $('dbmPlayerSortSelect')?.value || 'games';
  const mwPath = dbmCurrentMyWorkPath || null;

  try {
    const url = mwPath
      ? `/api/mywork/players?path=${encodeURIComponent(mwPath)}&q=${encodeURIComponent(q)}&sort=${encodeURIComponent(sort)}&limit=150`
      : `/api/db/players?q=${encodeURIComponent(q)}&sort=${encodeURIComponent(sort)}&limit=150`;
    const data = await bridgeFetch(url);
    if (seq !== dbmPlayersSeq) return;
    const players = data.players || [];
    if (!players.length) {
      tbody.innerHTML = '<tr><td colspan="8" style="color:var(--muted);padding:12px">No players found.</td></tr>';
      return;
    }
    const frag = document.createDocumentFragment();
    for (const p of players) {
      const tr = document.createElement('tr');
      const pKey = mwPath ? p.name : String(p.id);
      const pObj = mwPath ? { name: p.name } : { id: p.id, name: p.name };
      tr._playerObj = pObj;
      tr.innerHTML = `
        <td style="text-align:center"><input type="checkbox" class="row-check" title="Select to merge spellings"></td>
        <td class="g-player" title="${escHtml(p.name)}">${escHtml(p.name)}</td>
        <td class="g-elo">${p.total.toLocaleString()}</td>
        <td class="g-elo">${p.white.toLocaleString()}</td>
        <td class="g-elo">${p.black.toLocaleString()}</td>
        <td class="g-elo">${p.max_elo || '—'}</td>
        <td class="g-yr">${p.last_year || '—'}</td>
        <td style="text-align:right;white-space:nowrap">
          ${mwPath ? '' : '<button type="button" class="prep-mini-btn" data-pd>Dossier</button>'}
          <button type="button" class="prep-mini-btn" data-pw>vs White</button>
          <button type="button" class="prep-mini-btn" data-pb>vs Black</button>
        </td>
      `;
      const cb = tr.querySelector('.row-check');
      cb.onclick = e => e.stopPropagation();
      cb.onchange = () => {
        if (cb.checked) dbmCheckedPlayers.set(pKey, pObj);
        else dbmCheckedPlayers.delete(pKey);
        tr.classList.toggle('selected-row', cb.checked);
        updateDbmPrepButtons();
      };
      if (!mwPath) tr.querySelector('[data-pd]').onclick = e => { e.stopPropagation(); TalonDossier.open(p.name); };
      tr.querySelector('[data-pw]').onclick = e => {
        e.stopPropagation();
        launchPrepareAgainst({ dbKey: mwPath || 'baza', players: [pObj], color: 'white', flipBoard: true });
      };
      tr.querySelector('[data-pb]').onclick = e => {
        e.stopPropagation();
        launchPrepareAgainst({ dbKey: mwPath || 'baza', players: [pObj], color: 'black', flipBoard: true });
      };
      tr.onclick = () => {
        for (const r of tbody.querySelectorAll('tr')) r.classList.remove('active-row');
        tr.classList.add('active-row');
        updateDbmPrepButtons();
        if ($('dbmMiniInfo')) {
          $('dbmMiniInfo').textContent = `${p.name} · ${p.total.toLocaleString()} games (${p.white} W / ${p.black} B) · Peak Elo: ${p.max_elo || '—'}`;
        }
      };
      tr.ondblclick = () => {
        if (!mwPath) return TalonDossier.open(p.name);
        launchPrepareAgainst({ dbKey: mwPath || 'baza', players: [pObj], color: 'white', flipBoard: true });
      };
      frag.append(tr);
    }
    tbody.replaceChildren(frag);
  } catch (err) {
    if (seq !== dbmPlayersSeq) return;
    tbody.innerHTML = `<tr><td colspan="8" style="color:var(--muted);padding:12px">${escHtml(err.message)}</td></tr>`;
  }
}

function getSelectedDbmPlayers() {
  if (dbmCheckedPlayers.size > 0) return [...dbmCheckedPlayers.values()];
  const active = $('dbmPlayersBody')?.querySelector('tr.active-row');
  return active?._playerObj ? [active._playerObj] : [];
}

if ($('dbmPrepWhiteBtn')) {
  $('dbmPrepWhiteBtn').onclick = () => {
    const list = getSelectedDbmPlayers();
    if (list.length) launchPrepareAgainst({ dbKey: dbmCurrentMyWorkPath || 'baza', players: list, color: 'white', flipBoard: true });
  };
}
if ($('dbmPrepBlackBtn')) {
  $('dbmPrepBlackBtn').onclick = () => {
    const list = getSelectedDbmPlayers();
    if (list.length) launchPrepareAgainst({ dbKey: dbmCurrentMyWorkPath || 'baza', players: list, color: 'black', flipBoard: true });
  };
}
let dbmPlayerFilterTimer = null;
if ($('dbmPlayerFilterInput')) {
  $('dbmPlayerFilterInput').oninput = () => {
    if (dbmPlayerFilterTimer) clearTimeout(dbmPlayerFilterTimer);
    dbmPlayerFilterTimer = setTimeout(loadDbmPlayersList, 200);
  };
}
if ($('dbmPlayerSortSelect')) $('dbmPlayerSortSelect').onchange = loadDbmPlayersList;

// --- 5. Home Page Layouts A, B, and C ---
let homeFilterQuery = '';
let homeLayoutAViewMode = cfg.homeViewMode === 'list' ? 'list' : 'grid';
let homeSelectedCardKeys = new Set();
let homeShowAllCards = false;
let homeLastMarqueeEndTs = 0;
let syncHomeCards = () => {};
const HOME_CARD_LIMIT = 24;

// What a drag box selects: the cards, or the rows of the list.
const CARD_BOX = {
  items: '.home-db-card[data-db-key]',
  key: card => card.dataset.dbKey,
  get: () => homeSelectedCardKeys,
  set: keys => { homeSelectedCardKeys = keys; },
};
const ROW_BOX = {
  items: '#dbmDbList tr:has(.db-select-check)',
  key: row => row.querySelector('.db-select-check').dataset.dbKey,
  get: () => dbmSelectedDbs,
  set: keys => {
    dbmSelectedDbs.clear();
    for (const key of keys) dbmSelectedDbs.add(key);
  },
};

function attachHomeCardMarquee(gridEl, onSync, target = CARD_BOX) {
  if (!gridEl || gridEl.dataset.marqueeWired) return;
  gridEl.dataset.marqueeWired = '1';
  gridEl.addEventListener('mousedown', e => {
    if (e.button !== 0) return;
    if (e.target.closest('button, input, select, a, thead, summary, .home-bulk-bar')) return;
    if (!gridEl.querySelector(target.items)) return;
    if (e.target === gridEl && e.offsetX >= gridEl.clientWidth) return; // The scroll bar
    const startX = e.clientX;
    const startY = e.clientY;
    const additive = e.ctrlKey || e.metaKey || e.shiftKey;
    const baseSelection = additive ? new Set(target.get()) : new Set();
    let box = null;
    let dragging = false;

    const onMove = ev => {
      const dx = ev.clientX - startX;
      const dy = ev.clientY - startY;
      if (!dragging && Math.hypot(dx, dy) > 6) {
        dragging = true;
        box = document.createElement('div');
        box.className = 'home-marquee-box';
        document.body.classList.add('marquee-dragging');
        getSelection().removeAllRanges();
        document.body.append(box);
      }
      if (!dragging || !box) return;
      ev.preventDefault();
      const left = Math.min(startX, ev.clientX);
      const top = Math.min(startY, ev.clientY);
      const right = Math.max(startX, ev.clientX);
      const bottom = Math.max(startY, ev.clientY);
      box.style.left = `${left}px`;
      box.style.top = `${top}px`;
      box.style.width = `${right - left}px`;
      box.style.height = `${bottom - top}px`;

      const next = new Set(baseSelection);
      for (const item of gridEl.querySelectorAll(target.items)) {
        const r = item.getBoundingClientRect();
        const hit = !(r.right < left || r.left > right || r.bottom < top || r.top > bottom);
        if (hit) next.add(target.key(item));
      }
      target.set(next);
      onSync();
    };

    const onUp = () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
      if (box) box.remove();
      document.body.classList.remove('marquee-dragging');
      if (dragging) {
        homeLastMarqueeEndTs = Date.now();
        onSync();
      } else if (!additive && !e.target.closest(target.items) && target.get().size > 0) {
        target.set(new Set());
        onSync();
      }
    };

    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  });
}

attachHomeCardMarquee($('dbmListWrap'), () => {
  for (const cb of document.querySelectorAll('#dbmDbList .db-select-check')) cb.checked = dbmSelectedDbs.has(cb.dataset.dbKey);
  syncDbListChecks();
}, ROW_BOX);

function buildHomeBulkBar(getVisibleKeys, onSync) {
  const bar = document.createElement('div');
  bar.className = 'home-bulk-bar';
  bar.hidden = true;

  const update = () => {
    const n = homeSelectedCardKeys.size;
    bar.hidden = n === 0;
    if (n === 0) return;
    const isHiddenView = dbmActiveSource === 'hidden';
    const selKeys = [...homeSelectedCardKeys];
    const trashableCount = selKeys.filter(k => k !== 'baza' && !TalonDatabases.has(k)).length;
    bar.innerHTML = `
      <span class="home-bulk-count"><b>${n}</b> selected</span>
      <button type="button" class="outline-btn" data-bh-hide>${TalonLibrary.icon('eye')}${isHiddenView ? 'Unhide' : 'Hide'} (${n})</button>
      ${trashableCount > 0 ? `<button type="button" class="danger-btn" data-bh-del>${TalonLibrary.icon('trash')}Delete (${trashableCount})</button>` : ''}
      <button type="button" class="outline-btn" data-bh-all>Select Visible</button>
      <button type="button" class="outline-btn" data-bh-clear>✕ Clear</button>
    `;
    bar.querySelector('[data-bh-hide]').onclick = () => {
      const keys = [...homeSelectedCardKeys];
      homeSelectedCardKeys.clear();
      toggleHideDatabases(keys, !isHiddenView);
    };
    const delBtn = bar.querySelector('[data-bh-del]');
    if (delBtn) {
      delBtn.onclick = () => trashDatabases([...homeSelectedCardKeys]);
    }
    bar.querySelector('[data-bh-all]').onclick = () => {
      for (const k of getVisibleKeys()) homeSelectedCardKeys.add(k);
      onSync();
    };
    bar.querySelector('[data-bh-clear]').onclick = () => {
      homeSelectedCardKeys.clear();
      onSync();
    };
  };

  bar._update = update;
  return bar;
}

function applyHomeLayout(layout) {
  const norm = layout === 'B' ? 'B' : 'A';
  const view = $('databasesView');
  if (view) {
    view.dataset.homeLayout = norm;
    view.classList.toggle('show-list-mode', norm === 'A' && homeLayoutAViewMode === 'list');
  }
  for (const b of document.querySelectorAll('#dbmViewModeToggle button')) {
    b.classList.toggle('active', b.dataset.am === homeLayoutAViewMode);
  }
}

for (const b of document.querySelectorAll('#dbmViewModeToggle button')) {
  b.onclick = () => {
    homeLayoutAViewMode = b.dataset.am;
    cfg.homeViewMode = homeLayoutAViewMode;
    writeJSON(STORAGE_CFG, cfg);
    applyHomeLayout(cfg.homeLayout || 'A');
  };
}
function toggleSmallDbs() {
  cfg.hideSmallDbs = !cfg.hideSmallDbs;
  writeJSON(STORAGE_CFG, cfg);
  loadDatabasesWindow();
}
if ($('dbmTogglePrepBtn')) {
  $('dbmTogglePrepBtn').onclick = () => {
    cfg.showPrepHero = !cfg.showPrepHero;
    writeJSON(STORAGE_CFG, cfg);
    renderPrepPanel(true);
  };
}
$('dbmQuickFilterInput').onkeydown = e => {
  if (e.key === 'Enter' && homeFilterQuery.trim()) {
    e.preventDefault();
    openFilterDialog(homeFilterQuery.trim());
  }
};
$('findPlayerGames').onclick = () => openFilterDialog(homeFilterQuery.trim());
$('openPlayerDossier').onclick = () => TalonDossier.find(homeFilterQuery);
if ($('dbmQuickFilterInput')) {
  $('dbmQuickFilterInput').oninput = () => {
    homeFilterQuery = $('dbmQuickFilterInput').value;
    const ql = homeFilterQuery.trim().toLowerCase();
    $('findPlayerGames').hidden = !ql;
    $('openPlayerDossier').hidden = !ql;
    $('findPlayerGames').textContent = 'Find games →';
    for (const tr of document.querySelectorAll('#dbmDbList tr')) {
      const txt = (tr.textContent || '').toLowerCase();
      tr.style.display = (!ql || txt.includes(ql)) ? '' : 'none';
    }
    if (typeof window.__rerenderHomeGrid === 'function') window.__rerenderHomeGrid();
  };
}

let compactLibraryTab = 'quick';

function renderCompactLibrary(dash, ctx) {
  const tabs = document.createElement('div');
  tabs.className = 'library-tabs';
  const table = document.createElement('table');
  table.className = 'library-table';
  table.innerHTML = '<thead><tr><th></th><th>Database</th><th>Format</th><th>Games</th><th>Modified</th></tr></thead>';
  const body = table.createTBody();
  TalonColumns.attach(table, 'library', { watch: true });
  const footer = document.createElement('div');
  footer.className = 'library-count';
  const pinned = new Set(ctx.pinnedList);
  const entries = ctx.dbs.map(db => ({ ...db, folder: db.key.includes('/') ? db.key.slice(0, db.key.lastIndexOf('/')) : '' }));
  const byKey = new Map(entries.map(db => [db.key, db]));
  const quick = [...pinned, ...ctx.recentDbs.filter(item => !pinned.has(item.key)).slice(0, 5).map(item => item.key)];
  if (!quick.some(key => byKey.has(key))) quick.push(...entries.slice(0, 5).map(db => db.key));
  function draw() {
    const query = homeFilterQuery.trim().toLowerCase();
    const mode = query || dbmActiveSource !== 'baza' ? 'all' : compactLibraryTab;
    const list = mode === 'all' ? entries : (mode === 'pinned' ? ctx.pinnedList : quick).map(key => byKey.get(key)).filter(Boolean);
    const visible = list.filter(db => !query || (db.title + ' ' + db.folder).toLowerCase().includes(query));
    for (const button of tabs.children) button.classList.toggle('active', button.value === mode);
    const rows = document.createDocumentFragment();
    for (const db of visible) {
      const row = document.createElement('tr');
      const pin = document.createElement('button');
      pin.type = 'button';
      pin.textContent = db.isPinned ? '★' : '☆';
      pin.title = (db.isPinned ? 'Unpin ' : 'Pin ') + db.title;
      pin.onclick = () => togglePinDb(db.key, db.title);
      row.insertCell().append(pin);
      const open = document.createElement('button');
      open.type = 'button';
      open.textContent = db.title;
      open.title = db.key;
      open.onclick = db.onOpen;
      const name = row.insertCell();
      name.append(open);
      if (db.folder) {
        const folder = document.createElement('small');
        folder.textContent = db.folder;
        name.append(folder);
      }
      row.insertCell().textContent = db.isRef ? 'Reference' : db.fmt;
      row.insertCell().textContent = db.gamesStr;
      row.insertCell().innerHTML = db.isRef ? '—' : TalonLibrary.dateHtml(db.modMs);
      row.onclick = e => { if (!e.target.closest('button')) db.onOpen(); };
      rows.append(row);
    }
    body.replaceChildren(rows);
    footer.textContent = visible.length + ' of ' + entries.length + ' databases';
    if (!visible.length && !query) footer.textContent += ' · Choose All databases and star a collection to pin it.';
  }
  for (const [key, label] of [['quick', 'Quick access'], ['pinned', 'Pinned'], ['all', 'All databases']]) {
    const button = document.createElement('button');
    button.type = 'button';
    button.value = key;
    button.textContent = label;
    button.onclick = () => {
      compactLibraryTab = key;
      $('dbmQuickFilterInput').value = '';
      $('dbmQuickFilterInput').oninput();
      if (dbmActiveSource !== 'baza') {
        dbmActiveSource = 'baza';
        loadDatabasesWindow();
      }
    };
    tabs.append(button);
  }
  dash.replaceChildren(tabs, table, footer);
  window.__rerenderHomeGrid = draw;
  draw();
}

// The Prepare panel sits above the list in every layout, so its button always has something to toggle.
let homePrepCtx = null;
function renderPrepPanel(focus = false) {
  const host = $('dbmPrepHost');
  const open = Boolean(cfg.showPrepHero);
  host.hidden = !open;
  $('dbmTogglePrepBtn').classList.toggle('active', open);
  $('dbmTogglePrepBtn').setAttribute('aria-expanded', String(open));
  if (!open) return;
  if (!host.firstChild) {
    host.innerHTML = `
      <div class="home-quick-prep">
        <span class="home-qp-title">🎯 Prepare Against</span>
        <input type="search" class="home-qp-input" placeholder="Opponent name (e.g. Carlsen, Nakamura)…" autocomplete="off">
        <select class="home-qp-select" title="Database to look the opponent up in"></select>
        <button type="button" class="home-qp-btn primary" data-qp-dossier title="Their results, openings and habits in the reference database">Dossier</button>
        <button type="button" class="home-qp-btn" data-qp="white">vs White</button>
        <button type="button" class="home-qp-btn" data-qp="black">vs Black</button>
      </div>`;
    const input = host.querySelector('input');
    const go = color => {
      const name = input.value.trim();
      if (!name) { input.focus(); toast('Enter an opponent name to prepare against'); return; }
      launchPrepareAgainst({ dbKey: host.querySelector('select').value, players: [name], color, flipBoard: true });
    };
    const dossier = () => input.value.trim() ? TalonDossier.find(input.value) : input.focus();
    host.querySelector('[data-qp-dossier]').onclick = dossier;
    for (const b of host.querySelectorAll('[data-qp]')) b.onclick = () => go(b.dataset.qp);
    input.onkeydown = e => { if (e.key === 'Enter') { e.preventDefault(); dossier(); } };
  }
  if (homePrepCtx) {
    const select = host.querySelector('select');
    const { allMwFiles, hasRefIndex, refTitle } = homePrepCtx;
    const opts = allMwFiles.map(f => new Option(f.name.replace(/\.pgn$/i, ''), f.path));
    if (hasRefIndex) opts.unshift(new Option(refTitle, 'baza'));
    if (!opts.length) opts.push(new Option('No DBs yet', ''));
    const wanted = select.value || getEffectiveDefaultRefDbKey(allMwFiles, hasRefIndex);
    select.replaceChildren(...opts);
    if (opts.some(o => o.value === wanted)) select.value = wanted;
  }
  if (focus) host.querySelector('input').focus();
}

function renderHomeDashboard(ctx) {
  window.__rerenderHomeGrid = null;
  homePrepCtx = ctx;
  renderPrepPanel();
  const dash = $('dbmHomeDashboard');
  if (!dash) return;
  const layout = cfg.homeLayout || 'A';
  applyHomeLayout(layout);

  // For special sidebar views (trash / recent-games), show the table directly
  if (dbmActiveSource === 'trash' || dbmActiveSource === 'recent-games') {
    dash.innerHTML = '';
    if ($('dbmListWrap')) $('dbmListWrap').style.display = 'block';
    return;
  }
  if ($('dbmListWrap')) $('dbmListWrap').style.display = '';

  const defaultRefKey = getEffectiveDefaultRefDbKey(ctx.allMwFiles, ctx.hasRefIndex);

  const openRecentGame = async rg => {
    const titleTxt = rg.white && rg.black && (rg.white !== '?' || rg.black !== '?')
      ? `${rg.white} – ${rg.black}` : (rg.title || 'Game');
    try {
      if (rg.myworkPath && rg.gameIndex != null) {
        const pgn = await fetchSingleMyWorkGamePgn(rg.myworkPath, rg.gameIndex);
        openGameInTab(pgn, rg.myworkPath, titleTxt, null, rg.gameIndex);
        switchMainView('board');
      } else if (rg.pgn) {
        openGameInTab(rg.pgn, null, titleTxt);
        switchMainView('board');
      }
    } catch (err) { toast(`Open failed: ${err.message}`); }
  };

  const makeDbCard = (db, onSelectionChange = null) => {
    const isDefRef = db.key === defaultRefKey;
    const card = document.createElement('div');
    card.dataset.dbKey = db.key;
    card.className = 'home-db-card' + (isDefRef ? ' is-default-ref' : '') + (homeSelectedCardKeys.has(db.key) ? ' is-selected' : '');
    card.innerHTML = TalonLibrary.cardHtml(db, isDefRef);
    card.tabIndex = 0;
    card.onkeydown = e => {
      if (e.key !== 'Enter' || e.target !== card) return;
      e.preventDefault();
      db.onOpen();
    };
    card.onclick = e => {
      if (Date.now() - homeLastMarqueeEndTs < 150) return;
      if (e.ctrlKey || e.metaKey || e.shiftKey) {
        e.preventDefault();
        if (homeSelectedCardKeys.has(db.key)) homeSelectedCardKeys.delete(db.key);
        else homeSelectedCardKeys.add(db.key);
        if (onSelectionChange) onSelectionChange();
        return;
      }
      if (homeSelectedCardKeys.size > 0) {
        homeSelectedCardKeys.clear();
        if (onSelectionChange) onSelectionChange();
      }
      db.onOpen();
    };
    card.querySelector('[data-act-hide]').onclick = e => {
      e.stopPropagation();
      toggleHideDatabases([db.key], !db.isHidden);
    };
    if (!db.isOther) card.querySelector('[data-act-players]').onclick = e => {
      e.stopPropagation();
      db.onOpen();
      switchDbmSubTab('players');
    };
    if (!db.isOther) card.querySelector('[data-act-tree]').onclick = e => {
      e.stopPropagation();
      openTempRefTreeBoard(db.key, db.title);
    };
    card.oncontextmenu = e => {
      const multiSelected = homeSelectedCardKeys.size > 1 && homeSelectedCardKeys.has(db.key);
      const items = [];
      if (multiSelected) {
        const selKeys = [...homeSelectedCardKeys];
        const isHiddenView = dbmActiveSource === 'hidden';
        items.push(
          { label: isHiddenView ? `👁 Unhide ${selKeys.length} Selected Databases` : `👁 Hide ${selKeys.length} Selected Databases`, action: () => { homeSelectedCardKeys.clear(); toggleHideDatabases(selKeys, !isHiddenView); } },
          { label: `🗑 Delete ${selKeys.filter(k => k !== 'baza' && !TalonDatabases.has(k)).length} Selected PGNs (Recently Deleted)`, danger: true, action: () => trashDatabases(selKeys) },
          'sep',
        );
      }
      if (db.isOther) return showContextMenu(e, [...items, ...TalonDatabases.menu(db.key)]);
      items.push(
        { label: `📂 Open ${db.title}`, action: db.onOpen },
        { label: `👤 Browse Players & Prepare`, action: () => { db.onOpen(); switchDbmSubTab('players'); } },
        { label: '🌲 Opening Tree (New Board)', action: () => openTempRefTreeBoard(db.key, db.title) },
        { label: isDefRef ? '⭐ Default Reference DB (Active)' : '⭐ Set as Default Reference DB', action: () => {
          cfg.defaultRefDb = db.key;
          writeJSON(STORAGE_CFG, cfg);
          toast(`Set "${db.title}" as Default Reference DB`);
          loadDatabasesWindow();
        } },
        { label: db.isPinned ? '✕ Unpin from Library' : '📌 Pin to Library', action: () => togglePinDb(db.key, db.title) },
        'sep',
        { label: '⚙ Properties (Rename & Icon)…', action: () => openDbPropertiesDialog(db.key, db.title, `${db.gamesStr} games · ${db.sizeStr}`) },
        { label: db.isHidden ? '👁 Unhide Database' : '👁 Hide Database', action: () => toggleHideDatabases([db.key], !db.isHidden) },
      );
      if (db.isRef && refDbIsStarter) items.push({ label: '🗑 Delete Sample Database…', danger: true, action: deleteStarterDb });
      if (!db.isRef) {
        items.push(
          { label: '⬇ Export .pgn File', action: () => copyOrExportMyWorkDb(db.key, 'export') },
          { label: '🗑 Move to Recently Deleted (14d)', danger: true, action: () => trashDatabases([db.key]) },
        );
      }
      showContextMenu(e, items);
    };
    return card;
  };

  const frag = document.createDocumentFragment();

  if (layout === 'B') {
    renderCompactLibrary(dash, ctx);
    return;
  }

  // ---- OPTION A (Default): Clean Dashboard Home (Quick Prep + Recent Strip + Filterable DB Grid/List) ----
  if (ctx.allMwFiles.length === 0 && !ctx.hasRefIndex && !cfg.firstRunDismissed) {
    const fr = document.createElement('div');
    fr.className = 'first-run-card';
    fr.innerHTML = `
      <div class="first-run-head">
        <h3>Welcome to Talon</h3>
        <button type="button" class="pane-close" data-fr-skip title="Dismiss setup card">Skip setup ✕</button>
      </div>
      <p class="note" style="margin:0">Everything works offline out of the box — no account, cloud server, or engine is required to start. Choose how you'd like to get started:</p>
      <div class="first-run-actions">
        <button type="button" class="primary" data-fr-cbh>📥 Import from ChessBase</button>
        <button type="button" data-fr-pgn>📄 Open / Import PGNs</button>
        <button type="button" data-fr-ref>👑 Add Reference Database</button>
        <button type="button" data-fr-new>＋ Create New Database</button>
        <button type="button" data-fr-eng>⚙ Configure Engines</button>
      </div>
    `;
    fr.querySelector('[data-fr-cbh]').onclick = () => openImportCenter('cbh');
    fr.querySelector('[data-fr-pgn]').onclick = () => openImportCenter('pgn');
    fr.querySelector('[data-fr-ref]').onclick = () => openImportCenter('existing');
    fr.querySelector('[data-fr-new]').onclick = () => $('dbmNewDbBtn')?.click();
    fr.querySelector('[data-fr-eng]').onclick = () => $('generalSettingsBtn')?.click();
    fr.querySelector('[data-fr-skip]').onclick = () => {
      cfg.firstRunDismissed = true;
      writeJSON(STORAGE_CFG, cfg);
      fr.remove();
    };
    frag.append(fr);
  }

  // Optional Continue Where You Left Off (hidden by default since Recent Games/DBs are in sidebar)
  if (cfg.showRecentStrip) {
    const recCards = [];
    for (const rg of ctx.recentGames.slice(0, 4)) {
      const titleTxt = rg.white && rg.black && (rg.white !== '?' || rg.black !== '?')
        ? `${rg.white} – ${rg.black}` : (rg.title || 'Game');
      const src = rg.myworkPath ? rg.myworkPath.replace(/\.pgn$/i, '') : 'Reference';
      recCards.push({
        icon: '♟',
        title: titleTxt,
        sub: `${src} · ${rg.result || '*'} · ${formatShortDate(rg.ts)}`,
        action: () => openRecentGame(rg),
      });
    }
    for (const rd of ctx.recentDbs.slice(0, 4)) {
      recCards.push({
        icon: rd.key === 'baza' ? '👑' : '📂',
        title: ctx.labelForDbKey(rd.key),
        sub: `Opened ${formatShortDate(rd.ts)}`,
        action: () => ctx.openDbByKey(rd.key),
      });
    }
    if (recCards.length) {
      const recSec = document.createElement('div');
      recSec.innerHTML = '<div class="home-sec-head"><span class="home-sec-title">Continue Where You Left Off</span></div>';
      const strip = document.createElement('div');
      strip.className = 'home-recent-strip';
      for (const c of recCards.slice(0, 6)) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'home-recent-card';
        btn.innerHTML = `
          <div class="home-rc-top"><span>${c.icon}</span><span class="home-rc-title">${escHtml(c.title)}</span></div>
          <div class="home-rc-sub">${escHtml(c.sub)}</div>
        `;
        btn.onclick = c.action;
        strip.append(btn);
      }
      recSec.append(strip);
      frag.append(recSec);
    }
  }

  // My Databases Grid (controls are merged into the single main toolbar above)
  const dbSec = document.createElement('div');
  dbSec.className = 'home-dbs-grid-sec';

  const grid = document.createElement('div');
  grid.className = 'home-db-grid';
  const moreRow = document.createElement('div');
  moreRow.className = 'home-grid-more';
  let visKeysA = [];
  const syncSelA = () => {
    for (const c of grid.querySelectorAll('.home-db-card[data-db-key]')) {
      c.classList.toggle('is-selected', homeSelectedCardKeys.has(c.dataset.dbKey));
    }
    bulkBarA._update();
  };
  const bulkBarA = buildHomeBulkBar(() => visKeysA, syncSelA);
  dbSec.append(bulkBarA);

  const renderGrid = () => {
    const ql = homeFilterQuery.trim().toLowerCase();
    const filtered = ql ? ctx.dbs.filter(d => d.title.toLowerCase().includes(ql)) : ctx.dbs;
    const limit = (!ql && !homeShowAllCards && filtered.length > HOME_CARD_LIMIT) ? HOME_CARD_LIMIT : filtered.length;
    const slice = filtered.slice(0, limit);
    visKeysA = slice.map(d => d.key);
    grid.innerHTML = '';
    if (!filtered.length) {
      grid.innerHTML = '<div class="empty">No matching databases. Click "+ New DB" or "Sync" to get started.</div>';
      moreRow.hidden = true;
      bulkBarA._update();
      return;
    }
    for (const d of slice) grid.append(makeDbCard(d, syncSelA));
    if (!ql && filtered.length > HOME_CARD_LIMIT) {
      moreRow.hidden = false;
      moreRow.innerHTML = homeShowAllCards
        ? `<span class="note">Showing all ${filtered.length} databases</span><button type="button" class="outline-btn" data-toggle-all>Show fewer (${HOME_CARD_LIMIT})</button>`
        : `<span class="note">Showing ${limit} of ${filtered.length} databases · Drag a dashed box to multi-select</span><button type="button" class="outline-btn" data-toggle-all>Show all ${filtered.length}</button>`;
      moreRow.querySelector('[data-toggle-all]').onclick = () => { homeShowAllCards = !homeShowAllCards; renderGrid(); };
    } else {
      moreRow.hidden = true;
    }
    syncSelA();
  };
  window.__rerenderHomeGrid = renderGrid;
  // The whole page area takes the drag, not only the cards.
  syncHomeCards = syncSelA;
  attachHomeCardMarquee(dash, () => syncHomeCards());
  renderGrid();
  dbSec.append(grid, moreRow);
  frag.append(dbSec);

  dash.replaceChildren(frag);
}

// --- Phase 3A: Integrated ChessBase & PGN Import Center ---
let impActiveTab = 'megadb';
let impDiscoveredItems = [];
let impSelectedSet = new Set();
let impActiveJobId = null;
let impPollTimer = null;

function setImportTab(tab) {
  const norm = tab === 'cbh' || tab === 'pgn' ? 'personal' : (tab || 'megadb');
  impActiveTab = norm;
  for (const b of document.querySelectorAll('.imp-tabs [data-imptab]')) {
    b.classList.toggle('active', b.dataset.imptab === norm);
  }
  const isExisting = norm === 'existing';
  const isMega = norm === 'megadb';
  if ($('impScanPanel')) $('impScanPanel').hidden = isExisting;
  if ($('impExistingPanel')) $('impExistingPanel').hidden = !isExisting;
  if ($('impMegaBanner')) $('impMegaBanner').hidden = !isMega;
  if ($('impStartBtn')) {
    $('impStartBtn').hidden = isExisting;
    $('impStartBtn').textContent = isMega ? '👑 Build Reference DB' : 'Start Import';
  }
  const wfRadio = document.querySelector(`input[name="impWorkflow"][value="${isMega ? 'refdb' : 'mywork'}"]`);
  if (wfRadio) wfRadio.checked = true;
  if ($('impError')) $('impError').textContent = '';
  renderImportDiscoveredTable();
}

function updateImportWorkflowUi() {
  const isMega = impActiveTab === 'megadb';
  const wf = isMega ? 'refdb' : (document.querySelector('input[name="impWorkflow"]:checked')?.value || 'mywork');
  const grid = document.querySelector('#impWorkflowBox .imp-wf-grid');
  const title = document.querySelector('#impWorkflowBox .imp-wf-title');
  if (grid) grid.hidden = isMega;
  if (title) title.textContent = isMega ? 'Reference Database Destination' : 'Import Destination';
  if ($('impMyWorkOpts')) $('impMyWorkOpts').hidden = (wf !== 'mywork');
  if ($('impRefOpts')) $('impRefOpts').hidden = (wf !== 'refdb');
  const selected = impDiscoveredItems.filter(it => impSelectedSet.has(it.path));
  const estBytes = selected.reduce((acc, it) => acc + (it.estimated_index_bytes || 0), 0);
  if ($('impEstSpace')) {
    $('impEstSpace').textContent = estBytes > 0 ? `(Est. index size: ~${formatBytesShort(estBytes)})` : '';
  }
  if ($('impStartBtn')) {
    $('impStartBtn').disabled = Boolean(impActiveJobId) || selected.length === 0;
  }
}

function renderImportDiscoveredTable() {
  const wrap = $('impDiscoveredWrap');
  const body = $('impDiscoveredBody');
  const wfBox = $('impWorkflowBox');
  if (!wrap || !body || !wfBox) return;

  const filtered = [...impDiscoveredItems];
  if (impActiveTab === 'megadb') {
    filtered.sort((a, b) => (b.size_bytes || 0) - (a.size_bytes || 0));
  }
  if (!filtered.length) {
    wrap.hidden = true;
    wfBox.hidden = true;
    if ($('impStartBtn')) $('impStartBtn').disabled = true;
    return;
  }
  wrap.hidden = false;
  wfBox.hidden = false;

  const frag = document.createDocumentFragment();
  for (const it of filtered) {
    const valid = it.status === 'valid';
    const tr = document.createElement('tr');
    const badgeCls = valid ? 'imp-badge-ok' : (it.status === 'incomplete' ? 'imp-badge-warn' : 'imp-badge-err');
    const badgeTxt = valid ? '✓ Valid' : (it.status === 'incomplete' ? '⚠ Incomplete' : '✕ Corrupt');
    const gamesTxt = it.game_count != null ? it.game_count.toLocaleString() : '—';
    const recNote = it.recommended_mode === 'reference_index' ? ' · Mega / Ref DB' : '';
    tr.innerHTML = `
      <td style="text-align:center"><input type="checkbox" class="imp-row-cb" ${valid && impSelectedSet.has(it.path) ? 'checked' : ''} ${valid ? '' : 'disabled'}></td>
      <td title="${escHtml(it.path)}"><b>${escHtml(it.name)}</b> <span class="note">${escHtml(it.relative_path)}${escHtml(recNote)}</span></td>
      <td>${escHtml(it.format.toUpperCase())}</td>
      <td style="text-align:right">${escHtml(gamesTxt)}</td>
      <td style="text-align:right">${escHtml(formatBytesShort(it.size_bytes))}</td>
      <td class="${badgeCls}" title="${escHtml(it.status_detail || '')}">${escHtml(badgeTxt)}</td>
    `;
    const cb = tr.querySelector('.imp-row-cb');
    if (cb && valid) {
      cb.onchange = () => {
        if (cb.checked) {
          if (impActiveTab === 'megadb' && (it.format === 'cbh' || it.format === '2cbh')) {
            impSelectedSet.clear();
          }
          impSelectedSet.add(it.path);
        } else {
          impSelectedSet.delete(it.path);
        }
        renderImportDiscoveredTable();
      };
    }
    frag.append(tr);
  }
  body.replaceChildren(frag);
  updateImportWorkflowUi();
}

async function scanImportPath(rawPath) {
  const p = (rawPath || '').trim();
  if (!p) return;
  if ($('impError')) $('impError').textContent = '';
  try {
    const res = await localApiFetch('/api/import/scan', {
      method: 'POST',
      body: JSON.stringify({ path: p }),
    });
    impDiscoveredItems = res.items || [];
    const validItems = impDiscoveredItems.filter(it => it.status === 'valid');
    if (impActiveTab === 'megadb' && validItems.length > 1) {
      // Auto-select the largest database (typically Mega Database) for 1-click Reference DB build
      const largest = [...validItems].sort((a, b) => (b.size_bytes || 0) - (a.size_bytes || 0))[0];
      impSelectedSet = new Set([largest.path]);
    } else {
      impSelectedSet = new Set(validItems.map(it => it.path));
    }
    renderImportDiscoveredTable();
    if (!impDiscoveredItems.length && $('impError')) {
      $('impError').textContent = 'No .cbh, .2cbh, or .pgn databases were found in that location.';
    }
  } catch (err) {
    if ($('impError')) $('impError').textContent = err.message;
  }
}

async function openImportCenter(initialTab = 'megadb') {
  const dlg = $('importCenterDialog');
  if (!dlg) return;
  if ($('impError')) $('impError').textContent = '';
  if ($('impRouteSingleGame')) $('impRouteSingleGame').checked = (cfg.routeSingleGamePgns !== false);
  setImportTab(initialTab);
  try {
    const info = await localApiFetch('/api/import/suggestions');
    if ($('impRefDestDir') && !$('impRefDestDir').value) {
      $('impRefDestDir').value = info.default_ref_db_dir || '';
    }
    const sugBox = $('impSuggestions');
    if (sugBox) {
      sugBox.innerHTML = '';
      if (Array.isArray(info.suggestions) && info.suggestions.length) {
        const lbl = document.createElement('span');
        lbl.className = 'note';
        lbl.textContent = 'Detected folders:';
        sugBox.append(lbl);
        for (const s of info.suggestions) {
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.className = 'imp-sug-chip';
          btn.textContent = `📁 ${s.label}`;
          btn.title = s.path;
          btn.onclick = () => {
            if ($('impSourceInput')) $('impSourceInput').value = s.path;
            scanImportPath(s.path);
          };
          sugBox.append(btn);
        }
      }
    }
  } catch {}
  if (!dlg.open) dlg.showModal();
}

function updateImportProgressBar(snap) {
  const fill = $('impProgFill');
  if (!fill || !snap) return;
  const pct = typeof snap.progress_pct === 'number' ? Math.max(0, Math.min(100, snap.progress_pct)) : 0;
  fill.classList.remove('indeterminate', 'done', 'cancelled', 'failed');
  if (snap.status === 'completed') {
    fill.style.width = '100%';
    fill.classList.add('done');
  } else if (snap.status === 'cancelled') {
    fill.style.width = `${Math.max(pct, 5)}%`;
    fill.classList.add('cancelled');
  } else if (snap.status === 'failed') {
    fill.style.width = `${Math.max(pct, 5)}%`;
    fill.classList.add('failed');
  } else if (pct <= 0.5 && !(snap.progress_total > 0)) {
    fill.classList.add('indeterminate');
  } else {
    fill.style.width = `${Math.max(pct, 2)}%`;
  }
  const track = fill.parentElement;
  if (track) track.setAttribute('aria-valuenow', String(Math.round(snap.status === 'completed' ? 100 : pct)));
}

function formatEtaShort(secs) {
  if (!Number.isFinite(secs) || secs <= 0) return '';
  const s = Math.round(secs);
  if (s < 60) return `~${s}s left`;
  const m = Math.floor(s / 60);
  const rem = s % 60;
  return `~${m}m ${rem}s left`;
}

function pollImportJob(jobId) {
  clearTimeout(impPollTimer);
  impPollTimer = setTimeout(async () => {
    try {
      const snap = await localApiFetch(`/api/import/job/${encodeURIComponent(jobId)}`);
      if ($('impProgressBox')) $('impProgressBox').hidden = false;
      const done = snap.status !== 'running';
      updateImportProgressBar(snap);
      const pct = typeof snap.progress_pct === 'number' ? Math.round(snap.progress_pct) : 0;
      if ($('impProgTitle')) {
        $('impProgTitle').textContent = snap.status === 'running'
          ? (snap.progress_total > 0
              ? `Building Index · ${pct}%`
              : `Importing (${snap.completed_files} / ${snap.total_files})…`)
          : snap.status === 'completed'
            ? `✓ Import Complete (${snap.games_imported.toLocaleString()} games)`
            : snap.status === 'cancelled'
              ? '⏹ Import Cancelled'
              : '✕ Import Failed';
      }
      if ($('impProgMeta')) {
        let etaStr = '';
        if (!done && snap.progress_pct > 1 && snap.progress_pct < 95 && snap.elapsed_secs > 1.5) {
          const totalEst = snap.elapsed_secs / (snap.progress_pct / 100);
          etaStr = ` · ${formatEtaShort(totalEst - snap.elapsed_secs)}`;
        }
        const countStr = snap.progress_total > 0
          ? `${(snap.progress_done || 0).toLocaleString()} / ${snap.progress_total.toLocaleString()} games`
          : `${snap.games_imported.toLocaleString()} imported`;
        $('impProgMeta').textContent = `${snap.elapsed_secs.toFixed(1)}s · ${countStr}${etaStr}`;
      }
      if ($('impProgCurrent')) {
        $('impProgCurrent').textContent = snap.current_item ? `Processing: ${snap.current_item}` : '';
      }
      const sum = $('impProgSummary');
      if (sum) {
        const lines = [];
        for (const r of snap.results || []) {
          const icon = r.status === 'ok' ? '✓' : (r.status === 'skipped' ? '↷' : (r.status === 'cancelled' ? '⏹' : '✕'));
          const detail = r.error ? r.error : `${r.games_imported.toLocaleString()} games${r.warnings?.length ? ' · ' + r.warnings.join('; ') : ''}`;
          lines.push(`<div><b>${icon}</b> ${escHtml(r.source.split(/[\\/]/).pop() || r.source)} — <span class="note">${escHtml(detail)}</span></div>`);
        }
        sum.innerHTML = lines.join('');
      }
      if (!done) {
        pollImportJob(jobId);
      } else {
        impActiveJobId = null;
        if ($('impCancelJobBtn')) $('impCancelJobBtn').hidden = true;
        updateImportWorkflowUi();
        invalidateMyWorkCache();
        loadMyWorkTree();
        loadDatabasesWindow();
        loadDatabase(true);
        if (snap.ref_db_attached) {
          toast(`✓ Reference DB built & attached (${snap.games_imported.toLocaleString()} games)`);
        } else if (snap.status === 'completed') {
          toast(`✓ Imported ${snap.games_imported.toLocaleString()} games`);
        }
      }
    } catch (err) {
      impActiveJobId = null;
      if ($('impCancelJobBtn')) $('impCancelJobBtn').hidden = true;
      if ($('impError')) $('impError').textContent = err.message;
    }
  }, 500);
}

if ($('dbmImportCenterBtn')) $('dbmImportCenterBtn').onclick = () => openImportCenter('megadb');
for (const b of document.querySelectorAll('.imp-tabs [data-imptab]')) {
  b.onclick = () => setImportTab(b.dataset.imptab);
}
for (const r of document.querySelectorAll('input[name="impWorkflow"]')) {
  r.onchange = updateImportWorkflowUi;
}
if ($('impSelectAll')) {
  $('impSelectAll').onchange = () => {
    const want = $('impSelectAll').checked;
    const filtered = impDiscoveredItems.filter(it => it.status === 'valid');
    for (const it of filtered) {
      if (want) impSelectedSet.add(it.path);
      else impSelectedSet.delete(it.path);
    }
    renderImportDiscoveredTable();
  };
}
if ($('impScanBtn')) $('impScanBtn').onclick = () => scanImportPath($('impSourceInput')?.value);
const triggerImportFilePicker = async (pickerMode) => {
  try {
    const res = await localApiFetch('/api/import/pick', { method: 'POST', body: JSON.stringify({ mode: pickerMode }) });
    if (res.paths?.length) {
      if ($('impSourceInput')) $('impSourceInput').value = res.paths[0];
      if (res.paths.length === 1) {
        await scanImportPath(res.paths[0]);
      } else {
        const all = [];
        for (const p of res.paths) {
          const s = await localApiFetch('/api/import/scan', { method: 'POST', body: JSON.stringify({ path: p }) });
          for (const it of (s.items || [])) all.push(it);
        }
        impDiscoveredItems = all;
        impSelectedSet = new Set(all.filter(it => it.status === 'valid').map(it => it.path));
        renderImportDiscoveredTable();
      }
    }
  } catch (err) { if ($('impError')) $('impError').textContent = err.message; }
};
if ($('impPickMegaBtn')) {
  $('impPickMegaBtn').onclick = () => triggerImportFilePicker('cbh_file');
}
if ($('impPickFileBtn')) {
  $('impPickFileBtn').onclick = () => triggerImportFilePicker(impActiveTab === 'megadb' ? 'cbh_file' : 'pgn_files');
}
if ($('impPickFolderBtn')) {
  $('impPickFolderBtn').onclick = async () => {
    try {
      const res = await localApiFetch('/api/import/pick', { method: 'POST', body: JSON.stringify({ mode: 'folder' }) });
      if (res.paths?.[0]) {
        if ($('impSourceInput')) $('impSourceInput').value = res.paths[0];
        await scanImportPath(res.paths[0]);
      }
    } catch (err) { if ($('impError')) $('impError').textContent = err.message; }
  };
}
if ($('impPickRefDestBtn')) {
  $('impPickRefDestBtn').onclick = async () => {
    try {
      const res = await localApiFetch('/api/import/pick', { method: 'POST', body: JSON.stringify({ mode: 'folder' }) });
      if (res.paths?.[0] && $('impRefDestDir')) $('impRefDestDir').value = res.paths[0];
    } catch {}
  };
}
if ($('impPickAttachRefBtn')) {
  $('impPickAttachRefBtn').onclick = async () => {
    try {
      const res = await localApiFetch('/api/import/pick', { method: 'POST', body: JSON.stringify({ mode: 'folder' }) });
      if (res.paths?.[0] && $('impAttachRefInput')) $('impAttachRefInput').value = res.paths[0];
    } catch {}
  };
}
if ($('impPickOpenWsBtn')) {
  $('impPickOpenWsBtn').onclick = async () => {
    try {
      const res = await localApiFetch('/api/import/pick', { method: 'POST', body: JSON.stringify({ mode: 'folder' }) });
      if (res.paths?.[0] && $('impOpenWsInput')) $('impOpenWsInput').value = res.paths[0];
    } catch {}
  };
}
if ($('impAttachRefBtn')) {
  $('impAttachRefBtn').onclick = async () => {
    const p = ($('impAttachRefInput')?.value || '').trim();
    if (!p) return;
    if ($('impError')) $('impError').textContent = '';
    try {
      const res = await localApiFetch('/api/import/attach-ref-db', { method: 'POST', body: JSON.stringify({ path: p }) });
      toast(`✓ Attached Reference DB (${(res.total_games || 0).toLocaleString()} games)`);
      loadDatabasesWindow();
      loadDatabase(true);
    } catch (err) { if ($('impError')) $('impError').textContent = err.message; }
  };
}
if ($('impOpenWsBtn')) {
  $('impOpenWsBtn').onclick = async () => {
    const p = ($('impOpenWsInput')?.value || '').trim();
    if (!p) return;
    if ($('impError')) $('impError').textContent = '';
    try {
      const res = await localApiFetch('/api/import/open-workspace', { method: 'POST', body: JSON.stringify({ path: p }) });
      toast(`✓ Workspace set to ${res.mywork_dir} — relaunch Talon to load the new workspace`);
    } catch (err) { if ($('impError')) $('impError').textContent = err.message; }
  };
}
if ($('impStartBtn')) {
  $('impStartBtn').onclick = async () => {
    const isMega = impActiveTab === 'megadb';
    const wf = isMega ? 'refdb' : (document.querySelector('input[name="impWorkflow"]:checked')?.value || 'mywork');
    const selected = impDiscoveredItems.filter(it => impSelectedSet.has(it.path));
    if (!selected.length) return;
    if ($('impError')) $('impError').textContent = '';
    const allCbh = selected.every(it => it.format === 'cbh' || it.format === '2cbh');
    const mode = wf === 'refdb' ? 'build_ref_db' : (allCbh ? 'cbh_to_mywork' : 'pgn_to_mywork');
    const dest_dir = wf === 'refdb'
      ? ($('impRefDestDir')?.value || '').trim()
      : ($('impMyWorkSubdir')?.value || '').trim();
    try {
      const snap = await localApiFetch('/api/import/start', {
        method: 'POST',
        body: JSON.stringify({
          mode,
          items: selected.map(it => ({ source_path: it.path, relative_path: it.relative_path })),
          conflict_policy: $('impConflictPolicy')?.value || 'rename',
          dest_dir: dest_dir || null,
          preserve_folders: Boolean($('impPreserveFolders')?.checked),
          route_single_game_pgns: $('impRouteSingleGame') ? Boolean($('impRouteSingleGame').checked) : (cfg.routeSingleGamePgns !== false),
        }),
      });
      impActiveJobId = snap.id;
      if ($('impCancelJobBtn')) $('impCancelJobBtn').hidden = false;
      if ($('impProgressBox')) $('impProgressBox').hidden = false;
      if ($('impStartBtn')) $('impStartBtn').disabled = true;
      pollImportJob(snap.id);
    } catch (err) {
      if ($('impError')) $('impError').textContent = err.message;
    }
  };
}
if ($('impCancelJobBtn')) {
  $('impCancelJobBtn').onclick = async () => {
    if (!impActiveJobId) return;
    await localApiFetch(`/api/import/job/${encodeURIComponent(impActiveJobId)}/cancel`, { method: 'POST' }).catch(() => {});
    toast('Cancelling import…');
  };
}

applyHomeLayout(cfg.homeLayout || 'A');

// --- Library Sidebar Minimize + Drag-Resize & Tabs Bar Minimize ---
(function wireSidebarAndTabsControls() {
  const side = $('dbmSidebar');
  const resizer = $('dbmSidebarResizer');
  const toggleBtn = $('dbmSidebarToggleBtn');
  const expandBtn = $('dbmSidebarExpandBtn');

  const applyDbmSidebar = () => {
    const collapsed = Boolean(cfg.dbmSidebarCollapsed);
    if (side) {
      side.classList.toggle('collapsed', collapsed);
      if (!collapsed && cfg.dbmSidebarW) side.style.width = `${cfg.dbmSidebarW}px`;
    }
    if (resizer) resizer.classList.toggle('collapsed', collapsed);
    if (expandBtn) expandBtn.hidden = !collapsed;
  };
  applyDbmSidebar();

  if (toggleBtn) {
    toggleBtn.onclick = () => {
      cfg.dbmSidebarCollapsed = true;
      writeJSON(STORAGE_CFG, cfg);
      applyDbmSidebar();
    };
  }
  if (expandBtn) {
    expandBtn.onclick = () => {
      cfg.dbmSidebarCollapsed = false;
      writeJSON(STORAGE_CFG, cfg);
      applyDbmSidebar();
    };
  }
  if (resizer && side) {
    resizer.addEventListener('mousedown', e => {
      if (e.button !== 0) return;
      e.preventDefault();
      const startX = e.clientX;
      const startW = side.getBoundingClientRect().width;
      resizer.classList.add('dragging');
      const onMove = ev => {
        const w = Math.max(150, Math.min(420, Math.round(startW + (ev.clientX - startX))));
        side.style.width = `${w}px`;
        cfg.dbmSidebarW = w;
      };
      const onUp = () => {
        resizer.classList.remove('dragging');
        window.removeEventListener('mousemove', onMove);
        window.removeEventListener('mouseup', onUp);
        writeJSON(STORAGE_CFG, cfg);
      };
      window.addEventListener('mousemove', onMove);
      window.addEventListener('mouseup', onUp);
    });
    resizer.addEventListener('dblclick', () => {
      delete cfg.dbmSidebarW;
      side.style.width = '';
      writeJSON(STORAGE_CFG, cfg);
    });
  }

  const tabsCollapseBtn = $('tabsCollapseBtn');
  const boardsBar = $('boardsBar');
  const applyTabsCollapsed = () => {
    const col = Boolean(cfg.tabsBarCollapsed);
    if (boardsBar) boardsBar.classList.toggle('collapsed-bar', col);
    if (tabsCollapseBtn) {
      tabsCollapseBtn.textContent = col ? '+' : '−';
      tabsCollapseBtn.title = col ? 'Expand Tabs Bar' : 'Minimize Tabs Bar';
    }
    if (typeof fitBoardToPane === 'function') fitBoardToPane();
  };
  applyTabsCollapsed();
  if (tabsCollapseBtn) {
    tabsCollapseBtn.onclick = () => {
      cfg.tabsBarCollapsed = !cfg.tabsBarCollapsed;
      writeJSON(STORAGE_CFG, cfg);
      applyTabsCollapsed();
    };
  }
})();

// --- Boot (open on Databases scene by default, like ChessBase) ---
restoreLocalStudy();
let initialView = 'databases';
try { initialView = sessionStorage.getItem('chessCloudActiveView') || 'databases'; } catch {}
window.talonInitialLibrary = switchMainView(initialView);
if (initialView === 'board') {
  renderAll();
  loadDatabase();
}
connectBridge();
