//! macOS before 12.3 has no ScreenCaptureKit, and its binding links the
//! framework strongly, so a binary that links this crate would not start
//! there, though it never calls the framework below 12.3 (classes are looked
//! up at run time, and `capture::available` checks the system first). This
//! crate's own tests link it weakly; the binaries of the crates above it do
//! it themselves (`pb-mapper-desktop-host`'s build script says how).
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos") {
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
    }
}
