// The fields of the Edit Game Info window. Anything left as it was is returned exactly as it was.
window.TalonGameInfo = (() => {
  const TEXT = {
    event: 'egiEvent', site: 'egiSite', round: 'egiRound', eco: 'egiEco',
    whiteElo: 'egiWhiteElo', blackElo: 'egiBlackElo', annotator: 'egiAnnotator',
  };
  const NAMES = { white: ['egiWhiteLast', 'egiWhiteFirst'], black: ['egiBlackLast', 'egiBlackFirst'] };
  const DATE = ['egiYear', 'egiMonth', 'egiDay'];
  let original = {};
  let shown = {};

  const known = v => /^[?.\s]*$/.test(v ?? '') ? '' : String(v);

  function current() {
    const values = {};
    for (const [key, id] of Object.entries(TEXT)) values[key] = $(id).value.trim();
    for (const [key, ids] of Object.entries(NAMES)) values[key] = ids.map(id => $(id).value.trim()).filter(Boolean).join(', ');
    const [y, m, d] = DATE.map(id => $(id).value.trim());
    values.date = y || m || d ? `${y ? y.padStart(4, '0') : '????'}.${m ? m.padStart(2, '0') : '??'}.${d ? d.padStart(2, '0') : '??'}` : '';
    values.result = document.querySelector('input[name="egiResult"]:checked')?.value || '';
    return values;
  }

  function fill(info) {
    original = info;
    for (const [key, id] of Object.entries(TEXT)) $(id).value = known(info[key]);
    for (const [key, [last, first]] of Object.entries(NAMES)) {
      const name = known(info[key]);
      const comma = name.indexOf(',');
      $(last).value = (comma < 0 ? name : name.slice(0, comma)).trim();
      $(first).value = comma < 0 ? '' : name.slice(comma + 1).trim();
    }
    const date = String(info.date || '').split(/[.\/-]/);
    DATE.forEach((id, i) => { $(id).value = /^\d+$/.test(date[i] || '') ? Number(date[i]) || '' : ''; });
    for (const radio of document.querySelectorAll('input[name="egiResult"]')) radio.checked = radio.value === (info.result || '*');
    shown = current();
  }

  function read() {
    const values = current();
    for (const key of Object.keys(values)) if (values[key] === shown[key]) values[key] = String(original[key] ?? '');
    const missing = { white: '?', black: '?', event: '?', site: '?', round: '?', date: '????.??.??', result: '*' };
    for (const key of Object.keys(missing)) values[key] ||= missing[key];
    return values;
  }

  $('egiToday').onclick = () => {
    const now = new Date();
    [now.getFullYear(), now.getMonth() + 1, now.getDate()].forEach((v, i) => { $(DATE[i]).value = v; });
  };
  return { fill, read };
})();
