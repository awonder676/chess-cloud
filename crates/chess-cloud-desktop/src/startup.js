// Only the initial, untouched library is eligible. Never capture the desktop.
if (window === window.top) {
  window.__talonNativeStartup = true;
  // Closing Talon reloads the hidden page once to picture the next startup, which begins fresh.
  if (window.name === 'talon-closing') sessionStorage.clear();
  document.addEventListener('DOMContentLoaded', () => {
    // Don't animate the initial selection, palette or layout over the saved image.
    const instant = document.createElement('style');
    instant.textContent = 'body *, body *::before, body *::after { transition: none !important; }';
    document.head.appendChild(instant);
    const restore = () => instant.remove();
    // WebView2 may report userActivation even on a fresh, untouched launch.
    const signal = AbortSignal.timeout(3000);
    signal.addEventListener('abort', restore, { once: true });
    let touched = false;
    for (const event of ['pointerdown', 'keydown', 'input', 'wheel']) {
      document.addEventListener(event, () => { touched = true; }, { capture: true, passive: true, signal });
    }
    const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
    const reveal = async (loaded = false) => {
      await frame();
      if (loaded) await document.fonts.ready;
      await frame();
      restore();
      // Layout is committed before rasterization. Give the compositor the next
      // presentation opportunity before removing the native bitmap.
      if (loaded && !touched) await frame();
      const theme = document.body.dataset.theme === 'light' ? 'light' : 'dark';
      const safe = () => loaded === true && !touched && !signal.aborted &&
        !document.body.inert && !document.hidden &&
        document.querySelector('#databasesView:not([hidden]):not(.db-opened) #dbmHomeDashboard > div') &&
        !document.querySelector('dialog[open], [role="dialog"]:not([hidden]), #toast:not(:empty)') &&
        !document.getElementById('dbmQuickFilterInput')?.value;
      if (safe()) {
        // Rechecked by the native capture callback before writing anything.
        window.__talonCanSavePreview = safe;
        window.ipc.postMessage('library-snapshot:' + theme);
      } else {
        window.ipc.postMessage('library-ready:' + theme);
      }
    };
    Promise.resolve(window.talonReady)
      .then(() => window.talonInitialLibrary)
      .then(reveal, () => reveal(false));
  }, { once: true });
}
