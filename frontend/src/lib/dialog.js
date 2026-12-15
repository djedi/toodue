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
  // On click (fired on release, before the control's own handler), so a long press still counts.
  const remember = (e) => {
    lastPressed = e.target instanceof Element ? e.target.closest(FOCUSABLE) : null;
    lastPressedAt = Date.now();
  };
  document.addEventListener('pointerdown', remember, true);
  document.addEventListener('click', remember, true);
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

/**
 * Where Tab from `active` goes inside `items` (wrapping). Always decided here rather than left to
 * the browser, whose own order can skip controls (Safari's "tab to links" setting, for one).
 */
export function trapTarget(items, active, shift) {
  if (!items.length) return 'self';
  const i = items.indexOf(active);
  if (i === -1) return shift ? items[items.length - 1] : items[0];
  return items[(i + (shift ? -1 : 1) + items.length) % items.length];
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
    // Bubble phase, so a control that uses Tab itself (accepting a suggestion) goes first.
    if (e.key !== 'Tab' || e.defaultPrevented) return;
    // A dialog opened on top of this one (e.g. a date picker over a task) handles its own Tab.
    const dialogs = document.querySelectorAll('[role="dialog"]');
    const top = dialogs[dialogs.length - 1] ?? null;
    if (top && top !== node && !node.contains(top)) return;
    const target = trapTarget(focusableIn(node), document.activeElement, e.shiftKey);
    e.preventDefault();
    (target === 'self' ? node : target).focus();
  }

  document.addEventListener('keydown', onkeydown);
  return {
    destroy() {
      document.removeEventListener('keydown', onkeydown);
      const active = document.activeElement;
      const lost = !active || active === document.body || node.contains(active) || !active.isConnected;
      if (lost && opener instanceof HTMLElement && opener.isConnected) {
        // After this dialog is gone from the page. If the opener is disabled for a moment (say,
        // a toolbar busy applying what the dialog chose), wait for it to come back.
        let tries = 0;
        const restore = () => {
          if (!opener.isConnected || (document.activeElement && document.activeElement !== document.body)) return;
          if (opener.matches(':disabled') && tries++ < 60) {
            setTimeout(restore, 50);
            return;
          }
          opener.focus({ preventScroll: true });
        };
        queueMicrotask(restore);
      }
    }
  };
}
