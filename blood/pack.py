"""Packs the page into src/page.blood: Blood has no way to include a file."""
import gzip
out = ["/// Made by pack.py from page/. Do not edit.", "namespace nrb.page"]
for name, file in (("HTML", "index.html"), ("CSS", "page.css"), ("JS", "page.js")):
    b = gzip.compress(open("page/" + file, "rb").read(), 9, mtime=0)
    out.append(f"\npub const {name}: [u8; {len(b)}] = [" + ", ".join(map(str, b)) + "]")
open("src/page.blood", "w").write("\n".join(out) + "\n")
