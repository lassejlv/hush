#!/usr/bin/env bash
# Submits a ZIP or DMG to Apple and fails unless the result is Accepted.
set -euo pipefail
artifact=${1:?Usage: macos-notarize.sh /path/to/archive}
for name in APPLE_NOTARY_KEY APPLE_NOTARY_KEY_ID APPLE_NOTARY_ISSUER_ID; do
    [[ -n "${!name:-}" ]] || { echo "Missing notarization credential: $name" >&2; exit 1; }
done
[[ -f "$APPLE_NOTARY_KEY" ]] || { echo "Notarization private key not found." >&2; exit 1; }
auth=(--key "$APPLE_NOTARY_KEY" --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID")
result=$(mktemp)
trap 'rm -f "$result"' EXIT
echo "Notarizing $(basename "$artifact")…"
if ! xcrun notarytool submit "$artifact" "${auth[@]}" --wait --timeout 30m --output-format json > "$result"; then
    cat "$result"
    exit 1
fi
read -r status submission < <(python3 -c 'import json,sys; r=json.load(open(sys.argv[1])); print(r["status"], r["id"])' "$result")
echo "Notarization $submission: $status"
if [[ "$status" != Accepted ]]; then
    xcrun notarytool log "$submission" "${auth[@]}" || true
    exit 1
fi
