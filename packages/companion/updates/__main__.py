"""Compile, preview and stage VANA Contract updates against one installed iOS build."""

import argparse
import json
import os
import plistlib
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from . import install, native, preview, release

SDK = Path(".exact/sdk")
TOOLS = native.BUILD / "plan-target"
SOURCE = Path("updates")


def compiler():
    subprocess.run(["./exact", "--checkout-only"], check=True)
    cache = native.cache_dir()
    if cache:
        version = subprocess.check_output(["rustc", "-vV"])
        inputs = native.digest(SOURCE / p for p in ("Cargo.lock", "Cargo.toml", "plan.rs"))
        shared = cache / ("vana-plan-" + native.sha(version + inputs.encode()))
        if shared.is_file():
            return shared
    subprocess.run(["cargo", "build", "--locked", "--release", "--manifest-path",
                    SOURCE / "Cargo.toml", "--target-dir", TOOLS], check=True)
    binary = TOOLS / "release/vana-plan"
    if not cache:
        return binary
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=cache) as tmp:
        ready = Path(tmp) / "vana-plan"
        shutil.copy(binary, ready)
        ready.replace(shared)
    return shared


def is_dev(baseline):
    return "VanaPreviewBuild" in plistlib.loads((baseline / "VANA.app/Info.plist").read_bytes())


def compile_plan(tool, baseline, out):
    if (baseline / "native.sha256").read_text() != native.native_digest(is_dev(baseline)):
        raise ValueError("Native sources or bundled assets changed. Build a new IPA.")
    native.checked_record(baseline)
    subprocess.run([tool, baseline, out], check=True,
                   env=dict(os.environ, EXACT_TOOLCHAIN_ROOT=str(SDK.resolve())))


def watch(args):
    tool = compiler()
    with preview.phone(args.host) as phone, tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        for start in preview.edits():
            try:
                compile_plan(tool, args.baseline, folder)
                compiled = time.monotonic()
                payload = {"plan": (folder / "hello.plan").read_bytes(),
                           "vectors": (folder / "vectors.bin").read_bytes()}
                if args.path:
                    payload["path"] = args.path
                phone.send(args.baseline, **payload)
                elapsed = time.monotonic() - start
                print(f"iPhone frame committed in {elapsed:.3f}s (compile {compiled - start:.3f}s)",
                      flush=True)
            except (ValueError, subprocess.CalledProcessError) as error:
                if args.once:
                    raise
                print(error, file=sys.stderr)
            if args.once:
                return


def stage(args):
    if is_dev(args.baseline):
        if args.keys:
            raise ValueError("VANA Dev uses its own signing keys. Omit --keys.")
        keys = native.dev_keys() / "release"
    elif args.keys:
        keys = args.keys
    else:
        raise ValueError("Provide the release signing directory with --keys.")
    with tempfile.TemporaryDirectory() as tmp:
        if args.embedded:
            candidate = args.baseline / "VANA.app"
            revision = "embedded-" + native.sha((args.baseline / native.RECORD).read_bytes())
        else:
            candidate = Path(tmp)
            tool = compiler()
            source = native.digest(native.contract_files())
            revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
            if subprocess.check_output(["git", "status", "--porcelain", "--", "."]):
                revision += "-dirty-" + source
            compile_plan(tool, args.baseline, candidate)
            if native.digest(native.contract_files()) != source:
                raise ValueError("Contract sources changed during compilation. Stage the update again.")
        release.stage(args.baseline, candidate, args.output, keys, args.sequence, revision, args.recovery)
    print(f"Signed update staged in {args.output}")


def apply(args):
    update = json.loads((args.folder / "update.json").read_bytes())
    update["blobs"] = {p.name: list(p.read_bytes()) for p in (args.folder / "blobs").iterdir()}
    with preview.phone(args.host) as phone:
        phone.send(args.baseline, update=json.dumps(update, separators=(",", ":")).encode())
    print("Signed update accepted. Relaunch VANA Dev to activate.")


def status(args):
    with preview.phone(args.host) as phone:
        state = phone.send(args.baseline, unhealthy=args.action == "recover")
        print(json.dumps({key: state.get(key) for key in ("kind", "sequence", "healthy")}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    live = commands.add_parser("watch", help="refresh VANA Dev over paired USB")
    live.add_argument("--once", action="store_true", help="send the current plan and exit")
    live.add_argument("--path", help="open this route on each refresh, e.g. /device")
    sign = commands.add_parser("stage", help="sign and stage a static Exact update")
    sign.add_argument("output", type=Path)
    sign.add_argument("--keys", type=Path, help="private release directory from exact keys")
    sign.add_argument("--sequence", required=True, type=int)
    sign.add_argument("--embedded", action="store_true", help="sign the original embedded plan")
    sign.add_argument("--recovery", type=Path, help="signed predecessor update.json")
    ipa = commands.add_parser("install", help="sign and install the development IPA with xtool")
    test = commands.add_parser("apply", help="test a signed release on the paired development iPhone")
    test.add_argument("folder", type=Path)
    show = commands.add_parser("status", help="report the active iPhone release and launch health")
    recover = commands.add_parser("recover", help="report an unhealthy launch to test Exact fallback")
    for command in (live, ipa, test, show, recover):
        command.add_argument("--host", default=os.environ.get("VANA_IPHONE_HOST"),
                             help="SSH host attached to iPhone (default: local USB)")
    for command in (live, test, show, recover, sign):
        command.add_argument("--baseline", type=Path, help="archived iOS build")
    args = parser.parse_args()
    if args.action == "install":
        return install.install(args)
    if args.action == "stage" and not (args.embedded or args.recovery):
        parser.error("Use --embedded for the first snapshot or supply --recovery update.json.")
    if not args.baseline:
        args.baseline = native.DEV if args.action == "stage" else native.installed()
    if not (args.baseline / native.RECORD).is_file():
        parser.error(f"No archived build at {args.baseline}. Run bun run ios --dev or specify --baseline.")
    if args.action != "stage" and not is_dev(args.baseline):
        parser.error("USB preview requires the archive from bun run ios --dev.")
    return {"watch": watch, "stage": stage, "apply": apply, "status": status, "recover": status}[args.action](args)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
    except (OSError, ValueError, release.ReleaseError, subprocess.CalledProcessError) as reason:
        sys.exit(str(reason))
