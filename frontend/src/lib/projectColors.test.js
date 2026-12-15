import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { projectColor } from './projectColors.js';

test('palette names become real CSS colors', () => {
  assert.equal(projectColor('slate'), '#64748b');
  assert.equal(projectColor('Sky'), '#0ea5e9');
  assert.equal(projectColor('#abc'), '#abc');
  assert.equal(projectColor('#12ab9f'), '#12ab9f');
});

test('valid stored hex colors and inherited object keys', () => {
  assert.equal(projectColor('#11223344'), '#11223344');
  assert.equal(projectColor('#abcd'), '#abcd');
  assert.equal(projectColor('constructor'), 'currentColor');
  assert.equal(projectColor('__proto__'), 'currentColor');
});

test('CSS color keywords pass through where the browser knows them', () => {
  const saved = globalThis.CSS;
  globalThis.CSS = { supports: (prop, v) => prop === 'color' && ['rebeccapurple', 'rgb(12 34 56)', 'red;x'].includes(v) };
  try {
    assert.equal(projectColor('rebeccapurple'), 'rebeccapurple');
    assert.equal(projectColor('rgb(12 34 56)'), 'rgb(12 34 56)');
    assert.equal(projectColor('notacolor'), 'currentColor');
    assert.equal(projectColor('red;x'), 'currentColor'); // never into a style attribute
  } finally {
    globalThis.CSS = saved;
  }
});

test('unknown or unsafe values fall back', () => {
  assert.equal(projectColor(undefined), 'currentColor');
  assert.equal(projectColor('url(x)'), 'currentColor');
  assert.equal(projectColor('red; background: url(x)'), 'currentColor');
  assert.equal(projectColor('nope', 'gray'), 'gray');
});

test('the composer colors project icons through the helper', () => {
  const source = readFileSync(new URL('./components/QuickAdd.svelte', import.meta.url), 'utf8');
  assert.doesNotMatch(source, /color: \$\{(?!projectColor\()/);
  assert.match(source, /projectColor\(/);
});
