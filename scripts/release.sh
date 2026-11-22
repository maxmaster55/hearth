#!/bin/sh
# Builds the release tarball install.sh and self-update download, for this
# machine's architecture:
#
#   dist/hearth-linux-<arch>.tar.gz         hearth/ with hearthd, hearth-priv,
#                                           web/, catalog/, the units and the
#                                           install and uninstall scripts
#   dist/hearth-linux-<arch>.tar.gz.sha256  its sha256, as sha256sum prints it
#
# Attach both to a GitHub release whose tag is the workspace version
# (v0.2.0 for 0.2.0); self-update ignores drafts and pre-releases.
# HEARTH_TARGET=aarch64-unknown-linux-gnu builds arm64 on another machine,
# given that target's linker.
set -eu
cd "$(dirname "$0")/.."

target=${HEARTH_TARGET:-}
case ${target:-$(uname -m)} in
    x86_64* | amd64) arch=amd64 ;;
    aarch64* | arm64) arch=arm64 ;;
    *) echo "release: Hearth publishes amd64 and arm64 only" >&2; exit 1 ;;
esac

if [ -n "$target" ]; then
    cargo build --release --locked --target "$target" -p hearthd -p hearth-priv
    built=${CARGO_TARGET_DIR:-target}/$target/release
else
    cargo build --release --locked -p hearthd -p hearth-priv
    built=${CARGO_TARGET_DIR:-target}/release
fi
sh scripts/build-web.sh

stage=dist/stage-$arch
rm -rf "$stage"
mkdir -p "$stage/hearth"
cp "$built/hearthd" "$built/hearth-priv" "$stage/hearth/"
cp -R web catalog "$stage/hearth/"
cp scripts/hearthd.service scripts/hearth-priv.socket scripts/hearth-priv@.service \
    scripts/install.sh scripts/uninstall.sh "$stage/hearth/"
name=hearth-linux-$arch.tar.gz
tar -czf "dist/$name" -C "$stage" hearth
rm -rf "$stage"
(cd dist && sha256sum "$name" > "$name.sha256")
echo "release: dist/$name ($(du -h "dist/$name" | cut -f1)), version $("$built/hearthd" --version | awk '{print $2}')"
