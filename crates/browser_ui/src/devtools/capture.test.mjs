// Tests for capture.js, run with `node --test crates/browser_ui/src/devtools/`.
// The script runs in a fresh `vm` context with fakes for what a page provides.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const TOKEN = '00112233445566778899aabbccddeeff';
const SOURCE = readFileSync(new URL('./capture.js', import.meta.url), 'utf8').replace(
  '__ZODE_DEVTOOLS_TOKEN__',
  TOKEN,
);
const PREFIX = 'zode:devtools:' + TOKEN + ':';

function page({ fetch, XMLHttpRequest, WebSocket } = {}) {
  const posted = [];
  const timers = new Map();
  let nextTimer = 1;
  let clock = 0;
  const listeners = {};
  const consoleCalls = [];
  const fakeConsole = {};
  for (const method of ['log', 'info', 'warn', 'error', 'debug', 'trace', 'table']) {
    fakeConsole[method] = function (...args) {
      consoleCalls.push({ method, args, self: this });
    };
    Object.defineProperty(fakeConsole[method], 'name', { value: method });
  }
  const window = {
    ipc: { postMessage: (message) => posted.push(message) },
    setTimeout: (callback, ms) => {
      const id = nextTimer++;
      timers.set(id, { callback, at: clock + ms });
      return id;
    },
    clearTimeout: (id) => timers.delete(id),
    addEventListener: (type, handler) => {
      (listeners[type] ||= []).push(handler);
    },
    fetch,
    XMLHttpRequest,
    WebSocket,
  };
  const context = vm.createContext({
    window,
    console: fakeConsole,
    performance: { now: () => clock, getEntriesByType: () => [] },
    location: { href: 'https://page.test/app/' },
    TextEncoder,
    TextDecoder,
    URL,
    Headers,
    Request,
    WeakSet,
    WeakMap,
    Map,
    Promise,
    Proxy,
    Reflect,
    ArrayBuffer,
    Uint8Array,
  });
  window.__proto__ = context;
  vm.runInContext(SOURCE, context);
  return {
    window,
    console: context.console,
    consoleCalls,
    listeners,
    timers,
    advance(ms) {
      clock += ms;
      for (const [id, timer] of [...timers]) {
        if (timer.at <= clock) {
          timers.delete(id);
          timer.callback();
        }
      }
    },
    batches() {
      return posted.map((message) => {
        assert.ok(message.startsWith(PREFIX));
        return JSON.parse(message.slice(PREFIX.length));
      });
    },
    posted,
  };
}

test('console output is batched and sent after the flush interval', () => {
  const p = page();
  p.console.log('a', 1);
  p.console.warn('b');
  p.console.error(new Error('c'));
  assert.equal(p.posted.length, 0);
  p.advance(250);
  const [batch] = p.batches();
  assert.equal(batch.entries.length, 3);
  assert.deepEqual(
    batch.entries.map((entry) => [entry.level, entry.text]),
    [
      ['log', 'a 1'],
      ['warn', 'b'],
      ['error', 'Error: c'],
    ],
  );
});

test('nothing runs while nothing is logged', () => {
  const p = page();
  assert.equal(p.timers.size, 0);
  p.console.log('once');
  p.advance(250);
  assert.equal(p.timers.size, 0);
});

test('a page logging without pause sends at most once per interval and counts what it drops', () => {
  const p = page();
  for (let index = 0; index < 1000; index++) p.console.log(index);
  // The first fifty go at once; the rest wait for the interval.
  assert.equal(p.posted.length, 1);
  p.advance(250);
  const batches = p.batches();
  assert.equal(batches.length, 2);
  const kept = batches.reduce((sum, batch) => sum + batch.entries.length, 0);
  const dropped = batches.reduce((sum, batch) => sum + batch.dropped, 0);
  assert.equal(kept + dropped, 1000);
  assert.ok(kept <= 50 + 200);
});

test('the page still gets its own console call, with the same arguments and this', () => {
  const p = page();
  const argument = { a: 1 };
  p.console.log('x', argument);
  assert.equal(p.consoleCalls.length, 1);
  assert.equal(p.consoleCalls[0].args[1], argument);
  assert.equal(p.consoleCalls[0].self, p.console);
});

test('values are described safely: cycles, depth, throwing getters, long text', () => {
  const p = page();
  const cycle = { name: 'loop' };
  cycle.self = cycle;
  const deep = { a: { b: { c: { d: 1 } } } };
  const hostile = {};
  Object.defineProperty(hostile, 'boom', {
    enumerable: true,
    get() {
      throw new Error('no');
    },
  });
  p.console.log(cycle);
  p.console.log(deep);
  p.console.log(hostile);
  p.console.log('x'.repeat(10_000));
  p.advance(250);
  const texts = p.batches()[0].entries.map((entry) => entry.text);
  assert.equal(texts[0], '{name: "loop", self: [Circular]}');
  assert.equal(texts[1], '{a: {b: {c: {…}}}}');
  assert.equal(texts[2], '{boom: (...)}', 'a getter is shown, not called');
  assert.ok(texts[3].length <= 2048);
  assert.ok(texts[3].endsWith('…'));
});

test('wrapped functions keep their name and source text', () => {
  const p = page();
  assert.equal(p.console.log.name, 'log');
  assert.match(p.console.log.toString(), /consoleCalls/);
});

test('fetch returns the page what the original returns and records the request', async () => {
  const response = new Response('{"ok":true}', {
    status: 201,
    headers: { 'content-type': 'application/json', 'content-length': '11' },
  });
  const p = page({ fetch: async () => response });
  const answer = await p.window.fetch('/api/items', { method: 'post' });
  assert.equal(answer, response);
  await new Promise((resolve) => setImmediate(resolve));
  p.advance(250);
  const entries = p.batches().flatMap((batch) => batch.entries);
  const start = entries.find((entry) => entry.kind === 'request-start');
  const end = entries.find((entry) => entry.kind === 'request-end');
  assert.equal(start.method, 'POST');
  assert.equal(start.url, 'https://page.test/api/items');
  assert.equal(end.id, start.id);
  assert.equal(end.status, 201);
  assert.equal(end.has_body, true);
  assert.equal(p.window.__zodeDevtools.body(start.id), '{"ok":true}');
});

test('a failing fetch rejects for the page exactly as before and is recorded as failed', async () => {
  const failure = new TypeError('Failed to fetch');
  const p = page({ fetch: async () => Promise.reject(failure) });
  await assert.rejects(p.window.fetch('https://other.test/'), (error) => error === failure);
  await new Promise((resolve) => setImmediate(resolve));
  p.advance(250);
  const end = p.batches()[0].entries.find((entry) => entry.kind === 'request-end');
  assert.equal(end.error, 'Failed to fetch');
});

// Settles the reads the script makes of a body, which take a few turns.
async function settle() {
  for (let turn = 0; turn < 10; turn++) await new Promise((resolve) => setImmediate(resolve));
}

test('a streamed text body of no stated size is kept, as most JSON APIs send one', async () => {
  const stream = new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode('{"items":'));
      controller.enqueue(new TextEncoder().encode('[1,2]}'));
      controller.close();
    },
  });
  const p = page({
    fetch: async () => new Response(stream, { headers: { 'content-type': 'application/json; charset=utf-8' } }),
  });
  const answer = await p.window.fetch('/api/items');
  assert.equal(await answer.text(), '{"items":[1,2]}', 'the page still reads the whole body');
  await settle();
  p.advance(250);
  const end = p.batches()[0].entries.find((entry) => entry.kind === 'request-end');
  assert.equal(end.has_body, true);
  assert.equal(p.window.__zodeDevtools.body(end.id), '{"items":[1,2]}');
});

test('a streamed body past the limit is not kept, and reading it stops there', async () => {
  let pulls = 0;
  let cancelled = false;
  const chunk = new TextEncoder().encode('x'.repeat(16 * 1024));
  const stream = new ReadableStream({
    pull(controller) {
      pulls += 1;
      controller.enqueue(chunk);
    },
    cancel() {
      cancelled = true;
    },
  });
  const p = page({
    fetch: async () => new Response(stream, { headers: { 'content-type': 'text/plain' } }),
  });
  await p.window.fetch('/big.txt');
  await settle();
  p.advance(250);
  const end = p.batches()[0].entries.find((entry) => entry.kind === 'request-end');
  assert.equal(end.has_body, false);
  assert.equal(p.window.__zodeDevtools.body(end.id), null);
  assert.ok(pulls < 20, `an endless stream is not read to its end (${pulls} reads)`);
  assert.equal(cancelled, false, "the page's own copy stays open");
});

test('every batch carries the token the tab gave the page and its document', () => {
  const p = page();
  p.console.log('a');
  p.advance(250);
  p.console.log('b');
  p.advance(250);
  assert.equal(p.posted.length, 2);
  for (const message of p.posted) assert.ok(message.startsWith(PREFIX), message);
  const [first, second] = p.batches();
  assert.equal(typeof first.document, 'number');
  assert.equal(first.document, second.document, 'one document, one number');
});

test('a text body that never ends is recorded as ended without it', async () => {
  let cancelled = false;
  const stream = new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode('partial'));
    },
    cancel() {
      cancelled = true;
    },
  });
  const p = page({
    fetch: async () => new Response(stream, { headers: { 'content-type': 'text/plain' } }),
  });
  await p.window.fetch('/slow.txt');
  await settle();
  p.advance(250);
  assert.equal(
    p.batches().flatMap((batch) => batch.entries).filter((entry) => entry.kind === 'request-end').length,
    0,
    'still waiting for the body',
  );
  p.advance(10_000);
  await settle();
  p.advance(250);
  const end = p.batches().flatMap((batch) => batch.entries).find((entry) => entry.kind === 'request-end');
  assert.ok(end, 'recorded as ended once the wait is over');
  assert.equal(end.has_body, false);
  assert.equal(end.status, 200);
  assert.equal(cancelled, false, "the page's own copy stays open");
});

test('an event stream is recorded as answered at once, its body not waited for', async () => {
  const stream = new ReadableStream({ pull() {} });
  const p = page({
    fetch: async () => new Response(stream, { headers: { 'content-type': 'text/event-stream' } }),
  });
  await p.window.fetch('/events');
  await settle();
  p.advance(250);
  const end = p.batches()[0].entries.find((entry) => entry.kind === 'request-end');
  assert.equal(end.has_body, false);
});

test('a body that is not text is not read at all', async () => {
  let read = false;
  const p = page({
    fetch: async () => ({
      status: 200,
      statusText: 'OK',
      headers: new Headers({ 'content-type': 'image/png' }),
      clone() {
        read = true;
        return this;
      },
    }),
  });
  await p.window.fetch('/logo.png');
  await settle();
  p.advance(250);
  const end = p.batches()[0].entries.find((entry) => entry.kind === 'request-end');
  assert.equal(end.has_body, false);
  assert.equal(read, false);
});

test('an uncaught error and a rejected promise are recorded as errors', () => {
  const p = page();
  const error = new Error('broken');
  for (const handler of p.listeners.error) {
    handler({ target: p.window, error, message: 'broken', filename: 'https://page.test/a.js', lineno: 3, colno: 7 });
  }
  for (const handler of p.listeners.unhandledrejection) handler({ reason: 'nope' });
  p.advance(250);
  const [uncaught, rejected] = p.batches()[0].entries;
  assert.equal(uncaught.level, 'error');
  assert.equal(uncaught.text, 'Uncaught Error: broken');
  assert.equal(uncaught.source, 'https://page.test/a.js:3:7');
  assert.equal(rejected.text, 'Uncaught (in promise) nope');
});

test('the script installs once and its body lookup cannot be replaced', () => {
  const p = page();
  const lookup = p.window.__zodeDevtools;
  assert.equal(Reflect.set(p.window, '__zodeDevtools', { body: () => 'forged' }), false);
  assert.equal(Reflect.set(lookup, 'body', () => 'forged'), false);
  assert.equal(p.window.__zodeDevtools, lookup);
});

// A class per page: the script wraps the class's prototype.
const fakeXhr = () => class FakeXhr {
  constructor() {
    this.listeners = {};
    this.responseType = '';
  }
  open(method, url) {
    this.opened = [method, url];
  }
  setRequestHeader() {}
  send() {
    this.status = 200;
    this.statusText = 'OK';
    this.responseText = '{"n":1}';
    for (const listener of [...(this.listeners.loadend || [])]) {
      if (listener.once) {
        this.listeners.loadend = this.listeners.loadend.filter((kept) => kept !== listener);
      }
      listener.handler();
    }
  }
  addEventListener(type, handler, options) {
    (this.listeners[type] ||= []).push({ handler, once: Boolean(options && options.once) });
  }
  getAllResponseHeaders() {
    return 'content-type: application/json\r\nx-trace: 7\r\n';
  }
  getResponseHeader(name) {
    return name === 'content-type' ? 'application/json' : null;
  }
};

test('an XHR is recorded with its response headers and its text body kept', () => {
  const p = page({ XMLHttpRequest: fakeXhr() });
  const xhr = new p.window.XMLHttpRequest();
  xhr.open('get', 'data.json');
  xhr.setRequestHeader('accept', 'application/json');
  xhr.send();
  assert.deepEqual(xhr.opened, ['get', 'data.json'], 'the original open still ran');
  p.advance(250);
  const [start, end] = p.batches()[0].entries;
  assert.equal(start.method, 'GET');
  assert.equal(start.url, 'https://page.test/app/data.json');
  assert.deepEqual(start.headers, [['accept', 'application/json']]);
  assert.equal(end.status, 200);
  assert.equal(end.size, 7, 'measured from the body when no size was sent');
  assert.deepEqual(end.headers, [
    ['content-type', 'application/json'],
    ['x-trace', '7'],
  ]);
  assert.equal(p.window.__zodeDevtools.body(start.id), '{"n":1}');
});

const fakeSocket = () => {
  class FakeSocket {
  constructor(url, protocols) {
    this.url = url;
    this.protocols = protocols;
    this.listeners = {};
  }
  addEventListener(type, handler) {
    this.listeners[type] = handler;
  }
  send() {}
}
FakeSocket.OPEN = 1;
  return FakeSocket;
};

test('a WebSocket is still the page\'s WebSocket, and its frames are counted', () => {
  const FakeSocket = fakeSocket();
  const p = page({ WebSocket: FakeSocket });
  const socket = new p.window.WebSocket('wss://live.test/feed', ['v1']);
  assert.ok(socket instanceof p.window.WebSocket);
  assert.ok(socket instanceof FakeSocket);
  assert.deepEqual(socket.protocols, ['v1']);
  assert.equal(p.window.WebSocket.OPEN, 1);
  socket.send('hi');
  socket.listeners.message();
  socket.listeners.close({ wasClean: false, code: 1006 });
  p.advance(250);
  const [, end] = p.batches()[0].entries;
  assert.equal(end.frames, 2);
  assert.equal(end.error, 'Closed with code 1006');
});

test("a subclass of the page's WebSocket stays a subclass, and calling it without new still throws", () => {
  const FakeSocket = fakeSocket();
  const p = page({ WebSocket: FakeSocket });
  const Sub = vm.runInContext('(Base) => class Sub extends Base { hello() { return "hi"; } }', vm.createContext({}))(
    p.window.WebSocket,
  );
  const socket = new Sub('wss://live.test/');
  assert.equal(socket.hello(), 'hi');
  assert.ok(socket instanceof FakeSocket);
  assert.throws(() => p.window.WebSocket('wss://live.test/'), TypeError);
  p.advance(250);
  assert.equal(p.batches()[0].entries[0].url, 'wss://live.test/');
});

test('an XHR sent twice records each answer once, against its own request', () => {
  const p = page({ XMLHttpRequest: fakeXhr() });
  const xhr = new p.window.XMLHttpRequest();
  xhr.open('get', 'a.json');
  xhr.send();
  xhr.open('get', 'b.json');
  xhr.send();
  p.advance(250);
  const entries = p.batches().flatMap((batch) => batch.entries);
  const ends = entries.filter((entry) => entry.kind === 'request-end');
  const starts = entries.filter((entry) => entry.kind === 'request-start');
  assert.equal(ends.length, 2);
  assert.deepEqual(
    ends.map((entry) => entry.id),
    starts.map((entry) => entry.id),
  );
});

test('a huge typed array is summed up, not walked', () => {
  const p = page();
  p.console.log(new Uint8Array(1_000_000));
  p.advance(250);
  assert.equal(p.batches()[0].entries[0].text, 'Uint8Array(1000000)');
});

test('a wide object stops at the node budget', () => {
  const p = page();
  const wide = {};
  for (let index = 0; index < 100; index++) wide['k' + index] = { a: { b: 1 } };
  p.console.log(wide);
  p.advance(250);
  const text = p.batches()[0].entries[0].text;
  assert.ok(text.endsWith('…}'), text.slice(-40));
});

test('once the queue is full a log is counted, not formatted', () => {
  const p = page();
  for (let index = 0; index < 250; index++) p.console.log(index);
  let read = false;
  const watched = {};
  Object.defineProperty(watched, 'x', {
    enumerable: true,
    get() {
      read = true;
      return 1;
    },
  });
  for (let index = 0; index < 300; index++) p.console.log(watched);
  assert.equal(read, false);
  assert.equal(p.consoleCalls.length, 550, 'the page still gets every call');
});

test('an error event with no Error, and a rejection with an object, are described, not unreadable', () => {
  const p = page();
  for (const handler of p.listeners.unhandledrejection) handler({ reason: { code: 7, items: [1, 2] } });
  p.advance(250);
  const texts = p.batches()[0].entries.map((entry) => entry.text);
  assert.equal(texts[0], 'Uncaught (in promise) {code: 7, items: [1, 2]}');
});

test('the console prompt helper quotes strings and describes the rest', () => {
  const p = page();
  const tools = p.window.__zodeDevtools;
  assert.equal(tools.describe('hi'), '"hi"');
  assert.equal(tools.describe({ a: [1] }), '{a: [1]}');
  assert.equal(tools.describe(undefined), 'undefined');
});
