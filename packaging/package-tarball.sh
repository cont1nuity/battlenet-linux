#!/usr/bin/env bash
# Packs the release binaries (target/release) into dist/battlenet-linux-<version>-x86_64-linux.tar.gz.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)}
OUT=${OUT:-$PWD/dist}
name=battlenet-linux-$VERSION-x86_64-linux
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

mkdir -p "$stage/$name/bin" "$stage/$name/share/applications" "$stage/$name/share/icons/hicolor/scalable/apps" "$OUT"
install -m755 target/release/bnet-client target/release/bnet-client-gui target/release/bnet-client-login target/release/bnet-client-web "$stage/$name/bin/"
install -m644 packaging/linux/bnet-client.desktop "$stage/$name/share/applications/"
install -m644 packaging/linux/bnet-client.svg "$stage/$name/share/icons/hicolor/scalable/apps/"
install -m644 README.md LICENSE-MIT LICENSE-APACHE "$stage/$name/"

tar -C "$stage" -czf "$OUT/$name.tar.gz" "$name"
echo "built $OUT/$name.tar.gz"
