//! Where the program finds the shared library libonii-windowcast (mytop-project/tracker#1035, 7.3) when no
//! package installed it for the whole system: on Linux in ../lib/droidtop-agent beside its bin folder (the
//! portable tarball, the single-file build and install.sh lay it out so), on macOS in the .app's Frameworks or
//! beside the program. The .deb and .rpm take it from the libonii-windowcast0.41 package instead, and Windows
//! loads onii_windowcast.dll from the program's own folder.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    match std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default().as_str() {
        "linux" => println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN/../lib/droidtop-agent"),
        "macos" => {
            println!("cargo:rustc-link-arg-bins=-Wl,-rpath,@executable_path/../Frameworks");
            println!("cargo:rustc-link-arg-bins=-Wl,-rpath,@executable_path");
        }
        _ => {}
    }
}
