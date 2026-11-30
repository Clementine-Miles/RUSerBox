"""Compile the pinned foot VT transitions with platform-free tracing actions."""

import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile


def main():
    archive, binary = map(Path, sys.argv[1:])
    with archive.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    if digest != "17621ad2e38a83688202117599857212a65434ae0562752a38167537a6c35cbd":
        raise SystemExit(f"Unexpected foot source archive SHA-256 {digest}")

    with tarfile.open(archive) as source:
        vt_file = source.extractfile("foot-1.28.0/vt.c")
        vt = vt_file.read().decode("utf-8")

    enum_start = vt.index("enum state {")
    enum_end = vt.index("\n};", enum_start) + len("\n};")
    vt_start = vt.index("static void\naction_utf8_print(")
    shim = Path(__file__).with_name("trace.c").read_text()
    with tempfile.TemporaryDirectory() as temp:
        code = Path(temp) / "foot_vt_oracle.c"
        code.write_text(vt[enum_start:enum_end] + "\n" + shim + "\n" + vt[vt_start:])
        subprocess.run(
            [os.environ.get("CC", "cc"), "-std=gnu11", "-O2", str(code), "-o", str(binary)],
            check=True,
        )


if __name__ == "__main__":
    main()
