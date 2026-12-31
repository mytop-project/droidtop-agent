fn main() {
    // An extension module leaves Python's symbols to the interpreter that
    // loads it; macOS's linker has to be told so.
    pyo3_build_config::add_extension_module_link_args();
    // The wheel carries the shared library libonii-windowcast beside the module (mytop-project/tracker#1035,
    // 7.3), so the module looks for it in its own folder first. Windows does that by itself.
    match std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default().as_str() {
        "linux" => println!("cargo:rustc-cdylib-link-arg=-Wl,-rpath,$ORIGIN"),
        "macos" => println!("cargo:rustc-cdylib-link-arg=-Wl,-rpath,@loader_path"),
        _ => {}
    }
}
