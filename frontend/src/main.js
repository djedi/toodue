import { mount } from 'svelte';
import './app.css';
import App from './App.svelte';
import { initSessionToken, isMobileNative, isNative, isTauri } from './lib/native.js';
import { content, contentDefaults, setContent } from './lib/content.js';
import { startupContent, loadContentUpdate, markContentStartupHealthy } from './lib/content-ota.js';

import { applyDisplaySize, readDisplaySize } from './lib/displaySize.js';

// Apply before mounting, including auth screens and native tablet layouts.
document.documentElement.dataset.native = String(isMobileNative);
if (isTauri) document.documentElement.dataset.desktopApp = '';
applyDisplaySize(readDisplaySize());

// Native shells ship the assets in the app bundle; no service worker needed.
if (import.meta.env.PROD && !isNative) {
  import('virtual:pwa-register').then(({ registerSW }) => registerSW({ immediate: true }));
}

// The macOS app loads its session token from the Keychain before anything reads it.
// (No top-level await: the build still targets iOS 15 Safari.)
async function start() {
  let pinned;
  if (isMobileNative) {

    try {
      // The key is bundled at build time; the update is presentation data only.
      const { default: jwk } = await import('./lib/content-key.json');
      pinned = jwk;
      setContent(await startupContent(jwk) ?? contentDefaults);
    } catch {
      // Missing/unusable OTA material leaves the bundled defaults in place.
    }
  }
  const { theme } = content();
  document.documentElement.style.setProperty('--sky-600', theme.brand600);
  document.documentElement.style.setProperty('--sky-700', theme.brand700);
  await initSessionToken();
  mount(App, { target: document.getElementById('app') });
  if (pinned) setTimeout(() => {
    try {
      markContentStartupHealthy();
      void loadContentUpdate({ defaults: contentDefaults, jwk: pinned }).catch(() => {});
    } catch { /* Storage may be unavailable. */ }
  }, 1500);
}

void start();
