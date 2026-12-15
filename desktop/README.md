# TooDue for macOS

A [Tauri v2](https://v2.tauri.app) shell around the same Svelte frontend the web
and Capacitor apps use. It builds the frontend in `native` mode, so it talks to
the API at `VITE_API_BASE` with a bearer session token, like the iOS/Android apps.

What it adds on top of the web app:

- **Global quick-add:** `⌘⇧Space` from anywhere opens TooDue's Quick Add.
- **Menu bar icon:** Quick Add Task, Open TooDue, Quit.
- **Keychain:** the session token is stored in the macOS Keychain
  (service `com.toodue.mac`, one item per API server), not in localStorage.
- Closing the window hides it; click the Dock icon to bring it back, ⌘Q quits.
- Attachment downloads and Google Calendar connect open in your default browser.

## Develop

Needs Rust 1.92+ and Node 22+. The app runs on macOS 13.3+ (its WebKit is the oldest
with the CSS features the stylesheet uses: cascade layers and oklch colors). From `desktop/`:

```sh
npm ci --prefix ../frontend
npm ci
npm run dev      # builds the frontend (native mode) and runs a debug app
npm run build:debug   # debug "TooDue Dev.app" (separate storage from the release app)
npm run build    # release TooDue.app + .dmg in src-tauri/target/release/bundle/
```

The API it uses comes from `frontend/.env.native` (production) or
`frontend/.env.native.local` if present. Override for one build with
`VITE_API_BASE=http://localhost:8080 npm run build`.

The backend must allow the `tauri://localhost` origin (in `backend/src/main.rs`).

## Release

Distributing outside your own machine needs an Apple Developer ID certificate for
signing and notarization (`APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD`,
`APPLE_TEAM_ID`); see the Tauri macOS distribution guide.
