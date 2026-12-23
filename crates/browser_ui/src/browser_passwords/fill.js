// Fills in a sign-in form with what the user picked. Called with the site the
// login is for, since the page may have moved on since it was picked.
((origin, username, password) => {
  'use strict';
  if (location.origin !== origin) return 'moved';
  const seen = (field) => field.getClientRects().length > 0 && !field.disabled && !field.readOnly;
  const inputs = [...document.querySelectorAll('input')].filter(seen);
  // Set as the browser itself does: a page's framework hides the plain setter
  // to know what it set, and would put the old value back.
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
  const fill = (field, value) => {
    set.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
    field.dispatchEvent(new Event('change', { bubbles: true }));
  };
  const named = (field) => /username|email/i.test(field.autocomplete) || /user|email|login/i.test(field.name + ' ' + field.id);
  const texts = (within) => within.filter((field) => ['text', 'email', 'tel', ''].includes(field.type));

  const focused = document.activeElement;
  const passwords = inputs.filter((field) => field.type === 'password' && !/new-password/i.test(field.autocomplete));
  const target = passwords.find((field) => field === focused || (field.form && field.form.contains(focused))) || passwords[0];
  if (!target) {
    // The first of two steps asks only who is signing in.
    const first = texts(inputs).find((field) => field === focused && named(field)) || texts(inputs).find(named);
    if (!first || !username) return 'none';
    fill(first, username);
    return 'filled';
  }
  const before = texts(inputs).filter(
    (field) => field.form === target.form && field.compareDocumentPosition(target) & Node.DOCUMENT_POSITION_FOLLOWING,
  );
  const name = before.filter(named).pop() || before.pop();
  if (name && username) fill(name, username);
  fill(target, password);
  target.focus();
  return 'filled';
})
