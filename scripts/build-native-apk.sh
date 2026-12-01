#!/usr/bin/env bash
set -euo pipefail
repo_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd -- "$repo_dir"

: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK directory}"
: "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to the pinned NDK directory}"
: "${JAVA_HOME:?Set JAVA_HOME to the JDK directory}"

build_tools="$(tr -d '[:space:]' < android/build-tools-version.txt)"
shader_tools="$ANDROID_NDK_HOME/shader-tools/linux-x86_64"
export RUSERBOX_GLSLC="${RUSERBOX_GLSLC:-$shader_tools/glslc}"
export RUSERBOX_SPIRV_VAL="${RUSERBOX_SPIRV_VAL:-$shader_tools/spirv-val}"
export PATH="$JAVA_HOME/bin:$ANDROID_HOME/build-tools/$build_tools:$PATH"
export CARGO_NET_OFFLINE=true

case "${1:-debug}" in
    check)
        cargo ndk -t arm64-v8a --platform 33 clippy --locked --manifest-path app/Cargo.toml -- -D warnings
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
(cd app && cargo apk2 build "${build_args[@]}")
python3 scripts/verify-native-apk.py "$target_dir/$profile/apk/ruserbox.apk"
