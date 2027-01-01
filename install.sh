#!/bin/sh
# One-command setup for mcp-macos on a clean Mac. Safe to re-run.
#
# Default (grant-scoped): check prerequisites, build release binaries, create
# the local signing identity, install + start the mcp-macosd LaunchAgent,
# install + start Custodian.app and open its folder picker so you grant
# ~/Library/Messages in one click, point Messages reads at the mirror in
# ~/.personai/state/mcp-macos.json (merged, never clobbered), install the
# stdio proxy at ~/.local/bin/mcp-macos, then print the copy-paste MCP client
# config with resolved absolute paths and a one-line verify command.
#
#   ./install.sh                 grant-scoped install (recommended)
#   ./install.sh --simple        zero-ceremony: binary only, terminal is the
#                                grant holder (same as cargo install + 1 block)
#   ./install.sh --skip-daemon   no mcp-macosd / signing identity
#   ./install.sh --skip-custodian  no Custodian.app, no mirror config
#   ./install.sh --no-picker     install custodian, do not open the picker
#   ./install.sh --no-build      reuse target/release binaries
#   ./install.sh --uninstall [--revoke] [--purge]   remove what this installed
#
# No sudo anywhere. Nothing here publishes, pushes or tags.
set -e
cd "$(dirname "$0")"
REPO_ROOT=$(pwd)

DO_DAEMON=1
DO_CUSTODIAN=1
DO_PICKER=1
DO_BUILD=1
DO_UNINSTALL=0
REVOKE=0
PURGE=0

usage() {
  sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'
}

for arg in "$@"; do
  case "$arg" in
    --simple) DO_DAEMON=0; DO_CUSTODIAN=0 ;;
    --skip-daemon) DO_DAEMON=0 ;;
    --skip-custodian) DO_CUSTODIAN=0 ;;
    --no-picker) DO_PICKER=0 ;;
    --no-build) DO_BUILD=0 ;;
    --uninstall) DO_UNINSTALL=1 ;;
    --revoke) REVOKE=1 ;;
    --purge) PURGE=1 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "install.sh: unknown option '$arg' (try --help)" >&2; exit 64 ;;
  esac
done

fail() { echo "install.sh: $*" >&2; exit 1; }

UID_NUM=$(id -u)
STATE_DIR="$HOME/.personai/state"
BIN_DIR="${MCP_MACOS_BIN_DIR:-$HOME/.local/bin}"
BIN="$BIN_DIR/mcp-macos"
DAEMON_LABEL=com.dkat.mcp-macosd
DAEMON_APP="$HOME/Applications/mcp-macosd.app"
DAEMON_PLIST="$HOME/Library/LaunchAgents/$DAEMON_LABEL.plist"
CUSTODIAN_APP="$HOME/Applications/Custodian.app"
CUSTODIAN_BIN="$CUSTODIAN_APP/Contents/MacOS/custodian"
CUSTODIAN_UNINSTALL="$REPO_ROOT/apps/custodian/uninstall.sh"
CONFIG="$STATE_DIR/mcp-macos.json"
MIRROR="$STATE_DIR/chat/mirror.db"

# --- uninstall ---------------------------------------------------------------
if [ "$DO_UNINSTALL" = 1 ]; then
  echo "== removing mcp-macosd"
  launchctl bootout "gui/$UID_NUM/$DAEMON_LABEL" 2>/dev/null || true
  rm -f "$DAEMON_PLIST"
  rm -rf "$DAEMON_APP"
  if [ -x "$CUSTODIAN_UNINSTALL" ]; then
    echo "== removing Custodian.app"
    CUST_ARGS=""
    [ "$REVOKE" = 1 ] && CUST_ARGS="$CUST_ARGS --revoke"
    [ "$PURGE" = 1 ] && CUST_ARGS="$CUST_ARGS --purge"
    # shellcheck disable=SC2086
    sh "$CUSTODIAN_UNINSTALL" $CUST_ARGS
  fi
  rm -f "$BIN"
  if [ "$PURGE" = 1 ]; then
    rm -f "$CONFIG"
    echo "purged: removed $CONFIG and the custodian mirror state"
  else
    echo "kept: $CONFIG, $MIRROR and the local signing keychain"
  fi
  echo
  echo "uninstalled. The local signing identity (optional to remove):"
  echo "  security delete-keychain ~/Library/Keychains/mcp-macos-signing.keychain-db"
  exit 0
fi

# --- prerequisites -----------------------------------------------------------
[ "$(uname -s)" = "Darwin" ] || fail "mcp-macos runs on macOS only (found $(uname -s))"
MACOS_VER=$(sw_vers -productVersion 2>/dev/null || echo 0)
MACOS_MAJOR=${MACOS_VER%%.*}
if [ "$DO_CUSTODIAN" = 1 ]; then
  [ "$MACOS_MAJOR" -ge 14 ] || fail "macOS 14 (Sonoma) or later required for Custodian.app (found $MACOS_VER); re-run with --skip-custodian on macOS 13"
else
  [ "$MACOS_MAJOR" -ge 13 ] || fail "macOS 13 (Ventura) or later required (found $MACOS_VER)"
fi

command -v cargo >/dev/null 2>&1 || fail "cargo not found — install Rust from https://rustup.rs, then re-run ./install.sh"
command -v git >/dev/null 2>&1 || fail "git not found — run xcode-select --install, then re-run ./install.sh"
[ -f "$REPO_ROOT/Cargo.toml" ] || fail "run this from a checkout of the mcp-macos repo (Cargo.toml missing)"

NEED_TOOLS="cc"
if [ "$DO_DAEMON" = 1 ]; then NEED_TOOLS="$NEED_TOOLS codesign"; fi
if [ "$DO_CUSTODIAN" = 1 ]; then NEED_TOOLS="$NEED_TOOLS swiftc openssl python3"; fi
for tool in $NEED_TOOLS; do
  command -v "$tool" >/dev/null 2>&1 || fail "missing '$tool' — install Xcode Command Line Tools: xcode-select --install, then re-run ./install.sh"
done

# personai-core is a local path dependency (../personai-core) until published.
CORE_DIR="$REPO_ROOT/../personai-core"
if [ ! -f "$CORE_DIR/Cargo.toml" ]; then
  echo "== fetching sibling personai-core (local path dependency, not on crates.io yet)"
  git clone --depth 1 https://github.com/dkhatod/personai-core.git "$CORE_DIR" \
    || fail "could not clone personai-core into $CORE_DIR — clone https://github.com/dkhatod/personai-core next to this repo and re-run"
fi

# --- build -------------------------------------------------------------------
if [ "$DO_BUILD" = 1 ]; then
  echo "== building release binaries"
  if [ "$DO_DAEMON" = 1 ]; then
    cargo build --release --bin mcp-macos --bin mcp-macosd
  else
    cargo build --release --bin mcp-macos
  fi
fi
[ -x "$REPO_ROOT/target/release/mcp-macos" ] || fail "missing target/release/mcp-macos (drop --no-build or run cargo build --release)"

# --- install the stdio binary on PATH ---------------------------------------
mkdir -p "$BIN_DIR"
install -m 0755 "$REPO_ROOT/target/release/mcp-macos" "$BIN"
echo "== installed $BIN"

if [ "$DO_DAEMON" = 1 ]; then
  echo "== creating the local signing identity (idempotent)"
  sh "$REPO_ROOT/packaging/make-signing-cert.sh"
fi

# --- custodian: folder grant + mirror ---------------------------------------
custodian_status_json() {
  [ -x "$CUSTODIAN_BIN" ] || return 1
  "$CUSTODIAN_BIN" --status 2>/dev/null || true
}

custodian_grant_ok() {
  custodian_status_json | python3 -c 'import json,sys
try:
    d = json.load(sys.stdin)
except Exception:
    sys.exit(1)
sys.exit(0 if d.get("grant") == "ok" else 1)' 2>/dev/null
}

if [ "$DO_CUSTODIAN" = 1 ]; then
  echo "== installing Custodian.app (Messages mirror, no Full Disk Access)"
  sh "$REPO_ROOT/apps/custodian/install.sh"

  if custodian_grant_ok; then
    echo "== folder grant already works — skipping the picker"
  elif [ "$DO_PICKER" = 0 ]; then
    echo "== folder grant missing; grant it with one click:"
    echo "   open -a \"$CUSTODIAN_APP\" --args --choose"
  else
    echo "== opening the folder picker: choose ~/Library/Messages, then click Grant"
    open -a "$CUSTODIAN_APP" --args --choose
    granted=0
    i=0
    while [ "$i" -lt 600 ]; do
      if custodian_grant_ok; then granted=1; break; fi
      # The panel exited (cancelled or failed) and still no grant: stop waiting.
      if [ "$i" -ge 4 ] && ! pgrep -f "custodian.*--choose" >/dev/null 2>&1; then
        if custodian_grant_ok; then granted=1; fi
        break
      fi
      sleep 1
      i=$((i + 1))
    done
    if [ "$granted" = 1 ]; then
      echo "== folder grant acquired"
    else
      echo "warning: no folder grant yet — run: open -a \"$CUSTODIAN_APP\" --args --choose" >&2
    fi
  fi

  if custodian_grant_ok; then
    echo "== taking the first snapshot (copying chat.db into the mirror)"
    "$CUSTODIAN_BIN" --snapshot >/dev/null || echo "warning: snapshot failed — run: \"$CUSTODIAN_BIN\" --snapshot" >&2
  fi

  # Point Messages reads at the mirror. Merge: keep every existing key and
  # every user value, only fill messages.chat_db when it is absent or blank.
  mkdir -p "$STATE_DIR"
  chmod 700 "$STATE_DIR"
  python3 - "$CONFIG" "$MIRROR" <<'PY'
import json, os, sys
path, mirror = sys.argv[1], sys.argv[2]
data = {}
if os.path.exists(path):
    raw = open(path, encoding="utf-8").read().strip()
    if raw:
        try:
            data = json.loads(raw)
        except Exception as e:
            sys.exit(f"install.sh: {path} is not valid JSON ({e}) — fix or remove it and re-run")
if not isinstance(data, dict):
    sys.exit(f"install.sh: {path} must contain a JSON object — fix or remove it and re-run")
msgs = data.get("messages")
if not isinstance(msgs, dict):
    msgs = {}
existing = msgs.get("chat_db")
if isinstance(existing, str) and existing.strip():
    print(f"== kept existing messages.chat_db in {path}: {existing}")
else:
    msgs["chat_db"] = mirror
    data["messages"] = msgs
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=2)
        f.write("\n")
    os.chmod(tmp, 0o600)
    os.replace(tmp, path)
    print(f"== wrote messages.chat_db = {mirror} into {path}")
PY
fi

# --- daemon (reads the config above at startup) -----------------------------
if [ "$DO_DAEMON" = 1 ]; then
  echo "== installing + starting the mcp-macosd LaunchAgent"
  sh "$REPO_ROOT/packaging/install-daemon.sh"
  [ -S "$STATE_DIR/mcp-macos.sock" ] || fail "daemon socket $STATE_DIR/mcp-macos.sock missing — see ~/Library/Logs/mcp-macosd.err.log"
fi

# --- verify: real MCP handshake through the installed binary ----------------
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
if [ "$DO_DAEMON" = 1 ]; then
  set -- --daemon --state-dir "$STATE_DIR"
else
  set -- --state-dir "$TMP/fresh-state"
fi
# The launchd socket node can exist a moment before the daemon accepts on it,
# so retry the handshake instead of failing on the first connect.
attempt=0
while [ "$attempt" -lt 30 ]; do
  printf '%s\n' \
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"install-verify","version":"0"}}}' \
    '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
    | "$BIN" "$@" > "$TMP/handshake.ndjson" 2>"$TMP/handshake.err" || true
  if grep -q '"serverInfo"' "$TMP/handshake.ndjson"; then break; fi
  attempt=$((attempt + 1))
  sleep 1
done
if ! grep -q '"serverInfo"' "$TMP/handshake.ndjson"; then
  fail "MCP handshake failed after 30s ($BIN $*) — check $HOME/Library/Logs/mcp-macosd.err.log: $(head -1 "$TMP/handshake.err" 2>/dev/null)"
fi
grep -q '"permissions_check"' "$TMP/handshake.ndjson" || fail "MCP handshake returned no tools/list"
echo "== MCP handshake OK ($(grep -o '"serverInfo":{[^}]*}' "$TMP/handshake.ndjson" | head -1))"

# --- status summary ----------------------------------------------------------
if [ "$DO_DAEMON" = 1 ]; then
  echo "== daemon socket $STATE_DIR/mcp-macos.sock (mode $(stat -f '%Lp' "$STATE_DIR/mcp-macos.sock"))"
fi
if [ "$DO_CUSTODIAN" = 1 ]; then
  echo "== custodian status"
  custodian_status_json | python3 -c 'import json,sys
try:
    d = json.load(sys.stdin)
except Exception:
    print("  (status unreadable)"); raise SystemExit(0)
print("  healthy=%s grant=%s rows=%s data_as_of=%s" % (
    str(d.get("healthy")).lower(), d.get("grant"), d.get("rows"),
    d.get("data_as_of") or "none"))
for p in d.get("problems") or []:
    print("  pending: %s" % p)'
fi

# --- print the exact client config with resolved absolute paths -------------
if [ "$DO_DAEMON" = 1 ]; then
  CLIENT_ARGS="\"--daemon\", \"--state-dir\", \"$STATE_DIR\""
else
  CLIENT_ARGS="\"--state-dir\", \"$STATE_DIR\""
fi
VERIFY_CMD="printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2026-07-28\",\"capabilities\":{},\"clientInfo\":{\"name\":\"verify\",\"version\":\"0\"}}}' | $BIN $([ "$DO_DAEMON" = 1 ] && echo "--daemon --state-dir $STATE_DIR" || echo "--state-dir $STATE_DIR") | grep -o '\"serverInfo\":{[^}]*}'"

cat <<EOF

== done$([ "$DO_DAEMON" = 1 ] && echo " (grant-scoped: the daemon holds the permissions, your terminal holds none)" || echo " (simple: your terminal is the grant holder)")

MCP client config — pi (~/.pi/agent/mcp.json), Oh My Pi (~/.omp/agent/mcp.json),
Cursor/Windsurf (~/.cursor/mcp.json) all take the same block:

{
  "mcpServers": {
    "mcp-macos": {
      "command": "$BIN",
      "args": [$CLIENT_ARGS]
    }
  }
}

pi:          pi mcp add mcp-macos -- $BIN $([ "$DO_DAEMON" = 1 ] && echo "--daemon --state-dir $STATE_DIR" || echo "--state-dir $STATE_DIR")
Claude Code: claude mcp add mcp-macos -- $BIN $([ "$DO_DAEMON" = 1 ] && echo "--daemon --state-dir $STATE_DIR" || echo "--state-dir $STATE_DIR")

Restart the MCP client (servers mount at session start), then verify:
  $VERIFY_CMD
EOF

if [ "$DO_DAEMON" = 1 ]; then
  cat <<EOF

The first mail/calendar/messages tool call makes macOS ask you to allow
"mcp-macosd" to control the app — that grant belongs to the daemon bundle,
not to your terminal. Approve each app once.
EOF
else
  cat <<EOF

The first mail/calendar tool call makes macOS ask you to allow your terminal
to control Mail/Calendar — the terminal is the grant holder in this mode.
Messages reads the live chat.db here, which needs Full Disk Access; run
./install.sh without --simple for the no-FDA mirror instead.
EOF
fi

if ! echo ":$PATH:" | grep -qF ":$BIN_DIR:"; then
  cat <<EOF

note: $BIN_DIR is not on your PATH. The client blocks above use the absolute
path, so nothing breaks; to also type `mcp-macos`:
  export PATH="$BIN_DIR:\$PATH"
EOF
fi
