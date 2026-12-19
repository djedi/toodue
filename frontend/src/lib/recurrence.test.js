import test from 'node:test';
import assert from 'node:assert/strict';
import { repeatOptions, repeatLabel, normalizeRepeatRule } from './recurrence.js';

test('repeat choices cover the supported API rules', () => {
  assert.deepEqual(
    repeatOptions.map((option) => option.value),
    ['', 'daily', 'weekly', 'monthly', 'yearly', 'after']
  );
});

test('repeat labels are friendly and tolerate missing values', () => {
  assert.equal(repeatLabel('weekly'), 'Every week');
  assert.equal(repeatLabel('after:1'), '1 day after completion');
  assert.equal(repeatLabel('after:14'), '14 days after completion');
  assert.equal(repeatLabel(null), 'Does not repeat');
});

test('repeat rule is cleared when a task has no due date', () => {
  assert.equal(normalizeRepeatRule('daily', ''), null);
  assert.equal(normalizeRepeatRule('monthly', '2026-07-13'), 'monthly');
  assert.equal(normalizeRepeatRule('after:3650', '2026-07-13'), 'after:3650');
  for (const rule of ['after:0', 'after:3651', 'after:1.5', 'after:nope', 'after']) {
    assert.equal(normalizeRepeatRule(rule, '2026-07-13'), null, rule);
  }
});
