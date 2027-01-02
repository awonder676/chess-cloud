// What closing Talon does to rented cloud machines: the choice in the Cloud window, and the
// questions about machines that are still on. Does nothing until a rental exists or the Cloud
// window opens.
window.TalonRentals = (() => {
  let onClose = 'destroy';
  let silence = 3; // Minutes a box waits for a Talon that is gone.
  let told = false;
  let restartChecked = false;
  const endedTold = new Set();
  const guardTold = new Set();

  const names = ids => ids.map(id => `#${id}`).join(', ');
  const plural = (ids, one, many) => ids.length === 1 ? one : many;
  const post = (path, body) => localApiFetch(path, { method: 'POST', body: JSON.stringify(body) });

  function showChoice(action) {
    if (action) onClose = action;
    $('vastOnClose').value = onClose;
    $('vastOnCloseNote').textContent = onClose === 'stop'
      ? 'Its files are kept, but Vast.ai still charges for storage until you destroy it. Start or destroy it later in My Instances. Starting can fail if someone else has rented its GPU.'
      : 'Its files are deleted and all charges end.';
  }

  $('vastOnClose').onchange = async () => {
    const wanted = $('vastOnClose').value;
    try {
      await post('/api/vast/on-close', { action: wanted });
      showChoice(wanted);
    } catch (err) {
      showChoice();
      toast(`Could not save the choice: ${err.message}`);
    }
  };

  function setSilence(minutes) {
    if (minutes) silence = minutes;
  }

  const outcome = () => onClose === 'stop' ? 'stopped' : 'destroyed';

  // For the question before a launch.
  const launchNote = () => onClose === 'stop'
    ? `Stops after 60 min, when you close Talon, or ${silence} min after your PC drops out. Storage is still charged until you destroy it.`
    : `Destroyed after 60 min, when you close Talon, or ${silence} min after your PC drops out.`;

  // After the time limit was switched off. `res` is missing when Talon did not rent the machine.
  function noLimitNote(res) {
    if (res?.managed) toast(`No time limit now. It is still ${outcome()} when you close Talon or if your PC is off or asleep for ${silence} min.`);
  }

  // `res` answers a disconnect. Without a connection the box ends itself.
  const disconnectNote = res =>
    res?.ends_after_minutes ? `. The box ends itself in about ${res.ends_after_minutes} min unless you connect again` : '';

  // Rentals that no longer exist, for example because the box ended itself after a power cut.
  function ended(ids = [], message) {
    for (const id of ids) {
      if (endedTold.has(id)) continue;
      endedTold.add(id);
      toast(message ? `Cloud: ${message}` : `Cloud rental #${id} has ended, so it costs nothing more.`);
      if (activeVastInstanceMeta?.id === id || (isCloudMode() && !connected)) {
        clearActiveVastIfMatching(id);
        setVastBanner('');
      }
    }
  }

  // The page opened for the cloud, but nothing is connected since Talon started.
  async function afterRestart() {
    if (restartChecked) return;
    restartChecked = true;
    const data = await localApiFetch('/api/vast/instances').catch(() => null);
    ended(data?.ended);
    if (data?.rentals) onConnect(data.rentals, data);
  }

  // Warns once about a box of ours that stays on after a power cut. It needs a moment to answer.
  function checkGuard() {
    setTimeout(async () => {
      const t = await localApiFetch('/api/vast/tunnel/status').catch(() => null);
      if (!t?.rented || t.guarded !== false || guardTold.has(t.instance_id)) return;
      guardTold.add(t.instance_id);
      const text = `Cloud box #${t.instance_id} cannot end itself if your PC loses power. If that happens, destroy it on the Vast.ai website.`;
      toast(text);
      setVastBanner(text, true);
    }, 8000);
  }

  function ask(title, text, buttons) {
    const box = document.createElement('dialog');
    box.className = 'dialog-compact';
    box.innerHTML = '<h2></h2><p class="note"></p><div class="rental-buttons"></div>';
    box.querySelector('h2').textContent = title;
    box.querySelector('p').textContent = text;
    for (const [label, action, main] of buttons) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = main ? 'primary-sm' : 'outline-btn';
      btn.textContent = label;
      btn.onclick = async () => {
        try {
          await action();
          box.close();
        } catch (err) {
          toast(`That did not work: ${err.message}`);
        }
      };
      box.querySelector('.rental-buttons').append(btn);
    }
    box.onclose = () => box.remove();
    document.body.append(box);
    box.showModal();
  }

  async function openInstances() {
    await loadVastConfig();
    setConnTab('instances');
    if (!$('connDialog').open) $('connDialog').showModal();
  }

  const leaveOn = (ids, value) =>
    Promise.all(ids.map(id => post(`/api/vast/instances/${id}/leave-on`, { leave_on: value })));

  // Sent when the page connects and a rental from an earlier session is on record.
  async function onConnect(found, listed) {
    onClose = found.on_close;
    setSilence(found.silence_minutes);
    if (told) return;
    told = true;
    const old = found.undecided;
    if (old.length) {
      ask('Cloud rental still on',
        `${plural(old, 'Rental', 'Rentals')} ${names(old)} ${plural(old, 'was', 'were')} left on by an earlier version of Talon and may be costing money. From now on, closing Talon ends the machines it rented. What should happen to ${plural(old, 'this one', 'these')}?`,
        [
          [onClose === 'stop' ? 'Stop when I close Talon' : 'Destroy when I close Talon', () => leaveOn(old, false), true],
          ['Leave on', () => leaveOn(old, true)],
        ]);
    }
    let on = [...found.on, ...found.left_on];
    if (on.length) {
      // It may have ended itself while Talon was away.
      const data = listed || await localApiFetch('/api/vast/instances').catch(() => null);
      ended(data?.ended);
      on = on.filter(id => !data?.ended?.includes(id));
    }
    if (on.length && !old.length) {
      const ending = on.filter(id => found.on.includes(id));
      const next = ending.length ? ` ${plural(ending, 'It is', 'They are')} ${outcome()} when you close Talon.` : '';
      toast(`Cloud ${plural(on, 'rental', 'rentals')} ${names(on)} still on.${found.left_on.length ? '' : next}`);
    }
    // Talon is trying again right now. Speak up only if that fails too.
    if (found.pending.length) setTimeout(checkPending, 35000);
  }

  async function checkPending() {
    const data = await localApiFetch('/api/vast/config').catch(() => null);
    const ids = (data?.pending_cleanup || []).map(x => x.id);
    if (!ids.length) return;
    ask('Cloud rental not ended',
      `Talon could not end cloud ${plural(ids, 'rental', 'rentals')} ${names(ids)}, so ${plural(ids, 'it', 'they')} may still be costing money. Talon keeps trying while it is open. You can also end ${plural(ids, 'it', 'them')} on the Vast.ai website.`,
      [['Open My Instances', openInstances, true], ['OK', () => {}]]);
  }

  // Marks a machine that stays on after Talon closes, in My Instances.
  function markLeftOn(row, id) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'st-pill';
    btn.textContent = 'stays on';
    btn.title = `Stays on when Talon closes. Click to have it ${outcome()} instead.`;
    btn.onclick = async () => {
      try {
        await leaveOn([id], false);
        btn.remove();
        toast(`#${id} is now ${outcome()} when you close Talon.`);
      } catch (err) {
        toast(`That did not work: ${err.message}`);
      }
    };
    row.children[1].append(' ', btn);
  }

  return { showChoice, setSilence, launchNote, noLimitNote, disconnectNote, onConnect, afterRestart, ended, checkGuard, markLeftOn };
})();
