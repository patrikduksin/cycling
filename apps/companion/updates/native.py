import contextlib
import fcntl
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
import zipfile
from pathlib import Path

BUILD = Path(".exact/build/ios")
DEV = BUILD / "dev"
RECORD = "linked-expressions.json"


def sha(data):
    return hashlib.sha256(data).hexdigest()


def checked_record(baseline):
    record = (baseline / RECORD).read_bytes()
    receipt = (baseline / "record.sha256").read_text().strip()
    if sha(record) != receipt:
        raise ValueError(f"{RECORD} does not match record.sha256. Restore the iOS archive.")
    return record, receipt


def cache_dir():
    if os.environ.get("VANA_IOS_CACHE") == "0":
        return None
    git = subprocess.run(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
                         capture_output=True, text=True)
    rev = Path("exact-rev").read_text().strip()
    if git.returncode == 0 and re.fullmatch("[0-9a-f]{40}", rev):
        return Path(git.stdout.strip()) / "vana-ios/v1" / rev


def remember_install():
    cache = cache_dir()
    if not cache:
        return
    cache.mkdir(parents=True, exist_ok=True)
    snapshot = cache / ("dev-" + sha((DEV / "VANA.app/Info.plist").read_bytes()))
    with tempfile.TemporaryDirectory(dir=cache) as tmp:
        copy = Path(tmp) / "archive"
        if not snapshot.exists():
            shutil.copytree(DEV, copy)
            copy.rename(snapshot)
        current = Path(tmp) / "installed"
        current.symlink_to(snapshot.name)
        current.replace(cache / "installed")


def installed():
    cache = cache_dir()
    if cache and (cache / "installed").is_dir():
        return (cache / "installed").resolve()
    return DEV


def digest(paths):
    digest = hashlib.sha256()
    for path in sorted(p for p in paths if p.is_file()):
        digest.update(os.fsencode(path) + b"\0" + hashlib.sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def contract_files():
    for root, dirs, names in os.walk("."):
        dirs[:] = [d for d in dirs if not d.startswith(".")
                   and d not in ("target", "node_modules", "dist", "Frameworks", "__pycache__")]
        for name in names:
            if name.endswith((".contract", ".forma")) and not name.endswith(".test.contract"):
                yield Path(root, name)
            elif name.endswith(".json") and Path(root).parts[:1] == ("strings",):
                yield Path(root, name)


def native_digest(preview):
    root = Path(".")
    paths = [Path(p) for p in ("app.json", "ios-plist.json", "exact-rev", "ios.py", "ios.sh",
                               "ios_project.py", "xtool-xcrun", "rust-toolchain.toml",
                               ".cargo/config.toml", "data/.cargo/config.toml")]
    for pattern in ("assets/**/*", "modules/**/module.contract", "modules/apple/**/*",
                    "modules/*/ios/*", "data/*", "data/src/**/*"):
        paths.extend(root.glob(pattern))
    if preview:
        paths.extend(root.glob("updates/Preview.*"))
    return digest(paths)


def check_key_location(keys):
    checkout = next((p for p in Path(__file__).resolve().parents if (p / ".git").exists()), None)
    if checkout and any(p.is_relative_to(checkout) for p in (keys.absolute(), keys.resolve())):
        raise ValueError("Keep the release keys outside the checkout")


def dev_keys():
    state = Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state")
    if not state.is_absolute():
        raise ValueError("XDG_STATE_HOME must be an absolute path")
    keys = state / "vana/updates/dev"
    check_key_location(keys)
    return keys


def development_bootstrap():
    keys = dev_keys()
    keys.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (keys.parent / "dev.lock").open("w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if keys.exists():
            return keys / "delivery.json"
        with tempfile.TemporaryDirectory(dir=keys.parent) as tmp:
            config = Path(tmp) / "config.json"
            config.write_text(json.dumps({
                "domain": "computer.cycling.vana", "channel": "dev",
                "origin": "http://127.0.0.1:19283/update.json", "target": "ios-arm64",
                "runtime_abi": 1, "plan_format": 7, "schema_version": 1,
            }))
            subprocess.run(["./exact", "keys", config, "--out", Path(tmp) / "keys"], check=True)
            (Path(tmp) / "keys").rename(keys)
    return keys / "delivery.json"


@contextlib.contextmanager
def bootstrap(path):
    local = Path("delivery.json")
    if local.exists():
        raise ValueError("Move delivery.json outside the app and use --delivery and --archive")

    def terminate(signum, _):
        raise SystemExit(128 + signum)

    with contextlib.ExitStack() as cleanup:
        previous = signal.signal(signal.SIGTERM, terminate)
        cleanup.callback(signal.signal, signal.SIGTERM, previous)
        if path is not None:
            raw = path.read_bytes()
            with local.open("xb") as out:
                cleanup.callback(local.unlink, missing_ok=True)
                out.write(raw)
        yield


def refresh_modules(project):
    modules = json.loads((project / "modules.json").read_bytes())["result"]
    resources = project / "Resources"
    (resources / "ExactModules.json").write_text(json.dumps(modules["surface"], indent=2))
    bootstrap = resources / "delivery.json"
    if not bootstrap.exists():
        return
    config = json.loads(bootstrap.read_bytes())
    other = {cap for cap in config["linked_capabilities"] if not cap.startswith("exact.module.")}
    config["linked_capabilities"] = sorted(other.union(modules["linked_capabilities"]))
    raw = json.dumps(config, separators=(",", ":"), ensure_ascii=False).encode()
    bootstrap.write_bytes(raw)
    record = project / RECORD
    links = json.loads(record.read_bytes())
    links["bootstrap_sha256"] = sha(raw)
    record.write_text(json.dumps(links, separators=(",", ":")))


def archive(ipa, project, dest, native):
    # SwiftBuild relinks the same selected sources. Bind Exact's link evidence
    # to the unsigned executable actually going to the signer.
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        folder = Path(tmp) / "release"
        app = folder / "VANA.app"
        app.mkdir(parents=True)
        with zipfile.ZipFile(ipa) as z:
            for name in ("VANA", "delivery.json", "delivery-assets.json", "ExactModules.json",
                         "hello.plan", "vectors.bin", "Info.plist"):
                (app / name).write_bytes(z.read("Payload/VANA.app/" + name))
        links = json.loads((project / RECORD).read_bytes())
        if links["bootstrap_sha256"] != sha((app / "delivery.json").read_bytes()):
            raise ValueError("Exact link record and delivery bootstrap disagree")
        links["executable_sha256"] = sha((app / "VANA").read_bytes())
        raw = json.dumps(links, separators=(",", ":")).encode()
        (folder / RECORD).write_bytes(raw)
        (folder / "record.sha256").write_text(sha(raw))
        (folder / "native.sha256").write_text(native)
        previous = Path(tmp) / "previous"
        if dest == DEV and dest.exists():
            dest.rename(previous)
        try:
            folder.rename(dest)
        except OSError:
            if previous.exists():
                previous.rename(dest)
            raise
    print(f"Archived iOS update baseline {dest}")
