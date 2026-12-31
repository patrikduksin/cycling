"""Build the unsigned device IPA. Keep SwiftBuild's DerivedData private to this checkout."""

import argparse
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
from updates import native

build = project.parent
framework = Path("Frameworks/iphoneos/VanaCore.framework")


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def sync(source, target):
    # SwiftBuild tracks timestamps. Preserve unchanged inputs and refresh backdated edits.
    source, target = Path(source), Path(target)
    if not target.is_file() or source.read_bytes() != target.read_bytes():
        shutil.copyfile(source, target)


def xtool():
    if "XTOOL" in os.environ or not Path("/etc/NIXOS").exists():
        return os.environ.get("XTOOL", "xtool")
    pin = native.digest(map(Path, ["../../nix/xtool.nix", "../../flake.lock", "../../flake.nix"]))
    package = build / f"xtool-{pin}"
    if not package.exists():
        run("nix", "build", "--no-write-lock-file", "--out-link", package, "../..#xtool")
    return str(package.resolve() / "bin/xtool")


def inputs(tool, sdk, preview=False):
    root = Path(".")
    shared = [Path(p) for p in ["exact", "exact-rev", "ios.sh", "ios.py", "ios_project.py",
                                "ios-cache.sh", "xtool-xcrun", "rust-toolchain.toml", "app.json", "ios-plist.json"]]
    shared += [Path(sdk) / "SDKSettings.json", Path(".cargo/config.toml"), Path("data/.cargo/config.toml"),
               Path("delivery.json")]
    shared += [*native.contract_files(), *root.glob("assets/**/*"),
               *root.glob("modules/apple/**/*")]
    tools = [(str(Path(path).resolve()), subprocess.check_output([cmd, "--version"], text=True))
             for cmd in [tool, "cc", "rustc", "swiftc", "clang"] if (path := shutil.which(cmd))]
    # Exact derives the exported C symbols from the compiled Swift provider.
    hooks = {p.name: re.findall(r"@(?:_cdecl|_silgen_name|c)\s*\([^)]*\)", p.read_text())
             for p in provider.glob("*.swift")}
    flags = {key: value for key, value in os.environ.items()
             if key in {"RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS"}
             or key.startswith(("CARGO_PROFILE_", "CARGO_TARGET_AARCH64_APPLE_IOS_"))}
    settings = json.dumps([tools, hooks, flags, preview], sort_keys=True).encode()
    host = hashlib.sha256(native.digest(shared).encode() + settings).hexdigest()
    core = native.digest([*root.glob("data/*"), *root.glob("data/src/**/*"), *provider.glob("*.m")])
    return {"host": host, "core": core, "swift": native.digest(provider.glob("*.swift"))}


def snapshot(host):
    if cache := native.cache_dir():
        return cache / f"project-{host}"


def record(stamp, inputs):
    pending = stamp.with_suffix(".tmp")
    pending.write_text(json.dumps(inputs))
    pending.replace(stamp)


def prepare(tool, developer, preview, backup):
    sdk = developer + "/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk"
    new = inputs(tool, sdk, preview)
    stamp = project / "inputs.json"
    cache = os.environ.get("VANA_IOS_CACHE") != "0"
    old = json.loads(stamp.read_text()) if cache and stamp.exists() else {}
    seed = None
    if old.get("host") != new["host"]:
        if project.exists():
            project.rename(backup)
        seed = snapshot(new["host"]) if cache else None
        if seed and seed.exists():
            print("Reusing Exact project", flush=True)
            shutil.copytree(seed, project, ignore=shutil.ignore_patterns(stamp.name))
            old = json.loads((seed / stamp.name).read_text())
            record(stamp, old)
    reuse_host = old.get("host") == new["host"]
    reuse_core = reuse_host and old.get("core") == new["core"]
    library = project / "Lib" / framework.name
    if reuse_core and (seed or old != new):
        shutil.copytree(library, provider / framework, dirs_exist_ok=True, copy_function=sync)
    if old == new:
        return

    env = dict(os.environ, DEVELOPER_DIR=developer, SDKROOT=sdk,
               VANA_DELIVERY="1" if Path("delivery.json").is_file() else "0",
               VANA_PREVIEW="1" if preview else "0", VANA_CORE_ONLY="1" if reuse_host else "0",
               VANA_SWIFT_ONLY="1" if reuse_core else "0")
    # Swift's bundled LLD 21 cannot read Xcode 27's arm64e.x1 library stubs.
    if Path(tool).is_absolute():
        env["PATH"] = str(Path(tool).parent) + os.pathsep + env["PATH"]
    run("./ios-cache.sh", env=env)
    if reuse_host:
        record(stamp, {"host": new["host"]})
        native.refresh_modules(project)
        # SwiftBuild can miss body-only edits through the libLocalVana.a product symlink.
        for executable in (project / "xtool/.xtool-tmp/Install").glob("*/VANA.app/VANA"):
            executable.unlink()
    if not reuse_core:
        shutil.copytree(provider / framework, library, dirs_exist_ok=True, copy_function=sync)
    if new != inputs(tool, sdk, preview):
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


def build_ios(preview, archive, preview_host=None):
    tool = xtool()
    status = subprocess.check_output([tool, "xcode", "status"], text=True)
    developer = next((line[6:] for line in status.splitlines() if line.startswith("Path: ")), None)
    if not developer:
        sys.exit(f"Install Xcode first with {tool} xcode install --slim /path/to/Xcode.xip")
    fingerprint = native.native_digest(preview) if archive else None
    with tempfile.TemporaryDirectory(dir=build) as tmp:
        backup = Path(tmp) / "previous"
        try:
            prepare(tool, developer, preview, backup)
            package(tool, preview, archive, fingerprint, preview_host)
        except BaseException:
            if backup.exists():
                if project.exists():
                    shutil.rmtree(project)
                backup.rename(project)
            raise


def package(tool, preview, archive, fingerprint, preview_host):
    for source in provider.glob("*.swift"):
        sync(source, project / "LocalVana" / source.name)
    plist = project / "Resources/Info.plist"
    info = plistlib.loads(plist.read_bytes())
    info.pop("UIDeviceFamily", None)  # SwiftBuild supplies TARGETED_DEVICE_FAMILY.
    info["CFBundleVersion"] = str(int(time.time()))
    info.pop("VanaPreviewHost", None)
    if preview:
        if preview_host:
            info["VanaPreviewHost"] = preview_host
        for name in ("Preview.m", "Preview.swift"):
            sync(Path("updates") / name, project / name)
        info["CFBundleDisplayName"] = "VANA Dev"
        info["VanaPreviewBuild"] = native.sha(
            fingerprint.encode() + (preview_host or "").encode() + (project / "Resources/hello.plan").read_bytes()
            + (project / "Resources/delivery.json").read_bytes())
    plist.write_bytes(plistlib.dumps(info))
    run(tool, "dev", "build", "--scheme", "VANA", "--ipa", "-c", "release", cwd=project)
    ipa = build / "device" / ("VANA-Dev.ipa" if preview else "VANA.ipa")
    ipa.parent.mkdir(exist_ok=True)
    (project / "xtool/VANA.ipa").replace(ipa)
    if archive:
        if fingerprint != native.native_digest(preview):
            sys.exit("Native inputs changed during the build. Run the build again.")
        native.archive(ipa, project, archive, fingerprint)
    print(ipa)


if __name__ == "__main__":
    os.chdir(Path(__file__).parent)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dev", action="store_true", help="build VANA Dev with USB Contract reload")
    parser.add_argument("--dev-host", help="workers.dev site hostname for VANA Dev sign-in and FIT sync")
    parser.add_argument("--delivery", type=Path, help="Exact public delivery.json for a signed update channel")
    parser.add_argument("--archive", type=Path, help="new directory for the unsigned release baseline")
    args = parser.parse_args()
    if args.dev_host is not None and (not args.dev or not re.fullmatch(
            r"[a-z0-9][a-z0-9-]{0,62}\.[a-z0-9][a-z0-9-]{0,62}\.workers\.dev", args.dev_host)):
        parser.error("--dev-host requires --dev and a workers.dev site hostname")
    if args.dev and (args.delivery or args.archive):
        parser.error("--dev uses its own private development channel and baseline")
    if bool(args.delivery) != bool(args.archive):
        parser.error("supply --delivery and --archive together")
    if args.archive and args.archive.exists():
        parser.error("the release archive must be a new directory")
    if sys.platform != "linux":
        if args.dev or args.delivery:
            parser.error("the xtool development and update builds require Linux")
        os.execl("./ios.sh", "./ios.sh")
    build.mkdir(parents=True, exist_ok=True)
    with (build / "build.lock").open("w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            config = native.development_bootstrap() if args.dev else args.delivery
            with native.bootstrap(config):
                build_ios(args.dev, native.DEV if args.dev else args.archive, args.dev_host)
        except subprocess.CalledProcessError as error:
            sys.exit(error.returncode)
        except (OSError, ValueError) as error:
            sys.exit(str(error))
