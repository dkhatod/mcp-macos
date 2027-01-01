#!/bin/sh
# Create a stable, local code-signing identity so TCC grants survive rebuilds.
#
# Why: macOS stores a grant against the app's *designated requirement*. An
# ad-hoc signature's requirement is its CDHash, which changes on every build,
# so Automation prompts come back after each install. A certificate-backed
# identity makes the requirement "identifier + certificate leaf", which stays
# the same across rebuilds (TN3127).
#
# The key lives in its own keychain (~/Library/Keychains/mcp-macos-signing.keychain-db)
# so nothing touches your login keychain and no password UI appears. The
# keychain password is fixed and public on purpose: it protects nothing you
# could not already do as this user, and install-daemon.sh needs to unlock it.
set -e

NAME="mcp-macos local signing"
KC="$HOME/Library/Keychains/mcp-macos-signing.keychain-db"
KC_PASS="mcp-macos-signing"

# No -v: a local self-signed cert is never "valid" (CSSMERR_TP_NOT_TRUSTED),
# so -v matches nothing and a re-run would import a duplicate identity with
# the same name — codesign then fails with "ambiguous".
existing=$(security find-identity -p codesigning "$KC" 2>/dev/null | grep -cF "\"$NAME\"" || true)
if [ "$existing" -ge 1 ]; then
  echo "identity '$NAME' already exists in $KC"
  if [ "$existing" -gt 1 ]; then
    echo "warning: $existing identities share the name '$NAME' — codesign reports that" >&2
    echo "warning: as ambiguous. Keep the one your apps were signed with (TCC grants" >&2
    echo "warning: are bound to its leaf hash) and delete the others:" >&2
    security find-identity -p codesigning "$KC" 2>/dev/null | grep -F "\"$NAME\"" \
      | sed "s|^[[:space:]]*[0-9]*) \([0-9A-F]*\) .*|  security delete-identity -Z \1 $KC|" >&2
  fi
  exit 0
fi

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
cat > "$TMP/ext.cnf" <<'EOF'
[req]
distinguished_name = dn
prompt = no
[dn]
CN = mcp-macos local signing
[v3]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
EOF

openssl req -x509 -newkey rsa:2048 -nodes -keyout "$TMP/key.pem" -out "$TMP/cert.pem" \
  -days 3650 -extensions v3 -config "$TMP/ext.cnf" >/dev/null 2>&1
openssl pkcs12 -export -inkey "$TMP/key.pem" -in "$TMP/cert.pem" -out "$TMP/id.p12" \
  -name "$NAME" -passout pass:"$KC_PASS" >/dev/null 2>&1

if [ -f "$KC" ]; then
  security unlock-keychain -p "$KC_PASS" "$KC"
else
  security create-keychain -p "$KC_PASS" "$KC"
  security unlock-keychain -p "$KC_PASS" "$KC"
fi
security import "$TMP/id.p12" -k "$KC" -P "$KC_PASS" -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KC_PASS" "$KC" >/dev/null

# Put the keychain in the user search list so codesign finds the identity by name.
existing=$(security list-keychains -d user | sed 's/^[[:space:]]*//; s/"//g')
# shellcheck disable=SC2086
security list-keychains -d user -s "$KC" $existing

echo "created identity '$NAME' in $KC"
security find-identity -p codesigning "$KC" | sed -n '2,4p'
echo "note: it shows CSSMERR_TP_NOT_TRUSTED (self-signed) — expected and fine for"
echo "local signing; TCC matches the certificate leaf hash. Gatekeeper/spctl will"
echo "reject it as an unnotarized app, which is also expected."
echo "re-run packaging/install-daemon.sh to sign mcp-macosd.app with it"
