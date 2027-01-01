#!/bin/sh
# Remove the mcp-macos custodian LaunchAgent and its .app. Safe to re-run.
#
#   uninstall.sh           bootout both jobs (snapshot + approver), remove their
#                          plists and ~/Applications/Custodian.app
#   uninstall.sh --revoke  also delete the sandbox container, which deletes the
#                          security-scoped bookmark = the folder grant
#   uninstall.sh --purge   also delete ~/.personai/state/chat (mirror.db,
#                          mirror.json, run.json, allow.json, custodian.lock,
#                          approver.paused)
#
# The mirror is left in place unless --purge is given, so reinstalling keeps
# the agent's data; --revoke is what makes the custodian lose access to
# ~/Library/Messages.
set -e

LABEL=com.dkat.mcp-macos.custodian
APPROVER_LABEL=com.dkat.mcp-macos.custodian.approver
APP_DST="$HOME/Applications/Custodian.app"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
APPROVER_PLIST_DST="$HOME/Library/LaunchAgents/$APPROVER_LABEL.plist"
STATE_DIR="$HOME/.personai/state/chat"
CONTAINER="$HOME/Library/Containers/$LABEL"
UID_NUM=$(id -u)

REVOKE=0
PURGE=0
for arg in "$@"; do
  case "$arg" in
    --revoke) REVOKE=1 ;;
    --purge) PURGE=1 ;;
    -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
    *) echo "usage: uninstall.sh [--revoke] [--purge]" >&2; exit 64 ;;
  esac
done

# 1. Stop both jobs. Ignore "not loaded" so re-runs are quiet.
launchctl bootout "gui/$UID_NUM/$LABEL" 2>/dev/null || true
launchctl bootout "gui/$UID_NUM/$APPROVER_LABEL" 2>/dev/null || true

# 2. Remove the plists and the bundle.
rm -f "$PLIST_DST" "$APPROVER_PLIST_DST"
rm -rf "$APP_DST"

# 3. Optionally revoke the grant: the bookmark lives in the container's
#    defaults, so the container is the grant. Removing it restores the
#    no-grant state (next install needs --choose again).
if [ "$REVOKE" = 1 ]; then
  rm -rf "$CONTAINER"
  echo "revoked: removed $CONTAINER (bookmark/folder grant deleted)"
fi

# 4. Optionally delete the mirror and its config.
if [ "$PURGE" = 1 ]; then
  rm -rf "$STATE_DIR"
  echo "purged: removed $STATE_DIR"
fi

echo "uninstalled: jobs booted out; removed $PLIST_DST $APPROVER_PLIST_DST and $APP_DST"
