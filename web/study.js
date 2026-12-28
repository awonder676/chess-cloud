'use strict';

/**
 * Variation tree & PGN study model (adapted from TrapDoor_v1 for standard chess + Eval Graph).
 * Each node: { move: uci, san, nag?, comment?, evalCp?, evalMate?, children: [] }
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
    node.children = [];
    this.select(this.line.slice(0, index));
    return true;
  }

  notation(initialPly, { pgn = false } = {}) {
    const nagMap = {
      '!': '$1', '?': '$2', '!!': '$3', '??': '$4', '!?': '$5', '?!': '$6',
      '=': '$10', '⩲': '$14', '⩱': '$15', '±': '$16', '∓': '$17', '+-': '$18', '-+': '$19',
    };
    function line(first, alternatives, ply) {
      const parts = [];
      let number = true;
      for (let node = first; node; node = node.children[0]) {
        if (number) parts.push(Math.floor(ply / 2) + 1 + (ply % 2 ? '...' : '.'));
        parts.push(node.san);
        if (node.nag) parts.push(pgn ? (nagMap[node.nag] || '') : node.nag);
        if (node.comment) parts.push('{' + node.comment.replace(/[{}]/g, '') + '}');
        for (const alt of alternatives) parts.push('(' + line(alt, [], ply) + ')');
        ++ply;
        number = alternatives.length > 0 || Boolean(node.comment) || ply % 2 === 0;
        alternatives = node.children.slice(1);
      }
      return parts.filter(Boolean).join(' ');
    }
    return line(this.root.children[0], this.root.children.slice(1), initialPly);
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
