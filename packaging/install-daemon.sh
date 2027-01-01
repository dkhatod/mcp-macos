#!/bin/sh
# Install or update the grant-scoped mcp-macos daemon: build mcp-macosd,
# wrap it in ~/Applications/mcp-macosd.app, sign it, render the LaunchAgent
# and bootstrap it. Safe to re-run.
#
# What this buys: the daemon runs under the bundle's own TCC identity
# (com.dkat.mcp-macosd), so Automation grants for Mail/Calendar/Messages
# attach to it — NOT to the terminal. The terminal-side `mcp-macos --daemon`
# proxy only pipes stdio to ~/.personai/state/mcp-macos.sock.
#
# Signing: a certificate-backed identity (default name "mcp-macos local
# signing", override with MCP_MACOS_SIGN_ID) keeps the designated requirement
# stable across rebuilds, so TCC grants survive. Without one the script falls
# back to ad-hoc signing and warns: every rebuild changes the CDHash and any
# grant must be re-approved.
set -e
cd "$(dirname "$0")/.."
REPO_ROOT=$(pwd)

LABEL=com.dkat.mcp-macosd
APP_DST="$HOME/Applications/mcp-macosd.app"
PLIST_SRC="$REPO_ROOT/packaging/launchd/$LABEL.plist"
INFO_SRC="$REPO_ROOT/packaging/Info.plist"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
STATE_DIR="$HOME/.personai/state"
SOCK="$STATE_DIR/mcp-macos.sock"
UID_NUM=$(id -u)
SIGN_ID="${MCP_MACOS_SIGN_ID:-mcp-macos local signing}"
# Dedicated keychain made by packaging/make-signing-cert.sh (optional).
SIGN_KC="$HOME/Library/Keychains/mcp-macos-signing.keychain-db"

[ -f "$PLIST_SRC" ] || { echo "install-daemon: missing $PLIST_SRC" >&2; exit 1; }
[ -f "$INFO_SRC" ] || { echo "install-daemon: missing $INFO_SRC" >&2; exit 1; }

VERSION=$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$REPO_ROOT/Cargo.toml" | head -1)
[ -n "$VERSION" ] || VERSION=0.0.0

# 1. Stop the job if it is already loaded (first install: nothing to stop).
launchctl bootout "gui/$UID_NUM/$LABEL" 2>/dev/null || true

# 2. Build the daemon binary alongside the stdio proxy binary.
cargo build --release --bin mcp-macosd --bin mcp-macos

# 3. Assemble the .app bundle at the canonical path the plist points at.
mkdir -p "$HOME/Applications" "$HOME/Library/Logs"
rm -rf "$APP_DST"
mkdir -p "$APP_DST/Contents/MacOS"
cp "$REPO_ROOT/target/release/mcp-macosd" "$APP_DST/Contents/MacOS/mcp-macosd"
chmod 755 "$APP_DST/Contents/MacOS/mcp-macosd"
sed "s|@VERSION@|$VERSION|g" "$INFO_SRC" > "$APP_DST/Contents/Info.plist"
plutil -lint "$APP_DST/Contents/Info.plist" >/dev/null

# 4. Sign. A certificate-backed identity is what makes TCC grants survive
#    rebuilds (an ad-hoc CDHash changes on every build).
if [ -f "$SIGN_KC" ]; then
  security unlock-keychain -p mcp-macos-signing "$SIGN_KC" 2>/dev/null || true
fi
# Note: no -v — a local self-signed cert reports CSSMERR_TP_NOT_TRUSTED but
# codesign signs with it fine, and TCC matches the csreq leaf hash either way.
if security find-identity -p codesigning 2>/dev/null | grep -qF "$SIGN_ID"; then
  if [ -f "$SIGN_KC" ]; then
    codesign --force --sign "$SIGN_ID" --keychain "$SIGN_KC" --identifier "$LABEL" "$APP_DST"
  else
    codesign --force --sign "$SIGN_ID" --identifier "$LABEL" "$APP_DST"
  fi
  echo "signed $APP_DST with '$SIGN_ID'"
else
  codesign --force --sign - --identifier "$LABEL" "$APP_DST"
  echo "warning: signing identity '$SIGN_ID' not found — ad-hoc signed;" >&2
  echo "warning: macOS treats every rebuild as a new app, so Automation" >&2
  echo "warning: grants must be re-approved after each install." >&2
  echo "warning: run packaging/make-signing-cert.sh once, then reinstall." >&2
fi
codesign -d -r- "$APP_DST" 2>&1 | sed 's/^/  /'

# 5. The state dir (socket + token stores) must exist before launchd creates
#    the socket inside it, and must stay private: 0700 dir, 0600 socket.
mkdir -p "$STATE_DIR"
chmod 700 "$STATE_DIR"

# 6. Render and validate the LaunchAgent plist (@HOME@ -> real home).
mkdir -p "$HOME/Library/LaunchAgents"
sed "s|@HOME@|$HOME|g" "$PLIST_SRC" > "$PLIST_DST"
plutil -lint "$PLIST_DST" >/dev/null
chmod 644 "$PLIST_DST"

# 7. Load the job; retry briefly because bootstrap can fail while a just
#    booted-out job is still tearing down.
i=0
while ! launchctl bootstrap "gui/$UID_NUM" "$PLIST_DST" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -ge 5 ]; then
    echo "install-daemon: launchctl bootstrap failed for $PLIST_DST" >&2
    exit 1
  fi
  sleep 1
done
launchctl enable "gui/$UID_NUM/$LABEL" 2>/dev/null || true

# 8. Wait for the socket to appear (the daemon enumerates Mail folders at
#    startup, so allow for the 30 s JXA timeout in degraded mode).
i=0
while [ ! -S "$SOCK" ]; do
  i=$((i + 1))
  if [ "$i" -ge 80 ]; then
    echo "install-daemon: daemon did not create $SOCK — see $HOME/Library/Logs/mcp-macosd.err.log" >&2
    exit 1
  fi
  sleep 0.5
done

echo "installed $APP_DST"
echo "installed $PLIST_DST"
echo "socket $SOCK (mode $(stat -f '%Lp' "$SOCK"))"
echo
echo "point the MCP client at the proxy instead of the old entry:"
echo "  command: $REPO_ROOT/target/release/mcp-macos   args: [--daemon]"
echo "  (or install it on PATH as mcp-macos and pass --daemon)"
echo
echo "the first mail/calendar/messages tool call will ask macOS to allow"
echo "'mcp-macosd' to control the app — that grant now belongs to the daemon"
echo "bundle, not to your terminal."
