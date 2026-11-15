#!/bin/sh
# Builds the browser frontends: Hearth into web/pkg, Beacon into web-net/pkg.
#
# Needs the wasm target and a wasm-bindgen CLI of the same version as the
# wasm-bindgen crate in Cargo.lock:
#   rustup target add wasm32-unknown-unknown
#   cargo install wasm-bindgen-cli --version "$(sh scripts/build-web.sh --bindgen-version)"
set -eu
cd "$(dirname "$0")/.."
# cargo install puts the CLI here, which is not always on PATH.
PATH="$HOME/.cargo/bin:$PATH"

version=$(grep -A1 'name = "wasm-bindgen"' Cargo.lock | sed -n 's/^version = "\(.*\)"/\1/p')
if [ "${1:-}" = "--bindgen-version" ]; then
    echo "$version"
    exit 0
fi

if ! command -v wasm-bindgen >/dev/null 2>&1; then
    echo "build-web: wasm-bindgen is not installed. Run:" >&2
    echo "  cargo install wasm-bindgen-cli --version $version" >&2
    exit 1
fi
have=$(wasm-bindgen --version | awk '{print $2}')
if [ "$have" != "$version" ]; then
    echo "build-web: wasm-bindgen CLI is $have but Cargo.lock uses $version. Run:" >&2
    echo "  cargo install wasm-bindgen-cli --version $version" >&2
    exit 1
fi

target_dir=${CARGO_TARGET_DIR:-target}

# build <crate> <folder>: compiles one frontend into <folder>/pkg.
build() {
    crate=$1
    out=$2/pkg
    module=$(echo "$crate" | tr - _)
    cargo build -p "$crate" --release --target wasm32-unknown-unknown
    wasm-bindgen --target web --no-typescript --out-dir "$out" \
        "$target_dir/wasm32-unknown-unknown/release/$module.wasm"
    # Optional: shrink the binary further when binaryen is around.
    if command -v wasm-opt >/dev/null 2>&1; then
        wasm-opt -Os -o "$out/${module}_bg.wasm" "$out/${module}_bg.wasm"
    fi
    ls -l "$out/${module}_bg.wasm" | awk -v f="$out/${module}_bg.wasm" '{printf "build-web: %s is %d KB\n", f, $5 / 1024}'
}

build hearth-web web
build beacon-web web-net
# Beacon is styled by Hearth's design system plus its own net.css.
cp web/style.css web-net/pkg/hearth.css
