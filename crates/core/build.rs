use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=src/ocr/macos_text.swift");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        build_swift();
    }
}

fn xcrun(args: &[&str]) -> String {
    let out = Command::new("xcrun")
        .args(args)
        .output()
        .expect("xcrun not found: install the Xcode command line tools");
    assert!(out.status.success(), "xcrun {args:?} failed");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Compiles the Swift Vision bridge (see macos_text.swift) into a static library and links it with
/// the Swift runtime, which ships with macOS.
fn build_swift() {
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let arch = if arch == "aarch64" { "arm64" } else { &arch };
    let min = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "14.0".into());
    let sdk = xcrun(&["--sdk", "macosx", "--show-sdk-path"]);
    let swiftc = PathBuf::from(xcrun(&["--find", "swiftc"]));
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());

    let status = Command::new(&swiftc)
        .args([
            "-emit-library",
            "-static",
            "-parse-as-library",
            "-O",
            "-whole-module-optimization",
        ])
        .args(["-swift-version", "5", "-module-name", "StOcr"])
        .args(["-target", &format!("{arch}-apple-macos{min}"), "-sdk", &sdk])
        .arg("src/ocr/macos_text.swift")
        .arg("-o")
        .arg(out.join("libst_ocr.a"))
        .status()
        .expect("running swiftc");
    assert!(status.success(), "swiftc failed");

    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=st_ocr");
    // The Swift objects autolink swiftCore, Vision, etc.; the SDK has their stubs, the toolchain the
    // back-deployment compatibility libraries.
    println!("cargo:rustc-link-search=native={sdk}/usr/lib/swift");
    let toolchain_lib = swiftc
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("lib/swift/macosx");
    println!("cargo:rustc-link-search=native={}", toolchain_lib.display());
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
}
