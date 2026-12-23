// Tests for picker.js, run with `node --test crates/browser_ui/src/design_mode/`.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { inPage as openPage, options } from '../page_script_tests.mjs';

const PICKER = readFileSync(new URL('./picker.js', import.meta.url), 'utf8');
const SETUP = `
  var inside;
  var design = (command, token, marks) => (${PICKER})(command, token, marks, (it) => { inside = it; });
  var PREFIX = 'zode:design:tok:';
  var picker = () => inside;
  var said = () => posted.filter((it) => it.startsWith(PREFIX)).map((it) => JSON.parse(it.slice(PREFIX.length)));
  var picks = () => said().filter((it) => it.pick)`;
const inPage = (body, check) => openPage(body, SETUP, check);

test('a pick tells what the element is and where', options, async () => {
  const pick = await inPage(
    `<main><ul><li>One</li><li class="item active css-1abc9">Two <b>bold</b></li></ul>
     <button id="buy" aria-label="Buy now" style="position:absolute;left:100px;top:50px;width:80px;height:30px;color:rgb(1,2,3)">Buy</button></main>`,
    `async () => {
      design('start', 'tok', []);
      await press(110, 60);
      while (!picks().length) await wait(10);
      const button = picks()[0].pick;
      design('marks', 'tok', [[button.id, 1]]);
      const item = picker().describe(document.querySelector('li.active'), 1);
      return { button, item };
    }`,
  );
  assert.equal(pick.button.tag, 'button');
  assert.equal(pick.button.name, 'Buy now');
  assert.equal(pick.button.selector, '#buy');
  assert.deepEqual(pick.button.place, { x: 100, y: 50, width: 80, height: 30 });
  assert.deepEqual(pick.button.picture, { x: 92, y: 42, width: 96, height: 46 });
  assert.ok(pick.button.styles.some(([name, value]) => name === 'color' && value === 'rgb(1, 2, 3)'));
  assert.equal(pick.item.selector, 'li.item.active:nth-of-type(2)');
  assert.equal(pick.item.text, 'Two bold');
  assert.ok(pick.item.html.includes('Two <b>bold</b>'), pick.item.html);
});

test('what the user typed and what looks secret stay on the page', options, async () => {
  const { html, link, area, letter, bold } = await inPage(
    `<form><input name="email" value="me@typed.test"><input type="hidden" name="csrf_token" value="hidden-value">
       <textarea>typed-text</textarea><script>var key = 'in-script'</script>
       <a href="https://user:pw@a.test/p?token=in-query#frag" data-secret="in-data" onclick="steal()">go</a>
       <img src="data:image/png;base64,AAAA">
       <div contenteditable="true">draft-letter <b>bold-draft</b></div></form>`,
    `async () => {
      document.querySelector('textarea').value = 'typed-later';
      design('start', 'tok', []);
      const of = (selector) => picker().describe(document.querySelector(selector), 1);
      return {
        html: of('form').html, link: of('a').html, area: of('textarea'),
        letter: of('[contenteditable]'), bold: of('[contenteditable] b'),
      };
    }`,
  );
  for (const secret of ['typed.test', 'hidden-value', 'typed-text', 'typed-later', 'in-script', 'in-query', 'pw@', 'in-data', 'steal', 'AAAA', 'draft']) {
    assert.ok(!html.includes(secret) && !link.includes(secret), `${secret} is in ${html}`);
  }
  assert.ok(html.includes('name="[left out]"') && html.includes('src="data:…"'), html);
  assert.ok(link.includes('href="https://a.test/p"'), link);
  assert.equal(area.text, '');
  assert.ok(!area.html.includes('typed'), area.html);
  // A letter being written is the user's as much as a text field is.
  for (const said of [letter, bold]) {
    assert.equal(said.text + said.name, '');
    assert.ok(!said.html.includes('draft'), said.html);
  }
});

test('sizes are bounded and markup is escaped', options, async () => {
  const { html, text, p } = await inPage(
    `<div id="big"></div><p title='"><script>'>a &lt;b&gt;</p>`,
    `async () => {
      const big = document.querySelector('#big');
      for (let i = 0; i < 5000; i++) big.append(Object.assign(document.createElement('span'), { textContent: 'word' + i }));
      let deep = big;
      for (let i = 0; i < 300; i++) deep = deep.appendChild(document.createElement('div'));
      design('start', 'tok', []);
      const { html, text } = picker().describe(big, 1);
      return { html, text, p: picker().describe(document.querySelector('p'), 1).html };
    }`,
  );
  assert.ok(p.includes('title="&quot;>&lt;script>"') && p.includes('a &lt;b>'), p);
  assert.ok(html.length < 4400, String(html.length));
  assert.ok(text.length <= 201, String(text.length));
});

test('the source is read from what a framework leaves in development', options, async () => {
  const said = await inPage(
    `<div id="react18"><i></i></div><div id="react19"></div><div id="vue"></div><div id="svelte"></div>`,
    `async () => {
      const element = (id) => document.getElementById(id);
      function Page() {} function BuyButton() {}
      element('react18').__reactFiber$x1 = {
        type: 'div', _debugSource: { fileName: 'webpack-internal:///./src/Buy.tsx', lineNumber: 12 },
        return: { type: BuyButton, return: { type: { render: Page }, return: null } },
      };
      element('react19').__reactFiber$x1 = {
        type: 'div', return: { type: BuyButton, return: null },
        _debugStack: { stack: 'Error: react-stack-top-frame\\n    at jsxDEV (http://localhost:5173/node_modules/.vite/deps/react_jsx-dev-runtime.js?v=1:2:3)\\n    at BuyButton (http://localhost:5173/src/Buy.tsx?t=17:20:5)' },
      };
      element('vue').__vueParentComponent = { type: { __name: 'Cart', __file: '/app/src/Cart.vue' }, parent: { type: { name: 'App' }, parent: null } };
      element('svelte').__svelte_meta = { loc: { file: 'src/Nav.svelte', line: 7 } };
      design('start', 'tok', []);
      const of = (node) => { const { components, source } = picker().describe(node, 1); return { components, source }; };
      return {
        inner: of(document.querySelector('#react18 i')), react19: of(element('react19')),
        vue: of(element('vue')), svelte: of(element('svelte')), plain: of(document.body),
      };
    }`,
  );
  assert.deepEqual(said.inner, { components: ['Page', 'BuyButton'], source: 'src/Buy.tsx:12' });
  assert.deepEqual(said.react19, { components: ['BuyButton'], source: 'src/Buy.tsx' });
  assert.deepEqual(said.vue, { components: ['App', 'Cart'], source: '/app/src/Cart.vue' });
  assert.deepEqual(said.svelte, { components: [], source: 'src/Nav.svelte:7' });
  assert.deepEqual(said.plain, { components: [], source: '' });
});

test('an element inside a web component is found and named through its host', options, async () => {
  const said = await inPage(
    `<div id="host"></div>`,
    `async () => {
      const shadow = document.querySelector('#host').attachShadow({ mode: 'open' });
      shadow.innerHTML = '<button style="position:absolute;left:0;top:0;width:50px;height:50px">x</button>';
      design('start', 'tok', []);
      return picker().describe(picker().elementAt(10, 10), 1).selector;
    }`,
  );
  assert.equal(said, '#host >>> button');
});

test('the page is not told what the picker signs with', options, async () => {
  const said = await inPage(
    `<p>x</p>`,
    `async () => {
      design('start', 'tok', []);
      const shown = window[Symbol.for('zode.design-mode')];
      return Object.keys(shown).filter((name) => shown[name] === 'tok');
    }`,
  );
  assert.deepEqual(said, []);
});

test('a script of the page can neither pick nor ask what an element is', options, async () => {
  const { reach, picked } = await inPage(
    `<p>x</p>`,
    `async () => {
      design('start', 'tok', []);
      const paragraph = document.querySelector('p');
      paragraph.click();
      paragraph.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1, clientX: 5, clientY: 5 }));
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }));
      await wait(150);
      return { reach: Object.keys(window[Symbol.for('zode.design-mode')]).sort(), picked: picks().length };
    }`,
  );
  assert.deepEqual(reach, ['mark', 'picked', 'stop']);
  assert.equal(picked, 0);
});

test('text cut through an emoji still arrives', options, async () => {
  const said = await inPage(
    `<button id="a" style="position:absolute;left:0;top:0;width:50px;height:50px">x</button>`,
    `async () => {
      const button = document.querySelector('#a');
      button.textContent = 'x'.repeat(79) + String.fromCodePoint(0x1f600) + 'x'.repeat(119) + String.fromCodePoint(0x1f600);
      design('start', 'tok', []);
      await press(10, 10);
      while (!picks().length) await wait(10);
      const message = posted.find((it) => it.includes('"pick"'));
      return { halves: /\\\\ud[89a-f]/i.test(message), name: picks()[0].pick.name.length };
    }`,
  );
  assert.equal(said.halves, false);
  assert.ok(said.name >= 79, String(said.name));
});

test('the page is left alone once the mode is off, and picks wait for their picture', options, async () => {
  const said = await inPage(
    `<button id="a" style="position:absolute;left:0;top:0;width:50px;height:50px">a</button>`,
    `async () => {
      const hosts = () => document.documentElement.children.length;
      const before = hosts();
      design('start', 'tok', []);
      const covered = document.elementFromPoint(10, 10).id;
      const button = document.querySelector('#a');
      let clicks = 0;
      button.addEventListener('click', () => clicks++);
      button.click();
      await press(10, 10);
      await press(10, 10);
      await wait(200);
      const whilePaused = picks().length;
      design('marks', 'tok', []);
      await press(10, 10);
      await wait(200);
      const resumed = picks().length;
      await key('Escape');
      const left = said().some((it) => it.leave);
      design('stop', 'tok');
      await press(10, 10);
      return { before, after: hosts(), covered, clicks, whilePaused, resumed, left, open: document.elementFromPoint(10, 10).id };
    }`,
  );
  assert.equal(said.after, said.before, 'nothing of it is left on the page');
  assert.equal(said.covered, '', 'the mouse reaches the picker, not the button');
  assert.equal(said.clicks, 2, "the page's own click and the one after the mode was off, none between");
  assert.ok(said.left, 'Escape asks to leave');
  assert.equal(said.whilePaused, 1);
  assert.equal(said.resumed, 2);
  assert.equal(said.open, 'a');
});

test('the arrow keys go to what holds the element and back', options, async () => {
  const picked = await inPage(
    `<section id="outer" style="padding:20px"><article class="card" style="padding:20px"><b>x</b></article></section>`,
    `async () => {
      design('start', 'tok', []);
      const seen = [];
      const take = async () => {
        await key('Enter');
        while (picks().length === seen.length) await wait(10);
        seen.push(picks().at(-1).pick.tag);
        design('marks', 'tok', []);
      };
      const box = document.querySelector('b').getBoundingClientRect();
      await press(box.x + 2, box.y + 2);
      while (!picks().length) await wait(10);
      seen.push(picks()[0].pick.tag);
      design('marks', 'tok', []);
      await key('ArrowUp'); await key('ArrowUp'); await take();
      await key('ArrowDown'); await take();
      return seen;
    }`,
  );
  assert.deepEqual(picked, ['b', 'section', 'article']);
});
