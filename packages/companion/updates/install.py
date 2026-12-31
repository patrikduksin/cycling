import fcntl
import plistlib
import subprocess
import zipfile

from . import native, preview


def check_build(info, expected):
    if (not expected.get("VanaPreviewBuild") or info.get("CFBundleDisplayName") != "VANA Dev"
            or info.get("VanaPreviewHost") != expected.get("VanaPreviewHost")
            or any(info.get(k) != expected[k] for k in ("VanaPreviewBuild", "CFBundleVersion"))):
        raise ValueError("Build VANA Dev with bun run ios --dev before installing.")


def install(args):
    import ios
    app = native.DEV / "VANA.app"
    if not (app / "Info.plist").is_file():
        raise ValueError("Build VANA Dev with bun run ios --dev before installing.")
    with (native.BUILD / "build.lock").open("w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        expected = plistlib.loads((app / "Info.plist").read_bytes())
        plist = ios.project / "Resources/Info.plist"
        if not plist.is_file():
            raise ValueError("Rebuild VANA Dev with bun run ios --dev before installing.")
        check_build(plistlib.loads(plist.read_bytes()), expected)
        subprocess.run([ios.xtool(), "dev", "build", "--scheme", "VANA", "--ipa", "--sign",
                        "-c", "release"], cwd=ios.project, check=True)
        ipa = ios.project / "xtool/VANA.ipa"
        with zipfile.ZipFile(ipa) as signed:
            prefix = "Payload/VANA.app/"
            check_build(plistlib.loads(signed.read(prefix + "Info.plist")), expected)
            for name in ("hello.plan", "vectors.bin", "delivery.json"):
                if signed.read(prefix + name) != (app / name).read_bytes():
                    raise ValueError(f"Signed {name} differs from the VANA Dev archive.")
        with ipa.open("rb") as package:
            result = subprocess.run(preview.command(args.host, "install"), stdin=package)
        if result.returncode:
            raise SystemExit("VANA Dev installation failed.")
        native.remember_install()
