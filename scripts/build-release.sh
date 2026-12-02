#!/usr/bin/env bash
# Release build, optimized for the building machine's CPU — unless the
# caller has defined RUSTFLAGS, in which case they are in control: even an
# empty RUSTFLAGS may be an intentional opt-out. The same guard appears in
# PKGBUILD (for AUR builds). flake.nix deliberately builds portable instead.
set -euo pipefail

if [[ ! -v RUSTFLAGS ]]; then
    export RUSTFLAGS='-C target-cpu=native'
fi

exec cargo build --release --locked "$@"
