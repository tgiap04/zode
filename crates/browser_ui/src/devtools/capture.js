// Records what the browser tab's devtools panels show: console output, errors,
// network requests, resource timings and page vitals. Sent to the tab in
// batches through the webview's IPC channel.
//
// Every hook records inside try/catch and always calls the page's original,
// returning what it returns and throwing what it throws: the page must not be
// able to tell a difference beyond timing.
(() => {
  if (window.__zodeDevtools) return;
  const ipc = window.ipc;
  if (!ipc || typeof ipc.postMessage !== 'function') return;
  // Taken now, so a page that replaces them later cannot unhook the capture.
  const postMessage = ipc.postMessage.bind(ipc);
  const stringify = JSON.stringify;
  const startTimer = window.setTimeout.bind(window);
  const stopTimer = window.clearTimeout.bind(window);
  const encoder = new TextEncoder();
  const now = () => performance.now();

  // The tab puts its own token for this page in place of the placeholder, and
  // reads only messages that carry it: a frame from another origin can post
  // to the same channel but cannot read this closure.
  const PREFIX = 'zode:devtools:__ZODE_DEVTOOLS_TOKEN__:';
  // Tells this document's batches from those of the one before it, which may
  // still send once the next one has started.
  const DOCUMENT = Math.floor(Math.random() * 2 ** 52);
  // Under the tab's 64 KB limit, with room for the envelope.
  const MAX_MESSAGE_BYTES = 60 * 1024;
  const FLUSH_MS = 250;
  const FLUSH_AT = 50;
  // At most one flush per FLUSH_MS, whatever the page does, of at most
  // MAX_QUEUE entries: past that the rest are dropped and counted. A flush
  // sends as many messages as those entries need.
  const MAX_QUEUE = 200;
  const MAX_TEXT = 2048;
  const MAX_DEPTH = 3;
  const MAX_ITEMS = 50;
  const MAX_NODES = 500;
  const MAX_URL = 2048;
  const MAX_HEADER_NAME = 128;
  const MAX_HEADER_VALUE = 256;
  const MAX_HEADERS = 32;
  const MAX_BODY_CHARS = 64 * 1024;
  const MAX_BODIES = 50;
  // A text answer still streaming after this long is recorded without its
  // body: an endless one would otherwise never be recorded as ended.
  const BODY_TIMEOUT_MS = 10 * 1000;

  const queue = [];
  let dropped = 0;
  let timer = null;
  let lastFlush = -Infinity;
  let nextId = 1;
  const bodies = new Map();

  function record(entry) {
    if (queue.length >= MAX_QUEUE) {
      dropped += 1;
      return;
    }
    queue.push(entry);
    if (queue.length >= FLUSH_AT && now() - lastFlush >= FLUSH_MS) {
      flush();
    } else if (timer === null) {
      timer = startTimer(flush, FLUSH_MS);
    }
  }

  function flush() {
    if (timer !== null) {
      stopTimer(timer);
      timer = null;
    }
    if (queue.length === 0 && dropped === 0) return;
    lastFlush = now();
    let entries = [];
    let size = 0;
    const send = () => {
      if (entries.length === 0 && dropped === 0) return;
      postMessage(PREFIX + stringify({ dropped, document: DOCUMENT, entries }));
      dropped = 0;
      entries = [];
      size = 0;
    };
    for (const entry of queue.splice(0)) {
      const bytes = encoder.encode(stringify(entry)).length + 1;
      if (bytes > MAX_MESSAGE_BYTES - 64) {
        dropped += 1;
        continue;
      }
      if (size + bytes > MAX_MESSAGE_BYTES - 64) send();
      entries.push(entry);
      size += bytes;
    }
    send();
  }

  function cut(text, max) {
    return text.length > max ? text.slice(0, max - 1) + '…' : text;
  }

  // A readable one-line form of any value, safe against cycles, deep nesting,
  // huge collections, throwing proxies and getters. Getters are shown, never
  // called: logging must not run page code the page did not ask to run.
  // `budget.nodes` bounds the work for one console call.
  function describe(value, depth, seen, budget) {
    try {
      if (value === null) return 'null';
      const type = typeof value;
      if (type === 'string') return depth === 0 ? value : stringify(cut(value, MAX_TEXT));
      if (type === 'function') return 'ƒ ' + (value.name || 'anonymous') + '()';
      if (type !== 'object') return String(value);
      const tag = Object.prototype.toString.call(value);
      // By tag rather than `instanceof`: an error from another frame has
      // another `Error`.
      if (tag === '[object Error]') return (value.name || 'Error') + ': ' + value.message;
      if (typeof Node !== 'undefined' && value instanceof Node) {
        return '<' + String(value.nodeName || 'node').toLowerCase() + '>';
      }
      if (ArrayBuffer.isView(value)) return tag.slice(8, -1) + '(' + value.length + ')';
      if (seen.has(value)) return '[Circular]';
      if (depth >= MAX_DEPTH || budget.nodes <= 0) return Array.isArray(value) ? '[…]' : '{…}';
      seen.add(value);
      const parts = [];
      let more = false;
      if (Array.isArray(value)) {
        const length = value.length;
        for (let index = 0; index < length; index++) {
          if (parts.length >= MAX_ITEMS || --budget.nodes < 0) {
            more = true;
            break;
          }
          parts.push(field(value, index, depth, seen, budget, false));
        }
        if (more) parts.push('…');
        return '[' + parts.join(', ') + ']';
      }
      for (const key in value) {
        if (!Object.prototype.hasOwnProperty.call(value, key)) continue;
        if (parts.length >= MAX_ITEMS || --budget.nodes < 0) {
          more = true;
          break;
        }
        parts.push(field(value, key, depth, seen, budget, true));
      }
      if (more) parts.push('…');
      return '{' + parts.join(', ') + '}';
    } catch (_) {
      return '[unreadable]';
    }
  }

  function field(owner, key, depth, seen, budget, named) {
    const descriptor = Object.getOwnPropertyDescriptor(owner, key);
    const shown =
      descriptor && !('value' in descriptor)
        ? '(...)'
        : describe(descriptor ? descriptor.value : undefined, depth + 1, seen, budget);
    return named ? key + ': ' + shown : shown;
  }

  // One value on its own, as the error handlers and the console prompt show it.
  function describeOne(value) {
    return cut(describe(value, 0, new WeakSet(), { nodes: MAX_NODES }), MAX_TEXT);
  }

  function format(args) {
    const parts = [];
    let length = 0;
    for (const arg of args) {
      const part = cut(describe(arg, 0, new WeakSet(), { nodes: MAX_NODES }), MAX_TEXT);
      parts.push(part);
      length += part.length + 1;
      if (length > MAX_TEXT) break;
    }
    return cut(parts.join(' '), MAX_TEXT);
  }

  function keepFace(wrapper, original) {
    try {
      Object.defineProperty(wrapper, 'name', { value: original.name });
      Object.defineProperty(wrapper, 'toString', {
        value: Function.prototype.toString.bind(original),
      });
    } catch (_) {}
    return wrapper;
  }

  function absolute(url) {
    let text;
    try {
      text = new URL(String(url), location.href).href;
    } catch (_) {
      text = String(url);
    }
    return cut(text, MAX_URL);
  }

  function methodName(method) {
    return cut(String(method), 16).toUpperCase();
  }

  // A header's size, or undefined when it is missing or not a size:
  // `Number(null)` would read a missing header as an empty body.
  function declaredSize(header) {
    if (header === null || header === undefined || String(header).trim() === '') return undefined;
    const size = Number(header);
    return Number.isFinite(size) && size >= 0 ? size : undefined;
  }

  function remember(id, body) {
    if (typeof body !== 'string' || body.length > MAX_BODY_CHARS) return false;
    bodies.set(id, body);
    if (bodies.size > MAX_BODIES) bodies.delete(bodies.keys().next().value);
    return true;
  }

  const TEXT_TYPE = /^(text\/|application\/(json|xml|javascript|x-www-form-urlencoded)|[^;]*\+(json|xml))/i;

  // ---- console and errors ----
  const LEVELS = { log: 'log', info: 'info', warn: 'warn', error: 'error', debug: 'debug', trace: 'log', table: 'log' };
  for (const method of Object.keys(LEVELS)) {
    const original = console[method];
    if (typeof original !== 'function') continue;
    console[method] = keepFace(function (...args) {
      try {
        if (queue.length >= MAX_QUEUE) {
          dropped += 1;
          return original.apply(this, args);
        }
        const entry = { kind: 'console', level: LEVELS[method], text: format(args), time: now() };
        if (method === 'trace') entry.stack = cut(String(new Error().stack || ''), 4096);
        record(entry);
      } catch (_) {}
      return original.apply(this, args);
    }, original);
  }

  window.addEventListener(
    'error',
    (event) => {
      try {
        if (event.target && event.target !== window) {
          const element = event.target;
          const where = element.src || element.href || '';
          record({
            kind: 'console',
            level: 'error',
            text: cut('Failed to load ' + String(element.nodeName || '').toLowerCase() + ' ' + where, MAX_TEXT),
            time: now(),
          });
          return;
        }
        const error = event.error;
        record({
          kind: 'console',
          level: 'error',
          text: cut('Uncaught ' + (error ? describeOne(error) : String(event.message)), MAX_TEXT),
          stack: error && error.stack ? cut(String(error.stack), 4096) : undefined,
          source: event.filename ? event.filename + ':' + event.lineno + ':' + event.colno : undefined,
          time: now(),
        });
      } catch (_) {}
    },
    true,
  );

  window.addEventListener('unhandledrejection', (event) => {
    try {
      const reason = event.reason;
      record({
        kind: 'console',
        level: 'error',
        text: cut('Uncaught (in promise) ' + describeOne(reason), MAX_TEXT),
        stack: reason && reason.stack ? cut(String(reason.stack), 4096) : undefined,
        time: now(),
      });
    } catch (_) {}
  });

  // ---- network ----
  function header(name, value) {
    return [cut(String(name), MAX_HEADER_NAME), cut(String(value), MAX_HEADER_VALUE)];
  }

  function readHeaders(headers) {
    const pairs = [];
    try {
      for (const [name, value] of headers) {
        if (pairs.length >= MAX_HEADERS) break;
        pairs.push(header(name, value));
      }
    } catch (_) {}
    return pairs;
  }

  const originalFetch = window.fetch;
  if (typeof originalFetch === 'function') {
    window.fetch = keepFace(function (input, init) {
      const id = nextId++;
      try {
        const isRequest = typeof Request !== 'undefined' && input instanceof Request;
        const method = methodName((init && init.method) || (isRequest && input.method) || 'GET');
        const url = absolute(isRequest ? input.url : input);
        const headers = init && init.headers ? readHeaders(new Headers(init.headers)) : isRequest ? readHeaders(input.headers) : [];
        record({ kind: 'request-start', id, method, url, type: 'fetch', headers, time: now() });
      } catch (_) {}
      const promise = originalFetch.apply(this, arguments);
      // A chain rather than a handler on the side: a rejection the page does
      // not handle must still reach it as unhandled.
      try {
        return promise.then(
          (response) => {
            try {
              finishFetch(id, response);
            } catch (_) {}
            return response;
          },
          (error) => {
            try {
              record({ kind: 'request-end', id, time: now(), error: cut(String((error && error.message) || error), MAX_TEXT) });
            } catch (_) {}
            throw error;
          },
        );
      } catch (_) {
        return promise;
      }
    }, originalFetch);
  }

  // A copy of the body as text, or undefined once it passes MAX_BODY_CHARS.
  // Read piece by piece and given up on there: most API answers state no size,
  // and one may be an endless stream. Giving up cancels only this copy.
  function readSmallText(response) {
    const copy = response.clone();
    const stream = copy.body;
    if (!stream || typeof stream.getReader !== 'function') {
      return inTime(
        copy.text().then((text) => (text.length <= MAX_BODY_CHARS ? text : undefined)),
        () => {},
      );
    }
    const reader = stream.getReader();
    const decoder = new TextDecoder();
    let text = '';
    const next = () =>
      reader.read().then(({ done, value }) => {
        if (done) {
          text += decoder.decode();
          return text.length <= MAX_BODY_CHARS ? text : undefined;
        }
        text += decoder.decode(value, { stream: true });
        if (text.length > MAX_BODY_CHARS) {
          reader.cancel().catch(() => {});
          return undefined;
        }
        return next();
      });
    return inTime(next(), () => reader.cancel().catch(() => {}));
  }

  // What `promise` gives, or undefined once BODY_TIMEOUT_MS has passed, when
  // `giveUp` stops the read.
  function inTime(promise, giveUp) {
    return new Promise((resolve, reject) => {
      const timer = startTimer(() => {
        try {
          giveUp();
        } catch (_) {}
        resolve(undefined);
      }, BODY_TIMEOUT_MS);
      promise.then(
        (value) => {
          stopTimer(timer);
          resolve(value);
        },
        (error) => {
          stopTimer(timer);
          reject(error);
        },
      );
    });
  }

  // The end is recorded once the body is read, so the panel never offers a
  // body the page did not keep; its time stays when the answer came.
  function finishFetch(id, response) {
    const headers = readHeaders(response.headers);
    const size = declaredSize(response.headers.get('content-length'));
    const contentType = response.headers.get('content-type') || '';
    const end = { kind: 'request-end', id, status: response.status, status_text: response.statusText || '', headers, size, time: now() };
    const finish = (keptBody) => record(Object.assign(end, { has_body: keptBody }));
    // An event stream never ends, and its end would never be recorded.
    const endless = /^text\/event-stream/i.test(contentType);
    if (!TEXT_TYPE.test(contentType) || endless || (size !== undefined && size > MAX_BODY_CHARS)) {
      finish(false);
      return;
    }
    readSmallText(response).then(
      (text) => {
        if (size === undefined && text !== undefined) end.size = encoder.encode(text).length;
        finish(text !== undefined && remember(id, text));
      },
      () => finish(false),
    );
  }

  const XHR = window.XMLHttpRequest;
  if (XHR && XHR.prototype) {
    const proto = XHR.prototype;
    const open = proto.open;
    const send = proto.send;
    const setRequestHeader = proto.setRequestHeader;
    const requests = new WeakMap();
    proto.open = keepFace(function (method, url) {
      try {
        requests.set(this, { method: methodName(method), url: absolute(url), headers: [] });
      } catch (_) {}
      return open.apply(this, arguments);
    }, open);
    proto.setRequestHeader = keepFace(function (name, value) {
      try {
        const request = requests.get(this);
        if (request && request.headers.length < MAX_HEADERS) request.headers.push(header(name, value));
      } catch (_) {}
      return setRequestHeader.apply(this, arguments);
    }, setRequestHeader);
    proto.send = keepFace(function () {
      try {
        const request = requests.get(this);
        if (request) {
          const id = nextId++;
          record({ kind: 'request-start', id, method: request.method, url: request.url, type: 'xhr', headers: request.headers, time: now() });
          this.addEventListener(
            'loadend',
            () => {
              try {
                finishXhr(id, this);
              } catch (_) {}
            },
            { once: true },
          );
        }
      } catch (_) {}
      return send.apply(this, arguments);
    }, send);
  }

  function finishXhr(id, xhr) {
    if (xhr.status === 0) {
      record({ kind: 'request-end', id, time: now(), error: 'Network error or request aborted' });
      return;
    }
    const headers = [];
    for (const line of String(xhr.getAllResponseHeaders() || '').trim().split(/[\r\n]+/)) {
      if (!line || headers.length >= MAX_HEADERS) continue;
      const colon = line.indexOf(':');
      if (colon > 0) headers.push([line.slice(0, colon).trim(), line.slice(colon + 1).trim()]);
    }
    let size = declaredSize(xhr.getResponseHeader('content-length'));
    let keepBody = false;
    const contentType = xhr.getResponseHeader('content-type') || '';
    if (TEXT_TYPE.test(contentType)) {
      let body;
      if (xhr.responseType === '' || xhr.responseType === 'text') body = xhr.responseText;
      else if (xhr.responseType === 'json') body = stringify(xhr.response);
      if (typeof body === 'string') {
        if (size === undefined) size = body.length;
        keepBody = remember(id, body);
      }
    }
    record({ kind: 'request-end', id, status: xhr.status, status_text: xhr.statusText || '', headers, size, time: now(), has_body: keepBody });
  }

  // A proxy keeps everything the page can see of its WebSocket: `new.target`
  // for subclasses, the TypeError of a call without `new`, the prototype and
  // the native source text.
  const OriginalWebSocket = window.WebSocket;
  if (typeof OriginalWebSocket === 'function' && typeof Proxy === 'function') {
    const frames = new WeakMap();
    const sendFrame = OriginalWebSocket.prototype.send;
    if (typeof sendFrame === 'function') {
      OriginalWebSocket.prototype.send = keepFace(function () {
        try {
          if (frames.has(this)) frames.set(this, frames.get(this) + 1);
        } catch (_) {}
        return sendFrame.apply(this, arguments);
      }, sendFrame);
    }
    window.WebSocket = new Proxy(OriginalWebSocket, {
      construct(target, args, newTarget) {
        const socket = Reflect.construct(target, args, newTarget);
        try {
          const id = nextId++;
          frames.set(socket, 0);
          record({ kind: 'request-start', id, method: 'GET', url: absolute(args[0]), type: 'websocket', time: now() });
          socket.addEventListener('message', () => {
            frames.set(socket, (frames.get(socket) || 0) + 1);
          });
          socket.addEventListener('close', (event) => {
            try {
              record({
                kind: 'request-end',
                id,
                status: 101,
                time: now(),
                frames: frames.get(socket) || 0,
                error: event.wasClean ? undefined : 'Closed with code ' + event.code,
              });
            } catch (_) {}
          });
        } catch (_) {}
        return socket;
      },
    });
  }

  // ---- resources and vitals ----
  const RESOURCE_TYPES = {
    img: 'image',
    image: 'image',
    script: 'script',
    link: 'stylesheet',
    css: 'stylesheet',
    navigation: 'document',
    iframe: 'document',
  };

  function observe(type, handle, options) {
    try {
      new PerformanceObserver((list) => {
        try {
          handle(list.getEntries());
        } catch (_) {}
      }).observe(Object.assign({ type, buffered: true }, options || {}));
    } catch (_) {}
  }

  if (typeof PerformanceObserver === 'function') {
    observe('resource', (entries) => {
      for (const entry of entries) {
        // A script's own requests are recorded by the hooks above.
        if (entry.initiatorType === 'fetch' || entry.initiatorType === 'xmlhttprequest') continue;
        record({
          kind: 'resource',
          url: cut(String(entry.name), MAX_TEXT),
          type: RESOURCE_TYPES[entry.initiatorType] || 'other',
          start: entry.startTime,
          duration: entry.duration,
          size: entry.transferSize || entry.encodedBodySize || undefined,
        });
      }
    });
    observe('largest-contentful-paint', (entries) => {
      const last = entries[entries.length - 1];
      if (last) record({ kind: 'vital', name: 'lcp', value: last.startTime });
    });
    let layoutShift = 0;
    observe('layout-shift', (entries) => {
      for (const entry of entries) if (!entry.hadRecentInput) layoutShift += entry.value;
      record({ kind: 'vital', name: 'cls', value: layoutShift });
    });
    let slowestInteraction = 0;
    observe(
      'event',
      (entries) => {
        for (const entry of entries) {
          if (entry.interactionId && entry.duration > slowestInteraction) slowestInteraction = entry.duration;
        }
        if (slowestInteraction > 0) record({ kind: 'vital', name: 'inp', value: slowestInteraction });
      },
      { durationThreshold: 40 },
    );
    observe('longtask', (entries) => {
      for (const entry of entries) record({ kind: 'long-task', duration: entry.duration });
    });
  }

  window.addEventListener('load', () => {
    startTimer(() => {
      try {
        const navigation = performance.getEntriesByType('navigation')[0];
        if (!navigation) return;
        record({
          kind: 'navigation',
          dns: navigation.domainLookupEnd - navigation.domainLookupStart,
          connect: navigation.connectEnd - navigation.connectStart,
          ttfb: navigation.responseStart,
          dom_content_loaded: navigation.domContentLoadedEventEnd,
          load: navigation.loadEventEnd,
        });
      } catch (_) {}
    }, 0);
  });

  window.addEventListener('pagehide', flush);

  Object.defineProperty(window, '__zodeDevtools', {
    value: Object.freeze({
      body: (id) => (bodies.has(id) ? bodies.get(id) : null),
      // A string quoted, as a console shows an evaluated one.
      describe: (value) => (typeof value === 'string' ? stringify(cut(value, MAX_TEXT)) : describeOne(value)),
    }),
  });
})();
