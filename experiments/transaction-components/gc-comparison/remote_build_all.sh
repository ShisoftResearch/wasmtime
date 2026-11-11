#!/usr/bin/env bash
# Run explicitly on the prepared server after final GC/native-PMem qualification.
# Takes --freeze, --wasm-tools and a NEW --workspace; never touches baseline files.
set -euo pipefail
all_components_here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$all_components_here/all_components_build.py" build "$@"
