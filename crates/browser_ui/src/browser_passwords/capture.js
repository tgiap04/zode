// Tells Zode what a sign-in form was sent with, so that it can offer to save it.
// Injected only while `browser.password_manager` is on. Which site it is for
// Zode takes from the webview, not from here.
(() => {
  'use strict';
  const PREFIX = 'zode:sign-in:__ZODE_SIGN_IN_TOKEN__:';
  const post = window.ipc && window.ipc.postMessage.bind(window.ipc);
  if (!post) return;
  let last = '';

  const seen = (field) => field.offsetParent !== null || field.getClientRects().length > 0;
  const hint = (field) => (field.autocomplete || '').toLowerCase();

  // The one to save, of those filled in: a form that changes a password asks
  // for the old one first, and one that sets it asks for it twice.
  const passwordIn = (scope) => {
    const filled = [...scope.querySelectorAll('input[type="password"]')].filter((field) => field.value && seen(field));
    return filled.find((field) => hint(field).includes('new-password')) || filled[filled.length > 1 ? 1 : 0];
  };

  const usernameFor = (password, scope) => {
    const before = [...scope.querySelectorAll('input')].filter(
      (field) =>
        ['text', 'email', 'tel', ''].includes(field.type) &&
        field.value &&
        field.compareDocumentPosition(password) & Node.DOCUMENT_POSITION_FOLLOWING,
    );
    const named = before.filter((field) => /username|email/.test(hint(field)));
    const field = named.pop() || before.filter(seen).pop();
    return field ? field.value : '';
  };

  const report = (scope) => {
    const field = passwordIn(scope);
    if (!field) return;
    const message = PREFIX + JSON.stringify({ username: usernameFor(field, scope), password: field.value });
    // One press sends a form and is a press as well.
    if (message === last) return;
    last = message;
    post(message);
  };

  window.addEventListener(
    'submit',
    (event) => event.isTrusted && event.target instanceof HTMLFormElement && report(event.target),
    true,
  );
  // Many pages send what was typed themselves, without a form being submitted.
  window.addEventListener(
    'click',
    (event) => {
      const button = event.target instanceof Element && event.target.closest('button, input[type="submit"], [role="button"]');
      if (!button || !event.isTrusted) return;
      const form = button.closest('form');
      if (!form) report(document);
      else if (button.type === 'submit') report(form);
    },
    true,
  );
  window.addEventListener(
    'keydown',
    (event) => {
      const field = event.target;
      if (event.key === 'Enter' && event.isTrusted && field instanceof HTMLInputElement && field.type === 'password') {
        report(field.form || document);
      }
    },
    true,
  );
})();
