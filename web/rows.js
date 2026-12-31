// Up and Down on a board: to the nearest move on the row above or below in the notation, side lines included.
(() => {
  let goalX = 0;     // Kept over several presses, as a text cursor does.
  let landed = null; // The move the last press ended on. After anything else, the position starts anew.

  function moveByRow(down) {
    const here = currentNode();
    const moves = [...$('history').querySelectorAll('.mv')]
      .map(el => ({ el, rect: el.getBoundingClientRect() }))
      .filter(m => m.rect.height);
    if (!moves.length) return;
    const from = here && notationNodeBtnMap.get(here)?.getBoundingClientRect();
    if (!from?.height) {
      // At the start of the game, or inside a closed side line.
      if (down && !here) moves[0].el.click();
      landed = null;
      return;
    }
    if (here !== landed) goalX = (from.left + from.right) / 2;
    const middle = r => (r.top + r.bottom) / 2;
    const ahead = moves.filter(m => down ? middle(m.rect) > from.bottom : middle(m.rect) < from.top);
    if (!ahead.length) return;
    const row = ahead.reduce((best, m) => (middle(m.rect) < middle(best.rect)) === down ? m : best).rect;
    const away = r => Math.max(r.left - goalX, goalX - r.right, 0);
    ahead.filter(m => Math.abs(middle(m.rect) - middle(row)) < row.height / 2)
      .reduce((best, m) => away(m.rect) < away(best.rect) ? m : best).el.click();
    landed = currentNode();
  }

  // This runs after the app's own keys, so a choice between variations gets the arrows first.
  document.addEventListener('keydown', e => {
    if (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') return;
    if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return;
    if (!$('databasesView').hidden || $('paneNotation').hidden || document.querySelector('dialog[open]')) return;
    if (e.target.closest?.('input, textarea, select, [contenteditable], [role="menu"], [role="listbox"]')) return;
    e.preventDefault();
    moveByRow(e.key === 'ArrowDown');
  });
})();
