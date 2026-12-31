// Columns that can be dragged wider and clicked to sort, for any table. Loaded before the pages that use it.
// Tables with the same key share their widths and their order.
window.TalonColumns = (() => {
  const STORE = 'talon.columns.';
  const orders = {}; // Key of a table to { col, dir }, until Talon closes.
  const UNITS = { k: 1e3, m: 1e6, g: 1e9, t: 1e12 };
  const NUMBER = /^[#$+]?([-−]?[\d,]*\.?\d+)\s*(?:%|([kmgt]?)(?:b|bps|b\/s)|[–/]\s*[\d,.]+)?$/i;

  const heads = table => [...table.tHead.rows[0].cells];
  const tables = key => [...document.querySelectorAll('table[data-cols]')].filter(t => t.dataset.cols === key);
  const seen = th => getComputedStyle(th).display !== 'none';

  // ---- Widths ----
  function setWidths(table) {
    const saved = readJSON(STORE + table.dataset.cols) || {};
    const on = Object.keys(saved).length > 0;
    let sum = 0;
    for (const th of heads(table)) {
      const width = saved[th.dataset.colId] || parseInt(th.dataset.firstWidth, 10) || 90;
      th.style.width = on ? `${width}px` : th.dataset.firstWidth;
      if (seen(th)) sum += width;
    }
    table.classList.toggle('cols-set', on);
    table.style.width = on ? `${sum}px` : table.dataset.firstWidth;
  }

  function addHandle(table, th) {
    const key = table.dataset.cols;
    const handle = document.createElement('span');
    handle.className = 'col-resizer';
    handle.title = 'Drag to resize · double-click to reset all widths';
    handle.onclick = e => e.stopPropagation();
    handle.ondblclick = e => {
      e.stopPropagation();
      localStorage.removeItem(STORE + key);
      tables(key).forEach(setWidths);
    };
    handle.onpointerdown = e => {
      if (e.button) return;
      e.preventDefault();
      e.stopPropagation();
      const all = heads(table).filter(seen).map(el => [el, el.getBoundingClientRect().width]);
      const total = all.reduce((sum, [, w]) => sum + w, 0);
      const start = all.find(([el]) => el === th)[1];
      let moved = false;
      handle.setPointerCapture(e.pointerId);
      handle.onpointermove = ev => {
        const width = Math.max(36, Math.round(start + ev.clientX - e.clientX));
        if (!moved) {
          if (Math.abs(ev.clientX - e.clientX) < 2) return;
          moved = true;
          handle.classList.add('resizing');
          for (const [el, w] of all) el.style.width = `${w}px`;
          table.classList.add('cols-set');
        }
        th.style.width = `${width}px`;
        table.style.width = `${total - start + width}px`;
      };
      handle.onpointerup = handle.onpointercancel = () => {
        handle.onpointermove = handle.onpointerup = handle.onpointercancel = null;
        handle.classList.remove('resizing');
        if (!moved) return;
        const saved = readJSON(STORE + key) || {};
        for (const [el] of all) saved[el.dataset.colId] = Math.round(parseFloat(el.style.width));
        writeJSON(STORE + key, saved);
        tables(key).forEach(setWidths);
      };
    };
    th.append(handle);
  }

  // ---- Order ----
  function valueOf(cell) {
    if (!cell) return '';
    if (cell.dataset.v != null) return cell.dataset.v === '' ? '' : Number(cell.dataset.v);
    const copy = cell.cloneNode(true);
    copy.querySelectorAll('.c-sub, .note').forEach(el => el.remove());
    const text = copy.textContent.trim();
    if (text === '—' || text === '') return '';
    const m = NUMBER.exec(text);
    return m ? Number(m[1].replace('−', '-').replaceAll(',', '')) * (UNITS[m[2]?.toLowerCase()] || 1) : text;
  }

  const isNumbers = values => values.every(v => v === '' || typeof v === 'number') && values.some(v => v !== '');

  function setOrder(table) {
    const order = orders[table.dataset.cols];
    const ths = heads(table);
    for (const th of ths) {
      const on = order?.col === th.dataset.colId;
      const mark = th.querySelector('.sort-ind');
      if (mark) mark.textContent = on ? (order.dir > 0 ? '▲' : '▼') : '';
      if (on) th.setAttribute('aria-sort', order.dir > 0 ? 'ascending' : 'descending'); else th.removeAttribute('aria-sort');
    }
    const body = table.tBodies[0];
    const rows = body ? [...body.rows] : [];
    // A message instead of rows.
    if (!rows.length || rows.some(r => r.cells.length < ths.length)) return;
    if (rows.some(r => r._place == null)) rows.forEach((r, i) => { r._place = i; });
    const at = ths.findIndex(th => th.dataset.colId === order?.col);
    const list = rows.map(row => ({ row, v: at < 0 ? '' : valueOf(row.cells[at]) }));
    const numbers = isNumbers(list.map(x => x.v));
    list.sort((a, b) => {
      // Empty cells stay at the end either way.
      const by = at < 0 ? 0 : (a.v === '') - (b.v === '')
        || (a.v === '' ? 0 : order.dir * (numbers ? a.v - b.v : String(a.v).localeCompare(String(b.v), undefined, { numeric: true })));
      return by || a.row._place - b.row._place;
    });
    if (list.some((x, i) => x.row !== rows[i])) body.append(...list.map(x => x.row));
  }

  // First click, the other way round, then back to the order the page chose.
  function click(table, th) {
    const key = table.dataset.cols;
    const col = th.dataset.colId;
    const at = heads(table).indexOf(th);
    const values = [...table.tBodies[0]?.rows || []].map(r => valueOf(r.cells[at]));
    const first = th.dataset.first === 'asc' || !isNumbers(values) ? 1 : -1;
    const now = orders[key];
    if (now?.col !== col) orders[key] = { col, dir: first };
    else if (now.dir === first) now.dir = -first;
    else delete orders[key];
    tables(key).forEach(setOrder);
  }

  // `sort` and `resize` can be turned off for a table that has its own. `watch` is for a table that stays
  // while its rows are replaced.
  function attach(table, key, { sort = true, resize = true, watch = false } = {}) {
    if (!table?.tHead || table.dataset.cols) return;
    table.dataset.cols = key;
    table.dataset.firstWidth = table.style.width;
    for (const [i, th] of heads(table).entries()) {
      const label = th.textContent.trim();
      th.dataset.colId = th.dataset.col || label || `#${i}`;
      th.dataset.firstWidth = th.style.width;
      if (!label) continue;
      if (sort && !('nosort' in th.dataset)) {
        th.classList.add('sortable-th');
        th.insertAdjacentHTML('beforeend', '<span class="sort-ind"></span>');
        th.addEventListener('click', () => {
          if (!(table._justResizedUntil > performance.now())) click(table, th);
        });
      }
      if (resize) addHandle(table, th);
    }
    if (resize) setWidths(table);
    if (!sort) return;
    setOrder(table);
    if (watch) {
      const observer = new MutationObserver(() => {
        if (!orders[key]) return;
        setOrder(table);
        observer.takeRecords(); // Its own changes.
      });
      observer.observe(table.tBodies[0], { childList: true });
    }
  }

  return { attach };
})();
