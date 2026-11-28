use affine_msg_catalog::Catalog;
use std::{env, fs, path::PathBuf};

fn main() -> anyhow::Result<()> {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let catalog = manifest_dir.join("catalog");
    println!("cargo::rerun-if-changed={}", catalog.display());

    let source = Catalog::load(&catalog)?.rust_source()?;
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("messages.rs");
    fs::write(output, source)?;
    Ok(())
}
