#!/bin/sh
# build.sh: builds nr for macOS, Linux and Windows, on arm64 and x86-64, into dist/
# Usage: ./build.sh [out-dir [name]]     a name, such as darwin-arm64, builds that one only
#
# The files are about a third smaller than those of cargo build --release: Rust's
# own library is built along, for size and without its crash reports, which nr
# has no use for. That needs Rust 1.85.1 with its source, and for Linux and
# Windows zig and cargo-zigbuild; the README has the commands.
set -eu
cd "$(dirname "$0")"
out="${1:-dist}" only="${2:-}"
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-1.85.1}" # the settings below change from version to version
src="${__CARGO_TESTS_ONLY_SRC_ROOT:-$(rustc --print sysroot)/lib/rustlib/src/rust/library}"
[ -d "$src" ] || { echo "missing Rust's source: rustup toolchain install $RUSTUP_TOOLCHAIN --component rust-src"; exit 1; }
export RUSTC_BOOTSTRAP=1 # lets this Rust build its own library
small="-Zbuild-std=std,panic_abort -Zbuild-std-features=panic_immediate_abort,optimize_for_size"
mkdir -p "$out"
# Rust writes the paths of the sources into the program, and with them the name
# of whoever builds it: here they start at ~ instead, in Rust and in C.
# share-generics=no: without it boringtun, which also builds itself as a DLL that
# nr doesn't use, can fail to link for Windows on ARM.
sep=$(printf '\037')
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=~$sep--remap-path-prefix=$PWD=nr$sep--remap-path-prefix=$src=std$sep-Zshare-generics=no"
export CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME=~"
made=
while read -r name target; do
  [ -z "$only" ] || [ "$only" = "$name" ] || continue
  case "$target" in *apple*) with=build ;; *) with=zigbuild ;; esac
  case "$target" in *windows*) ext=.exe ;; *) ext= ;; esac
  [ $with = build ] || command -v cargo-zigbuild >/dev/null || { echo "missing cargo-zigbuild and zig: the README has the commands"; exit 1; }
  # Its own folder: cargo build --release has the other library.
  # shellcheck disable=SC2086
  CARGO_TARGET_DIR=target/small cargo "$with" --quiet --release --locked --target "$target" $small </dev/null
  cp "target/small/$target/release/nr$ext" "$out/nr-$name$ext"
  if LC_ALL=C grep -aqF "$HOME" "$out/nr-$name$ext"; then
    echo "$out/nr-$name$ext still names $HOME" >&2
    exit 1
  fi
  echo "$(wc -c <"$out/nr-$name$ext") $out/nr-$name$ext"
  made=1
done <<'T'
darwin-arm64 aarch64-apple-darwin
darwin-amd64 x86_64-apple-darwin
linux-arm64 aarch64-unknown-linux-musl
linux-amd64 x86_64-unknown-linux-musl
windows-arm64 aarch64-pc-windows-gnullvm
windows-amd64 x86_64-pc-windows-gnu
T
[ -n "$made" ] || { echo "no system named $only"; exit 1; }
