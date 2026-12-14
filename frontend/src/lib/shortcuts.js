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
  if (key === 'q' || key === 'n') return { type: 'quickAdd' };
  if (key === 'g') return { type: 'pendingG' };
  if (key === ',') return { type: 'settings' };
  if (e.key === '?') return { type: 'help' };
  return null;
}
