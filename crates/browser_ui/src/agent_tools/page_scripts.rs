//! The scripts the agent tools run in a page. Each answers with a JSON string,
//! the only kind of answer `BrowserView::run_page_script` lets out.
//!
//! Nothing an agent sends is pasted into a script as code except the
//! expression `browser_eval` exists to run: refs are checked against
//! `is_ref`, and text goes in as a JSON string literal.

/// Lists what a person would see and act on, giving each control a ref the
/// other tools take. Refs are stored on the elements, so they last until the
/// page changes.
pub(crate) const SNAPSHOT: &str = include_str!("snapshot.js");

/// Whether `reference` is a ref `SNAPSHOT` hands out, and so safe to put in a
/// script.
pub(crate) fn is_ref(reference: &str) -> bool {
    reference
        .strip_prefix('e')
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn element(reference: &str) -> String {
    debug_assert!(is_ref(reference));
    format!(
        "const el = window.__zodeRefs && window.__zodeRefs.refs.get('{reference}'); \
         if (!el || !el.isConnected) return JSON.stringify({{ error: 'missing' }}); \
         el.scrollIntoView({{ block: 'center', inline: 'center' }});"
    )
}

/// Where the element is on screen once it is scrolled to, with a little of what
/// is around it.
pub(crate) fn place(reference: &str) -> String {
    format!(
        "(() => {{ {element} \
         const box = el.getBoundingClientRect(); const around = 8; \
         const x = Math.max(0, box.left - around), y = Math.max(0, box.top - around); \
         return JSON.stringify({{ x, y, \
           width: Math.min(innerWidth, box.right + around) - x, \
           height: Math.min(innerHeight, box.bottom + around) - y }}); }})()",
        element = element(reference)
    )
}

/// How tall the page is, in CSS pixels.
pub(crate) const PAGE_HEIGHT: &str =
    "JSON.stringify(Math.max(document.documentElement.scrollHeight, innerHeight))";

/// Presses and releases the mouse on the element, then clicks it, so the
/// page's own handlers and the browser's default action (following a link,
/// ticking a box, sending a form) both run.
pub(crate) fn click(reference: &str) -> String {
    format!(
        "(() => {{ {element} \
         const box = el.getBoundingClientRect(); \
         const at = {{ bubbles: true, cancelable: true, view: window, button: 0, \
           clientX: box.left + box.width / 2, clientY: box.top + box.height / 2 }}; \
         const pointer = {{ ...at, pointerType: 'mouse', isPrimary: true }}; \
         el.dispatchEvent(new PointerEvent('pointerdown', pointer)); \
         el.dispatchEvent(new MouseEvent('mousedown', at)); \
         if (typeof el.focus === 'function') el.focus(); \
         el.dispatchEvent(new PointerEvent('pointerup', pointer)); \
         el.dispatchEvent(new MouseEvent('mouseup', at)); \
         el.click(); \
         return JSON.stringify({{ ok: true }}); }})()",
        element = element(reference)
    )
}

const PRESS_ENTER: &str = "const key = { key: 'Enter', code: 'Enter', keyCode: 13, which: 13, \
    bubbles: true, cancelable: true }; \
    const go = target.dispatchEvent(new KeyboardEvent('keydown', key)); \
    target.dispatchEvent(new KeyboardEvent('keypress', key)); \
    target.dispatchEvent(new KeyboardEvent('keyup', key)); \
    if (go && target.form) { target.form.requestSubmit ? target.form.requestSubmit() : target.form.submit(); }";

/// Replaces what the element holds with `text` the way typing would, so a
/// framework that listens for input sees it; for a select, picks the option
/// with that label or value.
pub(crate) fn fill(reference: &str, text: &str, submit: bool) -> String {
    let text = serde_json::to_string(text).unwrap_or_default();
    let submit = if submit {
        format!("const target = el; {PRESS_ENTER}")
    } else {
        String::new()
    };
    format!(
        "(() => {{ {element} el.focus(); const text = {text}; \
         if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {{ \
           const proto = el instanceof HTMLInputElement ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype; \
           Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, text); \
           el.dispatchEvent(new InputEvent('input', {{ bubbles: true, inputType: 'insertText', data: text }})); \
           el.dispatchEvent(new Event('change', {{ bubbles: true }})); \
         }} else if (el instanceof HTMLSelectElement) {{ \
           const option = [...el.options].find((o) => o.value === text || o.text.trim() === text); \
           if (!option) return JSON.stringify({{ error: 'no option' }}); \
           el.value = option.value; \
           el.dispatchEvent(new Event('input', {{ bubbles: true }})); \
           el.dispatchEvent(new Event('change', {{ bubbles: true }})); \
         }} else if (el.isContentEditable) {{ \
           const range = document.createRange(); range.selectNodeContents(el); \
           const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range); \
           document.execCommand('insertText', false, text); \
         }} else return JSON.stringify({{ error: 'not editable' }}); \
         {submit} return JSON.stringify({{ ok: true }}); }})()",
        element = element(reference)
    )
}

/// Sends one key to whatever has focus.
pub(crate) fn press_key(key: &str) -> String {
    let key = serde_json::to_string(key).unwrap_or_default();
    format!(
        "(() => {{ const target = document.activeElement || document.body; \
         if ({key} === 'Enter') {{ {PRESS_ENTER} return JSON.stringify({{ ok: true }}); }} \
         const init = {{ key: {key}, bubbles: true, cancelable: true }}; \
         target.dispatchEvent(new KeyboardEvent('keydown', init)); \
         target.dispatchEvent(new KeyboardEvent('keyup', init)); \
         return JSON.stringify({{ ok: true }}); }})()"
    )
}

/// Starts `source` (an expression, a function, or statements that `return`)
/// and leaves its result for `eval_result` to collect: a promise is awaited,
/// which a script's own answer cannot do.
pub(crate) fn start_eval(id: u64, source: &str) -> String {
    let source = serde_json::to_string(source).unwrap_or_default();
    format!(
        "(() => {{ const store = (window.__zodeEval = window.__zodeEval || {{}}); \
         const AsyncFunction = (async () => {{}}).constructor; \
         let run; \
         try {{ run = new AsyncFunction('return (' + {source} + '\\n)'); }} \
         catch (_) {{ try {{ run = new AsyncFunction({source}); }} \
           catch (error) {{ return JSON.stringify({{ error: String(error) }}); }} }} \
         store[{id}] = null; \
         run().then((value) => typeof value === 'function' ? value() : value) \
           .then((value) => {{ let text; try {{ text = JSON.stringify(value); }} catch (_) {{ text = String(value); }} \
             store[{id}] = {{ ok: text === undefined ? 'undefined' : (text.length > 50000 ? text.slice(0, 50000) + '\\n[cut at 50000 characters]' : text) }}; }}, \
             (error) => {{ store[{id}] = {{ error: String((error && error.stack) || error) }}; }}); \
         return JSON.stringify({{ started: true }}); }})()"
    )
}

/// What `start_eval` left, once it is there; `null` until then.
pub(crate) fn eval_result(id: u64) -> String {
    format!(
        "(() => {{ const store = window.__zodeEval; \
         if (!store || !store[{id}]) return null; \
         const result = store[{id}]; delete store[{id}]; \
         return JSON.stringify(result); }})()"
    )
}

/// Whether the page's visible text holds `text`.
pub(crate) fn has_text(text: &str) -> String {
    let text = serde_json::to_string(text).unwrap_or_default();
    format!("(document.body && document.body.innerText.includes({text})) ? 'yes' : 'no'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_refs_the_snapshot_hands_out_go_into_a_selector() {
        assert!(is_ref("e1"));
        assert!(is_ref("e204"));
        assert!(!is_ref("e"));
        assert!(!is_ref("1"));
        assert!(!is_ref("e1\"]"));
        assert!(!is_ref("e1'); alert(1); ('"));
        assert!(!is_ref(""));
    }

    #[test]
    fn typed_text_goes_in_as_a_string_and_never_as_code() {
        let script = fill("e3", "'); alert(1); ('\"\n", false);
        assert!(script.contains(r#"const text = "'); alert(1); ('\"\n";"#));
    }

    #[test]
    fn the_enter_key_is_only_pressed_when_asked() {
        assert!(!fill("e3", "x", false).contains("requestSubmit"));
        assert!(fill("e3", "x", true).contains("requestSubmit"));
    }
}
