# TooDue store release

Use the current Capacitor app in `frontend/`. The release orchestrator is fail-closed: it validates shared marketing version, iOS Xcode/Info.plist version, Android application ID, and non-empty iOS/Android notes before it can call Fastlane.

## Read-only readiness audit

```sh
cd frontend
./scripts/store-release.sh --audit --platform both
```

The audit checks credential configuration without printing secrets. When configured, it queries App Store Connect's latest TestFlight build and every Play track's version codes. A missing credential is reported as a blocker; no build or store write happens.

## Default: dry-run

```sh
cd frontend
./scripts/store-release.sh --platform both
```

This is the default and only prints the separated iOS and Android commands. It performs no native build, upload, metadata write, submission, or promotion.

## Explicit release

```sh
cd frontend
./scripts/store-release.sh --release --platform ios
./scripts/store-release.sh --release --platform android --android-track internal
# Production is only selected when named explicitly:
./scripts/store-release.sh --release --platform android --android-track production
```

`--release` is required. The iOS lane builds, uploads, and submits for App Review with **manual release after approval**. The Android lane builds and uploads only to the exact named track; it never calls the promotion lane or changes store metadata. `both` runs the two platform lanes independently and requires `--android-track`.

Fastlane mutations require `TOODUE_RELEASE_CONFIRM=1`, which the orchestrator sets only in explicit release mode. Do not invoke mutating Fastlane lanes directly.

## Blockers and scope

Required configuration is `frontend/fastlane/.env`, based on `.env.example`: ASC API-key fields for iOS; Play service-account key plus Android upload-key fields for Android. Keep it ignored and never print it. Store queries can still block on account agreements, app-record/API scope, credentials, unavailable signing, version collisions, or store review requirements. This automation does not change signing, create native artifacts in dry-run/audit, accept agreements, or automatically publish/promote an approved build.
