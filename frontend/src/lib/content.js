import defaults from './content-defaults.json';

let current = defaults;
export function content() { return current; }
export function setContent(next) { current = next; }
export { defaults as contentDefaults };
