#!/usr/bin/env bash
# Build work_server and run the desktop shell with DECEPTICON_DESKTOP_WORK_SERVER set.
set -euo pipefail
repository="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-$repository/target}"
export CARGO_TARGET_DIR="$target_dir"
find "$repository/runtime/quantum-agent/src" -type f -name '*.rs' -exec touch {} +
cargo build --locked --manifest-path "$repository/runtime/quantum-agent/Cargo.toml" --bin work_server
server="$target_dir/debug/work_server"
if [[ ! -x $server ]]; then
  echo "missing $server" >&2
  exit 1
fi
export DECEPTICON_DESKTOP_WORK_SERVER="$(CDPATH= cd -- "$(dirname -- "$server")" && pwd)/$(basename -- "$server")"
echo "DECEPTICON_DESKTOP_WORK_SERVER=$DECEPTICON_DESKTOP_WORK_SERVER"
cd "$repository/clients/desktop"
if [[ ! -f $repository/node_modules/@tauri-apps/cli/tauri.js ]]; then
  npm ci --ignore-scripts --no-audit --no-fund
fi
exec node "$repository/node_modules/@tauri-apps/cli/tauri.js" dev