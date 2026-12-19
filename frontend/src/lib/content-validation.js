const TEXT_KEYS = ['welcomeBack', 'createAccount'];
const COLOR_KEYS = ['brand600', 'brand700'];
const PLAIN_TEXT = /^[^<>\u0000-\u001f\u007f]*$/u;
const HEX_COLOR = /^#[0-9a-fA-F]{6}$/;

function exactObject(value, keys) {
  if (!value || typeof value !== 'object' || Array.isArray(value) || Object.getPrototypeOf(value) !== Object.prototype) return false;
  const actual = Object.keys(value);
  return actual.length === keys.length && actual.every((key) => keys.includes(key));
}

/** Returns true only for the fixed, non-executable OTA content contract. */
export function validateContent(content) {
  if (!exactObject(content, ['auth', 'theme']) || !exactObject(content.auth, TEXT_KEYS) || !exactObject(content.theme, COLOR_KEYS)) return false;
  return (
    TEXT_KEYS.every((key) => typeof content.auth[key] === 'string' && content.auth[key].length > 0 && content.auth[key].length <= 120 && PLAIN_TEXT.test(content.auth[key])) &&
    COLOR_KEYS.every((key) => typeof content.theme[key] === 'string' && HEX_COLOR.test(content.theme[key]))
  );
}
