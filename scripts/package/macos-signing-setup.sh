#!/usr/bin/env bash
# Imports the Apple signing credentials into a temporary keychain on a GitHub Actions runner
# and exports APPLE_SIGN_IDENTITY, APPLE_SIGNING_KEYCHAIN and APPLE_NOTARY_KEY to later steps.
set -euo pipefail
die() { echo "Error: $*" >&2; exit 1; }
[[ -n "${GITHUB_ENV:-}" && -n "${RUNNER_TEMP:-}" ]] || die "This script runs on GitHub Actions."
[[ "${APPLE_TEAM_ID:-}" =~ ^[A-Z0-9]{10}$ ]] || die "Set the APPLE_TEAM_ID repository variable."
for name in APPLE_CERTIFICATE_P12_BASE64 APPLE_CERTIFICATE_PASSWORD APPLE_NOTARY_KEY_P8_BASE64 APPLE_NOTARY_KEY_ID APPLE_NOTARY_ISSUER_ID; do
    [[ -n "${!name:-}" ]] || die "Missing the $name secret."
done
umask 077
dir=$(mktemp -d "$RUNNER_TEMP/apple-signing.XXXXXX")
# Recorded before anything is imported, so the cleanup step runs even if an import fails.
printf 'APPLE_SIGNING_DIR=%s\n' "$dir" >> "$GITHUB_ENV"
keychain="$dir/signing.keychain-db"
printf '%s' "$APPLE_CERTIFICATE_P12_BASE64" | base64 -D > "$dir/developer-id.p12"
printf '%s' "$APPLE_NOTARY_KEY_P8_BASE64" | base64 -D > "$dir/notary-key.p8"
/usr/bin/openssl pkey -in "$dir/notary-key.p8" -noout >/dev/null
password=$(/usr/bin/openssl rand -hex 32)
security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$password" "$keychain"
security import "$dir/developer-id.p12" -k "$keychain" \
    -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign -T /usr/bin/security
rm -f "$dir/developer-id.p12"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
# codesign finds the private key through the user keychain search list even when
# --keychain picks the certificate, so add ours and keep the runner's own entries.
keychains=("$keychain")
while IFS= read -r existing; do
    existing=${existing#*\"}
    existing=${existing%\"*}
    [[ "$existing" == "$keychain" ]] || keychains+=("$existing")
done < <(security list-keychains -d user)
security list-keychains -d user -s "${keychains[@]}"
identity=$(security find-identity -v -p codesigning "$keychain" |
    awk -v team="($APPLE_TEAM_ID)" '/Developer ID Application:/ && index($0, team) {print $2}')
[[ "$identity" =~ ^[A-Fa-f0-9]{40}$ ]] || die "Expected exactly one Developer ID Application identity for team $APPLE_TEAM_ID."
printf 'APPLE_SIGN_IDENTITY=%s\nAPPLE_SIGNING_KEYCHAIN=%s\nAPPLE_NOTARY_KEY=%s\n' \
    "$identity" "$keychain" "$dir/notary-key.p8" >> "$GITHUB_ENV"
printf 'APPLE_TEAM_ID=%s\nAPPLE_NOTARY_KEY_ID=%s\nAPPLE_NOTARY_ISSUER_ID=%s\n' \
    "$APPLE_TEAM_ID" "$APPLE_NOTARY_KEY_ID" "$APPLE_NOTARY_ISSUER_ID" >> "$GITHUB_ENV"
echo "Developer ID signing for team $APPLE_TEAM_ID is ready."
