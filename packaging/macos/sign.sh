# Sourced only by bundle.sh --release on a disposable macOS runner.
# Bash 3.2 can return success for a sourced ${var:?} failure with an EXIT trap.
for setting in APPLE_CERT_P12_BASE64 APPLE_CERT_PASSWORD APPLE_NOTARY_KEY_P8 \
               APPLE_DEVELOPER_ID_NAME APPLE_NOTARY_KEY_ID APPLE_NOTARY_ISSUER_ID; do
  if [[ -z ${!setting:-} ]]; then
    echo "Missing release setting: $setting" >&2
    exit 1
  fi
done

keychain=$work/signing.keychain-db
password=$(openssl rand -hex 32)
security create-keychain -p "$password" "$keychain"
trap 'security delete-keychain "$keychain" || echo "Could not delete temporary signing keychain" >&2; rm -rf "$work"' EXIT
security set-keychain-settings -lut 7200 "$keychain"
security unlock-keychain -p "$password" "$keychain"
printf '%s' "$APPLE_CERT_P12_BASE64" | base64 -D > "$work/signing.p12"
printf '%s\n' "$APPLE_NOTARY_KEY_P8" > "$work/AuthKey.p8"
security import "$work/signing.p12" -k "$keychain" -P "$APPLE_CERT_PASSWORD" -T /usr/bin/codesign
rm "$work/signing.p12"
unset APPLE_CERT_P12_BASE64 APPLE_CERT_PASSWORD APPLE_NOTARY_KEY_P8
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
unset password
security list-keychains -d user -s "$keychain" "$HOME/Library/Keychains/login.keychain-db"

sign() {
  codesign --force --timestamp --keychain "$keychain" --sign "$APPLE_DEVELOPER_ID_NAME" "$@"
}

notarize() {
  xcrun notarytool submit "$1" --key "$work/AuthKey.p8" --key-id "$APPLE_NOTARY_KEY_ID" \
    --issuer "$APPLE_NOTARY_ISSUER_ID" --wait --timeout 30m --output-format json > "$work/result.json"
  jq '{id,status,message}' "$work/result.json"
  jq -e '.status == "Accepted"' "$work/result.json" >/dev/null
}

sign_app() {
  sign --options runtime --identifier com.coldsteel.cli "$binary"
  sign --options runtime "$app"
  codesign --verify --strict --verbose=2 "$binary"
  # Submit both executables. Only the app and disk image can carry stapled tickets.
  mkdir "$work/payload"
  ditto "$app" "$work/payload/ColdSteel.app"
  cp "$binary" "$work/payload/coldsteel"
  ditto -c -k --sequesterRsrc "$work/payload" "$work/payload.zip"
  notarize "$work/payload.zip"
  xcrun stapler staple "$app"
}

sign_dmg() {
  local dmg=$1
  sign "$dmg"
  notarize "$dmg"
  xcrun stapler staple "$dmg"
  codesign --verify --strict --verbose=2 "$dmg"
  xcrun stapler validate "$dmg"
  spctl --assess --type open --context context:primary-signature -vv "$dmg"
}
