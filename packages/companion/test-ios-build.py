"""Exercise real incremental iOS builds without editing the developer's checkout."""

import json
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
        scenes = info["UIApplicationSceneManifest"]["UISceneConfigurations"]
        delegate = scenes["UIWindowSceneSessionRoleApplication"][0]["UISceneDelegateClassName"]
        pbx = plistlib.loads((root / ios.project / "VANA.xcodeproj/project.pbxproj").read_bytes())
        settings = next(obj["buildSettings"] for obj in pbx["objects"].values()
                        if obj.get("buildSettings", {}).get("PRODUCT_NAME") == "VANA")
        assert delegate == settings["PRODUCT_MODULE_NAME"] + ".SceneDelegate"
        assert info["UIDeviceFamily"] == [1]
        assert "VanaPreviewBuild" not in info
        assert app + "delivery.json" not in ipa.namelist()
        assert b"VanaPreview" not in ipa.read(app + "VANA")
        assert info["MinimumOSVersion"] == "17.0"
        assert ipa.read(app + "assets/icon.png") == (root / "assets/icon.png").read_bytes()
        assert ipa.read(app + "hello.plan")
        return ipa.read(app + "VANA"), json.loads(ipa.read(app + "ExactModules.json"))["implementations"]


def exercise(root):
    _, original = build(root, "Fresh project")
    stamp = root / ios.project / "inputs.json"
    previous = stamp.read_bytes()
    contract = root / "app.contract"
    text = contract.read_text()
    contract.write_text("invalid Contract")
    failed = subprocess.run(["bun", "run", "ios"], cwd=root, check=False, capture_output=True)
    assert failed.returncode and stamp.read_bytes() == previous
    contract.write_text(text)

    rust = root / "data/src/lib.rs"
    source = rust.read_text()
    rust.write_text(source + '\ncompile_error!("intentional iOS test failure");\n')
    failed = subprocess.run(["bun", "run", "ios"], cwd=root, check=False, capture_output=True)
    assert failed.returncode and b"intentional iOS test failure" in failed.stderr
    assert stamp.read_bytes() == previous
    rust.write_text(source)
    edits = [
        ("modules/vana/ios/Vana.swift", "wake "),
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
        binary, changed = build(root, name)
        assert marker.encode() in binary
        assert changed != original
        path.write_text(source)
        binary, restored = build(root, f"Restore {name}")
        assert marker.encode() not in binary
        assert restored == original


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
