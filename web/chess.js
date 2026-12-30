'use strict';

/**
 * Lightweight, zero-dependency chess & Lichess variants rules engine for browser UI.
 * Supports: Standard, Crazyhouse (pocket drops + promoted reversion), Atomic (explosions),
 * Antichess (mandatory captures + king promotion), Three-Check, King of the Hill,
 * Racing Kings, Horde, and Chess960.
 */
class Chess {
  static START_FEN = 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1';
  static FILES = 'abcdefgh';
  static POCKET_PIECES = ['q', 'r', 'b', 'n', 'p'];

  static VARIANT_META = {
    standard:      { label: 'Standard',         pgn: '',                 fen: 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1' },
    crazyhouse:    { label: 'Crazyhouse',       pgn: 'Crazyhouse',       fen: 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR[] w KQkq - 0 1' },
    atomic:        { label: 'Atomic',           pgn: 'Atomic',           fen: 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1' },
    antichess:     { label: 'Antichess',        pgn: 'Antichess',        fen: 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w - - 0 1' },
    threeCheck:    { label: 'Three-Check',      pgn: 'Three-check',      fen: 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1 +0+0' },
    kingOfTheHill: { label: 'King of the Hill', pgn: 'King of the Hill', fen: 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1' },
    racingKings:   { label: 'Racing Kings',     pgn: 'Racing Kings',     fen: '8/8/8/8/8/8/krbnNBRK/qrbnNBRQ w - - 0 1' },
    horde:         { label: 'Horde',            pgn: 'Horde',            fen: 'rnbqkbnr/pppppppp/8/1PP2PP1/PPPPPPPP/PPPPPPPP/PPPPPPPP/PPPPPPPP w kq - 0 1' },
    chess960:      { label: 'Chess960',         pgn: 'Chess960',         fen: 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1' },
  };

  static normalizeVariant(v) {
    const raw = String(v || '').trim().toLowerCase().replace(/[\s_-]+/g, '');
    if (!raw || raw === 'standard' || raw === 'chess' || raw === 'fromposition') return 'standard';
    if (raw === 'crazyhouse' || raw === 'zh') return 'crazyhouse';
    if (raw === 'atomic') return 'atomic';
    if (raw === 'antichess' || raw === 'giveaway' || raw === 'suicide' || raw === 'losing') return 'antichess';
    if (raw === 'threecheck' || raw === '3check') return 'threeCheck';
    if (raw === 'kingofthehill' || raw === 'koth') return 'kingOfTheHill';
    if (raw === 'racingkings') return 'racingKings';
    if (raw === 'horde') return 'horde';
    if (raw === 'chess960' || raw === 'fischerandom' || raw === 'fischerrandom') return 'chess960';
    return 'standard';
  }

  static startFenForVariant(variant) {
    const v = Chess.normalizeVariant(variant);
    return (Chess.VARIANT_META[v] || Chess.VARIANT_META.standard).fen;
  }

  static variantLabel(variant) {
    const v = Chess.normalizeVariant(variant);
    return (Chess.VARIANT_META[v] || Chess.VARIANT_META.standard).label;
  }

  static variantPgnLabel(variant) {
    const v = Chess.normalizeVariant(variant);
    return (Chess.VARIANT_META[v] || Chess.VARIANT_META.standard).pgn;
  }

  constructor(fen = null, variant = 'standard') {
    this.variant = Chess.normalizeVariant(variant);
    this.load(fen || Chess.startFenForVariant(this.variant), this.variant);
  }

  clone() {
    const c = Object.create(Chess.prototype);
    c.variant = this.variant;
    c.board = this.board.slice();
    c.promoted = this.promoted.slice();
    c.pockets = {
      w: { ...this.pockets.w },
      b: { ...this.pockets.b },
    };
    c.checks = { w: this.checks.w, b: this.checks.b };
    c.rookFiles = { ...this.rookFiles };
    c.turn = this.turn;
    c.castling = { ...this.castling };
    c.ep = this.ep;
    c.halfmove = this.halfmove;
    c.fullmove = this.fullmove;
    return c;
  }

  static sqToIdx(sq) {
    const f = Chess.FILES.indexOf(sq[0]);
    const r = 8 - Number(sq[1]);
    if (f < 0 || r < 0 || r > 7) return -1;
    return r * 8 + f;
  }

  static idxToSq(idx) {
    return Chess.FILES[idx & 7] + String(8 - (idx >> 3));
  }

  load(fen = null, variant = null) {
    if (variant !== null && variant !== undefined) {
      this.variant = Chess.normalizeVariant(variant);
    }
    const rawFen = (fen || Chess.startFenForVariant(this.variant)).trim();
    const parts = rawFen.split(/\s+/);
    if (parts.length < 2) throw new Error('Invalid FEN');

    let boardPart = parts[0];
    let pocketStr = '';
    const bracketIdx = boardPart.indexOf('[');
    if (bracketIdx >= 0) {
      const endBracket = boardPart.indexOf(']', bracketIdx);
      pocketStr = endBracket >= 0 ? boardPart.slice(bracketIdx + 1, endBracket) : boardPart.slice(bracketIdx + 1);
      boardPart = boardPart.slice(0, bracketIdx);
    }

    const rows = boardPart.split('/');
    if (rows.length === 9) {
      pocketStr = rows.pop() || '';
    }
    if (rows.length !== 8) throw new Error('Invalid FEN board');

    const board = new Array(64).fill(null);
    const promoted = new Array(64).fill(false);
    for (let r = 0; r < 8; r++) {
      let f = 0;
      const row = rows[r];
      for (let ci = 0; ci < row.length; ci++) {
        const ch = row[ci];
        if (ch >= '1' && ch <= '8') {
          f += Number(ch);
        } else if ('pnbrqkPNBRQK'.includes(ch)) {
          if (f >= 8) throw new Error('Invalid FEN rank width');
          const idx = r * 8 + f;
          board[idx] = ch;
          if (row[ci + 1] === '~') {
            promoted[idx] = true;
            ci++;
          }
          f++;
        } else {
          throw new Error(`Invalid FEN character: ${ch}`);
        }
      }
      if (f !== 8) throw new Error('Incomplete FEN rank');
    }

    this.board = board;
    this.promoted = promoted;
    this.pockets = {
      w: { q: 0, r: 0, b: 0, n: 0, p: 0 },
      b: { q: 0, r: 0, b: 0, n: 0, p: 0 },
    };
    if (pocketStr && pocketStr !== '-') {
      for (const ch of pocketStr) {
        const low = ch.toLowerCase();
        if (low === 'q' || low === 'r' || low === 'b' || low === 'n' || low === 'p') {
          if (ch === ch.toUpperCase()) this.pockets.w[low]++;
          else this.pockets.b[low]++;
        }
      }
    }

    this.turn = parts[1] === 'b' ? 'b' : 'w';
    const cast = parts[2] || '-';
    this.castling = { K: false, Q: false, k: false, q: false };
    this.rookFiles = { wk: 7, wq: 0, bk: 7, bq: 0 };

    if (cast !== '-' && this.variant !== 'antichess' && this.variant !== 'racingKings') {
      const wkIdx = board.indexOf('K');
      const bkIdx = board.indexOf('k');
      const wkFile = wkIdx >= 56 ? (wkIdx & 7) : 4;
      const bkFile = (bkIdx >= 0 && bkIdx < 8) ? (bkIdx & 7) : 4;
      for (const ch of cast) {
        if (ch === 'K') {
          this.castling.K = true;
          if (this.variant === 'chess960') {
            for (let f = 7; f > wkFile; f--) if (board[56 + f] === 'R') { this.rookFiles.wk = f; break; }
          }
        } else if (ch === 'Q') {
          this.castling.Q = true;
          if (this.variant === 'chess960') {
            for (let f = 0; f < wkFile; f++) if (board[56 + f] === 'R') { this.rookFiles.wq = f; break; }
          }
        } else if (ch === 'k') {
          this.castling.k = true;
          if (this.variant === 'chess960') {
            for (let f = 7; f > bkFile; f--) if (board[f] === 'r') { this.rookFiles.bk = f; break; }
          }
        } else if (ch === 'q') {
          this.castling.q = true;
          if (this.variant === 'chess960') {
            for (let f = 0; f < bkFile; f++) if (board[f] === 'r') { this.rookFiles.bq = f; break; }
          }
        } else if (ch >= 'A' && ch <= 'H') {
          const rf = ch.charCodeAt(0) - 65;
          if (rf > wkFile) { this.castling.K = true; this.rookFiles.wk = rf; }
          else if (rf < wkFile) { this.castling.Q = true; this.rookFiles.wq = rf; }
        } else if (ch >= 'a' && ch <= 'h') {
          const rf = ch.charCodeAt(0) - 97;
          if (rf > bkFile) { this.castling.k = true; this.rookFiles.bk = rf; }
          else if (rf < bkFile) { this.castling.q = true; this.rookFiles.bq = rf; }
        }
      }
    }

    this.ep = parts[3] && parts[3] !== '-' ? Chess.sqToIdx(parts[3]) : -1;
    this.halfmove = Number(parts[4] || 0) || 0;
    this.fullmove = Number(parts[5] || 1) || 1;

    this.checks = { w: 0, b: 0 };
    if (parts[6]) {
      const m = parts[6].match(/^\+?(\d+)\+(\d+)$/);
      if (m) {
        this.checks.w = Number(m[1]) || 0;
        this.checks.b = Number(m[2]) || 0;
      }
    }
  }

  fen() {
    let out = '';
    for (let r = 0; r < 8; r++) {
      let empty = 0;
      for (let f = 0; f < 8; f++) {
        const idx = r * 8 + f;
        const p = this.board[idx];
        if (!p) empty++;
        else {
          if (empty) { out += empty; empty = 0; }
          out += p;
          if (this.variant === 'crazyhouse' && this.promoted[idx]) out += '~';
        }
      }
      if (empty) out += empty;
      if (r < 7) out += '/';
    }
    if (this.variant === 'crazyhouse') {
      let pk = '';
      for (const t of Chess.POCKET_PIECES) pk += t.toUpperCase().repeat(this.pockets.w[t] || 0);
      for (const t of Chess.POCKET_PIECES) pk += t.repeat(this.pockets.b[t] || 0);
      out += `[${pk}]`;
    }
    let cast = '';
    if (this.variant === 'chess960') {
      if (this.castling.K) cast += this.rookFiles.wk === 7 ? 'K' : String.fromCharCode(65 + this.rookFiles.wk);
      if (this.castling.Q) cast += this.rookFiles.wq === 0 ? 'Q' : String.fromCharCode(65 + this.rookFiles.wq);
      if (this.castling.k) cast += this.rookFiles.bk === 7 ? 'k' : String.fromCharCode(97 + this.rookFiles.bk);
      if (this.castling.q) cast += this.rookFiles.bq === 0 ? 'q' : String.fromCharCode(97 + this.rookFiles.bq);
    } else {
      cast =
        (this.castling.K ? 'K' : '') +
        (this.castling.Q ? 'Q' : '') +
        (this.castling.k ? 'k' : '') +
        (this.castling.q ? 'q' : '');
    }
    cast = cast || '-';
    const epStr = this.ep >= 0 ? Chess.idxToSq(this.ep) : '-';
    const extra = this.variant === 'threeCheck' ? ` +${this.checks.w}+${this.checks.b}` : '';
    return `${out} ${this.turn} ${cast} ${epStr} ${this.halfmove} ${this.fullmove}${extra}`;
  }

  ply() {
    return (this.fullmove - 1) * 2 + (this.turn === 'b' ? 1 : 0);
  }

  piecesMap() {
    const map = {};
    for (let i = 0; i < 64; i++) {
      if (this.board[i]) map[Chess.idxToSq(i)] = this.board[i];
    }
    return map;
  }

  static isWhite(p) { return p && p === p.toUpperCase(); }
  static colorOf(p) { return p ? (p === p.toUpperCase() ? 'w' : 'b') : null; }

  kingSquare(color) {
    const k = color === 'w' ? 'K' : 'k';
    return this.board.indexOf(k);
  }

  _kingsAdjacent() {
    const wk = this.kingSquare('w');
    const bk = this.kingSquare('b');
    if (wk < 0 || bk < 0) return false;
    return Math.abs((wk >> 3) - (bk >> 3)) <= 1 && Math.abs((wk & 7) - (bk & 7)) <= 1;
  }

  isSquareAttacked(sq, byColor) {
    const r = sq >> 3, f = sq & 7;
    const isW = byColor === 'w';
    const pawn = isW ? 'P' : 'p';
    const pr = isW ? r + 1 : r - 1;
    if (pr >= 0 && pr < 8) {
      if (f > 0 && this.board[pr * 8 + f - 1] === pawn) return true;
      if (f < 7 && this.board[pr * 8 + f + 1] === pawn) return true;
    }

    const knight = isW ? 'N' : 'n';
    const kd = [[-2,-1],[-2,1],[-1,-2],[-1,2],[1,-2],[1,2],[2,-1],[2,1]];
    for (const [dr, df] of kd) {
      const nr = r + dr, nf = f + df;
      if (nr >= 0 && nr < 8 && nf >= 0 && nf < 8 && this.board[nr * 8 + nf] === knight) return true;
    }

    const king = isW ? 'K' : 'k';
    for (let dr = -1; dr <= 1; dr++) {
      for (let df = -1; df <= 1; df++) {
        if (!dr && !df) continue;
        const nr = r + dr, nf = f + df;
        if (nr >= 0 && nr < 8 && nf >= 0 && nf < 8 && this.board[nr * 8 + nf] === king) return true;
      }
    }

    const bishop = isW ? 'B' : 'b', rook = isW ? 'R' : 'r', queen = isW ? 'Q' : 'q';
    const diag = [[-1,-1],[-1,1],[1,-1],[1,1]];
    for (const [dr, df] of diag) {
      let nr = r + dr, nf = f + df;
      while (nr >= 0 && nr < 8 && nf >= 0 && nf < 8) {
        const p = this.board[nr * 8 + nf];
        if (p) { if (p === bishop || p === queen) return true; break; }
        nr += dr; nf += df;
      }
    }
    const ortho = [[-1,0],[1,0],[0,-1],[0,1]];
    for (const [dr, df] of ortho) {
      let nr = r + dr, nf = f + df;
      while (nr >= 0 && nr < 8 && nf >= 0 && nf < 8) {
        const p = this.board[nr * 8 + nf];
        if (p) { if (p === rook || p === queen) return true; break; }
        nr += dr; nf += df;
      }
    }
    return false;
  }

  inCheck(color = this.turn) {
    if (this.variant === 'antichess') return false;
    const k = this.kingSquare(color);
    if (k < 0) return false;
    if (this.variant === 'atomic' && this._kingsAdjacent()) return false;
    return this.isSquareAttacked(k, color === 'w' ? 'b' : 'w');
  }

  _canCastle960(us, kIdx, rFile, kDestFile, rDestFile) {
    const rankBase = us === 'w' ? 56 : 0;
    const them = us === 'w' ? 'b' : 'w';
    const rookChar = us === 'w' ? 'R' : 'r';
    const rIdx = rankBase + rFile;
    if (this.board[rIdx] !== rookChar) return false;
    const kFile = kIdx & 7;
    const minClear = Math.min(kFile, rFile, kDestFile, rDestFile);
    const maxClear = Math.max(kFile, rFile, kDestFile, rDestFile);
    for (let f = minClear; f <= maxClear; f++) {
      const sq = rankBase + f;
      if (sq === kIdx || sq === rIdx) continue;
      if (this.board[sq]) return false;
    }
    const step = kDestFile >= kFile ? 1 : -1;
    for (let f = kFile; ; f += step) {
      if (this.isSquareAttacked(rankBase + f, them)) return false;
      if (f === kDestFile) break;
    }
    return true;
  }

  _pseudoMoves() {
    const moves = [];
    const us = this.turn;
    const them = us === 'w' ? 'b' : 'w';
    const v = this.variant;
    const promos = v === 'antichess' ? ['q', 'r', 'b', 'n', 'k'] : ['q', 'r', 'b', 'n'];
    const push = (from, to, promo = null, flag = '', drop = null) => moves.push({ from, to, promo, flag, drop });

    for (let i = 0; i < 64; i++) {
      const p = this.board[i];
      if (!p || Chess.colorOf(p) !== us) continue;
      const r = i >> 3, f = i & 7;
      const t = p.toLowerCase();

      if (t === 'p') {
        const dir = us === 'w' ? -1 : 1;
        const startRank = us === 'w' ? 6 : 1;
        const promoRank = us === 'w' ? 0 : 7;
        const nr = r + dir;
        if (nr >= 0 && nr < 8) {
          const one = nr * 8 + f;
          if (!this.board[one]) {
            if (nr === promoRank) {
              for (const pr of promos) push(i, one, pr);
            } else {
              push(i, one);
              const canDouble = r === startRank || (v === 'horde' && us === 'w' && r === 7);
              if (canDouble) {
                const two = (r + dir * 2) * 8 + f;
                if (!this.board[two]) push(i, two, null, r === startRank ? 'dp' : '');
              }
            }
          }
          for (const df of [-1, 1]) {
            const nf = f + df;
            if (nf < 0 || nf > 7) continue;
            const cap = nr * 8 + nf;
            const target = this.board[cap];
            if (target && Chess.colorOf(target) === them) {
              if (nr === promoRank) {
                for (const pr of promos) push(i, cap, pr);
              } else {
                push(i, cap);
              }
            } else if (cap === this.ep) {
              push(i, cap, null, 'ep');
            }
          }
        }
      } else if (t === 'n') {
        for (const [dr, df] of [[-2,-1],[-2,1],[-1,-2],[-1,2],[1,-2],[1,2],[2,-1],[2,1]]) {
          const nr = r + dr, nf = f + df;
          if (nr < 0 || nr > 7 || nf < 0 || nf > 7) continue;
          const to = nr * 8 + nf;
          if (Chess.colorOf(this.board[to]) !== us) push(i, to);
        }
      } else if (t === 'k') {
        for (let dr = -1; dr <= 1; dr++) {
          for (let df = -1; df <= 1; df++) {
            if (!dr && !df) continue;
            const nr = r + dr, nf = f + df;
            if (nr < 0 || nr > 7 || nf < 0 || nf > 7) continue;
            const to = nr * 8 + nf;
            const target = this.board[to];
            if (v === 'atomic' && target) continue; // Atomic kings cannot capture
            if (Chess.colorOf(target) !== us) push(i, to);
          }
        }
        // Castling
        if (v !== 'antichess' && v !== 'racingKings') {
          if (v === 'chess960') {
            if (us === 'w' && r === 7) {
              if (this.castling.K && this._canCastle960('w', i, this.rookFiles.wk, 6, 5)) push(i, 62, null, 'ck');
              if (this.castling.Q && this._canCastle960('w', i, this.rookFiles.wq, 2, 3)) push(i, 58, null, 'cq');
            } else if (us === 'b' && r === 0) {
              if (this.castling.k && this._canCastle960('b', i, this.rookFiles.bk, 6, 5)) push(i, 6, null, 'ck');
              if (this.castling.q && this._canCastle960('b', i, this.rookFiles.bq, 2, 3)) push(i, 2, null, 'cq');
            }
          } else if (us === 'w' && i === 60 && !this.isSquareAttacked(60, 'b')) {
            if (this.castling.K && !this.board[61] && !this.board[62] && this.board[63] === 'R' &&
                !this.isSquareAttacked(61, 'b') && !this.isSquareAttacked(62, 'b')) {
              push(60, 62, null, 'ck');
            }
            if (this.castling.Q && !this.board[59] && !this.board[58] && !this.board[57] && this.board[56] === 'R' &&
                !this.isSquareAttacked(59, 'b') && !this.isSquareAttacked(58, 'b')) {
              push(60, 58, null, 'cq');
            }
          } else if (us === 'b' && i === 4 && !this.isSquareAttacked(4, 'w')) {
            if (this.castling.k && !this.board[5] && !this.board[6] && this.board[7] === 'r' &&
                !this.isSquareAttacked(5, 'w') && !this.isSquareAttacked(6, 'w')) {
              push(4, 6, null, 'ck');
            }
            if (this.castling.q && !this.board[3] && !this.board[2] && !this.board[1] && this.board[0] === 'r' &&
                !this.isSquareAttacked(3, 'w') && !this.isSquareAttacked(2, 'w')) {
              push(4, 2, null, 'cq');
            }
          }
        }
      } else {
        const dirs = t === 'b'
          ? [[-1,-1],[-1,1],[1,-1],[1,1]]
          : t === 'r'
            ? [[-1,0],[1,0],[0,-1],[0,1]]
            : [[-1,-1],[-1,1],[1,-1],[1,1],[-1,0],[1,0],[0,-1],[0,1]];
        for (const [dr, df] of dirs) {
          let nr = r + dr, nf = f + df;
          while (nr >= 0 && nr < 8 && nf >= 0 && nf < 8) {
            const to = nr * 8 + nf;
            const target = this.board[to];
            if (!target) push(i, to);
            else {
              if (Chess.colorOf(target) === them) push(i, to);
              break;
            }
            nr += dr; nf += df;
          }
        }
      }
    }

    // Crazyhouse pocket drops
    if (v === 'crazyhouse') {
      const pk = this.pockets[us];
      for (const pt of Chess.POCKET_PIECES) {
        if ((pk[pt] || 0) <= 0) continue;
        const startIdx = pt === 'p' ? 8 : 0;
        const endIdx = pt === 'p' ? 56 : 64;
        for (let to = startIdx; to < endIdx; to++) {
          if (!this.board[to]) push(-1, to, null, 'drop', pt);
        }
      }
    }

    return moves;
  }

  _clearRookCastling(sq) {
    if (sq === 56 + this.rookFiles.wk) this.castling.K = false;
    if (sq === 56 + this.rookFiles.wq) this.castling.Q = false;
    if (sq === this.rookFiles.bk) this.castling.k = false;
    if (sq === this.rookFiles.bq) this.castling.q = false;
  }

  _applyUnchecked(m) {
    const us = this.turn;
    const v = this.variant;

    if (m.flag === 'drop' && m.drop) {
      this.board[m.to] = us === 'w' ? m.drop.toUpperCase() : m.drop;
      this.promoted[m.to] = false;
      this.pockets[us][m.drop] = Math.max(0, (this.pockets[us][m.drop] || 0) - 1);
      this.ep = -1;
      if (m.drop === 'p') this.halfmove = 0;
      else this.halfmove++;
      if (us === 'b') this.fullmove++;
      this.turn = us === 'w' ? 'b' : 'w';
      return;
    }

    const p = this.board[m.from];
    const wasPromoted = this.promoted[m.from];
    const captured = this.board[m.to];
    const capPromoted = this.promoted[m.to];
    const isEp = m.flag === 'ep';

    // Crazyhouse: add captured piece to capturer's pocket (promoted pieces revert to pawn)
    if (v === 'crazyhouse') {
      if (isEp) {
        this.pockets[us].p = (this.pockets[us].p || 0) + 1;
      } else if (captured && captured.toLowerCase() !== 'k') {
        const capType = capPromoted ? 'p' : captured.toLowerCase();
        this.pockets[us][capType] = (this.pockets[us][capType] || 0) + 1;
      }
    }

    this.board[m.from] = null;
    this.promoted[m.from] = false;

    if (m.flag === 'ck' || m.flag === 'cq') {
      const rankBase = us === 'w' ? 56 : 0;
      const rFile = m.flag === 'ck'
        ? (us === 'w' ? this.rookFiles.wk : this.rookFiles.bk)
        : (us === 'w' ? this.rookFiles.wq : this.rookFiles.bq);
      const rFrom = rankBase + rFile;
      const kTo = rankBase + (m.flag === 'ck' ? 6 : 2);
      const rTo = rankBase + (m.flag === 'ck' ? 5 : 3);
      this.board[rFrom] = null;
      this.promoted[rFrom] = false;
      this.board[kTo] = us === 'w' ? 'K' : 'k';
      this.promoted[kTo] = false;
      this.board[rTo] = us === 'w' ? 'R' : 'r';
      this.promoted[rTo] = false;
    } else {
      this.board[m.to] = m.promo ? (us === 'w' ? m.promo.toUpperCase() : m.promo) : p;
      this.promoted[m.to] = Boolean(m.promo) || wasPromoted;
      if (isEp) {
        const capIdx = us === 'w' ? m.to + 8 : m.to - 8;
        this.board[capIdx] = null;
        this.promoted[capIdx] = false;
      }
    }

    // Atomic explosion on capture
    if (v === 'atomic' && (captured || isEp)) {
      const cr = m.to >> 3, cf = m.to & 7;
      this.board[m.to] = null;
      this.promoted[m.to] = false;
      this._clearRookCastling(m.to);
      for (let dr = -1; dr <= 1; dr++) {
        for (let df = -1; df <= 1; df++) {
          if (!dr && !df) continue;
          const nr = cr + dr, nf = cf + df;
          if (nr < 0 || nr > 7 || nf < 0 || nf > 7) continue;
          const sq = nr * 8 + nf;
          const adj = this.board[sq];
          if (adj && adj.toLowerCase() !== 'p') {
            this.board[sq] = null;
            this.promoted[sq] = false;
            this._clearRookCastling(sq);
          }
        }
      }
    }

    // Update castling rights
    if (p === 'K') { this.castling.K = false; this.castling.Q = false; }
    if (p === 'k') { this.castling.k = false; this.castling.q = false; }
    this._clearRookCastling(m.from);
    this._clearRookCastling(m.to);

    this.ep = m.flag === 'dp' ? ((m.from + m.to) >> 1) : -1;
    if (p.toLowerCase() === 'p' || captured || isEp) this.halfmove = 0;
    else this.halfmove++;
    if (us === 'b') this.fullmove++;
    this.turn = us === 'w' ? 'b' : 'w';

    // Three-Check: increment check counter if opponent is now in check
    if (v === 'threeCheck' && this.inCheck(this.turn)) {
      this.checks[us]++;
    }
  }

  _isVariantTerminal() {
    const v = this.variant;
    if (v === 'atomic') {
      return this.kingSquare('w') < 0 || this.kingSquare('b') < 0;
    }
    if (v === 'threeCheck') {
      return this.checks.w >= 3 || this.checks.b >= 3;
    }
    if (v === 'kingOfTheHill') {
      const wk = this.kingSquare('w'), bk = this.kingSquare('b');
      const isCenter = sq => sq === 27 || sq === 28 || sq === 35 || sq === 36;
      return isCenter(wk) || isCenter(bk);
    }
    if (v === 'racingKings') {
      const wk = this.kingSquare('w'), bk = this.kingSquare('b');
      const w8 = wk >= 0 && wk < 8;
      const b8 = bk >= 0 && bk < 8;
      if (w8 && b8) return true;
      if (this.turn === 'w' && (w8 || b8)) return true;
    }
    if (v === 'horde') {
      if (!this.board.some(p => p && Chess.isWhite(p))) return true;
    }
    if (v === 'antichess') {
      const us = this.turn;
      if (!this.board.some(p => p && Chess.colorOf(p) === us)) return true;
    }
    return false;
  }

  legalMoves() {
    if (this._isVariantTerminal()) return [];
    const us = this.turn;
    const them = us === 'w' ? 'b' : 'w';
    const v = this.variant;
    const pseudo = this._pseudoMoves();
    const legal = [];

    for (const m of pseudo) {
      const uci = m.flag === 'drop'
        ? `${m.drop.toUpperCase()}@${Chess.idxToSq(m.to)}`
        : (Chess.idxToSq(m.from) + Chess.idxToSq(m.to) + (m.promo || ''));

      if (v === 'antichess') {
        m.uci = uci;
        legal.push(m);
        continue;
      }

      const next = this.clone();
      next._applyUnchecked(m);

      if (v === 'atomic') {
        if (next.kingSquare(us) < 0) continue; // Cannot explode own king
        if (next.kingSquare(them) < 0) {       // Exploding enemy king wins immediately
          m.uci = uci;
          legal.push(m);
          continue;
        }
        if (!next.inCheck(us)) {
          m.uci = uci;
          legal.push(m);
        }
        continue;
      }

      if (v === 'racingKings') {
        if (!next.inCheck(us) && !next.inCheck(them)) {
          m.uci = uci;
          legal.push(m);
        }
        continue;
      }

      if (!next.inCheck(us)) {
        m.uci = uci;
        legal.push(m);
      }
    }

    // Antichess: captures are mandatory
    if (v === 'antichess') {
      const caps = legal.filter(m => Boolean(this.board[m.to]) || m.flag === 'ep');
      if (caps.length) return caps;
    }

    return legal;
  }

  legalMap() {
    const map = {};
    for (const m of this.legalMoves()) map[m.uci] = m;
    return map;
  }

  moveToSan(m, allLegal = null) {
    if (m.flag === 'drop' && m.drop) {
      let san = `${m.drop.toUpperCase()}@${Chess.idxToSq(m.to)}`;
      const next = this.clone();
      next._applyUnchecked(m);
      if (next.inCheck(next.turn)) {
        san += next.legalMoves().length === 0 ? '#' : '+';
      }
      return san;
    }

    const legal = allLegal || this.legalMoves();
    const p = this.board[m.from];
    const t = p.toLowerCase();
    const captured = Boolean(this.board[m.to]) || m.flag === 'ep';

    let san = '';
    if (m.flag === 'ck') san = 'O-O';
    else if (m.flag === 'cq') san = 'O-O-O';
    else if (t === 'p') {
      if (captured) san = Chess.FILES[m.from & 7] + 'x';
      san += Chess.idxToSq(m.to);
      if (m.promo) san += '=' + m.promo.toUpperCase();
    } else {
      san = t.toUpperCase();
      const ambig = legal.filter(o =>
        o.flag !== 'drop' && o.from !== m.from && o.to === m.to && this.board[o.from] === p
      );
      if (ambig.length) {
        const sameFile = ambig.some(o => (o.from & 7) === (m.from & 7));
        const sameRank = ambig.some(o => (o.from >> 3) === (m.from >> 3));
        if (!sameFile) san += Chess.FILES[m.from & 7];
        else if (!sameRank) san += String(8 - (m.from >> 3));
        else san += Chess.idxToSq(m.from);
      }
      if (captured) san += 'x';
      san += Chess.idxToSq(m.to);
    }

    const next = this.clone();
    next._applyUnchecked(m);
    if (this.variant !== 'antichess') {
      if (this.variant === 'atomic' && next.kingSquare(next.turn) < 0) {
        san += '#';
      } else if (next.inCheck(next.turn)) {
        san += (next.legalMoves().length === 0 || (this.variant === 'threeCheck' && next.checks[this.turn] >= 3)) ? '#' : '+';
      }
    }
    return san;
  }

  /** Play either a UCI move ("e2e4", "e7e8q", "P@e4") or a SAN move ("Nf3", "O-O", "exd5", "N@f3", "@e4"). */
  play(input) {
    const raw = (input || '').trim();
    if (raw === '--' || raw === '0000' || raw === 'Z0') {
      if (this.inCheck()) throw new Error('Cannot play null move while in check');
      if (this.turn === 'b') this.fullmove += 1;
      this.turn = this.turn === 'w' ? 'b' : 'w';
      this.ep = -1;
      this.halfmove += 1;
      return { uci: '0000', san: '--' };
    }
    const clean = raw.replace(/[+#!?]+$/g, '');
    const legal = this.legalMoves();

    // 1. Direct UCI match (including Crazyhouse drops like P@e4 / p@e4)
    const rawLower = raw.toLowerCase();
    const uciMatch = legal.find(m => m.uci.toLowerCase() === rawLower);
    if (uciMatch) {
      const san = this.moveToSan(uciMatch, legal);
      this._applyUnchecked(uciMatch);
      return { uci: uciMatch.uci, san };
    }

    // 2. Crazyhouse pawn drop shorthand "@e4" -> "P@e4"
    if (clean.startsWith('@') && clean.length === 3) {
      const dropUci = `P@${clean.slice(1).toLowerCase()}`;
      const dm = legal.find(m => m.uci === dropUci);
      if (dm) {
        const san = this.moveToSan(dm, legal);
        this._applyUnchecked(dm);
        return { uci: dm.uci, san };
      }
    }

    // 3. SAN match
    const normSan = clean.replace(/0-0-0/g, 'O-O-O').replace(/0-0/g, 'O-O');
    for (const m of legal) {
      const s = this.moveToSan(m, legal);
      if (s.replace(/[+#]+$/g, '') === normSan) {
        this._applyUnchecked(m);
        return { uci: m.uci, san: s };
      }
    }

    throw new Error(`Illegal move: ${input}`);
  }

  result() {
    const v = this.variant;
    if (v === 'atomic') {
      if (this.kingSquare('w') < 0) return '0-1';
      if (this.kingSquare('b') < 0) return '1-0';
    }
    if (v === 'threeCheck') {
      if (this.checks.w >= 3) return '1-0';
      if (this.checks.b >= 3) return '0-1';
    }
    if (v === 'kingOfTheHill') {
      const isCenter = sq => sq === 27 || sq === 28 || sq === 35 || sq === 36;
      if (isCenter(this.kingSquare('w'))) return '1-0';
      if (isCenter(this.kingSquare('b'))) return '0-1';
    }
    if (v === 'racingKings') {
      const wk = this.kingSquare('w'), bk = this.kingSquare('b');
      const w8 = wk >= 0 && wk < 8;
      const b8 = bk >= 0 && bk < 8;
      if (w8 && b8) return '1/2-1/2';
      if (this.turn === 'w') {
        if (w8) return '1-0';
        if (b8) return '0-1';
      }
    }
    if (v === 'horde') {
      if (!this.board.some(p => p && Chess.isWhite(p))) return '0-1';
    }

    const legal = this.legalMoves();
    if (legal.length === 0) {
      if (v === 'antichess') return this.turn === 'w' ? '1-0' : '0-1';
      if (this.inCheck(this.turn)) return this.turn === 'w' ? '0-1' : '1-0';
      return '1/2-1/2';
    }
    if (this.halfmove >= 100) return '1/2-1/2';
    return '*';
  }

  /** Convert an array of UCI moves from the current position into readable SAN strings. */
  pvToSan(uciMoves, maxPlies = 12) {
    const sim = this.clone();
    const out = [];
    for (let i = 0; i < Math.min(uciMoves.length, maxPlies); i++) {
      try {
        const res = sim.play(uciMoves[i]);
        out.push(res.san);
      } catch {
        break;
      }
    }
    return out;
  }
}

if (typeof module !== 'undefined') module.exports = Chess;
