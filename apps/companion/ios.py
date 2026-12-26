"""Build the unsigned device IPA. Keep SwiftBuild's DerivedData private to this checkout."""

import fcntl
import hashlib
import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from ios_project import project, provider

build = project.parent
framework = Path("Frameworks/iphoneos/VanaCore.framework")


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def sync(source, target):
    # SwiftBuild tracks timestamps. Preserve unchanged inputs and refresh backdated edits.
    source, target = Path(source), Path(target)
    if not target.is_file() or source.read_bytes() != target.read_bytes():
        shutil.copyfile(source, target)


def digest(paths):
    result = hashlib.sha256()
    for path in sorted(paths):
        if path.is_file():
            result.update(os.fsencode(path) + b"\0")
            result.update(hashlib.sha256(path.read_bytes()).digest())
    return result.hexdigest()


def xtool():
    if "XTOOL" in os.environ or not Path("/etc/NIXOS").exists():
        return os.environ.get("XTOOL", "xtool")
    pin = digest(map(Path, ["../../nix/xtool.nix", "../../flake.lock", "../../flake.nix"]))
    package = build / f"xtool-{pin}"
    if not package.exists():
        run("nix", "build", "--no-write-lock-file", "--out-link", package, "../..#xtool")
    return str(package.resolve() / "bin/xtool")


def inputs(tool, sdk):
    root = Path(".")
    shared = [Path(p) for p in ["exact", "exact-rev", "ios.sh", "ios.py", "ios_project.py",
                                "ios-cache.sh", "xtool-xcrun", "rust-toolchain.toml", "app.json", "ios-plist.json"]]
    shared += [Path(sdk) / "SDKSettings.json", Path(".cargo/config.toml"), Path("data/.cargo/config.toml")]
    shared += [*root.glob("*.contract"), *root.glob("*.forma"), *root.glob("assets/**/*"),
               *root.glob("modules/**/module.contract"), *root.glob("modules/apple/**/*")]
    tools = [(str(Path(path).resolve()), subprocess.check_output([cmd, "--version"], text=True))
             for cmd in [tool, "cc", "rustc", "swiftc", "clang"] if (path := shutil.which(cmd))]
    # Exact derives the exported C symbols from the compiled Swift provider.
    hooks = {p.name: re.findall(r"@(?:_cdecl|_silgen_name|c)\s*\([^)]*\)", p.read_text())
             for p in provider.glob("*.swift")}
    flags = {key: value for key, value in os.environ.items()
             if key in {"RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS"}
             or key.startswith(("CARGO_PROFILE_", "CARGO_TARGET_AARCH64_APPLE_IOS_"))}
    settings = json.dumps([tools, hooks, flags], sort_keys=True).encode()
    host = hashlib.sha256(digest(shared).encode() + settings).hexdigest()
    core = digest([*root.glob("data/*"), *root.glob("data/src/**/*"), *provider.glob("*.m")])
    return {"host": host, "core": core}


def snapshot(host):
    git = subprocess.run(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
                         check=False, capture_output=True, text=True)
    if git.returncode == 0:
        rev = Path("exact-rev").read_text().strip()
        if re.fullmatch("[0-9a-f]{40}", rev):
            return Path(git.stdout.strip()) / "vana-ios/v1" / rev / f"project-{host}"


def record(stamp, inputs):
    pending = stamp.with_suffix(".tmp")
    pending.write_text(json.dumps(inputs))
    pending.replace(stamp)


def prepare(tool, developer):
    sdk = developer + "/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk"
    new = inputs(tool, sdk)
    stamp = project / "inputs.json"
    cache = os.environ.get("VANA_IOS_CACHE") != "0"
    old = json.loads(stamp.read_text()) if cache and stamp.exists() else {}
    seed = None
    if old.get("host") != new["host"]:
        if project.exists():
            shutil.rmtree(project)
        seed = snapshot(new["host"]) if cache else None
        if seed and seed.exists():
            print("Reusing Exact project", flush=True)
            shutil.copytree(seed, project, ignore=shutil.ignore_patterns(stamp.name))
            old = json.loads((seed / stamp.name).read_text())
            record(stamp, old)
    if old == new:
        return

    core_only = old.get("host") == new["host"]
    env = dict(os.environ, DEVELOPER_DIR=developer, SDKROOT=sdk, VANA_CORE_ONLY="1" if core_only else "0")
    # Swift's bundled LLD 21 cannot read Xcode 27's arm64e.x1 library stubs.
    if Path(tool).is_absolute():
        env["PATH"] = str(Path(tool).parent) + os.pathsep + env["PATH"]
    run("./ios-cache.sh", env=env)
    # A failed compile leaves the old framework intact. Invalidate only the
    # framework while replacing it so retries keep SwiftBuild's DerivedData.
    if core_only:
        record(stamp, {"host": new["host"]})
    shutil.copytree(provider / framework, project / "Lib" / framework.name,
                    dirs_exist_ok=True, copy_function=sync)
    if new != inputs(tool, sdk):
        sys.exit("iOS inputs changed during the build. Run bun run ios again.")
    if not cache:
        return
    record(stamp, new)
    # Publish only generated inputs, before SwiftBuild creates its private DerivedData.
    if seed and not seed.exists() and seed.parent.is_dir():
        with tempfile.TemporaryDirectory(dir=seed.parent) as tmp:
            copy = Path(tmp) / "project"
            shutil.copytree(project, copy)
            try:
                copy.rename(seed)
            except OSError:
                if not seed.exists():
                    raise


def build_ios():
    tool = xtool()
    status = subprocess.check_output([tool, "xcode", "status"], text=True)
    developer = next((line[6:] for line in status.splitlines() if line.startswith("Path: ")), None)
    if not developer:
        sys.exit(f"Install Xcode first with {tool} xcode install --slim /path/to/Xcode.xip")
    prepare(tool, developer)
    for source in provider.glob("*.swift"):
        sync(source, project / "LocalVana" / source.name)
    plist = project / "Resources/Info.plist"
    info = plistlib.loads(plist.read_bytes())
    info.pop("UIDeviceFamily", None)  # SwiftBuild supplies TARGETED_DEVICE_FAMILY.
    info["CFBundleVersion"] = str(int(time.time()))
    plist.write_bytes(plistlib.dumps(info))
    run(tool, "dev", "build", "--scheme", "VANA", "--ipa", "-c", "release", cwd=project)
    ipa = build / "device/VANA.ipa"
    ipa.parent.mkdir(exist_ok=True)
    (project / "xtool/VANA.ipa").replace(ipa)
    print(ipa)


if __name__ == "__main__":
    os.chdir(Path(__file__).parent)
    if sys.platform != "linux":
        os.execl("./ios.sh", "./ios.sh")
    build.mkdir(parents=True, exist_ok=True)
    with (build / "build.lock").open("w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            build_ios()
        except subprocess.CalledProcessError as error:
            sys.exit(error.returncode)
