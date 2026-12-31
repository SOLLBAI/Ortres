//! Puts the app's icon into the Windows program, where the window and the taskbar read it from
//! resource 1. `assets/ortres.res` holds `assets/prod/t3-black-windows.ico` of the repository.

fn main() {
    println!("cargo:rerun-if-changed=assets/ortres.res");
    let target = |name: &str| std::env::var(name).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "windows" && target("CARGO_CFG_TARGET_ENV") == "msvc" {
        let folder = target("CARGO_MANIFEST_DIR");
        println!("cargo:rustc-link-arg-bins={folder}/assets/ortres.res");
    }
}
