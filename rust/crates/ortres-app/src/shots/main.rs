//! `shots` binary for issue #4148: takes every screen in `registry.rs` in light and dark, wide
//! and narrow, and writes `manifest.json`. Enabled by the crate's `shots` feature (the normal
//! application does not turn on the gpui-kit driver); see `runner.rs` for the per-OS mechanism.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod foundation;
mod manifest;
mod registry;
mod runner;
mod screens;
mod sha256;

fn main() {
    let args = std::env::args().skip(1);
    if let Err(error) = runner::run_cli(args) {
        eprintln!("native shots: {error}");
        std::process::exit(1);
    }
}
