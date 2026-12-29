#!/usr/bin/env bash
# Check what actually ships, not the staging directory.
set -euo pipefail
binary=$1
version=$2
mnt=$(mktemp -d)
# Newly created images can still be busy on the macOS runner.
for attempt in 1 2 3; do
  if message=$(LC_ALL=C hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$binary.dmg" 2>&1); then
    break
  else
    status=$?
  fi
  printf '%s\n' "$message" >&2
  if [[ $attempt == 3 || ( $message != *'Resource temporarily unavailable'* && $message != *'Resource busy'* ) ]]; then
    rmdir "$mnt" || true
    exit "$status"
  fi
  sleep "$attempt"
done
trap 'hdiutil detach -force "$mnt"' EXIT
app=$mnt/ColdSteel.app
test -L "$mnt/Applications"
test -s "$app/Contents/Resources/coldsteel.icns"
plutil -lint "$app/Contents/Info.plist"
codesign --verify --strict --verbose=2 "$app"
if [[ ${3:-} == --release ]]; then
  requirement='anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists'
  codesign --verify --strict -R="identifier \"com.coldsteel.app\" and $requirement" "$app"
  codesign --verify --strict -R="identifier \"com.coldsteel.cli\" and $requirement" "$binary"
  xcrun stapler validate "$app"
  spctl --assess --type execute -vv "$app"
  [[ $("$binary" --version) == *"$version"* ]]
fi
out=$("$app/Contents/MacOS/coldsteel" --version)
echo "$out"
[[ "$out" == *"$version"* ]]
"$app/Contents/MacOS/coldsteel" devices
