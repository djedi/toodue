// Project colors are stored as Tailwind palette names ("slate", "sky", …) or, from imports,
// CSS hex values. Inline styles need a real CSS color: the palette's 500 shade.
const PALETTE_500 = {
  slate: '#64748b',
  gray: '#6b7280',
  zinc: '#71717a',
  neutral: '#737373',
  stone: '#78716c',
  red: '#ef4444',
  orange: '#f97316',
  amber: '#f59e0b',
  yellow: '#eab308',
  lime: '#84cc16',
  green: '#22c55e',
  emerald: '#10b981',
  teal: '#14b8a6',
  cyan: '#06b6d4',
  sky: '#0ea5e9',
  blue: '#3b82f6',
  indigo: '#6366f1',
  violet: '#8b5cf6',
  purple: '#a855f7',
  fuchsia: '#d946ef',
  pink: '#ec4899',
  rose: '#f43f5e'
};

/**
 * A CSS color for a project's stored color, or `fallback` when it isn't one. Palette names map to
 * their 500 shade; hex values and other colors the browser accepts pass through. Nothing else is
 * put into a style attribute.
 */
export function projectColor(color, fallback = 'currentColor') {
  if (typeof color !== 'string') return fallback;
  const name = color.trim().toLowerCase();
  // hasOwnProperty, not Object.hasOwn: the iOS app still supports Safari 15.0-15.3.
  if (Object.prototype.hasOwnProperty.call(PALETTE_500, name)) return PALETTE_500[name];
  if (/^#([0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/.test(name)) return name;
  // Keywords and functional colors ("rebeccapurple", "rgb(12 34 56)") the browser accepts.
  // The character set keeps anything that could break out of the style attribute out.
  if (/^[a-z0-9#(),.%\s/+-]{3,60}$/.test(name) && isCssColor(name)) return name;
  return fallback;
}

function isCssColor(value) {
  return typeof CSS !== 'undefined' && typeof CSS.supports === 'function' && CSS.supports('color', value);
}
