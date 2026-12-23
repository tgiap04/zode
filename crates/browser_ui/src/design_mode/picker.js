// Design Mode's half in the page: outlines the element under the mouse, and on a
// click tells Zode about it instead of letting the page have the click. It runs
// among the page's own scripts, so Zode reads what it says as the page's word.
//
// Called with "start", "stop" or "marks"; the last is given the number each
// picked element is shown with and ends the pause a pick makes for its picture.
// `probe` is for this script's tests alone, to reach what a page must not.
((command, token, marks, probe) => {
  'use strict';
  const KEY = Symbol.for('zode.design-mode');
  const TEXT = 200;
  const HTML = 4096;
  const DEPTH = 40;
  // A picture that never comes must not leave the page unpickable.
  const PICTURE_WITHIN = 6000;
  const SAFE_ATTRIBUTES = new Set([
    'id', 'class', 'name', 'type', 'role', 'href', 'src', 'alt', 'title', 'placeholder', 'for',
    'action', 'method', 'data-testid', 'data-test', 'data-cy',
  ]);
  const ADDRESSES = new Set(['href', 'src', 'action']);
  const SECRETS =
    /access_?token|auth_?token|api_?key|client_?secret|oauth_?state|x-amz-|session_?id|csrf|secret|passw/i;
  const VOID = new Set(['area', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'source', 'track', 'wbr']);
  // What is in these is code, or what the user typed.
  const CLOSED = new Set(['script', 'style', 'textarea', 'noscript', 'template', 'svg']);
  // A letter or a chat line being written is in an element the page made editable.
  const closed = (element) => CLOSED.has(tagOf(element)) || element.isContentEditable === true;
  const STYLES = {
    display: 'inline', position: 'static', width: 'auto', height: 'auto', margin: '0px', padding: '0px',
    gap: 'normal', color: '', 'background-color': 'rgba(0, 0, 0, 0)', border: '', 'border-radius': '0px',
    'box-shadow': 'none', 'font-family': '', 'font-size': '', 'font-weight': '400',
    'line-height': 'normal', 'text-align': 'start', opacity: '1', 'z-index': 'auto',
  };

  const old = window[KEY];
  // The token stays in here: the page can read all that hangs on its window.
  if (command === 'marks') return old ? old.mark(marks) : undefined;
  if (old) old.stop();
  if (command !== 'start') return;

  const tagOf = (element) => element.localName || String(element.tagName).toLowerCase();
  const clip = (text, length) => (text.length > length ? text.slice(0, length) + '…' : text);
  const parentOf = (element) => {
    if (element.parentElement) return element.parentElement;
    const root = element.getRootNode();
    return root instanceof ShadowRoot ? root.host : null;
  };

  // An address without what may sign somebody in: its query, fragment and user.
  const address = (value) => {
    const scheme = /^\s*(data|blob|javascript):/i.exec(value);
    if (scheme) return scheme[1].toLowerCase() + ':…';
    return value.replace(/[?#].*$/s, '').replace(/\/\/[^/]*@/, '//');
  };

  const attributes = (element) => {
    const kept = [];
    for (const { name, value } of element.attributes) {
      if (!SAFE_ATTRIBUTES.has(name) && !name.startsWith('aria-')) continue;
      const shown = ADDRESSES.has(name) ? address(value) : value;
      kept.push([name, SECRETS.test(shown) ? '[left out]' : clip(shown, 300)]);
    }
    return kept;
  };

  const textOf = (element, length) => {
    if (closed(element)) return '';
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT, (node) =>
      node.nodeType === 1 && closed(node) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT,
    );
    let text = '';
    for (let seen = 0; text.length <= length && seen < 400 && walker.nextNode(); seen++) {
      const node = walker.currentNode;
      if (node.nodeType !== 3) continue;
      text = (text + ' ' + node.nodeValue.slice(0, length * 2)).replace(/\s+/g, ' ').trimStart();
    }
    return clip(text.trim(), length);
  };

  // Written out here rather than read from `outerHTML`, which would carry every
  // attribute there is and, for a big element, megabytes.
  const htmlOf = (element) => {
    const escaped = (text) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/"/g, '&quot;');
    let html = '';
    let full = false;
    const write = (text) => {
      if (full) return;
      if (html.length + text.length > HTML) {
        full = true;
        html += '…';
      } else {
        html += text;
      }
    };
    const walk = (node, depth) => {
      if (full) return;
      if (node.nodeType === 3) {
        const text = node.nodeValue.replace(/\s+/g, ' ');
        if (text.trim()) write(escaped(clip(text, TEXT)));
        return;
      }
      if (node.nodeType !== 1) return;
      const tag = tagOf(node);
      write('<' + tag + attributes(node).map(([name, value]) => ` ${name}="${escaped(value)}"`).join('') + '>');
      if (full || VOID.has(tag)) return;
      if (depth >= DEPTH || (closed(node) && node.firstChild)) {
        write('…');
      } else {
        for (const child of node.childNodes) walk(child, depth + 1);
      }
      write(`</${tag}>`);
    };
    walk(element, 0);
    return html;
  };

  // Names a build makes up change with the next build.
  const madeUp = (name) =>
    name.length > 60 ||
    SECRETS.test(name) ||
    /^(css|sc|jsx|svelte)-[a-z0-9]+$/i.test(name) ||
    /[:[\]/]/.test(name) ||
    (/\d/.test(name) && /[A-Z]/.test(name) && /^[\w-]{10,}$/.test(name));

  const selectorOf = (element) => {
    const root = element.getRootNode();
    const only = (selector) => {
      try {
        return root.querySelectorAll(selector).length === 1;
      } catch (_) {
        return false;
      }
    };
    const own = (current) => {
      const tag = tagOf(current);
      if (current.id && !madeUp(current.id)) return '#' + CSS.escape(current.id);
      for (const name of ['data-testid', 'data-test', 'data-cy']) {
        const value = current.getAttribute(name);
        if (value && !madeUp(value)) return `[${name}="${CSS.escape(value)}"]`;
      }
      const classes = [...current.classList].filter((name) => !madeUp(name)).slice(0, 2);
      const part = CSS.escape(tag) + classes.map((name) => '.' + CSS.escape(name)).join('');
      const alike = current.parentNode
        ? [...current.parentNode.children].filter((other) => tagOf(other) === tag)
        : [];
      return alike.length > 1 ? `${part}:nth-of-type(${alike.indexOf(current) + 1})` : part;
    };
    let selector = '';
    for (let current = element, parts = 0; current && parts < 12; current = current.parentElement, parts++) {
      selector = own(current) + (selector && ' > ' + selector);
      if (only(selector)) break;
    }
    return root instanceof ShadowRoot ? `${selectorOf(root.host)} >>> ${selector}` : selector;
  };

  const file = (path) =>
    String(path)
      .replace(/[?#].*$/, '')
      .replace(/^(webpack-internal|webpack|turbopack|rsc):\/\/+/, '')
      .replace(/^\[project\]\//, '')
      .replace(/^https?:\/\/[^/]+\//, '')
      .replace(/^(\([^)]*\)\/)?\.\//, '');

  // Which component drew the element and where its source is, as far as a
  // development build of React, Vue, Svelte or Astro leaves it on the page.
  const originOf = (element) => {
    const components = [];
    let source = '';
    const add = (name) => {
      if (typeof name === 'string' && name.length > 1 && !components.includes(name) && components.length < 6) {
        components.push(clip(name, 80));
      }
    };
    const found = (path, line) => {
      if (!source && path) source = clip(file(path) + (line ? ':' + line : ''), 400);
    };
    for (let current = element, up = 0; current && up < 20; current = parentOf(current), up++) {
      const svelte = current.__svelte_meta && current.__svelte_meta.loc;
      if (svelte) found(svelte.file, svelte.line);
      found(current.getAttribute('data-astro-source-file'), current.getAttribute('data-astro-source-loc'));

      const key = Object.keys(current).find((name) => /^__react(Fiber|InternalInstance)\$/.test(name));
      let fiber = key && current[key];
      for (let steps = 0; fiber && steps < 60; fiber = fiber.return, steps++) {
        const type = fiber.type && typeof fiber.type === 'object' ? fiber.type.render || fiber.type.type : fiber.type;
        if (typeof type === 'function') add(type.displayName || type.name);
        if (fiber._debugSource) found(fiber._debugSource.fileName, fiber._debugSource.lineNumber);
        if (!source && fiber._debugStack) {
          // Its lines are those of the file as served, not as written.
          const frame = String(fiber._debugStack.stack)
            .split('\n')
            .slice(1)
            .filter((line) => !/node_modules|\.vite\/deps|react-stack-|jsx-?(dev-)?runtime|react-dom/i.test(line))
            .map((line) => /\(?((?:[a-z-]+:\/\/|\/)[^\s()]+?):\d+:\d+\)?$/i.exec(line))
            .find(Boolean);
          if (frame) found(frame[1]);
        }
      }

      let vue = current.__vueParentComponent;
      for (let steps = 0; vue && steps < 60; vue = vue.parent, steps++) {
        add(vue.type && (vue.type.name || vue.type.__name));
        found(vue.type && vue.type.__file);
      }
      let vue2 = current.__vue__;
      for (let steps = 0; vue2 && steps < 60; vue2 = vue2.$parent, steps++) {
        add(vue2.$options && (vue2.$options.name || vue2.$options._componentTag));
        found(vue2.$options && vue2.$options.__file);
      }
      if (components.length || source) break;
    }
    return { components: components.reverse(), source };
  };

  const describe = (element, id) => {
    const box = element.getBoundingClientRect();
    const styles = getComputedStyle(element);
    const around = 8;
    const left = Math.max(0, box.left - around);
    const top = Math.max(0, box.top - around);
    let origin = { components: [], source: '' };
    try {
      origin = originOf(element);
    } catch (_) {
      // Whatever a framework keeps on its elements is its own business.
    }
    const name = ['aria-label', 'alt', 'title', 'placeholder']
      .map((name) => element.getAttribute(name))
      .find((value) => value && !SECRETS.test(value));
    return {
      id,
      tag: tagOf(element),
      name: clip(name || textOf(element, 80), 80),
      text: textOf(element, TEXT),
      selector: selectorOf(element),
      html: htmlOf(element),
      ...origin,
      styles: Object.entries(STYLES)
        .map(([name, usual]) => [name, clip(styles.getPropertyValue(name), 160), usual])
        .filter(([name, value, usual]) => value && value !== usual && !(name === 'border' && /^0px/.test(value)))
        .map(([name, value]) => [name, value]),
      place: { x: box.left, y: box.top, width: box.width, height: box.height },
      window: { width: innerWidth, height: innerHeight },
      picture: {
        x: left,
        y: top,
        width: Math.min(innerWidth, box.right + around) - left,
        height: Math.min(innerHeight, box.bottom + around) - top,
      },
    };
  };

  // Half of an emoji, left by a cut or by the page, is not text to who reads this.
  const whole = (_, value) => (typeof value === 'string' ? value.replace(/\p{Surrogate}/gu, '') : value);
  const post = (message) =>
    window.ipc && window.ipc.postMessage(`zode:design:${token}:${JSON.stringify(message, whole)}`);

  // Takes the mouse, so that nothing on the page does.
  const host = document.createElement('div');
  host.style.cssText =
    'all:initial;position:fixed;inset:0;width:100vw;height:100vh;z-index:2147483647;cursor:crosshair;pointer-events:auto;';
  const shadow = host.attachShadow({ mode: 'closed' });
  // In the top layer, over open dialogs too.
  const layer = document.createElement('div');
  layer.popover = 'manual';
  layer.style.cssText =
    'position:fixed;inset:0;width:100vw;height:100vh;max-width:none;max-height:none;margin:0;padding:0;border:0;background:none;overflow:hidden;pointer-events:none;';
  const outline = document.createElement('div');
  outline.style.cssText =
    'position:absolute;display:none;box-sizing:border-box;border:2px solid #3b82f6;border-radius:3px;background:rgba(59,130,246,.12);box-shadow:0 0 0 1px rgba(255,255,255,.7);';
  const label = document.createElement('div');
  label.style.cssText =
    'position:absolute;display:none;padding:2px 6px;border-radius:4px;background:#1e293b;color:#f8fafc;font:11px/1.5 system-ui,sans-serif;white-space:nowrap;max-width:320px;overflow:hidden;text-overflow:ellipsis;';
  layer.append(outline, label);
  shadow.append(layer);

  // Outlives the mode: the notes do too, and turning it on again shows them.
  const picked = old ? old.picked : new Map();
  let badges = [];
  let current = null;
  let below = [];
  let mouse = null;
  let frame = 0;
  let paused = 0;

  const show = (element) => {
    current = element;
    const box = element && element.getBoundingClientRect();
    const shown = box && !paused ? 'block' : 'none';
    outline.style.display = label.style.display = shown;
    if (!box) return;
    Object.assign(outline.style, {
      left: box.left + 'px', top: box.top + 'px', width: box.width + 'px', height: box.height + 'px',
    });
    const classes = [...element.classList].filter((name) => !madeUp(name)).slice(0, 2);
    label.textContent = `${[tagOf(element), ...classes].join('.')}  ${Math.round(box.width)} × ${Math.round(box.height)}`;
    label.style.left = Math.max(4, Math.min(box.left, innerWidth - label.offsetWidth - 4)) + 'px';
    label.style.top = (box.top >= 24 ? box.top - 22 : Math.min(box.bottom + 4, innerHeight - 24)) + 'px';
  };

  const elementAt = (x, y) => {
    host.style.pointerEvents = 'none';
    try {
      let element = document.elementFromPoint(x, y);
      while (element && element.shadowRoot) {
        const inner = element.shadowRoot.elementFromPoint(x, y);
        if (!inner || inner === element) break;
        element = inner;
      }
      return element === document.documentElement ? document.body : element;
    } finally {
      host.style.pointerEvents = 'auto';
    }
  };

  const place = () => {
    for (const { element, badge } of badges) {
      const box = element.getBoundingClientRect();
      const shown = !paused && element.isConnected && (box.width > 0 || box.height > 0);
      badge.style.display = shown ? 'block' : 'none';
      badge.style.left = Math.max(0, box.left - 8) + 'px';
      badge.style.top = Math.max(0, box.top - 8) + 'px';
    }
  };

  const mark = (marks) => {
    clearTimeout(paused);
    paused = 0;
    for (const { badge } of badges) badge.remove();
    badges = [];
    for (const [id, number] of marks || []) {
      const element = picked.get(id) && picked.get(id).deref();
      if (!element) continue;
      const badge = document.createElement('div');
      badge.style.cssText =
        'position:absolute;min-width:18px;height:18px;box-sizing:border-box;padding:0 4px;border-radius:9px;background:#3b82f6;color:#fff;font:600 11px/18px system-ui,sans-serif;text-align:center;box-shadow:0 1px 3px rgba(0,0,0,.4);';
      badge.textContent = String(number);
      layer.append(badge);
      badges.push({ element, badge });
    }
    place();
    show(current && current.isConnected ? current : null);
  };

  const pick = (element) => {
    if (!element || paused) return;
    const id = crypto.getRandomValues(new Uint32Array(1))[0];
    picked.set(id, new WeakRef(element));
    // The outline and numbers are not part of the page's picture.
    paused = setTimeout(() => mark(badges.map(({ element, badge }) => [idOf(element), badge.textContent])), PICTURE_WITHIN);
    show(element);
    place();
    const said = describe(element, id);
    requestAnimationFrame(() => requestAnimationFrame(() => post({ pick: said })));
  };
  const idOf = (element) => [...picked].find(([, known]) => known.deref() === element)?.[0];

  const onMove = (event) => {
    // Choosing with the arrow keys nudges no mouse, but scrolling under it does.
    if (mouse && mouse.x === event.clientX && mouse.y === event.clientY) return;
    mouse = { x: event.clientX, y: event.clientY };
    below = [];
    frame ||= requestAnimationFrame(() => {
      frame = 0;
      show(elementAt(mouse.x, mouse.y));
    });
  };
  const onPress = (event) => {
    // The page's own scripts may click as they please.
    if (!event.isTrusted) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (event.type === 'click' && event.detail > 0) {
      pick(below.length ? current : elementAt(event.clientX, event.clientY));
    }
  };
  const onKey = (event) => {
    if (!event.isTrusted) return;
    if (event.key === 'Escape') {
      post({ leave: true });
    } else if (event.key === 'ArrowUp' && current && parentOf(current) && current !== document.body) {
      below.push(current);
      show(parentOf(current));
    } else if (event.key === 'ArrowDown' && below.length) {
      show(below.pop());
    } else if (event.key === 'Enter' && current) {
      pick(current);
    } else {
      return;
    }
    event.preventDefault();
    event.stopImmediatePropagation();
  };
  const onScroll = () => {
    place();
    if (current) show(current.isConnected ? current : null);
  };

  const PRESSES = ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click', 'dblclick', 'auxclick', 'contextmenu'];
  const capture = { capture: true, passive: false };
  for (const type of PRESSES) window.addEventListener(type, onPress, capture);
  window.addEventListener('mousemove', onMove, capture);
  window.addEventListener('keydown', onKey, capture);
  window.addEventListener('scroll', onScroll, capture);
  window.addEventListener('resize', onScroll, capture);
  // The page moves things without a scroll as well.
  const settle = setInterval(place, 500);
  document.documentElement.append(host);
  layer.showPopover?.();

  Object.defineProperty(window, KEY, {
    configurable: true,
    enumerable: false,
    // No more than the next call of this script needs: a page that could pick
    // would write notes of its own.
    value: {
      picked,
      mark,
      stop() {
        for (const type of PRESSES) window.removeEventListener(type, onPress, capture);
        window.removeEventListener('mousemove', onMove, capture);
        window.removeEventListener('keydown', onKey, capture);
        window.removeEventListener('scroll', onScroll, capture);
        window.removeEventListener('resize', onScroll, capture);
        clearInterval(settle);
        clearTimeout(paused);
        cancelAnimationFrame(frame);
        host.remove();
        // What was picked stays for the next time.
      },
    },
  });
  if (typeof probe === 'function') probe({ pick, elementAt, describe });
  mark(marks);
})
