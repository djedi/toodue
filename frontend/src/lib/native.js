import { Capacitor } from '@capacitor/core';
import { invoke } from '@tauri-apps/api/core';

// Native (Capacitor) builds bundle the SPA locally, so the API lives on another
// origin. Set VITE_API_BASE (e.g. https://toodue.example.com) when building them.
// Cookies don't cross origins, so native builds authenticate with a session
// token sent as a bearer header instead.
// The macOS app (Tauri) behaves like the native shells for auth and API calls, but
// it's a desktop: isMobileNative gates the phone/tablet-only styling.
export const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
export const isMobileNative = Capacitor.isNativePlatform();
export const isNative = isMobileNative || isTauri;
export const API_BASE = (import.meta.env.VITE_API_BASE || '').replace(/\/+$/, '');

const TOKEN_KEY = 'toodue-session-token';

// The macOS app keeps the token in the Keychain. Reads have to be synchronous, so
// it's loaded once before the app mounts (initSessionToken) and cached here.
let tauriToken = null;
let keychainWrites = Promise.resolve();
let keychainGen = 0;

// Keychain items are per API server, so a token never goes to a different one.
function tokenScope() {
  return API_BASE || location.origin;
}

// Set while a sign-out's Keychain delete hasn't succeeded, so a relaunch doesn't
// sign back in with the old token; the delete is retried at the next launch.
const SIGNOUT_PENDING_KEY = 'toodue-signout-pending';

function signoutPending() {
  try {
    const scopes = JSON.parse(localStorage.getItem(SIGNOUT_PENDING_KEY) || '[]');
    return Array.isArray(scopes) ? scopes.filter((s) => typeof s === 'string') : [];
  } catch {
    return [];
  }
}

function markSignoutPending(pending) {
  const scopes = signoutPending().filter((s) => s !== tokenScope());
  if (pending) scopes.push(tokenScope());
  try {
    if (scopes.length) localStorage.setItem(SIGNOUT_PENDING_KEY, JSON.stringify(scopes));
    else localStorage.removeItem(SIGNOUT_PENDING_KEY);
  } catch {}
}

export async function initSessionToken() {
  if (!isTauri) return;
  if (signoutPending().includes(tokenScope())) {
    tauriToken = null;
    await setSessionToken(null).catch((err) => console.error(err));
    return;
  }
  try {
    tauriToken = (await invoke('token_get', { api: tokenScope() })) || null;
  } catch (err) {
    console.error('Could not read the session token from the Keychain', err);
  }
}

export function sessionToken() {
  if (isTauri) return tauriToken;
  if (!isNative) return null;
  try {
    return localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

// Returns a promise in the macOS app: it settles once the Keychain has the change,
// and rejects if the Keychain refused it (callers surface that, so a sign-in isn't
// lost on relaunch and a sign-out doesn't come back).
export function setSessionToken(token) {
  if (isTauri) {
    const next = token || null;
    const gen = ++keychainGen;
    tauriToken = next;
    if (!next) markSignoutPending(true);
    // One Keychain write at a time, so an older write can't land after a newer one.
    const write = keychainWrites.then(() => invoke('token_set', { api: tokenScope(), token: next }));
    keychainWrites = write.catch(() => {});
    return write.then(() => {
      // The latest write succeeding (a save or a delete) settles any earlier failed
      // sign-out; an older write finishing must not clear a newer delete's marker.
      if (gen === keychainGen) markSignoutPending(false);
    });
  }
  if (!isNative) return;
  try {
    if (token) localStorage.setItem(TOKEN_KEY, token);
    else localStorage.removeItem(TOKEN_KEY);
  } catch {}
}

// Absolute URL for an API path, for places that can't go through request(). Never put the
// session token in a URL (it would end up in logs): use a one-use link token instead.
export function apiUrl(path) {
  return API_BASE + '/api' + path;
}

// Click handler for links to authenticated API URLs (downloads, OAuth redirects).
// On the web the cookie covers them. Native opens them in the system browser,
// which has no session, so it trades for a short-lived single-use link token.
export async function openApiLink(event, path, post) {
  if (!isNative) return;
  event.preventDefault();
  const { token } = await post('/auth/link-token', { path });
  const url = apiUrl(path) + '?link_token=' + encodeURIComponent(token);
  if (isTauri) {
    // Tauri rejects with a plain string; callers expect an Error.
    await invoke('open_external', { url }).catch((err) => {
      throw err instanceof Error ? err : new Error(String(err));
    });
  }
  else window.location.href = url;
}
