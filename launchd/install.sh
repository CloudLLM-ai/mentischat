#!/bin/bash
# Generate ~/Library/LaunchAgents/com.mentischat.plist for THIS checkout and
# load it. Re-run after moving the repo; the plist's only per-machine value is
# the absolute path to run.sh.
#
# Usage: launchd/install.sh [--no-gateway]
#
# To have the daemon serve the HTTP gateway (web and voice sessions), run it
# with MENTISCHAT_GATEWAY_ADDR, MENTISCHAT_ACCESS_TEAM and MENTISCHAT_ACCESS_AUD
# set in its environment (MENTISCHAT_GATEWAY_LOG_EMAIL=1 also logs callers'
# email addresses): they go into the generated plist only, never into the repo.
# A re-run without them keeps the gateway settings of the installed plist;
# --no-gateway removes them.
#
# The new plist is written beside the installed one, linted, and its gateway
# settings are checked by the binary the service runs (`mentischat
# check-config`) before anything is unloaded. The plist it replaces is kept as
# com.mentischat.plist.last-good, and is loaded again if the new one will not.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
label="com.mentischat"
target="$HOME/Library/LaunchAgents/$label.plist"
backup="$target.last-good"
plist_buddy="${PLIST_BUDDY:-/usr/libexec/PlistBuddy}"
# The settings the plist carries, and the ones that are optional.
required_vars="MENTISCHAT_GATEWAY_ADDR MENTISCHAT_ACCESS_TEAM MENTISCHAT_ACCESS_AUD"
optional_vars="MENTISCHAT_GATEWAY_LOG_EMAIL"

die() {
  echo "install.sh: $*" >&2
  exit 1
}

keep_gateway=1
for arg in "$@"; do
  case "$arg" in
    --no-gateway) keep_gateway=0 ;;
    *) echo "usage: launchd/install.sh [--no-gateway]" >&2; exit 2 ;;
  esac
done

# The gateway settings to install: those in the environment, else the installed
# plist's, else none.
installed_value() {
  [ -f "$target" ] || return 0
  "$plist_buddy" -c "Print :EnvironmentVariables:$1" "$target" 2>/dev/null || true
}

if [ -n "${MENTISCHAT_GATEWAY_ADDR:-}" ]; then
  [ "$keep_gateway" = 1 ] || die "--no-gateway and MENTISCHAT_GATEWAY_ADDR contradict each other"
  source_of="the environment"
  gateway_set=1
elif [ "$keep_gateway" = 1 ] && [ -n "$(installed_value MENTISCHAT_GATEWAY_ADDR)" ]; then
  source_of="the installed plist"
  gateway_set=1
  for var in $required_vars $optional_vars; do
    export "$var=$(installed_value "$var")"
  done
else
  source_of="none"
  gateway_set=0
fi

if [ "$gateway_set" = 1 ] &&
  { [ -z "${MENTISCHAT_ACCESS_TEAM:-}" ] || [ -z "${MENTISCHAT_ACCESS_AUD:-}" ]; }; then
  die "MENTISCHAT_GATEWAY_ADDR needs MENTISCHAT_ACCESS_TEAM and MENTISCHAT_ACCESS_AUD"
fi

xml_escape() {
  printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g'
}

mkdir -p "$(dirname "$target")"
staged="$(mktemp "$target.XXXXXX")"
trap 'rm -f "$staged" "$staged.next"' EXIT

# The generated plist: the template with this checkout's run.sh and, when the
# gateway is on, its settings before the closing </dict>.
sed "s|<string>/Users/[^<]*/launchd/run.sh</string>|<string>$repo/launchd/run.sh</string>|" \
  "$repo/launchd/$label.plist" > "$staged"
if [ "$gateway_set" = 1 ]; then
  block="    <key>EnvironmentVariables</key>
    <dict>
"
  for var in $required_vars $optional_vars; do
    [ -n "${!var:-}" ] || continue
    block="$block        <key>$var</key>
        <string>$(xml_escape "${!var}")</string>
"
  done
  block="$block    </dict>
"
  closing="$(grep -n '^</dict>' "$staged" | tail -1 | cut -d: -f1)"
  {
    head -n "$((closing - 1))" "$staged"
    printf '%s' "$block"
    tail -n "+$closing" "$staged"
  } > "$staged.next"
  mv "$staged.next" "$staged"
fi
chmod 644 "$staged"

plutil -lint "$staged" >/dev/null || die "the new plist is not valid; nothing was changed"

# The settings are checked by the binary the service will run, with only the
# environment the service will have.
# shellcheck source=launchd/binary.sh
. "$repo/launchd/binary.sh"
binary="$(mentischat_binary "$repo")" ||
  die "no mentischat binary to check the settings with. Run 'make install' (preferred) or 'make build', or set MENTISCHAT_BIN; nothing was changed"
check_env=(HOME="$HOME" PATH="$PATH")
if [ "$gateway_set" = 1 ]; then
  for var in $required_vars $optional_vars; do
    [ -z "${!var:-}" ] || check_env+=("$var=${!var}")
  done
fi
if ! checked="$(env -i "${check_env[@]}" "$binary" check-config 2>&1)"; then
  case "$checked" in
    *"unexpected argument"*)
      die "$binary has no check-config; rebuild and reinstall it ('make install'). Nothing was changed" ;;
  esac
  die "the settings were refused: ${checked#mentischat: }. Nothing was changed"
fi

if [ -f "$target" ]; then
  cp -p "$target" "$backup"
fi
mv "$staged" "$target"
trap - EXIT

if launchctl print "gui/$UID/$label" >/dev/null 2>&1; then
  launchctl bootout "gui/$UID/$label" || true
fi
if ! launchctl bootstrap "gui/$UID" "$target"; then
  if [ -f "$backup" ]; then
    cp -p "$backup" "$target"
    launchctl bootstrap "gui/$UID" "$target" || true
    die "launchd would not load the new plist; the previous one is back at $target"
  fi
  die "launchd would not load the new plist"
fi
echo "loaded $label from $target (run.sh: $repo/launchd/run.sh)"
if [ "$gateway_set" = 1 ]; then
  echo "gateway: ${MENTISCHAT_GATEWAY_ADDR} (settings from $source_of)"
else
  echo "gateway: off"
fi
echo "logs: ~/Library/Logs/mentischat.{stdout,stderr}.log"
