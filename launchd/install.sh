#!/bin/bash
# Generate ~/Library/LaunchAgents/com.mentischat.plist for THIS checkout and
# load it. Re-run after moving the repo; the plist's only per-machine value is
# the absolute path to run.sh.
#
# To have the daemon serve the HTTP gateway (web and voice sessions), run it
# with MENTISCHAT_GATEWAY_ADDR, MENTISCHAT_ACCESS_TEAM and MENTISCHAT_ACCESS_AUD
# set in its environment: they go into the generated plist only, never into
# the repo. Without them the plist has no gateway, so a plain re-run turns it
# off.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
label="com.mentischat"
target="$HOME/Library/LaunchAgents/$label.plist"

if [ -n "${MENTISCHAT_GATEWAY_ADDR:-}" ] &&
  { [ -z "${MENTISCHAT_ACCESS_TEAM:-}" ] || [ -z "${MENTISCHAT_ACCESS_AUD:-}" ]; }; then
  echo "MENTISCHAT_GATEWAY_ADDR needs MENTISCHAT_ACCESS_TEAM and MENTISCHAT_ACCESS_AUD" >&2
  exit 1
fi

mkdir -p "$(dirname "$target")"
sed "s|<string>/Users/[^<]*/launchd/run.sh</string>|<string>$repo/launchd/run.sh</string>|" \
  "$repo/launchd/$label.plist" > "$target"

if [ -n "${MENTISCHAT_GATEWAY_ADDR:-}" ]; then
  plist_buddy=/usr/libexec/PlistBuddy
  "$plist_buddy" -c "Add :EnvironmentVariables dict" "$target"
  for var in MENTISCHAT_GATEWAY_ADDR MENTISCHAT_ACCESS_TEAM MENTISCHAT_ACCESS_AUD; do
    "$plist_buddy" -c "Add :EnvironmentVariables:$var string ${!var}" "$target"
  done
fi

if launchctl print "gui/$UID/$label" >/dev/null 2>&1; then
  launchctl bootout "gui/$UID/$label" || true
fi
launchctl bootstrap "gui/$UID" "$target"
echo "loaded $label from $target (run.sh: $repo/launchd/run.sh)"
if [ -n "${MENTISCHAT_GATEWAY_ADDR:-}" ]; then
  echo "gateway: ${MENTISCHAT_GATEWAY_ADDR}"
fi
echo "logs: ~/Library/Logs/mentischat.{stdout,stderr}.log"
