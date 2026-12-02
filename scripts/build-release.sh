#!/usr/bin/env bash
# Release build, optimized for the building machine's CPU — unless the
# caller already chose a target CPU via RUSTFLAGS. The same guard appears
# in PKGBUILD (for AUR builds) and flake.nix (for Nix builds).
set -euo pipefail

if [[ ${RUSTFLAGS-} != *target-cpu* ]]; then
    export RUSTFLAGS='-C target-cpu=native'
fi

exec cargo build --release --locked "$@"
