"""Exercise real incremental iOS builds without editing the developer's checkout."""

import os
import plistlib
import shutil
import subprocess
import tempfile
import time
import zipfile
from pathlib import Path

import ios


def build(root, label):
    start = time.monotonic()
    subprocess.run(["bun", "run", "ios"], cwd=root, check=True)
    print(f"{label} took {time.monotonic() - start:.2f}s", flush=True)
    with zipfile.ZipFile(root / ios.build / "device/VANA.ipa") as ipa:
        app = "Payload/VANA.app/"
        info = plistlib.loads(ipa.read(app + "Info.plist"))
        assert info["CFBundleIdentifier"] == "computer.cycling.vana"
        assert info["UIDeviceFamily"] == [1]
        assert "VanaPreviewBuild" not in info
        assert app + "delivery.json" not in ipa.namelist()
        assert b"VanaPreview" not in ipa.read(app + "VANA")
        assert info["MinimumOSVersion"] == "17.0"
        assert ipa.read(app + "assets/icon.png") == (root / "assets/icon.png").read_bytes()
        assert ipa.read(app + "hello.plan")
        return ipa.read(app + "VANA")


def exercise(root):
    build(root, "Fresh project")
    # A bad Rust edit must leave the previous project available for a retry.
    rust = root / "data/src/lib.rs"
    source = rust.read_text()
    stamp = root / ios.project / "inputs.json"
    previous = stamp.read_bytes()
    rust.write_text(source + '\ncompile_error!("intentional iOS test failure");\n')
    failed = subprocess.run(["bun", "run", "ios"], cwd=root, check=False, capture_output=True)
    assert failed.returncode and b"intentional iOS test failure" in failed.stderr
    assert stamp.read_bytes() == previous
    rust.write_text(source)
    edits = [
        ("modules/vana/ios/VanaLink.swift", "closed by the bike computer"),
        ("data/src/lib.rs", "Not connected to the bike computer"),
    ]
    for name, old in edits:
        path = root / name
        source = path.read_text()
        assert old in source
        marker = "VANA incremental test " + path.name
        path.write_text(source.replace(old, marker))
        os.utime(path, (1, 1))
        assert marker.encode() in build(root, name)
        path.write_text(source)
        assert marker.encode() not in build(root, f"Restore {name}")


if __name__ == "__main__":
    os.chdir(Path(__file__).parent)
    ios.build.mkdir(parents=True, exist_ok=True)
    os.environ["XTOOL"] = ios.xtool()
    with tempfile.TemporaryDirectory(dir=ios.build) as tmp:
        checkout = Path(tmp) / "companion"
        for name in subprocess.check_output(["git", "ls-files", "-z"]).decode().split("\0"):
            if name and Path(name).is_file():
                (checkout / name).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(name, checkout / name)
        exercise(checkout)
