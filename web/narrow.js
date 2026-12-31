// The board page in a small window: fewer things in the tab row, so that the tabs can be read.
(() => {
  const menu = $('notSettingsMenu');
  const row = document.createElement('div');
  row.className = 'not-more-tools';
  const MOVED = ['variantSelect', 'smallerBtn', 'biggerBtn', 'copyPgnBtn'];
  const homes = MOVED.map(id => {
    const mark = document.createComment(id);
    $(id).before(mark);
    return mark;
  });
  const small = matchMedia(`(max-width: ${HALF_SCREEN_WIDTH}px)`);
  function place() {
    if (small.matches) {
      row.append(...MOVED.map(id => $(id)));
      menu.prepend(row);
    } else {
      MOVED.forEach((id, i) => homes[i].after($(id)));
      row.remove();
    }
  }
  small.addEventListener('change', () => { place(); applySplits(); });
  place();

  // The panes were left alone while the window was too narrow for two columns.
  matchMedia(`(max-width: ${ONE_COLUMN_WIDTH}px)`).addEventListener('change', applySplits);

  const tabs = $('boardsList');
  tabs.addEventListener('wheel', e => {
    if (tabs.scrollWidth <= tabs.clientWidth || e.deltaX || document.body.classList.contains('vertical-tabs')) return;
    e.preventDefault();
    tabs.scrollLeft += e.deltaY;
  }, { passive: false });
  const showActiveTab = () => {
    if (tabs.scrollWidth <= tabs.clientWidth) return;
    tabs.querySelector('.board-tab.active, .board-group-pill.active-db')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  };
  let waiting = false;
  new MutationObserver(() => {
    if (waiting) return;
    waiting = true;
    requestAnimationFrame(() => { waiting = false; showActiveTab(); });
  }).observe(tabs, { childList: true });
  new ResizeObserver(showActiveTab).observe(tabs);
})();
