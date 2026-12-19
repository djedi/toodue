import test from 'node:test';
import assert from 'node:assert/strict';
import { webcrypto } from 'node:crypto';
import { beginContentStartup, loadContentUpdate, markContentStartupHealthy } from './content-ota.js';

const defaults = { auth: { welcomeBack: 'Welcome back', createAccount: 'Create your account' }, theme: { brand600: '#0284c7', brand700: '#0369a1' } };
const encoder = new TextEncoder();
const b64url = (bytes) => Buffer.from(bytes).toString('base64url');

async function signedEnvelope(key, sequence, content = defaults) {
  const payload = encoder.encode(JSON.stringify({ schema: 1, app: 'com.toodue.toodue', sequence, content }));
  return JSON.stringify({ payload: b64url(payload), signature: b64url(await webcrypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, key, payload)) });
}

function storage() { const values = new Map(); return { getItem: (k) => values.get(k) ?? null, setItem: (k, v) => values.set(k, v), removeItem: (k) => values.delete(k) }; }

test('a valid envelope signed by another key is rejected',async()=>{
 const key=()=>webcrypto.subtle.generateKey({name:'ECDSA',namedCurve:'P-256'},true,['sign','verify']);
 const body=await signedEnvelope((await key()).privateKey,3);
 const jwk=await webcrypto.subtle.exportKey('jwk',(await key()).publicKey);
 const result=await loadContentUpdate({defaults,jwk,storage:storage(),fetch:async()=>new Response(body)});
 assert.equal(result.sequence,0);
});

test('accepts a valid P-256 signed envelope and caches it', async () => {
  const pair = await webcrypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify']);
  const store = storage();
  const result = await loadContentUpdate({ defaults, jwk: await webcrypto.subtle.exportKey('jwk', pair.publicKey), subtle: webcrypto.subtle, storage: store, fetch: async () => ({ ok: true, text: () => signedEnvelope(pair.privateKey, 1) }) });
  assert.equal(result.content.auth.welcomeBack, 'Welcome back');
  assert.ok(store.getItem('toodue-signed-content'));
});

test('rejects replay and uses the signed cached content offline', async () => {
  const pair = await webcrypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify']);
  const store = storage(); const jwk = await webcrypto.subtle.exportKey('jwk', pair.publicKey);
  const online = await loadContentUpdate({ defaults, jwk, subtle: webcrypto.subtle, storage: store, fetch: async () => ({ ok: true, text: () => signedEnvelope(pair.privateKey, 2) }) });
  assert.equal(online.sequence, 2);
  const offline = await loadContentUpdate({ defaults, jwk, subtle: webcrypto.subtle, storage: store, fetch: async () => { throw new Error('offline'); } });
  assert.equal(offline.sequence, 2);
  const replay = await loadContentUpdate({ defaults, jwk, subtle: webcrypto.subtle, storage: store, fetch: async () => ({ ok: true, text: () => signedEnvelope(pair.privateKey, 2) }) });
  assert.equal(replay.sequence, 2);
});

test('rejects wrong signatures, oversized payloads, and bad envelopes', async () => {
  const pair = await webcrypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify']);
  const store = storage(); const jwk = await webcrypto.subtle.exportKey('jwk', pair.publicKey);
  for (const body of ['{}', JSON.stringify({ payload: 'a'.repeat(70000), signature: 'x' }), await signedEnvelope(pair.privateKey, 1).then((x) => x.replace(/.$/, 'x'))]) {
    const result = await loadContentUpdate({ defaults, jwk, subtle: webcrypto.subtle, storage: store, fetch: async () => ({ ok: true, text: async () => body }) });
    assert.deepEqual(result.content, defaults);
  }
});

test('a startup that did not become healthy rolls back the cached OTA content', () => {
  const store = storage();
  store.setItem('toodue-signed-content', 'signed');
  beginContentStartup(store);
  assert.equal(store.getItem('toodue-signed-content'), 'signed');
  beginContentStartup(store);
  assert.equal(store.getItem('toodue-signed-content'), null);
  markContentStartupHealthy(store);
  assert.equal(store.getItem('toodue-content-starting'), null);
});
