#!/usr/bin/env python3
"""Read the checked-in Android build and Rust toolchain versions."""

import argparse
import tomllib
from pathlib import Path
from xml.etree import ElementTree


ROOT = Path(__file__).resolve().parents[1]


def android_toolchain():
    with (ROOT / "android" / "toolchain.toml").open("rb") as pin_file:
        pins = tomllib.load(pin_file)
    with (ROOT / "app" / "Cargo.toml").open("rb") as app_file:
        metadata = tomllib.load(app_file)["package"]["metadata"]["android"]
    sdk = metadata["sdk"]
    minimum, target = sdk["min_sdk_version"], sdk["target_sdk_version"]
    if not 33 <= minimum <= target <= pins["compile_sdk"]:
        raise SystemExit("Android SDK versions must satisfy 33 <= minimum <= target <= compile SDK")
    if metadata["build_targets"] != ["aarch64-linux-android"]:
        raise SystemExit("The native client requires the ARM64 Android target")

    namespace = "{http://schemas.android.com/apk/res/android}"
    manifest = ElementTree.parse(ROOT / "app" / metadata["manifest_override"]).getroot()
    uses_sdk = manifest.find("uses-sdk")
    if uses_sdk is None or (
        uses_sdk.get(namespace + "minSdkVersion"), uses_sdk.get(namespace + "targetSdkVersion")
    ) != (str(minimum), str(target)):
        raise SystemExit("AndroidManifest.xml SDK versions disagree with app/Cargo.toml")
    if manifest.get("package") != metadata["package"]:
        raise SystemExit("AndroidManifest.xml package disagrees with app/Cargo.toml")
    return dict(
        pins,
        min_sdk=minimum,
        target_sdk=target,
        rust_android_target=metadata["build_targets"][0],
        android_abi="arm64-v8a",
    )


def main():
    pins = android_toolchain()
    with (ROOT / "rust-toolchain.toml").open("rb") as pin_file:
        pins["rust_channel"] = tomllib.load(pin_file)["toolchain"]["channel"]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pin", choices=sorted(pins), nargs="+")
    selected = [str(pins[key]) for key in parser.parse_args().pin]
    if any(not value or len(value.split()) != 1 for value in selected):
        parser.error("toolchain pins must be single words")
    print(*selected)


if __name__ == "__main__":
    main()
