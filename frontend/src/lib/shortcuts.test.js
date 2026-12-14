import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolveShortcut, isTypingTarget } from './shortcuts.js';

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
