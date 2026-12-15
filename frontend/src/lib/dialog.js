// Focus management for modal dialogs: `<div role="dialog" use:dialog>`.
// On open, focus moves into the dialog (an [autofocus] or [data-autofocus] element, else the
// first focusable one, else the dialog itself); Tab and Shift+Tab stay inside it; on close,
// focus returns to whatever had it before, if that's still on the page.

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), details > summary:first-of-type, [tabindex]:not([tabindex="-1"]), [contenteditable="true"]';

// Safari doesn't focus a button when it's clicked, so remember what was pressed last: that's
// the dialog's opener when focus is still on the page body.
let lastPressed = null;
let lastPressedAt = 0;
if (typeof document !== 'undefined') {
  document.addEventListener(
    'pointerdown',
    (e) => {
      lastPressed = e.target instanceof Element ? e.target.closest(FOCUSABLE) : null;
      lastPressedAt = Date.now();
    },
    true
  );
}

function openerOf() {
  const active = document.activeElement;
  if (active && active !== document.body) return active;
  return Date.now() - lastPressedAt < 1000 ? lastPressed : active;
}

export function focusableIn(node) {
  return [...node.querySelectorAll(FOCUSABLE)].filter(
    (el) => !el.closest('[inert], [aria-hidden="true"]') && el.getClientRects().length > 0
  );
}

/** Where Tab from `active` should go inside `items`, or null to let the browser handle it. */
export function trapTarget(items, active, shift) {
  if (!items.length) return 'self';
  const first = items[0];
  const last = items[items.length - 1];
  const inside = items.includes(active);
  if (shift && (active === first || !inside)) return last;
  if (!shift && (active === last || !inside)) return first;
  return null;
}

export function dialog(node) {
  const opener = openerOf();
  // The dialog itself is the fallback focus target (say, while every control is disabled).
  if (!node.hasAttribute('tabindex')) node.setAttribute('tabindex', '-1');

  queueMicrotask(() => {
    if (!node.isConnected || node.contains(document.activeElement)) return;
    const target =
      node.querySelector('[autofocus], [data-autofocus]') ?? focusableIn(node)[0] ?? node;
    target.focus({ preventScroll: true });
  });

  function onkeydown(e) {
    if (e.key !== 'Tab') return;
    // A dialog opened on top of this one (e.g. a date picker over a task) handles its own Tab.
    const dialogs = document.querySelectorAll('[role="dialog"]');
    const top = dialogs[dialogs.length - 1] ?? null;
    if (top && top !== node && !node.contains(top)) return;
    const target = trapTarget(focusableIn(node), document.activeElement, e.shiftKey);
    if (!target) return;
    e.preventDefault();
    (target === 'self' ? node : target).focus();
  }

  document.addEventListener('keydown', onkeydown, true);
  return {
    destroy() {
      document.removeEventListener('keydown', onkeydown, true);
      const active = document.activeElement;
      const lost = !active || active === document.body || node.contains(active) || !active.isConnected;
      if (lost && opener instanceof HTMLElement && opener.isConnected) {
        // After this dialog is gone from the page.
        queueMicrotask(() => opener.focus({ preventScroll: true }));
      }
    }
  };
}
