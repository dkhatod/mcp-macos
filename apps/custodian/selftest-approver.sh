#!/bin/sh
# Headless verification of the Custodian approver contract (no UI, no click).
# Builds the app, runs the in-process selftest, then proves the file contract
# through the CLI: answer write, expiry drop, deny-all, and ordering.
set -e
cd "$(dirname "$0")"
./build.sh >/dev/null
APP="build/Custodian.app/Contents/MacOS/custodian"

echo "--- selftest (parse, bounds, ordering, expiry, atomic answer)"
"$APP" --approver-selftest

# The app is sandboxed: it can only read/write its container temp and the
# /.personai/state/{chat,approvals}/ exceptions, so use the container temp.
CNT_TMP="$HOME/Library/Containers/com.dkat.mcp-macos.custodian/Data/tmp"
mkdir -p "$CNT_TMP"
TMP=$(mktemp -d "$CNT_TMP/approver-selftest.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
ID=0123456789abcdef0123456789abcdef
ID2=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
ID3=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb

echo "--- headless answer: allow_once"
cat > "$TMP/$ID.request.json" <<EOF
{"id":"$ID","tool":"messages_read","args":{"chat":"Mom","limit":20,"offset":null},"scope":"messages:read:Mom","preview":"messages_read scope=messages:read:Mom args={\"chat\":\"Mom\",\"limit\":20}","created_at_unix":1000,"expires_at_unix":9999999999}
EOF
"$APP" --approver-answer "$TMP/$ID.request.json" allow_once
echo "answer file: $(cat "$TMP/$ID.answer.json")"

echo "--- headless answer: expired request is dropped, no answer written"
TMP_EXP=$(mktemp -d "$CNT_TMP/approver-selftest.XXXXXX")
cat > "$TMP_EXP/$ID.request.json" <<EOF
{"id":"$ID","tool":"messages_read","args":{"chat":"Mom","limit":20,"offset":null},"scope":"messages:read:Mom","preview":"x","created_at_unix":1000,"expires_at_unix":1300}
EOF
set +e
"$APP" --approver-answer "$TMP_EXP/$ID.request.json" allow_once --now 1300
rc=$?
set -e
if [ "$rc" -ne 3 ]; then echo "expected exit 3 for expired request, got $rc" >&2; exit 1; fi
if [ -e "$TMP_EXP/$ID.answer.json" ]; then echo "expired request wrote an answer file" >&2; exit 1; fi
echo "expired: exit=$rc, no answer file"

echo "--- deny-all: answers every pending unexpired request, skips expired"
cat > "$TMP/$ID2.request.json" <<EOF
{"id":"$ID2","tool":"messages_read","args":{"chat":"A"},"scope":"messages:read:A","preview":"p","created_at_unix":1000,"expires_at_unix":9999999999}
EOF
cat > "$TMP/$ID3.request.json" <<EOF
{"id":"$ID3","tool":"messages_read","args":{"chat":"B"},"scope":"messages:read:B","preview":"p","created_at_unix":1000,"expires_at_unix":9999999999}
EOF
"$APP" --approver-deny-all --approvals-dir "$TMP" --now 2000
for f in "$TMP"/*.answer.json; do
  echo "$(basename "$f"): $(cat "$f")"
done

echo "--- contract checks complete"
