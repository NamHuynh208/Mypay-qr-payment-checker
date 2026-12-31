// translateMessage() of the dashboard with the real translations. Run: node --test tests/prefs.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

const read = (name) => readFileSync(new URL(`../public/${name}`, import.meta.url), 'utf8');
const element = {
  classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
  dataset: {},
  style: { setProperty() {} },
  setAttribute() {},
};
const page = {
  document: { documentElement: element, addEventListener() {}, querySelector: () => null },
  localStorage: { getItem: () => null, setItem() {} },
  matchMedia: () => ({ matches: false, addEventListener() {} }),
};
page.window = page;
vm.runInNewContext(`const VI = ${read('vi.json')};\n${read('prefs.js')}`, page);

test('translates a message and the message inside it', () => {
  const VI = JSON.parse(read('vi.json'));
  const inner = 'Could not log in';
  assert.notEqual(VI[inner] ?? inner, inner);
  assert.equal(page.translateMessage(inner), VI[inner]);
  assert.equal(
    page.translateMessage(`Failed: ${inner}`),
    VI['Failed: {}'].replace('{}', VI[inner]),
  );
});

test('a message that repeats itself is left alone', () => {
  const long = `${'Failed: '.repeat(10_000)}x`;
  assert.equal(page.translateMessage(long), long);
  const nested = page.translateMessage(`${'Failed: '.repeat(100)}x`);
  assert.ok(nested.endsWith(`${'Failed: '.repeat(96)}x`), nested);
});
