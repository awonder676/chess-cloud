// Remembers which screens were visited, so that closing one returns to the one before it.
// A place is 'home', 'results', 'db:<tab id>' or 'board:<board id>'.
window.TalonPlaces = (() => {
  let visited = []; // Oldest first. Each place once.
  let waiting = false;

  function current() {
    if ($('databasesView').hidden) return `board:${activeBoardId}`;
    if (!$('databasesView').classList.contains('db-opened')) return 'home';
    return dbmActiveTabId === '__results__' ? 'results' : `db:${dbmActiveTabId}`;
  }

  function exists(place) {
    if (place === 'home') return true;
    if (place === 'results') return dbmActiveTabId === '__results__';
    const id = place.slice(place.indexOf(':') + 1);
    return place.startsWith('db:') ? dbmOpenTabs.some(t => t.id === id) : boards.some(b => b.id === id);
  }

  function record() {
    const place = current();
    if (exists(place)) visited = [...visited.filter(p => p !== place && exists(p)), place];
  }

  // One click can pass through several screens. Only the one it ends on counts.
  function note() {
    if (waiting) return;
    waiting = true;
    queueMicrotask(() => { waiting = false; record(); });
  }

  // Call before closing a place. Returns true if it is the one on screen.
  function leave(place) {
    record();
    visited = visited.filter(p => p !== place);
    return current() === place;
  }

  const lastBoard = () => visited.findLast(p => p.startsWith('board:') && exists(p))?.slice(6);

  function goBack() {
    const place = visited.findLast(exists) || 'home';
    if (place.startsWith('board:')) {
      switchToBoard(place.slice(6));
      switchMainView('board');
    } else if (place === 'home') {
      closeDatabaseFullView();
      switchMainView('databases');
    } else {
      switchMainView('databases', true);
      // A database that is still loaded keeps its selection and scroll position.
      if (current() !== place) activateDbmTab(place.slice(3));
    }
  }

  note();
  return { note, leave, lastBoard, goBack };
})();
