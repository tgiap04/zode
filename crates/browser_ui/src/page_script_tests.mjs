// Runs a page script in a real browser for its tests: what these scripts do is
// all about the DOM, and about presses only a browser can make. It is the one
// CHROME names, or one installed where browsers usually are; without any, the
// tests are skipped.
import { after, before } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const BROWSER = [
  process.env.CHROME,
  '/usr/bin/google-chrome',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
].find((path) => path && existsSync(path));

/// Talks to one headless browser over its DevTools pipe, for all the tests.
class Browser {
  constructor() {
    this.folder = mkdtempSync(join(tmpdir(), 'zode-page-script-'));
    this.process = spawn(
      BROWSER,
      ['--headless=new', '--remote-debugging-pipe', '--no-first-run', '--no-sandbox', '--window-size=1000,800', `--user-data-dir=${join(this.folder, 'data')}`],
      { stdio: ['ignore', 'ignore', 'ignore', 'pipe', 'pipe'] },
    );
    this.waiting = new Map();
    this.next = 1;
    let read = '';
    this.process.stdio[4].on('data', (chunk) => {
      const messages = (read + chunk).split('\0');
      read = messages.pop();
      for (const { id, result, error } of messages.map((message) => JSON.parse(message))) {
        this.waiting.get(id)?.(error ? { error } : { result });
        this.waiting.delete(id);
      }
    });
  }

  async send(method, params = {}, sessionId) {
    const id = this.next++;
    const answer = new Promise((resolve) => this.waiting.set(id, resolve));
    this.process.stdio[3].write(JSON.stringify({ id, method, params, sessionId }) + '\0');
    const { result, error } = await answer;
    assert.equal(error, undefined, method);
    return result;
  }

  async close() {
    const gone = new Promise((resolve) => this.process.once('exit', resolve));
    // While it waits to read from a pipe, Windows does not let it go.
    this.process.stdio[3].destroy();
    this.process.stdio[4].destroy();
    this.process.kill();
    await gone;
    rmSync(this.folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
}

let browser;
let pages = 0;

/// Opens a page holding `body`, runs `setup` in it, and gives what `check`
/// returns there. `check` can press the mouse with `press(x, y)` and a key with
/// `key(name)`, and finds what the page told Zode in `posted`.
export async function inPage(body, setup, check) {
  const file = join(browser.folder, `page-${pages++}.html`);
  writeFileSync(file, `<!doctype html><meta charset="utf-8"><style>body{margin:0}</style>${body}`);
  const { targetId } = await browser.send('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await browser.send('Target.attachToTarget', { targetId, flatten: true });
  const send = (method, params) => browser.send(method, params, sessionId);
  const run = async (expression) => {
    const { result, exceptionDetails } = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    assert.equal(exceptionDetails?.exception?.description ?? exceptionDetails, undefined);
    return result.value;
  };
  await send('Page.navigate', { url: pathToFileURL(file).href });
  await run(`new Promise((done) => document.readyState === 'complete' ? done() : addEventListener('load', done))`);
  await run(`
    var posted = [], wanted = null;
    window.ipc = { postMessage: (message) => posted.push(message) };
    var wait = (ms) => new Promise((done) => setTimeout(done, ms));
    var press = (x, y) => new Promise((done) => (wanted = { press: [x, y], done }));
    var key = (name) => new Promise((done) => (wanted = { key: name, done }));
    var next = async () => { while (!wanted && !finished) await wait(5); return wanted && { press: wanted.press, key: wanted.key }; };
    var answered = () => { const { done } = wanted; wanted = null; done(); };
    var finished = null;
    ${setup};
    (${check})().then((value) => (finished = { value }), (error) => (finished = { error: String(error?.stack || error) }));
    0`);
  // Only the browser itself can press things for real.
  for (let wanted; (wanted = await run('next()')); await run('answered()')) {
    if (wanted.press) {
      const [x, y] = wanted.press;
      const mouse = (type, more) => send('Input.dispatchMouseEvent', { type, x, y, ...more });
      await mouse('mouseMoved');
      await mouse('mousePressed', { button: 'left', clickCount: 1 });
      await mouse('mouseReleased', { button: 'left', clickCount: 1 });
    } else {
      // Only a key with a text of its own submits a form.
      const text = wanted.key === 'Enter' ? '\r' : undefined;
      await send('Input.dispatchKeyEvent', { type: 'keyDown', key: wanted.key, text });
      await send('Input.dispatchKeyEvent', { type: 'keyUp', key: wanted.key });
    }
  }
  const { value, error } = await run('finished');
  await browser.send('Target.closeTarget', { targetId });
  assert.equal(error, undefined);
  return value;
}

export const options = { skip: BROWSER ? false : 'no browser to run it in', timeout: 20_000 };
before(() => {
  if (BROWSER) browser = new Browser();
});
after(() => browser?.close());
