use std::{env, fs, io::Write, path::PathBuf};
fn main() {
    for name in ["index.html", "app.js"] {
        println!("cargo:rerun-if-changed=web/{name}");
        let input = fs::read(format!("web/{name}")).unwrap();
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        gzip.write_all(&input).unwrap();
        fs::write(
            PathBuf::from(env::var_os("OUT_DIR").unwrap()).join(format!("{name}.gz")),
            gzip.finish().unwrap(),
        )
        .unwrap();
    }
}
