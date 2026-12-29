#!/usr/bin/env bash
# Build ColdSteel.app and ColdSteel.dmg from a compiled binary. Run on macOS.
# --release also signs the input CLI in place. Local and CI builds use ad hoc signing.
set -euo pipefail

if [[ $# -ne 3 && ! ( $# -eq 4 && ${4:-} == --release ) ]]; then
  echo "usage: $0 <binary> <version> <output-dir> [--release]" >&2
  exit 2
fi
binary=$1
version=$2
out=$3
here=$(cd "$(dirname "$0")" && pwd)
icons=$here/../../assets/linux
app=$out/ColdSteel.app
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [[ ${4:-} == --release ]]; then
  source "$here/sign.sh"
fi

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 "$binary" "$app/Contents/MacOS/coldsteel"
sed "s/@VERSION@/$version/g" "$here/Info.plist" > "$app/Contents/Info.plist"

iconset=$work/coldsteel.iconset
mkdir "$iconset"
for size in 16 32 128 256 512; do
  cp "$icons/coldsteel-$size.png" "$iconset/icon_${size}x${size}.png"
done
for size in 16 32 128 256; do
  cp "$icons/coldsteel-$((size * 2)).png" "$iconset/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/coldsteel.icns"

if [[ ${4:-} == --release ]]; then
  sign_app
else
  codesign --force --sign - "$app"
fi

stage=$work/dmg
mkdir "$stage"
ditto "$app" "$stage/ColdSteel.app"
ln -s /Applications "$stage/Applications"
# hdiutil sometimes fails with "Resource busy" on CI machines; try again.
for attempt in 1 2 3; do
  if hdiutil create -volname ColdSteel -srcfolder "$stage" -format UDZO -ov "$out/ColdSteel.dmg"; then
    if [[ ${4:-} == --release ]]; then
      sign_dmg "$out/ColdSteel.dmg"
    fi
    exit 0
  fi
  echo "hdiutil attempt $attempt failed" >&2
  sleep 5
done
exit 1
