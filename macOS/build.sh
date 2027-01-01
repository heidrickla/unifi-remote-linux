#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
export MACOSX_DEPLOYMENT_TARGET=15.0
export CARGO_PROFILE_DEV_DEBUG=0
[[ "$(uname -s)" == Darwin ]] || { echo "Build on macOS"; exit 1; }
arch=$(uname -m)
case "$arch" in
    arm64) rust_target=aarch64-apple-darwin ;;
    x86_64) rust_target=x86_64-apple-darwin ;;
    *) echo "Unsupported macOS architecture: $arch"; exit 1 ;;
esac
[[ "$(rustc -vV | sed -n 's/^host: //p')" == "$rust_target" ]] || {
    echo "Install native Rust for $arch"; exit 1;
}
# Keep local workspace and dependency paths out of Rust panic messages and C asserts.
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$rustup_home=/rustup --remap-path-prefix=$PWD=/source"
export CFLAGS="${CFLAGS:+$CFLAGS }-ffile-prefix-map=$cargo_home=/cargo -ffile-prefix-map=$PWD=/source"
cargo build --locked -p remote-native --features remote-native/northstar --target "$rust_target"
out=${OUT_DIR:-dist}
bundle="$out/Northstar.app/Contents"
mkdir -p "$bundle"/{MacOS,Resources}
swiftc -O -target "${arch}-apple-macosx15.0" macOS/*.swift -o "$bundle/MacOS/Northstar"
install -m 755 "${CARGO_TARGET_DIR:-target}/$rust_target/debug/remote-native" "$bundle/MacOS/remote-native"
# Render each standard point size at both display scales before signing.
icons=$(mktemp -d)
trap 'rm -rf "$icons"' EXIT
setdir="$icons/Northstar.iconset"
mkdir "$setdir"
for size in 16 32 128 256 512; do
    base="$setdir/icon_${size}x${size}"
    sips -z "$size" "$size" macOS/Northstar.png --out "$base.png" >/dev/null
    pixels=$((size * 2))
    sips -z "$pixels" "$pixels" macOS/Northstar.png --out "$base@2x.png" >/dev/null
done
iconutil -c icns "$setdir" -o "$bundle/Resources/Northstar.icns"
cp LICENSE "$bundle/Resources/LICENSE"
cp macOS/Info.plist "$bundle/Info.plist"
codesign -f -s - "$bundle/MacOS/remote-native"
xattr -d com.apple.FinderInfo "$out/Northstar.app" 2>/dev/null || true
codesign -f -s - "$out/Northstar.app"
codesign --verify --strict --deep "$out/Northstar.app"
