//! The computer and desktop hosts' macOS bindings link ScreenCaptureKit
//! strongly, which macOS before 12.3 lacks: this binary links it weakly, so it
//! still starts there and its screenshots say they need a newer macOS. A
//! build script can only link its own package, so each binary does this.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-weak_framework,ScreenCaptureKit");
    }
}
