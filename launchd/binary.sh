# shellcheck shell=bash
# Sourced by run.sh and install.sh: which mentischat binary the service runs.
#
# Prefer the installed binary (`make install`) over the build tree, so a
# `make clean` cannot leave the service pointing at a path that no longer
# exists. `mentischat_binary REPO` prints the path of the first executable
# among $MENTISCHAT_BIN, ~/.cargo/bin/mentischat and REPO/target/release/mentischat,
# and returns 1 when there is none.
mentischat_binary() {
  local repo="$1" candidate
  for candidate in \
    "${MENTISCHAT_BIN:-}" \
    "$HOME/.cargo/bin/mentischat" \
    "$repo/target/release/mentischat"
  do
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}
