#!/usr/bin/env python3
"""Read the checked-in Android build and Rust toolchain versions."""

import argparse
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]


def android_toolchain():
    with (ROOT / "android" / "toolchain.toml").open("rb") as pin_file:
        return tomllib.load(pin_file)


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
