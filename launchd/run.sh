#!/bin/bash
# mentischat launchd entry point.
#
# launchd does NOT expand environment variables or `~` in plist strings, so
# every user-specific path is resolved here at run time. The only per-machine
# value left in com.mentischat.plist is this script's own absolute path.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
log_dir="$HOME/Library/Logs"
mkdir -p "$log_dir"

cd "$repo"
# launchd's PATH has no Cargo, and an update from the dashboard runs it.
export PATH="$PATH:${CARGO_HOME:-$HOME/.cargo}/bin"
exec >>"$log_dir/mentischat.stdout.log" 2>>"$log_dir/mentischat.stderr.log"

# Fail loudly rather than letting launchd retry a missing file.
# shellcheck source=launchd/binary.sh
. "$repo/launchd/binary.sh"
if candidate="$(mentischat_binary "$repo")"; then
  echo "mentischat: launching $candidate at $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  exec "$candidate"
fi

echo "mentischat: no executable found. Run 'make install' (preferred) or" \
     "'make build', or set MENTISCHAT_BIN to an absolute path." >&2
exit 1
