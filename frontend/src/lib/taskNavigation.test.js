import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

test('task detail offers a leading Back action instead of a trailing close icon', () => {
  const source = readFileSync(new URL('./components/TaskModal.svelte', import.meta.url), 'utf8');
  assert.match(source, /aria-label="Back to task list"\s+onclick=\{close\}/);
  assert.match(source, /<ArrowLeft size=\{20\} aria-hidden="true" \/>\s+Back/);
  assert.ok(source.indexOf('aria-label="Back to task list"') < source.indexOf('aria-label="Delete task"'));
  assert.doesNotMatch(source, /aria-label="Close"|<X\s/);
  assert.match(source, /function close\(\) \{\s+ui\.openTaskId = null;/);
});

test('a repeat selected before a date asks for a start date and saves both fields together', () => {
  const source = readFileSync(new URL('./components/TaskModal.svelte', import.meta.url), 'utf8');
  assert.match(source, /function selectRepeat\(rule\) \{/);
  assert.match(source, /pickerFor = 'repeat-start';/);
  assert.match(source, /title="Start date"/);
  assert.match(source, /save\(\{ due_date, due_time, repeat_rule: pendingRepeat \}\)/);
  assert.match(source, /onclose=\{\(\) => \{ pendingRepeat = null; pickerFor = null; \}\}/);
  assert.match(source, /disabled=\{!!task\.parent_id\}/);
});
