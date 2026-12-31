// node --test scripts/test-startup-handoff.mjs
import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';
import { setImmediate } from 'node:timers/promises';

const script = readFileSync(new URL('../crates/chess-cloud-desktop/src/startup.js', import.meta.url), 'utf8');

for (const scenario of ['library', 'late', 'error', 'board', 'dialog', 'input']) {
  test('startup handoff for ' + scenario, async () => {
    const messages = [];
    const frames = [];
    const listeners = {};
    const window = { ipc: { postMessage: value => messages.push(value) } };
    window.top = window;
    let finish;
    let styles = 0;
    let fontsReady;
    const theme = scenario === 'error' ? 'light' : 'dark';
    const document = {
      // 'late': a cached reload was already parsed when the script ran, so no event follows.
      readyState: scenario === 'late' ? 'interactive' : 'loading',
      head: { appendChild() { styles++; } },
      createElement() { return { remove() { styles--; } }; },
      fonts: { ready: new Promise(resolve => { fontsReady = resolve; }) },
      body: { dataset: { theme } },
      addEventListener(event, fn) { listeners[event] = fn; },
      getElementById() { return null; },
      querySelector(selector) {
        return selector.startsWith('#databasesView') ? scenario !== 'board' : scenario === 'dialog';
      },
    };
    const run = () => runInNewContext(script, { window, document, Promise, AbortSignal, requestAnimationFrame: fn => frames.push(fn) });
    window.talonReady = Promise.resolve();
    window.talonInitialLibrary = new Promise((resolve, reject) => {
      finish = scenario === 'error' ? reject : resolve;
    });
    run();
    if (scenario !== 'late') listeners.DOMContentLoaded();
    assert.equal(window.__talonNativeStartup, true);
    assert.equal(styles, 1);
    await setImmediate();
    assert.equal(frames.length, 0);
    finish(true);
    await setImmediate();
    frames.shift()();
    await setImmediate();
    if (scenario !== 'error') assert.equal(frames.length, 0);
    fontsReady();
    await setImmediate();
    if (scenario === 'input') listeners.pointerdown();
    assert.deepEqual(messages, []);
    frames.shift()();
    await setImmediate();
    assert.equal(styles, 0);
    if (!['input', 'error'].includes(scenario)) {
      assert.deepEqual(messages, []);
      frames.shift()();
      await setImmediate();
    }
    const action = ['library', 'late'].includes(scenario) ? 'library-snapshot:' : 'library-ready:';
    assert.deepEqual(messages, [action + theme]);
    assert.equal(frames.length, 0);
    if (scenario === 'library') {
      assert.equal(window.__talonCanSavePreview(), true);
      listeners.keydown();
      assert.equal(window.__talonCanSavePreview(), false);
    }
  });
}
