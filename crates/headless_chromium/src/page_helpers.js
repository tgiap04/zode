// Runs in its own isolated world, so a page can neither call this binding nor
// replace what is here.
(() => {
  const send = globalThis.__zodeHelper;
  if (!send) return;
  const post = (message) => send(JSON.stringify(message));

  let cursor = "";
  addEventListener(
    "mousemove",
    (event) => {
      const element = event.composedPath()[0];
      if (!event.isTrusted || !(element instanceof Element)) return;
      let shown = getComputedStyle(element).cursor.split(",").pop().trim();
      if (shown === "auto") {
        const typed =
          element.isContentEditable ||
          element.matches(
            "textarea, input:not([type=button], [type=submit], [type=reset], [type=checkbox], [type=radio], [type=range], [type=color], [type=file], [type=image])",
          );
        shown = typed ? "text" : element.closest("a[href]") ? "pointer" : "default";
      }
      if (shown !== cursor) {
        cursor = shown;
        post({ kind: "cursor", cursor });
      }
    },
    true,
  );

  if (window === window.top) {
    let title = "";
    const report = () => {
      const now = String(document.title).slice(0, 2000);
      if (now !== title) {
        title = now;
        post({ kind: "title", title });
      }
    };
    // No event says the title changed, and watching every mutation of a page to
    // find out costs more than looking.
    setInterval(report, 250);
    addEventListener("DOMContentLoaded", report);
    addEventListener("load", report);
  }

  // A headless browser draws no popup for a <select>, so the editor shows one.
  let open = null;
  const show = (select, event) => {
    const box = select.getBoundingClientRect();
    let { left, top } = box;
    let frame = window;
    for (; frame !== frame.parent && frame.frameElement; frame = frame.parent) {
      const outer = frame.frameElement.getBoundingClientRect();
      left += outer.left + frame.frameElement.clientLeft;
      top += outer.top + frame.frameElement.clientTop;
    }
    // Where a frame of another site is on the page is not known from in here,
    // so a menu for it would open anywhere.
    if (frame !== frame.parent) return;
    event.preventDefault();
    open = select;
    select.focus();
    const options = Array.from(select.options)
      .slice(0, 1000)
      .map((option) => {
        const group = option.parentElement instanceof HTMLOptGroupElement ? option.parentElement : null;
        return [
          String(option.label).slice(0, 300),
          option.disabled || Boolean(group && group.disabled),
          group ? String(group.label).slice(0, 200) : null,
        ];
      });
    post({
      kind: "select",
      options,
      selected: select.selectedIndex < 0 ? null : select.selectedIndex,
      x: left,
      y: top,
      width: box.width,
      height: box.height,
    });
  };
  const popupSelect = (target) => {
    const select = target instanceof Element ? target.closest("select") : null;
    return select && !select.disabled && !select.multiple && select.size <= 1 ? select : null;
  };
  addEventListener(
    "mousedown",
    (event) => {
      const select = popupSelect(event.composedPath()[0]);
      if (event.isTrusted && event.button === 0 && select) show(select, event);
    },
    true,
  );
  addEventListener(
    "keydown",
    (event) => {
      const select = popupSelect(event.composedPath()[0]);
      const opens =
        event.key === " " ||
        event.key === "Enter" ||
        event.key === "F4" ||
        (event.altKey && (event.key === "ArrowDown" || event.key === "ArrowUp"));
      if (event.isTrusted && select && opens) show(select, event);
    },
    true,
  );
  // The browser's own clipboard is not the editor's: what a key copies or cuts
  // into it is lost, and what a key pastes from it is stale. These leave the key
  // itself as it was.
  let keyed = false;
  // Kept to ask, once the page has seen it, whether the page took it for itself.
  let lastKey = null;
  const onKey = (event) => {
    if (!event.isTrusted) return;
    lastKey = event;
    if (!(event.ctrlKey || event.shiftKey)) return;
    keyed = true;
    // The key's own command runs before this does.
    setTimeout(() => (keyed = false));
  };
  const keepOut = (event) => {
    if (!keyed || !event.isTrusted) return;
    event.preventDefault();
    event.stopImmediatePropagation();
  };
  // Adding a listener twice adds it once.
  const guard = (target) => {
    target.addEventListener("keydown", onKey, true);
    for (const type of ["copy", "cut", "paste"]) target.addEventListener(type, keepOut, true);
  };
  const guardAll = (target) => {
    try {
      guard(target);
      for (let index = 0; index < target.length; index++) guardAll(target[index]);
    } catch {
      // A frame of another origin, which has its own.
    }
  };
  // Now, to come before any of the page's. A document a script writes loses its
  // listeners, or never had a script of ours, so the outermost of an origin
  // keeps going over the frames inside it. A key can overtake anything sent
  // ahead of it, so this cannot wait until one is pressed.
  guard(window);
  if (!window.frameElement) setInterval(() => guardAll(window), 250);

  // A page can name its elements after these, which hides them even from here.
  const getter = (type, name) => Object.getOwnPropertyDescriptor(type.prototype, name).get;
  const activeElement = getter(Document, "activeElement");
  const rootElement = getter(Document, "documentElement");
  const bodyElement = getter(Document, "body");
  const activeInShadow = getter(ShadowRoot, "activeElement");
  const shadowRoot = getter(Element, "shadowRoot");
  const localName = getter(Element, "localName");
  const ownerDocument = getter(Node, "ownerDocument");
  const contentDocument = new Map([
    ["iframe", getter(HTMLIFrameElement, "contentDocument")],
    ["frame", getter(HTMLFrameElement, "contentDocument")],
  ]);
  const inputType = getter(HTMLInputElement, "type");
  const inputValue = [getter(HTMLInputElement, "value"), getter(HTMLTextAreaElement, "value")];
  const selectionStart = [getter(HTMLInputElement, "selectionStart"), getter(HTMLTextAreaElement, "selectionStart")];
  const selectionEnd = [getter(HTMLInputElement, "selectionEnd"), getter(HTMLTextAreaElement, "selectionEnd")];
  const { hasFocus, execCommand, getSelection } = Document.prototype;
  const { matches } = Element.prototype;
  const { dispatchEvent } = EventTarget.prototype;
  const FRAMES = ["iframe", "frame", "object", "embed", "fencedframe"];

  // The element with the focus, as far down from `element` as this origin sees.
  // A frame stays the active element after the focus leaves it for one of
  // another origin, so its own document is asked.
  const deepest = (element) => {
    for (;;) {
      const root = shadowRoot.call(element);
      let inner = root && activeInShadow.call(root);
      if (!inner) {
        const read = contentDocument.get(localName.call(element));
        const frame = read && read.call(element);
        inner = frame && hasFocus.call(frame) && activeElement.call(frame);
      }
      if (!inner) return element;
      element = inner;
    }
  };
  // Null unless the focus is in this document, or in one inside it of the same
  // origin, which the outermost of them answers for.
  globalThis.zodeFocused = () =>
    window.frameElement || !hasFocus.call(document)
      ? null
      : deepest(activeElement.call(document) || rootElement.call(document));
  // What has the focus inside a closed root, which only the editor can open.
  globalThis.zodeWithin = (root) => {
    const inner = activeInShadow.call(root);
    return inner && deepest(inner);
  };
  // Whether the keys go to `element` itself, so that text for it goes nowhere
  // else: not to a frame, and not to what only looks focused from outside.
  const holds = (element) => {
    const owner = ownerDocument.call(element);
    if (FRAMES.includes(localName.call(element)) || !hasFocus.call(owner)) return false;
    return (
      matches.call(element, ":focus") || element === bodyElement.call(owner) || element === rootElement.call(owner)
    );
  };
  const clipboardEvent = (type, clipboardData) =>
    new ClipboardEvent(type, { clipboardData, bubbles: true, cancelable: true, composed: true });

  // A key the page prevented cuts, copies and pastes nothing. `key` is null
  // where no key asked, as from a menu.
  const tookKey = (key) => key !== null && lastKey !== null && lastKey.key === key && lastKey.defaultPrevented;

  // Both answer null where the focus is not.
  globalThis.zodePaste = (element, { text, key }) => {
    if (!holds(element)) return null;
    if (tookKey(key)) return {};
    const clipboardData = new DataTransfer();
    clipboardData.setData("text/plain", text);
    if (dispatchEvent.call(element, clipboardEvent("paste", clipboardData))) {
      execCommand.call(ownerDocument.call(element), "insertText", false, text);
    }
    return {};
  };
  const selected = (element) => {
    // A field's own offsets say it wherever the field is; email and number
    // fields hide theirs, and there the document knows.
    const kind = ["input", "textarea"].indexOf(localName.call(element));
    if (kind >= 0) {
      const start = selectionStart[kind].call(element);
      if (start !== null) return inputValue[kind].call(element).slice(start, selectionEnd[kind].call(element));
    }
    const owner = ownerDocument.call(element);
    const root = Node.prototype.getRootNode.call(element);
    return String(root !== owner && root.getSelection ? root.getSelection() : getSelection.call(owner));
  };
  // Takes nothing away after `until`, when nobody waits for the text, after the
  // page's listener took over `listener` milliseconds, or when there is more of
  // it than `most`. What a listener cut itself is handed over all the same: it
  // may be gone from the page.
  globalThis.zodeCopy = (element, { cut, key, until, listener, most }) => {
    if (!holds(element)) return null;
    // A password field gives nothing out and loses nothing.
    if (tookKey(key) || (localName.call(element) === "input" && inputType.call(element) === "password")) {
      return { text: "" };
    }
    const clipboardData = new DataTransfer();
    const began = Date.now();
    const ours = dispatchEvent.call(element, clipboardEvent(cut ? "cut" : "copy", clipboardData));
    const text = ours ? selected(element) : clipboardData.getData("text/plain");
    if (cut && !ours && text) return { text };
    if (Date.now() - began > listener || Date.now() > until) return { late: true };
    if (text.length > most) return { large: true };
    if (ours && text && cut && matches.call(element, ":read-write")) {
      execCommand.call(ownerDocument.call(element), "delete");
    }
    return { text };
  };

  globalThis.zodeChooseOption = (index) => {
    const select = open;
    open = null;
    if (!select || index === null || !select.isConnected) return;
    const option = select.options[index];
    if (!option || option.disabled || select.selectedIndex === index) return;
    select.selectedIndex = index;
    select.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    select.dispatchEvent(new Event("change", { bubbles: true }));
  };
})();
