use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let obj_path = out_dir.join("app_icon.o");

    let status = Command::new("windres")
        .args(["assets/app.rc", "-O", "coff", "-o"])
        .arg(&obj_path)
        .status()
        .expect("Failed to run windres to embed Windows icon");

    if !status.success() {
        panic!("windres failed with status: {status}");
    }

    println!("cargo:rustc-link-arg-bins={}", obj_path.display());
}
