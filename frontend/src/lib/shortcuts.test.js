import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolveShortcut, isTypingTarget, resolveTaskKey } from './shortcuts.js';

test('Q and N open the new-task composer', () => {
  assert.deepEqual(resolveShortcut({ key: 'q' }), { type: 'quickAdd' });
  assert.deepEqual(resolveShortcut({ key: 'Q' }), { type: 'quickAdd' });
  assert.deepEqual(resolveShortcut({ key: 'n' }), { type: 'quickAdd' });
});

test('G then a letter navigates; unknown follow-ups do nothing', () => {
  assert.deepEqual(resolveShortcut({ key: 'g' }), { type: 'pendingG' });
  assert.deepEqual(resolveShortcut({ key: 't' }, { pendingG: true }), { type: 'navigate', view: 'today' });
  assert.deepEqual(resolveShortcut({ key: 'i' }, { pendingG: true }), { type: 'navigate', view: 'inbox' });
  assert.deepEqual(resolveShortcut({ key: 'u' }, { pendingG: true }), { type: 'navigate', view: 'upcoming' });
  assert.deepEqual(resolveShortcut({ key: 'p' }, { pendingG: true }), { type: 'navigate', view: 'projects' });
  assert.equal(resolveShortcut({ key: 'x' }, { pendingG: true }), null);
  assert.equal(resolveShortcut({ key: 'q' }, { pendingG: true }), null);
});

test('settings and help keys', () => {
  assert.deepEqual(resolveShortcut({ key: ',' }), { type: 'settings' });
  assert.deepEqual(resolveShortcut({ key: '?' }), { type: 'help' });
});

test('shortcuts stay out of the way of typing, modifiers, and open dialogs', () => {
  assert.equal(resolveShortcut({ key: 'q' }, { typing: true }), null);
  assert.equal(resolveShortcut({ key: 'q' }, { modalOpen: true }), null);
  assert.equal(resolveShortcut({ key: 'q', metaKey: true }), null);
  assert.equal(resolveShortcut({ key: 'q', ctrlKey: true }), null);
  assert.equal(resolveShortcut({ key: 'q', altKey: true }), null);
  assert.equal(resolveShortcut({ key: 'q', repeat: true }), null);
  assert.equal(resolveShortcut({ key: 'q', isComposing: true }), null);
});

test('text fields count as typing targets', () => {
  assert.ok(isTypingTarget({ tagName: 'INPUT' }));
  assert.ok(isTypingTarget({ tagName: 'textarea' }));
  assert.ok(isTypingTarget({ tagName: 'SELECT' }));
  assert.ok(isTypingTarget({ tagName: 'DIV', isContentEditable: true }));
  assert.ok(!isTypingTarget({ tagName: 'BUTTON' }));
  assert.ok(!isTypingTarget(null));
});

test('the sidebar Add task button shows its Q shortcut', () => {
  const source = readFileSync(new URL('./components/Sidebar.svelte', import.meta.url), 'utf8');
  assert.match(source, /aria-keyshortcuts="Q"/);
  assert.match(source, /<kbd[^>]*>Q<\/kbd>/);
});

test('J and K move the task highlight', () => {
  assert.deepEqual(resolveShortcut({ key: 'j' }), { type: 'move', step: 1 });
  assert.deepEqual(resolveShortcut({ key: 'k' }), { type: 'move', step: -1 });
  assert.equal(resolveShortcut({ key: 'j' }, { typing: true }), null);
});

test('keys on a highlighted task map to row actions', () => {
  assert.deepEqual(resolveTaskKey({ key: 'Enter' }), { type: 'open' });
  assert.deepEqual(resolveTaskKey({ key: 'o' }), { type: 'open' });
  assert.deepEqual(resolveTaskKey({ key: 'e' }), { type: 'complete' });
  assert.deepEqual(resolveTaskKey({ key: 'x' }), { type: 'select' });
  assert.deepEqual(resolveTaskKey({ key: '#' }), { type: 'delete' });
  assert.deepEqual(resolveTaskKey({ key: 'Delete' }), { type: 'delete' });
  assert.deepEqual(resolveTaskKey({ key: '2' }), { type: 'priority', priority: 2 });
  assert.deepEqual(resolveTaskKey({ key: 't' }), { type: 'due', days: 0 });
  assert.deepEqual(resolveTaskKey({ key: 'T' }), { type: 'due', days: 1 });
  assert.deepEqual(resolveTaskKey({ key: 'Escape' }), { type: 'clear' });
  assert.equal(resolveTaskKey({ key: '5' }), null);
  assert.equal(resolveTaskKey({ key: 'j' }), null);
});

test('row actions yield to G sequences, modifiers, and held keys', () => {
  assert.equal(resolveTaskKey({ key: 't' }, { pendingG: true }), null);
  assert.equal(resolveTaskKey({ key: 'e', metaKey: true }), null);
  assert.equal(resolveTaskKey({ key: 'e', repeat: true }), null);
  assert.equal(resolveTaskKey({ key: '#', repeat: true }), null);
});
