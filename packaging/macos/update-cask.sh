#!/usr/bin/env bash
# Point the Homebrew cask at a published release.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 <cask.rb> <version> <SHA256SUMS>" >&2
  exit 2
fi
cask=$1
version=$2
sums=$3

if ! [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "$version is not a stable version" >&2
  exit 1
fi

checksum() {
  grep -E "^[0-9a-f]{64}  $1\$" "$sums" | cut -c1-64 || {
    echo "SHA256SUMS has no entry for $1" >&2
    return 1
  }
}
arm=$(checksum coldsteel-macos-aarch64.dmg)
intel=$(checksum coldsteel-macos-x86_64.dmg)

sed -i -E \
  -e "s/^(  version )\"[^\"]*\"/\1\"$version\"/" \
  -e "s/^(  sha256 arm: +)\"[^\"]*\"/\1\"$arm\"/" \
  -e "s/^( +intel: +)\"[0-9a-f]{64}\"/\1\"$intel\"/" "$cask"

# sed succeeds even when it matches nothing.
for want in "version \"$version\"" "\"$arm\"" "\"$intel\""; do
  if ! grep -qF "$want" "$cask"; then
    echo "$cask was not updated: missing $want" >&2
    exit 1
  fi
done
