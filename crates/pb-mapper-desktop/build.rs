//! This crate's own tests, examples and helper link ScreenCaptureKit weakly,
//! as `pb-mapper-desktop-host`'s build script explains: macOS before 12.3 has
//! none, and a binary that links it strongly would not start there.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos") {
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
    }
}
