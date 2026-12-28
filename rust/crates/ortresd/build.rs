//! The runtime polls every task on the main thread, whose stack is 8 MB on Linux and macOS but only
//! 1 MB on Windows, where the first message of a thread overflowed it.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let target = |name| std::env::var(name).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "windows" {
        let option = if target("CARGO_CFG_TARGET_ENV") == "msvc" {
            "/STACK:8388608"
        } else {
            "-Wl,--stack,8388608"
        };
        println!("cargo::rustc-link-arg-bins={option}");
    }
}
