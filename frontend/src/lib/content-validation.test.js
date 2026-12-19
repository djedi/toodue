import test from 'node:test';
import assert from 'node:assert/strict';
import { validateContent } from './content-validation.js';

const content = {
  auth: { welcomeBack: 'Welcome back', createAccount: 'Create your account' },
  theme: { brand600: '#0284c7', brand700: '#0369a1' }
};

test('accepts the exact bounded OTA content shape', () => {
  assert.equal(validateContent(content), true);
});

test('rejects unknown fields and prototype-shaped objects', () => {
  assert.equal(validateContent({ ...content, script: 'alert(1)' }), false);
  assert.equal(validateContent({ auth: Object.create({ welcomeBack: 'x' }), theme: content.theme }), false);
});

test('requires bounded plain text and six-digit hex colors', () => {
  assert.equal(validateContent({ ...content, auth: { ...content.auth, welcomeBack: '<b>bad</b>' } }), false);
  assert.equal(validateContent({ ...content, auth: { ...content.auth, createAccount: 'x'.repeat(121) } }), false);
  assert.equal(validateContent({ ...content, theme: { ...content.theme, brand600: 'red' } }), false);
  assert.equal(validateContent({ ...content, theme: { ...content.theme, brand700: '#ABCDEF' } }), true);
});
