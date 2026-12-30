#!/bin/sh
# Builds nr-blood for this Mac or Linux machine into dist/.
set -e
cd "$(dirname "$0")"
command -v blood >/dev/null || { echo "Install Blood first: https://github.com/anomalyco/blood" >&2; exit 1; }
[ "$(blood --version | cut -d' ' -f2)" = "0.0.28" ] || echo "Written for Blood 0.0.28; another version may refuse it." >&2
command -v python3 >/dev/null && python3 pack.py
mkdir -p dist
blood build --release --opt z --lto full -o dist/nr-blood "$@"
wc -c dist/nr-blood
