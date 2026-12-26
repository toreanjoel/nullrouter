#!/usr/bin/env python3
"""Writes THIRD-PARTY-LICENSES.txt: the licenses of every library in nr.

Run it after changing the dependencies: python3 tools/licenses.py
"""
import json, pathlib, subprocess

TARGETS = [f"{cpu}-{rest}" for cpu, rest in (
    ("aarch64", "apple-darwin"), ("x86_64", "apple-darwin"),
    ("aarch64", "unknown-linux-musl"), ("x86_64", "unknown-linux-musl"),
    ("aarch64", "pc-windows-gnullvm"), ("x86_64", "pc-windows-gnu"))]
root = pathlib.Path(__file__).resolve().parent.parent


def cargo(*args):
    return subprocess.run(["cargo", *args], cwd=root, check=True, capture_output=True, text=True).stdout


used = set()
for t in TARGETS:
    for line in cargo("tree", "--locked", "-e", "normal", "--target", t, "--prefix", "none", "-f", "{p}").splitlines():
        name, version = line.split()[:2]
        used.add((name, version.lstrip("v")))

texts = {}  # the same text once, with everything it covers
missing = []
for p in json.loads(cargo("metadata", "--locked", "--format-version", "1"))["packages"]:
    if (p["name"], p["version"]) not in used or p["name"] == "nr":
        continue
    folder = pathlib.Path(p["manifest_path"]).parent
    label = f'{p["name"]} {p["version"]} ({p["license"]})'
    files = sorted(f for f in folder.iterdir() if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT")))
    if p["name"] == "boringtun":  # its package leaves the file out, but its license asks for the text
        files = [root / "tools/boringtun-LICENSE.md"]
    if not files:
        missing.append(f'{label}, by {", ".join(p["authors"]) or "its authors"}: {p["repository"]}')
    for f in files:
        texts.setdefault(f.read_text(errors="replace").strip(), []).append(label)

line = "=" * 78
out = ["nr is made with these libraries, and with the standard libraries of Rust",
       "(MIT or Apache-2.0) and, on Linux, musl (MIT). Thank you to their authors.", ""]
if missing:
    out += ["These come without a license file; the license is the one they name:", ""] + [f"  {m}" for m in missing] + [""]
for text, names in sorted(texts.items(), key=lambda t: t[1][0]):
    out += [line, *sorted(set(names)), line, "", text, ""]
(root / "THIRD-PARTY-LICENSES.txt").write_text("\n".join(out))
print(f"{len(used) - 1} libraries, {len(texts)} texts, {len(missing)} without a file")
