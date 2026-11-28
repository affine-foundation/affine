use std::{env, fs, path::PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let ld_script = manifest_dir.join("src/hal/zarch/link/link.ld");
    println!("cargo::rerun-if-changed={}", ld_script.display());

    println!("cargo::rerun-if-env-changed=AFFINE_ROOT_PUBLIC_KEY");
    let key = env::var_os("AFFINE_ROOT_PUBLIC_KEY").map(|path| {
        let path = PathBuf::from(path);
        println!("cargo::rerun-if-changed={}", path.display());
        let bytes = fs::read(&path).expect("CANNOT READ ROOT PUBLIC KEY");
        <[u8; 32]>::try_from(bytes).expect("ROOT PUBLIC KEY MUST CONTAIN 32 RAW BYTES")
    });
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("root_public_key.rs");
    fs::write(output, format!("{key:?}\n")).expect("CANNOT GENERATE ROOT PUBLIC KEY CONSTANT");
}
