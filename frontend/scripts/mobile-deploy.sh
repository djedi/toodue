#!/bin/bash
# Run on the release Mac against the previous production revision.
set -euo pipefail
cd "$(dirname "$0")/.."
base=$(git rev-parse --verify "${1:?pass previous production SHA}^{commit}")
shift
git merge-base --is-ancestor "$base" HEAD
[[ -z $(git status --porcelain) ]] || { echo 'Commit the release first.' >&2; exit 2; }
node scripts/content-release.mjs --check
node scripts/content-release.mjs --live
paths=$(git diff --name-only --no-renames "$base" HEAD -- .)
requires_store=false
while IFS= read -r path; do
  case "$path" in
    ''|frontend/src/lib/content-defaults.json|frontend/public/mobile/content.json) ;;
    *) requires_store=true ;;
  esac
done <<< "$paths"
if [[ "$requires_store" == true ]]; then
  echo 'Native changes: store review path.'
  exec ./scripts/store-release.sh "$@"
fi
echo 'No native code change. Verified content will be picked up by compatible installations.'
