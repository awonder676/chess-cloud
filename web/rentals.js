// What closing Talon does to rented cloud machines: the choice in the Cloud window, and the
// questions about machines that are still on. Does nothing until a rental exists or the Cloud
// window opens.
window.TalonRentals = (() => {
  let onClose = 'destroy';
  let told = false;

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

  const outcome = () => onClose === 'stop' ? 'stopped' : 'destroyed';

  // For the question before a launch.
  const launchNote = () => onClose === 'stop'
    ? 'Stops after 60 min or when you close Talon. Storage is still charged until you destroy it.'
    : 'Destroyed after 60 min or when you close Talon.';

  // After the time limit was switched off. `res` is missing when Talon did not rent the machine.
  function noLimitNote(res) {
    if (res?.managed) toast(`No time limit now. It is still ${outcome()} when you close Talon.`);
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
  function onConnect(found) {
    onClose = found.on_close;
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
    const on = [...found.on, ...found.left_on];
    if (on.length && !old.length) {
      const next = found.on.length ? ` ${plural(found.on, 'It is', 'They are')} ${outcome()} when you close Talon.` : '';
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

  return { showChoice, launchNote, noLimitNote, onConnect, markLeftOn };
})();
