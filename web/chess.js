'use strict';

/**
 * Lightweight, zero-dependency standard chess rules engine for browser UI.
 * Handles FEN parsing/serialization, legal move generation, SAN/UCI conversion,
 * castling, en passant, promotions, check/checkmate/stalemate/draw detection.
 */
class Chess {
  static START_FEN = 'rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1';
  static FILES = 'abcdefgh';

  constructor(fen = Chess.START_FEN) {
    this.load(fen);
  }

  clone() {
    const c = new Chess();
    c.board = this.board.slice();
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

  load(fen = Chess.START_FEN) {
    const parts = (fen || Chess.START_FEN).trim().split(/\s+/);
    if (parts.length < 2) throw new Error('Invalid FEN');
    const rows = parts[0].split('/');
    if (rows.length !== 8) throw new Error('Invalid FEN board');

    const board = new Array(64).fill(null);
    for (let r = 0; r < 8; r++) {
      let f = 0;
      for (const ch of rows[r]) {
        if (ch >= '1' && ch <= '8') {
          f += Number(ch);
        } else if ('pnbrqkPNBRQK'.includes(ch)) {
          if (f >= 8) throw new Error('Invalid FEN rank width');
          board[r * 8 + f] = ch;
          f++;
        } else {
          throw new Error(`Invalid FEN character: ${ch}`);
        }
      }
      if (f !== 8) throw new Error('Incomplete FEN rank');
    }

    this.board = board;
    this.turn = parts[1] === 'b' ? 'b' : 'w';
    const cast = parts[2] || '-';
    this.castling = {
      K: cast.includes('K'),
      Q: cast.includes('Q'),
      k: cast.includes('k'),
      q: cast.includes('q'),
    };
    this.ep = parts[3] && parts[3] !== '-' ? Chess.sqToIdx(parts[3]) : -1;
    this.halfmove = Number(parts[4] || 0) || 0;
    this.fullmove = Number(parts[5] || 1) || 1;
  }

  fen() {
    let out = '';
    for (let r = 0; r < 8; r++) {
      let empty = 0;
      for (let f = 0; f < 8; f++) {
        const p = this.board[r * 8 + f];
        if (!p) empty++;
        else {
          if (empty) { out += empty; empty = 0; }
          out += p;
        }
      }
      if (empty) out += empty;
      if (r < 7) out += '/';
    }
    const cast =
      (this.castling.K ? 'K' : '') +
      (this.castling.Q ? 'Q' : '') +
      (this.castling.k ? 'k' : '') +
      (this.castling.q ? 'q' : '') || '-';
    const epStr = this.ep >= 0 ? Chess.idxToSq(this.ep) : '-';
    return `${out} ${this.turn} ${cast} ${epStr} ${this.halfmove} ${this.fullmove}`;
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
    const k = this.kingSquare(color);
    if (k < 0) return false;
    return this.isSquareAttacked(k, color === 'w' ? 'b' : 'w');
  }

  _pseudoMoves() {
    const moves = [];
    const us = this.turn;
    const them = us === 'w' ? 'b' : 'w';
    const push = (from, to, promo = null, flag = '') => moves.push({ from, to, promo, flag });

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
              for (const pr of ['q','r','b','n']) push(i, one, pr);
            } else {
              push(i, one);
              if (r === startRank) {
                const two = (r + dir * 2) * 8 + f;
                if (!this.board[two]) push(i, two, null, 'dp');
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
                for (const pr of ['q','r','b','n']) push(i, cap, pr);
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
            if (Chess.colorOf(this.board[to]) !== us) push(i, to);
          }
        }
        // Castling
        if (us === 'w' && i === 60 && !this.isSquareAttacked(60, 'b')) {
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
    return moves;
  }

  _applyUnchecked(m) {
    const p = this.board[m.from];
    const captured = this.board[m.to];
    const us = this.turn;

    this.board[m.from] = null;
    this.board[m.to] = m.promo ? (us === 'w' ? m.promo.toUpperCase() : m.promo) : p;

    if (m.flag === 'ep') {
      const capIdx = (us === 'w' ? m.to + 8 : m.to - 8);
      this.board[capIdx] = null;
    } else if (m.flag === 'ck') {
      if (us === 'w') { this.board[63] = null; this.board[61] = 'R'; }
      else { this.board[7] = null; this.board[5] = 'r'; }
    } else if (m.flag === 'cq') {
      if (us === 'w') { this.board[56] = null; this.board[59] = 'R'; }
      else { this.board[0] = null; this.board[3] = 'r'; }
    }

    // Update castling rights
    if (p === 'K') { this.castling.K = false; this.castling.Q = false; }
    if (p === 'k') { this.castling.k = false; this.castling.q = false; }
    if (m.from === 63 || m.to === 63) this.castling.K = false;
    if (m.from === 56 || m.to === 56) this.castling.Q = false;
    if (m.from === 7 || m.to === 7) this.castling.k = false;
    if (m.from === 0 || m.to === 0) this.castling.q = false;

    this.ep = m.flag === 'dp' ? ((m.from + m.to) >> 1) : -1;
    if (p.toLowerCase() === 'p' || captured || m.flag === 'ep') this.halfmove = 0;
    else this.halfmove++;
    if (us === 'b') this.fullmove++;
    this.turn = us === 'w' ? 'b' : 'w';
  }

  legalMoves() {
    const us = this.turn;
    const legal = [];
    for (const m of this._pseudoMoves()) {
      const next = this.clone();
      next._applyUnchecked(m);
      if (!next.inCheck(us)) {
        m.uci = Chess.idxToSq(m.from) + Chess.idxToSq(m.to) + (m.promo || '');
        legal.push(m);
      }
    }
    return legal;
  }

  legalMap() {
    const map = {};
    for (const m of this.legalMoves()) map[m.uci] = m;
    return map;
  }

  moveToSan(m, allLegal = null) {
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
        o.from !== m.from && o.to === m.to && this.board[o.from] === p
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
    if (next.inCheck(next.turn)) {
      san += next.legalMoves().length === 0 ? '#' : '+';
    }
    return san;
  }

  /** Play either a UCI move ("e2e4", "e7e8q") or a SAN move ("Nf3", "O-O", "exd5"). Returns { uci, san }. */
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

    // 1. Direct UCI match
    const uciMatch = legal.find(m => m.uci === input.trim().toLowerCase());
    if (uciMatch) {
      const san = this.moveToSan(uciMatch, legal);
      this._applyUnchecked(uciMatch);
      return { uci: uciMatch.uci, san };
    }

    // 2. SAN match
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
    const legal = this.legalMoves();
    if (legal.length === 0) {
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
