#!/bin/sh
# builds the aarch64 binary for the install media in a container and leaves it
# in dist/. the workstation's rust has no aarch64 target, and the musl target
# gives one static file that needs nothing from the live system.
# usage: installer/tui/build-aarch64.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
target=aarch64-unknown-linux-musl

mkdir -p "$here/dist" "$here/target/container-cargo"
# rust-lld ships with the toolchain and the musl target carries its own libc
# and start files, so no cross gcc is needed
podman run --rm \
	-v "$here:/src" -w /src \
	-v "$here/target/container-cargo:/usr/local/cargo/registry" \
	-e CARGO_TARGET_DIR=/src/target/container \
	-e CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
	-e RUSTFLAGS="-C linker-flavor=ld.lld -C target-feature=+crt-static" \
	docker.io/library/rust:latest \
	sh -c "rustup target add $target >/dev/null && cargo build --release --locked --target $target"

cp "$here/target/container/$target/release/quartz-tui" "$here/dist/quartz-tui-aarch64"
file "$here/dist/quartz-tui-aarch64"
