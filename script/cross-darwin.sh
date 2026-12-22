#!/bin/sh
set -eu

if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != x86_64 ]; then
  echo "Cross-build requires Intel macOS" >&2
  exit 1
fi

target=aarch64-apple-darwin
rustup target add "$target"
SDKROOT=$(xcrun --sdk macosx --show-sdk-path)
CC_aarch64_apple_darwin=$(xcrun --find clang)
export SDKROOT CC_aarch64_apple_darwin MACOSX_DEPLOYMENT_TARGET=11.0
export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER="$CC_aarch64_apple_darwin"
cargo build --locked --release --target "$target"

binary=target/$target/release/ruby-mutation-testing
test "$(lipo -archs "$binary")" = arm64
xcrun vtool -show-build "$binary" | awk '
  { print }
  $1 == "platform" && $2 == "MACOS" { macos = 1 }
  $1 == "minos" && $2 ~ /^11[.]0([.]0)?$/ { minimum = 1 }
  END { exit !(macos && minimum) }
'

# Keep the path expected by the installed Ruby wrapper without replacing a host build.
mkdir -p target/release
staged=target/release/ruby-mutation-testing
ln "$binary" "$staged"
trap 'rm -f "$staged"' EXIT
RMT_CROSS_TARGET="$target" ruby script/package.rb
