import { mount } from 'svelte';
import './app.css';
import App from './App.svelte';
import { initSessionToken, isMobileNative, isNative, isTauri } from './lib/native.js';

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
initSessionToken().then(() => mount(App, { target: document.getElementById('app') }));
