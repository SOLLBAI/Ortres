//! The runtime polls every task on the main thread, whose stack is 8 MB on Linux and macOS but only
//! 1 MB on Windows, where the first message of a thread overflowed it.
//!
//! The manifest picks the segment heap, which Windows before 10 2004 ignores. After the models of
//! an agent with hundreds of them are read, the older heap keeps far more memory than is in use.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=windows.manifest");
    let target = |name| std::env::var(name).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "windows" {
        if target("CARGO_CFG_TARGET_ENV") == "msvc" {
            let folder = target("CARGO_MANIFEST_DIR");
            println!("cargo::rustc-link-arg-bins=/STACK:8388608");
            println!("cargo::rustc-link-arg-bins=/MANIFEST:EMBED");
            println!("cargo::rustc-link-arg-bins=/MANIFESTINPUT:{folder}\\windows.manifest");
        } else {
            println!("cargo::rustc-link-arg-bins=-Wl,--stack,8388608");
        }
    }
}
