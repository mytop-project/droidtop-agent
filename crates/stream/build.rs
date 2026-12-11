//! `cfg(hosts)`: this build serves windowcast streams. Always on Windows; on
//! Linux only with the `linux-host` feature.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(hosts)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "windows" || (os == "linux" && std::env::var_os("CARGO_FEATURE_LINUX_HOST").is_some()) {
        println!("cargo::rustc-cfg=hosts");
    }
}
