use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/editor.m");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap_or_default());
    let object = out.join("editor.o");
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        _ => panic!("unsupported macOS architecture"),
    };
    assert!(
        Command::new("xcrun")
            .args([
                "clang",
                "-arch",
                arch,
                "-fobjc-arc",
                "-c",
                "src/editor.m",
                "-o"
            ])
            .arg(&object)
            .status()
            .is_ok_and(|s| s.success()),
        "failed to compile VST3 AppKit window"
    );
    assert!(
        Command::new("xcrun")
            .args(["ar", "rcs"])
            .arg(out.join("libbrownnote_editor.a"))
            .arg(object)
            .status()
            .is_ok_and(|s| s.success()),
        "failed to archive VST3 AppKit window"
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=brownnote_editor");
    println!("cargo:rustc-link-lib=framework=AppKit");
}
