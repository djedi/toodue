import { validateContent } from './content-validation.js';

export const CONTENT_URL = 'https://app.toodue.com/api/mobile/content.json';
const CACHE_KEY = 'toodue-signed-content';
const HIGH_WATER_KEY = 'toodue-content-sequence';
const STARTUP_KEY = 'toodue-content-starting';
const MAX_BYTES = 64 * 1024;

function decodeBase64url(value) {
  if (typeof value !== 'string' || !/^[A-Za-z0-9_-]+$/.test(value) || value.includes('=')) throw new Error('invalid base64url');
  const padded = value.replace(/-/g, '+').replace(/_/g, '/').padEnd(Math.ceil(value.length / 4) * 4, '=');
  const binary = atob(padded);
  return Uint8Array.from(binary, (c) => c.charCodeAt(0));
}

function parseEnvelope(text) {
  if (typeof text !== 'string' || text.length > MAX_BYTES) throw new Error('content response too large');
  const envelope = JSON.parse(text);
  if (!envelope || Object.getPrototypeOf(envelope) !== Object.prototype || Object.keys(envelope).length !== 2) throw new Error('invalid envelope');
  const payload = decodeBase64url(envelope.payload);
  const signature = decodeBase64url(envelope.signature);
  if (payload.byteLength > MAX_BYTES || signature.byteLength !== 64) throw new Error('invalid envelope size');
  return { envelope, payload, signature };
}

export async function verifyEnvelope(text, jwk, subtle) {
  const { envelope, payload, signature } = parseEnvelope(text);
  const key = await subtle.importKey('jwk', jwk, { name: 'ECDSA', namedCurve: 'P-256' }, false, ['verify']);
  if (!(await subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, key, signature, payload))) throw new Error('signature failed');
  const decoded = JSON.parse(new TextDecoder().decode(payload));
  if (!decoded || Object.getPrototypeOf(decoded) !== Object.prototype || Object.keys(decoded).length !== 4 || decoded.schema !== 1 || decoded.app !== 'com.toodue.toodue' || !Number.isSafeInteger(decoded.sequence) || decoded.sequence <= 0 || !validateContent(decoded.content)) throw new Error('invalid payload');
  return { content: decoded.content, sequence: decoded.sequence, envelope };
}

function readWatermark(storage) { const n = Number(storage.getItem(HIGH_WATER_KEY)); return Number.isSafeInteger(n) && n > 0 ? n : 0; }
async function cached(storage, jwk, subtle) { try { const item = storage.getItem(CACHE_KEY); return item ? await verifyEnvelope(item, jwk, subtle) : null; } catch { storage.removeItem(CACHE_KEY); return null; } }

export async function startupContent(jwk, storage = localStorage) {
  beginContentStartup(storage);
  const prior = await cached(storage, jwk, crypto.subtle);
  return prior && prior.sequence === readWatermark(storage) ? prior.content : null;
}

/** Fetches only signed, schema-locked presentation data; defaults remain authoritative. */
export async function loadContentUpdate({ defaults, jwk, subtle = crypto.subtle, storage = localStorage, fetch: request = fetch }) {
  const prior = await cached(storage, jwk, subtle);
  try {
    const response = await request(CONTENT_URL, { cache: 'no-store', credentials: 'omit', signal: AbortSignal.timeout(5000) });
    if (!response.ok || Number(response.headers?.get?.('content-length') || 0) > MAX_BYTES) throw new Error('content request failed');
    const verified = await verifyEnvelope(await response.text(), jwk, subtle);
    if (verified.sequence <= readWatermark(storage)) throw new Error('replay');
    storage.setItem(CACHE_KEY, JSON.stringify(verified.envelope));
    storage.setItem(HIGH_WATER_KEY, String(verified.sequence));
    return verified;
  } catch {
    return prior || { content: defaults, sequence: 0 };
  }
}

export function beginContentStartup(storage = localStorage) {
  if (storage.getItem(STARTUP_KEY)) storage.removeItem(CACHE_KEY); // prior OTA failed before healthy startup
  storage.setItem(STARTUP_KEY, '1');
}
export function markContentStartupHealthy(storage = localStorage) { storage.removeItem(STARTUP_KEY); }
