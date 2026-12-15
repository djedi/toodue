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
