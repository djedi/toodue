import { isNative, sessionToken, setSessionToken, apiUrl } from './native.js';

let onUnauthorized = () => {};

export class OfflineError extends Error {
  constructor(message = 'You are offline') {
    super(message);
    this.name = 'OfflineError';
  }
}

export function isOfflineError(err) {
  return err instanceof OfflineError || err?.name === 'OfflineError';
}

export function setUnauthorizedHandler(fn) {
  onUnauthorized = fn;
}

export async function request(method, path, body) {
  const opts = { method, headers: {} };
  const token = sessionToken();
  if (isNative) {
    opts.headers['X-TooDue-Client'] = 'native';
    if (token) opts.headers['Authorization'] = 'Bearer ' + token;
  }
  if (body !== undefined) {
    if (body instanceof FormData) {
      opts.body = body;
    } else {
      opts.headers['Content-Type'] = 'application/json';
      opts.body = JSON.stringify(body);
    }
  }
  let res;
  try {
    res = await fetch(apiUrl(path), opts);
  } catch (err) {
    if (typeof navigator === 'undefined' || navigator.onLine === false || err instanceof TypeError) {
      throw new OfflineError();
    }
    throw err;
  }
  if (res.status === 401) {
    // A stale request finishing after a fresh sign-in mustn't log the user out.
    if (token !== sessionToken()) throw new Error('Not signed in');
    // Only a rejected token is forgotten: a request sent without one (say the Keychain
    // couldn't be read) mustn't delete a stored sign-in.
    if (token) setSessionToken(null)?.catch?.((err) => console.error(err));
    onUnauthorized();
    throw new Error('Not signed in');
  }
  if (!res.ok) {
    let msg = 'Something went wrong';
    try {
      msg = (await res.json()).error || msg;
    } catch {}
    const err = new Error(msg);
    err.status = res.status;
    throw err;
  }
  const ct = res.headers.get('content-type') || '';
  if (!ct.includes('application/json')) return res.text();
  const json = await res.json();
  // Native sign-in responses carry the session token alongside the user.
  if (isNative && json && typeof json === 'object' && typeof json.session_token === 'string') {
    const token = json.session_token;
    delete json.session_token;
    try {
      await setSessionToken(token);
    } catch (err) {
      console.error(err);
      // Don't report a sign-in the app can't keep: forget it now, then end that
      // session on the server (best effort, and never left hanging).
      setSessionToken(null)?.catch?.(() => {});
      const abort = new AbortController();
      const timer = setTimeout(() => abort.abort(), 5000);
      await fetch(apiUrl('/auth/logout'), {
        method: 'POST',
        headers: { 'X-TooDue-Client': 'native', Authorization: 'Bearer ' + token },
        signal: abort.signal
      })
        .catch(() => {})
        .finally(() => clearTimeout(timer));
      throw new Error(
        path === '/auth/register'
          ? 'Your account was created, but your sign-in could not be saved to the Keychain. Log in to continue.'
          : 'Could not save your sign-in to the Keychain. Please try again.'
      );
    }
  }
  return json;
}

export const api = {
  get: (p) => request('GET', p),
  post: (p, b) => request('POST', p, b),
  patch: (p, b) => request('PATCH', p, b),
  del: (p) => request('DELETE', p)
};
