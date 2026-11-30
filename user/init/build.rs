// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

fn main() {
    let root = env!("CARGO_MANIFEST_DIR");
    for (binary, filename) in [
        ("affine-init", "init.ld"),
        ("affine-child", "child.ld"),
        ("affine-dasd", "child.ld"),
    ] {
        let script = format!("{root}/{filename}");
        println!("cargo::rerun-if-changed={script}");
        println!("cargo::rustc-link-arg-bin={binary}=-T{script}");
    }
    println!("cargo::rerun-if-env-changed=AFFINE_CHILD_IMAGE");
    println!("cargo::rerun-if-env-changed=AFFINE_DASD_IMAGE");
}
