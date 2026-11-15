use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ld_script = manifest_dir.join("src/hal/zarch/link/link.ld");
    println!("cargo::rerun-if-changed={}", ld_script.display());
}