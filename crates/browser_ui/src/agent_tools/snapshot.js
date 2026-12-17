(() => {
  const LIMIT = 60000;
  const lines = [];
  let size = 0, truncated = false;
  // Refs live in a map this snapshot replaces, not in attributes a page could
  // copy onto a decoy; the counter keeps an old ref from naming a new element.
  let next = (window.__zodeRefs && window.__zodeRefs.next) || 1;
  const refs = new Map();
  const push = (text) => {
    if (truncated) return;
    size += text.length + 1;
    if (size > LIMIT) { truncated = true; return; }
    lines.push(text);
  };
  const clean = (text) => (text || '').replace(/\s+/g, ' ').trim().slice(0, 200);
  const quote = (text) => JSON.stringify(clean(text));
  const visible = (el) => {
    const style = getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden') return false;
    if (el.getAttribute('aria-hidden') === 'true') return false;
    const box = el.getBoundingClientRect();
    return box.width > 0 || box.height > 0 || style.display === 'contents';
  };
  const CONTROLS = new Set(['link', 'button', 'textbox', 'searchbox', 'checkbox', 'radio',
    'combobox', 'listbox', 'slider', 'spinbutton', 'switch', 'tab', 'menuitem',
    'menuitemcheckbox', 'menuitemradio', 'option', 'treeitem']);
  const VALUED = new Set(['textbox', 'searchbox', 'combobox', 'slider', 'spinbutton']);
  const roleOf = (el) => {
    const explicit = el.getAttribute('role');
    if (explicit) return explicit.split(/\s+/)[0];
    const tag = el.tagName.toLowerCase();
    if (tag === 'a' && el.hasAttribute('href')) return 'link';
    if (tag === 'button' || tag === 'summary') return 'button';
    if (tag === 'select') return 'combobox';
    if (tag === 'textarea') return 'textbox';
    if (tag === 'input') {
      const type = (el.getAttribute('type') || 'text').toLowerCase();
      if (type === 'hidden') return 'hidden';
      if (['button', 'submit', 'reset', 'image'].includes(type)) return 'button';
      if (type === 'checkbox' || type === 'radio') return type;
      if (type === 'range') return 'slider';
      if (type === 'search') return 'searchbox';
      return 'textbox';
    }
    if (/^h[1-6]$/.test(tag)) return 'heading';
    if (tag === 'img') return 'img';
    if (el.isContentEditable && !(el.parentElement && el.parentElement.isContentEditable)) return 'textbox';
    return null;
  };
  const nameOf = (el) => {
    const label = el.getAttribute('aria-label');
    if (label && clean(label)) return label;
    const labelledBy = el.getAttribute('aria-labelledby');
    if (labelledBy) {
      const text = labelledBy.split(/\s+/)
        .map((id) => (document.getElementById(id) || {}).innerText || '').join(' ');
      if (clean(text)) return text;
    }
    if (el.labels && el.labels.length) return [...el.labels].map((l) => l.innerText).join(' ');
    if (el.tagName === 'INPUT' && ['button', 'submit', 'reset'].includes(el.type)) return el.value;
    return el.innerText || el.getAttribute('placeholder') || el.getAttribute('title')
      || el.getAttribute('alt') || '';
  };
  const refFor = (el) => {
    const ref = 'e' + next++;
    refs.set(ref, el);
    return ref;
  };
  const walk = (node, quiet) => {
    if (truncated) return;
    if (node.nodeType === Node.TEXT_NODE) {
      if (!quiet && clean(node.textContent)) push('text ' + quote(node.textContent));
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node;
    if (['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'HEAD'].includes(el.tagName.toUpperCase())) return;
    if (el.tagName.toLowerCase() === 'svg') return;
    if (!visible(el)) return;
    const role = roleOf(el);
    if (role === 'hidden') return;
    if (CONTROLS.has(role)) {
      let line = role + ' ' + quote(nameOf(el)) + ' [ref=' + refFor(el) + ']';
      if (VALUED.has(role) && 'value' in el && el.tagName !== 'SELECT') {
        // A password, saved or typed, never leaves the page through a snapshot.
        const value = el.type === 'password' ? (el.value ? '********' : '') : String(el.value);
        line += ' value=' + JSON.stringify(value.slice(0, 200));
      }
      if ((role === 'checkbox' || role === 'radio' || role === 'switch') && el.checked) line += ' [checked]';
      if (el.disabled || el.getAttribute('aria-disabled') === 'true') line += ' [disabled]';
      if (role === 'link' && el.getAttribute('href')) {
        line += ' href=' + JSON.stringify(el.getAttribute('href').slice(0, 200));
      }
      push(line);
      if (el.tagName === 'SELECT') {
        for (const option of el.options) {
          push('  option ' + quote(option.text) + (option.selected ? ' [selected]' : ''));
        }
      }
      return;
    }
    if (role === 'heading') {
      const level = el.getAttribute('aria-level') || el.tagName.slice(1);
      push('heading ' + quote(el.innerText) + ' [level=' + level + ']');
      quiet = true;
    } else if (role === 'img') {
      const alt = el.getAttribute('alt') || el.getAttribute('aria-label');
      if (clean(alt)) push('img ' + quote(alt));
      return;
    }
    if (el.shadowRoot) for (const child of el.shadowRoot.childNodes) walk(child, quiet);
    for (const child of el.childNodes) walk(child, quiet);
  };
  if (document.body) walk(document.body, false);
  window.__zodeRefs = { next, refs };
  return JSON.stringify({ url: location.href, title: document.title, text: lines.join('\n'), truncated });
})()
