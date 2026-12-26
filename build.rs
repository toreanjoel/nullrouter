//! Packs the page's files; browsers unpack them.
use std::{env, fs, io::Write, path::Path};

fn main() {
    let out = env::var("OUT_DIR").unwrap();
    for f in ["index.html", "page.js", "page.css"] {
        println!("cargo:rerun-if-changed=assets/{f}");
        let to = fs::File::create(Path::new(&out).join(format!("{f}.gz"))).unwrap();
        let mut z = flate2::write::GzEncoder::new(to, flate2::Compression::best());
        z.write_all(&fs::read(Path::new("assets").join(f)).unwrap()).unwrap();
        z.finish().unwrap();
    }
}
