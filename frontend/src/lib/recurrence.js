export const repeatOptions = [
  { value: '', label: 'Does not repeat' },
  { value: 'daily', label: 'Every day' },
  { value: 'weekly', label: 'Every week' },
  { value: 'monthly', label: 'Every month' },
  { value: 'yearly', label: 'Every year' },
  { value: 'after', label: 'Days after completion…' }
];

export function repeatLabel(rule) {
  const after = /^after:(\d+)$/.exec(rule ?? '');
  if (after) {
    const days = Number(after[1]);
    return `${days} ${days === 1 ? 'day' : 'days'} after completion`;
  }
  return repeatOptions.find((option) => option.value === (rule ?? ''))?.label ?? 'Does not repeat';
}

export function normalizeRepeatRule(rule, dueDate) {
  if (!dueDate || !rule) return null;
  if (rule.startsWith('after:')) {
    const days = Number(rule.slice(6));
    return Number.isInteger(days) && days >= 1 && days <= 3650 ? rule : null;
  }
  return repeatOptions.some((option) => option.value === rule && rule !== 'after') ? rule : null;
}
