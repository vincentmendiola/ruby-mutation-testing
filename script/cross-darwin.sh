#!/bin/sh
set -eu

target=aarch64-apple-darwin
export MACOSX_DEPLOYMENT_TARGET=11.0
case "$(uname -s)-$(uname -m)" in
  Darwin-x86_64)
    SDKROOT=$(xcrun --sdk macosx --show-sdk-path)
    CC_aarch64_apple_darwin=$(xcrun --find clang)
    export SDKROOT CC_aarch64_apple_darwin
    export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER="$CC_aarch64_apple_darwin"
    objdump=$(xcrun --find llvm-objdump)
    build=build
    ;;
  Linux-aarch64)
    unset SDKROOT
    objdump=$(command -v llvm-objdump || command -v llvm-objdump-18)
    build=zigbuild
    ;;
  *)
    echo "Cross-build requires Intel macOS or Linux ARM64" >&2
    exit 1
    ;;
esac

rustup target add "$target"
cargo "$build" --locked --release --target "$target"
binary=target/$target/release/ruby-mutation-testing
"$objdump" --macho --private-headers "$binary" | awk '
  $1 == "MH_MAGIC_64" && $2 == "ARM64" && $5 == "EXECUTE" { arm = 1; print }
  $1 == "platform" && tolower($2) == "macos" { macos = 1; print }
  $1 == "minos" && $2 ~ /^11[.]0([.]0)?$/ { minimum = 1; print }
  END { exit !(arm && macos && minimum) }
'

# Keep the path expected by the installed Ruby wrapper without replacing a host build.
mkdir -p target/release
staged=target/release/ruby-mutation-testing
ln "$binary" "$staged"
trap 'rm -f "$staged"' EXIT
RMT_CROSS_TARGET="$target" ruby script/package.rb
