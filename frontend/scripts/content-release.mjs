import { readFileSync, writeFileSync, mkdirSync, renameSync, existsSync } from 'node:fs';
import { homedir } from 'node:os';
import { sign, webcrypto } from 'node:crypto';
import assert from 'node:assert/strict';
import { validateContent } from '../src/lib/content-validation.js';
import { CONTENT_URL, verifyEnvelope } from '../src/lib/content-ota.js';
import { fileURLToPath } from 'node:url';
process.chdir(fileURLToPath(new URL('../', import.meta.url)));
const read = p => readFileSync(p, 'utf8');
const jwk = JSON.parse(read('src/lib/content-key.json'));
const content = JSON.parse(read('src/lib/content-defaults.json'));
assert(validateContent(content));
const verify = s => verifyEnvelope(s, jwk, webcrypto.subtle);
const path = 'public/mobile/content.json';
const mode = process.argv[2];
assert(['--check','--sign','--live'].includes(mode));
const prior = existsSync(path) ? await verify(read(path)) : null;
if (mode === '--sign' && JSON.stringify(prior?.content) !== JSON.stringify(content)) {
  const sequence = Date.now();
  assert(sequence > (prior?.sequence || 0));
  const bytes = Buffer.from(JSON.stringify({schema:1,app:'com.toodue.toodue',sequence,content}));
  const signature = sign('sha256',bytes,{key:read(homedir()+'/.config/toodue/content.pem'),dsaEncoding:'ieee-p1363'});
  const envelope = JSON.stringify({payload:bytes.toString('base64url'),signature:signature.toString('base64url')})+'\n';
  await verify(envelope);
  mkdirSync('public/mobile',{recursive:true});
  writeFileSync(path+'.tmp',envelope,{flag:'wx'});
  renameSync(path+'.tmp',path);
}
const local = await verify(read(path));
assert.deepEqual(local.content,content,'Sign the updated content before deploying');
if (mode === '--live') for (const origin of ['capacitor://localhost','https://localhost']) {
  const r = await fetch(CONTENT_URL,{headers:{origin},redirect:'error',signal:AbortSignal.timeout(10000)});
  assert.equal(r.status,200);
  assert.equal(r.headers.get('access-control-allow-origin'),origin);
  assert.deepEqual(await verify(await r.text()),local);
}
console.log(mode,'verified signed content',local.sequence);
