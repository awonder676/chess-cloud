// Talon Engine Profiles, Create UCI Engine & Cloud View Controller
// Dedicated module (keeps web/app.js lean per AGENTS.md §8.7).
(() => {
  'use strict';

  const byId = id => document.getElementById(id);

  let profilesCache = [];
  let activeSfProfileId = null;
  let activeLc0ProfileId = null;
  let hostCpuCount = 8;
  let hashPopEl = null;

  // --- Cloud View vs Local View Coordinator ---

  function isCloudActiveAndConnected() {
    const cloudMode = typeof isCloudMode === 'function' && isCloudMode();
    if (!cloudMode) return false;
    const isConn = typeof connected !== 'undefined' && connected;
    const hasTunnel = typeof activeVastInstanceMeta !== 'undefined' && Boolean(activeVastInstanceMeta?.tunneled);
    return isConn || hasTunnel;
  }

  function syncEnginePaneView() {
    const cloudEmpty = byId('cloudEmptyState');
    const localEmpty = byId('localEmptyState');
    const grid = byId('dualEnginesGrid');
    const cloudBtn = byId('engCloudBtn');
    const masterBtn = byId('analyzeToggleBtn');

    const cloudOpen = Boolean(window._cloudViewOpen) || (typeof isCloudMode === 'function' && isCloudMode());
    const cloudConnected = isCloudActiveAndConnected();

    if (cloudBtn) {
      cloudBtn.classList.toggle('active', cloudOpen);
      cloudBtn.title = cloudOpen
        ? (cloudConnected ? 'Connected to Vast.ai Cloud Engine' : 'Click to return to Local Engines')
        : 'Open Cloud Engine (Vast.ai)';
    }

    if (cloudOpen && !cloudConnected) {
      // Cloud tab is open, but no Vast.ai box is connected yet:
      // Show the clean empty cloud state with centered cloud button!
      if (cloudEmpty) cloudEmpty.hidden = false;
      if (localEmpty) localEmpty.hidden = true;
      if (grid) grid.hidden = true;
      if (masterBtn) masterBtn.disabled = true;
      return;
    }

    if (cloudEmpty) cloudEmpty.hidden = true;
    if (masterBtn) masterBtn.disabled = false;

    const sfVis = typeof cfg !== 'undefined' ? cfg.sfVisible !== false : true;
    const lc0Vis = typeof lc0Shown === 'function' ? lc0Shown() : true;
    const anyVisible = sfVis || lc0Vis;

    if (localEmpty) localEmpty.hidden = anyVisible || cloudOpen;
    if (grid) grid.hidden = !anyVisible && !cloudOpen;
  }

  window.syncEnginePaneView = syncEnginePaneView;

  // --- Quick Hash Pill & Popover ---

  function currentSfHashMb() {
    if (typeof cfg !== 'undefined' && cfg.sfHash) return Number(cfg.sfHash);
    if (typeof effectiveDefaultSfHashMb === 'function') return effectiveDefaultSfHashMb();
    return 128;
  }

  function formatHashShort(mb) {
    const n = Number(mb) || 128;
    return n >= 1024 && n % 1024 === 0 ? `${n / 1024}G` : `${n}M`;
  }

  function updateSfHashBtnLabel() {
    const btn = byId('sfHashBtn');
    if (btn) btn.textContent = formatHashShort(currentSfHashMb());
  }
  window.updateSfHashBtnLabel = updateSfHashBtnLabel;

  function closeHashPopover() {
    if (hashPopEl) {
      hashPopEl.remove();
      hashPopEl = null;
    }
  }

  async function setStockfishHash(mb) {
    const hash = Math.max(16, Math.min(65536, Math.round(Number(mb) || 128)));
    if (typeof cfg !== 'undefined') {
      cfg.sfHash = hash;
      if (typeof writeJSON === 'function' && typeof STORAGE_CFG !== 'undefined') {
        writeJSON(STORAGE_CFG, cfg);
      }
    }
    updateSfHashBtnLabel();
    closeHashPopover();
    try {
      await bridgeFetch('/engine/options', {
        method: 'POST',
        body: JSON.stringify({
          engine: 'stockfish',
          options: { Hash: String(hash) },
          multipv: (typeof cfg !== 'undefined' && cfg.sfMultipv) || 3,
        }),
      });
      toast(`Engine Hash set to ${hash} MB`);
    } catch (err) {
      toast(`Failed to set Hash: ${err.message}`);
    }
  }

  const sfHashBtn = byId('sfHashBtn');
  if (sfHashBtn) {
    sfHashBtn.onclick = e => {
      e.stopPropagation();
      if (hashPopEl) {
        closeHashPopover();
        return;
      }
      const pop = document.createElement('div');
      pop.className = 'cpu-popover';
      const presets = [64, 128, 256, 512, 1024, 2048, 4096, 8192];
      const grid = document.createElement('div');
      grid.className = 'cpu-pop-grid';
      const cur = currentSfHashMb();
      for (const p of presets) {
        const b = document.createElement('button');
        b.type = 'button';
        b.textContent = formatHashShort(p);
        if (cur === p) b.classList.add('active');
        b.onclick = () => setStockfishHash(p);
        grid.append(b);
      }
      const form = document.createElement('form');
      form.className = 'cpu-pop-custom';
      form.innerHTML = `<input type="number" min="16" max="65536" value="${cur}" placeholder="Hash MB"><button type="submit">Set</button>`;
      form.onsubmit = ev => {
        ev.preventDefault();
        setStockfishHash(form.querySelector('input').value);
      };
      pop.append(grid, form);
      document.body.append(pop);
      hashPopEl = pop;
      const rect = sfHashBtn.getBoundingClientRect();
      const left = Math.max(8, Math.min(rect.right - 214, window.innerWidth - 222));
      const top = Math.min(rect.bottom + 4, window.innerHeight - pop.offsetHeight - 8);
      pop.style.left = `${left}px`;
      pop.style.top = `${top}px`;
    };
  }

  // --- Engine Profiles API ---

  async function fetchEngineProfiles() {
    try {
      const data = await localApiFetch('/api/engines/profiles');
      profilesCache = Array.isArray(data?.profiles) ? data.profiles : [];
      activeSfProfileId = data?.active_stockfish_id || null;
      activeLc0ProfileId = data?.active_lc0_id || null;
      defaultSfThreads = profilesCache.find(p => p.id === activeSfProfileId)?.threads || 0;
      updateSfCpuBtnLabel();
      if (data?.host_cpus) hostCpuCount = Number(data.host_cpus) || 8;
      renderEngineMenuProfiles();
      if (byId('addEngineDialog')?.open) renderAddEngineList();
      return profilesCache;
    } catch {
      return profilesCache;
    }
  }

  function getDefaultProfile() {
    return profilesCache.find(p => p.is_default) || profilesCache[0] || null;
  }

  function escapeText(s) {
    return String(s ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function shortPath(p) {
    if (!p) return '';
    const parts = p.split(/[\\/]/);
    return parts.length <= 2 ? p : `…\\${parts.slice(-2).join('\\')}`;
  }

  async function loadProfile(profileId, startNow = true) {
    if (!profileId) return;
    // If currently in Cloud empty state, switch back to local first
    if (window._cloudViewOpen && !isCloudActiveAndConnected()) {
      window._cloudViewOpen = false;
    } else if (typeof isCloudMode === 'function' && isCloudMode()) {
      if (typeof switchToLocalEngines === 'function') switchToLocalEngines(true);
    }

    try {
      const res = await localApiFetch(`/api/engines/profiles/${encodeURIComponent(profileId)}/load`, {
        method: 'POST',
        body: JSON.stringify({ start: startNow }),
      });
      const p = res?.profile;
      activeSfProfileId = res?.active_stockfish_id || activeSfProfileId;
      activeLc0ProfileId = res?.active_lc0_id || activeLc0ProfileId;

      if (p && typeof cfg !== 'undefined') {
        if (p.slot === 'lc0') {
          cfg.lc0Visible = true;
          cfg.lc0Enabled = true;
          cfg.lc0Threads = p.threads || 2;
          cfg.lc0Multipv = p.multipv || 3;
          if (byId('lc0MultipvVal')) byId('lc0MultipvVal').textContent = String(cfg.lc0Multipv);
        } else {
          cfg.sfVisible = true;
          cfg.sfEnabled = true;
          cfg.sfThreads = p.threads || 4;
          cfg.sfHash = p.hash_mb || 128;
          cfg.sfMultipv = p.multipv || 3;
          if (byId('sfMultipvVal')) byId('sfMultipvVal').textContent = String(cfg.sfMultipv);
          if (typeof updateSfCpuBtnLabel === 'function') updateSfCpuBtnLabel();
          updateSfHashBtnLabel();
        }
        if (startNow && typeof analyzePaused !== 'undefined') {
          analyzePaused = false;
        }
        if (typeof writeJSON === 'function' && typeof STORAGE_CFG !== 'undefined') {
          writeJSON(STORAGE_CFG, cfg);
        }
        if (typeof syncEngineTogglesUi === 'function') syncEngineTogglesUi();
        if (typeof syncEngineSourceUi === 'function') syncEngineSourceUi();
        if (res?.status && typeof applyBridgeStatus === 'function') {
          applyBridgeStatus(res.status);
        }
        if (startNow && typeof scheduleAnalyze === 'function') {
          scheduleAnalyze();
        }
      }
      renderEngineMenuProfiles();
      if (byId('addEngineDialog')?.open) renderAddEngineList();
      toast(`Loaded engine: ${p?.name || profileId}`);
    } catch (err) {
      toast(`Failed to load engine: ${err.message}`);
    }
  }

  async function loadDefaultEngine() {
    closeEngineMenu();
    await fetchEngineProfiles();
    const def = getDefaultProfile();
    if (!def) {
      toast('No default engine configured yet — create one below.');
      openCreateEngineDialog(null);
      return;
    }
    await loadProfile(def.id, true);
  }

  // --- Engine Dropdown Menu (Default Engine / Add Engine / Create UCI Engine) ---

  function closeEngineMenu() {
    const dd = byId('engineMenuDropdown');
    if (dd) dd.hidden = true;
  }

  function renderEngineMenuProfiles() {
    const def = getDefaultProfile();
    const sub = byId('engMenuDefaultSub');
    if (sub) {
      sub.textContent = def
        ? `${def.name} · ${def.threads}T · ${formatHashShort(def.hash_mb)}`
        : 'Set up your default UCI engine';
    }
    const sep = byId('engMenuProfilesSep');
    const list = byId('engMenuProfilesList');
    if (!list) return;
    list.innerHTML = '';
    if (!profilesCache.length) {
      if (sep) sep.hidden = true;
      return;
    }
    if (sep) sep.hidden = false;
    for (const p of profilesCache.slice(0, 6)) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'eng-dd-profile-item';
      const isActive = p.id === activeSfProfileId || p.id === activeLc0ProfileId;
      btn.innerHTML = `
        <span class="eng-dd-prof-name">${p.is_default ? '★ ' : ''}${escapeText(p.name)}</span>
        <span class="eng-dd-prof-meta">${isActive ? 'Active · ' : ''}${p.threads}T · ${formatHashShort(p.hash_mb)}</span>
      `;
      btn.onclick = () => {
        closeEngineMenu();
        loadProfile(p.id, true);
      };
      list.append(btn);
    }
  }

  const engineMenuBtn = byId('engineMenuBtn');
  if (engineMenuBtn) {
    engineMenuBtn.onclick = async e => {
      e.stopPropagation();
      const dd = byId('engineMenuDropdown');
      if (!dd) return;
      const opening = dd.hidden;
      dd.hidden = !opening;
      if (opening) {
        await fetchEngineProfiles();
      }
    };
  }

  byId('engMenuDefaultBtn')?.addEventListener('click', loadDefaultEngine);
  byId('engMenuAddBtn')?.addEventListener('click', () => {
    closeEngineMenu();
    openAddEngineDialog();
  });
  byId('engMenuCreateBtn')?.addEventListener('click', () => {
    closeEngineMenu();
    openCreateEngineDialog(null);
  });

  // Empty local state quick buttons
  byId('emptyDefaultEngBtn')?.addEventListener('click', loadDefaultEngine);
  byId('emptyAddEngBtn')?.addEventListener('click', openAddEngineDialog);
  byId('emptyCreateEngBtn')?.addEventListener('click', () => openCreateEngineDialog(null));

  // --- Add Engine / Profiles Modal ---

  async function openAddEngineDialog() {
    const dlg = byId('addEngineDialog');
    if (!dlg) return;
    if (byId('aeError')) byId('aeError').textContent = '';
    await fetchEngineProfiles();
    renderAddEngineList();
    dlg.showModal();
  }

  function renderAddEngineList() {
    const wrap = byId('aeProfilesList');
    if (!wrap) return;
    wrap.innerHTML = '';
    if (!profilesCache.length) {
      wrap.innerHTML = `
        <div class="eng-prof-empty">
          <p class="note" style="margin:0 0 8px">No saved UCI engine profiles yet.</p>
          <button type="button" class="primary-sm" id="aeEmptyCreateBtn">＋ Create UCI Engine…</button>
        </div>
      `;
      byId('aeEmptyCreateBtn')?.addEventListener('click', () => {
        byId('addEngineDialog')?.close();
        openCreateEngineDialog(null);
      });
      return;
    }

    for (const p of profilesCache) {
      const isActive = p.id === activeSfProfileId || p.id === activeLc0ProfileId;
      const row = document.createElement('div');
      row.className = 'eng-prof-card' + (isActive ? ' active' : '');
      const slotLabel = p.slot === 'lc0' ? 'Lc0 / Net' : 'UCI';
      const nnueText = p.nnue_path ? ` · Net: ${shortPath(p.nnue_path)}` : '';
      row.innerHTML = `
        <div class="eng-prof-info">
          <div class="eng-prof-title">
            <strong>${escapeText(p.name)}</strong>
            <span class="eng-tag">${slotLabel}</span>
            ${p.is_default ? '<span class="eng-tag eng-tag-def">★ Default</span>' : ''}
            ${isActive ? '<span class="eng-tag eng-tag-act">Loaded</span>' : ''}
          </div>
          <div class="eng-prof-meta">
            <span>${p.threads} Threads · ${p.hash_mb} MB Hash · MultiPV ${p.multipv}</span>
          </div>
          <div class="eng-prof-path" title="${escapeText(p.binary)}">${escapeText(shortPath(p.binary))}${escapeText(nnueText)}</div>
        </div>
        <div class="eng-prof-actions">
          <button type="button" class="primary-sm" data-act="load">Load</button>
          ${p.is_default ? '' : '<button type="button" class="outline-btn" data-act="default" title="Set as Default Engine">★ Default</button>'}
          <button type="button" class="outline-btn" data-act="edit">Edit</button>
          <button type="button" class="outline-btn danger-btn" data-act="delete" title="Remove profile">✕</button>
        </div>
      `;

      row.querySelector('[data-act="load"]')?.addEventListener('click', async () => {
        await loadProfile(p.id, true);
        byId('addEngineDialog')?.close();
      });
      row.querySelector('[data-act="default"]')?.addEventListener('click', async () => {
        try {
          await localApiFetch(`/api/engines/profiles/${encodeURIComponent(p.id)}/default`, { method: 'POST' });
          await fetchEngineProfiles();
          toast(`Default engine set to ${p.name}`);
        } catch (err) {
          if (byId('aeError')) byId('aeError').textContent = err.message;
        }
      });
      row.querySelector('[data-act="edit"]')?.addEventListener('click', () => {
        byId('addEngineDialog')?.close();
        openCreateEngineDialog(p);
      });
      row.querySelector('[data-act="delete"]')?.addEventListener('click', async () => {
        if (!window.confirm(`Remove engine profile "${p.name}"? (The executable on disk is not deleted.)`)) return;
        try {
          await localApiFetch(`/api/engines/profiles/${encodeURIComponent(p.id)}`, { method: 'DELETE' });
          await fetchEngineProfiles();
          toast(`Removed profile: ${p.name}`);
        } catch (err) {
          if (byId('aeError')) byId('aeError').textContent = err.message;
        }
      });

      wrap.append(row);
    }
  }

  byId('aeCreateNewBtn')?.addEventListener('click', () => {
    byId('addEngineDialog')?.close();
    openCreateEngineDialog(null);
  });

  // --- Create / Edit UCI Engine Modal ---

  function syncCreateDialogSlotFields() {
    const isLc0 = byId('ceSlot')?.value === 'lc0';
    const nnueLbl = byId('ceNnueLabel');
    if (nnueLbl) {
      nnueLbl.innerHTML = isLc0
        ? 'Weights File (<code>WeightsFile</code>)'
        : 'NNUE File (<code>EvalFile</code>)';
    }
    const backendWrap = byId('ceBackendWrap');
    if (backendWrap) backendWrap.hidden = !isLc0;
  }

  byId('ceSlot')?.addEventListener('change', syncCreateDialogSlotFields);

  function openCreateEngineDialog(profile) {
    const dlg = byId('createEngineDialog');
    if (!dlg) return;
    const editing = Boolean(profile);
    if (byId('ceTitle')) byId('ceTitle').textContent = editing ? `Edit Engine: ${profile.name}` : 'Create UCI Engine';
    if (byId('ceSubmitBtn')) byId('ceSubmitBtn').textContent = editing ? 'Save Changes' : 'Save Engine Profile';
    if (byId('ceProfileId')) byId('ceProfileId').value = editing ? profile.id : '';
    if (byId('ceName')) byId('ceName').value = editing ? profile.name : '';
    if (byId('ceSlot')) byId('ceSlot').value = editing ? (profile.slot || 'stockfish') : 'stockfish';
    if (byId('ceBinary')) byId('ceBinary').value = editing ? (profile.binary || '') : '';
    if (byId('ceNnue')) byId('ceNnue').value = editing ? (profile.nnue_path || '') : '';
    if (byId('ceHash')) byId('ceHash').value = String(editing ? (profile.hash_mb || 128) : currentSfHashMb());
    if (byId('ceThreads')) byId('ceThreads').value = String(editing ? (profile.threads || 4) : Math.max(1, hostCpuCount - 1));
    if (byId('ceMultiPv')) byId('ceMultiPv').value = String(editing ? (profile.multipv || 3) : 3);
    if (byId('ceBackend')) byId('ceBackend').value = editing ? (profile.backend || '') : '';
    if (byId('ceIsDefault')) byId('ceIsDefault').checked = editing ? Boolean(profile.is_default) : profilesCache.length === 0;
    if (byId('ceLoadNow')) byId('ceLoadNow').checked = true;
    if (byId('ceError')) byId('ceError').textContent = '';
    syncCreateDialogSlotFields();
    dlg.showModal();
  }

  async function pickNativeEngineFile(mode, inputId, autoFillName = false) {
    try {
      const res = await localApiFetch('/api/import/pick', {
        method: 'POST',
        body: JSON.stringify({ mode }),
      });
      const picked = res?.paths?.[0];
      if (!picked) return;
      const inp = byId(inputId);
      if (inp) inp.value = picked;
      if (autoFillName) {
        const nameInp = byId('ceName');
        const stem = picked.split(/[\\/]/).pop().replace(/\.exe$/i, '');
        if (nameInp && !nameInp.value.trim()) nameInp.value = stem;
        // Auto-detect Lc0 if filename looks like lc0
        if (/^lc0/i.test(stem) && byId('ceSlot')) {
          byId('ceSlot').value = 'lc0';
          syncCreateDialogSlotFields();
        }
      }
    } catch (err) {
      if (byId('ceError')) byId('ceError').textContent = err.message;
    }
  }

  byId('ceBrowseBinBtn')?.addEventListener('click', () => pickNativeEngineFile('engine_exe', 'ceBinary', true));
  byId('ceBrowseNnueBtn')?.addEventListener('click', () => pickNativeEngineFile('nnue_file', 'ceNnue', false));

  byId('createEngineForm')?.addEventListener('submit', async e => {
    e.preventDefault();
    const errEl = byId('ceError');
    if (errEl) errEl.textContent = '';
    const payload = {
      id: byId('ceProfileId')?.value.trim() || '',
      name: byId('ceName')?.value.trim() || '',
      slot: byId('ceSlot')?.value || 'stockfish',
      binary: byId('ceBinary')?.value.trim() || '',
      nnue_path: byId('ceNnue')?.value.trim() || '',
      hash_mb: Math.max(16, Number(byId('ceHash')?.value) || 128),
      threads: Math.max(1, Number(byId('ceThreads')?.value) || 4),
      multipv: Math.max(1, Math.min(10, Number(byId('ceMultiPv')?.value) || 3)),
      backend: byId('ceBackend')?.value.trim() || '',
      is_default: Boolean(byId('ceIsDefault')?.checked),
    };
    const loadNow = Boolean(byId('ceLoadNow')?.checked);

    try {
      const res = await localApiFetch('/api/engines/profiles', {
        method: 'POST',
        body: JSON.stringify(payload),
      });
      await fetchEngineProfiles();
      byId('createEngineDialog')?.close();
      if (loadNow && res?.profile?.id) {
        await loadProfile(res.profile.id, true);
      } else {
        toast(`Saved engine profile: ${res?.profile?.name || payload.name}`);
      }
    } catch (err) {
      if (errEl) errEl.textContent = err.message;
    }
  });

  // --- Cloud Button & Empty Cloud State ---

  const engCloudBtn = byId('engCloudBtn');
  if (engCloudBtn) {
    engCloudBtn.onclick = () => {
      closeEngineMenu();
      const cloudConnected = isCloudActiveAndConnected();
      if (cloudConnected) {
        // Already connected to Vast.ai — open Vast.ai management modal
        byId('connBtn')?.click();
        return;
      }
      // Toggle the empty Cloud view (with centered cloud button to load Vast.ai box)
      window._cloudViewOpen = !window._cloudViewOpen;
      syncEnginePaneView();
    };
  }

  byId('cloudConnectHeroBtn')?.addEventListener('click', () => {
    byId('connBtn')?.click();
  });

  byId('cloudBackToLocalBtn')?.addEventListener('click', () => {
    window._cloudViewOpen = false;
    if (typeof switchToLocalEngines === 'function') {
      switchToLocalEngines(true);
    } else {
      syncEnginePaneView();
    }
  });

  // Close popovers/dropdowns on outside click or Escape
  document.addEventListener('click', e => {
    const wrap = byId('engineMenuWrap');
    if (wrap && !wrap.contains(e.target)) closeEngineMenu();
    if (hashPopEl && !hashPopEl.contains(e.target) && e.target !== sfHashBtn) closeHashPopover();
  });
  document.addEventListener('keydown', e => {
    if (e.key === 'Escape') {
      closeEngineMenu();
      closeHashPopover();
    }
  });

  // Initialize labels & view state cleanly after app.js has initialized
  updateSfHashBtnLabel();
  syncEnginePaneView();
  // Lazy-fetch saved profiles shortly after paint so cold startup stays sub-second
  setTimeout(() => { fetchEngineProfiles(); }, 300);
})();
