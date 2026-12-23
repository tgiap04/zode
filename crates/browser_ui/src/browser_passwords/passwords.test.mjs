// Tests for capture.js and fill.js, run with
// `node --test crates/browser_ui/src/browser_passwords/`.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { inPage as openPage, options } from '../page_script_tests.mjs';

const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');
const SETUP = `
  ${read('./capture.js').replace('__ZODE_SIGN_IN_TOKEN__', 'tok')}
  var FILL = ${JSON.stringify(read('./fill.js'))};
  // Put together as Zode does, each value written out by itself.
  var fill = (...given) => (0, eval)('(' + FILL + '\\n)(' + given.map((value) => JSON.stringify(value)).join(', ') + ')');
  addEventListener('submit', (event) => event.preventDefault());
  var element = (id) => document.getElementById(id);
  var click = async (id) => { const box = element(id).getBoundingClientRect(); await press(box.x + 3, box.y + 3); };
  var said = () => posted.map((it) => JSON.parse(it.replace('zode:sign-in:tok:', '')))`;
const inPage = (body, check) => openPage(body, SETUP, check);

const FORM = `<form><input name="email" type="email" id="email" value="me@a.test"><input type="checkbox" value="on">
  <input type="password" id="password" value="pw"><button type="button" id="eye">show</button><button id="go">go</button></form>`;

test('a form that is sent is told once, however it was sent', options, async () => {
  const said = await inPage(
    FORM,
    `async () => {
      await click('eye');
      const early = said().length;
      await click('go');
      const clicked = said();
      element('password').value = 'other';
      element('password').focus();
      await key('Enter');
      return { early, clicked, all: said() };
    }`,
  );
  assert.equal(said.early, 0, 'a button that sends nothing says nothing');
  assert.deepEqual(said.clicked, [{ username: 'me@a.test', password: 'pw' }]);
  assert.deepEqual(said.all[1], { username: 'me@a.test', password: 'other' });
  assert.equal(said.all.length, 2);
});

test('a form that only says it was sent is not believed', options, async () => {
  const said = await inPage(
    FORM,
    `async () => {
      const form = document.querySelector('form');
      form.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }));
      const claimed = said().length;
      form.requestSubmit();
      return { claimed, sent: said().length };
    }`,
  );
  assert.deepEqual(said, { claimed: 0, sent: 1 });
});

test('a page without a form is told of when its button is pressed', options, async () => {
  const said = await inPage(
    `<div><input id="user" value="me"><input type="password" value="pw"><div role="button" id="go">Sign in</div></div>`,
    `async () => { element('go').click(); const scripted = said().length; await click('go'); return { scripted, said: said() }; }`,
  );
  assert.deepEqual(said, { scripted: 0, said: [{ username: 'me', password: 'pw' }] });
});

test('of several passwords the new one is told', options, async () => {
  const said = await inPage(
    `<form id="a"><input type="password" value="old"><input type="password" value="new"><input type="password" value="new"></form>
     <form id="b"><input type="password" value="old"><input type="password" value="x"><input type="password" autocomplete="new-password" value="new2"></form>
     <form id="c"><input type="hidden" value="h"><input autocomplete="username" value="me" style="display:none"><input type="password" value="p"></form>
     <form id="d"><input value="me"><input type="password"></form>`,
    `async () => { for (const id of ['a', 'b', 'c', 'd']) element(id).requestSubmit(); return said(); }`,
  );
  assert.deepEqual(said, [
    { username: '', password: 'new' },
    { username: '', password: 'new2' },
    { username: 'me', password: 'p' },
  ]);
});

test('a login fills the form and tells the page', options, async () => {
  const said = await inPage(
    `<form><input id="search" value="kept"></form>
     <form><input type="email" id="email"><input type="password" id="password"></form>`,
    `async () => {
      const heard = [];
      addEventListener('input', (event) => heard.push(event.target.id));
      // As a framework does, to know what was set by it.
      Object.defineProperty(element('email'), 'value', { set() { throw new Error('went through the page'); }, get() { return ''; }, configurable: true });
      const result = fill(location.origin, 'me@a.test', 'p"w\\\\');
      delete element('email').value;
      return { result, heard, values: ['search', 'email', 'password'].map((id) => element(id).value) };
    }`,
  );
  assert.deepEqual(said, {
    result: 'filled',
    heard: ['email', 'password'],
    values: ['kept', 'me@a.test', 'p"w\\'],
  });
});

test('nothing is filled on another site or where nothing asks', options, async () => {
  const said = await inPage(
    `<input id="q"><input type="password" id="hidden" style="display:none"><input type="password" autocomplete="new-password" id="new">`,
    `async () => ({
      moved: fill('https://other.test', 'me', 'pw'), none: fill(location.origin, 'me', 'pw'),
      values: [...document.querySelectorAll('input')].map((field) => field.value),
    })`,
  );
  assert.deepEqual(said, { moved: 'moved', none: 'none', values: ['', '', ''] });
});

test('a page that moved on cannot catch the login on its way in', options, async () => {
  const said = await inPage(
    `<input type="password" id="password">`,
    `async () => {
      const caught = [];
      const usual = Array.prototype[Symbol.iterator];
      Array.prototype[Symbol.iterator] = function () { caught.push(...Object.values(this).map(String)); return usual.call(this); };
      const result = fill('https://other.test', 'me', 'pw');
      Array.prototype[Symbol.iterator] = usual;
      return { result, caught: caught.includes('pw') || caught.includes('me') };
    }`,
  );
  assert.deepEqual(said, { result: 'moved', caught: false });
});

test('the first step of two is given only the name', options, async () => {
  const said = await inPage(
    `<input id="q" value=""><input id="login_name">`,
    `async () => ({ result: fill(location.origin, 'me', 'pw'), q: element('q').value, name: element('login_name').value })`,
  );
  assert.deepEqual(said, { result: 'filled', q: '', name: 'me' });
});
