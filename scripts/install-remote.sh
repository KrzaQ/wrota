#!/bin/sh
# Builds and installs the committed version of wr on another machine.
#
# Usage: scripts/install-remote.sh COMMAND...
# COMMAND must run a POSIX shell there that reads a script from stdin:
#   scripts/install-remote.sh ssh somehost sh -s
#
# The other machine needs only cargo and a C compiler. It does not need access
# to this repository. The archive travels as base64, because some shells on the
# way, such as PowerShell, change binary data.
set -eu

if [ $# -eq 0 ]; then
    echo "Usage: $0 COMMAND..." >&2
    exit 2
fi
cd "$(dirname "$0")/.."

{
    cat <<'REMOTE'
set -eu
PATH="$HOME/.cargo/bin:$PATH"
src=$(mktemp -d)
trap 'rm -rf "$src"' EXIT
base64 -d > "$src/wrota.tgz" <<'ARCHIVE'
REMOTE
    git archive --format=tar.gz HEAD | base64
    cat <<'REMOTE'
ARCHIVE
mkdir "$src/wrota"
tar -xzf "$src/wrota.tgz" -C "$src/wrota"
cargo install --locked --force --path "$src/wrota" < /dev/null
[ -e "${XDG_CONFIG_HOME:-$HOME/.config}/wrota/config.toml" ] ||
    echo "No config on this machine yet. Run wr there to see an example."
REMOTE
} | "$@"
