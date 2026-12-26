#!/bin/sh
# build.sh: builds nr for macOS, Linux and Windows, on arm64 and x86-64, into dist/
# Usage: ./build.sh [out-dir]
# Needs zig and cargo-zigbuild for Linux and Windows: pip install ziglang cargo-zigbuild
set -eu
cd "$(dirname "$0")"
out="${1:-dist}"
mkdir -p "$out"
command -v cargo-zigbuild >/dev/null || { echo "missing cargo-zigbuild: pip install ziglang cargo-zigbuild"; exit 1; }
# Rust writes the paths of the sources into the program, and with them the name
# of whoever builds it: here they start at ~ instead, in Rust and in C.
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=~"
export CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME=~"
while read -r name target; do
  case "$target" in *apple*) with=build ;; *) with=zigbuild ;; esac
  case "$target" in *windows*) ext=.exe ;; *) ext= ;; esac
  cargo "$with" --quiet --release --target "$target" </dev/null
  cp "target/$target/release/nr$ext" "$out/nr-$name$ext"
  if LC_ALL=C grep -aqF "$HOME" "$out/nr-$name$ext"; then
    echo "$out/nr-$name$ext still names $HOME" >&2
    exit 1
  fi
  echo "$(wc -c <"$out/nr-$name$ext") $out/nr-$name$ext"
done <<'T'
darwin-arm64 aarch64-apple-darwin
darwin-amd64 x86_64-apple-darwin
linux-arm64 aarch64-unknown-linux-musl
linux-amd64 x86_64-unknown-linux-musl
windows-arm64 aarch64-pc-windows-gnullvm
windows-amd64 x86_64-pc-windows-gnu
T
