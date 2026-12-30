#!/usr/bin/env bash
# Builds ortresd for this machine's architecture against glibc 2.31, so that it also starts on old
# distributions, such as Ubuntu 20.04 in WSL. Needs Docker.
# Output: rust/target/<arch>-unknown-linux-gnu/release/ortresd
set -euo pipefail
cd "$(dirname "$0")/.."
target="$(uname -m)-unknown-linux-gnu"
# The folder is mounted at its own path: .git and rust/target hold absolute paths.
docker run --rm -v "$PWD:$PWD" -w "$PWD/rust" -e ORTRESD_GIT_SHA \
  -e CARGO_PROFILE_RELEASE_LTO -e CARGO_PROFILE_RELEASE_CODEGEN_UNITS rust:1-bullseye \
  sh -c "rustup target add $target && cargo build --locked --release -p ortresd --target $target &&
    chown -R $(id -u):$(id -g) target"
echo "Built rust/target/$target/release/ortresd"
