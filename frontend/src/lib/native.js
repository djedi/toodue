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

// Keychain items are per API server, so a token never goes to a different one.
function tokenScope() {
  return API_BASE || location.origin;
}

export async function initSessionToken() {
  if (!isTauri) return;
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
    tauriToken = token || null;
    return invoke('token_set', { api: tokenScope(), token: tauriToken });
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
  if (isTauri) await invoke('open_external', { url });
  else window.location.href = url;
}
