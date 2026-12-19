#!/usr/bin/env bash
# Fail-closed TooDue store release orchestrator. It never uploads by default.
set -euo pipefail

ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
FASTLANE_BIN="${FASTLANE_BIN:-fastlane}"
MODE="dry-run"
PLATFORM=""
ANDROID_TRACK=""

usage() {
  cat <<'USAGE'
Usage:
  scripts/store-release.sh --audit [--platform ios|android|both]
  scripts/store-release.sh --release --platform ios|android|both [--android-track internal|production]

Default mode is dry-run. --release is required before any build/upload/submission lane
is invoked. Android never promotes an existing release: --android-track names the only
track to receive the newly built AAB. production is accepted only when explicitly named.
USAGE
}

die() { printf 'ERROR: %s\n' "$*" >&2; exit 2; }

while (($#)); do
  case "$1" in
    --audit) MODE="audit" ;;
    --release) MODE="release" ;;
    --platform) shift; PLATFORM="${1:-}" ;;
    --android-track) shift; ANDROID_TRACK="${1:-}" ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1" ;;
  esac
  shift
done

[[ "$PLATFORM" =~ ^(ios|android|both)$ ]] || die "--platform ios|android|both is required"
if [[ "$MODE" == "release" && ( "$PLATFORM" == "android" || "$PLATFORM" == "both" ) ]]; then
  [[ "$ANDROID_TRACK" =~ ^(internal|production)$ ]] || die "Android release requires --android-track internal|production"
elif [[ -n "$ANDROID_TRACK" ]]; then
  die "--android-track is only valid for an Android release"
fi

version="$(node -p "require('${ROOT}/package.json').version")"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.-]+)?$ ]] || die "package.json version is not a valid release version: $version"

validate_file() { [[ -s "$1" ]] || die "required non-empty file missing: ${1#$ROOT/}"; }
validate_common() {
  validate_file "$ROOT/fastlane/metadata/en-US/release_notes.txt"
  validate_file "$ROOT/fastlane/metadata/android/en-US/changelogs/default.txt"
}
validate_ios() {
  validate_file "$ROOT/ios/App/App/Info.plist"
  local plist_version project_version
  plist_version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$ROOT/ios/App/App/Info.plist")"
  project_version="$(ruby -ne 'puts $1 if /MARKETING_VERSION = ([^;]+);/ && $1' "$ROOT/ios/App/App.xcodeproj/project.pbxproj" | sort -u)"
  [[ "$plist_version" == "$version" ]] || die "iOS Info.plist version ($plist_version) differs from package.json ($version)"
  [[ "$project_version" == "$version" ]] || die "iOS Xcode marketing version ($project_version) differs from package.json ($version)"
}
validate_android() {
  grep -Fq 'applicationId "com.toodue.toodue"' "$ROOT/android/app/build.gradle" || die "Android applicationId is not com.toodue.toodue"
  grep -Fq 'versionName(project.findProperty' "$ROOT/android/app/build.gradle" || die "Android does not derive versionName from release input"
}

validate_common
[[ "$PLATFORM" == "android" ]] || validate_ios
[[ "$PLATFORM" == "ios" ]] || validate_android
printf 'Validated TooDue %s for %s.\n' "$version" "$PLATFORM"

has_env_value() {
  local key="$1" file="$ROOT/fastlane/.env"
  [[ -n "${!key:-}" ]] && return 0
  [[ -f "$file" ]] && grep -Eq "^[[:space:]]*${key}=[^[:space:]#].*" "$file"
}
audit_ios() {
  if ! has_env_value ASC_KEY_ID || ! has_env_value ASC_ISSUER_ID || ! has_env_value ASC_KEY_PATH; then
    printf 'iOS readiness: BLOCKED — ASC_KEY_ID, ASC_ISSUER_ID, and ASC_KEY_PATH must be set in fastlane/.env.\n'
    return
  fi
  printf 'iOS readiness: querying App Store Connect build numbers (read-only).\n'
  (cd "$ROOT" && "$FASTLANE_BIN" ios readiness)
}
audit_android() {
  if ! has_env_value PLAY_JSON_KEY_PATH; then
    printf 'Android readiness: BLOCKED — PLAY_JSON_KEY_PATH must be set in fastlane/.env.\n'
    return
  fi
  printf 'Android readiness: querying Play tracks (read-only).\n'
  (cd "$ROOT" && "$FASTLANE_BIN" android readiness)
}

if [[ "$MODE" == "audit" ]]; then
  [[ "$PLATFORM" == "android" ]] || audit_ios
  [[ "$PLATFORM" == "ios" ]] || audit_android
  exit 0
fi

if [[ "$MODE" == "dry-run" ]]; then
  printf 'DRY RUN: no native build, upload, submission, metadata write, or promotion will occur.\n'
  [[ "$PLATFORM" == "android" ]] || printf 'Would run: TOODUE_RELEASE_CONFIRM=1 %s ios store_release\n' "$FASTLANE_BIN"
  [[ "$PLATFORM" == "ios" ]] || printf 'Would run: TOODUE_RELEASE_CONFIRM=1 %s android store_release track:<internal|production>\n' "$FASTLANE_BIN"
  exit 0
fi

# Explicit release mode only. Each platform is a separate lane; no promotion lane is called.
[[ "$PLATFORM" == "android" ]] || (cd "$ROOT" && TOODUE_RELEASE_CONFIRM=1 "$FASTLANE_BIN" ios store_release)
[[ "$PLATFORM" == "ios" ]] || (cd "$ROOT" && TOODUE_RELEASE_CONFIRM=1 "$FASTLANE_BIN" android store_release track:"$ANDROID_TRACK")
