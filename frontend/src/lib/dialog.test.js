import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { trapTarget } from './dialog.js';

test('Tab moves through a dialog in order and wraps', () => {
  const [a, b, c] = ['a', 'b', 'c'];
  assert.equal(trapTarget([a, b, c], a, false), b);
  assert.equal(trapTarget([a, b, c], c, false), a); // past the last: back to the first
  assert.equal(trapTarget([a, b, c], a, true), c); // before the first: to the last
  assert.equal(trapTarget([a, b, c], 'outside', false), a); // focus escaped: pull it back in
  assert.equal(trapTarget([a, b, c], 'outside', true), c);
  assert.equal(trapTarget([], 'x', false), 'self');
});

test('every modal dialog manages focus', () => {
  const root = new URL('../', import.meta.url);
  const files = readdirSync(root, { recursive: true }).filter((f) => String(f).endsWith('.svelte'));
  let found = 0;
  for (const file of files) {
    const source = readFileSync(new URL(String(file), root), 'utf8');
    const dialogs = source.match(/role="dialog"/g)?.length ?? 0;
    const managed = source.match(/role="dialog"\s+use:dialog/g)?.length ?? 0;
    found += dialogs;
    assert.equal(managed, dialogs, `${file}: ${managed}/${dialogs} dialogs use the focus action`);
  }
  assert.ok(found >= 9);
});

test('task rows keep the complete button outside the open-task button', () => {
  const source = readFileSync(new URL('./components/TaskItem.svelte', import.meta.url), 'utf8');
  const open = source.indexOf('role="button"');
  const check = source.indexOf('class="task-check');
  assert.ok(check > 0 && open > check, 'complete button comes before (not inside) the row button');
  assert.doesNotMatch(source.slice(open, source.indexOf('</li>')), /<button[^>]*task-check/);
});

test('disclosure summaries are part of the tab order', () => {
  const source = readFileSync(new URL('./dialog.js', import.meta.url), 'utf8');
  assert.match(source, /details > summary/);
});
