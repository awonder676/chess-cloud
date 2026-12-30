'use strict';

const NAG_TO_SYM = {
  1: '!', 2: '?', 3: '!!', 4: '??', 5: '!?', 6: '?!', 7: '□',
  10: '=', 11: '=', 12: '=', 13: '∞', 14: '⩲', 15: '⩱', 16: '±', 17: '∓',
  18: '+-', 19: '-+', 22: '⨀', 32: '⟳', 36: '→', 40: '↑', 44: '=∞',
  132: '⇄', 140: '∆', 142: '⌓', 146: 'N',
};

const SYM_TO_NAG = {
  '!': '$1', '?': '$2', '!!': '$3', '??': '$4', '!?': '$5', '?!': '$6', '□': '$7',
  '=': '$10', '∞': '$13', '⩲': '$14', '⩱': '$15', '±': '$16', '∓': '$17',
  '+-': '$18', '-+': '$19', '⨀': '$22', '⟳': '$32', '→': '$36', '↑': '$40',
  '=∞': '$44', '⇄': '$132', '∆': '$140', '⌓': '$142', 'N': '$146',
};

const COLOR_CODE_TO_NAME = { G: 'green', R: 'red', Y: 'yellow', B: 'blue' };
const COLOR_NAME_TO_CODE = { green: 'G', red: 'R', yellow: 'Y', blue: 'B' };

/**
 * Variation tree & PGN study model (supports full comments, NAGs, and ChessBase/Lichess arrows & squares).
 * Each node: { move: uci, san, nag?, comment?, shapes?: [{from,to,color}], evalCp?, evalMate?, children: [] }
 */
class Study {
  constructor(root = { children: [] }) {
    this.root = root;
    this.line = [];
  }

  add({ moves, labels }) {
    let node = this.root;
    const path = [];
    moves.forEach((move, i) => {
      let child = node.children.find(c => c.move === move);
      if (!child) {
        child = { move, san: labels[i], children: [] };
        node.children.push(child);
      }
      node = child;
      path.push(node);
    });
    return path;
  }

  select(path) {
    this.line = path.slice();
    let node = path.at(-1) || this.root;
    while (node.children.length) {
      node = node.children[0];
      this.line.push(node);
    }
  }

  mainLine() {
    const out = [];
    let node = this.root.children[0];
    while (node) {
      out.push(node);
      node = node.children[0];
    }
    return out;
  }

  isVariation(index) {
    return this.line.slice(0, index).some((node, i) =>
      (i ? this.line[i - 1] : this.root).children[0] !== node
    );
  }

  promote(index) {
    let parent = this.root;
    for (const node of this.line.slice(0, index)) {
      const siblings = parent.children;
      if (siblings[0] !== node) {
        siblings.splice(siblings.indexOf(node), 1);
        siblings.unshift(node);
      }
      parent = node;
    }
  }

  promoteOne(index) {
    let parent = this.root, targetParent = null, targetNode = null;
    for (const node of this.line.slice(0, index)) {
      if (parent.children[0] !== node) {
        targetParent = parent;
        targetNode = node;
      }
      parent = node;
    }
    if (!targetNode) return false;
    const siblings = targetParent.children;
    siblings.splice(siblings.indexOf(targetNode), 1);
    siblings.unshift(targetNode);
    return true;
  }

  deleteLine(index) {
    if (index <= 0) return null;
    let parent = this.root, branchParent = null, branchNode = null, branchIdx = -1;
    const prefix = this.line.slice(0, index);
    prefix.forEach((node, i) => {
      if (parent.children[0] !== node) {
        branchParent = parent;
        branchNode = node;
        branchIdx = i;
      }
      parent = node;
    });
    if (branchNode) {
      const siblings = branchParent.children;
      siblings.splice(siblings.indexOf(branchNode), 1);
      const keep = prefix.slice(0, branchIdx);
      this.select(keep);
      return keep.map(n => n.move);
    }
    const cutParent = index > 1 ? prefix[index - 2] : this.root;
    const cutNode = prefix[index - 1];
    cutParent.children.splice(cutParent.children.indexOf(cutNode), 1);
    const keep = prefix.slice(0, index - 1);
    this.select(keep);
    return keep.map(n => n.move);
  }

  deleteAfter(index) {
    const node = index > 0 ? this.line[index - 1] : this.root;
    if (!node || !node.children.length) return false;
    // ChessBase behavior: if the truncated continuation ends with a game citation
    // (e.g. "1-0 (44) Boyer,M (2463)-Kirk,E (2439) Southend Masters 2023"), preserve it on `node`!
    const refRe = /(?:1-0|0-1|1\/2-1\/2|½-½|\*)\s*(?:\(\d+\)\s*)?[^()]+?\(\d{3,4}\)\s*[-–]\s*[^()]+?(?:\(\d{3,4}\))?[^]*/;
    const preserved = [];
    let walk = node.children[0];
    while (walk) {
      if (walk.comment) {
        const m = walk.comment.match(refRe);
        if (m) preserved.push(m[0].trim());
      }
      walk = walk.children[0];
    }
    node.children = [];
    if (preserved.length) {
      const ref = preserved[preserved.length - 1];
      if (!node.comment || !node.comment.includes(ref)) {
        node.comment = node.comment ? `${node.comment} ${ref}` : ref;
      }
    }
    this.select(this.line.slice(0, index));
    return true;
  }

  static parseCommentAndShapes(raw) {
    const shapes = [];
    let text = raw || '';

    // [%cal Ge2e4,Rc7c5] arrows
    text = text.replace(/\[%cal\s+([^\]]+)\]/gi, (_, list) => {
      for (const item of list.split(',')) {
        const t = item.trim();
        const m = t.match(/^([GRYB])([a-h][1-8])([a-h][1-8])$/i);
        if (m) {
          shapes.push({
            color: COLOR_CODE_TO_NAME[m[1].toUpperCase()] || 'green',
            from: m[2].toLowerCase(),
            to: m[3].toLowerCase(),
          });
        }
      }
      return '';
    });

    // [%csl Gd4,Re5] highlighted squares
    text = text.replace(/\[%csl\s+([^\]]+)\]/gi, (_, list) => {
      for (const item of list.split(',')) {
        const t = item.trim();
        const m = t.match(/^([GRYB])([a-h][1-8])$/i);
        if (m) {
          shapes.push({
            color: COLOR_CODE_TO_NAME[m[1].toUpperCase()] || 'green',
            from: m[2].toLowerCase(),
            to: m[2].toLowerCase(),
          });
        }
      }
      return '';
    });

    // Strip clock/eval/ChessBase internal directives from visible comment text
    text = text.replace(/\[%(?:clk|emt|eval|mdl|evp|wdl|tview|c_effect|diagram)\b[^\]]*\]/gi, '');
    text = text.replace(/\s+/g, ' ').trim();
    return { comment: text, shapes };
  }

  static formatCommentWithShapes(comment, shapes) {
    const parts = [];
    if (comment && comment.trim()) parts.push(comment.replace(/[{}]/g, '').trim());
    if (shapes && shapes.length) {
      const csl = [];
      const cal = [];
      for (const sh of shapes) {
        const code = COLOR_NAME_TO_CODE[sh.color] || 'G';
        if (sh.from === sh.to) csl.push(`${code}${sh.from}`);
        else cal.push(`${code}${sh.from}${sh.to}`);
      }
      if (csl.length) parts.push(`[%csl ${csl.join(',')}]`);
      if (cal.length) parts.push(`[%cal ${cal.join(',')}]`);
    }
    return parts.length ? `{${parts.join(' ')}}` : '';
  }

  notation(initialPly, { pgn = false } = {}) {
    function formatNags(nagStr) {
      if (!nagStr) return '';
      if (!pgn) return nagStr;
      return nagStr
        .split(/\s+/)
        .map(s => SYM_TO_NAG[s] || (s.startsWith('$') ? s : ''))
        .filter(Boolean)
        .join(' ');
    }

    function line(first, alternatives, ply) {
      const parts = [];
      let number = true;
      for (let node = first; node; node = node.children[0]) {
        if (number) parts.push(Math.floor(ply / 2) + 1 + (ply % 2 ? '...' : '.'));
        parts.push(node.san);
        if (node.nag) {
          const nf = formatNags(node.nag);
          if (nf) parts.push(nf);
        }
        const cmt = pgn
          ? Study.formatCommentWithShapes(node.comment, node.shapes)
          : (node.comment ? `{${node.comment.replace(/[{}]/g, '')}}` : '');
        if (cmt) parts.push(cmt);
        for (const alt of alternatives) parts.push('(' + line(alt, [], ply) + ')');
        ++ply;
        number = alternatives.length > 0 || Boolean(cmt) || ply % 2 === 0;
        alternatives = node.children.slice(1);
      }
      return parts.filter(Boolean).join(' ');
    }

    const prefix = [];
    const rootCmt = pgn
      ? Study.formatCommentWithShapes(this.root.comment, this.root.shapes)
      : (this.root.comment ? `{${this.root.comment.replace(/[{}]/g, '')}}` : '');
    if (rootCmt) prefix.push(rootCmt);
    const body = line(this.root.children[0], this.root.children.slice(1), initialPly);
    if (body) prefix.push(body);
    return prefix.join(' ');
  }

  pgnDocument(name = 'Chess Cloud Analysis', startFen = '') {
    const isCustomStart = startFen && startFen !== Chess.START_FEN;
    const initialPly = isCustomStart
      ? (Number(startFen.split(' ')[5]) - 1) * 2 + (startFen.split(' ')[1] === 'b' ? 1 : 0)
      : 0;
    const today = new Date().toISOString().slice(0, 10).replace(/-/g, '.');
    const headers = [
      `[Event "${(name || 'Chess Cloud Analysis').replace(/"/g, "'")}"]`,
      '[Site "chess-cloud"]',
      `[Date "${today}"]`,
      '[Round "?"]',
      '[White "?"]',
      '[Black "?"]',
      '[Result "*"]',
    ];
    if (isCustomStart) {
      headers.push('[SetUp "1"]', `[FEN "${startFen}"]`);
    }
    const movetext = this.notation(initialPly, { pgn: true }) || '*';
    return headers.join('\n') + '\n\n' + movetext + (movetext === '*' ? '\n' : ' *\n');
  }

  static extractFenHeader(text) {
    const m = text.match(/\[FEN\s+"([^"]+)"\]/i);
    return m ? m[1] : '';
  }

  static extractVariantHeader(text) {
    const m = text.match(/\[Variant\s+"([^"]+)"\]/i);
    return m ? m[1] : '';
  }

  /**
   * Full PGN parser preserving nested variations, {comments}, $N NAGs, [%cal]/[%csl] arrows & squares,
   * and Lichess/Chess.com [Variant "..."] rules (including Crazyhouse drops).
   */
  static parsePgn(text, ChessClass, startFen, variantOverride = null) {
    const study = new Study();
    // Isolate ONLY the first game if a multi-game PGN is passed so comments/arrows from other games never leak in
    const rawLines = (text || '').replace(/\r\n?/g, '\n').split('\n');
    const firstGameLines = [];
    let seenMoves = false;
    for (const line of rawLines) {
      const t = line.trim();
      const isHdr = t.startsWith('[') && t.endsWith(']');
      if (isHdr && seenMoves) break;
      if (!isHdr && t) seenMoves = true;
      firstGameLines.push(line);
    }
    const singleGameText = firstGameLines.join('\n');
    const rawVariant = variantOverride || Study.extractVariantHeader(singleGameText) || 'standard';
    const variant = typeof ChessClass.normalizeVariant === 'function'
      ? ChessClass.normalizeVariant(rawVariant)
      : 'standard';
    const defaultStartFen = typeof ChessClass.startFenForVariant === 'function'
      ? ChessClass.startFenForVariant(variant)
      : ChessClass.START_FEN;
    const fen = startFen || Study.extractFenHeader(singleGameText) || defaultStartFen;

    // Strip header tag lines outside of {...} comments
    let body = singleGameText.replace(/^\[[A-Za-z0-9_]+\s+"(?:\\.|[^"\\])*"\]\s*$/gm, '');

    // Tokenize into comments, NAGs, parens, and moves
    const tokens = [];
    let i = 0;
    const len = body.length;
    while (i < len) {
      const ch = body[i];
      if (/\s/.test(ch)) { i++; continue; }
      if (ch === '{') {
        const end = body.indexOf('}', i + 1);
        const raw = end === -1 ? body.slice(i + 1) : body.slice(i + 1, end);
        tokens.push({ type: 'comment', value: raw });
        i = end === -1 ? len : end + 1;
      } else if (ch === ';') {
        const end = body.indexOf('\n', i + 1);
        const raw = end === -1 ? body.slice(i + 1) : body.slice(i + 1, end);
        tokens.push({ type: 'comment', value: raw });
        i = end === -1 ? len : end + 1;
      } else if (ch === '(' || ch === ')') {
        tokens.push({ type: 'paren', value: ch });
        i++;
      } else {
        let j = i;
        while (j < len && !/[\s(){};]/.test(body[j])) j++;
        const tok = body.slice(i, j);
        i = j;
        if (/^\$\d+$/.test(tok)) {
          tokens.push({ type: 'nag', value: Number(tok.slice(1)) });
        } else if (/^\d+\.+$/.test(tok) || tok === '...' || tok === '1-0' || tok === '0-1' || tok === '1/2-1/2' || tok === '*') {
          // move number or game termination token — skip
        } else {
          // Strip leading move number attached to SAN like "1.e4" or "12...Nf6"
          const cleaned = tok.replace(/^\d+\.+/, '');
          if (cleaned) tokens.push({ type: 'move', value: cleaned });
        }
      }
    }

    function attachComment(node, raw) {
      const { comment, shapes } = Study.parseCommentAndShapes(raw);
      if (comment) node.comment = node.comment ? `${node.comment} ${comment}` : comment;
      if (shapes.length) {
        node.shapes = node.shapes || [];
        for (const sh of shapes) {
          if (!node.shapes.some(e => e.from === sh.from && e.to === sh.to && e.color === sh.color)) {
            node.shapes.push(sh);
          }
        }
      }
    }

    function attachNag(node, sym) {
      if (!sym) return;
      if (!node.nag) node.nag = sym;
      else if (!node.nag.split(/\s+/).includes(sym)) node.nag += ' ' + sym;
    }

    let curNode = study.root;
    let curBoard = new ChessClass(fen, variant);
    let prevNode = study.root;
    let prevFen = curBoard.fen();
    const stack = [];
    let mainPath = [];
    let inMain = true;

    for (const tok of tokens) {
      if (tok.type === 'paren' && tok.value === '(') {
        stack.push({ curNode, curFen: curBoard.fen(), prevNode, prevFen, inMain });
        curNode = prevNode;
        curBoard = new ChessClass(prevFen, variant);
        inMain = false;
      } else if (tok.type === 'paren' && tok.value === ')') {
        const saved = stack.pop();
        if (saved) {
          curNode = saved.curNode;
          curBoard = new ChessClass(saved.curFen, variant);
          prevNode = saved.prevNode;
          prevFen = saved.prevFen;
          inMain = saved.inMain;
        }
      } else if (tok.type === 'comment') {
        attachComment(curNode, tok.value);
      } else if (tok.type === 'nag') {
        attachNag(curNode, NAG_TO_SYM[tok.value] || '');
      } else if (tok.type === 'move') {
        // Extract trailing inline annotation glyphs like "e4!!", "Nf6?!", "Qd2+"
        let san = tok.value;
        let inlineNag = '';
        const mNag = san.match(/([!?]{1,2})$/);
        if (mNag) {
          inlineNag = mNag[1];
          san = san.slice(0, -inlineNag.length);
        }
        try {
          const beforeFen = curBoard.fen();
          const res = curBoard.play(san);
          prevNode = curNode;
          prevFen = beforeFen;
          let child = curNode.children.find(c => c.move === res.uci);
          if (!child) {
            child = { move: res.uci, san: res.san, children: [] };
            curNode.children.push(child);
          }
          if (inlineNag) attachNag(child, inlineNag);
          curNode = child;
          if (inMain) mainPath.push(child);
        } catch {
          // Ignore malformed/non-SAN tokens gracefully without dropping the game
        }
      }
    }

    study.select(mainPath);
    return { study, mainPath };
  }

  static paths(text) {
    const tokens = text
      .replace(/\[[^\]]*\]|\{[^}]*\}|;[^\n]*|\$\d+|\d+\.(?:\.\.)?/g, ' ')
      .match(/[()]|[^\s()]+/g) || [];
    let current = [];
    const paths = [current], stack = [];
    for (const token of tokens) {
      if (token === '(') {
        if (!current.length || stack.at(-1)?.length === current.length + 1) {
          throw new Error('A variation must follow a move.');
        }
        stack.push(current);
        current = current.slice(0, -1);
        paths.push(current);
      } else if (token === ')') {
        const outer = stack.pop();
        if (!outer || current.length < outer.length) {
          throw new Error('Check the variation parentheses.');
        }
        current = outer;
      } else if (!['1-0', '0-1', '1/2-1/2', '*', '...'].includes(token)) {
        current.push(token);
      }
    }
    if (stack.length) throw new Error('Close the variation with a parenthesis.');
    return paths;
  }
}

if (typeof module !== 'undefined') module.exports = Study;
