#!/usr/bin/env python3
"""Fail if the signed native APK violates the initial Android packaging contract."""

import argparse
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from zipfile import ZipFile

from native_toolchain import ROOT, android_toolchain


def output(*args):
    return subprocess.check_output(args, text=True)


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def verify(apk):
    sdk = Path(os.environ["ANDROID_HOME"])
    pins = android_toolchain()
    build_tools = sdk / "build-tools" / pins["build_tools"]
    ndk = Path(os.environ.get("ANDROID_NDK_HOME") or sdk / "ndk" / pins["ndk"])
    readelf, = ndk.glob("toolchains/llvm/prebuilt/*/bin/llvm-readelf")
    subprocess.run([build_tools / "apksigner", "verify", apk], check=True)
    subprocess.run([build_tools / "zipalign", "-c", "-P", "16", "4", apk], check=True)

    aapt = build_tools / "aapt2"
    badging = output(aapt, "dump", "badging", apk)
    package = re.search(r"^package: name='tech\.lolli\.toolbox' versionCode='(\d+)'", badging, re.M)
    require(package and int(package[1]) > 193214, "Unexpected ID or versionCode not above the Stage I release (193214)")
    require("native-code: 'arm64-v8a'" in badging, "Expected arm64-v8a")
    require("launchable-activity: name='tech.lolli.toolbox.NativeClientActivity'" in badging, "Unexpected launcher")
    for permission in [
        "USE_BIOMETRIC", "FOREGROUND_SERVICE", "FOREGROUND_SERVICE_SPECIAL_USE",
        "FOREGROUND_SERVICE_DATA_SYNC", "POST_NOTIFICATIONS",
    ]:
        require(f"uses-permission: name='android.permission.{permission}'" in badging, f"Missing {permission} permission")
    manifest = output(aapt, "dump", "xmltree", "--file", "AndroidManifest.xml", apk)
    require(".RemoteOperationsService" in manifest, "Missing remote-operation service")
    for field, value in [("minSdkVersion", pins["min_sdk"]), ("targetSdkVersion", pins["target_sdk"]), ("allowBackup", "false")]:
        require(re.search(rf"android:{field}\(0x[\da-f]+\)={value}$", manifest, re.M), f"Incorrect {field}")
    has_saf = int(package[1]) >= 193205
    has_editor = int(package[1]) >= 193211
    if has_saf:
        for permission in ["READ_EXTERNAL_STORAGE", "WRITE_EXTERNAL_STORAGE", "MANAGE_EXTERNAL_STORAGE"]:
            require(f"android.permission.{permission}" not in manifest, f"Unexpected permission {permission}")
    require(re.search(r"^\s*uses-feature: name='android.hardware.vulkan.version' version='4206592'$", badging, re.M), "Missing required Vulkan 1.3 feature")

    with ZipFile(apk) as archive, tempfile.TemporaryDirectory() as temp:
        members = archive.namelist()
        require(len(members) == len(set(members)), "Duplicate APK entries")
        if int(package[1]) >= 193206:
            notice = "JetBrainsMono-Nerd-Font-LICENSE.txt"
            archived_notice = f"assets/notices/{notice}"
            license_file = ROOT / "assets" / "fonts" / notice
            require(archived_notice in members, "Bundled font notice is missing")
            require(archive.read(archived_notice) == license_file.read_bytes(), "Bundled font notice differs from source")
        require("classes.dex" in members, "Missing Android bytecode")
        dex = Path(temp) / "classes.dex"
        dex.write_bytes(archive.read("classes.dex"))
        dex_dump = output(build_tools / "dexdump", dex)
        classes = [
            "NativeClientActivity", "ClientKeystore", "AppLockPrompt", "NativeSystemUi",
            "RemoteOperationsService", "NativeAccessibility",
        ]
        if has_saf:
            classes.append("SafDocuments")
        if has_editor:
            classes.append("NativeInput")
        for java_class in classes:
            require(f"'Ltech/lolli/toolbox/{java_class};'" in dex_dump, f"Missing {java_class} in DEX")
        libraries = [name for name in members if name.endswith(".so")]
        entry = "lib/arm64-v8a/libruserbox.so"
        require(entry in libraries, "NativeActivity library missing")
        for name in libraries:
            require(re.fullmatch(r"lib/arm64-v8a/[^/]+\.so", name), f"Unexpected library {name}")
            lib = Path(temp) / "library.so"
            lib.write_bytes(archive.read(name))
            header = output(readelf, "-h", lib)
            require(re.search(r"Machine:\s+AArch64\b", header), f"{name} is not AArch64")
            segments = [line.split() for line in output(readelf, "-lW", lib).splitlines() if line.split()[:1] == ["LOAD"]]
            require(segments, f"No ELF LOAD segments in {name}")
            for segment in segments:
                offset, vaddr, alignment = (int(segment[i], 16) for i in (1, 2, -1))
                require(alignment >= 16384 and (vaddr - offset) % 16384 == 0, f"ELF segment fails 16 KiB alignment in {name}")
            if name == entry:
                symbols = output(readelf, "--dyn-syms", "-W", lib)
                required = [
                    "ANativeActivity_onCreate",
                    "android_main",
                    "Java_tech_lolli_toolbox_AppLockPrompt_deliver",
                    "Java_tech_lolli_toolbox_NativeSystemUi_publishInsets",
                    "Java_tech_lolli_toolbox_NativeSystemUi_publishBack",
                    "Java_tech_lolli_toolbox_RemoteOperationsService_nativeLeaseExists",
                    "Java_tech_lolli_toolbox_RemoteOperationsService_nativeEvent",
                    "Java_tech_lolli_toolbox_NativeAccessibility_stateChanged",
                    "Java_tech_lolli_toolbox_NativeAccessibility_click",
                ]
                if has_saf:
                    required.append("Java_tech_lolli_toolbox_SafDocuments_deliver")
                if has_editor:
                    required.append("Java_tech_lolli_toolbox_NativeInput_deliver")
                for symbol in required:
                    require(re.search(rf"GLOBAL\s+DEFAULT\s+\d+\s+{symbol}$", symbols, re.M), f"Missing export {symbol}")
    print(f"Verified {apk} (versionCode {package[1]}, {len(libraries)} arm64 native libraries)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    try:
        verify(parser.parse_args().apk)
    except (OSError, subprocess.CalledProcessError) as err:
        sys.exit(str(err))
