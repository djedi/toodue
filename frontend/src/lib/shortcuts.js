// Global keyboard shortcuts. Keys follow the conventions people know from other
// task apps: Q adds a task, G then a letter goes to a view, ? lists everything.

export const GO_KEYS = {
  i: 'inbox',
  t: 'today',
  u: 'upcoming',
  p: 'projects'
};

/** Shortcut reference shown in the help dialog, grouped by section. */
export const SHORTCUT_GROUPS = [
  {
    title: 'General',
    items: [
      { keys: ['Q'], label: 'Add a task' },
      { keys: ['N'], label: 'Add a task (alternate)' },
      { keys: [','], label: 'Open settings' },
      { keys: ['?'], label: 'Show keyboard shortcuts' },
      { keys: ['Esc'], label: 'Close a dialog or cancel selection' }
    ]
  },
  {
    title: 'Go to',
    items: [
      { keys: ['G', 'I'], then: true, label: 'Inbox' },
      { keys: ['G', 'T'], then: true, label: 'Today' },
      { keys: ['G', 'U'], then: true, label: 'Upcoming' },
      { keys: ['G', 'P'], then: true, label: 'Projects' }
    ]
  },
  {
    title: 'Tasks',
    items: [
      { keys: ['J'], label: 'Highlight the next task' },
      { keys: ['K'], label: 'Highlight the previous task' },
      { keys: ['Enter'], label: 'Open the highlighted task' },
      { keys: ['E'], label: 'Complete (or reopen) it' },
      { keys: ['X'], label: 'Select it for bulk actions' },
      { keys: ['1–4'], label: 'Set its priority' },
      { keys: ['T'], label: 'Schedule it for today' },
      { keys: ['Shift', 'T'], label: 'Schedule it for tomorrow' },
      { keys: ['#'], label: 'Delete it' },
      { keys: ['Esc'], label: 'Clear the highlight' }
    ]
  },
  {
    title: 'New task',
    items: [
      { keys: ['Enter'], label: 'Save the task' },
      { keys: ['⌘/Ctrl', 'Enter'], label: 'Save from the description' },
      { keys: ['#'], label: 'Choose a project' },
      { keys: ['/'], label: 'Choose a date or repeat' },
      { keys: ['!!1–4'], label: 'Set priority' }
    ]
  }
];

/** While "G" waits for its view letter, task rows must leave that letter alone. */
export const goState = { pending: false };

/** True when the key press belongs to a text field rather than the app. */
export function isTypingTarget(target) {
  if (!target || typeof target !== 'object') return false;
  if (target.isContentEditable) return true;
  const tag = String(target.tagName || '').toUpperCase();
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
}

/**
 * Decide what a key press does.
 * @param {{key: string, metaKey?: boolean, ctrlKey?: boolean, altKey?: boolean, repeat?: boolean, isComposing?: boolean}} e
 * @param {{typing?: boolean, modalOpen?: boolean, pendingG?: boolean}} ctx
 * @returns {{type: 'quickAdd'} | {type: 'navigate', view: string} | {type: 'settings'} | {type: 'help'} | {type: 'pendingG'} | null}
 */
export function resolveShortcut(e, { typing = false, modalOpen = false, pendingG = false } = {}) {
  if (e.metaKey || e.ctrlKey || e.altKey || e.repeat || e.isComposing) return null;
  if (typing || modalOpen) return null;
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;

  if (pendingG) {
    const view = GO_KEYS[key];
    return view ? { type: 'navigate', view } : null;
  }
  if (key === 'j') return { type: 'move', step: 1 };
  if (key === 'k') return { type: 'move', step: -1 };
  if (key === 'q' || key === 'n') return { type: 'quickAdd' };
  if (key === 'g') return { type: 'pendingG' };
  if (key === ',') return { type: 'settings' };
  if (e.key === '?') return { type: 'help' };
  return null;
}

/**
 * What a key press does to the highlighted task row.
 * @returns {{type: 'open'} | {type: 'complete'} | {type: 'select'} | {type: 'delete'} | {type: 'priority', priority: number} | {type: 'due', days: number} | {type: 'clear'} | null}
 */
export function resolveTaskKey(e, { pendingG = false } = {}) {
  if (e.metaKey || e.ctrlKey || e.altKey || e.isComposing || pendingG) return null;
  if (e.key === 'Enter' || e.key === 'o') return { type: 'open' };
  if (e.key === 'Escape') return { type: 'clear' };
  if (e.repeat) return null;
  if (e.key === 'e') return { type: 'complete' };
  if (e.key === 'x') return { type: 'select' };
  if (e.key === '#' || e.key === 'Delete') return { type: 'delete' };
  if (['1', '2', '3', '4'].includes(e.key)) return { type: 'priority', priority: Number(e.key) };
  if (e.key === 't') return { type: 'due', days: 0 };
  if (e.key === 'T') return { type: 'due', days: 1 };
  return null;
}

/** Visible task rows in page order, for J/K. */
export function taskRows(root = document) {
  return [...root.querySelectorAll('[data-task-row]')].filter((el) => el.getClientRects().length > 0);
}

/** Highlight (focus) the row `step` away from the current one; start at the top when none is. */
export function moveTaskFocus(step, root = document) {
  const rows = taskRows(root);
  if (!rows.length) return null;
  // Focus may be on a row's own controls (its complete button) rather than the row itself.
  const active = root.activeElement;
  const row = active?.closest?.('[data-task-row]') ?? active?.closest?.('li')?.querySelector?.('[data-task-row]');
  const current = rows.indexOf(row);
  const next = current === -1 ? (step > 0 ? 0 : rows.length - 1) : Math.min(rows.length - 1, Math.max(0, current + step));
  focusRow(rows[next]);
  return rows[next];
}

export function focusRow(el) {
  el.focus({ preventScroll: true });
  el.scrollIntoView({ block: 'nearest' });
}

/** The row to highlight once `el` leaves the list: the next one, else the previous. */
export function neighborRow(el, root = document) {
  const rows = taskRows(root);
  const i = rows.indexOf(el);
  if (i === -1) return null;
  return rows[i + 1] ?? rows[i - 1] ?? null;
}
