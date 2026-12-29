#!/usr/bin/env python3
"""Stage the pinned offline Mac helper. Print a Tauri config overlay for the release build.

Run on arm64 macOS with two arguments: the official 1.9.3 CLI archive and
a new staging directory outside the checkout. No network or global install.
Do not bundle models or store app data in the helper. Sign its nested Mach-O
files with the same Developer ID as the outer bundle BEFORE distribution.
Verify the signed app and notarize it through the normal release process.
"""
from pathlib import Path
import argparse
import hashlib
import json
import os
import platform
import subprocess
import sys

RELEASE = "splash-1.9.3-arm64-macos26"
SHA256 = "d6af21edb269290b286c270b1e5f9e866561f49c56eb65f7e15e3ed6d1b19756"
REVISION = "0f6074d4fb75d46f692ba410fe993916ae7b6cec"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()
    if sys.platform != "darwin" or platform.machine() != "arm64":
        parser.error("Only stage Splash for an Apple Silicon macOS release.")
    stage = args.stage.absolute()
    os.umask(0o077)
    with args.archive.open("rb") as src:
        digest = hashlib.sha256()
        for block in iter(lambda: src.read(1024 * 1024), b""):
            digest.update(block)
        if digest.hexdigest() != SHA256:
            parser.error("Unexpected Splash CLI archive. Check the 1.9.3 arm64 release digest.")
        stage.mkdir(mode=0o700, exist_ok=False)
        src.seek(0)
        subprocess.run(["/usr/bin/tar", "-xzf", "-", "-C", stage], stdin=src, check=True)
    package = stage / RELEASE
    meta = json.loads((package / "release.json").read_text())
    if meta["version"] != "1.9.3" or meta["commit"] != REVISION or not meta["clean"]:
        parser.error("Unrecognized helper revision.")
    for name in ("install/launcher.py", "engine/splash", "python/bin/python3",
                 "engine/splash.metallib", "LICENSE", "THIRD_PARTY_NOTICES"):
        if not (package / name).is_file():
            parser.error("Incomplete Splash bundle.")
    # Tauri's macOS files map is relative to the app's Contents directory.
    overlay = {"bundle": {"macOS": {"files": {"Helpers/" + RELEASE: str(package)}}}}
    config = stage / "splash.conf.json"
    config.write_text(json.dumps(overlay, indent=2) + "\n")
    print(config)


if __name__ == "__main__":
    main()
