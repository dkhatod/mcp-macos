#!/bin/sh
# Install or update the mcp-macos custodian: build the .app, copy it to
# ~/Applications/Custodian.app, render the LaunchAgent plist and bootstrap it.
# Safe to re-run. Does not touch the folder grant (the bookmark lives in the
# app's sandbox container, keyed to the bundle id, and survives rebuilds).
set -e
cd "$(dirname "$0")"
REPO_APPS_DIR=$(pwd)

LABEL=com.dkat.mcp-macos.custodian
APP_DST="$HOME/Applications/Custodian.app"
PLIST_SRC="$REPO_APPS_DIR/../../packaging/launchd/$LABEL.plist"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
STATE_DIR="$HOME/.personai/state/chat"
UID_NUM=$(id -u)

[ -f "$PLIST_SRC" ] || { echo "install: missing $PLIST_SRC" >&2; exit 1; }

# 1. Stop the job if it is already loaded (first install: nothing to stop).
launchctl bootout "gui/$UID_NUM/$LABEL" 2>/dev/null || true

# 2. Build (swiftc + ad-hoc codesign with the sandbox entitlements).
./build.sh >/dev/null

# 3. Install the bundle at the canonical path the plist points at.
mkdir -p "$HOME/Applications"
rm -rf "$APP_DST"
cp -R "$REPO_APPS_DIR/build/Custodian.app" "$APP_DST"

# 4. The state dir must exist before the job's first run (mirror, run.json,
#    single-flight lock) and must stay private.
mkdir -p "$STATE_DIR"
chmod 700 "$STATE_DIR"

# 5. Render and validate the plist (@HOME@ -> real home).
mkdir -p "$HOME/Library/LaunchAgents"
sed "s|@HOME@|$HOME|g" "$PLIST_SRC" > "$PLIST_DST"
plutil -lint "$PLIST_DST" >/dev/null
chmod 644 "$PLIST_DST"

# 6. Load the job; retry briefly because bootstrap can fail while a just
#    booted-out job is still tearing down.
i=0
while ! launchctl bootstrap "gui/$UID_NUM" "$PLIST_DST" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -ge 5 ]; then
    echo "install: launchctl bootstrap failed for $PLIST_DST" >&2
    exit 1
  fi
  sleep 1
done
launchctl enable "gui/$UID_NUM/$LABEL" 2>/dev/null || true

# RunAtLoad starts a snapshot immediately; wait for that run to land (it
# rewrites run.json, ~1.3 s for a full copy) so the status below is not a race.
before=$(md5 -q "$STATE_DIR/run.json" 2>/dev/null || echo none)
i=0
while [ "$i" -lt 20 ]; do
  after=$(md5 -q "$STATE_DIR/run.json" 2>/dev/null || echo none)
  [ "$after" != "$before" ] && break
  i=$((i + 1))
  sleep 0.5
done

echo "installed $APP_DST"
echo "installed $PLIST_DST"

# 7. Report honest status. Without a grant this exits 1 and names the fix.
echo
if "$APP_DST/Contents/MacOS/custodian" --status; then
  echo
  echo "grant is in place; the LaunchAgent runs the snapshot on load, on"
  echo "chat.db-wal changes and at least every 300 s."
else
  echo
  echo "next (the one human step): grant ~/Library/Messages to the custodian:"
  echo "  open -a "$APP_DST" --args --choose"
  echo "then re-check:"
  echo "  "$APP_DST/Contents/MacOS/custodian" --status"
fi
