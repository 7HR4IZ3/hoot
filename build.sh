#!/bin/sh
# Builds Hoot into build/. Needs Rust, Clang, Blood 0.0.22, and wgpu-native v29 in
# ~/.local/wgpu-native with its wgpu-cc wrapper.
set -eu
cd "$(dirname "$0")"
export PATH="$HOME/.blood/bin:$PATH" BLOOD_CC="$HOME/.local/wgpu-native/wgpu-cc"
target="${CARGO_TARGET_DIR:-$HOME/.cache/hoot-target}"
mkdir -p build
(cd owly && CARGO_TARGET_DIR="$target" cargo build --release --locked -p owly-cli -p owlyd)
blood build hoot.main -o build/hoot
cp "$target/release/owly" build/hoot-bridge
cp "$target/release/owlyd" build/owlyd
rm -rf build/fonts && cp -r app/fonts build/fonts
