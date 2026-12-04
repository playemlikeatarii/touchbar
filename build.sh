#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
if [[ ${EUID} -eq 0 ]]; then
    echo 'Run the build as your regular user.' >&2
    exit 1
fi
rm -f build-receipt.sha256
for tool in cargo rustc pkg-config python3; do
    command -v "$tool" >/dev/null || { echo "Missing build tool: $tool" >&2; exit 1; }
done
for lib in cairo freetype2 fontconfig libinput librsvg-2.0 libudev; do
    pkg-config --exists "$lib" || { echo "Missing development library: $lib" >&2; exit 1; }
done
python3 -B -m unittest discover -s tests -v
(
    if [[ ! -v CARGO_ENCODED_RUSTFLAGS && ! -v RUSTFLAGS ]]; then
        # Keep local paths out of binaries intended for release.
        export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"$'\x1f'"--remap-path-prefix=$PWD=/neon-core"
    fi
    cd source
    cargo test --locked
    cargo build --release --locked
)
binary=source/target/release/tiny-dfr
[[ $("$binary" --neon-controls-version) == NEON_AUDIO_WIDE_1 ]]
python3 -B install.py check-config "$binary"
sha256sum "$binary" | cut -d ' ' -f 1 > build-receipt.sha256
