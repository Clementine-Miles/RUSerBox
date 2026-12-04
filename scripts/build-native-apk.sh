#!/usr/bin/env bash
set -euo pipefail
repo_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd -- "$repo_dir"

: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK directory}"
: "${JAVA_HOME:?Set JAVA_HOME to the JDK directory}"

toolchain="$(python3 scripts/native_toolchain.py build_tools ndk android_abi min_sdk)"
read -r build_tools ndk_version android_abi min_sdk <<< "$toolchain"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/$ndk_version}"
# cargo-ndk prefers HOME and cargo-apk2's ndk-build2 prefers ROOT.
export ANDROID_NDK_ROOT="$ANDROID_NDK_HOME"
shader_tools="$ANDROID_NDK_HOME/shader-tools/linux-x86_64"
export RUSERBOX_GLSLC="${RUSERBOX_GLSLC:-$shader_tools/glslc}"
export RUSERBOX_SPIRV_VAL="${RUSERBOX_SPIRV_VAL:-$shader_tools/spirv-val}"
export PATH="$JAVA_HOME/bin:$ANDROID_HOME/build-tools/$build_tools:$PATH"
export CARGO_NET_OFFLINE=true

case "${1:-debug}" in
    check)
        cargo ndk -t "$android_abi" --platform "$min_sdk" clippy --locked --manifest-path app/Cargo.toml -- -D warnings
        exit
        ;;
    debug)
        profile=debug
        build_args=(--lib)
        ;;
    release)
        : "${CARGO_APK_RELEASE_KEYSTORE:?Set the release keystore path}"
        : "${CARGO_APK_RELEASE_KEYSTORE_PASSWORD:?Set the release keystore password}"
        profile=release
        build_args=(--lib --release)
        ;;
    *)
        echo "Usage: $0 [check|debug|release]" >&2
        exit 2
        ;;
esac

target_dir="$(cargo metadata --locked --format-version 1 --no-deps | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
(
    # cargo-apk2 selects the newest SDK build-tools directory, independent of PATH.
    sdk_dir="$(cd -- "$ANDROID_HOME" && pwd -P)"
    sdk_view="$(mktemp -d)"
    trap 'rm -rf -- "$sdk_view"' EXIT
    mkdir "$sdk_view/build-tools"
    ln -s "$sdk_dir/build-tools/$build_tools" "$sdk_view/build-tools/$build_tools"
    ln -s "$sdk_dir/platforms" "$sdk_view/platforms"
    export ANDROID_HOME="$sdk_view" ANDROID_SDK_ROOT="$sdk_view"
    cd app
    cargo apk2 build "${build_args[@]}"
)
python3 scripts/verify-native-apk.py "$target_dir/$profile/apk/ruserbox.apk"
