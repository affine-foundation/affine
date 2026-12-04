// SPDX-License-Identifier: Apache-2.0

fn main() {
    let root = env!("CARGO_MANIFEST_DIR");
    for (binary, script) in [
        ("affine-demo", "root.ld"),
        ("affine-terminal", "terminal.ld"),
    ] {
        let script = format!("{root}/{script}");
        println!("cargo::rerun-if-changed={script}");
        println!("cargo::rustc-link-arg-bin={binary}=-T{script}");
    }
    println!("cargo::rerun-if-env-changed=AFFINE_TERMINAL_IMAGE");
    println!("cargo::rerun-if-env-changed=AFFINE_DASD_IMAGE");
    println!("cargo::rerun-if-env-changed=AFFINE_DEMO_DEVICES");
    println!("cargo::rerun-if-env-changed=AFFINE_DEMO_KERNEL_VERSION");
}
